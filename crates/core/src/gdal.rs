//! Thin wrapper around the GDAL command-line tools. Every invocation gets the same
//! environment: a PROJ_DATA search path that includes the NADCON5 grids, and
//! PROJ_ONLY_BEST_DEFAULT=YES so a missing grid is an error, never a silent
//! ballpark NAD27->NAD83 transform.

use crate::Datum;
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::sync::Mutex;
use std::time::Instant;

/// Per-tool totals of every GDAL invocation in this process: (calls, wall seconds summed).
static TOOL_STATS: Mutex<BTreeMap<String, (u64, f64)>> = Mutex::new(BTreeMap::new());

/// Snapshot of the per-tool totals (calls, seconds). Seconds are summed over parallel calls.
pub fn tool_stats() -> BTreeMap<String, (u64, f64)> {
    TOOL_STATS.lock().map(|m| m.clone()).unwrap_or_default()
}

/// `after - before` of two `tool_stats` snapshots.
pub fn tool_stats_delta(before: &BTreeMap<String, (u64, f64)>, after: &BTreeMap<String, (u64, f64)>) -> BTreeMap<String, (u64, f64)> {
    after
        .iter()
        .filter_map(|(k, &(n, s))| {
            let (n0, s0) = before.get(k).copied().unwrap_or((0, 0.0));
            (n > n0).then(|| (k.clone(), (n - n0, s - s0)))
        })
        .collect()
}

/// Grid needed for NAD27 -> NAD83 in CONUS (PROJ's preferred operation).
/// NAD27 (-112.5, 44.2) in EPSG:3857 through the NAD27 -> NAD83 grid (a grid-less transform is ~3 m off).
const NAD27_WEBMERC_REF: (f64, f64) = (-12523534.833, 5496430.753);
pub const NADCON_GRID: &str = "us_noaa_nadcon5_nad27_nad83_1986_conus.tif";

/// One regional datum -> NAD83 check: a reference point transformed to EPSG:4326 through the
/// grid PROJ selects for it (NADCON5 and friends), plus the grid files to fingerprint.
struct RegionalCheck {
    datum: Datum,
    /// (lon, lat) in the datum itself.
    input: (f64, f64),
    /// Expected (lon, lat) in WGS 84 with the grid applied (verified against `projinfo`/`cs2cs`).
    expect: (f64, f64),
    grids: &'static [&'static str],
}

const REGIONAL_CHECKS: [RegionalCheck; 4] = [
    RegionalCheck {
        datum: Datum::OldHawaiian,
        input: (-155.5, 19.7),
        expect: (-155.4972149087, 19.6969653651663),
        grids: &["us_noaa_nadcon5_ohd_nad83_1986_hawaii.tif"],
    },
    RegionalCheck {
        datum: Datum::PuertoRico,
        input: (-66.1, 18.2),
        expect: (-66.0996135641066, 18.1980213672942),
        grids: &["us_noaa_prvi.tif", "us_noaa_nadcon5_pr40_nad83_1986_prvi.tif"],
    },
    RegionalCheck {
        datum: Datum::Guam1963,
        input: (144.75, 13.45),
        expect: (144.752421081906, 13.4514315826788),
        grids: &["us_noaa_nadcon5_gu63_nad83_1993_guamcnmi.tif"],
    },
    RegionalCheck {
        datum: Datum::AmericanSamoa1962,
        input: (-170.7, -14.3),
        expect: (-170.701216581522, -14.2950465187463),
        grids: &["us_noaa_nadcon5_as62_nad83_1993_as.tif"],
    },
];

#[derive(Debug, Clone)]
pub struct Gdal {
    env: Vec<(String, String)>,
    /// Directory of the GDAL tools; None = resolve on PATH.
    bin: Option<PathBuf>,
    /// Regional datums whose grid transform was verified by `probe_regional` (NAD27/NAD83 are
    /// always required by `preflight`).
    regional: BTreeSet<Datum>,
}

/// Cached preflight outcome (`<work>/cache/preflight.json`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct PreflightCache {
    version: u32,
    env_gdal_bin: Option<String>,
    env_proj_data: Option<String>,
    bin: Option<String>,
    proj_data: Option<String>,
    /// "<path>=<mtime>:<size>" of each tool binary and each PROJ grid file that matters.
    fingerprint: Vec<String>,
    regional: Vec<Datum>,
}

const PREFLIGHT_CACHE_VERSION: u32 = 2;

impl Gdal {
    /// Pick the GDAL installation and PROJ_DATA under which NAD27->NAD83 uses the grid.
    /// Installations: `HISTOPO_GDAL_BIN` if set, else every dir with `gdalinfo` on PATH plus
    /// the usual prefixes, release builds first (a debug build is several times slower on
    /// LUT/COG work). Per installation, PROJ_DATA candidates: the inherited environment, then
    /// its own proj dir combined with any directory that holds the NADCON5 grid.
    pub fn detect() -> Result<Gdal> {
        let mut last_err = None;
        for bin in bin_candidates() {
            let mut candidates: Vec<Option<String>> = vec![std::env::var("PROJ_DATA").ok()];
            let grid_dirs: Vec<PathBuf> = grid_dir_candidates(bin.as_deref()).into_iter().filter(|d| d.join(NADCON_GRID).exists()).collect();
            let own = gdal_proj_dirs(bin.as_deref());
            for o in &own {
                candidates.push(Some(o.display().to_string()));
                for g in &grid_dirs {
                    candidates.push(Some(format!("{}:{}", o.display(), g.display())));
                }
            }
            for g in &grid_dirs {
                candidates.push(Some(g.display().to_string()));
            }
            candidates.dedup();
            for c in candidates {
                let mut g = Gdal::with_proj_data(c.as_deref());
                g.bin = bin.clone();
                match g.preflight() {
                    Ok(()) => {
                        g.regional = g.probe_regional();
                        tracing::info!(bin = ?g.bin, proj_data = ?c, datums = ?g.regional, "GDAL selected");
                        return Ok(g);
                    }
                    Err(e) => last_err = Some(e),
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("no GDAL installation found")).context(format!(
            "PREFLIGHT FAILED: NAD27->NAD83 grid transform unavailable. Install grids \
             (`brew install proj && projsync --all`, or download {NADCON_GRID}) and/or set PROJ_DATA."
        )))
    }

    /// The tools directory in use (None = PATH).
    pub fn bin(&self) -> Option<&Path> {
        self.bin.as_deref()
    }

    /// `detect`, but reuse the result of an earlier preflight stored in
    /// `<work>/cache/preflight.json` while the GDAL tool binaries and the PROJ grid files are
    /// unchanged (saves ~7 process spawns per invocation). Any mismatch re-runs the full detection.
    pub fn detect_cached(work_dir: &Path) -> Result<Gdal> {
        let path = work_dir.join("cache").join("preflight.json");
        if let Some(c) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<PreflightCache>(&t).ok()) {
            let env_bin = std::env::var("HISTOPO_GDAL_BIN").ok();
            let env_proj = std::env::var("PROJ_DATA").ok();
            let bin = c.bin.as_ref().map(PathBuf::from);
            if c.version == PREFLIGHT_CACHE_VERSION
                && c.env_gdal_bin == env_bin
                && c.env_proj_data == env_proj
                && c.fingerprint == fingerprint(bin.as_deref(), c.proj_data.as_deref())
                && !c.fingerprint.is_empty()
            {
                let mut g = Gdal::with_proj_data(c.proj_data.as_deref());
                g.bin = bin;
                g.regional = c.regional.iter().cloned().collect();
                tracing::info!(bin = ?g.bin, datums = ?g.regional, "preflight cache hit");
                return Ok(g);
            }
        }
        let g = Gdal::detect()?;
        let proj_data = g.env.iter().find(|(k, _)| k == "PROJ_DATA").map(|(_, v)| v.clone());
        let cache = PreflightCache {
            version: PREFLIGHT_CACHE_VERSION,
            env_gdal_bin: std::env::var("HISTOPO_GDAL_BIN").ok(),
            env_proj_data: std::env::var("PROJ_DATA").ok(),
            bin: g.bin.as_ref().map(|b| b.display().to_string()),
            fingerprint: fingerprint(g.bin.as_deref(), proj_data.as_deref()),
            proj_data,
            regional: g.regional.iter().cloned().collect(),
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(t) = serde_json::to_string_pretty(&cache) {
            let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
            if std::fs::write(&tmp, t).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        Ok(g)
    }

    /// True when this installation can transform `d` to NAD83/WGS 84 through a grid: NAD27/NAD83
    /// (required by `preflight`) and every regional datum whose grid check passed. Anything else
    /// (including `Datum::Other`) is unsupported: scans on it are quarantined / not planned.
    pub fn supports(&self, d: &Datum) -> bool {
        match d {
            Datum::Nad27 | Datum::Nad83 => true,
            Datum::Other(_) => false,
            r => self.regional.contains(r),
        }
    }

    /// Each regional datum with whether its grid transform is available.
    pub fn datum_report(&self) -> Vec<(Datum, bool)> {
        Datum::REGIONAL.iter().map(|d| (d.clone(), self.regional.contains(d))).collect()
    }

    /// Regional datums unsupported on this machine (grid missing or off-reference).
    pub fn unsupported_datums(&self) -> Vec<Datum> {
        Datum::REGIONAL.iter().filter(|d| !self.regional.contains(d)).cloned().collect()
    }

    /// Verify each regional datum: a reference point must land on the grid-shifted position in
    /// WGS 84 (PROJ_ONLY_BEST_DEFAULT=YES turns a missing grid into an error; an unshifted or
    /// off-reference result is treated as missing too). Returns the datums that pass.
    pub fn probe_regional(&self) -> BTreeSet<Datum> {
        std::thread::scope(|sc| {
            let hs: Vec<_> = REGIONAL_CHECKS
                .iter()
                .map(|chk| sc.spawn(move || self.check_regional(chk).map(|()| chk.datum.clone())))
                .collect();
            hs.into_iter()
                .zip(REGIONAL_CHECKS.iter())
                .filter_map(|(h, chk)| match h.join() {
                    Ok(Ok(d)) => Some(d),
                    Ok(Err(e)) => {
                        tracing::warn!(datum = %chk.datum.name(), "datum grid unavailable, scans on this datum are unsupported: {e:#}");
                        None
                    }
                    Err(_) => None,
                })
                .collect()
        })
    }

    fn check_regional(&self, chk: &RegionalCheck) -> Result<()> {
        let epsg = chk.datum.geographic_epsg().context("regional datum has an EPSG code")?;
        let input = format!("{} {}\n", chk.input.0, chk.input.1);
        let out = self.run_stdin("gdaltransform", &["-s_srs", &format!("EPSG:{epsg}"), "-t_srs", "EPSG:4326", "-output_xy"], Some(&input))?;
        let (x, y) = parse_xy(&out).ok_or_else(|| anyhow!("transform failed: {}", out.trim()))?;
        if (x - chk.input.0).abs() < 1e-6 && (y - chk.input.1).abs() < 1e-6 {
            bail!("returned unshifted coordinates (ballpark transform)");
        }
        if (x - chk.expect.0).abs() > 2e-5 || (y - chk.expect.1).abs() > 2e-5 {
            bail!("result {x},{y} differs from the grid reference {:?}", chk.expect);
        }
        Ok(())
    }

    pub fn with_proj_data(proj_data: Option<&str>) -> Gdal {
        let mut env = vec![
            ("PROJ_ONLY_BEST_DEFAULT".to_string(), "YES".to_string()),
            ("PROJ_NETWORK".to_string(), "OFF".to_string()),
            // GDAL picks, per point, the most accurate operation whose area of use contains it.
            // PROJ's own choice (9.9+) ranks ops by bounding-box intersection, so NAD27 -> EPSG:3857
            // north of 40N picked the Canadian NTv2 op and failed under PROJ_ONLY_BEST_DEFAULT.
            // `preflight` verifies a northern NAD27 -> Web Mercator point lands on the grid shift.
            ("OGR_CT_OP_SELECTION".to_string(), "BEST_ACCURACY".to_string()),
            ("GDAL_TIFF_INTERNAL_MASK".to_string(), "YES".to_string()),
            ("GDAL_PAM_ENABLED".to_string(), "NO".to_string()),
            ("GDAL_CACHEMAX".to_string(), "512".to_string()),
        ];
        if let Some(p) = proj_data {
            env.push(("PROJ_DATA".to_string(), p.to_string()));
        }
        Gdal { env, bin: None, regional: BTreeSet::new() }
    }

    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    pub fn command(&self, tool: &str) -> Command {
        let mut c = match &self.bin {
            Some(b) => Command::new(b.join(tool)),
            None => Command::new(tool),
        };
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    /// Run a tool; returns stdout. Error includes the tail of stderr.
    pub fn run<S: AsRef<std::ffi::OsStr>>(&self, tool: &str, args: &[S]) -> Result<String> {
        self.run_stdin(tool, args, None)
    }

    pub fn run_stdin<S: AsRef<std::ffi::OsStr>>(&self, tool: &str, args: &[S], stdin: Option<&str>) -> Result<String> {
        use std::io::Write;
        let mut cmd = self.command(tool);
        cmd.args(args);
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        if stdin.is_some() {
            cmd.stdin(std::process::Stdio::piped());
        }
        let t0 = Instant::now();
        let mut child = cmd.spawn().with_context(|| format!("spawning {tool} (is GDAL on PATH?)"))?;
        // Feed stdin from a thread: a large batch (e.g. 100k points) would otherwise deadlock
        // once the tool's stdout pipe fills while we are still writing.
        let feeder = stdin.map(|input| {
            let mut si = child.stdin.take().unwrap();
            let data = input.to_owned();
            std::thread::spawn(move || {
                let _ = si.write_all(data.as_bytes());
            })
        });
        let out = child.wait_with_output()?;
        if let Some(t) = feeder {
            let _ = t.join();
        }
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let secs = t0.elapsed().as_secs_f64();
        if let Ok(mut m) = TOOL_STATS.lock() {
            let e = m.entry(tool.to_string()).or_insert((0, 0.0));
            e.0 += 1;
            e.1 += secs;
        }
        tracing::debug!(
            target: "histopo::gdal",
            tool,
            secs = format!("{secs:.3}"),
            ok = out.status.success(),
            stdout_bytes = out.stdout.len(),
            args = %args.iter().map(|a| a.as_ref().to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "),
            "gdal"
        );
        if !out.status.success() || stderr.contains("ERROR ") {
            let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            bail!("{tool} failed ({}): {}", out.status, tail.join(" | "));
        }
        Ok(stdout)
    }

    /// `gdalinfo -json` parsed.
    pub fn info_json(&self, path: &Path) -> Result<serde_json::Value> {
        let s = self.run("gdalinfo", &[std::ffi::OsStr::new("-json"), path.as_os_str()])?;
        Ok(serde_json::from_str(&s)?)
    }

    /// Refuse to run unless NAD27->NAD83 goes through the NADCON5 grid, and the
    /// tools/drivers we rely on exist.
    pub fn preflight(&self) -> Result<()> {
        let out = self.run_stdin("gdaltransform", &["-s_srs", "EPSG:4267", "-t_srs", "EPSG:4269", "-output_xy"], Some("-85.5 36.1\n"))?;
        let (x, y) = parse_xy(&out).ok_or_else(|| anyhow!("NAD27->NAD83 transform failed: {}", out.trim()))?;
        // NADCON5 at this point: about (-85.49998, 36.10006). A null/ballpark transform returns the input.
        if (x + 85.5).abs() < 1e-6 && (y - 36.1).abs() < 1e-6 {
            bail!("NAD27->NAD83 returned unshifted coordinates (ballpark transform)");
        }
        if (x + 85.49998).abs() > 2e-5 || (y - 36.10006).abs() > 2e-5 {
            bail!("NAD27->NAD83 result {x},{y} differs from NADCON5 reference");
        }
        // NAD27 straight to Web Mercator north of 40N (Idaho), as clip / footprints / publish do it:
        // must take the NAD27 -> NAD83 grid, not fail and not fall back to a grid-less ballpark.
        let out = self.run_stdin("gdaltransform", &["-s_srs", "EPSG:4267", "-t_srs", "EPSG:3857", "-output_xy"], Some("-112.5 44.2\n"))?;
        let (x, y) = parse_xy(&out).ok_or_else(|| anyhow!("NAD27->EPSG:3857 transform failed at 44.2N: {}", out.trim()))?;
        if (x - NAD27_WEBMERC_REF.0).abs() > 0.5 || (y - NAD27_WEBMERC_REF.1).abs() > 0.5 {
            bail!("NAD27->EPSG:3857 result {x},{y} at 44.2N differs from the grid reference {NAD27_WEBMERC_REF:?} (grid missing or ballpark transform)");
        }
        for tool in ["gdalwarp", "gdalbuildvrt", "gdal_translate", "ogr2ogr"] {
            self.run(tool, &["--version"]).with_context(|| format!("{tool} not available"))?;
        }
        let fmts = self.run("gdalinfo", &["--formats"])?;
        if !fmts.contains("COG") {
            bail!("GDAL lacks the COG driver");
        }
        Ok(())
    }
}

fn stat_sig(p: &Path) -> Option<String> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{}={}.{:09}:{}", p.display(), t.as_secs(), t.subsec_nanos(), m.len()))
}

/// Identity of everything a preflight result depends on: the tool binaries in use and the PROJ
/// grid files (plus proj.db) of every PROJ_DATA directory.
fn fingerprint(bin: Option<&Path>, proj_data: Option<&str>) -> Vec<String> {
    let mut v = Vec::new();
    for tool in ["gdalinfo", "gdalwarp", "gdalbuildvrt", "gdal_translate", "ogr2ogr", "gdaltransform"] {
        let exe = match bin {
            Some(b) => Some(b.join(tool)),
            None => which(tool),
        };
        match exe.and_then(|e| stat_sig(&e)) {
            Some(sig) => v.push(sig),
            None => v.push(format!("{tool}=missing")),
        }
    }
    let dirs: Vec<PathBuf> = match proj_data {
        Some(p) => p.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect(),
        None => grid_dir_candidates(bin),
    };
    let mut names: Vec<&str> = vec![NADCON_GRID, "proj.db"];
    names.extend(REGIONAL_CHECKS.iter().flat_map(|c| c.grids.iter().copied()));
    for d in dirs {
        for n in &names {
            if let Some(sig) = stat_sig(&d.join(n)) {
                v.push(sig);
            }
        }
    }
    v
}

fn parse_xy(s: &str) -> Option<(f64, f64)> {
    let mut it = s.split_whitespace();
    let x = it.next()?.parse().ok()?;
    let y = it.next()?.parse().ok()?;
    Some((x, y))
}

fn which(tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(tool)).find(|p| p.is_file())
}

/// PROJ data dirs that belong to the GDAL on PATH (same prefix).
/// GDAL tool dirs to try: HISTOPO_GDAL_BIN alone if set; else PATH dirs and common prefixes
/// that contain gdalinfo, release builds before debug builds (stable otherwise).
fn bin_candidates() -> Vec<Option<PathBuf>> {
    if let Ok(b) = std::env::var("HISTOPO_GDAL_BIN") {
        return vec![Some(PathBuf::from(b))];
    }
    let mut dirs: Vec<PathBuf> = std::env::var("PATH").unwrap_or_default().split(':').map(PathBuf::from).collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin", "/usr/bin"].map(PathBuf::from));
    let mut seen = std::collections::HashSet::new();
    let mut found: Vec<(bool, PathBuf)> = Vec::new();
    for d in dirs {
        let exe = d.join("gdalinfo");
        if !exe.is_file() || !seen.insert(std::fs::canonicalize(&exe).unwrap_or(exe.clone())) {
            continue;
        }
        let debug = Command::new(&exe).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).contains("debug build")).unwrap_or(true);
        found.push((debug, d));
    }
    found.sort_by_key(|(debug, _)| *debug);
    let mut v: Vec<Option<PathBuf>> = found.into_iter().map(|(_, d)| Some(d)).collect();
    v.push(None);
    v
}

fn gdal_proj_dirs(bin: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    let exe = match bin {
        Some(b) => Some(b.join("gdalinfo")),
        None => which("gdalinfo"),
    };
    if let Some(bin) = exe {
        if let Some(prefix) = bin.parent().and_then(|p| p.parent()) {
            for sub in ["lib/proj9/share/proj", "share/proj", "lib/proj/share/proj"] {
                let d = prefix.join(sub);
                if d.join("proj.db").exists() {
                    v.push(d);
                }
            }
        }
    }
    v
}

fn grid_dir_candidates(bin: Option<&Path>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = ["/opt/homebrew/share/proj", "/usr/local/share/proj", "/opt/local/lib/proj9/share/proj", "/opt/local/share/proj", "/usr/share/proj"]
        .iter()
        .map(PathBuf::from)
        .collect();
    if let Ok(h) = std::env::var("HOME") {
        v.push(PathBuf::from(&h).join("Library/Application Support/proj"));
        v.push(PathBuf::from(&h).join(".local/share/proj"));
    }
    v.extend(gdal_proj_dirs(bin));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn datum_support_rules() {
        let mut g = Gdal::with_proj_data(None);
        assert!(g.supports(&Datum::Nad27) && g.supports(&Datum::Nad83));
        assert!(!g.supports(&Datum::OldHawaiian) && !g.supports(&Datum::Other("ASTRONOMICAL".into())));
        g.regional.insert(Datum::OldHawaiian);
        assert!(g.supports(&Datum::OldHawaiian) && !g.supports(&Datum::PuertoRico));
        assert_eq!(g.unsupported_datums().len(), 3);
    }
    #[test]
    fn xy() {
        assert_eq!(parse_xy("-85.49 36.1\n"), Some((-85.49, 36.1)));
        assert_eq!(parse_xy("transformation failed."), None);
    }
    /// Integration: requires GDAL + grids on this machine.
    #[test]
    #[ignore]
    fn detect_preflight() {
        Gdal::detect().unwrap();
    }
}

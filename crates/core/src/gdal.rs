//! Thin wrapper around the GDAL command-line tools. Every invocation gets the same
//! environment: a PROJ_DATA search path that includes the NADCON5 grids, and
//! PROJ_ONLY_BEST_DEFAULT=YES so a missing grid is an error, never a silent
//! ballpark NAD27->NAD83 transform.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::collections::BTreeMap;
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
pub const NADCON_GRID: &str = "us_noaa_nadcon5_nad27_nad83_1986_conus.tif";

#[derive(Debug, Clone)]
pub struct Gdal {
    env: Vec<(String, String)>,
    /// Directory of the GDAL tools; None = resolve on PATH.
    bin: Option<PathBuf>,
}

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
                        tracing::info!(bin = ?g.bin, proj_data = ?c, "GDAL selected");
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

    pub fn with_proj_data(proj_data: Option<&str>) -> Gdal {
        let mut env = vec![
            ("PROJ_ONLY_BEST_DEFAULT".to_string(), "YES".to_string()),
            ("PROJ_NETWORK".to_string(), "OFF".to_string()),
            ("GDAL_TIFF_INTERNAL_MASK".to_string(), "YES".to_string()),
            ("GDAL_PAM_ENABLED".to_string(), "NO".to_string()),
            ("GDAL_CACHEMAX".to_string(), "512".to_string()),
        ];
        if let Some(p) = proj_data {
            env.push(("PROJ_DATA".to_string(), p.to_string()));
        }
        Gdal { env, bin: None }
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

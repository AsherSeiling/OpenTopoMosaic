//! histopo-qa: checks on clipped sheets and seams (see docs/specs/qa.md).
//! Failing sheets are quarantined (stage "qa"); seam failures are only reported.

use anyhow::{anyhow, bail, Context, Result};
use histopo_core::geom::densified_ring;
use histopo_core::report::{read_json, write_report};
use histopo_core::{ClippedSheet, Config, Gdal, Layout, Overrides, Plan, Quarantine, Sheet, TrueFootprint, TrueFootprints};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;

const EDGE_NAMES: [&str; 4] = ["N", "E", "S", "W"];

/// Bump when QA semantics change (part of the cache hash, so `--resume` re-checks).
/// 2: seam window searches +-`SEAM_SEARCH_M` across the edge (was +-4 px, which capped any gap/overlap
///    at 8 px), and gaps bridged by gap-filler sheets are reported separately.
///    3: seams between sheets of different datums are judged against the offset expected from their true
///    footprints (`core::footprint`): overlap is residual vs the expected overlap, gaps must be covered by
///    a filler, and lines where only one sheet reaches (the datum-shifted ends of an edge) are skipped.
///    4: a gap pixel counts as bridged when ANY other sheet of the layer (primary or filler) covers it, and
///    a measured overlap smaller than the expected one is not a failure (only excess overlap counts).
///    5: seams with a gap filler are measured too, along the stretch where both real neatline edges coincide
///    (same map datum) and the filler's fill region reaches the edge.
pub const QA_VERSION: u32 = 5;

/// A seam whose true footprints are expected to be offset by at least this many px is judged in
/// cross-datum mode; below it the plain same-datum rule applies.
pub const CROSS_DATUM_MIN_PX: f64 = 1.5;
/// Extra residual tolerance (px, ~20 m at z16) in cross-datum mode: the mean datum shift of a quad
/// differs by metres along its edge, and fillers leave sub-noise (<`MIN_SLIVER_WIDTH_DEG`) strips.
pub const CROSS_DATUM_TOL_PX: u32 = 8;

/// Seams are searched this far (metres) to each side of the shared neatline edge, enough to measure the
/// 100-300 m gaps/overlaps between quads of different datums.
pub const SEAM_SEARCH_M: f64 = 500.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetQa {
    pub scan_id: u64,
    pub band: String,
    pub map_name: String,
    pub collar_px: [u32; 4],
    pub neatline_found: [bool; 4],
    pub offset_px: f64,
    pub valid_fraction: f64,
    pub crs_ok: bool,
    pub passed: bool,
    pub accepted_override: bool,
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeamQa {
    pub epoch: String,
    pub band: String,
    pub a: u64,
    pub b: u64,
    pub edge: String,
    pub max_gap_px: u32,
    pub max_overlap_px: u32,
    /// Largest gap (px) that is closed by gap-filler sheets of the layer (not counted in `max_gap_px`).
    #[serde(default)]
    pub max_bridged_px: u32,
    /// Offset expected from the sheets' true footprints, px (gap positive, overlap negative); 0 for
    /// same-datum seams. When it is non-zero `max_overlap_px` is the residual overlap vs this value.
    #[serde(default)]
    pub expected_offset_px: f64,
    pub samples: usize,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerCov {
    pub epoch: String,
    pub band: String,
    pub coverage: f64,
    pub aoi_coverage: f64,
    pub publish: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaReport {
    pub sheets: Vec<SheetQa>,
    pub seams: Vec<SeamQa>,
    pub coverage: Vec<LayerCov>,
    pub sheets_checked: usize,
    pub sheets_failed: usize,
    pub sheets_quarantined: usize,
    pub seams_checked: usize,
    pub seams_failed: usize,
    pub seconds: f64,
    /// Sheets whose clipped intermediate was pruned after mosaicking. Their sheet results and
    /// the seams touching them are carried forward from the previous qa.json (not rechecked).
    #[serde(default)]
    pub sheets_pruned: usize,
    #[serde(default)]
    pub carried_forward: usize,
    /// Hash of `QaConfig` thresholds used for this report (invalidates cache on config change).
    #[serde(default)]
    pub qa_hash: String,
    /// Clipped-sheet input hashes (`scan_id -> ClippedSheet.hash`) for incremental QA reuse.
    #[serde(default)]
    pub sheet_hashes: std::collections::BTreeMap<u64, String>,
}

pub use histopo_core::model::QaPixelStats as PixelStats;

/// Pure analysis of one sheet's RGBA pixels (band-sequential, width*height per band).
pub fn analyze_pixels(rgba: &[u8], width: usize, height: usize, white: u8) -> PixelStats {
    histopo_core::model::analyze_rgba_bsq(rgba, width, height, white)
}

/// Parse `samples` and `lines` from an ENVI header.
fn envi_dims(hdr: &Path) -> Result<(usize, usize)> {
    let text = std::fs::read_to_string(hdr).with_context(|| format!("reading {}", hdr.display()))?;
    let (mut s, mut l) = (None, None);
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "samples" => s = v.trim().parse().ok(),
                "lines" => l = v.trim().parse().ok(),
                _ => {}
            }
        }
    }
    Ok((s.ok_or_else(|| anyhow!("no samples in ENVI header"))?, l.ok_or_else(|| anyhow!("no lines in ENVI header"))?))
}

/// RAII cleanup of an ENVI scratch pair.
struct Scratch(PathBuf);
impl Scratch {
    fn hdr(&self) -> PathBuf {
        self.0.with_extension("hdr")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.hdr());
        let mut aux = self.0.clone().into_os_string();
        aux.push(".aux.xml");
        let _ = std::fs::remove_file(aux);
    }
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

fn s(p: &Path) -> &std::ffi::OsStr {
    p.as_os_str()
}

/// Transform lon/lat points in `epsg` to EPSG:3857.
fn to_3857(gdal: &Gdal, epsg: u32, pts: &[[f64; 2]]) -> Result<Vec<[f64; 2]>> {
    let input: String = pts.iter().map(|p| format!("{:.9} {:.9}\n", p[0], p[1])).collect();
    let src = format!("EPSG:{epsg}");
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", src.as_str(), "-t_srs", "EPSG:3857", "-output_xy"], Some(&input))?;
    let res: Vec<[f64; 2]> = out
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some([it.next()?.parse().ok()?, it.next()?.parse().ok()?])
        })
        .collect();
    if res.len() != pts.len() {
        bail!("gdaltransform returned {} of {} points: {}", res.len(), pts.len(), out.trim());
    }
    Ok(res)
}

fn check_dir(layout: &Layout) -> Result<PathBuf> {
    let d = layout.scratch_dir();
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

pub fn check_sheet(gdal: &Gdal, cfg: &Config, layout: &Layout, sheet: &Sheet, clipped: &ClippedSheet) -> Result<SheetQa> {
    check_sheet_with(gdal, cfg, layout, sheet, clipped, None)
}

fn check_sheet_with(
    gdal: &Gdal,
    cfg: &Config,
    layout: &Layout,
    sheet: &Sheet,
    clipped: &ClippedSheet,
    projected_ring: Option<&[[f64; 2]]>,
) -> Result<SheetQa> {
    let id = sheet.scan_id;
    let st = if let Some(pre) = clipped.qa_stats.as_ref().filter(|s| s.white_threshold == cfg.qa.white_threshold) {
        pre.clone()
    } else {
        let (w, h) = (clipped.width as usize, clipped.height as usize);
        let src = PathBuf::from(&clipped.path);
        let rgba = match histopo_core::raster::read_rgba_bsq(&src) {
            Ok((tw, th, buf)) if tw == w && th == h => buf,
            _ => {
                let scratch = Scratch(check_dir(layout)?.join(format!("qa_{id}.bin")));
                gdal.run("gdal_translate", &[s(Path::new("-q")), s(Path::new("-of")), s(Path::new("ENVI")), s(Path::new("-ot")), s(Path::new("Byte")), s(Path::new("-co")), s(Path::new("INTERLEAVE=BSQ")), s(&src), s(&scratch.0)])?;
                std::fs::read(&scratch.0)?
            }
        };
        if rgba.len() != 4 * w * h {
            bail!("sheet {id}: raw size {} != 4*{w}*{h} (is the clipped file RGBA?)", rgba.len());
        }
        analyze_pixels(&rgba, w, h, cfg.qa.white_threshold)
    };

    let mut failures = Vec::new();
    // A gap-fill sheet is cut to its fill region: its alpha edge is a region boundary, not the
    // neatline, so collar residue / footprint offset / valid fraction against the full neatline
    // do not apply. It still needs valid pixels and a consistent CRS.
    let gap_fill = clipped.fill_region.as_ref();
    for i in 0..4 {
        if gap_fill.is_none() && st.collar_px[i] > cfg.qa.collar_max_px {
            failures.push(format!("collar {} {}px", EDGE_NAMES[i], st.collar_px[i]));
        }
    }

    let crs_ok = clipped.file_datum == sheet.catalog_datum();
    let epsg = sheet.catalog_datum().geographic_epsg().or_else(|| clipped.file_datum.geographic_epsg());
    let (mut offset_px, mut valid_fraction) = (0.0, 0.0);
    if let (Some(region), Some(_)) = (gap_fill, st.valid_bbox) {
        // Informational only: valid pixels vs the region's area (spherical mercator; datum shift ignored).
        let merc = |lon: f64, lat: f64| (6378137.0 * lon.to_radians(), 6378137.0 * (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln());
        let expected: f64 = region
            .rects
            .iter()
            .map(|r| {
                let (x0, y0) = merc(r[0], r[1]);
                let (x1, y1) = merc(r[2], r[3]);
                (x1 - x0) * (y1 - y0) / (clipped.res * clipped.res)
            })
            .sum();
        valid_fraction = if expected > 0.0 { (st.valid_count as f64 / expected).min(1.0) } else { 0.0 };
    } else if let (Some(epsg), Some(vb)) = (epsg, st.valid_bbox) {
        let owned;
        let t = match projected_ring {
            Some(r) => r,
            None => {
                let ring = densified_ring(&sheet.bounds, 25);
                owned = to_3857(gdal, epsg, &ring)?;
                owned.as_slice()
            }
        };
        let ex0 = t.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
        let ex1 = t.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
        let ey0 = t.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
        let ey1 = t.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
        let res = clipped.res;
        let e = clipped.extent;
        let vx0 = e[0] + vb[0] as f64 * res;
        let vx1 = e[0] + (vb[2] + 1) as f64 * res;
        let vy1 = e[3] - vb[1] as f64 * res;
        let vy0 = e[3] - (vb[3] + 1) as f64 * res;
        offset_px = [(vx0 - ex0), (vx1 - ex1), (vy0 - ey0), (vy1 - ey1)].iter().fold(0.0f64, |m, d| m.max(d.abs())) / res;
        let expected_px = (ex1 - ex0) * (ey1 - ey0) / (res * res);
        valid_fraction = st.valid_count as f64 / expected_px;
        if offset_px > cfg.qa.offset_max_px {
            failures.push(format!("offset {offset_px:.1}px"));
        }
        if valid_fraction < 0.98 {
            failures.push(format!("valid {valid_fraction:.2}"));
        }
    } else if st.valid_bbox.is_none() {
        failures.push("valid 0.00".to_string());
    }
    if !crs_ok {
        failures.push(format!("crs file {:?}, catalog {:?}", clipped.file_datum, sheet.catalog_datum()));
    }
    Ok(SheetQa {
        scan_id: id,
        band: clipped.band.clone(),
        map_name: sheet.map_name.clone(),
        collar_px: st.collar_px,
        neatline_found: st.neatline_found,
        offset_px,
        valid_fraction,
        crs_ok,
        passed: failures.is_empty(),
        accepted_override: false,
        failures,
    })
}

fn load_sidecar(layout: &Layout, plan: &Plan, id: u64) -> Option<ClippedSheet> {
    let band = plan.sheet_band.get(&id)?;
    let c: ClippedSheet = read_json(&layout.clipped_meta(band, id)).ok()?;
    Path::new(&c.path).exists().then_some(c)
}

fn pool(cfg: &Config) -> Result<rayon::ThreadPool> {
    Ok(rayon::ThreadPoolBuilder::new().num_threads(cfg.clip.effective_jobs().max(1)).build()?)
}

struct SeamJob<'a> {
    /// Index into the per-layer filler list.
    layer: usize,
    epoch: &'a str,
    band: &'a str,
    a: &'a Sheet,
    b: &'a Sheet,
    ew: bool,
    /// Expected gap (+) / overlap (-) in EPSG:3857 metres from the true footprints.
    expected_m: f64,
    /// Stretch of the shared edge to measure, (from, to) along it in map-datum degrees (latitudes for
    /// `ew`, longitudes otherwise): set for seams with a gap filler (`core::geom::filler_edge_stretch`),
    /// None = the whole shared edge.
    along: Option<(f64, f64)>,
}

/// Geographic end points `[p0, p1]` (map datum) of the part of the shared edge that `job` measures.
fn seam_edge_points(job_a: &Sheet, job_b: &Sheet, ew: bool, along: Option<(f64, f64)>) -> [[f64; 2]; 2] {
    let (ab, bb) = (job_a.bounds, job_b.bounds);
    if ew {
        let (s, n) = along.unwrap_or((ab.south.max(bb.south), ab.north.min(bb.north)));
        [[ab.east, s], [ab.east, n]]
    } else {
        let (w, e) = along.unwrap_or((ab.west.max(bb.west), ab.east.min(bb.east)));
        [[w, ab.north], [e, ab.north]]
    }
}

/// Expected gap (positive) or overlap (negative) in EPSG:3857 metres across a shared neatline edge,
/// from the two sheets' true (NAD83) footprints. `a` is the west (EW) or south (NS) sheet. Mercator x is
/// 111319.49 m/deg; y is stretched by 1/cos(lat).
pub fn expected_seam_offset_m(fa: &TrueFootprint, fb: &TrueFootprint, ew: bool, lat: f64) -> f64 {
    const M_PER_DEG: f64 = 111_319.490_793;
    if ew {
        (fb.shift[0] - fa.shift[0]) * M_PER_DEG
    } else {
        (fb.shift[1] - fa.shift[1]) * M_PER_DEG / lat.to_radians().cos()
    }
}

/// Extract the alpha band of `clipped` for a window; returns (cols, rows, bytes).
/// Uses direct padded tile-window TIFF decode whenever geometry is known, zero-padding out-of-bounds
/// edge pixels to match GDAL `-projwin` without spawning `gdal_translate` or scratch files.
fn read_alpha(gdal: &Gdal, scratch_dir: &Path, tag: &str, clipped: &ClippedSheet, win: [f64; 4]) -> Result<(usize, usize, Vec<u8>)> {
    let src = PathBuf::from(&clipped.path);
    if clipped.res > 0.0 && clipped.width > 0 && clipped.height > 0 {
        let x0 = ((win[0] - clipped.extent[0]) / clipped.res).round() as i64;
        let y0 = ((clipped.extent[3] - win[1]) / clipped.res).round() as i64;
        let x1 = ((win[2] - clipped.extent[0]) / clipped.res).round() as i64;
        let y1 = ((clipped.extent[3] - win[3]) / clipped.res).round() as i64;
        if x1 > x0 && y1 > y0 {
            let (ww, wh) = ((x1 - x0) as usize, (y1 - y0) as usize);
            if let Ok(alpha) = histopo_core::raster::read_alpha_window_padded(&src, x0, y0, ww, wh) {
                return Ok((ww, wh, alpha));
            }
        }
    }
    let sc = Scratch(scratch_dir.join(format!("{tag}.bin")));
    let wins: Vec<String> = win.iter().map(|v| format!("{v:.6}")).collect();
    let mut args: Vec<&std::ffi::OsStr> = ["-q", "-of", "ENVI", "-ot", "Byte", "-b", "4", "-projwin"].iter().map(|a| std::ffi::OsStr::new(*a)).collect();
    args.extend(wins.iter().map(|a| std::ffi::OsStr::new(a.as_str())));
    args.push(s(&src));
    args.push(s(&sc.0));
    gdal.run("gdal_translate", &args)?;
    let (c, r) = envi_dims(&sc.hdr())?;
    let bytes = std::fs::read(&sc.0)?;
    if bytes.len() != c * r {
        bail!("alpha window size mismatch");
    }
    Ok((c, r, bytes))
}

fn seam_one(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, job: &SeamJob, fillers: &[ClippedSheet], proj_pts: Option<[[f64; 2]; 2]>) -> Result<Option<SeamQa>> {
    let (Some(ca), Some(cb)) = (load_sidecar(layout, plan, job.a.scan_id), load_sidecar(layout, plan, job.b.scan_id)) else {
        return Ok(None);
    };
    if (ca.res - cb.res).abs() > 1e-9 {
        return Ok(None);
    }
    let Some(epsg) = job.a.catalog_datum().geographic_epsg().or_else(|| ca.file_datum.geographic_epsg()) else {
        return Ok(None);
    };
    let res = ca.res;
    let expected_px = job.expected_m / res;
    let mut sq = SeamQa {
        epoch: job.epoch.into(),
        band: job.band.into(),
        a: job.a.scan_id,
        b: job.b.scan_id,
        edge: if job.ew { "EW" } else { "NS" }.into(),
        max_gap_px: 0,
        max_overlap_px: 0,
        max_bridged_px: 0,
        expected_offset_px: expected_px,
        samples: 0,
        passed: true,
    };
    let cross = expected_px.abs() >= CROSS_DATUM_MIN_PX;
    let exp_ov = (-expected_px).max(0.0).round() as u32;
    let half = ((SEAM_SEARCH_M / res).ceil() as i64).max(4);
    // window in grid indices: [x_left, x_right, y_top, y_bottom) snapped to the -tap grid
    let (xl, xr, yt, yb);
    if job.ew {
        let t = match proj_pts {
            Some(p) => vec![p[0], p[1]],
            None => to_3857(gdal, epsg, &seam_edge_points(job.a, job.b, true, job.along))?,
        };
        let cbd = ((t[0][0] + t[1][0]) / 2.0 / res).round() as i64;
        xl = cbd - half;
        xr = cbd + half;
        yt = (t[0][1].max(t[1][1]) / res).floor() as i64 - 3;
        yb = (t[0][1].min(t[1][1]) / res).ceil() as i64 + 3;
    } else {
        let t = match proj_pts {
            Some(p) => vec![p[0], p[1]],
            None => to_3857(gdal, epsg, &seam_edge_points(job.a, job.b, false, job.along))?,
        };
        let rb = ((t[0][1] + t[1][1]) / 2.0 / res).round() as i64;
        yt = rb + half;
        yb = rb - half;
        xl = (t[0][0].min(t[1][0]) / res).ceil() as i64 + 3;
        xr = (t[0][0].max(t[1][0]) / res).floor() as i64 - 3;
    }
    if xr <= xl || yt <= yb {
        return Ok(Some(sq));
    }
    let win = [xl as f64 * res, yt as f64 * res, xr as f64 * res, yb as f64 * res];
    let dir = check_dir(layout)?;
    let tag = format!("qa_seam_{}_{}_{}_{}", sanitize(job.epoch), sanitize(job.band), job.a.scan_id, job.b.scan_id);
    let (c1, r1, da) = read_alpha(gdal, &dir, &format!("{tag}_a"), &ca, win)?;
    let (c2, r2, db) = read_alpha(gdal, &dir, &format!("{tag}_b"), &cb, win)?;
    if (c1, r1) != (c2, r2) {
        bail!("seam window mismatch between {} and {}", job.a.scan_id, job.b.scan_id);
    }
    // Any other sheet of the layer (fillers and third primaries) that reaches the window closes gaps
    // between the two sheets; only sheets whose extent intersects the window are read.
    let mut dfill = vec![0u8; c1 * r1];
    for (k, f) in fillers.iter().enumerate() {
        if f.scan_id == job.a.scan_id || f.scan_id == job.b.scan_id || f.res <= 0.0 || (f.res - res).abs() > 1e-9 || f.extent[0] >= win[2] || f.extent[2] <= win[0] || f.extent[1] >= win[1] || f.extent[3] <= win[3] {
            continue;
        }
        if let Ok((fc, fr, d)) = read_alpha(gdal, &dir, &format!("{tag}_f{k}"), f, win) {
            if (fc, fr) == (c1, r1) {
                for (o, v) in dfill.iter_mut().zip(d) {
                    *o |= v;
                }
            }
        }
    }
    // lines run across the boundary: `first` is the west (EW) or north (NS) sheet.
    let line = |d: &[u8], k: usize| -> Vec<u8> {
        if job.ew {
            d[k * c1..(k + 1) * c1].to_vec()
        } else {
            (0..r1).map(|row| d[row * c1 + k]).collect()
        }
    };
    let nlines = if job.ew { r1 } else { c1 };
    for k in 0..nlines {
        let (la, lb, lf) = (line(&da, k), line(&db, k), line(&dfill, k));
        let (first, second) = if job.ew { (&la, &lb) } else { (&lb, &la) };
        let a_last = first.iter().rposition(|&v| v > 0);
        let b_first = second.iter().position(|&v| v > 0);
        if a_last.is_none() && b_first.is_none() {
            continue;
        }
        // Cross-datum: lines reached by only one sheet are the datum-shifted ends of the edge, not a seam.
        if cross && (a_last.is_none() || b_first.is_none()) {
            continue;
        }
        sq.samples += 1;
        let start = a_last.map_or(0, |i| i + 1);
        let end = b_first.unwrap_or(first.len());
        let raw_gap = end.saturating_sub(start) as u32;
        // Pixels of the gap that a filler sheet covers are bridged, not missing.
        let gap = if start < end { lf[start..end].iter().filter(|&&v| v == 0).count() as u32 } else { 0 };
        sq.max_bridged_px = sq.max_bridged_px.max(raw_gap - gap);
        let overlap = first.iter().zip(second.iter()).filter(|(x, y)| **x > 0 && **y > 0).count() as u32;
        sq.max_gap_px = sq.max_gap_px.max(gap);
        // Cross-datum overlap is expected (the top sheet paints over): only the excess counts. A smaller
        // overlap leaves a strip that shows up (and is judged) as gap unless another sheet covers it.
        let ov = if cross && exp_ov > 0 { overlap.saturating_sub(exp_ov) } else { overlap };
        sq.max_overlap_px = sq.max_overlap_px.max(ov);
    }
    let tol = cfg.qa.seam_max_px + if cross { CROSS_DATUM_TOL_PX } else { 0 };
    sq.passed = sq.max_gap_px <= tol && sq.max_overlap_px <= tol;
    Ok(Some(sq))
}

pub fn check_seams(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan) -> Result<Vec<SeamQa>> {
    let sheets: Vec<Sheet> = plan.sheets.values().cloned().collect();
    check_seams_with(gdal, cfg, layout, plan, &TrueFootprints::compute(gdal, &sheets))
}

/// `check_seams` with explicit true footprints (tests inject translated ones).
pub fn check_seams_with(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, fps: &TrueFootprints) -> Result<Vec<SeamQa>> {
    let mut unused = 0usize;
    check_seams_cached(gdal, cfg, layout, plan, fps, None, &Default::default(), &mut unused)
}

#[allow(clippy::too_many_arguments)]
fn check_seams_cached(
    gdal: &Gdal,
    cfg: &Config,
    layout: &Layout,
    plan: &Plan,
    fps: &TrueFootprints,
    previous: Option<&QaReport>,
    reused_ids: &std::collections::BTreeSet<u64>,
    carried: &mut usize,
) -> Result<Vec<SeamQa>> {
    let quarantine = Quarantine::load(layout);
    let mut jobs = Vec::new();
    let mut out = Vec::new();
    let mut layer_fillers: Vec<Vec<ClippedSheet>> = Vec::new();
    for layer in plan.layers.iter().filter(|l| l.publish) {
        let mut ids: Vec<u64> = layer.sheets.clone();
        ids.sort_unstable();
        ids.dedup();
        layer_fillers.push(
            ids.iter()
                .filter(|id| !quarantine.contains(**id))
                .filter_map(|id| load_sidecar(layout, plan, *id))
                .collect(),
        );
        let layer_idx = layer_fillers.len() - 1;
        // Gap-fill sheets (cut to a fill region) have a neatline edge only where the region reaches it:
        // their seams are measured along that stretch (`filler_edge_stretch`).
        let usable: Vec<(&Sheet, Option<histopo_core::FillRegion>)> = ids
            .iter()
            .filter(|id| !quarantine.contains(**id))
            .filter_map(|id| plan.sheets.get(id))
            .filter_map(|sh| load_sidecar(layout, plan, sh.scan_id).map(|c| (sh, c.fill_region)))
            .collect();
        for (x, rx) in &usable {
            for (y, ry) in &usable {
                if x.scan_id == y.scan_id {
                    continue;
                }
                let (xb, yb) = (x.bounds, y.bounds);
                let lat_ov = xb.north.min(yb.north) - xb.south.max(yb.south) > 1e-9;
                let lon_ov = xb.east.min(yb.east) - xb.west.max(yb.west) > 1e-9;
                let edge = if (xb.east - yb.west).abs() < 1e-7 && lat_ov {
                    Some(("EW", true))
                } else if (xb.north - yb.south).abs() < 1e-7 && lon_ov {
                    Some(("NS", false))
                } else {
                    None
                };
                if let Some((edge_str, ew)) = edge {
                    if reused_ids.contains(&x.scan_id) && reused_ids.contains(&y.scan_id) {
                        if let Some(prev_seam) = previous.and_then(|p| {
                            p.seams.iter().find(|s| s.epoch == layer.epoch && s.band == layer.band && s.a == x.scan_id && s.b == y.scan_id && s.edge == edge_str)
                        }) {
                            out.push(prev_seam.clone());
                            *carried += 1;
                            continue;
                        }
                    }
                    let mut along = None;
                    if rx.is_some() || ry.is_some() {
                        match histopo_core::geom::filler_edge_stretch(x, y, ew, rx.as_ref(), ry.as_ref()) {
                            Some(st) => along = Some(st),
                            None => continue,
                        }
                    }
                    let expected_m = expected_seam_offset_m(&fps.get(x), &fps.get(y), ew, (xb.south + xb.north) / 2.0);
                    jobs.push(SeamJob { layer: layer_idx, epoch: &layer.epoch, band: &layer.band, a: x, b: y, ew, expected_m, along });
                }
            }
        }
    }
    // Batch all seam endpoint reprojections once per EPSG instead of spawning gdaltransform per seam.
    type SeamPointBatch = Vec<(usize, [f64; 2], [f64; 2])>;
    let mut preprojected: Vec<Option<[[f64; 2]; 2]>> = vec![None; jobs.len()];
    let mut by_epsg: std::collections::BTreeMap<u32, SeamPointBatch> = std::collections::BTreeMap::new();
    for (idx, j) in jobs.iter().enumerate() {
        let Some(ca) = load_sidecar(layout, plan, j.a.scan_id) else { continue };
        let Some(epsg) = j.a.catalog_datum().geographic_epsg().or_else(|| ca.file_datum.geographic_epsg()) else { continue };
        let pts = seam_edge_points(j.a, j.b, j.ew, j.along);
        by_epsg.entry(epsg).or_default().push((idx, pts[0], pts[1]));
    }
    for (epsg, items) in by_epsg {
        let mut pts = Vec::with_capacity(items.len() * 2);
        for &(_, p0, p1) in &items {
            pts.push(p0);
            pts.push(p1);
        }
        if let Ok(out_pts) = to_3857(gdal, epsg, &pts) {
            if out_pts.len() == items.len() * 2 {
                for (k, &(idx, _, _)) in items.iter().enumerate() {
                    preprojected[idx] = Some([out_pts[2 * k], out_pts[2 * k + 1]]);
                }
            }
        }
    }
    let results: Vec<Result<Option<SeamQa>>> = pool(cfg)?.install(|| {
        jobs.par_iter()
            .enumerate()
            .map(|(i, j)| seam_one(gdal, cfg, layout, plan, j, &layer_fillers[j.layer], preprojected[i]))
            .collect()
    });
    for r in results {
        if let Some(sq) = r? {
            out.push(sq);
        }
    }
    Ok(out)
}

fn thumbnail(gdal: &Gdal, layout: &Layout, clipped: &ClippedSheet) -> Result<()> {
    std::fs::create_dir_all(layout.quarantine_dir())?;
    let out = layout.quarantine_dir().join(format!("{}.png", clipped.scan_id));
    let src = PathBuf::from(&clipped.path);
    let args: Vec<&std::ffi::OsStr> = ["-q", "-of", "PNG", "-outsize", "512", "0", "-b", "1", "-b", "2", "-b", "3"]
        .iter()
        .map(|a| std::ffi::OsStr::new(*a))
        .chain([s(&src), s(&out)])
        .collect();
    gdal.run("gdal_translate", &args)?;
    let mut aux = out.into_os_string();
    aux.push(".aux.xml");
    let _ = std::fs::remove_file(aux);
    Ok(())
}

/// Everything: sheet checks, seams, coverage copy, quarantine, thumbnails, reports/qa.json.
/// Unchanged clipped sheets (matching `ClippedSheet.hash` and `QaConfig`) are carried forward
/// from `previous` `qa.json` without re-reading the raster.
pub fn run_qa(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides) -> Result<QaReport> {
    let t0 = Instant::now();
    let previous: Option<QaReport> = read_json(&layout.report("qa")).ok();
    let qa_hash = histopo_core::hash::hash_json(&(cfg.qa.white_threshold, cfg.qa.collar_max_px, cfg.qa.offset_max_px, cfg.qa.seam_max_px, QA_VERSION));
    let cache_valid = previous.as_ref().is_some_and(|p| p.qa_hash == qa_hash);
    let prev_sheets: std::collections::BTreeMap<u64, SheetQa> = if cache_valid {
        previous.as_ref().map(|p| p.sheets.iter().map(|s| (s.scan_id, s.clone())).collect()).unwrap_or_default()
    } else {
        Default::default()
    };
    let prev_hashes: std::collections::BTreeMap<u64, String> = if cache_valid {
        previous.as_ref().map(|p| p.sheet_hashes.clone()).unwrap_or_default()
    } else {
        Default::default()
    };

    let mut quarantine = Quarantine::load(layout);
    quarantine.clear_stage("qa");
    let pre_quarantined: std::collections::BTreeSet<u64> = quarantine.entries.iter().map(|e| e.scan_id).collect();
    let mut todo: Vec<(&Sheet, ClippedSheet)> = Vec::new();
    let mut sheets = Vec::new();
    let mut sheet_hashes = std::collections::BTreeMap::new();
    let mut reused_ids = std::collections::BTreeSet::new();
    let mut carried = 0usize;
    let mut quarantined = 0usize;

    for sh in plan.sheets.values().filter(|sh| !pre_quarantined.contains(&sh.scan_id)) {
        let Some(c) = load_sidecar(layout, plan, sh.scan_id) else { continue };
        sheet_hashes.insert(sh.scan_id, c.hash.clone());
        if let Some(pq) = prev_sheets.get(&sh.scan_id).filter(|pq| {
            prev_hashes.get(&sh.scan_id) == Some(&c.hash)
                && pq.crs_ok == (c.file_datum == sh.catalog_datum())
                && (pq.passed || pq.accepted_override == overrides.is_accepted(sh.scan_id))
        }) {
            if !pq.passed && !pq.accepted_override {
                let check = pq.failures.first().and_then(|f| f.split_whitespace().next()).unwrap_or("qa").to_string();
                quarantine.add(pq.scan_id, "qa", &check, pq.failures.join(", "));
                quarantined += 1;
            }
            reused_ids.insert(sh.scan_id);
            sheets.push(pq.clone());
            carried += 1;
        } else {
            todo.push((sh, c));
        }
    }

    // Batch all densified neatline rings once per EPSG instead of spawning gdaltransform per sheet.
    type RingBatchMap = std::collections::BTreeMap<u32, Vec<(usize, Vec<[f64; 2]>)>>;
    let mut pre_rings: Vec<Option<Vec<[f64; 2]>>> = vec![None; todo.len()];
    let mut ring_batches: RingBatchMap = std::collections::BTreeMap::new();
    for (idx, (sh, c)) in todo.iter().enumerate() {
        if let Some(epsg) = sh.catalog_datum().geographic_epsg().or_else(|| c.file_datum.geographic_epsg()) {
            ring_batches.entry(epsg).or_default().push((idx, densified_ring(&sh.bounds, 25)));
        }
    }
    for (epsg, items) in ring_batches {
        let mut flat = Vec::with_capacity(items.len() * 100);
        for (_, r) in &items {
            flat.extend_from_slice(r);
        }
        if let Ok(out_pts) = to_3857(gdal, epsg, &flat) {
            let mut off = 0usize;
            for (idx, r) in items {
                let len = r.len();
                if off + len <= out_pts.len() {
                    pre_rings[idx] = Some(out_pts[off..off + len].to_vec());
                }
                off += len;
            }
        }
    }

    let checked: Vec<(SheetQa, ClippedSheet)> = pool(cfg)?.install(|| {
        todo.par_iter()
            .enumerate()
            .map(|(idx, (sh, c))| {
                let mut q = check_sheet_with(gdal, cfg, layout, sh, c, pre_rings[idx].as_deref()).unwrap_or_else(|e| SheetQa {
                    scan_id: sh.scan_id,
                    band: c.band.clone(),
                    map_name: sh.map_name.clone(),
                    collar_px: [0; 4],
                    neatline_found: [false; 4],
                    offset_px: 0.0,
                    valid_fraction: 0.0,
                    crs_ok: true,
                    passed: false,
                    accepted_override: false,
                    failures: vec![format!("error {e:#}")],
                });
                q.accepted_override = !q.passed && overrides.is_accepted(q.scan_id);
                (q, c.clone())
            })
            .collect()
    });
    for (q, c) in checked {
        if !q.passed && !q.accepted_override {
            let check = q.failures.first().and_then(|f| f.split_whitespace().next()).unwrap_or("qa").to_string();
            quarantine.add(q.scan_id, "qa", &check, q.failures.join(", "));
            quarantined += 1;
            if let Err(e) = thumbnail(gdal, layout, &c) {
                tracing::warn!("thumbnail for {} failed: {e:#}", q.scan_id);
            }
        }
        sheets.push(q);
    }
    quarantine.save(layout)?;
    let fps = TrueFootprints::compute(gdal, &plan.sheets.values().cloned().collect::<Vec<_>>());
    let mut seams = check_seams_cached(gdal, cfg, layout, plan, &fps, if cache_valid { previous.as_ref() } else { None }, &reused_ids, &mut carried)?;
    // Pruned sheets: carry their previous results forward.
    let pruned: std::collections::BTreeSet<u64> = plan
        .sheet_band
        .iter()
        .filter(|(id, band)| {
            read_json::<ClippedSheet>(&layout.clipped_meta(band, **id)).is_ok_and(|c| c.pruned && !Path::new(&c.path).exists())
        })
        .map(|(id, _)| *id)
        .collect();
    if let Some(prev) = previous.filter(|_| !pruned.is_empty()) {
        let fresh: std::collections::BTreeSet<u64> = sheets.iter().map(|x: &SheetQa| x.scan_id).collect();
        for q in prev.sheets.into_iter().filter(|q| pruned.contains(&q.scan_id) && !fresh.contains(&q.scan_id)) {
            if let Some(h) = prev.sheet_hashes.get(&q.scan_id) {
                sheet_hashes.insert(q.scan_id, h.clone());
            }
            sheets.push(q);
            carried += 1;
        }
        for q in prev.seams.into_iter().filter(|q| pruned.contains(&q.a) || pruned.contains(&q.b)) {
            if !seams.iter().any(|x| x.epoch == q.epoch && x.band == q.band && x.a == q.a && x.b == q.b && x.edge == q.edge) {
                seams.push(q);
                carried += 1;
            }
        }
    }
    let report = QaReport {
        sheets_pruned: pruned.len(),
        carried_forward: carried,
        qa_hash,
        sheet_hashes,
        sheets_checked: sheets.len(),
        sheets_failed: sheets.iter().filter(|q| !q.passed).count(),
        sheets_quarantined: quarantined,
        seams_checked: seams.len(),
        seams_failed: seams.iter().filter(|q| !q.passed).count(),
        coverage: plan
            .layers
            .iter()
            .map(|l| LayerCov { epoch: l.epoch.clone(), band: l.band.clone(), coverage: l.coverage, aoi_coverage: l.aoi_coverage, publish: l.publish })
            .collect(),
        sheets,
        seams,
        seconds: t0.elapsed().as_secs_f64(),
    };
    write_report(layout, "qa", &report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build RGBA planes: white collar of `collar` px on W, then a dark line, then green interior.
    fn build(w: usize, h: usize, collar: usize, dark_at: Option<usize>, interior: [u8; 3]) -> Vec<u8> {
        let wh = w * h;
        let mut v = vec![0u8; 4 * wh];
        for row in 0..h {
            for col in 0..w {
                let p = row * w + col;
                let rgb = if col < collar {
                    [255; 3]
                } else if Some(col) == dark_at || col == w - 1 || row == 0 || row == h - 1 {
                    [0; 3]
                } else {
                    interior
                };
                v[p] = rgb[0];
                v[wh + p] = rgb[1];
                v[2 * wh + p] = rgb[2];
                v[3 * wh + p] = 255;
            }
        }
        v
    }

    #[test]
    fn clean_neatline_at_zero() {
        let v = build(30, 20, 0, Some(0), [60, 160, 60]);
        let st = analyze_pixels(&v, 30, 20, 235);
        assert_eq!(st.collar_px, [0, 0, 0, 0]);
        assert_eq!(st.neatline_found, [true; 4]);
        assert_eq!(st.valid_bbox, Some([0, 0, 29, 19]));
        assert_eq!(st.valid_count, 600);
    }

    #[test]
    fn white_strip_before_dark_line() {
        let v = build(30, 20, 3, Some(3), [60, 160, 60]);
        let st = analyze_pixels(&v, 30, 20, 235);
        assert_eq!(st.collar_px[3], 3);
        assert!(st.neatline_found[3]);
        assert_eq!(st.collar_px[0], 0);
    }

    #[test]
    fn white_interior_with_neatline() {
        let v = build(30, 20, 0, Some(0), [255, 255, 255]);
        let st = analyze_pixels(&v, 30, 20, 235);
        assert_eq!(st.collar_px, [0, 0, 0, 0]);
    }

    #[test]
    fn solid_white_without_neatline() {
        let v = build(30, 20, 4, None, [60, 160, 60]);
        let st = analyze_pixels(&v, 30, 20, 235);
        assert_eq!(st.collar_px[3], 4);
        assert!(!st.neatline_found[3]);
    }

    #[test]
    fn empty_alpha() {
        let v = vec![0u8; 4 * 6];
        let st = analyze_pixels(&v, 3, 2, 235);
        assert_eq!(st.valid_bbox, None);
        assert_eq!(st.valid_count, 0);
    }
}

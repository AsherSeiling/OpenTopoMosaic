//! Seams between adjacent sheets of one layer: find the shared neatline edges, measure each
//! seam on the colour-matched mosaic (printed-line residue, gaps, colour step across it) and
//! repair it. The neatline is printed straddling the sheet edge, so after clipping both halves
//! meet as a 2-3 px dark line. The repair replaces a narrow core around the detected line
//! centre with a linear blend of the pixels just outside it, written as a small patch raster
//! that sits on top of the sheets in the layer VRT. Neatlines are meridians/parallels, so in
//! EPSG:3857 every seam is a vertical or horizontal line.

use anyhow::{Context, Result};
use histopo_core::{Gdal, Sheet};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A shared edge: (sheet a, sheet b, 'V'|'H', end point 0, end point 1).
pub type SeamGeom = (u64, u64, char, [f64; 2], [f64; 2]);

/// Pixels read on each side of the seam line.
const HALF: i64 = 32;
/// Search the printed line within this many px of the computed edge.
const SEARCH: i64 = 4;
/// Segment length along the seam (px) for line detection and repair.
const CHUNK: usize = 128;
/// Widest repaired core half-width (px).
const MAX_CORE: usize = 4;
/// Max pixels to search outward on each side for an opaque anchor (bridges collar gaps).
const MAX_BRIDGE: usize = 8;
/// Half-width (px) for smooth local surface-step feathering across matching surface classes.
const FEATHER_W: usize = 24;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Seam {
    pub a: u64,
    pub b: u64,
    /// "V" (east-west neighbours, vertical line) or "H" (north-south neighbours).
    pub orient: String,
    /// End points in EPSG:3857.
    pub p0: [f64; 2],
    pub p1: [f64; 2],
    pub length_m: f64,
    /// Detected line centre minus computed edge (px, across the seam).
    pub line_offset_px: f64,
    /// Darkness of the printed line: side luminance minus core luminance (0-255).
    pub residue_before: f64,
    pub residue_after: f64,
    /// Worst segment after repair (segments of CHUNK px along the seam).
    #[serde(default)]
    pub residue_after_max: f64,
    /// Rows (or columns) along the seam with a transparent gap in the core.
    pub gap_rows: usize,
    /// Euclidean RGB distance between the paper colour on either side.
    pub color_step: f64,
    /// Core half-width repaired (px); 0 = measured only.
    pub fixed_px: i64,
    pub patch: Option<String>,
    /// Feature jog along the seam: shift (px) of sheet b's features relative to sheet a's
    /// where they cross the edge (median over segments; + = down for V seams, right for H).
    /// NaN when no segment had enough crossing features to measure.
    #[serde(default)]
    pub jog_px: f64,
    /// Segments that gave a confident jog measurement / mean peak correlation.
    #[serde(default)]
    pub jog_segments: usize,
    #[serde(default)]
    pub jog_corr: f64,
}

/// Shared edges between sheets (geographic, each sheet in its own datum: 7.5' neighbours
/// share corner coordinates).
pub fn find(sheets: &[&Sheet]) -> Vec<SeamGeom> {
    let eps = 1e-6;
    let mut out = Vec::new();
    for (i, a) in sheets.iter().enumerate() {
        for b in &sheets[i + 1..] {
            let (ab, bb) = (&a.bounds, &b.bounds);
            for (x, (l, r)) in [(ab.east, (a, b)), (ab.west, (b, a))] {
                let (lb, rb) = (&l.bounds, &r.bounds);
                if (lb.east - rb.west).abs() < eps && ((x - lb.east).abs() < eps) {
                    let (s, n) = (lb.south.max(rb.south), lb.north.min(rb.north));
                    if n - s > eps {
                        out.push((l.scan_id, r.scan_id, 'V', [x, s], [x, n]));
                    }
                }
            }
            for (y, (lo, hi)) in [(ab.north, (a, b)), (ab.south, (b, a))] {
                let (lb, hb) = (&lo.bounds, &hi.bounds);
                if (lb.north - hb.south).abs() < eps && ((y - lb.north).abs() < eps) {
                    let (w, e) = (lb.west.max(hb.west), lb.east.min(hb.east));
                    if e - w > eps {
                        out.push((lo.scan_id, hi.scan_id, 'H', [w, y], [e, y]));
                    }
                }
            }
            let _ = bb;
        }
    }
    out
}

/// As `find`, for a layer whose `regions` (scan_id -> fill region) mark its gap-filler sheets. Edges
/// between two primaries are unchanged. An edge that involves a filler is kept only along the stretch
/// where both real neatline edges coincide and the filler's region reaches the edge
/// (`histopo_core::geom::filler_edge_stretch`); the geometry is trimmed to that stretch.
pub fn find_with_fillers(sheets: &[&Sheet], regions: &BTreeMap<u64, &histopo_core::FillRegion>) -> Vec<SeamGeom> {
    let by_id: BTreeMap<u64, &Sheet> = sheets.iter().map(|s| (s.scan_id, *s)).collect();
    let mut out = Vec::new();
    for (a, b, o, g0, g1) in find(sheets) {
        let (ra, rb) = (regions.get(&a).copied(), regions.get(&b).copied());
        if ra.is_none() && rb.is_none() {
            out.push((a, b, o, g0, g1));
            continue;
        }
        let ew = o == 'V';
        let (Some(sa), Some(sb)) = (by_id.get(&a), by_id.get(&b)) else { continue };
        if let Some((from, to)) = histopo_core::geom::filler_edge_stretch(sa, sb, ew, ra, rb) {
            let (p0, p1) = if ew { ([g0[0], from], [g1[0], to]) } else { ([from, g0[1]], [to, g1[1]]) };
            out.push((a, b, o, p0, p1));
        }
    }
    out
}

/// Transform geographic points of one datum to EPSG:3857.
pub fn to_3857(gdal: &Gdal, epsg: u32, pts: &[[f64; 2]]) -> Result<Vec<[f64; 2]>> {
    let input: String = pts.iter().map(|p| format!("{} {}\n", p[0], p[1])).collect();
    let src = format!("EPSG:{epsg}");
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", src.as_str(), "-t_srs", "EPSG:3857", "-output_xy"], Some(&input))?;
    let v: Vec<[f64; 2]> = out
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().filter_map(|t| t.parse::<f64>().ok());
            Some([it.next()?, it.next()?])
        })
        .collect();
    anyhow::ensure!(v.len() == pts.len(), "gdaltransform returned {} of {} points", v.len(), pts.len());
    Ok(v)
}

/// Strip around a seam, transposed so the seam always runs down the rows ("V").
struct Strip {
    w: usize,
    h: usize,
    /// [band][row*w + col], 4 bands (RGBA).
    px: Vec<Vec<u8>>,
}

impl Strip {
    fn get(&self, b: usize, r: usize, c: usize) -> u8 {
        self.px[b][r * self.w + c]
    }
    fn set(&mut self, b: usize, r: usize, c: usize, v: u8) {
        let w = self.w;
        self.px[b][r * w + c] = v;
    }
    fn lum(&self, r: usize, c: usize) -> f64 {
        0.299 * self.get(0, r, c) as f64 + 0.587 * self.get(1, r, c) as f64 + 0.114 * self.get(2, r, c) as f64
    }
    /// Mean luminance per column over opaque pixels of `rows`.
    fn col_lum_rows(&self, rows: std::ops::Range<usize>) -> Vec<f64> {
        (0..self.w)
            .map(|c| {
                let (mut s, mut n) = (0.0, 0usize);
                for r in rows.clone() {
                    if self.get(3, r, c) == 255 {
                        s += self.lum(r, c);
                        n += 1;
                    }
                }
                if n == 0 {
                    f64::NAN
                } else {
                    s / n as f64
                }
            })
            .collect()
    }
}

/// Along-seam segment length (px) and largest shift searched for the feature jog.
const JOG_SEG: usize = 512;
const JOG_MAX: i64 = 16;

/// Mean luminance per row over columns `cols` (NaN where any pixel is transparent).
fn row_profile(s: &Strip, cols: std::ops::RangeInclusive<usize>) -> Vec<f64> {
    (0..s.h)
        .map(|r| {
            if cols.clone().any(|c| s.get(3, r, c) != 255) {
                return f64::NAN;
            }
            cols.clone().map(|c| s.lum(r, c)).sum::<f64>() / cols.clone().count() as f64
        })
        .collect()
}

/// Remove the slow trend (moving mean, 31 px) so only crossing features remain.
fn highpass(v: &[f64]) -> Vec<f64> {
    (0..v.len())
        .map(|i| {
            let (lo, hi) = (i.saturating_sub(15), (i + 16).min(v.len()));
            let w: Vec<f64> = v[lo..hi].iter().copied().filter(|x| x.is_finite()).collect();
            if w.is_empty() || !v[i].is_finite() {
                f64::NAN
            } else {
                v[i] - w.iter().sum::<f64>() / w.len() as f64
            }
        })
        .collect()
}

/// Edge matching (no external data): correlate the feature profile just left of the seam with
/// the one just right of it; the best shift per segment is the jog of features across the
/// edge. Returns (median jog px, confident segments, mean correlation).
fn jog(s: &Strip, centre: usize) -> (f64, usize, f64) {
    if centre < 9 || centre + 9 >= s.w {
        return (f64::NAN, 0, 0.0);
    }
    let a = highpass(&row_profile(s, centre - 7..=centre - 5));
    let b = highpass(&row_profile(s, centre + 5..=centre + 7));
    let mut found: Vec<(f64, f64)> = Vec::new();
    for start in (0..s.h).step_by(JOG_SEG) {
        let end = (start + JOG_SEG).min(s.h);
        let mut best = (0i64, f64::NEG_INFINITY);
        let mut scores = Vec::new();
        for k in -JOG_MAX..=JOG_MAX {
            let (mut sab, mut saa, mut sbb, mut n) = (0.0, 0.0, 0.0, 0usize);
            for (r, &x) in a.iter().enumerate().take(end).skip(start) {
                let rb = r as i64 + k;
                if rb < 0 || rb as usize >= s.h {
                    continue;
                }
                let y = b[rb as usize];
                if x.is_finite() && y.is_finite() {
                    sab += x * y;
                    saa += x * x;
                    sbb += y * y;
                    n += 1;
                }
            }
            // need real features (variance) on both sides, not paper noise
            if n < JOG_SEG / 3 || saa / (n as f64) < 30.0 || sbb / (n as f64) < 30.0 {
                continue;
            }
            let c = sab / (saa.sqrt() * sbb.sqrt());
            scores.push(c);
            if c > best.1 {
                best = (k, c);
            }
        }
        if best.1 >= 0.5 && best.0.abs() < JOG_MAX && scores.len() > 2 {
            found.push((best.0 as f64, best.1));
        }
    }
    if found.is_empty() {
        return (f64::NAN, 0, 0.0);
    }
    let mut ks: Vec<f64> = found.iter().map(|f| f.0).collect();
    ks.sort_by(f64::total_cmp);
    let corr = found.iter().map(|f| f.1).sum::<f64>() / found.len() as f64;
    (ks[ks.len() / 2], found.len(), corr)
}

fn residue(col: &[f64], centre: usize, r: usize) -> f64 {
    let core = (centre.saturating_sub(r)..=(centre + r).min(col.len() - 1)).map(|c| col[c]).filter(|v| v.is_finite()).fold(f64::INFINITY, f64::min);
    let side: Vec<f64> = (6..=16).flat_map(|d| [centre.checked_sub(d), Some(centre + d)]).flatten().filter(|&c| c < col.len()).map(|c| col[c]).filter(|v| v.is_finite()).collect();
    if side.is_empty() || !core.is_finite() {
        return 0.0;
    }
    (side.iter().sum::<f64>() / side.len() as f64 - core).max(0.0)
}

fn paper(s: &Strip, cols: std::ops::Range<usize>) -> Option<[f64; 3]> {
    let mut v: Vec<(f64, [u8; 3])> = Vec::new();
    for r in 0..s.h {
        for c in cols.clone() {
            if s.get(3, r, c) == 255 {
                v.push((s.lum(r, c), [s.get(0, r, c), s.get(1, r, c), s.get(2, r, c)]));
            }
        }
    }
    if v.len() < 50 {
        return None;
    }
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    let top = &v[..v.len() / 4]; // brightest quarter = paper
    let n = top.len() as f64;
    Some([0, 1, 2].map(|k| top.iter().map(|p| p.1[k] as f64).sum::<f64>() / n))
}

/// Measure (and, with `fix_px > 0`, repair) one seam. `geo` = layer VRT geotransform.
#[allow(clippy::too_many_arguments)]
pub fn process(gdal: &Gdal, vrt: &Path, size: (i64, i64), gt: [f64; 6], seam: SeamGeom, fix_px: i64, dir: &Path) -> Result<Seam> {
    process_with(gdal, vrt, size, gt, seam, fix_px, dir, false)
}

/// Compose `[xoff..xoff+xs, yoff..yoff+ys]` directly from plain GeoTIFF inputs via `tiff` window
/// decoding when every input overlapping the window is a north-up `-tap`-aligned RGBA TIFF, or (with
/// `cog`) a mosaic GoogleMapsCompatible JPEG COG decoded by `crate::cog::read_rgba_window`.
#[allow(clippy::too_many_arguments)]
fn read_window_direct(sources: &[(PathBuf, [f64; 4])], fields: &[Option<std::sync::Arc<crate::harmonize::Field>>], cog: bool, gt: [f64; 6], xoff: i64, yoff: i64, xs: i64, ys: i64) -> Option<Vec<u8>> {
    if sources.is_empty() || gt[1] <= 0.0 || gt[5] >= 0.0 || xs <= 0 || ys <= 0 {
        return None;
    }
    let rx = gt[1];
    let ry = -gt[5];
    let (rw, rh) = (xs as usize, ys as usize);
    let n = rw * rh;
    let wx0 = gt[0] + xoff as f64 * rx;
    let wx1 = wx0 + rw as f64 * rx;
    let wy1 = gt[3] - yoff as f64 * ry;
    let wy0 = wy1 - rh as f64 * ry;

    let mut out = vec![0u8; 4 * n];
    let mut hits = 0usize;
    for (si_idx, (src, ext)) in sources.iter().enumerate() {
        let ix0 = wx0.max(ext[0]);
        let ix1 = wx1.min(ext[2]);
        let iy0 = wy0.max(ext[1]);
        let iy1 = wy1.min(ext[3]);
        if ix1 - ix0 <= rx * 0.5 || iy1 - iy0 <= ry * 0.5 {
            continue;
        }
        let sx0 = ((ix0 - ext[0]) / rx).round() as isize;
        let sy0 = ((ext[3] - iy1) / ry).round() as isize;
        let dx0 = ((ix0 - wx0) / rx).round() as isize;
        let dy0 = ((wy1 - iy1) / ry).round() as isize;
        let cw = ((ix1 - ix0) / rx).round() as isize;
        let ch = ((iy1 - iy0) / ry).round() as isize;
        if sx0 < 0 || sy0 < 0 || dx0 < 0 || dy0 < 0 || cw <= 0 || ch <= 0 {
            return None;
        }
        let (dx0, dy0, cw, ch) = (dx0 as usize, dy0 as usize, cw as usize, ch as usize);
        if dx0 + cw > rw || dy0 + ch > rh {
            return None;
        }
        let sub = if cog {
            crate::cog::read_rgba_window(src, sx0 as i64, sy0 as i64, cw, ch).ok()?
        } else {
            histopo_core::raster::read_rgba_window_bsq(src, sx0 as usize, sy0 as usize, cw, ch).ok()?
        };
        let mut sub = sub;
        if let Some(Some(f)) = fields.get(si_idx) {
            f.apply_bsq(&mut sub, sx0 as usize, sy0 as usize, cw, ch, ((ext[2] - ext[0]) / rx).round() as usize, ((ext[3] - ext[1]) / ry).round() as usize);
        }
        let sn = cw * ch;
        for yy in 0..ch {
            for xx in 0..cw {
                let si = yy * cw + xx;
                let a = sub[3 * sn + si];
                if a > 0 {
                    let di = (dy0 + yy) * rw + (dx0 + xx);
                    out[di] = sub[si];
                    out[n + di] = sub[sn + si];
                    out[2 * n + di] = sub[2 * sn + si];
                    out[3 * n + di] = a;
                }
            }
        }
        hits += 1;
    }
    (hits > 0).then_some(out)
}

/// Same as `process`, optionally reading directly from plain `.tif` sources and writing an internal-mask GeoTIFF.
#[allow(clippy::too_many_arguments)]
pub fn process_with(
    gdal: &Gdal,
    vrt: &Path,
    size: (i64, i64),
    gt: [f64; 6],
    seam: SeamGeom,
    fix_px: i64,
    dir: &Path,
    internal_mask: bool,
) -> Result<Seam> {
    process_with_sources(gdal, vrt, &[], size, gt, seam, fix_px, dir, internal_mask)
}

/// Measure and optionally repair one seam, preferring in-process TIFF compositing over `sources` when available.
#[allow(clippy::too_many_arguments)]
pub fn process_with_sources(
    gdal: &Gdal,
    vrt: &Path,
    sources: &[(PathBuf, [f64; 4])],
    size: (i64, i64),
    gt: [f64; 6],
    seam: SeamGeom,
    fix_px: i64,
    dir: &Path,
    internal_mask: bool,
) -> Result<Seam> {
    process_inner(gdal, vrt, sources, &[], false, size, gt, seam, fix_px, dir, internal_mask)
}

/// As `process_with_sources`, with a colour harmonisation field per source (parallel to `sources`):
/// the seam is measured and repaired on the harmonised pixels, so the patch matches the
/// harmonised sheets it is composited over. `sources` must be non-empty (direct path only).
#[allow(clippy::too_many_arguments)]
pub fn process_with_sources_harm(
    gdal: &Gdal,
    vrt: &Path,
    sources: &[(PathBuf, [f64; 4])],
    fields: &[Option<std::sync::Arc<crate::harmonize::Field>>],
    size: (i64, i64),
    gt: [f64; 6],
    seam: SeamGeom,
    fix_px: i64,
    dir: &Path,
) -> Result<Seam> {
    process_inner(gdal, vrt, sources, fields, false, size, gt, seam, fix_px, dir, false)
}

/// Like `process_with_sources`, but `sources` are mosaic block COGs (GoogleMapsCompatible JPEG +
/// internal mask, `(path, [minx, miny, maxx, maxy])`) in the order they were given to `gdalbuildvrt`
/// (later = on top). Windows are decoded in-process; the seam patch is written in-process too, so
/// a cross-block seam spawns no GDAL process. Falls back to `gdal_translate` for the window read
/// when a source does not line up with the layer grid.
#[allow(clippy::too_many_arguments)]
pub fn process_with_cog_sources(
    gdal: &Gdal,
    vrt: &Path,
    cogs: &[(PathBuf, [f64; 4])],
    size: (i64, i64),
    gt: [f64; 6],
    seam: SeamGeom,
    fix_px: i64,
    dir: &Path,
) -> Result<Seam> {
    process_inner(gdal, vrt, cogs, &[], true, size, gt, seam, fix_px, dir, true)
}

#[allow(clippy::too_many_arguments)]
fn process_inner(
    gdal: &Gdal,
    vrt: &Path,
    sources: &[(PathBuf, [f64; 4])],
    fields: &[Option<std::sync::Arc<crate::harmonize::Field>>],
    cog_sources: bool,
    size: (i64, i64),
    gt: [f64; 6],
    seam: SeamGeom,
    fix_px: i64,
    dir: &Path,
    internal_mask: bool,
) -> Result<Seam> {
    let (a, b, orient, p0, p1) = seam;
    let to_px = |p: [f64; 2]| ((p[0] - gt[0]) / gt[1], (p[1] - gt[3]) / gt[5]);
    let (q0, q1) = (to_px(p0), to_px(p1));
    let vertical = orient == 'V';
    // window: across = HALF px each side of the mean line position; along = seam extent
    let across = if vertical { (q0.0 + q1.0) / 2.0 } else { (q0.1 + q1.1) / 2.0 };
    let (al0, al1) = if vertical { (q0.1.min(q1.1), q0.1.max(q1.1)) } else { (q0.0.min(q1.0), q0.0.max(q1.0)) };
    let c0 = (across.floor() as i64 - HALF).max(0);
    let c1 = (across.floor() as i64 + HALF + 1).min(if vertical { size.0 } else { size.1 });
    let a0 = (al0.ceil() as i64).max(0);
    let a1 = (al1.floor() as i64).min(if vertical { size.1 } else { size.0 });
    anyhow::ensure!(c1 - c0 > 2 * SEARCH + 4 && a1 - a0 > 10, "seam {a}/{b} outside the layer");
    let (xoff, yoff, xs, ys) = if vertical { (c0, a0, c1 - c0, a1 - a0) } else { (a0, c0, a1 - a0, c1 - c0) };
    std::fs::create_dir_all(dir)?;
    let stem = dir.join(format!("seam_{a}_{b}"));
    let bin = stem.with_extension("bin");
    let raw = if let Some(buf) = read_window_direct(sources, fields, cog_sources, gt, xoff, yoff, xs, ys) {
        buf
    } else {
        anyhow::ensure!(fields.iter().all(Option::is_none), "seam {a}/{b}: harmonised sources cannot be read directly (the VRT would be uncorrected)");
        let srcwin: Vec<String> = [xoff, yoff, xs, ys].iter().map(|v| v.to_string()).collect();
        let mut args: Vec<std::ffi::OsString> = ["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-b", "1", "-b", "2", "-b", "3", "-b", "4", "-srcwin"].iter().map(Into::into).collect();
        args.extend(srcwin.iter().map(Into::into));
        args.push(vrt.as_os_str().to_owned());
        args.push(bin.as_os_str().to_owned());
        gdal.run("gdal_translate", &args).with_context(|| format!("reading seam {a}/{b}"))?;
        std::fs::read(&bin)?
    };
    let (rw, rh) = (xs as usize, ys as usize);
    let n = rw * rh;
    anyhow::ensure!(raw.len() >= 4 * n, "short seam read");
    // transpose H seams so the seam runs down the rows
    let (w, h) = if vertical { (rw, rh) } else { (rh, rw) };
    let mut strip = Strip { w, h, px: vec![vec![0u8; n]; 4] };
    for band in 0..4 {
        for y in 0..rh {
            for x in 0..rw {
                let v = raw[band * n + y * rw + x];
                let (r, c) = if vertical { (y, x) } else { (x, y) };
                strip.set(band, r, c, v);
            }
        }
    }
    let edge = (across - c0 as f64).clamp(0.0, (w - 1) as f64);
    let length_m = ((p1[0] - p0[0]).powi(2) + (p1[1] - p0[1]).powi(2)).sqrt();
    let (mut out, patched_opt) = analyze_and_repair(&strip, a, b, orient, p0, p1, length_m, edge, fix_px);
    let Some((patched, fixed_px)) = patched_opt else {
        cleanup(&stem);
        return Ok(out);
    };
    // write the patch back in raster orientation with explicit ENVI header + georef
    let mut bytes = vec![0u8; 4 * n];
    for band in 0..4 {
        for y in 0..rh {
            for x in 0..rw {
                let (r, c) = if vertical { (y, x) } else { (x, y) };
                bytes[band * n + y * rw + x] = patched.get(band, r, c);
            }
        }
    }
    let ulx = gt[0] + xoff as f64 * gt[1];
    let uly = gt[3] + yoff as f64 * gt[5];
    let lrx = ulx + rw as f64 * gt[1];
    let lry = uly + rh as f64 * gt[5];
    let tif = if internal_mask { stem.with_extension("m.tif") } else { stem.with_extension("tif") };
    if internal_mask {
        // 3-band RGB + internal 1-bit mask + internal overviews, written in-process (GDAL's
        // translate + `gdaladdo -r average 2 4 8 16 32` equivalent).
        histopo_core::raster::write_rgb_mask_overviews_geotiff(&tif, rw, rh, &bytes, [ulx, lry, lrx, uly], &[2, 4, 8, 16, 32])
            .with_context(|| format!("writing seam patch {a}/{b}"))?;
        cleanup(&stem);
    } else {
        histopo_core::raster::write_rgba_bsq_geotiff(&tif, rw, rh, &bytes, [ulx, lry, lrx, uly])
            .with_context(|| format!("writing seam patch {a}/{b}"))?;
        cleanup(&stem);
    }
    out.fixed_px = fixed_px;
    out.patch = Some(tif.display().to_string());
    Ok(out)
}

fn paper_rows(s: &Strip, rows: std::ops::Range<usize>, cols: std::ops::Range<usize>) -> Option<[f64; 3]> {
    let mut v: Vec<(f64, [u8; 3])> = Vec::new();
    for r in rows {
        for c in cols.clone() {
            if s.get(3, r, c) == 255 {
                v.push((s.lum(r, c), [s.get(0, r, c), s.get(1, r, c), s.get(2, r, c)]));
            }
        }
    }
    if v.len() < 40 {
        return None;
    }
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Upper-middle band (60th..90th percentile luminance): excludes dark ink/contours and specular extrema.
    let lo = (v.len() * 60) / 100;
    let hi = ((v.len() * 90) / 100).max(lo + 1);
    let band = &v[lo..hi];
    let n = band.len() as f64;
    Some([0, 1, 2].map(|k| band.iter().map(|p| p.1[k] as f64).sum::<f64>() / n))
}

fn near_paper(c: [f64; 3]) -> bool {
    let lum = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    let hi = c[0].max(c[1]).max(c[2]);
    let lo = c[0].min(c[1]).min(c[2]);
    lum > 185.0 && (hi - lo) < 42.0
}

fn near_woodland(c: [f64; 3]) -> bool {
    let lum = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    lum > 150.0 && c[1] - c[2] > 8.0 && c[1] >= c[0] - 5.0
}

fn near_water(c: [f64; 3]) -> bool {
    let lum = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    lum > 140.0 && c[2] - c[0] > 10.0 && c[1] - c[0] > 6.0
}

fn same_surface_class(l: [f64; 3], r: [f64; 3]) -> bool {
    (near_paper(l) && near_paper(r)) || (near_woodland(l) && near_woodland(r)) || (near_water(l) && near_water(r))
}

fn opaque_anchors_left(s: &Strip, r: usize, cl: usize) -> Vec<usize> {
    let mut cols = Vec::with_capacity(2);
    let stop = cl.saturating_sub(MAX_BRIDGE);
    let mut c = cl;
    while c > stop && cols.len() < 2 {
        c -= 1;
        if s.get(3, r, c) == 255 {
            cols.push(c);
        }
    }
    cols
}

fn opaque_anchors_right(s: &Strip, r: usize, cr: usize) -> Vec<usize> {
    let mut cols = Vec::with_capacity(2);
    let stop = (cr + MAX_BRIDGE + 1).min(s.w);
    let mut c = cr + 1;
    while c < stop && cols.len() < 2 {
        if s.get(3, r, c) == 255 {
            cols.push(c);
        }
        c += 1;
    }
    cols
}

#[allow(clippy::too_many_arguments)]
fn analyze_and_repair(
    strip: &Strip,
    a: u64,
    b: u64,
    orient: char,
    p0: [f64; 2],
    p1: [f64; 2],
    length_m: f64,
    edge: f64,
    fix_px: i64,
) -> (Seam, Option<(Strip, i64)>) {
    let (w, h) = (strip.w, strip.h);
    let n = w * h;
    let lo = (edge.floor() as i64 - SEARCH).max(2) as usize;
    let hi = ((edge.floor() as i64 + SEARCH) as usize).min(w.saturating_sub(3));
    let r_meas = fix_px.max(2) as usize;
    let chunks: Vec<std::ops::Range<usize>> = (0..h).step_by(CHUNK).map(|s| s..(s + CHUNK).min(h)).collect();
    struct Seg {
        rows: std::ops::Range<usize>,
        centre: usize,
        residue: f64,
        cl: usize,
        cr: usize,
    }
    let fix = fix_px.max(0) as usize;
    let segs: Vec<Seg> = chunks
        .into_iter()
        .map(|rows| {
            let col = strip.col_lum_rows(rows.clone());
            let centre = (lo..=hi).filter(|&c| col[c].is_finite()).min_by(|&x, &y| col[x].total_cmp(&col[y])).unwrap_or((edge.round() as usize).clamp(lo, hi));
            let res = residue(&col, centre, r_meas);
            let side = col[centre] + res;
            let dark: Vec<usize> = (lo..=hi).filter(|&c| res > 8.0 && col[c].is_finite() && col[c] < side - 0.35 * res).collect();
            let mut cl = dark.iter().copied().min().unwrap_or(centre).min(centre.saturating_sub(fix)).saturating_sub(1).max(2);
            let mut cr = (dark.iter().copied().max().unwrap_or(centre).max(centre + fix) + 1).min(w - 3);
            if cr - cl > 2 * MAX_CORE + 2 {
                cl = cl.max(centre.saturating_sub(MAX_CORE + 1));
                cr = cr.min(centre + MAX_CORE + 1);
            }
            Seg { rows, centre, residue: res, cl, cr }
        })
        .collect();
    let mean = |v: &[f64]| if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 };
    let residue_before = mean(&segs.iter().map(|s| s.residue).collect::<Vec<_>>());
    let mut centres: Vec<usize> = segs.iter().map(|s| s.centre).collect();
    centres.sort_unstable();
    let centre = centres.get(centres.len() / 2).copied().unwrap_or(edge.round() as usize);
    let gap_rows = segs
        .iter()
        .map(|s| {
            s.rows
                .clone()
                .filter(|&r| (s.cl..=s.cr).any(|c| strip.get(3, r, c) == 0) && strip.get(3, r, s.cl - 1) == 255 && strip.get(3, r, s.cr + 1) == 255)
                .count()
        })
        .sum();
    let left = paper(strip, centre.saturating_sub(HALF as usize - 2)..centre.saturating_sub(6));
    let right = paper(strip, (centre + 7).min(w)..(centre + HALF as usize - 1).min(w));
    let color_step = match (left, right) {
        (Some(l), Some(r)) => (0..3).map(|k| (l[k] - r[k]).powi(2)).sum::<f64>().sqrt(),
        _ => f64::NAN,
    };
    let mut out = Seam {
        a,
        b,
        orient: orient.to_string(),
        p0,
        p1,
        length_m,
        line_offset_px: centre as f64 + 0.5 - edge,
        residue_before,
        residue_after: residue_before,
        residue_after_max: segs.iter().map(|s| s.residue).fold(0.0, f64::max),
        gap_rows,
        color_step,
        fixed_px: 0,
        patch: None,
        jog_px: f64::NAN,
        jog_segments: 0,
        jog_corr: 0.0,
    };
    (out.jog_px, out.jog_segments, out.jog_corr) = jog(strip, centre);
    if fix == 0 {
        return (out, None);
    }

    let mut patched = Strip { w, h, px: vec![vec![0u8; n]; 4] };
    // Smooth local per-segment surface feather across matching landcover (paper<->paper,
    // woodland<->woodland, water<->water), smoothed longitudinally along the seam.
    let global_df = match (left, right) {
        (Some(l), Some(r)) if color_step.is_finite() && (3.0..=45.0).contains(&color_step) && same_surface_class(l, r) => {
            Some([0, 1, 2].map(|k| ((r[k] - l[k]) * 0.5).clamp(-18.0, 18.0)))
        }
        _ => None,
    };
    let raw_seg_df: Vec<Option<[f64; 3]>> = segs
        .iter()
        .map(|s| {
            let ls = paper_rows(strip, s.rows.clone(), s.centre.saturating_sub(HALF as usize - 2)..s.centre.saturating_sub(6));
            let rs = paper_rows(strip, s.rows.clone(), (s.centre + 7).min(w)..(s.centre + HALF as usize - 1).min(w));
            match (ls, rs) {
                (Some(l), Some(r)) if same_surface_class(l, r) => {
                    let step = (0..3).map(|k| (l[k] - r[k]).powi(2)).sum::<f64>().sqrt();
                    (step.is_finite() && (2.5..=45.0).contains(&step)).then(|| [0, 1, 2].map(|k| ((r[k] - l[k]) * 0.5).clamp(-18.0, 18.0)))
                }
                _ => global_df,
            }
        })
        .collect();
    let seg_dfs: Vec<Option<[f64; 3]>> = (0..raw_seg_df.len())
        .map(|i| {
            let cur = raw_seg_df[i]?;
            let (mut acc, mut wt) = (cur.map(|v| v * 2.0), 2.0);
            if i > 0 {
                if let Some(prev) = raw_seg_df[i - 1] {
                    for k in 0..3 {
                        acc[k] += prev[k];
                    }
                    wt += 1.0;
                }
            }
            if i + 1 < raw_seg_df.len() {
                if let Some(next) = raw_seg_df[i + 1] {
                    for k in 0..3 {
                        acc[k] += next[k];
                    }
                    wt += 1.0;
                }
            }
            Some(acc.map(|v| v / wt))
        })
        .collect();

    for (seg_idx, s) in segs.iter().enumerate() {
        let feather_half = seg_dfs[seg_idx];
        for r in s.rows.clone() {
            // Expand per-row over transparent gap pixels near the seam, and tighten around row dark line.
            let mut rcl = s.cl;
            let mut rcr = s.cr;
            while rcl > lo && strip.get(3, r, rcl - 1) == 0 {
                rcl -= 1;
            }
            while rcr < hi && strip.get(3, r, rcr + 1) == 0 {
                rcr += 1;
            }
            let l_anc = opaque_anchors_left(strip, r, rcl);
            let r_anc = opaque_anchors_right(strip, r, rcr);
            if l_anc.is_empty() || r_anc.is_empty() {
                continue;
            }
            let l1 = l_anc[0];
            let r1 = r_anc[0];
            // Slanted feature check (contour/road crossing at an angle): find best row shift k in -2..=2.
            let best_k = {
                let l_rgb0 = [0, 1, 2].map(|b| strip.get(b, r, l1) as i32);
                let r_rgb0 = [0, 1, 2].map(|b| strip.get(b, r, r1) as i32);
                let d0: i32 = (0..3).map(|b| (l_rgb0[b] - r_rgb0[b]).abs()).sum();
                let mut best = (0, d0);
                for k in [-2i64, -1, 1, 2] {
                    let rl = (r as i64 - k).clamp(0, h as i64 - 1) as usize;
                    let rr = (r as i64 + k).clamp(0, h as i64 - 1) as usize;
                    if strip.get(3, rl, l1) == 255 && strip.get(3, rr, r1) == 255 {
                        let dk: i32 = (0..3).map(|b| (strip.get(b, rl, l1) as i32 - strip.get(b, rr, r1) as i32).abs()).sum();
                        if dk + 30 < best.1 && dk < 60 {
                            best = (k, dk);
                        }
                    }
                }
                if best.1 + 30 < d0 { best.0 } else { 0 }
            };
            let rl = (r as i64 - best_k).clamp(0, h as i64 - 1) as usize;
            let rr = (r as i64 + best_k).clamp(0, h as i64 - 1) as usize;
            for band in 0..3 {
                let lv = l_anc.iter().map(|&c| strip.get(band, rl, c) as f64).sum::<f64>() / l_anc.len() as f64;
                let rv = r_anc.iter().map(|&c| strip.get(band, rr, c) as f64).sum::<f64>() / r_anc.len() as f64;
                for c in (l1 + 1)..r1 {
                    let t = (c - l1) as f64 / (r1 - l1) as f64;
                    patched.set(band, r, c, (lv + (rv - lv) * t).round().clamp(0.0, 255.0) as u8);
                }
            }
            for c in (l1 + 1)..r1 {
                patched.set(3, r, c, 255);
            }
            if let Some(df) = feather_half {
                let mut feather_col = |col: usize, sign: f64, fw: f64| {
                    if strip.get(3, r, col) == 255 && patched.get(3, r, col) == 0 {
                        let lum_w = (strip.lum(r, col) / 255.0).clamp(0.0, 1.0).powi(2);
                        for (band, &dval) in df.iter().enumerate() {
                            let v = (strip.get(band, r, col) as f64 + sign * dval * fw * lum_w).round().clamp(0.0, 255.0) as u8;
                            patched.set(band, r, col, v);
                        }
                        patched.set(3, r, col, 255);
                    }
                };
                for dist in 1..=FEATHER_W {
                    let t = dist as f64 / FEATHER_W as f64;
                    let fw = 0.5 * (1.0 + (std::f64::consts::PI * t).cos());
                    if let Some(lc) = l1.checked_sub(dist - 1) {
                        feather_col(lc, 1.0, fw);
                    }
                    let rc = r1 + dist - 1;
                    if rc < w {
                        feather_col(rc, -1.0, fw);
                    }
                }
            }
        }
    }

    let mut composite = Strip { w, h, px: strip.px.clone() };
    for r in 0..h {
        for c in 0..w {
            if patched.get(3, r, c) == 255 {
                for band in 0..4 {
                    composite.set(band, r, c, patched.get(band, r, c));
                }
            }
        }
    }
    let after: Vec<f64> = segs.iter().map(|s| residue(&composite.col_lum_rows(s.rows.clone()), s.centre, r_meas.max(s.centre - s.cl).max(s.cr - s.centre))).collect();
    out.residue_after = mean(&after);
    out.residue_after_max = after.iter().copied().fold(0.0, f64::max);
    let (cl, cr) = (segs.iter().map(|s| s.cl).min().unwrap_or(0), segs.iter().map(|s| s.cr).max().unwrap_or(0));
    (out, Some((patched, (cr - cl + 1) as i64)))
}

fn cleanup(stem: &Path) {
    for ext in ["bin", "hdr"] {
        let _ = std::fs::remove_file(stem.with_extension(ext));
    }
    let _ = std::fs::remove_file(PathBuf::from(format!("{}.bin.aux.xml", stem.display())));
}

/// Seams of one layer in EPSG:3857, batching `gdaltransform` once per geographic EPSG
/// (so 1,400+ seam endpoints resolve in 1-2 subprocesses instead of ~1,400).
pub fn locate(gdal: &Gdal, sheets: &BTreeMap<u64, Sheet>, ids: &[u64]) -> Result<Vec<SeamGeom>> {
    locate_with_fillers(gdal, sheets, ids, &BTreeMap::new())
}

/// As `locate`; `regions` marks the gap-filler sheets among `ids` (see `find_with_fillers`).
pub fn locate_with_fillers(gdal: &Gdal, sheets: &BTreeMap<u64, Sheet>, ids: &[u64], regions: &BTreeMap<u64, &histopo_core::FillRegion>) -> Result<Vec<SeamGeom>> {
    let list: Vec<&Sheet> = ids.iter().filter_map(|id| sheets.get(id)).collect();
    let found = find_with_fillers(&list, regions);
    if found.is_empty() {
        return Ok(vec![]);
    }
    type EpsgSlot = Option<(u32, usize)>;
    let mut per_epsg: BTreeMap<u32, Vec<[f64; 2]>> = BTreeMap::new();
    let mut lookup: Vec<(usize, EpsgSlot, EpsgSlot)> = Vec::with_capacity(found.len());
    for (idx, &(a, b, _, g0, g1)) in found.iter().enumerate() {
        let mut push_epsg = |id: u64| -> Option<(u32, usize)> {
            let epsg = sheets.get(&id).and_then(|s| s.catalog_datum().geographic_epsg())?;
            let pts = per_epsg.entry(epsg).or_default();
            let pos = pts.len();
            pts.push(g0);
            pts.push(g1);
            Some((epsg, pos))
        };
        lookup.push((idx, push_epsg(a), push_epsg(b)));
    }
    let mut transformed: BTreeMap<u32, Vec<[f64; 2]>> = BTreeMap::new();
    for (epsg, pts) in per_epsg {
        transformed.insert(epsg, to_3857(gdal, epsg, &pts)?);
    }
    let mut out = Vec::with_capacity(found.len());
    for (idx, ka, kb) in lookup {
        let (a, b, o, _, _) = found[idx];
        let mut acc = [[0.0; 2]; 2];
        let mut k = 0.0;
        for (epsg, pos) in [ka, kb].into_iter().flatten() {
            let v = &transformed[&epsg];
            for i in 0..2 {
                acc[i][0] += v[pos + i][0];
                acc[i][1] += v[pos + i][1];
            }
            k += 1.0;
        }
        if k > 0.0 {
            out.push((a, b, o, [acc[0][0] / k, acc[0][1] / k], [acc[1][0] / k, acc[1][1] / k]));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod jog_tests {
    use super::*;

    #[test]
    fn measures_feature_jog() {
        // vertical seam at col 24; dark horizontal features every ~37 px, shifted 5 px on the right
        let (w, h) = (49usize, 1024usize);
        let mut s = Strip { w, h, px: vec![vec![255u8; w * h]; 4] };
        for r in 0..h {
            for c in 0..w {
                let rr = if c > 24 { r as i64 - 5 } else { r as i64 };
                let dark = rr >= 0 && (rr % 37 < 2 || rr % 101 < 3);
                for b in 0..3 {
                    s.set(b, r, c, if dark { 90 } else { 240 });
                }
            }
        }
        let (j, n, c) = jog(&s, 24);
        assert_eq!(j, 5.0, "jog {j} segs {n} corr {c}");
        assert!(n >= 1 && c > 0.8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use histopo_core::Bounds;

    fn sheet(id: u64, w: f64, s: f64) -> Sheet {
        Sheet {
            scan_id: id,
            map_name: String::new(),
            state: String::new(),
            scale: 24000,
            bounds: Bounds { west: w, south: s, east: w + 0.125, north: s + 0.125 },
            date_on_map: Some(1950),
            imprint_year: None,
            datum: "NAD27".into(),
            projection: String::new(),
            print_release: "Standard".into(),
            publishers: String::new(),
            grid_size: "7.5 X 7.5 Minute".into(),
            geotiff_url: String::new(),
            variations: String::new(),
        }
    }

    #[test]
    fn finds_shared_edges() {
        let (a, b, c) = (sheet(1, -85.5, 36.0), sheet(2, -85.375, 36.0), sheet(3, -85.5, 36.125));
        let d = sheet(4, -85.0, 36.0); // not adjacent
        let s = find(&[&a, &b, &c, &d]);
        assert_eq!(s.len(), 2);
        assert!(s.iter().any(|x| x.0 == 1 && x.1 == 2 && x.2 == 'V'));
        assert!(s.iter().any(|x| x.0 == 1 && x.1 == 3 && x.2 == 'H'));
    }

    #[test]
    fn filler_seams_follow_the_coincident_neatline_stretch() {
        use histopo_core::FillRegion;
        let mut a = sheet(1, -85.5, 36.0);
        let mut f = sheet(2, -85.375, 36.0); // filler east of a, same datum
        let mut g = sheet(3, -85.375, 36.125); // another filler, north of f
        for s in [&mut a, &mut f, &mut g] {
            s.datum = "NAD83".into();
        }
        // f's region touches its west neatline (x = -85.375) over lat 36.02..36.08 only.
        let rf = FillRegion { rects: vec![[-85.375, 36.02, -85.3, 36.08]] };
        // g's region stays off every neatline it shares with f (south edge y = 36.125 not reached).
        let rg = FillRegion { rects: vec![[-85.36, 36.13, -85.3, 36.2]] };
        let regions: BTreeMap<u64, &FillRegion> = [(2, &rf), (3, &rg)].into_iter().collect();
        let found = find_with_fillers(&[&a, &f, &g], &regions);
        let ab = found.iter().find(|s| s.0 == 1 && s.1 == 2).expect("primary-filler seam");
        assert_eq!(ab.2, 'V');
        assert_eq!((ab.3, ab.4), ([-85.375, 36.02], [-85.375, 36.08]), "trimmed to the stretch the region reaches");
        assert!(!found.iter().any(|s| s.1 == 3 || s.0 == 3), "a region boundary that is not the neatline is no seam: {found:?}");
        // Without regions (all primaries) the full shared edges are kept.
        assert_eq!(find_with_fillers(&[&a, &f, &g], &BTreeMap::new()), find(&[&a, &f, &g]));
        // A filler on another datum does not share a true edge.
        f.datum = "Old Hawaiian".into();
        assert!(find_with_fillers(&[&a, &f], &regions).is_empty());
    }

    #[test]
    fn residue_detects_dark_line() {
        let mut col = vec![230.0; 49];
        col[24] = 120.0;
        col[25] = 140.0;
        assert!(residue(&col, 24, 2) > 80.0);
        assert!(residue(&vec![230.0; 49], 24, 2) < 1.0);
    }

    #[test]
    fn repairs_transparent_gaps_and_feathers_paper_step() {
        let (w, h) = (49usize, 256usize);
        let mut s = Strip { w, h, px: vec![vec![255u8; w * h]; 4] };
        for r in 0..h {
            for c in 0..w {
                let left = c < 24;
                let gap = c == 24 || (r % 20 < 4 && (23..=25).contains(&c));
                let neat = !gap && (c == 23 || c == 25);
                if gap {
                    s.set(3, r, c, 0);
                } else if neat {
                    for b in 0..3 {
                        s.set(b, r, c, 40);
                    }
                } else if left {
                    s.set(0, r, c, 248);
                    s.set(1, r, c, 248);
                    s.set(2, r, c, 232);
                } else {
                    s.set(0, r, c, 238);
                    s.set(1, r, c, 240);
                    s.set(2, r, c, 242);
                }
            }
        }
        let (seam, patched) = analyze_and_repair(&s, 1, 2, 'V', [0.0, 0.0], [0.0, 100.0], 100.0, 24.0, 2);
        let (patched, fixed_px) = patched.expect("patch generated");
        assert!(fixed_px > 0);
        assert!(seam.residue_after < 10.0, "residue_after {}", seam.residue_after);
        assert!(seam.residue_after_max < 15.0, "residue_after_max {}", seam.residue_after_max);
        // Every transparent gap pixel across the seam core is bridged cleanly.
        assert!((0..h).all(|r| patched.get(3, r, 24) == 255));
        // Local paper-step feather pulls adjacent blue channel toward the midpoint without clipping black ink.
        assert!(patched.get(2, 100, 20) > 232);
    }
}

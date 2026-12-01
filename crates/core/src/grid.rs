//! Printed grid-line removal. Later reprints of the 7.5' quads carry a full 1000 m UTM grid
//! (thin black lines across the map). The grid geometry is known from the sheet's datum and UTM
//! zone, so no image-wide search is needed: for every expected line, only a narrow strip along
//! it is read, the line is confirmed segment by segment (it must be consistently dark at a
//! steady offset), and only pixels that are a darker copy of the background colour (black
//! ink, which reads dark green over woodland) are replaced by a blend of the
//! pixels just beside it. Coloured features crossing the line (contours, roads, water, text)
//! keep their colour because the blend comes from their own pixels on both sides; pixels of
//! another colour on the line itself are never touched. Fixes are written as small patch rasters
//! (alpha only where replaced) that sit on top of the sheet in the layer VRT.

use anyhow::{Context, Result};
use crate::{ClippedSheet, Gdal, Sheet};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bump when detection or repair changes.
pub const GRID_VERSION: u32 = 3;
/// UTM grid spacing (m).
const SPACING: f64 = 1000.0;
/// Search the printed line within this many px of the computed position (datum, georef error).
const SEARCH: i64 = 14;
/// Segment length along the line (px) for detection.
const SEG: usize = 256;
/// Minimum mean darkness of the line against its sides in a segment (luminance levels).
const MIN_CONTRAST: f64 = 10.0;
/// Share of segments that must show the line for it to count.
const MIN_HIT_SHARE: f64 = 0.6;
/// Share of a sheet's expected lines that must be found before anything is changed.
const MIN_LINE_SHARE: f64 = 0.5;
/// Widest repaired core half-width (px).
const MAX_CORE: usize = 2;
/// Pixels darker than the sides by this much (and near-neutral) are line pixels.
const DARK: f64 = 18.0;
/// Fringe pixels beside the core: darker than the background by at least this much.
const FRINGE: f64 = 6.0;
/// A slanted fill end must be at least this much darker than the background (a feature).
const FEATURE: f64 = 25.0;
/// Feature ends on a slant must match within this (sum of channel differences).
const SLANT_MATCH: f64 = 60.0;
/// A slanted fill must beat straight-across by this much (sum of channel differences).
const SLANT_GAIN: f64 = 40.0;
/// A line pixel must match `background * (its luminance / background luminance)` within this
/// per channel (black ink over a colour); coloured features fail it.
const INK_TOL: f64 = 45.0;
/// Keep this far (px) from transparent pixels so seams/neatlines are left to the seam step.
const EDGE: usize = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GridLine {
    /// 'E' = line of constant easting (runs north-south), 'N' = constant northing.
    pub kind: char,
    /// Easting or northing (m).
    pub value: f64,
    pub segments: usize,
    pub hits: usize,
    /// Median detected offset from the computed position (px).
    pub offset_px: f64,
    pub contrast_before: f64,
    pub contrast_after: f64,
    pub fixed_px: usize,
    pub patch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SheetGrid {
    pub scan_id: u64,
    pub utm_epsg: u32,
    pub lines_expected: usize,
    pub lines_found: usize,
    /// True when the sheet has a printed grid and it was removed.
    pub removed: bool,
    pub fixed_px: usize,
    pub lines: Vec<GridLine>,
    pub note: String,
}

type Rgb = [f64; 3];

fn lum3(p: &Rgb) -> f64 {
    0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]
}

fn lum(p: [u8; 3]) -> f64 {
    0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64
}

/// RGBA strip, transposed so the line always runs down the rows.
struct Strip {
    w: usize,
    h: usize,
    px: Vec<Vec<u8>>,
}

impl Strip {
    fn rgb(&self, r: usize, c: usize) -> [u8; 3] {
        let i = r * self.w + c;
        [self.px[0][i], self.px[1][i], self.px[2][i]]
    }
    fn opaque(&self, r: usize, c: usize) -> bool {
        self.px[3][r * self.w + c] == 255
    }
    fn lum(&self, r: usize, c: usize) -> f64 {
        lum(self.rgb(r, c))
    }
}

/// UTM EPSG of a sheet's printed grid: same datum as the map, zone of the sheet centre.
pub fn utm_epsg(sheet: &Sheet) -> Option<u32> {
    let geo = sheet.catalog_datum().geographic_epsg()?;
    let lon = (sheet.bounds.west + sheet.bounds.east) / 2.0;
    let zone = (((lon + 180.0) / 6.0).floor() as u32 + 1).clamp(1, 60);
    match geo {
        4267 => Some(26700 + zone),
        4269 => Some(26900 + zone),
        _ => None,
    }
}

fn transform(gdal: &Gdal, src: &str, dst: &str, pts: &[[f64; 2]]) -> Result<Vec<[f64; 2]>> {
    let input: String = pts.iter().map(|p| format!("{} {}\n", p[0], p[1])).collect();
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", src, "-t_srs", dst, "-output_xy"], Some(&input))?;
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

/// (kind, value, polyline in raster px).
type ExpectedLine = (char, f64, Vec<[f64; 2]>);

/// Expected grid lines of a sheet as polylines in the raster's pixel coordinates.
fn expected_lines(gdal: &Gdal, sheet: &Sheet, epsg: u32, gt: [f64; 6]) -> Result<Vec<ExpectedLine>> {
    let geo = format!("EPSG:{}", sheet.catalog_datum().geographic_epsg().context("datum")?);
    let utm = format!("EPSG:{epsg}");
    let b = &sheet.bounds;
    let corners = transform(gdal, &geo, &utm, &[[b.west, b.south], [b.east, b.south], [b.east, b.north], [b.west, b.north]])?;
    let (e0, e1) = (corners.iter().map(|c| c[0]).fold(f64::INFINITY, f64::min), corners.iter().map(|c| c[0]).fold(f64::NEG_INFINITY, f64::max));
    let (n0, n1) = (corners.iter().map(|c| c[1]).fold(f64::INFINITY, f64::min), corners.iter().map(|c| c[1]).fold(f64::NEG_INFINITY, f64::max));
    let step = 200.0;
    let mut lines: Vec<ExpectedLine> = Vec::new();
    let mut e = (e0 / SPACING).ceil() * SPACING;
    while e < e1 {
        let pts: Vec<[f64; 2]> = (0..).map(|i| n0 + i as f64 * step).take_while(|&n| n <= n1 + step).map(|n| [e, n]).collect();
        lines.push(('E', e, pts));
        e += SPACING;
    }
    let mut n = (n0 / SPACING).ceil() * SPACING;
    while n < n1 {
        let pts: Vec<[f64; 2]> = (0..).map(|i| e0 + i as f64 * step).take_while(|&x| x <= e1 + step).map(|x| [x, n]).collect();
        lines.push(('N', n, pts));
        n += SPACING;
    }
    // one transform call for every point of every line
    let all: Vec<[f64; 2]> = lines.iter().flat_map(|l| l.2.iter().copied()).collect();
    let merc = transform(gdal, &utm, "EPSG:3857", &all)?;
    let mut k = 0;
    for l in &mut lines {
        for p in &mut l.2 {
            let m = merc[k];
            k += 1;
            *p = [(m[0] - gt[0]) / gt[1], (m[1] - gt[3]) / gt[5]];
        }
    }
    Ok(lines)
}

/// Linear interpolation of a polyline (sorted by `t`) giving the cross-axis coordinate at `t`.
fn interp(poly: &[(f64, f64)], t: f64) -> Option<f64> {
    let i = poly.windows(2).position(|w| t >= w[0].0 && t <= w[1].0)?;
    let ((t0, x0), (t1, x1)) = (poly[i], poly[i + 1]);
    Some(if t1 > t0 { x0 + (x1 - x0) * (t - t0) / (t1 - t0) } else { x0 })
}

fn redness(p: [u8; 3]) -> f64 {
    p[0] as f64 - 0.5 * (p[1] as f64 + p[2] as f64)
}

fn redness3(p: &Rgb) -> f64 {
    p[0] - 0.5 * (p[1] + p[2])
}

/// Contrast of the pixel at the track (+`d`) against pixels 4..8 px to each side, over rows.
/// In `allow_red` mode, strong red PLSS/survey lines are also scored alongside dark ink.
fn contrast(s: &Strip, rows: &[(usize, f64)], d: i64, allow_red: bool) -> Option<f64> {
    let (mut core_l_sum, mut side_l_sum, mut core_r_sum, mut side_r_sum, mut n) = (0.0, 0.0, 0.0, 0.0, 0usize);
    for &(r, x) in rows {
        let c = x.round() as i64 + d;
        if c < 8 || c + 8 >= s.w as i64 {
            continue; // track near or past the strip edge
        }
        let c = c as usize;
        if !(c - 8..=c + 8).all(|k| s.opaque(r, k)) {
            continue;
        }
        let cp = s.rgb(r, c);
        core_l_sum += lum(cp);
        side_l_sum += (4..=8).map(|k| s.lum(r, c - k) + s.lum(r, c + k)).sum::<f64>() / 10.0;
        if allow_red {
            core_r_sum += redness(cp);
            side_r_sum += (4..=8).map(|k| redness(s.rgb(r, c - k)) + redness(s.rgb(r, c + k))).sum::<f64>() / 10.0;
        }
        n += 1;
    }
    if n < SEG / 4 {
        return None;
    }
    let dl = (side_l_sum - core_l_sum) / n as f64;
    if allow_red {
        let dr = (core_r_sum - side_r_sum) / n as f64;
        Some(dl.max(dr))
    } else {
        Some(dl)
    }
}

/// Full 4-band BSQ raster cached in memory so all non-probe lines slice without spawning GDAL.
struct FullRgba {
    w: usize,
    h: usize,
    raw: Vec<u8>,
}

impl FullRgba {
    fn read(gdal: &Gdal, src: &Path, size: (i64, i64), stem: &Path) -> Result<Self> {
        let (w, h) = (size.0 as usize, size.1 as usize);
        if let Ok((tw, th, raw)) = crate::raster::read_rgba_bsq(src) {
            if tw == w && th == h && raw.len() >= 4 * w * h {
                return Ok(Self { w, h, raw });
            }
        }
        let bin = stem.with_extension("full.bin");
        let args: Vec<std::ffi::OsString> = ["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-ot", "Byte", "-b", "1", "-b", "2", "-b", "3", "-b", "4"]
            .iter()
            .map(Into::into)
            .chain([src.as_os_str().to_owned(), bin.as_os_str().to_owned()])
            .collect();
        let res = gdal.run("gdal_translate", &args).with_context(|| format!("reading full raster {}", src.display()));
        let raw = if res.is_ok() { std::fs::read(&bin) } else { Err(std::io::Error::other("skipped")) };
        for ext in ["full.bin", "full.hdr"] {
            let _ = std::fs::remove_file(stem.with_extension(ext));
        }
        let _ = std::fs::remove_file(PathBuf::from(format!("{}.full.bin.aux.xml", stem.display())));
        res?;
        let raw = raw?;
        anyhow::ensure!(raw.len() >= 4 * w * h, "short full raster read");
        Ok(Self { w, h, raw })
    }

    fn slice_strip(&self, win: (i64, i64, i64, i64), vertical: bool) -> Strip {
        let (x0, y0, w, h) = (win.0 as usize, win.1 as usize, win.2 as usize, win.3 as usize);
        let n = w * h;
        let plane = self.w * self.h;
        let (sw, sh) = if vertical { (w, h) } else { (h, w) };
        let mut px = vec![vec![0u8; n]; 4];
        for (b, band) in px.iter_mut().enumerate() {
            let base = b * plane;
            for yy in 0..h {
                let src_row = base + (y0 + yy) * self.w + x0;
                if vertical {
                    band[yy * sw..yy * sw + w].copy_from_slice(&self.raw[src_row..src_row + w]);
                } else {
                    for xx in 0..w {
                        band[xx * sw + yy] = self.raw[src_row + xx];
                    }
                }
            }
        }
        Strip { w: sw, h: sh, px }
    }
}

/// Read a raster window as RGBA (ENVI BSQ); returns the strip (transposed when `!vertical`)
/// and the ENVI stem, whose header keeps the georeference for the patch.
fn read_window(gdal: &Gdal, src: &Path, win: (i64, i64, i64, i64), vertical: bool, stem: &Path) -> Result<Strip> {
    let (x, y, w, h) = win;
    let raw = if x >= 0 && y >= 0 && w > 0 && h > 0 {
        crate::raster::read_rgba_window_bsq(src, x as usize, y as usize, w as usize, h as usize).ok()
    } else {
        None
    };
    let raw = match raw {
        Some(r) => r,
        None => {
            let bin = stem.with_extension("bin");
            let args: Vec<std::ffi::OsString> = ["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-ot", "Byte", "-b", "1", "-b", "2", "-b", "3", "-b", "4", "-srcwin"]
                .iter()
                .map(Into::into)
                .chain([x, y, w, h].iter().map(|v| v.to_string().into()))
                .chain([src.as_os_str().to_owned(), bin.as_os_str().to_owned()])
                .collect();
            gdal.run("gdal_translate", &args).with_context(|| format!("reading grid strip of {}", src.display()))?;
            std::fs::read(&bin)?
        }
    };
    let (w, h) = (w as usize, h as usize);
    let n = w * h;
    anyhow::ensure!(raw.len() >= 4 * n, "short strip read");
    let (sw, sh) = if vertical { (w, h) } else { (h, w) };
    let mut px = vec![vec![0u8; n]; 4];
    for (b, band) in px.iter_mut().enumerate() {
        for yy in 0..h {
            for xx in 0..w {
                let (r, c) = if vertical { (yy, xx) } else { (xx, yy) };
                band[r * sw + c] = raw[b * n + yy * w + xx];
            }
        }
    }
    Ok(Strip { w: sw, h: sh, px })
}

fn cleanup(stem: &Path) {
    for ext in ["bin", "hdr"] {
        let _ = std::fs::remove_file(stem.with_extension(ext));
    }
    let _ = std::fs::remove_file(PathBuf::from(format!("{}.bin.aux.xml", stem.display())));
}

struct Found {
    line: GridLine,
    strip: Strip,
    win: (i64, i64, i64, i64),
    stem: PathBuf,
    vertical: bool,
    /// (row, predicted cross position incl. segment offset)
    track: Vec<(usize, f64)>,
}

/// Detect one expected line; Ok(None) when it falls outside the raster.
/// Reads from `full` in memory when provided, else reads only the narrow strip via GDAL.
#[allow(clippy::too_many_arguments)]
fn detect(
    gdal: &Gdal,
    src: &Path,
    full: Option<&FullRgba>,
    size: (i64, i64),
    kind: char,
    value: f64,
    poly_px: &[[f64; 2]],
    stem: PathBuf,
    allow_red: bool,
) -> Result<Option<Found>> {
    let vertical = kind == 'E';
    // (along, across) in raster px
    let mut poly: Vec<(f64, f64)> = poly_px.iter().map(|p| if vertical { (p[1], p[0]) } else { (p[0], p[1]) }).collect();
    poly.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (len_along, len_across) = if vertical { (size.1, size.0) } else { (size.0, size.1) };
    let a0 = poly.first().map(|p| p.0).unwrap_or(0.0).max(0.0).floor() as i64;
    let a1 = poly.last().map(|p| p.0).unwrap_or(0.0).min(len_along as f64 - 1.0).ceil() as i64;
    let pad = SEARCH + 10;
    let c0 = (poly.iter().map(|p| p.1).fold(f64::INFINITY, f64::min).floor() as i64 - pad).max(0);
    let c1 = (poly.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max).ceil() as i64 + pad).min(len_across - 1);
    if a1 - a0 < SEG as i64 || c1 - c0 < 2 * pad {
        return Ok(None);
    }
    let win = if vertical { (c0, a0, c1 - c0 + 1, a1 - a0 + 1) } else { (a0, c0, a1 - a0 + 1, c1 - c0 + 1) };
    let strip = match full {
        Some(f) => f.slice_strip(win, vertical),
        None => read_window(gdal, src, win, vertical, &stem)?,
    };
    let rows: Vec<(usize, f64)> = (0..strip.h).filter_map(|r| interp(&poly, (a0 + r as i64) as f64).map(|x| (r, x - c0 as f64))).collect();
    let mut line = GridLine { kind, value, ..Default::default() };
    let mut seg_off: Vec<Option<i64>> = Vec::new();
    let mut befores = Vec::new();
    for chunk in rows.chunks(SEG) {
        let prof: Vec<(i64, f64)> = (-SEARCH..=SEARCH).filter_map(|d| contrast(&strip, chunk, d, allow_red).map(|c| (d, c))).collect();
        let Some(&(d, c)) = prof.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else {
            seg_off.push(None);
            continue;
        };
        line.segments += 1;
        if c >= MIN_CONTRAST {
            line.hits += 1;
            seg_off.push(Some(d));
            befores.push(c);
        } else {
            seg_off.push(None);
        }
    }
    let mut offs: Vec<i64> = seg_off.iter().flatten().copied().collect();
    offs.sort();
    let med = offs.get(offs.len() / 2).copied().unwrap_or(0);
    // a real grid line sits at a steady offset; discard segments far from the median
    let steady = offs.iter().filter(|&&d| (d - med).abs() <= 2).count();
    line.hits = steady;
    line.offset_px = med as f64;
    line.contrast_before = if befores.is_empty() { 0.0 } else { befores.iter().sum::<f64>() / befores.len() as f64 };
    let track: Vec<(usize, f64)> = rows
        .chunks(SEG)
        .zip(seg_off.iter().chain(std::iter::repeat(&None)))
        .flat_map(|(chunk, o)| {
            let d = o.filter(|d| (d - med).abs() <= 2).unwrap_or(med);
            chunk.iter().map(move |&(r, x)| (r, x + d as f64))
        })
        .collect();
    Ok(Some(Found { line, strip, win, stem, vertical, track }))
}

fn is_red_ink(p: [u8; 3], side: &Rgb, thresh: f64) -> bool {
    let (r, g, b) = (p[0] as f64, p[1] as f64, p[2] as f64);
    r >= 165.0
        && b <= 125.0
        && (r - g) >= 55.0
        && (g - b).abs() <= 45.0
        && (redness(p) - redness3(side)) >= thresh
}

#[cfg(test)]
fn repair(s: &Strip, track: &[(usize, f64)]) -> (Strip, usize) {
    repair_with(s, track, false)
}

/// Replace the line pixels; returns the patch strip (alpha 255 where replaced) and the count.
fn repair_with(s: &Strip, track: &[(usize, f64)], allow_red: bool) -> (Strip, usize) {
    let mut out = Strip { w: s.w, h: s.h, px: vec![vec![0u8; s.w * s.h]; 4] };
    let mut fixed = 0;
    let reach = MAX_CORE + 5;
    for &(r, x) in track {
        let c = x.round() as i64;
        if c < (EDGE.max(reach) + 1) as i64 || c as usize + EDGE.max(reach) + 1 >= s.w {
            continue;
        }
        let c = c as usize;
        if !(c - EDGE..=c + EDGE).all(|k| s.opaque(r, k)) {
            continue;
        }
        // pick strongest line pixel within +-1 of track (darkest ink, or reddest survey line)
        let m = if allow_red {
            (c - 1..=c + 1)
                .min_by(|&a, &b| {
                    let sa = s.lum(r, a) - 0.8 * redness(s.rgb(r, a)).max(0.0);
                    let sb = s.lum(r, b) - 0.8 * redness(s.rgb(r, b)).max(0.0);
                    sa.total_cmp(&sb)
                })
                .unwrap_or(c)
        } else {
            (c - 1..=c + 1).min_by(|&a, &b| s.lum(r, a).total_cmp(&s.lum(r, b))).unwrap_or(c)
        };
        // background colour beside the line (beyond core and fringe)
        let sides = [m - MAX_CORE - 2, m - MAX_CORE - 3, m + MAX_CORE + 2, m + MAX_CORE + 3];
        let side: Rgb = [0, 1, 2].map(|b| sides.iter().map(|&k| s.rgb(r, k)[b] as f64).sum::<f64>() / 4.0);
        let side_l = lum3(&side);
        // grid ink is black (or red PLSS survey ink when `allow_red` is enabled); other coloured
        // features (contours, blue streams) fail this check.
        let is_line = |k: usize, dark: f64| {
            let p = s.rgb(r, k);
            if allow_red && is_red_ink(p, &side, dark + 4.0) {
                return true;
            }
            let l = lum(p);
            if side_l < 1.0 || l >= side_l - dark {
                return false;
            }
            let f = l / side_l;
            (0..3).all(|b| (p[b] as f64 - f * side[b]).abs() <= INK_TOL)
        };
        if !is_line(m, DARK) {
            continue;
        }
        let (mut cl, mut cr) = (m, m);
        while cl > m - MAX_CORE && is_line(cl - 1, DARK) {
            cl -= 1;
        }
        while cr < m + MAX_CORE && is_line(cr + 1, DARK) {
            cr += 1;
        }
        // one partially covered fringe pixel each side (scan blur)
        if is_line(cl - 1, FRINGE) {
            cl -= 1;
        }
        if is_line(cr + 1, FRINGE) {
            cr += 1;
        }
        let (l1, l2, r1, r2) = (cl - 1, cl - 2, cr + 1, cr + 2);
        let lv: Rgb = [0, 1, 2].map(|b| (s.px[b][r * s.w + l1] as f64 + s.px[b][r * s.w + l2] as f64) / 2.0);
        let rv: Rgb = [0, 1, 2].map(|b| (s.px[b][r * s.w + r1] as f64 + s.px[b][r * s.w + r2] as f64) / 2.0);
        let span = (r1 - l1) as f64;
        for k in cl..=cr {
            let t = (k - l1) as f64 / span;
            let mut v: Rgb = [0, 1, 2].map(|b| lv[b] + (rv[b] - lv[b]) * t);
            // Edge-directed fill: a feature crossing the line obliquely (contour, road) sits at
            // different rows on the two sides. Try slanted pairs through (r, k) and use the one
            // whose two ends match best, when clearly better than straight across and both ends
            // belong to a feature (darker than the background).
            let diff = |a: &Rgb, b: &Rgb| (0..3).map(|i| (a[i] - b[i]).abs()).sum::<f64>();
            let base = diff(&lv, &rv);
            let mut best: Option<(f64, Rgb, Rgb)> = None;
            for slope in [-3.0, -2.0, -1.5, -1.0, -0.5, 0.5, 1.0, 1.5, 2.0, 3.0] {
                let ra = r as f64 - slope * (k - l1) as f64;
                let rb = r as f64 + slope * (r1 - k) as f64;
                if ra < 0.0 || rb < 0.0 || ra.round() as usize >= s.h || rb.round() as usize >= s.h {
                    continue;
                }
                let (ra, rb) = (ra.round() as usize, rb.round() as usize);
                if !s.opaque(ra, l1) || !s.opaque(rb, r1) {
                    continue;
                }
                let (a, b) = (s.rgb(ra, l1), s.rgb(rb, r1));
                let (a, b): (Rgb, Rgb) = (a.map(|x| x as f64), b.map(|x| x as f64));
                if lum3(&a) > side_l - FEATURE || lum3(&b) > side_l - FEATURE {
                    continue;
                }
                let d = diff(&a, &b);
                if best.as_ref().is_none_or(|x| d < x.0) {
                    best = Some((d, a, b));
                }
            }
            let straight_feature = lum3(&lv) < side_l - FEATURE && lum3(&rv) < side_l - FEATURE;
            if let Some((d, a, b)) = best {
                // straight across is background: connect matching feature ends; straight
                // across is itself a feature: slant only when clearly better
                if (!straight_feature && d < SLANT_MATCH) || d + SLANT_GAIN < base {
                    v = [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t);
                }
            }
            for b in 0..3 {
                out.px[b][r * s.w + k] = v[b].round().clamp(0.0, 255.0) as u8;
            }
        }
        for k in cl..=cr {
            out.px[3][r * s.w + k] = 255;
            fixed += 1;
        }
    }
    (out, fixed)
}

type LinePatch = (Strip, (i64, i64, i64, i64), bool);

/// Write one combined Deflate GeoTIFF patch covering the bounding box of all repaired pixels directly in Rust.
fn write_combined_patch(_gdal: &Gdal, gt: [f64; 6], patches: &[LinePatch], stem: &Path) -> Result<Option<PathBuf>> {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    for (patch, (wx, wy, _, _), vertical) in patches {
        for r in 0..patch.h {
            for c in 0..patch.w {
                if patch.px[3][r * patch.w + c] == 255 {
                    let (gx, gy) = if *vertical { (wx + c as i64, wy + r as i64) } else { (wx + r as i64, wy + c as i64) };
                    min_x = min_x.min(gx);
                    max_x = max_x.max(gx);
                    min_y = min_y.min(gy);
                    max_y = max_y.max(gy);
                }
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return Ok(None);
    }
    let pw = (max_x - min_x + 1) as usize;
    let ph = (max_y - min_y + 1) as usize;
    let pn = pw * ph;
    let mut bytes = vec![0u8; 4 * pn];
    for (patch, (wx, wy, _, _), vertical) in patches {
        for r in 0..patch.h {
            for c in 0..patch.w {
                let si = r * patch.w + c;
                if patch.px[3][si] == 255 {
                    let (gx, gy) = if *vertical { (wx + c as i64, wy + r as i64) } else { (wx + r as i64, wy + c as i64) };
                    let di = ((gy - min_y) as usize * pw + (gx - min_x) as usize) * 4;
                    bytes[di] = patch.px[0][si];
                    bytes[di + 1] = patch.px[1][si];
                    bytes[di + 2] = patch.px[2][si];
                    bytes[di + 3] = 255;
                }
            }
        }
    }
    let tif = stem.with_extension("tif");
    let ulx = gt[0] + min_x as f64 * gt[1];
    let uly = gt[3] + min_y as f64 * gt[5];
    let lrx = ulx + pw as f64 * gt[1];
    let lry = uly + ph as f64 * gt[5];
    crate::raster::write_rgba_geotiff(&tif, pw, ph, &bytes, [ulx, lry, lrx, uly])
        .with_context(|| format!("writing grid patch {}", tif.display()))?;
    Ok(Some(tif))
}

/// Find and remove the printed UTM grid (and optional red PLSS grid) of one sheet raster `src`.
pub fn process(gdal: &Gdal, src: &Path, clipped: &ClippedSheet, sheet: &Sheet, dir: &Path) -> Result<SheetGrid> {
    process_with(gdal, src, clipped, sheet, dir, false)
}

/// Same as `process`, optionally also detecting/removing red PLSS/survey lines along grid strips.
pub fn process_with(gdal: &Gdal, src: &Path, clipped: &ClippedSheet, sheet: &Sheet, dir: &Path, allow_red: bool) -> Result<SheetGrid> {
    let mut rep = SheetGrid { scan_id: clipped.scan_id, ..Default::default() };
    let Some(epsg) = utm_epsg(sheet) else {
        rep.note = "unknown datum; skipped".into();
        return Ok(rep);
    };
    rep.utm_epsg = epsg;
    let (size, gt) = if clipped.width > 0 && clipped.height > 0 && clipped.res > 0.0 {
        (
            (clipped.width as i64, clipped.height as i64),
            [clipped.extent[0], clipped.res, 0.0, clipped.extent[3], 0.0, -clipped.res],
        )
    } else {
        let info = gdal.info_json(src)?;
        let size = (info["size"][0].as_i64().unwrap_or(0), info["size"][1].as_i64().unwrap_or(0));
        let g: Vec<f64> = info["geoTransform"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).collect()).unwrap_or_default();
        anyhow::ensure!(g.len() == 6, "no geotransform for {}", src.display());
        (size, [g[0], g[1], g[2], g[3], g[4], g[5]])
    };
    std::fs::create_dir_all(dir)?;
    let lines = expected_lines(gdal, sheet, epsg, gt)?;
    let is_line = |f: &Found| f.line.segments > 0 && f.line.hits as f64 >= MIN_HIT_SHARE * f.line.segments as f64;
    // Probe 4 lines spread over the sheet first; if none show a grid, skip reading the full raster.
    let es: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].0 == 'E').collect();
    let ns: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].0 == 'N').collect();
    let pick = |v: &[usize], f: f64| v.get(((v.len() as f64 - 1.0) * f).round().max(0.0) as usize).copied();
    let mut order: Vec<usize> = [pick(&es, 0.3), pick(&es, 0.7), pick(&ns, 0.3), pick(&ns, 0.7)].into_iter().flatten().collect();
    order.dedup();
    let probes = order.len();
    for i in 0..lines.len() {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    let mut found: Vec<Found> = Vec::new();
    let mut full: Option<FullRgba> = None;
    for (n, &i) in order.iter().enumerate() {
        if n == probes {
            if !found.iter().any(is_line) {
                rep.lines_expected = lines.len();
                rep.note = format!("no printed grid (0 of {probes} probe lines)");
                for f in &found {
                    cleanup(&f.stem);
                }
                rep.lines = found.into_iter().map(|f| f.line).collect();
                return Ok(rep);
            }
            // At least one probe hit: read the whole clipped sheet once into memory so all
            // remaining lines slice without spawning gdal_translate per line.
            if n < order.len() {
                full = Some(FullRgba::read(gdal, src, size, &dir.join(format!("{}", clipped.scan_id)))?);
            }
        }
        let (kind, value, poly) = &lines[i];
        let stem = dir.join(format!("{}_{i:02}", clipped.scan_id));
        match detect(gdal, src, full.as_ref(), size, *kind, *value, poly, stem.clone(), allow_red) {
            Ok(Some(f)) => found.push(f),
            Ok(None) => cleanup(&stem),
            Err(e) => {
                cleanup(&stem);
                return Err(e);
            }
        }
    }
    drop(full);
    rep.lines_expected = found.len();
    rep.lines_found = found.iter().filter(|f| is_line(f)).count();
    rep.removed = rep.lines_expected > 0 && rep.lines_found as f64 >= MIN_LINE_SHARE * rep.lines_expected as f64;
    let mut line_patches: Vec<LinePatch> = Vec::new();
    for mut f in found {
        if rep.removed && is_line(&f) {
            let (patch, n) = repair_with(&f.strip, &f.track, allow_red);
            if n > 0 {
                // after: contrast on the composite at the detected offset
                let mut comp = Strip { w: f.strip.w, h: f.strip.h, px: f.strip.px.clone() };
                for i in 0..comp.w * comp.h {
                    if patch.px[3][i] == 255 {
                        for b in 0..3 {
                            comp.px[b][i] = patch.px[b][i];
                        }
                    }
                }
                let after: Vec<f64> = f.track.chunks(SEG).filter_map(|ch| contrast(&comp, ch, 0, allow_red)).collect();
                f.line.contrast_after = if after.is_empty() { 0.0 } else { after.iter().sum::<f64>() / after.len() as f64 };
                f.line.fixed_px = n;
                rep.fixed_px += n;
                line_patches.push((patch, f.win, f.vertical));
            }
        }
        cleanup(&f.stem);
        rep.lines.push(f.line);
    }
    if !line_patches.is_empty() {
        let combined_stem = dir.join(format!("{}_grid", clipped.scan_id));
        if let Some(tif) = write_combined_patch(gdal, gt, &line_patches, &combined_stem)? {
            if let Some(first) = rep.lines.iter_mut().find(|l| l.fixed_px > 0) {
                first.patch = Some(tif.display().to_string());
            }
        }
    }
    rep.note = if rep.removed {
        format!("UTM grid found ({} of {} lines) and removed", rep.lines_found, rep.lines_expected)
    } else {
        format!("no printed grid ({} of {} lines)", rep.lines_found, rep.lines_expected)
    };
    Ok(rep)
}

/// Detect and repair UTM grid lines (and optional red PLSS grid) directly inside an in-memory
/// band-sequential `[R | G | B | A]` buffer during `clip`, eliminating both duplicate ZSTD decodes
/// and separate patch GeoTIFF files. Returns `(report, modified)`.
#[allow(clippy::too_many_arguments)]
pub fn process_bsq_in_place(
    gdal: &Gdal,
    bsq: &mut Vec<u8>,
    w: usize,
    h: usize,
    extent: [f64; 4],
    res: f64,
    sheet: &Sheet,
    allow_red: bool,
) -> Result<(SheetGrid, bool)> {
    let mut rep = SheetGrid { scan_id: sheet.scan_id, ..Default::default() };
    let Some(epsg) = utm_epsg(sheet) else {
        rep.note = "unknown datum; skipped".into();
        return Ok((rep, false));
    };
    rep.utm_epsg = epsg;
    let size = (w as i64, h as i64);
    let gt = [extent[0], res, 0.0, extent[3], 0.0, -res];
    let lines = expected_lines(gdal, sheet, epsg, gt)?;
    let is_line = |f: &Found| f.line.segments > 0 && f.line.hits as f64 >= MIN_HIT_SHARE * f.line.segments as f64;
    let es: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].0 == 'E').collect();
    let ns: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].0 == 'N').collect();
    let pick = |v: &[usize], f: f64| v.get(((v.len() as f64 - 1.0) * f).round().max(0.0) as usize).copied();
    let mut order: Vec<usize> = [pick(&es, 0.3), pick(&es, 0.7), pick(&ns, 0.3), pick(&ns, 0.7)].into_iter().flatten().collect();
    order.dedup();
    let probes = order.len();
    for i in 0..lines.len() {
        if !order.contains(&i) {
            order.push(i);
        }
    }

    let raw = std::mem::take(bsq);
    let full = FullRgba { w, h, raw };
    let mut found: Vec<Found> = Vec::new();
    for (n, &i) in order.iter().enumerate() {
        if n == probes && !found.iter().any(is_line) {
            rep.lines_expected = lines.len();
            rep.note = format!("no printed grid (0 of {probes} probe lines)");
            rep.lines = found.into_iter().map(|f| f.line).collect();
            *bsq = full.raw;
            return Ok((rep, false));
        }
        let (kind, value, poly) = &lines[i];
        if let Some(f) = detect(gdal, Path::new(""), Some(&full), size, *kind, *value, poly, PathBuf::new(), allow_red)? {
            found.push(f);
        }
    }
    let mut raw = full.raw;
    rep.lines_expected = found.len();
    rep.lines_found = found.iter().filter(|f| is_line(f)).count();
    rep.removed = rep.lines_expected > 0 && rep.lines_found as f64 >= MIN_LINE_SHARE * rep.lines_expected as f64;

    let mut changed = false;
    let plane = w * h;
    for mut f in found {
        if rep.removed && is_line(&f) {
            let (patch, n) = repair_with(&f.strip, &f.track, allow_red);
            if n > 0 {
                let mut comp = Strip { w: f.strip.w, h: f.strip.h, px: f.strip.px.clone() };
                for i in 0..comp.w * comp.h {
                    if patch.px[3][i] == 255 {
                        for b in 0..3 {
                            comp.px[b][i] = patch.px[b][i];
                        }
                    }
                }
                let after: Vec<f64> = f.track.chunks(SEG).filter_map(|ch| contrast(&comp, ch, 0, allow_red)).collect();
                f.line.contrast_after = if after.is_empty() { 0.0 } else { after.iter().sum::<f64>() / after.len() as f64 };
                f.line.fixed_px = n;
                rep.fixed_px += n;
                let (wx, wy, _, _) = f.win;
                for r in 0..patch.h {
                    for c in 0..patch.w {
                        let si = r * patch.w + c;
                        if patch.px[3][si] == 255 {
                            let (gx, gy) = if f.vertical { (wx + c as i64, wy + r as i64) } else { (wx + r as i64, wy + c as i64) };
                            if gx >= 0 && gy >= 0 && (gx as usize) < w && (gy as usize) < h {
                                let di = gy as usize * w + gx as usize;
                                for b in 0..3 {
                                    raw[b * plane + di] = patch.px[b][si];
                                }
                                raw[3 * plane + di] = 255;
                            }
                        }
                    }
                }
                changed = true;
            }
        }
        rep.lines.push(f.line);
    }
    *bsq = raw;
    rep.note = if rep.removed {
        format!("UTM grid found ({} of {} lines) and removed", rep.lines_found, rep.lines_expected)
    } else {
        format!("no printed grid ({} of {} lines)", rep.lines_found, rep.lines_expected)
    };
    Ok((rep, changed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip_with_line(w: usize, h: usize, at: usize, ink: [u8; 3]) -> Strip {
        let mut px = vec![vec![0u8; w * h]; 4];
        for r in 0..h {
            for c in 0..w {
                let i = r * w + c;
                let v = if c == at || c == at + 1 { ink } else { [225, 245, 175] };
                for b in 0..3 {
                    px[b][i] = v[b];
                }
                px[3][i] = 255;
            }
        }
        Strip { w, h, px }
    }

    #[test]
    fn detects_and_removes_black_line() {
        let s = strip_with_line(60, 300, 33, [40, 40, 40]);
        let rows: Vec<(usize, f64)> = (0..300).map(|r| (r, 30.0)).collect();
        let best = (-6..=6).filter_map(|d| contrast(&s, &rows, d, false).map(|c| (d, c))).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!((3..=4).contains(&best.0) && best.1 > 100.0, "{best:?}");
        let track: Vec<(usize, f64)> = rows.iter().map(|&(r, x)| (r, x + best.0 as f64)).collect();
        let (patch, n) = repair(&s, &track);
        assert_eq!(n, 600);
        assert_eq!([patch.px[0][33], patch.px[1][33], patch.px[2][33]], [225, 245, 175]);
    }

    #[test]
    fn removes_black_over_woodland() {
        // measured on Hilham 147527: black grid over woodland reads dark green
        let s = strip_with_line(60, 300, 33, [72, 100, 20]);
        let track: Vec<(usize, f64)> = (0..300).map(|r| (r, 33.0)).collect();
        assert_eq!(repair(&s, &track).1, 600);
    }

    #[test]
    fn carries_oblique_contour_through() {
        // vertical black line at cols 30-31; a brown contour crossing at slope 1 (row = col)
        let (w, h) = (60usize, 120usize);
        let mut s = strip_with_line(w, h, 30, [40, 40, 40]);
        for c in 0..w {
            if c == 30 || c == 31 {
                continue;
            }
            let r = c + 30;
            for (b, v) in [150u8, 90, 40].iter().enumerate() {
                s.px[b][r * w + c] = *v;
            }
        }
        let track: Vec<(usize, f64)> = (0..h).map(|r| (r, 30.0)).collect();
        let (patch, _) = repair(&s, &track);
        // where the contour crosses (row 60/61), the fill is brown, not background green
        let p = [patch.px[0][60 * w + 30], patch.px[1][60 * w + 30], patch.px[2][60 * w + 30]];
        assert!(p[1] < 150, "contour lost at crossing: {p:?}");
    }

    #[test]
    fn keeps_coloured_line() {
        // a brown contour on the track is not grid ink
        let s = strip_with_line(60, 300, 33, [150, 90, 40]);
        let track: Vec<(usize, f64)> = (0..300).map(|r| (r, 33.0)).collect();
        assert_eq!(repair(&s, &track).1, 0);
        // nor is a blue stream
        let s = strip_with_line(60, 300, 33, [60, 150, 200]);
        let track: Vec<(usize, f64)> = (0..300).map(|r| (r, 33.0)).collect();
        assert_eq!(repair(&s, &track).1, 0);
    }

    #[test]
    fn track_outside_strip_is_skipped() {
        let s = strip_with_line(60, 300, 33, [40, 40, 40]);
        let rows: Vec<(usize, f64)> = (0..300).map(|r| (r, -20.0 + r as f64 * 0.01)).collect();
        assert!(contrast(&s, &rows, -14, false).is_none());
        let far: Vec<(usize, f64)> = (0..300).map(|r| (r, 80.0)).collect();
        assert!(contrast(&s, &far, 14, false).is_none());
        assert_eq!(repair(&s, &far).1, 0);
    }

    #[test]
    fn detects_and_removes_red_plss_line_and_keeps_contours() {
        let s_red = strip_with_line(60, 300, 33, [215, 55, 50]);
        let track: Vec<(usize, f64)> = (0..300).map(|r| (r, 33.0)).collect();
        // Default black-only mode leaves red untouched
        assert_eq!(repair_with(&s_red, &track, false).1, 0);
        // Red PLSS mode detects & repairs the red line
        let best = contrast(&s_red, &track, 0, true).unwrap();
        assert!(best > 100.0);
        let (patch, n) = repair_with(&s_red, &track, true);
        assert_eq!(n, 600);
        assert_eq!([patch.px[0][33], patch.px[1][33], patch.px[2][33]], [225, 245, 175]);
        // Brown contour still stays untouched even with red mode on
        let s_brown = strip_with_line(60, 300, 33, [150, 90, 40]);
        assert_eq!(repair_with(&s_brown, &track, true).1, 0);
    }

    #[test]
    fn utm_zone() {
        let mut s: Sheet = serde_json::from_value(serde_json::json!({
            "scan_id": 1, "map_name": "x", "state": "Tennessee", "scale": 24000,
            "bounds": {"west": -85.75, "south": 36.125, "east": -85.625, "north": 36.25},
            "date_on_map": 1956, "imprint_year": 1980, "datum": "NAD27", "projection": "Polyconic",
            "print_release": "Standard", "publishers": "USGS", "grid_size": "7.5 X 7.5 Minute", "geotiff_url": ""
        }))
        .unwrap();
        assert_eq!(utm_epsg(&s), Some(26716));
        s.datum = "NAD83".into();
        assert_eq!(utm_epsg(&s), Some(26916));
    }

    #[test]
    fn full_rgba_slices_vertical_and_horizontal_strips() {
        let (w, h) = (8usize, 6usize);
        let plane = w * h;
        let mut raw = vec![0u8; 4 * plane];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                raw[i] = x as u8;
                raw[plane + i] = y as u8;
                raw[2 * plane + i] = 10;
                raw[3 * plane + i] = 255;
            }
        }
        let full = FullRgba { w, h, raw };
        let v = full.slice_strip((2, 1, 3, 4), true);
        assert_eq!((v.w, v.h), (3, 4));
        assert_eq!(v.rgb(2, 1), [3, 3, 10]); // (x=3, y=3)
        let horiz = full.slice_strip((1, 2, 4, 2), false);
        assert_eq!((horiz.w, horiz.h), (2, 4)); // transposed so line runs down rows
        assert_eq!(horiz.rgb(3, 1), [4, 3, 10]); // (x=4, y=3)
    }
}

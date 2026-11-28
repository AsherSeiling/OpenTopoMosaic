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
const HALF: i64 = 24;
/// Search the printed line within this many px of the computed edge.
const SEARCH: i64 = 4;
/// Segment length along the seam (px) for line detection and repair.
const CHUNK: usize = 256;
/// Widest repaired core half-width (px).
const MAX_CORE: usize = 4;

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
    let srcwin: Vec<String> = [xoff, yoff, xs, ys].iter().map(|v| v.to_string()).collect();
    let mut args: Vec<std::ffi::OsString> = ["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-b", "1", "-b", "2", "-b", "3", "-b", "4", "-srcwin"].iter().map(Into::into).collect();
    args.extend(srcwin.iter().map(Into::into));
    args.push(vrt.as_os_str().to_owned());
    args.push(bin.as_os_str().to_owned());
    gdal.run("gdal_translate", &args).with_context(|| format!("reading seam {a}/{b}"))?;
    let raw = std::fs::read(&bin)?;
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
    let lo = (edge.floor() as i64 - SEARCH).max(3) as usize;
    let hi = ((edge.floor() as i64 + SEARCH) as usize).min(w - 4);
    let r_meas = fix_px.max(2) as usize;
    // Per segment along the seam (scans can be slightly warped, so the printed line wanders):
    // line centre, residue, and the core to repair (every dark column in the search window).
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
            let centre = (lo..=hi).filter(|&c| col[c].is_finite()).min_by(|&x, &y| col[x].total_cmp(&col[y])).unwrap_or(edge.round() as usize);
            let res = residue(&col, centre, r_meas);
            let side = col[centre] + res;
            let dark: Vec<usize> = (lo..=hi).filter(|&c| res > 8.0 && col[c].is_finite() && col[c] < side - 0.35 * res).collect();
            let mut cl = dark.iter().copied().min().unwrap_or(centre).min(centre.saturating_sub(fix)).saturating_sub(1).max(3);
            let mut cr = (dark.iter().copied().max().unwrap_or(centre).max(centre + fix) + 1).min(w - 4);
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
    let left = paper(&strip, centre.saturating_sub(HALF as usize - 2)..centre.saturating_sub(6));
    let right = paper(&strip, (centre + 7).min(w)..(centre + HALF as usize - 1).min(w));
    let color_step = match (left, right) {
        (Some(l), Some(r)) => (0..3).map(|k| (l[k] - r[k]).powi(2)).sum::<f64>().sqrt(),
        _ => f64::NAN,
    };
    let length_m = ((p1[0] - p0[0]).powi(2) + (p1[1] - p0[1]).powi(2)).sqrt();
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
    (out.jog_px, out.jog_segments, out.jog_corr) = jog(&strip, centre);
    if fix == 0 {
        cleanup(&stem);
        return Ok(out);
    }
    // repair: per row, blend the segment's core between the mean of 2 px beyond each side
    let mut patched = Strip { w, h, px: vec![vec![0u8; n]; 4] };
    for s in &segs {
        let (cl, cr) = (s.cl, s.cr);
        for r in s.rows.clone() {
            let ok = |c: usize| strip.get(3, r, c) == 255;
            let (l1, l2, r1, r2) = (cl - 1, cl - 2, cr + 1, cr + 2);
            if !(ok(l1) && ok(l2) && ok(r1) && ok(r2)) {
                continue;
            }
            for band in 0..3 {
                let lv = (strip.get(band, r, l1) as f64 + strip.get(band, r, l2) as f64) / 2.0;
                let rv = (strip.get(band, r, r1) as f64 + strip.get(band, r, r2) as f64) / 2.0;
                for c in cl..=cr {
                    let t = (c - l1) as f64 / (r1 - l1) as f64;
                    patched.set(band, r, c, (lv + (rv - lv) * t).round() as u8);
                }
            }
            for c in cl..=cr {
                patched.set(3, r, c, 255);
            }
        }
    }
    // after: measure each segment on the composite (patch over strip)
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
    // write the patch back in raster orientation (ENVI header from gdal_translate keeps georef)
    let mut bytes = vec![0u8; 4 * n];
    for band in 0..4 {
        for y in 0..rh {
            for x in 0..rw {
                let (r, c) = if vertical { (y, x) } else { (x, y) };
                bytes[band * n + y * rw + x] = patched.get(band, r, c);
            }
        }
    }
    std::fs::write(&bin, bytes)?;
    // GTiff with an explicit alpha band, so the VRT composites it via its mask.
    let tif = stem.with_extension("tif");
    let args: Vec<std::ffi::OsString> = ["-q", "-of", "GTiff", "-co", "COMPRESS=ZSTD", "-colorinterp", "red,green,blue,alpha"]
        .iter()
        .map(Into::into)
        .chain([bin.as_os_str().to_owned(), tif.as_os_str().to_owned()])
        .collect();
    gdal.run("gdal_translate", &args).with_context(|| format!("writing seam patch {a}/{b}"))?;
    cleanup(&stem);
    out.fixed_px = (cr - cl + 1) as i64;
    out.patch = Some(tif.display().to_string());
    Ok(out)
}

fn cleanup(stem: &Path) {
    for ext in ["bin", "hdr"] {
        let _ = std::fs::remove_file(stem.with_extension(ext));
    }
    let _ = std::fs::remove_file(PathBuf::from(format!("{}.bin.aux.xml", stem.display())));
}

/// Seams of one layer in EPSG:3857 (pairs with matching datum transforms averaged).
pub fn locate(gdal: &Gdal, sheets: &BTreeMap<u64, Sheet>, ids: &[u64]) -> Result<Vec<SeamGeom>> {
    let list: Vec<&Sheet> = ids.iter().filter_map(|id| sheets.get(id)).collect();
    let found = find(&list);
    let mut out = Vec::with_capacity(found.len());
    for (a, b, o, g0, g1) in found {
        // transform with each side's datum and average (equal for same-datum neighbours)
        let mut acc = [[0.0; 2]; 2];
        let mut k = 0.0;
        for id in [a, b] {
            if let Some(epsg) = sheets.get(&id).and_then(|s| s.catalog_datum().geographic_epsg()) {
                let v = to_3857(gdal, epsg, &[g0, g1])?;
                for i in 0..2 {
                    acc[i][0] += v[i][0];
                    acc[i][1] += v[i][1];
                }
                k += 1.0;
            }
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
    fn residue_detects_dark_line() {
        let mut col = vec![230.0; 49];
        col[24] = 120.0;
        col[25] = 140.0;
        assert!(residue(&col, 24, 2) > 80.0);
        assert!(residue(&vec![230.0; 49], 24, 2) < 1.0);
    }
}

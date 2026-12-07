//! Distortion correction from the printed neatline. The neatline of a 7.5' quad is exactly a
//! lat/long rectangle in the map datum, so where it is printed on the raw scan tells how the
//! scan (paper shrink, skew, registration error) deviates from its georeferencing. Per edge,
//! the line is searched across the expected position at ~24 points (21 px averaged along the
//! line, so crossing roads and text blur out; collar paper must be bright on the outside),
//! outliers are dropped, and the found positions become GCPs (pixel -> lon/lat in the map
//! datum). The clip gdalwarp then uses a GCP polynomial (order 2 with four edges, 1 with
//! three) instead of the file's geotransform.

use crate::{Bounds, Datum, Gdal};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bump when detection or fitting changes.
pub const DISTORTION_VERSION: u32 = 2;

/// Samples per edge.
const SAMPLES: usize = 24;
/// Search half-width across the edge (source px).
const SEARCH: i64 = 30;
/// Rows (or columns) averaged along the edge per sample (half-length).
const ALONG: i64 = 10;
/// The line must be at least this much darker than both sides (0-255).
const MIN_CONTRAST: f64 = 40.0;
/// Collar paper outside the neatline must be at least this bright.
const COLLAR_MIN: f64 = 170.0;
/// Inliers needed for an edge, and the outlier cut (px from the edge fit).
const MIN_INLIERS: usize = 8;
const OUTLIER_PX: f64 = 2.5;
/// Below this largest deviation the georeferencing is kept as is.
const NEGLIGIBLE_PX: f64 = 0.75;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Correction {
    /// Edges where the neatline was found: [west, south, east, north].
    pub edges_found: [bool; 4],
    pub gcps: usize,
    /// Polynomial order used (0 = not applied).
    pub order: u8,
    /// Mean / largest |found - expected| over the GCPs (source px).
    pub mean_px: f64,
    pub max_px: f64,
    pub note: String,
}

/// Expected neatline sample: (position along the edge 0..1, lon, lat, source x, source y).
pub type Sample = (f64, f64, f64, f64, f64);
/// Samples of the four edges: west, south, east, north.
pub type EdgeSamples = [Vec<Sample>; 4];

/// One found neatline point: source pixel (x, y) and its lon/lat in the map datum.
#[derive(Debug, Clone, Copy)]
pub struct Gcp {
    pub px: f64,
    pub py: f64,
    pub lon: f64,
    pub lat: f64,
    pub dev: f64,
}

/// A single-band 8-bit image in memory (either full buffer or chunk-sparse TIFF edge boxes).
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
    sparse: Option<crate::raster::SparseBandU8>,
}

impl Gray {
    fn at(&self, x: i64, y: i64) -> Option<f64> {
        if x < 0 || y < 0 || (x as usize) >= self.w || (y as usize) >= self.h {
            return None;
        }
        let (xu, yu) = (x as usize, y as usize);
        if let Some(sp) = &self.sparse {
            sp.at(xu, yu).map(f64::from)
        } else {
            Some(self.px[yu * self.w + xu] as f64)
        }
    }
}

/// Profile across a vertical (`vertical` = true: x varies) or horizontal edge at (x, y),
/// averaged ALONG px along the edge. Index i <-> offset i - SEARCH.
fn profile(img: &Gray, x: f64, y: f64, vertical: bool) -> Option<Vec<f64>> {
    let (x, y) = (x.round() as i64, y.round() as i64);
    let mut out = Vec::with_capacity((2 * SEARCH + 1) as usize);
    for d in -SEARCH..=SEARCH {
        let mut sum = 0.0;
        for a in -ALONG..=ALONG {
            let v = if vertical { img.at(x + d, y + a) } else { img.at(x + a, y + d) };
            sum += v?;
        }
        out.push(sum / (2 * ALONG + 1) as f64);
    }
    Some(out)
}

/// Offset (px, sub-pixel) of the neatline in a profile. `outside` = sign of the offset
/// direction that points into the collar (-1 for west/north edges in pixel space, +1 for
/// east/south).
fn find_line(p: &[f64], outside: i64) -> Option<f64> {
    let n = p.len() as i64;
    let mean = |a: i64, b: i64| -> f64 { (a..=b).map(|i| p[i as usize]).sum::<f64>() / (b - a + 1) as f64 };
    let mut best: Option<(f64, i64)> = None;
    for i in 8..n - 8 {
        let c = p[i as usize];
        let (l, r) = (mean(i - 6, i - 3), mean(i + 3, i + 6));
        let contrast = l.min(r) - c;
        let collar = if outside < 0 { mean(i - 8, i - 3) } else { mean(i + 3, i + 8) };
        if contrast >= MIN_CONTRAST && collar >= COLLAR_MIN && best.is_none_or(|(b, _)| contrast > b) {
            best = Some((contrast, i));
        }
    }
    let (_, i) = best?;
    let (m1, m0, p1) = (p[(i - 1) as usize], p[i as usize], p[(i + 1) as usize]);
    let d = m1 - 2.0 * m0 + p1;
    let sub = if d.abs() < 1e-9 { 0.0 } else { (0.5 * (m1 - p1) / d).clamp(-0.5, 0.5) };
    Some((i - SEARCH) as f64 + sub)
}

/// Robust line fit of deviations along one edge; returns inlier indices.
fn inliers(t: &[f64], d: &[f64]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..d.len()).collect();
    for _ in 0..4 {
        if idx.len() < MIN_INLIERS {
            return vec![];
        }
        let n = idx.len() as f64;
        let (mt, md) = (idx.iter().map(|&i| t[i]).sum::<f64>() / n, idx.iter().map(|&i| d[i]).sum::<f64>() / n);
        let stt: f64 = idx.iter().map(|&i| (t[i] - mt).powi(2)).sum();
        let b = if stt > 1e-12 { idx.iter().map(|&i| (t[i] - mt) * (d[i] - md)).sum::<f64>() / stt } else { 0.0 };
        let a = md - b * mt;
        // start from the median so a few strong outliers cannot drag the first fit
        let mut res: Vec<f64> = idx.iter().map(|&i| (d[i] - (a + b * t[i])).abs()).collect();
        res.sort_by(f64::total_cmp);
        let cut = OUTLIER_PX.max(2.0 * res[res.len() / 2]).min(OUTLIER_PX * 2.0);
        let keep: Vec<usize> = (0..d.len()).filter(|&i| (d[i] - (a + b * t[i])).abs() <= cut).collect();
        if keep == idx {
            break;
        }
        idx = keep;
    }
    if idx.len() >= MIN_INLIERS {
        idx
    } else {
        vec![]
    }
}

/// Detect the neatline on `img` given the expected source-pixel positions of the samples of
/// each edge (west, south, east, north; each a list of (t, lon, lat, x, y)). Pure; testable.
pub fn detect(img: &Gray, edges: &EdgeSamples) -> (Vec<Gcp>, [bool; 4]) {
    let mut gcps = Vec::new();
    let mut found = [false; 4];
    for (e, pts) in edges.iter().enumerate() {
        // west/east: vertical lines (search in x); south/north: horizontal (search in y).
        // Collar side in pixel space: west -> -x, east -> +x, north -> -y, south -> +y.
        let vertical = e == 0 || e == 2;
        let outside = if e == 0 || e == 3 { -1 } else { 1 };
        let mut t = Vec::new();
        let mut d = Vec::new();
        let mut keep = Vec::new();
        for &(tt, lon, lat, x, y) in pts {
            if let Some(off) = profile(img, x, y, vertical).and_then(|p| find_line(&p, outside)) {
                t.push(tt);
                d.push(off);
                keep.push((lon, lat, x, y));
            }
        }
        let ok = inliers(&t, &d);
        if ok.is_empty() {
            continue;
        }
        found[e] = true;
        for i in ok {
            let (lon, lat, x, y) = keep[i];
            let (px, py) = if vertical { (x + d[i], y) } else { (x, y + d[i]) };
            gcps.push(Gcp { px: px + 0.5, py: py + 0.5, lon, lat, dev: d[i] });
        }
    }
    (gcps, found)
}

/// Expected neatline samples per edge in source pixels: lon/lat in `datum` -> file CRS
/// (gdaltransform, NADCON5 env) -> pixel via the inverse geotransform.
fn expected(gdal: &Gdal, info: &serde_json::Value, b: &Bounds, datum: &Datum) -> Result<EdgeSamples> {
    let epsg = datum.geographic_epsg().context("no geographic CRS for datum")?;
    let wkt = info.pointer("/coordinateSystem/wkt").and_then(|v| v.as_str()).context("file has no CRS")?;
    let gt: Vec<f64> = info.get("geoTransform").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
    anyhow::ensure!(gt.len() == 6, "file has no geotransform");
    let det = gt[1] * gt[5] - gt[2] * gt[4];
    anyhow::ensure!(det.abs() > 1e-18, "degenerate geotransform");
    let mut ll = Vec::new();
    for e in 0..4 {
        for k in 0..SAMPLES {
            let t = 0.04 + 0.92 * (k as f64 + 0.5) / SAMPLES as f64;
            let (lon, lat) = match e {
                0 => (b.west, b.south + t * (b.north - b.south)),
                1 => (b.west + t * (b.east - b.west), b.south),
                2 => (b.east, b.south + t * (b.north - b.south)),
                _ => (b.west + t * (b.east - b.west), b.north),
            };
            ll.push((e, t, lon, lat));
        }
    }
    let input: String = ll.iter().map(|(_, _, lon, lat)| format!("{lon:.10} {lat:.10}\n")).collect();
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", &format!("EPSG:{epsg}"), "-t_srs", wkt, "-output_xy"], Some(&input))?;
    let xy: Vec<(f64, f64)> = out
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(|v| v.parse::<f64>());
            Some((it.next()?.ok()?, it.next()?.ok()?))
        })
        .collect();
    anyhow::ensure!(xy.len() == ll.len(), "gdaltransform returned {} of {} points", xy.len(), ll.len());
    let mut edges: EdgeSamples = Default::default();
    for ((e, t, lon, lat), (x, y)) in ll.into_iter().zip(xy) {
        let (dx, dy) = (x - gt[0], y - gt[3]);
        let col = (gt[5] * dx - gt[2] * dy) / det;
        let row = (-gt[4] * dx + gt[1] * dy) / det;
        edges[e].push((t, lon, lat, col - 0.5, row - 0.5));
    }
    Ok(edges)
}

fn edge_boxes(edges: &EdgeSamples, w: usize, h: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut boxes = Vec::with_capacity(4);
    let pad = (SEARCH + ALONG + 2) as usize;
    for (e, pts) in edges.iter().enumerate() {
        let vertical = e == 0 || e == 2;
        let (rx, ry) = if vertical { (SEARCH.max(ALONG) as usize + 2, ALONG as usize + 2) } else { (ALONG as usize + 2, SEARCH.max(ALONG) as usize + 2) };
        let (rx, ry) = (rx.max(pad), ry.max(pad));
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (usize::MAX, usize::MAX, 0usize, 0usize);
        for &(_, _, _, x, y) in pts {
            let (xr, yr) = (x.round() as isize, y.round() as isize);
            min_x = min_x.min((xr - rx as isize).max(0) as usize);
            min_y = min_y.min((yr - ry as isize).max(0) as usize);
            max_x = max_x.max(((xr + rx as isize + 1).max(0) as usize).min(w));
            max_y = max_y.max(((yr + ry as isize + 1).max(0) as usize).min(h));
        }
        if min_x < max_x && min_y < max_y {
            boxes.push((min_x, min_y, max_x, max_y));
        }
    }
    boxes
}

/// Read only the edge search regions of band `band` of `src` (chunk-sparse `tiff` decode first,
/// falling back to dense TIFF or GDAL ENVI for VRTs / paletted sources).
fn read_gray(gdal: &Gdal, src: &Path, band: usize, w: usize, h: usize, edges: &EdgeSamples, tmp: &Path) -> Result<Gray> {
    if src.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff")) {
        let boxes = edge_boxes(edges, w, h);
        if let Ok(sp) = crate::raster::read_band_boxes_u8(src, band, &boxes) {
            if sp.w == w && sp.h == h {
                return Ok(Gray { w, h, px: Vec::new(), sparse: Some(sp) });
            }
        }
        if let Ok((tw, th, px)) = crate::raster::read_band_u8(src, band) {
            if tw == w && th == h && px.len() >= w * h {
                return Ok(Gray { w, h, px, sparse: None });
            }
        }
    }
    gdal.run("gdal_translate", &[std::ffi::OsStr::new("-q"), "-of".as_ref(), "ENVI".as_ref(), "-ot".as_ref(), "Byte".as_ref(), "-b".as_ref(), band.to_string().as_ref(), src.as_os_str(), tmp.as_os_str()])?;
    let px = std::fs::read(tmp);
    for ext in ["", ".hdr", ".aux.xml"] {
        let _ = std::fs::remove_file(PathBuf::from(format!("{}{ext}", tmp.display())));
    }
    let _ = std::fs::remove_file(tmp.with_extension("hdr"));
    let px = px?;
    anyhow::ensure!(px.len() >= w * h, "short read of {}", src.display());
    Ok(Gray { w, h, px, sparse: None })
}

/// Measure the neatline of `src` (RGB or its RGB VRT) and, when the deviation is worth
/// correcting, write `out_vrt` carrying the GCPs (lon/lat in the map datum). Returns the
/// correction record and the VRT to warp from (None = keep the file's georeferencing).
pub fn correct(gdal: &Gdal, src: &Path, info: &serde_json::Value, b: &Bounds, datum: &Datum, out_vrt: &Path) -> Result<(Correction, Option<PathBuf>)> {
    let w = info["size"][0].as_u64().unwrap_or(0) as usize;
    let h = info["size"][1].as_u64().unwrap_or(0) as usize;
    anyhow::ensure!(w > 0 && h > 0, "no raster size");
    let edges = expected(gdal, info, b, datum)?;
    let bands = info["bands"].as_array().map(|b| b.len()).unwrap_or(1);
    let img = read_gray(gdal, src, if bands >= 3 { 2 } else { 1 }, w, h, &edges, &out_vrt.with_extension("gray"))?;
    let (gcps, found) = detect(&img, &edges);
    drop(img);
    let n = gcps.len();
    let mean_px = if n > 0 { gcps.iter().map(|g| g.dev.abs()).sum::<f64>() / n as f64 } else { 0.0 };
    let max_px = gcps.iter().map(|g| g.dev.abs()).fold(0.0, f64::max);
    let edges_n = found.iter().filter(|f| **f).count();
    let both_axes = (found[0] || found[2]) && (found[1] || found[3]);
    let mut rec = Correction { edges_found: found, gcps: n, order: 0, mean_px, max_px, note: String::new() };
    if edges_n < 3 || !both_axes {
        rec.note = format!("neatline found on {edges_n} edges; georeferencing kept");
        return Ok((rec, None));
    }
    if max_px < NEGLIGIBLE_PX {
        rec.note = "deviation negligible; georeferencing kept".into();
        return Ok((rec, None));
    }
    rec.order = if edges_n == 4 { 2 } else { 1 };
    let epsg = datum.geographic_epsg().context("no geographic CRS")?;
    let mut args: Vec<String> = vec!["-q".into(), "-of".into(), "VRT".into(), "-a_srs".into(), format!("EPSG:{epsg}")];
    for g in &gcps {
        args.extend(["-gcp".into(), format!("{:.3}", g.px), format!("{:.3}", g.py), format!("{:.10}", g.lon), format!("{:.10}", g.lat)]);
    }
    args.push(src.to_string_lossy().into_owned());
    args.push(out_vrt.to_string_lossy().into_owned());
    gdal.run("gdal_translate", &args).context("GCP VRT")?;
    Ok((rec, Some(out_vrt.to_path_buf())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White collar, a 2 px black neatline drawn `shift` px off the expected rectangle on the
    /// east edge only, grey-green map inside with a dark road parallel to the west edge.
    fn sheet(shift: i64) -> (Gray, EdgeSamples) {
        let (w, h) = (600usize, 700usize);
        let (x0, y0, x1, y1) = (100i64, 100i64, 500i64, 600i64);
        let mut px = vec![245u8; w * h];
        for y in 0..h as i64 {
            for x in 0..w as i64 {
                let inside = x > x0 && x < x1 + shift && y > y0 && y < y1;
                let mut v = if inside { 190 } else { 245 };
                if inside && (x - (x0 + 15)).abs() <= 1 {
                    v = 60; // road inside, parallel to the west neatline
                }
                let on = |a: i64, b: i64| (a - b).abs() <= 1;
                if (y >= y0 && y <= y1) && (on(x, x0) || on(x, x1 + shift)) || (x >= x0 && x <= x1 + shift) && (on(y, y0) || on(y, y1)) {
                    v = 20;
                }
                px[y as usize * w + x as usize] = v;
            }
        }
        let mut edges: EdgeSamples = Default::default();
        for k in 0..SAMPLES {
            let t = 0.04 + 0.92 * (k as f64 + 0.5) / SAMPLES as f64;
            let yy = y1 as f64 - t * (y1 - y0) as f64;
            let xx = x0 as f64 + t * (x1 - x0) as f64;
            edges[0].push((t, 0.0, t, x0 as f64, yy));
            edges[1].push((t, t, 0.0, xx, y1 as f64));
            edges[2].push((t, 1.0, t, x1 as f64, yy));
            edges[3].push((t, t, 1.0, xx, y0 as f64));
        }
        (Gray { w, h, px, sparse: None }, edges)
    }

    #[test]
    fn finds_shifted_edge_and_ignores_parallel_road() {
        let (img, edges) = sheet(6);
        let (gcps, found) = detect(&img, &edges);
        assert_eq!(found, [true; 4]);
        let east: Vec<&Gcp> = gcps.iter().filter(|g| g.lon == 1.0).collect();
        assert!(east.len() >= MIN_INLIERS);
        assert!(east.iter().all(|g| (g.dev - 6.0).abs() < 0.6), "east devs {:?}", east.iter().map(|g| g.dev).collect::<Vec<_>>());
        let west: Vec<&Gcp> = gcps.iter().filter(|g| g.lon == 0.0).collect();
        assert!(west.iter().all(|g| g.dev.abs() < 0.6), "west picked the road");
    }

    #[test]
    fn aligned_sheet_has_no_deviation() {
        let (img, edges) = sheet(0);
        let (gcps, found) = detect(&img, &edges);
        assert_eq!(found, [true; 4]);
        assert!(gcps.iter().all(|g| g.dev.abs() < 0.6));
    }

    #[test]
    fn missing_line_is_not_invented() {
        let mut img = Gray { w: 200, h: 200, px: vec![200u8; 40_000], sparse: None };
        img.px[0] = 0;
        let mut edges: EdgeSamples = Default::default();
        for k in 0..SAMPLES {
            edges[0].push((k as f64, 0.0, 0.0, 100.0, 40.0 + 5.0 * k as f64));
        }
        let (gcps, found) = detect(&img, &edges);
        assert!(gcps.is_empty() && !found[0]);
    }
}

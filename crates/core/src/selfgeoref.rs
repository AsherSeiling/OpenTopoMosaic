//! Self-georeferencing of a rasterised GeoPDF that carries no registration of its own.
//!
//! Every GeoPDF sampled so far is registered (the HTMC "Unregistered" scans have no published
//! *GeoTIFF*, but their `_geo.pdf` has TerraGo georeferencing), so this is the fallback: the printed
//! neatline of a quadrangle is a lat/long rectangle of known bounds. Its four outermost long dark
//! lines are located by row/column projections, the rectangle whose aspect matches the catalog
//! bounds wins, and the raster gets a geographic geotransform (`-a_ullr`) in the map datum. The
//! normal `distortion` fit in `clip` then verifies and refines it (and `clip` quarantines the sheet
//! unless that fit is confident), so a wrong guess never reaches a mosaic.

use crate::{Bounds, Datum, Gdal};
use anyhow::{bail, Context, Result};
use std::path::Path;

/// Bump when the detection changes.
pub const SELF_GEOREF_VERSION: u32 = 1;
/// A pixel counts as neatline ink below this luminance.
const DARK: u8 = 100;
/// A projection run is a line candidate at this share of the strongest run.
const RUN_MIN_SHARE: f64 = 0.45;
/// Thickest accepted neatline (px).
const MAX_THICK: usize = 16;
/// Image margin ignored (scanner / page borders), share of the dimension.
const MARGIN: f64 = 0.004;
/// Allowed relative aspect error between the found rectangle and the catalog bounds.
const ASPECT_TOL: f64 = 0.010;

/// Neatline rectangle in pixel-edge coordinates (x to the right, y down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeatlineRect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

/// Ground aspect (width / height) of a lat/long rectangle (WGS84 metres per degree series).
pub fn ground_aspect(b: &Bounds) -> f64 {
    let phi = ((b.south + b.north) / 2.0).to_radians();
    let m_lat = 111_132.954 - 559.822 * (2.0 * phi).cos() + 1.175 * (4.0 * phi).cos();
    let m_lon = 111_412.84 * phi.cos() - 93.5 * (3.0 * phi).cos();
    (b.east - b.west) * m_lon / ((b.north - b.south) * m_lat)
}

/// Line candidates of one projection: (centre, strength) of runs above `RUN_MIN_SHARE` of the max.
fn runs(proj: &[u32], margin: usize) -> Vec<(f64, f64)> {
    let n = proj.len();
    let max = proj[margin..n - margin].iter().copied().max().unwrap_or(0) as f64;
    if max <= 0.0 {
        return vec![];
    }
    let thr = max * RUN_MIN_SHARE;
    let mut out = Vec::new();
    let mut i = margin;
    while i < n - margin {
        if proj[i] as f64 >= thr {
            let s = i;
            let mut gap = 0;
            let mut e = i;
            while e < n - margin && (proj[e] as f64 >= thr || gap < 1) {
                gap = if proj[e] as f64 >= thr { 0 } else { gap + 1 };
                e += 1;
            }
            let end = e - gap; // exclusive
            if end - s <= MAX_THICK {
                let wsum: f64 = (s..end).map(|k| proj[k] as f64).sum();
                let c: f64 = (s..end).map(|k| (k as f64 + 0.5) * proj[k] as f64).sum::<f64>() / wsum;
                out.push((c, wsum));
            }
            i = e;
        } else {
            i += 1;
        }
    }
    out
}

/// Find the neatline rectangle of a grey image whose width/height ratio must be `aspect`
/// (within 1 %). The best-fitting aspect wins; None when no rectangle qualifies.
pub fn locate_neatline(px: &[u8], w: usize, h: usize, aspect: f64) -> Option<NeatlineRect> {
    if w < 64 || h < 64 || px.len() < w * h {
        return None;
    }
    let (mx, my) = (((w as f64 * MARGIN) as usize).max(2), ((h as f64 * MARGIN) as usize).max(2));
    let mut rows = vec![0u32; h];
    let mut cols = vec![0u32; w];
    for y in 0..h {
        let line = &px[y * w..(y + 1) * w];
        let mut n = 0u32;
        for (x, &v) in line.iter().enumerate() {
            if v < DARK {
                n += 1;
                cols[x] += 1;
            }
        }
        rows[y] = n;
    }
    let ys = runs(&rows, my);
    let xs = runs(&cols, mx);
    let mut best: Option<(f64, NeatlineRect)> = None;
    for (i, &(ya, _)) in ys.iter().enumerate() {
        for &(yb, _) in &ys[i + 1..] {
            for (j, &(xa, _)) in xs.iter().enumerate() {
                for &(xb, _) in &xs[j + 1..] {
                    let (rw, rh) = (xb - xa, yb - ya);
                    if rw < 0.2 * w as f64 || rh < 0.2 * h as f64 {
                        continue;
                    }
                    let err = ((rw / rh) / aspect - 1.0).abs();
                    if err <= ASPECT_TOL && best.is_none_or(|(e, _)| err < e) {
                        best = Some((err, NeatlineRect { x0: xa, y0: ya, x1: xb, y1: yb }));
                    }
                }
            }
        }
    }
    best.map(|(_, r)| r)
}

/// Geotransform extent `[ulx, uly, lrx, lry]` (degrees, map datum) of the whole `w` x `h` raster
/// when its neatline rectangle `r` is the lat/long rectangle `b`.
pub fn ullr(r: &NeatlineRect, b: &Bounds, w: usize, h: usize) -> [f64; 4] {
    let psx = (b.east - b.west) / (r.x1 - r.x0);
    let psy = (b.north - b.south) / (r.y1 - r.y0);
    let (ulx, uly) = (b.west - r.x0 * psx, b.north + r.y0 * psy);
    [ulx, uly, ulx + w as f64 * psx, uly - h as f64 * psy]
}

/// Band 2 (or the only band) of `src` as 8-bit samples: pure-Rust TIFF decode when the whole band fits
/// the decoder limits, else GDAL ENVI through `tmp` (removed afterwards).
pub fn read_gray(gdal: &Gdal, src: &Path, tmp: &Path) -> Result<(usize, usize, Vec<u8>)> {
    if let Ok(g) = crate::raster::read_band_u8(src, 2).or_else(|_| crate::raster::read_band_u8(src, 1)) {
        return Ok(g);
    }
    let info = gdal.info_json(src)?;
    let (w, h) = (info["size"][0].as_u64().unwrap_or(0) as usize, info["size"][1].as_u64().unwrap_or(0) as usize);
    let band = if info["bands"].as_array().map(|b| b.len()).unwrap_or(1) >= 3 { "2" } else { "1" };
    let res = gdal.run("gdal_translate", &[std::ffi::OsStr::new("-q"), "-of".as_ref(), "ENVI".as_ref(), "-ot".as_ref(), "Byte".as_ref(), "-b".as_ref(), band.as_ref(), src.as_os_str(), tmp.as_os_str()]);
    let px = res.and_then(|_| Ok(std::fs::read(tmp)?));
    for ext in ["", ".hdr", ".aux.xml"] {
        let _ = std::fs::remove_file(std::path::PathBuf::from(format!("{}{ext}", tmp.display())));
    }
    let _ = std::fs::remove_file(tmp.with_extension("hdr"));
    let px = px?;
    anyhow::ensure!(w > 0 && h > 0 && px.len() >= w * h, "short read of {}", src.display());
    Ok((w, h, px))
}

/// Georeference the unregistered raster `src` (tiled TIFF, RGB) into `dest` from the printed neatline.
/// Returns the located neatline rectangle (pixels).
pub fn self_georeference(gdal: &Gdal, src: &Path, b: &Bounds, datum: &Datum, dest: &Path) -> Result<NeatlineRect> {
    let epsg = datum.geographic_epsg().context("no geographic CRS for the map datum")?;
    let (w, h, px) = read_gray(gdal, src, &dest.with_extension("gray")).context("reading the raster")?;
    let Some(r) = locate_neatline(&px, w, h, ground_aspect(b)) else {
        bail!("no neatline rectangle with the catalog aspect {:.4} found", ground_aspect(b));
    };
    drop(px);
    let e = ullr(&r, b, w, h);
    let args: Vec<std::ffi::OsString> = ["-q", "-of", "GTiff", "-co", "TILED=YES", "-co", "COMPRESS=ZSTD", "-co", "PREDICTOR=2", "-co", "BIGTIFF=IF_SAFER", "-a_srs"]
        .iter()
        .map(Into::into)
        .chain([format!("EPSG:{epsg}").into(), "-a_ullr".into()])
        .chain(e.iter().map(|v| format!("{v:.12}").into()))
        .chain([src.as_os_str().to_owned(), dest.as_os_str().to_owned()])
        .collect();
    gdal.run("gdal_translate", &args)?;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White collar with text-like dark blobs, a 3 px neatline rectangle, an outer thin frame
    /// with a different aspect, and a mid-grey map inside.
    fn sheet(w: usize, h: usize, r: (usize, usize, usize, usize)) -> Vec<u8> {
        let mut px = vec![245u8; w * h];
        let (x0, y0, x1, y1) = r;
        for y in 0..h {
            for x in 0..w {
                let inside = x > x0 && x < x1 && y > y0 && y < y1;
                if inside {
                    px[y * w + x] = 190;
                }
                let on = |a: usize, b: usize| a.abs_diff(b) <= 1;
                if (y >= y0 && y <= y1 && (on(x, x0) || on(x, x1))) || (x >= x0 && x <= x1 && (on(y, y0) || on(y, y1))) {
                    px[y * w + x] = 15;
                }
                // outer frame 40 px outside, 1 px thick (different aspect)
                let (fx0, fy0, fx1, fy1) = (x0 - 40, y0 - 40, x1 + 40, y1 + 40);
                if (y >= fy0 && y <= fy1 && (x == fx0 || x == fx1)) || (x >= fx0 && x <= fx1 && (y == fy0 || y == fy1)) {
                    px[y * w + x] = 30;
                }
                // a dark text blob in the collar
                if (10..14).contains(&y) && (100..400).contains(&x) {
                    px[y * w + x] = 20;
                }
            }
        }
        px
    }

    #[test]
    fn finds_the_neatline_within_a_pixel_and_prefers_the_aspect_match() {
        let (w, h) = (1200usize, 1400usize);
        let r = (150usize, 180usize, 1040usize, 1230usize); // aspect 890/1050
        let px = sheet(w, h, r);
        let aspect = 890.0 / 1050.0;
        let f = locate_neatline(&px, w, h, aspect).expect("found");
        // line centres at pixel-edge coordinates r + 0.5
        for (got, want) in [(f.x0, r.0), (f.y0, r.1), (f.x1, r.2), (f.y1, r.3)] {
            assert!((got - (want as f64 + 0.5)).abs() < 1.0, "{f:?}");
        }
        // wrong aspect: nothing qualifies
        assert!(locate_neatline(&px, w, h, 1.3).is_none());
    }

    #[test]
    fn ullr_maps_the_neatline_onto_the_bounds() {
        let b = Bounds { west: -156.0, south: 20.1833333, east: -155.875, north: 20.3083333 };
        let r = NeatlineRect { x0: 150.5, y0: 180.5, x1: 1040.5, y1: 1230.5 };
        let e = ullr(&r, &b, 1200, 1400);
        let psx = (b.east - b.west) / 890.0;
        let psy = (b.north - b.south) / 1050.0;
        assert!((e[0] + 150.5 * psx - b.west).abs() < 1e-12 && (e[1] - 180.5 * psy - b.north).abs() < 1e-12);
        assert!((e[0] + 1040.5 * psx - b.east).abs() < 1e-9);
        assert!((e[1] - 1230.5 * psy - b.south).abs() < 1e-9);
        assert!((ground_aspect(&b) - 0.9438).abs() < 0.002, "{}", ground_aspect(&b));
    }
}

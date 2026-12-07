//! Small geometry helpers (no datum transforms here — GDAL/PROJ does those).

use crate::model::{Bounds, Datum};
use crate::Gdal;
use anyhow::Result;

/// Reproject `pts` (traditional x/y = lon/lat or easting/northing order) from `src` to `dst`
/// (e.g. `"EPSG:4267"`) with ONE `gdaltransform -output_xy` process (15 significant digits:
/// ~1e-13 deg / ~1e-8 m at Web-Mercator scale). Returns the input unchanged when `src == dst`
/// or `pts` is empty, without spawning anything.
pub fn transform_points(gdal: &Gdal, src: &str, dst: &str, pts: &[[f64; 2]]) -> Result<Vec<[f64; 2]>> {
    if src == dst || pts.is_empty() {
        return Ok(pts.to_vec());
    }
    let input: String = pts.iter().map(|p| format!("{} {}\n", p[0], p[1])).collect();
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", src, "-t_srs", dst, "-output_xy"], Some(&input))?;
    let v: Vec<[f64; 2]> = out
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().filter_map(|t| t.parse::<f64>().ok());
            Some([it.next()?, it.next()?])
        })
        .collect();
    anyhow::ensure!(v.len() == pts.len(), "gdaltransform {src}->{dst} returned {} of {} points", v.len(), pts.len());
    Ok(v)
}

/// Resolution (m/px) of Web-Mercator zoom level `z` with 256 px tiles.
pub fn zoom_res(z: u8) -> f64 {
    2.0 * 20037508.342789244 / (256.0 * f64::powi(2.0, z as i32))
}

/// Finest zoom level whose resolution is not finer than `native / (1 + tolerance)`.
/// tolerance = 0 means never upsample past the native pixel size.
pub fn pick_zoom(native_res_3857: f64, tolerance: f64) -> u8 {
    let limit = native_res_3857 / (1.0 + tolerance.max(0.0));
    let mut z = 0u8;
    while z < 24 && zoom_res(z + 1) >= limit - 1e-9 {
        z += 1;
    }
    z
}

/// Convert a ground pixel size (metres, e.g. from a polyconic or UTM GeoTIFF)
/// to the equivalent EPSG:3857 pixel size at latitude `lat` (scale = 1/cos(lat)).
pub fn ground_to_3857(ground_m: f64, lat_deg: f64) -> f64 {
    ground_m / lat_deg.to_radians().cos()
}

/// Closed ring of the neatline densified to `n` vertices per edge, counter-clockwise
/// starting at SW. Length = 4n + 1.
pub fn densified_ring(b: &Bounds, n: usize) -> Vec<[f64; 2]> {
    let n = n.max(1);
    let mut pts = Vec::with_capacity(4 * n + 1);
    for i in 0..n {
        let t = i as f64 / n as f64;
        pts.push([b.west + (b.east - b.west) * t, b.south]);
    }
    for i in 0..n {
        let t = i as f64 / n as f64;
        pts.push([b.east, b.south + (b.north - b.south) * t]);
    }
    for i in 0..n {
        let t = i as f64 / n as f64;
        pts.push([b.east - (b.east - b.west) * t, b.north]);
    }
    for i in 0..n {
        let t = i as f64 / n as f64;
        pts.push([b.west, b.north - (b.north - b.south) * t]);
    }
    pts.push(pts[0]);
    pts
}

/// GeoJSON FeatureCollection text for a densified neatline in the given datum,
/// suitable for `gdalwarp -cutline`. Returns None for an unsupported datum.
pub fn cutline_geojson(b: &Bounds, datum: &Datum, n: usize) -> Option<String> {
    let epsg = datum.geographic_epsg()?;
    let ring = densified_ring(b, n);
    let coords: Vec<String> = ring.iter().map(|p| format!("[{:.9},{:.9}]", p[0], p[1])).collect();
    Some(format!(
        r#"{{"type":"FeatureCollection","crs":{{"type":"name","properties":{{"name":"EPSG:{epsg}"}}}},"features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"Polygon","coordinates":[[{}]]}}}}]}}"#,
        coords.join(",")
    ))
}

/// Densified rings of a gap-fill region: one closed ring per (disjoint) rectangle.
pub fn region_rings(region: &crate::model::FillRegion, n: usize) -> Vec<Vec<[f64; 2]>> {
    region.rects.iter().map(|r| densified_ring(&Bounds { west: r[0], south: r[1], east: r[2], north: r[3] }, n)).collect()
}

/// As `cutline_geojson`, for the part of the neatline a gap-fill sheet is used for: a MultiPolygon
/// of the region's disjoint rectangles (already clamped to the footprint by `select`).
pub fn cutline_geojson_region(region: &crate::model::FillRegion, datum: &Datum, n: usize) -> Option<String> {
    let epsg = datum.geographic_epsg()?;
    let polys: Vec<String> = region_rings(region, n)
        .iter()
        .map(|ring| {
            let coords: Vec<String> = ring.iter().map(|p| format!("[{:.9},{:.9}]", p[0], p[1])).collect();
            format!("[[{}]]", coords.join(","))
        })
        .collect();
    Some(format!(
        r#"{{"type":"FeatureCollection","crs":{{"type":"name","properties":{{"name":"EPSG:{epsg}"}}}},"features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"MultiPolygon","coordinates":[{}]}}}}]}}"#,
        polys.join(",")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zooms() {
        assert!((zoom_res(15) - 4.777314267823516).abs() < 1e-9);
        // 24k sheet at 36N: 2.032 m ground -> ~2.51 m in 3857 -> z15 strict, z16 with 10%.
        let n = ground_to_3857(2.032, 36.19);
        assert_eq!(pick_zoom(n, 0.0), 15);
        assert_eq!(pick_zoom(n, 0.10), 16);
        // 250k: 21.17 m -> ~26.2 -> z12
        assert_eq!(pick_zoom(ground_to_3857(21.1667, 36.0), 0.0), 12);
        // exact match counts as not upsampling
        assert_eq!(pick_zoom(zoom_res(14), 0.0), 14);
    }

    #[test]
    fn ring() {
        let b = Bounds { west: -86.0, south: 36.0, east: -85.875, north: 36.125 };
        let r = densified_ring(&b, 100);
        assert_eq!(r.len(), 401);
        assert_eq!(r[0], r[400]);
        assert_eq!(r[100], [-85.875, 36.0]);
        let gj = cutline_geojson(&b, &Datum::Nad27, 4).unwrap();
        assert!(gj.contains("EPSG:4267"));
        assert!(cutline_geojson(&b, &Datum::Other("x".into()), 4).is_none());
    }
}

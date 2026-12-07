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

/// Shortest filler/primary (or filler/filler) shared-edge stretch worth a seam (degrees, ~55 m = 23 px).
pub const MIN_FILLER_SEAM_DEG: f64 = 5e-4;

/// The stretch of the neatline edge shared by `a` (west sheet for `ew`, south sheet otherwise) and `b`
/// that a seam may be measured / repaired on when at least one of them is a gap filler cut to a fill
/// region (`ra` / `rb`; None for a primary). Returns `(from, to)` along the edge (latitudes for `ew`,
/// longitudes otherwise), in the sheets' map-datum coordinates.
///
/// Both REAL neatline edges must coincide in true space, which holds when the two sheets share a map
/// datum (equal catalog bounds on one graticule are the same ground line); and every filler's region
/// must actually reach the edge (a region boundary that is not the neatline is no seam). Several
/// disjoint stretches reduce to the longest one. None when the datums differ, the sheets do not share
/// the edge, or the stretch is shorter than `MIN_FILLER_SEAM_DEG`.
pub fn filler_edge_stretch(a: &crate::model::Sheet, b: &crate::model::Sheet, ew: bool, ra: Option<&crate::model::FillRegion>, rb: Option<&crate::model::FillRegion>) -> Option<(f64, f64)> {
    const EPS: f64 = 1e-7;
    if a.catalog_datum() != b.catalog_datum() {
        return None;
    }
    let (ab, bb) = (&a.bounds, &b.bounds);
    let (edge_a, edge_b, lo, hi) = if ew {
        (ab.east, bb.west, ab.south.max(bb.south), ab.north.min(bb.north))
    } else {
        (ab.north, bb.south, ab.west.max(bb.west), ab.east.min(bb.east))
    };
    if (edge_a - edge_b).abs() > EPS || hi - lo < MIN_FILLER_SEAM_DEG {
        return None;
    }
    let edge = edge_a;
    // Intervals along the edge that a filler's region touches (the region's far side lies ON the edge).
    let touching = |r: &crate::model::FillRegion, is_first: bool| -> Vec<(f64, f64)> {
        let mut v: Vec<(f64, f64)> = r
            .rects
            .iter()
            .filter_map(|q| {
                let reaches = match (ew, is_first) {
                    (true, true) => q[2] >= edge - EPS && q[0] < edge,
                    (true, false) => q[0] <= edge + EPS && q[2] > edge,
                    (false, true) => q[3] >= edge - EPS && q[1] < edge,
                    (false, false) => q[1] <= edge + EPS && q[3] > edge,
                };
                reaches.then(|| if ew { (q[1], q[3]) } else { (q[0], q[2]) })
            })
            .collect();
        v.sort_by(|x, y| x.0.total_cmp(&y.0));
        let mut out: Vec<(f64, f64)> = Vec::new();
        for (s, e) in v {
            match out.last_mut() {
                Some(l) if s <= l.1 + EPS => l.1 = l.1.max(e),
                _ => out.push((s, e)),
            }
        }
        out
    };
    let mut stretches = vec![(lo, hi)];
    for (region, is_first) in [(ra, true), (rb, false)] {
        let Some(r) = region else { continue };
        let t = touching(r, is_first);
        stretches = stretches
            .iter()
            .flat_map(|&(s0, e0)| t.iter().filter_map(move |&(s1, e1)| (s0.max(s1) < e0.min(e1)).then_some((s0.max(s1), e0.min(e1)))))
            .collect();
    }
    stretches.into_iter().filter(|(s, e)| e - s >= MIN_FILLER_SEAM_DEG).max_by(|x, y| (x.1 - x.0).total_cmp(&(y.1 - y.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(id: u64, w: f64, s: f64, datum: &str) -> crate::model::Sheet {
        crate::model::Sheet {
            scan_id: id,
            map_name: String::new(),
            state: "Hawaii".into(),
            scale: 24000,
            bounds: Bounds { west: w, south: s, east: w + 0.125, north: s + 0.125 },
            date_on_map: Some(1995),
            imprint_year: None,
            datum: datum.into(),
            projection: String::new(),
            print_release: String::new(),
            publishers: String::new(),
            grid_size: String::new(),
            geotiff_url: String::new(),
            variations: String::new(),
        }
    }

    #[test]
    fn filler_edge_stretch_needs_the_neatline_and_one_datum() {
        use crate::model::FillRegion;
        let a = quad(1, -155.625, 20.0, "NAD83");
        let f = quad(2, -155.5, 20.0, "NAD83");
        // Region reaching the shared edge x = -155.5 over lat 20.01..20.06 (+ a separate bit at 20.1..20.105).
        let reaching = FillRegion { rects: vec![[-155.49, 20.01, -155.4, 20.06], [-155.5, 20.1, -155.4, 20.105]] };
        // The filler is the east sheet: its region must touch its west neatline (x = -155.5).
        let r = FillRegion { rects: vec![[-155.5, 20.01, -155.45, 20.06], [-155.5, 20.1, -155.45, 20.105]] };
        assert_eq!(filler_edge_stretch(&a, &f, true, None, Some(&r)), Some((20.01, 20.06)), "longest stretch");
        // A region that stays inside the sheet (its boundary is not the neatline) has no seam.
        let inner = FillRegion { rects: vec![[-155.49, 20.01, -155.4, 20.06]] };
        assert_eq!(filler_edge_stretch(&a, &f, true, None, Some(&inner)), None);
        assert!(reaching.rects.len() == 2);
        // Filler on the west side: region must reach x = -155.5 from the west.
        let west = FillRegion { rects: vec![[-155.55, 20.02, -155.5, 20.09]] };
        let f2 = quad(3, -155.625, 20.0, "NAD83");
        let b = quad(4, -155.5, 20.0, "NAD83");
        assert_eq!(filler_edge_stretch(&f2, &b, true, Some(&west), None), Some((20.02, 20.09)));
        // Two fillers: intersection of both stretches.
        let east2 = FillRegion { rects: vec![[-155.5, 20.05, -155.45, 20.12]] };
        assert_eq!(filler_edge_stretch(&f2, &f, true, Some(&west), Some(&east2)), Some((20.05, 20.09)));
        // Different map datums: the true edges do not coincide.
        let old = quad(5, -155.5, 20.0, "Old Hawaiian");
        assert_eq!(filler_edge_stretch(&a, &old, true, None, Some(&r)), None);
        // North-south edge (a = south sheet).
        let s = quad(6, -155.625, 19.875, "NAD83");
        let n = quad(7, -155.625, 20.0, "NAD83");
        let nreg = FillRegion { rects: vec![[-155.6, 20.0, -155.55, 20.01]] };
        assert_eq!(filler_edge_stretch(&s, &n, false, None, Some(&nreg)), Some((-155.6, -155.55)));
        // Too short to repair.
        let tiny = FillRegion { rects: vec![[-155.5, 20.01, -155.45, 20.0102]] };
        assert_eq!(filler_edge_stretch(&a, &f, true, None, Some(&tiny)), None);
    }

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

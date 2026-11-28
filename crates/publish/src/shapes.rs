//! Zipped shapefiles written after every mosaic build (NAD83 geographic, EPSG:4269):
//! - `frames`: every sheet used in a published mosaic, with catalog, file, QA, colour and
//!   availability attributes (for statistics over any selected area later, e.g. at CONUS scale).
//! - `quads_all`: every catalog edition in the band(s) around the AOI, used or not.
//! - `seams`: shared sheet edges with their measured residue / colour step / repair.
//!
//! Shapefile field names are <= 10 characters.

use anyhow::{Context, Result};
use histopo_core::report::read_json;
use histopo_core::{geom, ClippedSheet, Config, Gdal, Layout, Plan, Quarantine, Sheet};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

pub fn shapefile_dir(layout: &Layout) -> PathBuf {
    layout.aoi_dir().join("shapefiles")
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ShapesReport {
    pub frames: Option<String>,
    pub frames_features: usize,
    pub quads_all: Option<String>,
    pub quads_all_features: usize,
    pub seams: Option<String>,
    pub seams_features: usize,
}

/// Write `features` (grouped by source EPSG) as `<dir>/<name>.shp.zip` in EPSG:4269.
fn write_zip(gdal: &Gdal, layout: &Layout, name: &str, geom_type: &str, groups: BTreeMap<u32, Vec<Value>>) -> Result<Option<PathBuf>> {
    if groups.values().all(|v| v.is_empty()) {
        return Ok(None);
    }
    let dir = shapefile_dir(layout);
    std::fs::create_dir_all(&dir)?;
    let scratch = layout.scratch_dir();
    std::fs::create_dir_all(&scratch)?;
    let gpkg = scratch.join(format!("{name}.gpkg"));
    let _ = std::fs::remove_file(&gpkg);
    let mut first = true;
    for (epsg, feats) in groups.into_iter().filter(|(_, v)| !v.is_empty()) {
        let src = scratch.join(format!("{name}_{epsg}.geojson"));
        let fc = json!({"type": "FeatureCollection", "crs": {"type": "name", "properties": {"name": format!("EPSG:{epsg}")}}, "features": feats});
        std::fs::write(&src, serde_json::to_vec(&fc)?)?;
        let mut args: Vec<String> = vec!["-f".into(), "GPKG".into()];
        if !first {
            args.extend(["-update".into(), "-append".into()]);
        }
        args.extend(["-s_srs", &format!("EPSG:{epsg}"), "-t_srs", "EPSG:4269", "-nln", name, "-nlt", geom_type].map(String::from));
        args.push(gpkg.display().to_string());
        args.push(src.display().to_string());
        gdal.run("ogr2ogr", &args).with_context(|| format!("{name}: EPSG:{epsg} -> GPKG"))?;
        let _ = std::fs::remove_file(&src);
        first = false;
    }
    let zip = dir.join(format!("{name}.shp.zip"));
    let _ = std::fs::remove_file(&zip);
    let args: Vec<String> = ["-f", "ESRI Shapefile", "-lco", "ENCODING=UTF-8", "-nln", name].map(String::from).into_iter().chain([zip.display().to_string(), gpkg.display().to_string()]).collect();
    gdal.run("ogr2ogr", &args).with_context(|| format!("{name}: GPKG -> shapefile zip"))?;
    let _ = std::fs::remove_file(&gpkg);
    Ok(Some(zip))
}

fn area_km2(s: &Sheet) -> f64 {
    let b = &s.bounds;
    let lat = ((b.south + b.north) / 2.0).to_radians();
    (b.east - b.west) * 111.320 * lat.cos() * (b.north - b.south) * 110.574
}

fn ring(s: &Sheet) -> Value {
    json!({"type": "Polygon", "coordinates": [geom::densified_ring(&s.bounds, 25)]})
}

/// Per map (name, state, scale, grid): (editions, first year, last year).
type EditionStats = HashMap<(String, String, u32, String), (usize, i32, i32)>;

/// Edition statistics per map: (count, first year, last year).
fn edition_stats(available: &[Sheet]) -> EditionStats {
    let mut m: EditionStats = HashMap::new();
    for s in available {
        let Some(y) = s.date_on_map else { continue };
        let e = m.entry((s.map_name.clone(), s.state.clone(), s.scale, s.grid_size.clone())).or_insert((0, i32::MAX, i32::MIN));
        e.0 += 1;
        e.1 = e.1.min(y);
        e.2 = e.2.max(y);
    }
    m
}

/// Write frames, quads_all and seams shapefiles. `available` = catalog sheets in the
/// configured bands around the AOI.
pub fn write_shapes(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, available: &[Sheet]) -> Result<ShapesReport> {
    let _ = cfg;
    let quarantine = Quarantine::load(layout);
    let woodland: HashMap<u64, f64> = read_json(&layout.catalog_dir().join("woodland.json")).unwrap_or_default();
    let qa: Value = read_json(&layout.report("qa")).unwrap_or(Value::Null);
    let qa_by: HashMap<u64, &Value> = qa["sheets"].as_array().map(|a| a.iter().filter_map(|s| Some((s["scan_id"].as_u64()?, s))).collect()).unwrap_or_default();
    let stats = edition_stats(available);
    let built = chrono_now();
    let mut rep = ShapesReport::default();

    // ---- frames
    let mut frames: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
    for l in plan.layers.iter().filter(|l| l.publish) {
        let color: Value = read_json(&layout.report(&format!("color_{}_{}", l.epoch, l.band))).unwrap_or(Value::Null);
        let col_by: HashMap<u64, &Value> = color["sheets"].as_array().map(|a| a.iter().filter_map(|s| Some((s["scan_id"].as_u64()?, s))).collect()).unwrap_or_default();
        for id in &l.sheets {
            let Some(s) = plan.sheets.get(id) else { continue };
            let Some(epsg) = s.catalog_datum().geographic_epsg() else { continue };
            let sc: Option<ClippedSheet> = read_json(&layout.clipped_meta(&l.band, *id)).ok();
            let q = qa_by.get(id);
            let qa_status = if quarantine.contains(*id) {
                "quarantined"
            } else {
                match q.and_then(|q| q["passed"].as_bool()) {
                    Some(true) => "pass",
                    Some(false) => "fail",
                    None => "unchecked",
                }
            };
            let c = col_by.get(id);
            let paper = c.and_then(|c| c["anchors"]["paper"].as_array()).map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0).round() as i64).collect::<Vec<_>>()).unwrap_or_default();
            let adjusted = c.is_some_and(|c| c["matrix"].is_array());
            let (n, y0, y1) = stats.get(&(s.map_name.clone(), s.state.clone(), s.scale, s.grid_size.clone())).copied().unwrap_or((0, 0, 0));
            frames.entry(epsg).or_default().push(json!({
                "type": "Feature",
                "geometry": ring(s),
                "properties": {
                    "scan_id": id, "name": s.map_name, "state": s.state, "year": s.date_on_map, "imprint": s.imprint_year,
                    "scale": s.scale, "grid": s.grid_size, "print_rel": s.print_release, "publisher": s.publishers,
                    "datum_cat": s.datum, "datum_file": sc.as_ref().map(|c| format!("{:?}", c.file_datum)), "proj": s.projection,
                    "epoch": l.epoch, "band": l.band, "zoom": sc.as_ref().map(|c| c.zoom), "res_m": sc.as_ref().map(|c| (c.res * 1000.0).round() / 1000.0),
                    "native_m": sc.as_ref().map(|c| (c.native_res_3857 * 1000.0).round() / 1000.0),
                    "qa": qa_status, "qa_off_px": q.and_then(|q| q["offset_px"].as_f64()).map(|v| (v * 100.0).round() / 100.0),
                    "woodland": woodland.get(id).map(|v| (v * 1000.0).round() / 1000.0),
                    "wb_adj": if adjusted { 1 } else { 0 },
                    "paper_r": paper.first(), "paper_g": paper.get(1), "paper_b": paper.get(2),
                    "editions": n, "yr_first": (n > 0).then_some(y0), "yr_last": (n > 0).then_some(y1),
                    "area_km2": (area_km2(s) * 100.0).round() / 100.0,
                    "url": s.geotiff_url, "built": built,
                }
            }));
        }
    }
    rep.frames_features = frames.values().map(Vec::len).sum();
    rep.frames = write_zip(gdal, layout, "frames", "POLYGON", frames)?.map(|p| p.display().to_string());

    // ---- all quads (catalog editions in band)
    let mut all: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
    for s in available {
        let Some(epsg) = s.catalog_datum().geographic_epsg() else { continue };
        all.entry(epsg).or_default().push(json!({
            "type": "Feature",
            "geometry": ring(s),
            "properties": {
                "scan_id": s.scan_id, "name": s.map_name, "state": s.state, "year": s.date_on_map, "imprint": s.imprint_year,
                "scale": s.scale, "grid": s.grid_size, "print_rel": s.print_release, "datum_cat": s.datum,
                "woodland": woodland.get(&s.scan_id).map(|v| (v * 1000.0).round() / 1000.0),
                "used": if plan.sheets.contains_key(&s.scan_id) { 1 } else { 0 },
                "url": s.geotiff_url,
            }
        }));
    }
    rep.quads_all_features = all.values().map(Vec::len).sum();
    rep.quads_all = write_zip(gdal, layout, "quads_all", "POLYGON", all)?.map(|p| p.display().to_string());

    // ---- seams (EPSG:3857 lines from the mosaic seam reports)
    let mut seams: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
    for l in plan.layers.iter().filter(|l| l.publish) {
        let v: Value = read_json(&layout.report(&format!("seams_{}_{}", l.epoch, l.band))).unwrap_or(Value::Null);
        for s in v.as_array().into_iter().flatten() {
            let name = |id: &Value| id.as_u64().and_then(|i| plan.sheets.get(&i)).map(|s| s.map_name.clone()).unwrap_or_default();
            let r1 = |x: &Value| x.as_f64().filter(|v| v.is_finite()).map(|v| (v * 10.0).round() / 10.0);
            seams.entry(3857).or_default().push(json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": [s["p0"], s["p1"]]},
                "properties": {
                    "sheet_a": s["a"], "sheet_b": s["b"], "name_a": name(&s["a"]), "name_b": name(&s["b"]),
                    "orient": s["orient"], "epoch": l.epoch, "band": l.band, "length_m": r1(&s["length_m"]),
                    "line_off": r1(&s["line_offset_px"]), "res_before": r1(&s["residue_before"]), "res_after": r1(&s["residue_after"]), "res_max": r1(&s["residue_after_max"]), "jog_px": r1(&s["jog_px"]), "jog_segs": s["jog_segments"].as_u64().unwrap_or(0), "jog_corr": r1(&s["jog_corr"]),
                    "gap_rows": s["gap_rows"], "col_step": r1(&s["color_step"]), "fixed_px": s["fixed_px"],
                }
            }));
        }
    }
    rep.seams_features = seams.values().map(Vec::len).sum();
    rep.seams = write_zip(gdal, layout, "seams", "LINESTRING", seams)?.map(|p| p.display().to_string());
    Ok(rep)
}

fn chrono_now() -> String {
    // seconds since epoch, ISO-like without a chrono dependency
    let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let days = s / 86400;
    let (y, m, d) = civil(days as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 -> (year, month, day) (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::civil(0), (1970, 1, 1));
        assert_eq!(super::civil(20_000), (2024, 10, 4));
    }
}

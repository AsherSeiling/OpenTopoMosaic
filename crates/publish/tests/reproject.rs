//! Regression + spawn-count test for the batched-reprojection publish writers.
//!
//! `tests/fixtures/reproject_old.json` was captured by running the previous implementation
//! (N x `ogr2ogr -s_srs/-t_srs` into a scratch GPKG, then a final conversion) on the plan built
//! here. Regenerate (only if the intended output changes) with
//! `HISTOPO_DUMP_FIXTURE=1 cargo test -p histopo-publish --test reproject`.
use histopo_core::gdal::tool_stats;
use histopo_core::{Bounds, Config, Gdal, Layout, Plan, PlannedLayer, Sheet};
use histopo_publish::{run_publish, shapes, web, write_footprints};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

fn sheet(id: u64, datum: &str, b: Bounds, scale: u32, edition: Option<i32>) -> Sheet {
    Sheet {
        scan_id: id,
        map_name: format!("Sheet {id}"),
        state: "TN".into(),
        scale,
        bounds: b,
        date_on_map: edition,
        imprint_year: Some(1983),
        datum: datum.into(),
        projection: "Polyconic".into(),
        print_release: "Standard".into(),
        publishers: "USGS".into(),
        grid_size: "7.5 x 7.5 minute".into(),
        geotiff_url: format!("https://example.invalid/{id}.tif"),
        variations: String::new(),
    }
}

fn plan() -> Plan {
    let a = Bounds { west: -85.75, south: 36.125, east: -85.625, north: 36.25 };
    let b = Bounds { west: -85.5, south: 36.0, east: -85.0, north: 36.5 };
    let c = Bounds { west: -85.625, south: 36.125, east: -85.5, north: 36.25 };
    let mut sheets = BTreeMap::new();
    sheets.insert(1, sheet(1, "NAD27", a, 24000, Some(1950)));
    sheets.insert(2, sheet(2, "NAD83", b, 100000, Some(1990)));
    sheets.insert(3, sheet(3, "NAD27", c, 24000, Some(1954)));
    let mut sheet_band = BTreeMap::new();
    sheet_band.insert(1, "24k".to_string());
    sheet_band.insert(2, "100k".to_string());
    sheet_band.insert(3, "24k".to_string());
    let lay = |e: &str, band: &str, s: Vec<u64>| PlannedLayer {
        epoch: e.into(),
        band: band.into(),
        publish: true,
        coverage: 1.0,
        aoi_coverage: 1.0,
        sheets: s,
        missing_cells: vec![],
    };
    Plan { fill_regions: Default::default(),
        aoi_name: "t".into(),
        created: "now".into(),
        sheets,
        sheet_band,
        layers: vec![lay("latest", "24k", vec![1, 3]), lay("latest", "100k", vec![2]), lay("earliest", "24k", vec![1])],
    }
}

/// (ogr2ogr, gdaltransform, ogrinfo) process spawns since `before`.
fn spawns(before: &BTreeMap<String, (u64, f64)>) -> (u64, u64, u64) {
    let d = histopo_core::gdal::tool_stats_delta(before, &tool_stats());
    let n = |t: &str| d.get(t).map_or(0, |v| v.0);
    (n("ogr2ogr"), n("gdaltransform"), n("ogrinfo"))
}

/// Layer name, field (name, type), SRS EPSG id, features (properties + coordinates) of `src`.
fn snapshot(gdal: &Gdal, src: &str) -> Value {
    let info: Value = serde_json::from_str(&gdal.run("ogrinfo", &["-json", "-so", src]).unwrap()).unwrap();
    let l = &info["layers"][0];
    let wkt = l["geometryFields"][0]["coordinateSystem"]["wkt"].as_str().unwrap_or("");
    let epsg = wkt.rsplit("ID[\"EPSG\",").next().and_then(|t| t.split(']').next()).unwrap_or("").to_string();
    let fields: Vec<Value> = l["fields"].as_array().unwrap().iter().map(|f| json!([f["name"], f["type"]])).collect();
    let gj: Value = serde_json::from_str(&gdal.run("ogr2ogr", &["-q", "-f", "GeoJSON", "/vsistdout/", src]).unwrap()).unwrap();
    let feats: Vec<Value> = gj["features"].as_array().unwrap().iter().map(|f| json!({"p": f["properties"], "c": f["geometry"]["coordinates"], "t": f["geometry"]["type"]})).collect();
    json!({"layer": l["name"], "fields": fields, "epsg": epsg, "count": l["featureCount"], "features": feats})
}

fn all_snapshots(gdal: &Gdal) -> Value {
    let d = tempfile::tempdir().unwrap();
    let plan = plan();
    let cfg: Config = serde_json::from_value(json!({
        "work_dir": d.path(),
        "aoi": { "name": "t", "geoid": "1" },
        "bands": [{ "name": "24k", "scales": [24000] }],
        "epochs": [{ "name": "latest", "rule": "latest" }]
    }))
    .unwrap();
    let layout = Layout::from_config(&cfg);
    // seams report (EPSG:3857 lines) so the 3857 -> 4269 group is exercised
    let seam = json!([{"a": 1, "b": 3, "orient": "v", "p0": [-9553000.0, 4300000.0], "p1": [-9553000.0, 4310000.0], "length_m": 10000.04, "line_offset_px": 0.5}]);
    let rp = layout.report("seams_latest_24k");
    std::fs::create_dir_all(rp.parent().unwrap()).unwrap();
    std::fs::write(&rp, serde_json::to_vec(&seam).unwrap()).unwrap();

    let mut out = serde_json::Map::new();
    // Old: 2 ogr2ogr (one per datum group). New: 1 ogr2ogr + 1 gdaltransform (NAD27 group only;
    // the NAD83 group still needs 4269 -> 3857, so 2 transforms), 0 ogrinfo (extent from Rust).
    let t0 = tool_stats();
    let n = write_footprints(gdal, &layout, &plan).unwrap();
    assert_eq!(n, 3);
    assert_eq!(spawns(&t0), (1, 2, 0), "footprints spawns");
    out.insert("footprints".into(), snapshot(gdal, layout.footprints_gpkg().to_str().unwrap()));

    let available: Vec<Sheet> = plan.sheets.values().cloned().collect();
    // Old per file: frames 2 groups -> 3 ogr2ogr, quads_all 3, seams 1 group -> 2 (8 total).
    // New: 1 ogr2ogr per file (3) + gdaltransform: frames 1 (NAD27), quads_all 1, seams 1 (3857).
    let t0 = tool_stats();
    let rep = shapes::write_shapes(gdal, &cfg, &layout, &plan, &available).unwrap();
    assert_eq!(spawns(&t0), (3, 3, 0), "shapes spawns");
    for (k, p) in [("frames", &rep.frames), ("quads_all", &rep.quads_all), ("seams", &rep.seams)] {
        let p = p.as_ref().unwrap_or_else(|| panic!("{k} missing"));
        out.insert(k.into(), snapshot(gdal, &format!("/vsizip/{p}")));
    }

    let web_dir = layout.aoi_dir().join("web");
    // Old: 2 groups + GeoJSON + FGB = 4 ogr2ogr. New: 1 ogr2ogr (FGB) + 2 gdaltransform.
    let t0 = tool_stats();
    let w = web::export_web(gdal, &cfg, &layout, &plan, &web_dir).unwrap();
    assert_eq!(spawns(&t0), (1, 2, 0), "web spawns");
    assert_eq!(w.features, 4);
    out.insert("web_geojson".into(), snapshot(gdal, &w.geojson));
    out.insert("web_fgb".into(), snapshot(gdal, &w.flatgeobuf));
    // run_publish end to end must still produce an extent-bearing project
    let t0 = tool_stats();
    let pr = run_publish(gdal, &cfg, &layout, &plan).unwrap();
    assert_eq!(spawns(&t0), (1, 2, 0), "run_publish spawns (old: 2 ogr2ogr + 1 ogrinfo)");
    assert!(Path::new(&pr.qgs).is_file());
    let qgs = std::fs::read_to_string(&pr.qgs).unwrap();
    let ext: Vec<f64> = ["xmin", "ymin", "xmax", "ymax"]
        .iter()
        .map(|t| qgs.split(&format!("<{t}>")).nth(1).unwrap().split('<').next().unwrap().parse().unwrap())
        .collect();
    out.insert("qgs_extent".into(), json!(ext));
    Value::Object(out)
}

fn close(a: &Value, b: &Value, tol: f64, path: &str) {
    // `built` is the build date (UTC, stamped when the shapefile is written): the stored fixture
    // holds the day it was dumped, so only its YYYY-MM-DD shape is compared, never the day.
    if path.ends_with(".built") {
        for v in [a, b] {
            let s = v.as_str().unwrap_or_default();
            assert!(s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-', "{path}: not a YYYY-MM-DD date: {v}");
        }
        return;
    }
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if !(x.is_i64() && y.is_i64()) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            assert!((x - y).abs() <= tol, "{path}: {x} vs {y}");
        }
        (Value::Array(x), Value::Array(y)) => {
            assert_eq!(x.len(), y.len(), "{path}: len");
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                close(p, q, tol, &format!("{path}[{i}]"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            assert_eq!(x.keys().collect::<Vec<_>>(), y.keys().collect::<Vec<_>>(), "{path}: keys");
            for (k, v) in x {
                close(v, &y[k], tol, &format!("{path}.{k}"));
            }
        }
        _ => assert_eq!(a, b, "{path}"),
    }
}

#[test]
fn outputs_match_old_implementation_and_spawn_counts_drop() {
    let gdal = Gdal::detect().unwrap();
    let fx = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reproject_old.json");
    let got = all_snapshots(&gdal);
    if std::env::var("HISTOPO_DUMP_FIXTURE").is_ok() {
        std::fs::write(&fx, serde_json::to_vec_pretty(&got).unwrap()).unwrap();
        return;
    }
    let want: Value = serde_json::from_slice(&std::fs::read(&fx).unwrap()).unwrap();
    // coordinates: degrees <= 1e-7 (EPSG:4269/4326), metres <= 1e-2 (3857); properties exact
    for (k, w) in want.as_object().unwrap() {
        let g = &got[k];
        if k == "qgs_extent" {
            close(g, w, 1e-2, k);
            continue;
        }
        let tol = if k == "footprints" || k == "seams" { 1e-2 } else { 1e-7 };
        assert_eq!(g["layer"], w["layer"], "{k}: layer");
        assert_eq!(g["fields"], w["fields"], "{k}: fields");
        assert_eq!(g["epsg"], w["epsg"], "{k}: srs");
        assert_eq!(g["count"], w["count"], "{k}: count");
        // seams are written in 4269: the old output was lon/lat degrees
        let tol = if k == "seams" { 1e-7 } else { tol };
        close(&g["features"], &w["features"], tol, k);
    }
}

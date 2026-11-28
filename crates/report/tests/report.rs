use histopo_core::{Bounds, Layout, Plan, PlannedLayer, Sheet};
use histopo_report::{write_pdf, year_stats, Input};
use std::collections::BTreeMap;

fn sheet(id: u64, col: usize, year: i32) -> Sheet {
    let w = -85.5 + 0.125 * col as f64;
    Sheet {
        scan_id: id,
        map_name: format!("Quad {id}"),
        state: "Tennessee".into(),
        scale: 24000,
        bounds: Bounds { west: w, south: 36.0, east: w + 0.125, north: 36.125 },
        date_on_map: Some(year),
        imprint_year: Some(year + 20),
        datum: "NAD27".into(),
        projection: "Polyconic".into(),
        print_release: "Standard".into(),
        publishers: "USGS".into(),
        grid_size: "7.5 X 7.5 Minute".into(),
        geotiff_url: String::new(),
        variations: String::new(),
    }
}

fn plan() -> Plan {
    let used = [sheet(1, 0, 1955), sheet(2, 1, 1968), sheet(3, 2, 1968)];
    let mut sheets = BTreeMap::new();
    let mut sheet_band = BTreeMap::new();
    for s in used {
        sheet_band.insert(s.scan_id, "24k".to_string());
        sheets.insert(s.scan_id, s);
    }
    let layer = PlannedLayer { epoch: "latest".into(), band: "24k".into(), publish: true, coverage: 1.0, aoi_coverage: 1.0, sheets: vec![1, 2, 3], missing_cells: vec![] };
    Plan { aoi_name: "t".into(), created: "now".into(), sheets, sheet_band, layers: vec![layer] }
}

fn available() -> Vec<Sheet> {
    // older editions of the same cells + one far away (ignored)
    vec![sheet(1, 0, 1955), sheet(2, 1, 1968), sheet(3, 2, 1968), sheet(11, 0, 1936), sheet(12, 1, 1936), sheet(13, 1, 1951), sheet(99, 9, 1940)]
}

#[test]
fn year_statistics() {
    let ys = year_stats(&plan(), &available());
    assert_eq!(ys.cells, 3);
    assert_eq!((ys.min, ys.max, ys.median), (Some(1955), Some(1968), Some(1968)));
    assert_eq!(ys.used_by_decade.get(&1960), Some(&2));
    assert_eq!(ys.available_editions, 6, "edition outside the used cells is ignored");
    assert_eq!(ys.avail_by_decade.get(&1930), Some(&(2, 2)));
    assert_eq!(ys.avail_by_decade.get(&1950), Some(&(2, 2)));
    assert_eq!((ys.imprint_min, ys.imprint_max), (Some(1975), Some(1988)));
}

#[test]
fn writes_pdf_and_history_copy() {
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    std::fs::create_dir_all(layout.reports_dir()).unwrap();
    let cfg: histopo_core::Config = serde_json::from_value(serde_json::json!({
        "work_dir": d.path().to_str().unwrap(),
        "aoi": {"name": "t", "geoid": "1"},
        "bands": [{"name": "24k", "scales": [24000]}],
        "epochs": [{"name": "latest", "rule": "latest"}]
    }))
    .unwrap();
    let run = serde_json::json!({"finished": "2026-11-28T00:00:00Z", "exit_code": 0, "resume": false, "config": "c.toml",
        "stages": [{"stage": "plan", "ok": true, "seconds": 0.3, "note": "3 sheets"}]});
    let p = plan();
    let path = write_pdf(&Input { cfg: &cfg, layout: &layout, plan: Some(&p), run: &run, available: &available() }).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"%PDF"), "not a PDF");
    assert!(bytes.len() > 2000);
    let pages = bytes.windows(10).filter(|w| w == b"/Type /Pag" || w == b"/Type/Page").count();
    assert!(pages >= 4, "expected >= 4 pages, found markers {pages}");
    // pdf + md + json, each with a history copy
    assert_eq!(std::fs::read_dir(layout.report_history_dir()).unwrap().count(), 3);
    let md = std::fs::read_to_string(path.with_extension("md")).unwrap();
    assert!(md.contains("## Processing time") && md.contains("## Edition years"));
    let js: serde_json::Value = serde_json::from_slice(&std::fs::read(path.with_extension("json")).unwrap()).unwrap();
    assert_eq!(js["years"]["quads"], 3);
    // no plan (e.g. plan stage failed): still a one-page report
    let path2 = write_pdf(&Input { cfg: &cfg, layout: &layout, plan: None, run: &run, available: &[] }).unwrap();
    assert!(std::fs::read(path2).unwrap().starts_with(b"%PDF"));
}

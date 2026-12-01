use histopo_core::geom::{cutline_geojson, zoom_res};
use histopo_core::report::{read_json, write_json};
use histopo_core::{Bounds, ClippedSheet, Config, Datum, Gdal, Layout, Overrides, Plan, PlannedLayer, Quarantine, Sheet};
use histopo_qa::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures");

fn cfg() -> Config {
    let mut c = Config::load(&PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../configs/putnam.toml"))).unwrap();
    c.clip.jobs = 2;
    c
}

fn sheet(id: u64, w: f64, e: f64) -> Sheet {
    Sheet {
        scan_id: id,
        map_name: format!("sheet{id}"),
        state: "TN".into(),
        scale: 24000,
        bounds: Bounds { west: w, south: 36.125, east: e, north: 36.25 },
        date_on_map: Some(1950),
        imprint_year: None,
        datum: "NAD27".into(),
        projection: "Polyconic".into(),
        print_release: "Standard".into(),
        publishers: "USGS".into(),
        grid_size: "7.5".into(),
        geotiff_url: String::new(),
        variations: String::new(),
    }
}

/// Clip a fixture like the clip stage does (zoom 11) and write the sidecar.
fn clip(gdal: &Gdal, layout: &Layout, sh: &Sheet, fixture: &str) -> ClippedSheet {
    let src = PathBuf::from(FIX).join(fixture);
    std::fs::create_dir_all(layout.scratch_dir()).unwrap();
    std::fs::create_dir_all(layout.clipped_dir("24k")).unwrap();
    let cut = layout.scratch_dir().join(format!("{}_cut.geojson", sh.scan_id));
    std::fs::write(&cut, cutline_geojson(&sh.bounds, &Datum::Nad27, 100).unwrap()).unwrap();
    let out = layout.clipped_path("24k", sh.scan_id);
    let r = zoom_res(11).to_string();
    gdal.run(
        "gdalwarp",
        &[
            "-overwrite", "-q", "-of", "GTiff", "-cutline", cut.to_str().unwrap(), "-crop_to_cutline", "-t_srs", "EPSG:3857",
            "-tr", &r, &r, "-tap", "-r", "cubic", "-dstalpha", "-co", "COMPRESS=ZSTD", "-co", "PREDICTOR=2", "-co", "TILED=YES",
            src.to_str().unwrap(), out.to_str().unwrap(),
        ],
    )
    .unwrap();
    let info = gdal.info_json(&out).unwrap();
    let gt: Vec<f64> = info["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let (w, h) = (info["size"][0].as_u64().unwrap() as u32, info["size"][1].as_u64().unwrap() as u32);
    let c = ClippedSheet {
        scan_id: sh.scan_id,
        band: "24k".into(),
        path: out.to_string_lossy().into(),
        hash: "x".into(),
        zoom: 11,
        res: zoom_res(11),
        native_res_3857: 74.3,
        file_datum: Datum::Nad27,
        extent: [gt[0], gt[3] + gt[5] * h as f64, gt[0] + gt[1] * w as f64, gt[3]],
        width: w,
        height: h,
        seconds: 0.0,
        raw_bytes: 0,
        pruned: false,
        color: None,
        distortion: None,
        qa_stats: None,
        grid: None,
    };
    write_json(&layout.clipped_meta("24k", sh.scan_id), &c).unwrap();
    c
}

fn plan(sheets: &[Sheet]) -> Plan {
    Plan {
        aoi_name: "t".into(),
        created: "now".into(),
        sheets: sheets.iter().map(|s| (s.scan_id, s.clone())).collect(),
        sheet_band: sheets.iter().map(|s| (s.scan_id, "24k".to_string())).collect::<BTreeMap<_, _>>(),
        layers: vec![PlannedLayer {
            epoch: "latest".into(),
            band: "24k".into(),
            publish: true,
            coverage: 1.0,
            aoi_coverage: 0.5,
            sheets: sheets.iter().map(|s| s.scan_id).collect(),
            missing_cells: vec![],
        }],
    }
}

#[test]
fn good_sheets_and_seam_pass() {
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let (a, b) = (sheet(1, -85.75, -85.625), sheet(2, -85.625, -85.5));
    clip(&gdal, &layout, &a, "sheet_a_nad27.tif");
    clip(&gdal, &layout, &b, "sheet_b_nad27.tif");
    let p = plan(&[a, b]);
    let rep = run_qa(&gdal, &cfg(), &layout, &p, &Overrides::default()).unwrap();
    assert_eq!(rep.sheets_checked, 2);
    for s in &rep.sheets {
        assert!(s.passed, "{:?}", s);
        assert!(s.crs_ok);
        assert!(s.offset_px <= 2.0 && s.valid_fraction >= 0.98, "{:?}", s);
    }
    assert_eq!(rep.sheets_quarantined, 0);
    assert_eq!(rep.seams.len(), 1);
    let sm = &rep.seams[0];
    assert_eq!((sm.a, sm.b, sm.edge.as_str()), (1, 2, "EW"));
    assert!(sm.passed && sm.max_gap_px == 0 && sm.max_overlap_px <= 1 && sm.samples > 10, "{:?}", sm);
    assert_eq!(rep.coverage.len(), 1);
    assert!(layout.report("qa").exists());
    let back: QaReport = read_json(&layout.report("qa")).unwrap();
    assert_eq!(back.sheets.len(), 2);
    assert_eq!(back.carried_forward, 0);

    // Re-running QA with unchanged clips carries sheets + seam forward without re-reading rasters.
    let rep2 = run_qa(&gdal, &cfg(), &layout, &p, &Overrides::default()).unwrap();
    assert_eq!(rep2.sheets_checked, 2);
    assert_eq!(rep2.seams.len(), 1);
    assert_eq!(rep2.carried_forward, 3);
}

#[test]
fn shifted_sheet_fails_collar_then_accepted() {
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let (a, b) = (sheet(1, -85.75, -85.625), sheet(2, -85.625, -85.5));
    clip(&gdal, &layout, &a, "sheet_a_shifted.tif");
    clip(&gdal, &layout, &b, "sheet_b_nad27.tif");
    let p = plan(&[a, b]);
    let rep = run_qa(&gdal, &cfg(), &layout, &p, &Overrides::default()).unwrap();
    let sa = rep.sheets.iter().find(|s| s.scan_id == 1).unwrap();
    assert!(!sa.passed && sa.collar_px[3] > 1, "{:?}", sa);
    assert!(sa.failures[0].starts_with("collar"));
    assert_eq!(rep.sheets_quarantined, 1);
    let q = Quarantine::load(&layout);
    assert!(q.contains(1) && q.entries[0].stage == "qa" && q.entries[0].check == "collar");
    assert!(layout.quarantine_dir().join("1.png").exists());
    assert!(layout.report("qa").exists());
    // seam skipped because sheet 1 is quarantined
    assert!(rep.seams.is_empty());

    let ov = Overrides { qa_accept: vec![1], ..Default::default() };
    let rep = run_qa(&gdal, &cfg(), &layout, &p, &ov).unwrap();
    let sa = rep.sheets.iter().find(|s| s.scan_id == 1).unwrap();
    assert!(!sa.passed && sa.accepted_override);
    assert_eq!(rep.sheets_quarantined, 0);
    assert!(!Quarantine::load(&layout).contains(1));
}

#[test]
fn crs_mismatch_flagged() {
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let a = sheet(1, -85.75, -85.625);
    let mut c = clip(&gdal, &layout, &a, "sheet_a_nad27.tif");
    c.file_datum = Datum::Nad83;
    let q = check_sheet(&gdal, &cfg(), &layout, &a, &c).unwrap();
    assert!(!q.crs_ok && !q.passed);
}

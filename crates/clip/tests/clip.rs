use histopo_clip::*;
use histopo_core::geom::{pick_zoom, zoom_res};
use histopo_core::overrides::Shift;
use histopo_core::{Bounds, Config, Datum, Gdal, Layout, Overrides, Plan, Quarantine, Sheet};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures");

fn cfg(keep: bool) -> Config {
    serde_json::from_value(serde_json::json!({
        "work_dir": "/unused",
        "aoi": {"name": "t", "geoid": "00000"},
        "bands": [{"name": "24k", "scales": [24000]}],
        "epochs": [{"name": "latest", "rule": "latest"}],
        "fetch": {"concurrency": 1, "keep_downloads": keep, "retries": 1, "timeout_secs": 10},
        "clip": {"jobs": 2, "threads_per_job": 1, "resampling": "cubic", "densify": 20, "upsample_tolerance": 0.0}
    }))
    .unwrap()
}

fn sheet(id: u64, west: f64, datum: &str) -> Sheet {
    Sheet {
        scan_id: id,
        map_name: format!("s{id}"),
        state: "TN".into(),
        scale: 24000,
        bounds: Bounds { west, south: 36.125, east: west + 0.125, north: 36.25 },
        date_on_map: Some(1950),
        imprint_year: None,
        datum: datum.into(),
        projection: "Polyconic".into(),
        print_release: "Standard".into(),
        publishers: "USGS".into(),
        grid_size: "7.5".into(),
        geotiff_url: String::new(),
        variations: String::new(),
    }
}

fn setup(items: &[(u64, f64, &str, &str)]) -> (tempfile::TempDir, Layout, Plan) {
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    std::fs::create_dir_all(layout.downloads_dir()).unwrap();
    let mut plan = Plan { aoi_name: "t".into(), created: String::new(), sheets: BTreeMap::new(), sheet_band: BTreeMap::new(), layers: vec![] };
    for (id, west, datum, fixture) in items {
        std::fs::copy(Path::new(FIX).join(fixture), layout.download_path(*id)).unwrap();
        plan.sheets.insert(*id, sheet(*id, *west, datum));
        plan.sheet_band.insert(*id, "24k".into());
    }
    (d, layout, plan)
}

fn pixel(gdal: &Gdal, p: &Path, col: u64, row: u64) -> Vec<u32> {
    let out = gdal
        .run("gdallocationinfo", &["-valonly".to_string(), p.display().to_string(), col.to_string(), row.to_string()])
        .unwrap();
    out.split_whitespace().map(|v| v.parse().unwrap()).collect()
}

#[test]
fn probe_fixture() {
    let gdal = Gdal::detect().unwrap();
    let s = sheet(1, -85.75, "NAD27");
    let (res, datum) = probe_native_res(&gdal, &PathBuf::from(FIX).join("sheet_a_nad27.tif"), &s).unwrap();
    assert!((res - 60.0 / 36.1875f64.to_radians().cos()).abs() < 0.05, "{res}");
    assert_eq!(datum, Datum::Nad27);
    let (_, d83) = probe_native_res(&gdal, &PathBuf::from(FIX).join("sheet_a_nad83.tif"), &s).unwrap();
    assert_eq!(d83, Datum::Nad83);
}

#[test]
fn hash_changes_with_shift() {
    let s = sheet(1, -85.75, "NAD27");
    let c = cfg(false);
    let a = input_hash(&s, "24k", &c, None, None);
    let b = input_hash(&s, "24k", &c, Some(Shift { scan_id: 1, dx: 1.0, dy: 0.0 }), None);
    assert_ne!(a, b);
    assert_eq!(a, input_hash(&s, "24k", &c, None, None));
    assert_ne!(a, input_hash(&s, "62k", &c, None, None));
    assert_ne!(a, input_hash(&s, "24k", &c, None, Some(&Datum::Nad83)));
}

#[test]
fn clip_resume_and_collar() {
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif"), (2, -85.625, "NAD27", "sheet_b_nad27.tif")]);
    let c = cfg(false);
    let ov = Overrides::default();
    assert_eq!(needs_source(&c, &layout, &plan, &ov, true), vec![1, 2]);

    let rep = run_clip(&gdal, &c, &layout, &plan, &ov, false).unwrap();
    assert_eq!((rep.done, rep.quarantined, rep.errors), (2, 0, 0), "{:?}", rep.sheets);
    let z = pick_zoom(74.3, 0.0);
    assert_eq!(z, 11);
    assert_eq!(rep.band_res["24k"].zoom, 11);
    assert!(layout.report("band_res").exists());
    let res = zoom_res(11);
    for id in [1u64, 2] {
        assert!(!layout.download_path(id).exists());
        let sc: histopo_core::ClippedSheet = histopo_core::report::read_json(&layout.clipped_meta("24k", id)).unwrap();
        assert_eq!(sc.zoom, 11);
        let out = layout.clipped_path("24k", id);
        let info = gdal.info_json(&out).unwrap();
        assert_eq!(info["bands"].as_array().unwrap().len(), 4);
        assert!(info["coordinateSystem"]["wkt"].as_str().unwrap().contains("3857"));
        let gt: Vec<f64> = info["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        assert!((gt[1] - res).abs() < 1e-6 && (gt[5] + res).abs() < 1e-6);
        assert!((gt[0] / res - (gt[0] / res).round()).abs() < 1e-6);
        // Collar removed: sample the outermost valid pixels along the middle row/column.
        let (w, h) = (sc.width as u64, sc.height as u64);
        for (c0, r0) in [(1, h / 2), (w - 2, h / 2), (w / 2, 1), (w / 2, h - 2)] {
            let p = pixel(&gdal, &out, c0, r0);
            if p[3] > 0 {
                assert!(!(p[0] == 255 && p[1] == 255 && p[2] == 255), "white at {c0},{r0}: {p:?}");
            }
        }
        // Interior is opaque.
        assert_eq!(pixel(&gdal, &out, w / 2, h / 2)[3], 255);
    }

    // Resume: reused, outputs untouched.
    let out = layout.clipped_path("24k", 1);
    let m1 = std::fs::metadata(&out).unwrap().modified().unwrap();
    assert!(needs_source(&c, &layout, &plan, &ov, true).is_empty());
    assert_eq!(needs_source(&c, &layout, &plan, &ov, false).len(), 2);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let rep2 = run_clip(&gdal, &c, &layout, &plan, &ov, true).unwrap();
    assert_eq!((rep2.reused, rep2.done, rep2.missing), (2, 0, 0), "{:?}", rep2.sheets);
    assert_eq!(std::fs::metadata(&out).unwrap().modified().unwrap(), m1);

    // Without resume and without source: missing_source, not quarantine.
    let rep3 = run_clip(&gdal, &c, &layout, &plan, &ov, false).unwrap();
    assert_eq!(rep3.missing, 2);
    assert!(Quarantine::load(&layout).is_empty());
}

#[test]
fn crs_mismatch_quarantined() {
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad83.tif")]);
    let rep = run_clip(&gdal, &cfg(false), &layout, &plan, &Overrides::default(), false).unwrap();
    assert_eq!(rep.quarantined, 1, "{:?}", rep.sheets);
    assert_eq!(rep.sheets[0].check.as_deref(), Some("crs"));
    assert!(layout.quarantine_dir().join("1.png").exists());
    assert!(!layout.download_path(1).exists());
    let q = Quarantine::load(&layout);
    assert!(q.contains(1));
    assert!(q.entries[0].reason.contains("file NAD83, catalog NAD27"));
}

#[test]
fn force_datum_overrides_mismatch() {
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad83.tif")]);
    let ov = Overrides { force_datum: vec![histopo_core::overrides::ForceDatum { scan_id: 1, datum: "NAD83".into() }], ..Default::default() };
    let rep = run_clip(&gdal, &cfg(false), &layout, &plan, &ov, false).unwrap();
    assert_eq!((rep.done, rep.quarantined), (1, 0), "{:?}", rep.sheets);
    assert!(Quarantine::load(&layout).is_empty());
}

#[test]
fn shift_and_keep_downloads() {
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif")]);
    let ov = Overrides { shift: vec![Shift { scan_id: 1, dx: 600.0, dy: 0.0 }], ..Default::default() };
    let rep = run_clip(&gdal, &cfg(true), &layout, &plan, &ov, false).unwrap();
    assert_eq!(rep.done, 1, "{:?}", rep.sheets);
    assert!(layout.download_path(1).exists());
    assert!(!layout.scratch_dir().join("1_shift.vrt").exists());
}

/// fetch -> clip pipelining: nothing on disk at start, zoom from a URL probe (local path here),
/// sources "arrive" from another thread; a failed download is skipped; every message is released.
#[test]
fn streaming_arrivals() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, mut plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif"), (2, -85.625, "NAD27", "sheet_b_nad27.tif")]);
    plan.sheets.insert(3, sheet(3, -85.5, "NAD27"));
    plan.sheet_band.insert(3, "24k".into());
    // Move sources away; they come back one at a time as "downloads".
    let staged = layout.aoi_dir().join("staged");
    std::fs::create_dir_all(&staged).unwrap();
    for id in [1u64, 2] {
        std::fs::rename(layout.download_path(id), staged.join(format!("{id}.tif"))).unwrap();
        plan.sheets.get_mut(&id).unwrap().geotiff_url = staged.join(format!("{id}.tif")).display().to_string();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let released = Arc::new(AtomicUsize::new(0));
    let r2 = released.clone();
    let arrivals = Arrivals { expected: [1u64, 2, 3].into(), rx, release: Box::new(move || {
        r2.fetch_add(1, Ordering::SeqCst);
    }) };
    let (st, dl) = (staged.clone(), [layout.download_path(1), layout.download_path(2)]);
    let feeder = std::thread::spawn(move || {
        for (i, id) in [1u64, 2].iter().enumerate() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            std::fs::copy(st.join(format!("{id}.tif")), &dl[i]).unwrap();
            tx.send((*id, true)).unwrap();
        }
        tx.send((3, false)).unwrap();
    });
    let rep = run_clip_streaming(&gdal, &cfg(false), &layout, &plan, &Overrides::default(), false, Some(arrivals)).unwrap();
    feeder.join().unwrap();
    assert_eq!((rep.done, rep.errors, rep.missing), (2, 0, 0), "{:?}", rep.sheets);
    assert_eq!(rep.sheets.len(), 2, "failed download must not get a clip record");
    assert_eq!(rep.band_res["24k"].zoom, 11);
    assert_eq!(released.load(Ordering::SeqCst), 3);
    for id in [1u64, 2] {
        assert!(layout.clipped_path("24k", id).exists());
        assert!(!layout.download_path(id).exists());
    }
}

/// A pruned sidecar (intermediate deleted after mosaic) is still reusable on --resume.
#[test]
fn pruned_sidecar_is_reused() {
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif")]);
    let (c, ov) = (cfg(false), Overrides::default());
    run_clip(&gdal, &c, &layout, &plan, &ov, false).unwrap();
    let meta = layout.clipped_meta("24k", 1);
    let mut sc: histopo_core::ClippedSheet = histopo_core::report::read_json(&meta).unwrap();
    std::fs::remove_file(layout.clipped_path("24k", 1)).unwrap();
    assert_eq!(needs_source(&c, &layout, &plan, &ov, true), vec![1], "deleted without pruned flag => re-fetch");
    sc.pruned = true;
    histopo_core::report::write_json(&meta, &sc).unwrap();
    assert!(needs_source(&c, &layout, &plan, &ov, true).is_empty());
    let rep = run_clip(&gdal, &c, &layout, &plan, &ov, true).unwrap();
    assert_eq!(rep.reused, 1, "{:?}", rep.sheets);
}

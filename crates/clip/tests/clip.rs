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
    let mut plan = Plan { fill_regions: Default::default(), aoi_name: "t".into(), created: String::new(), sheets: BTreeMap::new(), sheet_band: BTreeMap::new(), layers: vec![] };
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

/// Old Hawaiian scan whose CRS says NAD27 (as USGS tags them): clip re-labels it to the map datum
/// so the Old Hawaiian -> NAD83 grid applies. The scan covers exactly the neatline (+40 m), so
/// the sheet is opaque up to every edge only when the content is registered on OHD; with the
/// NAD27 label the ~400 m OHD<->NAD27 offset would leave transparent strips.
#[test]
fn old_hawaiian_scan_tagged_nad27_is_relabelled_and_registered() {
    let gdal = Gdal::detect().unwrap();
    if !gdal.supports(&Datum::OldHawaiian) {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    std::fs::create_dir_all(layout.downloads_dir()).unwrap();
    let poly = "+proj=poly +lat_0=19.6875 +lon_0=-154.9375 +x_0=0 +y_0=0 +datum=NAD27 +units=m +no_defs";
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", "EPSG:4267", "-t_srs", poly, "-output_xy"], Some("-155.0 19.625\n-154.875 19.75\n")).unwrap();
    let v: Vec<f64> = out.split_whitespace().map(|x| x.parse().unwrap()).collect();
    let (ulx, uly, lrx, lry) = (v[0] - 40.0, v[3] + 40.0, v[2] + 40.0, v[1] - 40.0);
    let (w, h) = (((lrx - ulx) / 20.0) as u32, ((uly - lry) / 20.0) as u32);
    let src = layout.download_path(1);
    gdal.run(
        "gdal_translate",
        &[
            "-q".to_string(), "-of".into(), "GTiff".into(), "-a_srs".into(), poly.into(),
            "-a_ullr".into(), ulx.to_string(), uly.to_string(), lrx.to_string(), lry.to_string(),
            "-outsize".into(), w.to_string(), h.to_string(),
            Path::new(FIX).join("sheet_a_nad27.tif").display().to_string(), src.display().to_string(),
        ],
    )
    .unwrap();
    let mut plan = Plan { fill_regions: Default::default(), aoi_name: "t".into(), created: String::new(), sheets: BTreeMap::new(), sheet_band: BTreeMap::new(), layers: vec![] };
    let mut s = sheet(1, -155.0, "Old Hawaiian");
    s.bounds = Bounds { west: -155.0, south: 19.625, east: -154.875, north: 19.75 };
    plan.sheets.insert(1, s);
    plan.sheet_band.insert(1, "24k".into());
    let mut c = cfg(false);
    c.mosaic.color.enabled = false;
    c.clip.distortion = false;
    let rep = run_clip(&gdal, &c, &layout, &plan, &Overrides::default(), false).unwrap();
    assert_eq!((rep.done, rep.quarantined), (1, 0), "{:?}", rep.sheets);
    let sc: histopo_core::ClippedSheet = histopo_core::report::read_json(&layout.clipped_meta("24k", 1)).unwrap();
    assert_eq!(sc.file_datum, Datum::OldHawaiian);
    let clip = layout.clipped_path("24k", 1);
    let info = gdal.info_json(&clip).unwrap();
    let (cw, ch) = (info["size"][0].as_u64().unwrap(), info["size"][1].as_u64().unwrap());
    for (x, y) in [(6, ch / 2), (cw - 7, ch / 2), (cw / 2, 6), (cw / 2, ch - 7)] {
        let px = pixel(&gdal, &clip, x, y);
        assert_eq!(px.len(), 4, "{px:?}");
        assert_eq!(px[3], 255, "edge pixel ({x},{y}) not covered: content is mis-registered by the datum shift");
    }
}

/// Catalog datums without a grid transform stay quarantined (never a ballpark shift).
#[test]
fn unsupported_catalog_datum_is_quarantined() {
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, plan) = setup(&[(1, -85.75, "Astronomical", "sheet_a_nad27.tif")]);
    let rep = run_clip(&gdal, &cfg(false), &layout, &plan, &Overrides::default(), false).unwrap();
    assert_eq!(rep.quarantined, 1, "{:?}", rep.sheets);
    assert_eq!(rep.sheets[0].check.as_deref(), Some("crs"));
    assert!(Quarantine::load(&layout).entries[0].reason.contains("not supported"));
}

/// `[[bands]] zoom = N` pins the band zoom: no probes, the pinned level is used and reported.
#[test]
fn pinned_band_zoom_is_used_without_probing() {
    let gdal = Gdal::detect().unwrap();
    let (_d, layout, plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif")]);
    let mut c = cfg(false);
    c.bands[0].zoom = Some(12);
    let rep = run_clip(&gdal, &c, &layout, &plan, &Overrides::default(), false).unwrap();
    assert_eq!(rep.done, 1, "{:?}", rep.sheets);
    assert_eq!(rep.band_res["24k"].zoom, 12);
    let sc: histopo_core::ClippedSheet = histopo_core::report::read_json(&layout.clipped_meta("24k", 1)).unwrap();
    assert_eq!(sc.zoom, 12);
    // Reuse is judged against the pinned zoom too.
    let (_d2, layout2, plan2) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif")]);
    run_clip(&gdal, &cfg(true), &layout2, &plan2, &Overrides::default(), false).unwrap();
    assert!(needs_source(&c, &layout2, &plan2, &Overrides::default(), true).contains(&1), "unpinned z11 clip must not be reused for pinned z12");
}

/// A gap-fill sheet is cut to its `Plan::fill_regions` rectangles (alpha 0 elsewhere) by both
/// warpers, the region is part of the clip hash (resume re-clips) and is recorded in the sidecar.
#[test]
fn fill_region_trims_alpha_in_both_warpers() {
    let gdal = Gdal::detect().unwrap();
    let region = histopo_core::FillRegion { rects: vec![[-85.75, 36.125, -85.6875, 36.25], [-85.67, 36.18, -85.64, 36.22]] };
    let valid = |layout: &Layout| -> (usize, usize, usize) {
        let (w, h, buf) = histopo_core::raster::read_rgba_bsq(&layout.clipped_path("24k", 1)).unwrap();
        (w, h, buf[3 * w * h..].iter().filter(|a| **a > 0).count())
    };
    for warper in ["rust", "gdal"] {
        let mut c = cfg(true);
        c.clip.warper = warper.into();
        c.clip.resampling = "bilinear".into();
        c.clip.distortion = false;
        c.mosaic.color.enabled = false;
        let (_d, layout, mut plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif")]);
        let ov = Overrides::default();
        let rep = run_clip(&gdal, &c, &layout, &plan, &ov, false).unwrap();
        assert_eq!((rep.done, rep.quarantined), (1, 0), "{warper}: {:?}", rep.sheets);
        let (fw, fh, full_valid) = valid(&layout);
        let full_hash = histopo_core::report::read_json::<histopo_core::ClippedSheet>(&layout.clipped_meta("24k", 1)).unwrap().hash;
        assert!(full_valid as f64 > 0.97 * (fw * fh) as f64);

        plan.fill_regions.insert(1, region.clone());
        assert_eq!(needs_source(&c, &layout, &plan, &ov, true), vec![1], "{warper}: the region changes the clip hash");
        let rep = run_clip(&gdal, &c, &layout, &plan, &ov, true).unwrap();
        assert_eq!((rep.done, rep.reused), (1, 0), "{warper}: {:?}", rep.sheets);
        assert_eq!(rep.sheets[0].warper.as_deref(), Some(warper), "engine actually used");
        let (w, h, v) = valid(&layout);
        assert!(w < fw && h == fh, "{warper}: window shrinks to the region envelope ({w}x{h} vs {fw}x{fh})");
        // left half (0.5) + small rectangle (0.24 x 0.32) of the footprint.
        let frac = v as f64 / full_valid as f64;
        assert!((0.56..0.60).contains(&frac), "{warper}: valid fraction {frac}");
        let sc: histopo_core::ClippedSheet = histopo_core::report::read_json(&layout.clipped_meta("24k", 1)).unwrap();
        assert_eq!(sc.fill_region.as_ref(), Some(&region));
        assert_ne!(sc.hash, full_hash);
        // Gap between the rectangles is transparent, inside is opaque.
        let (_, _, buf) = histopo_core::raster::read_rgba_bsq(&layout.clipped_path("24k", 1)).unwrap();
        let alpha = |col: usize, row: usize| buf[3 * w * h + row * w + col];
        assert_eq!(alpha(w / 8, h / 2), 255, "{warper}: inside left rect");
        assert_eq!(alpha(w * 5 / 8, h / 2), 0, "{warper}: between the rectangles");
        assert_eq!(alpha(w * 7 / 8, h / 2), 255, "{warper}: inside small rect");
        assert_eq!(alpha(w * 7 / 8, h / 20), 0, "{warper}: above the small rectangle");
        // Reusable now.
        let rep = run_clip(&gdal, &c, &layout, &plan, &ov, true).unwrap();
        assert_eq!(rep.reused, 1, "{warper}: {:?}", rep.sheets);
    }
}

// ---- GeoPDF-only ("Unregistered") scans: self-georeferencing gate ----

fn corr(edges: [bool; 4], mean_px: f64, max_px: f64) -> histopo_core::distortion::Correction {
    histopo_core::distortion::Correction { edges_found: edges, gcps: 80, order: 2, mean_px, max_px, note: String::new() }
}

#[test]
fn geopdf_gate_needs_a_confident_neatline_fit() {
    assert!(geopdf_gate(&corr([true; 4], 1.0, 3.0)).is_ok());
    assert!(geopdf_gate(&corr([true, true, true, false], 1.0, 3.0)).is_ok(), "three edges with both axes are enough");
    let e = geopdf_gate(&corr([true, true, false, false], 1.0, 3.0)).unwrap_err().to_string();
    assert!(e.contains("2/4"), "{e}");
    assert!(geopdf_gate(&corr([true, false, true, false], 1.0, 3.0)).is_err(), "one axis only");
    let e = geopdf_gate(&corr([true; 4], 9.0, GEOPDF_MAX_DEV_PX + 1.0)).unwrap_err().to_string();
    assert!(e.contains("px"), "{e}");
}

#[test]
fn geopdf_hash_depends_on_dpi_and_registered_hash_does_not() {
    let mut s = sheet(1, -85.75, "NAD27");
    let c = cfg(false);
    let registered = input_hash(&s, "24k", &c, None, None);
    s.geotiff_url = "https://x.invalid/TN_s1_1_1950_24000_geo.pdf".into();
    let a = input_hash(&s, "24k", &c, None, None);
    assert_ne!(a, registered);
    let mut c2 = c.clone();
    c2.fetch.pdf_dpi = 300;
    assert_ne!(a, input_hash(&s, "24k", &c2, None, None));
    // registered sheets keep their hashes whatever the DPI
    s.geotiff_url = String::new();
    assert_eq!(registered, input_hash(&s, "24k", &c2, None, None));
}

#[test]
fn geopdf_sheet_whose_neatline_cannot_be_confirmed_is_quarantined() {
    let gdal = Gdal::detect().unwrap();
    // the synthetic fixture prints no neatline, so the fit finds no edge
    let (_d, layout, mut plan) = setup(&[(1, -85.75, "NAD27", "sheet_a_nad27.tif")]);
    plan.sheets.get_mut(&1).unwrap().geotiff_url = "https://x.invalid/TN_s1_1_1950_24000_geo.pdf".into();
    let rep = run_clip(&gdal, &cfg(false), &layout, &plan, &Overrides::default(), false).unwrap();
    assert_eq!((rep.done, rep.quarantined, rep.errors), (0, 1, 0), "{:?}", rep.sheets);
    assert_eq!(rep.sheets[0].georef.as_deref(), Some("self"));
    assert_eq!(rep.sheets[0].check.as_deref(), Some("georef"));
    let q = Quarantine::load(&layout);
    let e = q.entries.iter().find(|e| e.scan_id == 1).expect("quarantine entry");
    assert_eq!((e.stage.as_str(), e.check.as_str()), ("clip", "georef"));
    assert!(e.reason.contains("not confident"), "{}", e.reason);
    assert!(!layout.clipped_path("24k", 1).exists());
}

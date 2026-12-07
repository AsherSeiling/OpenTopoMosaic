use histopo_core::geom::{cutline_geojson, zoom_res};
use histopo_core::report::write_json;
use histopo_core::{Bounds, ClippedSheet, Config, Datum, Gdal, Layout, Plan, PlannedLayer, Quarantine};
use histopo_mosaic::{build_layer, run_mosaic};
use std::collections::BTreeMap;
use std::path::Path;

const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures");

fn cfg() -> Config {
    serde_json::from_value(serde_json::json!({
        "work_dir": "/unused",
        "aoi": {"name": "t", "geoid": "47141"},
        "bands": [{"name": "24k", "scales": [24000]}],
        "epochs": [{"name": "latest", "rule": "latest"}]
    }))
    .unwrap()
}

fn clip_fixture(gdal: &Gdal, layout: &Layout, id: u64, fixture: &str, b: Bounds) -> ClippedSheet {
    let zoom = 11u8;
    let res = zoom_res(zoom);
    let cut = layout.scratch_dir().join(format!("{id}_cut.geojson"));
    std::fs::create_dir_all(layout.scratch_dir()).unwrap();
    std::fs::write(&cut, cutline_geojson(&b, &Datum::Nad27, 50).unwrap()).unwrap();
    let out = layout.clipped_path("24k", id);
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    let src = format!("{FIX}/{fixture}");
    let r = res.to_string();
    gdal.run(
        "gdalwarp",
        &[
            "-overwrite", "-q", "-of", "GTiff", "-cutline", cut.to_str().unwrap(), "-crop_to_cutline", "-t_srs", "EPSG:3857", "-tr", &r, &r,
            "-tap", "-r", "bilinear", "-dstalpha", "-co", "COMPRESS=ZSTD", "-co", "PREDICTOR=2", "-co", "TILED=YES", &src, out.to_str().unwrap(),
        ],
    )
    .unwrap();
    let info = gdal.info_json(&out).unwrap();
    let gt: Vec<f64> = info["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let w = info["size"][0].as_u64().unwrap() as u32;
    let h = info["size"][1].as_u64().unwrap() as u32;
    let cs = ClippedSheet {
        scan_id: id,
        band: "24k".into(),
        path: out.display().to_string(),
        hash: format!("h{id}"),
        zoom,
        res,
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
        fill_region: None,
        georef: None,
    };
    write_json(&layout.clipped_meta("24k", id), &cs).unwrap();
    cs
}

fn setup() -> (Gdal, tempfile::TempDir, Layout, ClippedSheet, ClippedSheet) {
    let gdal = Gdal::detect().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let layout = Layout::new(dir.path(), "t");
    let a = clip_fixture(&gdal, &layout, 1, "sheet_a_nad27.tif", Bounds { west: -85.75, south: 36.125, east: -85.625, north: 36.25 });
    let b = clip_fixture(&gdal, &layout, 2, "sheet_b_nad27.tif", Bounds { west: -85.625, south: 36.125, east: -85.5, north: 36.25 });
    (gdal, dir, layout, a, b)
}

fn plan(layers: Vec<PlannedLayer>) -> Plan {
    Plan { fill_regions: Default::default(), aoi_name: "t".into(), created: "now".into(), sheets: BTreeMap::new(), sheet_band: BTreeMap::new(), layers }
}

/// Plan whose sheet_band lists the layers' sheets (band 24k).
fn plan_one(layers: Vec<PlannedLayer>) -> Plan {
    let mut p = plan(layers);
    for l in &p.layers.clone() {
        for id in &l.sheets {
            p.sheet_band.insert(*id, "24k".into());
        }
    }
    p
}

fn pl(epoch: &str, publish: bool, sheets: Vec<u64>) -> PlannedLayer {
    PlannedLayer { epoch: epoch.into(), band: "24k".into(), publish, coverage: 1.0, aoi_coverage: 1.0, sheets, missing_cells: vec![] }
}

#[test]
fn build_layer_makes_cog() {
    let (gdal, _d, layout, a, b) = setup();
    let (vrt, cog) = build_layer(&gdal, &cfg(), &layout, "latest", "24k", &[a.clone(), b.clone()]).unwrap();
    assert!(vrt.exists() && cog.exists());
    assert_eq!(cog, layout.cog_path("latest", "24k"));
    let info = gdal.info_json(&cog).unwrap();
    let bands = info["bands"].as_array().unwrap();
    assert_eq!(bands.len(), 3, "{info}");
    assert_eq!(info["metadata"]["IMAGE_STRUCTURE"]["COMPRESSION"], "YCbCr JPEG");
    assert_eq!(info["metadata"]["IMAGE_STRUCTURE"]["LAYOUT"], "COG");
    for band in bands {
        assert!(band["mask"]["flags"].as_array().unwrap().iter().any(|f| f == "PER_DATASET"), "{band}");
        assert!(!band["overviews"].as_array().unwrap().is_empty());
    }
    assert!(info["coordinateSystem"]["wkt"].as_str().unwrap().contains("3857"));
    let gt: Vec<f64> = info["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let res = zoom_res(11);
    assert!((gt[1] - res).abs() < 1e-6 && (gt[5] + res).abs() < 1e-6);
    let w = info["size"][0].as_f64().unwrap();
    let h = info["size"][1].as_f64().unwrap();
    // COG tiling scheme may pad outward; extent must cover both sheets.
    let (minx, maxy) = (gt[0], gt[3]);
    let (maxx, miny) = (gt[0] + gt[1] * w, gt[3] + gt[5] * h);
    let tol = res * 2.0;
    let minx_all = a.extent[0].min(b.extent[0]);
    let maxx_all = a.extent[2].max(b.extent[2]);
    let miny_all = a.extent[1].min(b.extent[1]);
    let maxy_all = a.extent[3].max(b.extent[3]);
    assert!(minx <= minx_all + tol && maxx >= maxx_all - tol && miny <= miny_all + tol && maxy >= maxy_all - tol);
    // and spans more than one sheet's width
    assert!(maxx - minx > (a.extent[2] - a.extent[0]) * 1.5);
}

#[test]
fn mixed_zoom_errors() {
    let (gdal, _d, layout, a, mut b) = setup();
    b.zoom = 12;
    assert!(build_layer(&gdal, &cfg(), &layout, "latest", "24k", &[a, b]).is_err());
}

#[test]
fn run_mosaic_policy_quarantine_resume() {
    let (gdal, _d, layout, a, b) = setup();
    let cfg = cfg();
    // stale COG for the unpublished layer
    let stale = layout.cog_path("1950s", "24k");
    std::fs::write(&stale, b"old").unwrap();
    let mut q = Quarantine::default();
    q.add(2, "qa", "seam", "bad");
    q.save(&layout).unwrap();
    let plan = plan(vec![pl("latest", true, vec![1, 2, 3]), pl("1950s", false, vec![1])]);

    let unplanned = layout.cog_path("1940s", "62k");
    std::fs::write(&unplanned, b"old").unwrap();
    let r = run_mosaic(&gdal, &cfg, &layout, &plan, false).unwrap();
    assert!(!unplanned.exists(), "COG of a layer not in the plan is removed");
    assert_eq!((r.built, r.reused), (1, 0));
    let l = &r.layers[0];
    assert_eq!(l.status, "built");
    assert_eq!(l.sheets_used, vec![1]);
    assert_eq!(l.sheets_dropped, vec![2, 3]); // 2 quarantined, 3 no sidecar
    assert_eq!(l.zoom, Some(11));
    assert!(l.bytes > 0 && !l.hash.is_empty());
    assert_eq!(r.layers[1].status, "skipped_policy");
    assert!(!stale.exists());
    let _ = (&a, &b);

    let r2 = run_mosaic(&gdal, &cfg, &layout, &plan, true).unwrap();
    assert_eq!(r2.layers[0].status, "reused");
    assert_eq!((r2.built, r2.reused), (0, 1));
    assert_eq!(r2.layers[0].hash, l.hash);

    // un-quarantine: hash changes -> rebuilt
    Quarantine::default().save(&layout).unwrap();
    let r3 = run_mosaic(&gdal, &cfg, &layout, &plan, true).unwrap();
    assert_eq!(r3.layers[0].status, "built");
    assert_eq!(r3.layers[0].sheets_used, vec![1, 2]);

    // everything dropped -> empty, stale COG removed
    let p = plan_empty();
    let r4 = run_mosaic(&gdal, &cfg, &layout, &p, true).unwrap();
    assert_eq!(r4.layers[0].status, "empty");
    assert!(!Path::new(&layout.cog_path("latest", "24k")).exists());
}

fn plan_empty() -> Plan {
    plan(vec![pl("latest", true, vec![99])])
}

#[test]
fn prune_then_reuse_or_restore() {
    let (gdal, _d, layout, _a, _b) = setup();
    let cfg = cfg();
    let plan = plan(vec![pl("latest", true, vec![1, 2])]);
    let r = run_mosaic(&gdal, &cfg, &layout, &plan, false).unwrap();
    assert_eq!(r.built, 1);
    let pr = histopo_mosaic::prune_clipped(&layout, &r).unwrap();
    assert_eq!(pr.sheets, 2);
    assert!(pr.bytes > 0);
    assert!(!layout.clipped_path("24k", 1).exists() && !layout.vrt_path("latest", "24k").exists());
    let sc: ClippedSheet = histopo_core::report::read_json(&layout.clipped_meta("24k", 1)).unwrap();
    assert!(sc.pruned);

    // Unchanged layer: reused from pruned sidecars.
    let r2 = run_mosaic(&gdal, &cfg, &layout, &plan, true).unwrap();
    assert_eq!((r2.reused, r2.layers[0].status.as_str()), (1, "reused"));
    assert!(r2.needs_restore.is_empty());
    assert!(histopo_mosaic::pruned_needed(&cfg, &layout, &plan).is_empty(), "fresh layer needs nothing");

    // Layer changes (sheet 2 quarantined): rebuild needed, sheet 1 is pruned -> restore, COG kept.
    let mut q = Quarantine::default();
    q.add(2, "qa", "seam", "bad");
    q.save(&layout).unwrap();
    assert_eq!(histopo_mosaic::pruned_needed(&cfg, &layout, &plan), vec![1], "stale layer: restore up front");
    let r3 = run_mosaic(&gdal, &cfg, &layout, &plan, true).unwrap();
    assert_eq!(r3.layers[0].status, "needs_restore");
    assert_eq!(r3.needs_restore, vec![1]);
    assert!(layout.cog_path("latest", "24k").exists());

    // Sheet 2 leaves the plan: its sidecar + tif are orphans.
    let small = plan_one(vec![pl("latest", true, vec![1])]);
    let o = histopo_mosaic::remove_orphans(&layout, &small, &["24k".to_string()]).unwrap();
    assert_eq!(o.sheets, 1);
    assert!(!layout.clipped_meta("24k", 2).exists() && layout.clipped_meta("24k", 1).exists());
}

#[test]
fn combine_uses_virtual_overviews_without_vrt_ovr() {
    let gdal = Gdal::detect().unwrap();
    let d1 = tempfile::tempdir().unwrap();
    let d2 = tempfile::tempdir().unwrap();
    let dout = tempfile::tempdir().unwrap();
    let l1 = Layout::new(d1.path(), "b1");
    let l2 = Layout::new(d2.path(), "b2");
    let lout = Layout::new(dout.path(), "state");
    let a = clip_fixture(&gdal, &l1, 1, "sheet_a_nad27.tif", Bounds { west: -85.75, south: 36.125, east: -85.625, north: 36.25 });
    let b = clip_fixture(&gdal, &l2, 2, "sheet_b_nad27.tif", Bounds { west: -85.625, south: 36.125, east: -85.5, north: 36.25 });
    let cfg1 = cfg();
    let mut cfg2 = cfg();
    cfg2.aoi.name = "b2".into();
    let p1 = plan_one(vec![pl("latest", true, vec![1])]);
    let p2 = plan_one(vec![pl("latest", true, vec![2])]);
    let _ = a;
    let _ = b;
    assert_eq!(run_mosaic(&gdal, &cfg1, &l1, &p1, false).unwrap().built, 1);
    assert_eq!(run_mosaic(&gdal, &cfg2, &l2, &p2, false).unwrap().built, 1);

    let r = histopo_mosaic::combine::combine_layer(&gdal, 2, 85, &lout, "latest", "24k", &[(l1, p1), (l2, p2)]).unwrap();
    let vrt = Path::new(&r.vrt);
    assert!(vrt.exists());
    assert!(!Path::new(&format!("{}.ovr", vrt.display())).exists(), "default combine must not build .vrt.ovr");
    let vrt_xml = std::fs::read_to_string(vrt).unwrap();
    assert!(vrt_xml.contains("<OverviewList"), "VRT should contain <OverviewList>");
}

#[test]
fn build_layer_rust_writer_matches_gdal_writer() {
    let (gdal, _d, layout, a, b) = setup();
    let mut gc = cfg();
    gc.mosaic.writer = "gdal".into();
    let (_, gcog) = build_layer(&gdal, &gc, &layout, "latest", "24k", &[a.clone(), b.clone()]).unwrap();
    let ginfo = gdal.info_json(&gcog).unwrap();
    let mut rc = cfg();
    rc.mosaic.writer = "rust".into();
    let (_, rcog) = build_layer(&gdal, &rc, &layout, "latest", "24k", &[a.clone(), b.clone()]).unwrap();
    let rinfo = gdal.info_json(&rcog).unwrap();
    assert_eq!(ginfo["size"], rinfo["size"]);
    assert_eq!(ginfo["bands"].as_array().unwrap().len(), rinfo["bands"].as_array().unwrap().len());
    assert!(histopo_mosaic::cogwrite::tiles_sidecar_path(&rcog).exists());
    let t: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(layout.report("timing_latest_24k")).unwrap()).unwrap();
    assert_eq!(t["cog_writer"], "rust");
    assert_eq!(t["cog_tiles_reused"], 0);
    // second build: everything reused
    build_layer(&gdal, &rc, &layout, "latest", "24k", &[a, b]).unwrap();
    let t: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(layout.report("timing_latest_24k")).unwrap()).unwrap();
    assert_eq!(t["cog_tiles_reused"], t["cog_tiles_total"]);
}

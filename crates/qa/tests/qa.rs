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
    clip_region(gdal, layout, sh, fixture, None)
}

/// As `clip`; with a region the cutline is the region's MultiPolygon (gap-fill sheet).
fn clip_region(gdal: &Gdal, layout: &Layout, sh: &Sheet, fixture: &str, region: Option<&histopo_core::FillRegion>) -> ClippedSheet {
    let src = PathBuf::from(FIX).join(fixture);
    std::fs::create_dir_all(layout.scratch_dir()).unwrap();
    std::fs::create_dir_all(layout.clipped_dir("24k")).unwrap();
    let cut = layout.scratch_dir().join(format!("{}_cut.geojson", sh.scan_id));
    let gj = match region {
        Some(r) => histopo_core::geom::cutline_geojson_region(r, &Datum::Nad27, 100).unwrap(),
        None => cutline_geojson(&sh.bounds, &Datum::Nad27, 100).unwrap(),
    };
    std::fs::write(&cut, gj).unwrap();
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
        fill_region: region.cloned(),
        georef: None,
    };
    write_json(&layout.clipped_meta("24k", sh.scan_id), &c).unwrap();
    c
}

fn plan(sheets: &[Sheet]) -> Plan {
    Plan { fill_regions: Default::default(),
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

/// A gap-fill sheet cut to a small interior region has no neatline edges, a fraction of the
/// footprint valid and its seam with a neighbour is a region boundary: none of that is a QA failure.
#[test]
fn trimmed_gap_fill_sheet_is_not_flagged() {
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let (a, b) = (sheet(1, -85.75, -85.625), sheet(2, -85.625, -85.5));
    let region = histopo_core::FillRegion { rects: vec![[-85.72, 36.15, -85.66, 36.21]] };
    clip_region(&gdal, &layout, &a, "sheet_a_nad27.tif", Some(&region));
    clip(&gdal, &layout, &b, "sheet_b_nad27.tif");
    let mut p = plan(&[a.clone(), b]);
    p.fill_regions.insert(1, region.clone());
    let rep = run_qa(&gdal, &cfg(), &layout, &p, &Overrides::default()).unwrap();
    let sa = rep.sheets.iter().find(|s| s.scan_id == 1).unwrap();
    assert!(sa.passed && sa.failures.is_empty(), "{sa:?}");
    assert!(sa.valid_fraction > 0.9 && sa.valid_fraction <= 1.0, "valid vs region {}", sa.valid_fraction);
    assert_eq!(rep.sheets_quarantined, 0);
    assert!(rep.seams.is_empty(), "no seam is measured against a filler: {:?}", rep.seams);

    // The same raster WITHOUT the region marker is rejected (control).
    let c = clip_region(&gdal, &layout, &a, "sheet_a_nad27.tif", Some(&region));
    let mut plain = c.clone();
    plain.fill_region = None;
    let q = check_sheet(&gdal, &cfg(), &layout, &a, &plain).unwrap();
    assert!(!q.passed, "{q:?}");
}

/// Synthetic opaque RGBA strip (z16) over the z16 grid columns `[c0, c1)` x northing rows `[r0, r1)`, written as a clipped sheet sidecar (band 24k).
fn strip(layout: &Layout, sh: &Sheet, c0: i64, c1: i64, r0: i64, r1: i64, fill: Option<&histopo_core::FillRegion>) {
    let res = zoom_res(16);
    let (w, h) = ((c1 - c0) as usize, (r1 - r0) as usize);
    let mut bsq = vec![150u8; 4 * w * h];
    bsq[3 * w * h..].fill(255);
    let extent = [c0 as f64 * res, r0 as f64 * res, c1 as f64 * res, r1 as f64 * res];
    std::fs::create_dir_all(layout.clipped_dir("24k")).unwrap();
    let path = layout.clipped_path("24k", sh.scan_id);
    histopo_core::raster::write_rgba_bsq_geotiff(&path, w, h, &bsq, extent).unwrap();
    let c = ClippedSheet {
        scan_id: sh.scan_id,
        band: "24k".into(),
        path: path.to_string_lossy().into(),
        hash: "x".into(),
        zoom: 16,
        res,
        native_res_3857: 2.4,
        file_datum: Datum::Nad27,
        extent,
        width: w as u32,
        height: h as u32,
        seconds: 0.0,
        raw_bytes: 0,
        pruned: false,
        color: None,
        distortion: None,
        qa_stats: None,
        grid: None,
        fill_region: fill.cloned(),
        georef: None,
    };
    write_json(&layout.clipped_meta("24k", sh.scan_id), &c).unwrap();
}

/// Seam gaps/overlaps far beyond the old +-4 px window are measured at their true size, and a gap
/// that a gap-filler sheet closes is reported as bridged, not missing.
#[test]
fn seam_measures_large_gaps_and_overlaps() {
    let gdal = Gdal::detect().unwrap();
    let res = zoom_res(16);
    let (a, b) = (sheet(1, -85.75, -85.625), sheet(2, -85.625, -85.5));
    let e = histopo_core::geom::transform_points(&gdal, "EPSG:4267", "EPSG:3857", &[[-85.625, 36.1875]]).unwrap()[0];
    let (cbd, rmid) = ((e[0] / res).round() as i64, (e[1] / res).round() as i64);
    let (r0, r1) = (rmid - 30, rmid + 30);
    let run = |a_end: i64, b_start: i64, filler: bool| -> SeamQa {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(d.path(), "t");
        strip(&layout, &a, cbd - 400, a_end, r0, r1, None);
        strip(&layout, &b, b_start, cbd + 400, r0, r1, None);
        let mut sheets = vec![a.clone(), b.clone()];
        if filler {
            let f = sheet(3, -85.64, -85.61);
            let region = histopo_core::FillRegion { rects: vec![[-85.64, 36.125, -85.61, 36.25]] };
            strip(&layout, &f, cbd - 100, cbd + 100, r0, r1, Some(&region));
            sheets.push(f);
        }
        let seams = check_seams(&gdal, &cfg(), &layout, &plan(&sheets)).unwrap();
        assert_eq!(seams.len(), 1, "{seams:?}");
        seams[0].clone()
    };
    let gap = run(cbd - 65, cbd + 65, false);
    assert!(gap.max_gap_px >= 100 && gap.max_gap_px <= 131 && gap.max_overlap_px == 0 && !gap.passed, "{gap:?}");
    let ov = run(cbd + 65, cbd - 65, false);
    assert!(ov.max_overlap_px >= 100 && ov.max_overlap_px <= 131 && ov.max_gap_px == 0 && !ov.passed, "{ov:?}");
    let bridged = run(cbd - 65, cbd + 65, true);
    assert!(bridged.max_gap_px == 0 && bridged.max_bridged_px >= 100 && bridged.passed, "{bridged:?}");
    assert!(histopo_qa::SEAM_SEARCH_M >= 500.0 && (histopo_qa::SEAM_SEARCH_M / res) as i64 >= 200);
}

/// Quads of different datums overlap/gap by the footprint difference: that expected offset passes,
/// a residual beyond it still fails, and a same-datum gap of the same size still fails.
#[test]
fn cross_datum_seam_is_judged_against_expected_offset() {
    use histopo_core::{TrueFootprint, TrueFootprints};
    let gdal = Gdal::detect().unwrap();
    let res = zoom_res(16);
    let (a, b) = (sheet(1, -85.75, -85.625), sheet(2, -85.625, -85.5));
    let e = histopo_core::geom::transform_points(&gdal, "EPSG:4267", "EPSG:3857", &[[-85.625, 36.1875]]).unwrap()[0];
    let (cbd, rmid) = ((e[0] / res).round() as i64, (e[1] / res).round() as i64);
    let (r0, r1) = (rmid - 30, rmid + 30);
    let deg_per_px = res / 111_319.490_793;
    // `a` extends 65 px past the edge, `b` 65 px before it: a 130 px overlap; `b` also ends a few rows
    // short on one side (only one sheet reaches those lines).
    let run = |a_end: i64, b_start: i64, shift_px: f64| -> SeamQa {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(d.path(), "t");
        strip(&layout, &a, cbd - 400, a_end, r0, r1, None);
        strip(&layout, &b, b_start, cbd + 400, r0 + 10, r1, None);
        let mut fps = TrueFootprints::identity();
        fps.insert(2, TrueFootprint::translated(&b.bounds, [shift_px * deg_per_px, 0.0]));
        let seams = check_seams_with(&gdal, &cfg(), &layout, &plan(&[a.clone(), b.clone()]), &fps).unwrap();
        assert_eq!(seams.len(), 1, "{seams:?}");
        seams[0].clone()
    };
    let ok = run(cbd + 65, cbd - 65, -130.0);
    assert!(ok.passed && ok.max_overlap_px <= 8 && (ok.expected_offset_px + 130.0).abs() < 1.0, "{ok:?}");
    let gap_ok_unfilled = run(cbd - 65, cbd + 65, 130.0);
    assert!(!gap_ok_unfilled.passed && gap_ok_unfilled.max_gap_px >= 100, "expected datum gap with no filler still fails: {gap_ok_unfilled:?}");
    let bad = run(cbd + 65, cbd - 65, -60.0);
    assert!(!bad.passed, "overlap beyond the expected 60 px: {bad:?}");
    let same = run(cbd - 65, cbd + 65, 0.0);
    assert!(!same.passed && same.max_gap_px >= 100 && same.expected_offset_px == 0.0, "same-datum gap: {same:?}");
}

/// The expected datum gap between A and B is closed by a THIRD primary sheet C (no fill region):
/// it counts as bridged and the seam passes; without C the same gap fails.
#[test]
fn cross_datum_gap_covered_by_third_primary_passes() {
    use histopo_core::{TrueFootprint, TrueFootprints};
    let gdal = Gdal::detect().unwrap();
    let res = zoom_res(16);
    let (a, b) = (sheet(1, -85.75, -85.625), sheet(2, -85.625, -85.5));
    let c = sheet(3, -85.64, -85.61);
    let e = histopo_core::geom::transform_points(&gdal, "EPSG:4267", "EPSG:3857", &[[-85.625, 36.1875]]).unwrap()[0];
    let (cbd, rmid) = ((e[0] / res).round() as i64, (e[1] / res).round() as i64);
    let (r0, r1) = (rmid - 30, rmid + 30);
    let deg_per_px = res / 111_319.490_793;
    let run = |with_c: bool| -> SeamQa {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(d.path(), "t");
        strip(&layout, &a, cbd - 400, cbd - 65, r0, r1, None);
        strip(&layout, &b, cbd + 65, cbd + 400, r0, r1, None);
        let mut sheets = vec![a.clone(), b.clone()];
        if with_c {
            strip(&layout, &c, cbd - 100, cbd + 100, r0, r1, None);
            sheets.push(c.clone());
        }
        let mut fps = TrueFootprints::identity();
        fps.insert(2, TrueFootprint::translated(&b.bounds, [130.0 * deg_per_px, 0.0]));
        let seams = check_seams_with(&gdal, &cfg(), &layout, &plan(&sheets), &fps).unwrap();
        assert_eq!(seams.len(), 1, "{seams:?}");
        seams[0].clone()
    };
    let covered = run(true);
    assert!(covered.passed && covered.max_gap_px == 0 && covered.max_bridged_px >= 100, "{covered:?}");
    let open = run(false);
    assert!(!open.passed && open.max_gap_px >= 100, "{open:?}");
}

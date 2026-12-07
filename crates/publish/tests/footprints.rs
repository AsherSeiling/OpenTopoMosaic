use histopo_core::{Bounds, Gdal, Layout, Plan, PlannedLayer, Sheet};
use histopo_publish::{run_publish, write_footprints};
use std::collections::BTreeMap;

fn sheet(id: u64, datum: &str, b: Bounds, scale: u32, edition: Option<i32>) -> Sheet {
    Sheet {
        scan_id: id,
        map_name: format!("Sheet {id}"),
        state: "TN".into(),
        scale,
        bounds: b,
        date_on_map: edition,
        imprint_year: None,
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
    let mut sheets = BTreeMap::new();
    sheets.insert(1, sheet(1, "NAD27", a, 24000, Some(1950)));
    sheets.insert(2, sheet(2, "NAD83", b, 100000, Some(1990)));
    let mut sheet_band = BTreeMap::new();
    sheet_band.insert(1, "24k".to_string());
    sheet_band.insert(2, "100k".to_string());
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
        layers: vec![lay("latest", "24k", vec![1]), lay("latest", "100k", vec![2]), lay("earliest", "24k", vec![1])],
    }
}

#[test]
fn footprints_gpkg() {
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let n = write_footprints(&gdal, &layout, &plan()).unwrap();
    assert_eq!(n, 2);
    let out = gdal.run("ogrinfo", &["-so", layout.footprints_gpkg().to_str().unwrap(), "footprints"]).unwrap();
    assert!(out.contains("Feature Count: 2"), "{out}");
    assert!(out.contains("3857"), "{out}");
    for f in ["scan_id: Integer64", "map_name:", "edition: Integer", "imprint: Integer", "scale: Integer", "band:", "epochs:", "quarantined: Integer", "geotiff_url:"] {
        assert!(out.contains(f), "missing {f}: {out}");
    }
    let rows = gdal
        .run("ogrinfo", &["-q", "-geom=NO", layout.footprints_gpkg().to_str().unwrap(), "-sql", "SELECT scan_id, epochs FROM footprints ORDER BY scan_id"])
        .unwrap();
    assert!(rows.contains("epochs (String) = earliest,latest"), "{rows}");
}

/// A plan with no footprintable sheet (all quarantined / unsupported) still publishes: empty
/// footprints layer with the full schema, no error.
#[test]
fn empty_plan_writes_empty_footprints_with_schema() {
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let mut p = plan();
    p.sheets.clear();
    p.sheet_band.clear();
    for l in &mut p.layers {
        l.sheets.clear();
        l.publish = false;
    }
    let n = write_footprints(&gdal, &layout, &p).unwrap();
    assert_eq!(n, 0);
    let out = gdal.run("ogrinfo", &["-so", layout.footprints_gpkg().to_str().unwrap(), "footprints"]).unwrap();
    assert!(out.contains("Feature Count: 0"), "{out}");
    for f in ["scan_id: Integer64", "map_name:", "band:", "epochs:", "quarantined: Integer", "geotiff_url:"] {
        assert!(out.contains(f), "missing {f}: {out}");
    }
}

/// Regional datums (Old Hawaiian ...) now get footprints instead of "unsupported datum".
#[test]
fn regional_datum_sheet_gets_a_footprint() {
    let gdal = Gdal::detect().unwrap();
    if !gdal.supports(&histopo_core::Datum::OldHawaiian) {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let mut p = plan();
    p.sheets.get_mut(&1).unwrap().datum = "Old Hawaiian".into();
    p.sheets.get_mut(&1).unwrap().bounds = Bounds { west: -155.0, south: 19.625, east: -154.875, north: 19.75 };
    assert_eq!(write_footprints(&gdal, &layout, &p).unwrap(), 2);
}

#[test]
fn run_publish_end_to_end() {
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let cfg: histopo_core::Config = serde_json::from_value(serde_json::json!({
        "work_dir": d.path().to_str().unwrap(),
        "aoi": {"name": "t", "geoid": "1"},
        "bands": [{"name": "100k", "scales": [100000], "visible_below": 300000}, {"name": "24k", "scales": [24000], "visible_below": 75000}],
        "epochs": [{"name": "latest", "rule": "latest"}, {"name": "earliest", "rule": "earliest"}]
    }))
    .unwrap();
    std::fs::create_dir_all(layout.aoi_dir()).unwrap();
    std::fs::write(layout.cog_path("latest", "24k"), b"x").unwrap();
    let rep = run_publish(&gdal, &cfg, &layout, &plan()).unwrap();
    assert_eq!(rep.layers.len(), 1);
    assert_eq!(rep.layers[0].visible_below, Some(75000));
    assert_eq!(rep.missing, vec!["latest/100k".to_string(), "earliest/24k".to_string()]);
    assert_eq!(rep.footprint_features, 2);
    let xml = std::fs::read_to_string(layout.qgs_path()).unwrap();
    assert!(xml.contains("histopo_latest_24k"));
    assert!(!layout.qgs_path().with_extension("qgs.tmp").exists());
}

/// Loads the project in QGIS's bundled python and checks every layer is valid.
#[test]
#[ignore]
fn qgis_loads_project() {
    let app = std::path::Path::new("/Applications/QGIS-final-4_2_3.app");
    if !app.exists() {
        return;
    }
    let py = ["Contents/MacOS/python3.12", "Contents/MacOS/python", "Contents/MacOS/bin/python3"]
        .iter()
        .map(|p| app.join(p))
        .find(|p| p.exists());
    let Some(py) = py else { return };
    let gdal = Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(d.path(), "t");
    let cfg: histopo_core::Config = serde_json::from_value(serde_json::json!({
        "work_dir": d.path().to_str().unwrap(),
        "aoi": {"name": "t", "geoid": "1"},
        "bands": [{"name": "24k", "scales": [24000], "visible_below": 75000}],
        "epochs": [{"name": "latest", "rule": "latest"}]
    }))
    .unwrap();
    std::fs::create_dir_all(layout.aoi_dir()).unwrap();
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/sheet_a_nad27.tif");
    gdal.run("gdalwarp", &["-t_srs", "EPSG:3857", fixture, layout.cog_path("latest", "24k").to_str().unwrap()]).unwrap();
    run_publish(&gdal, &cfg, &layout, &plan()).unwrap();
    let script = format!(
        "import sys\nfrom qgis.core import QgsApplication, QgsProject\nQgsApplication.setPluginPath(r'{}')\napp = QgsApplication([], False)\napp.initQgis()\np = QgsProject.instance()\nassert p.read(r'{}')\nassert p.crs().authid() == 'EPSG:3857', 'project CRS not loaded: %r' % p.crs().authid()\nls = p.mapLayers().values()\nbad = [l.name() for l in ls if not l.isValid()]\nprint('layers', len(ls), 'bad', bad)\nsys.exit(1 if bad or not ls else 0)\n",
        app.join("Contents/PlugIns/qgis").display(),
        layout.qgs_path().display()
    );
    let out = std::process::Command::new(py).arg("-c").arg(script).env("QT_QPA_PLATFORM", "offscreen")
        .env("PYTHONHOME", app.join("Contents/Resources"))
        .env(
            "PYTHONPATH",
            format!(
                "{}:{}:{}",
                app.join("Contents/Resources/python3.12").display(),
                app.join("Contents/Resources/python3.12/lib-dynload").display(),
                app.join("Contents/Resources/python3.12/site-packages").display()
            ),
        )
        .env("PROJ_DATA", app.join("Contents/Resources/qgis/proj"))
        .env("PROJ_LIB", app.join("Contents/Resources/qgis/proj"))
        .env("GDAL_DATA", app.join("Contents/Resources/qgis/gdal")).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

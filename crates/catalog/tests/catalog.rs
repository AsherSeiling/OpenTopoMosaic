use histopo_catalog::*;
use histopo_core::Bounds;

const FX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures");

fn fresh() -> (tempfile::TempDir, Catalog) {
    let d = tempfile::tempdir().unwrap();
    let c = Catalog::open(&d.path().join("sub/htmc.sqlite")).unwrap();
    (d, c)
}

#[test]
fn csv_ingest_and_roundtrip() {
    let (_d, mut c) = fresh();
    let f = std::fs::File::open(format!("{FX}/htmc_sample.csv")).unwrap();
    let r = c.ingest_csv(f, "test").unwrap();
    assert_eq!((r.rows_inserted, r.rows_skipped), (17, 1));
    assert!(r.schema_ok);
    assert!(r.skipped_examples[0].starts_with("999002"));
    assert_eq!(c.count().unwrap(), 17);
    let s = c.get(143684).unwrap().unwrap();
    assert_eq!(s.map_name, "Baxter");
    assert_eq!(s.scale, 24000);
    assert_eq!(s.date_on_map, Some(1955));
    assert_eq!(s.imprint_year, Some(1956));
    assert_eq!(s.datum, "NAD27");
    assert_eq!(s.bounds, Bounds { west: -85.75, south: 36.125, east: -85.625, north: 36.25 });
    assert_eq!(c.get(999001).unwrap().unwrap().date_on_map, None);
    // re-ingest replaces
    let f = std::fs::File::open(format!("{FX}/htmc_sample.csv")).unwrap();
    c.ingest_csv(f, "test").unwrap();
    assert_eq!(c.count().unwrap(), 17);
}

#[test]
fn bad_schema_names_column() {
    let (_d, mut c) = fresh();
    let f = std::fs::File::open(format!("{FX}/htmc_bad_schema.csv")).unwrap();
    let e = c.ingest_csv(f, "x").unwrap_err().to_string();
    assert!(e.contains("date_on_map"), "{e}");
}

#[test]
fn bulk_zip() {
    let (d, mut c) = fresh();
    let r = c.ingest_bulk_zip(std::path::Path::new(&format!("{FX}/topomaps_sample.zip")), "u").unwrap();
    assert!(r.rows_inserted > 0);
    assert_eq!(c.count().unwrap(), r.rows_inserted);
    drop(d);
}

#[test]
fn bbox_queries() {
    let (_d, mut c) = fresh();
    c.ingest_csv(std::fs::File::open(format!("{FX}/htmc_sample.csv")).unwrap(), "t").unwrap();
    let putnam = Bounds { west: -85.809349, south: 35.978492, east: -85.100213, north: 36.305146 };
    assert!(c.query_bbox(&putnam).unwrap().iter().any(|s| s.scan_id == 143684));
    // touches Baxter's east edge only
    let touch = Bounds { west: -85.625, south: 36.15, east: -85.5, north: 36.2 };
    assert!(!c.query_bbox(&touch).unwrap().iter().any(|s| s.scan_id == 143684));
}

#[test]
fn tnm_json() {
    let (_d, mut c) = fresh();
    let j = std::fs::read_to_string(format!("{FX}/tnm_sample.json")).unwrap();
    let n = c.ingest_tnm_json(&j).unwrap();
    assert_eq!(n, 3);
    let s = c.get(149610).unwrap().unwrap();
    assert_eq!((s.map_name.as_str(), s.state.as_str(), s.scale, s.date_on_map), ("Cookeville", "TN", 100000, Some(1943)));
}

#[test]
fn last_sync_roundtrip() {
    let (_d, mut c) = fresh();
    assert!(c.last_sync().unwrap().is_none());
    let r = c.ingest_csv(std::fs::File::open(format!("{FX}/htmc_sample.csv")).unwrap(), "t").unwrap();
    c.record_sync(&r).unwrap();
    let l = c.last_sync().unwrap().unwrap();
    assert_eq!(l.rows_inserted, 17);
    assert_eq!(l.synced_at, r.synced_at);
}

const UNREG_CSV: &str = "scan_id,map_name,primary_state,westbc,eastbc,northbc,southbc,date_on_map,imprint_year,datum,projection,print_releases,publishers,map_scale,grid_size,geotiff_url,variations,product_url\n\
349533,Mahukona,Hawaii,-156.0,-155.875,20.3083333,20.1833333,1957,1976,Old Hawaiian,Polyconic,Standard,USGS,24000,7.5 X 7.5 Minute,Unregistered,Woodland,https://x.invalid/HI_Mahukona_349533_1957_24000_geo.pdf\n\
349534,Other,Hawaii,-156.0,-155.875,20.3083333,20.1833333,1957,1976,Old Hawaiian,Polyconic,Standard,USGS,24000,7.5 X 7.5 Minute,https://x.invalid/HI_Other_349534_1957_24000_geo.tif,Woodland,https://x.invalid/HI_Other_349534_1957_24000_geo.pdf\n\
349535,NoPdf,Hawaii,-156.0,-155.875,20.3083333,20.1833333,1957,1976,Old Hawaiian,Polyconic,Standard,USGS,24000,7.5 X 7.5 Minute,Unregistered,Woodland,\n";

#[test]
fn unregistered_rows_expose_the_geopdf_as_their_raster() {
    let (_d, mut c) = fresh();
    c.ingest_csv(UNREG_CSV.as_bytes(), "t").unwrap();
    let m = c.get(349533).unwrap().unwrap();
    assert!(m.is_geopdf(), "{}", m.geotiff_url);
    assert!(m.geotiff_url.ends_with("HI_Mahukona_349533_1957_24000_geo.pdf"));
    // a published GeoTIFF keeps `geotiff_url` semantics even when a GeoPDF link exists
    let o = c.get(349534).unwrap().unwrap();
    assert!(!o.is_geopdf() && o.geotiff_url.ends_with(".tif"));
    // Unregistered without a GeoPDF link stays unusable
    let n = c.get(349535).unwrap().unwrap();
    assert_eq!(n.geotiff_url, "Unregistered");
    assert!(!n.is_geopdf());
}

#[test]
fn v2_database_gains_product_url_and_needs_reingest() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("old.sqlite");
    {
        let conn = rusqlite::Connection::open(&p).unwrap();
        conn.execute_batch(
            "CREATE TABLE sheets(scan_id INTEGER PRIMARY KEY, map_name TEXT, state TEXT, scale INTEGER, west REAL, south REAL, east REAL, north REAL,
               date_on_map INTEGER NULL, imprint_year INTEGER NULL, datum TEXT, projection TEXT, print_release TEXT, publishers TEXT, grid_size TEXT,
               geotiff_url TEXT, source TEXT, variations TEXT NOT NULL DEFAULT '');
             CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO meta VALUES('schema_version','2');
             INSERT INTO sheets VALUES(1,'A','Hawaii',24000,-156,20.1,-155.9,20.2,1957,NULL,'NAD27','Polyconic','Standard','USGS','7.5 X 7.5 Minute','Unregistered','bulk','');",
        )
        .unwrap();
    }
    let mut c = Catalog::open(&p).unwrap();
    assert_eq!(c.schema_version().unwrap(), 2, "still flagged for re-ingest");
    assert_eq!(c.get(1).unwrap().unwrap().geotiff_url, "Unregistered", "old row readable, no GeoPDF yet");
    c.ingest_csv(UNREG_CSV.as_bytes(), "t").unwrap();
    assert_eq!(c.schema_version().unwrap(), 3);
    assert!(c.get(349533).unwrap().unwrap().is_geopdf());
}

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

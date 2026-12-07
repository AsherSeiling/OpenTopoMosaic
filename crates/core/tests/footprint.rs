//! True footprints through the real PROJ grids (skipped when GDAL/the grid is missing).

use histopo_core::{Bounds, Datum, Gdal, Sheet, TrueFootprints};

fn sheet(id: u64, datum: &str, b: Bounds) -> Sheet {
    Sheet {
        scan_id: id,
        map_name: format!("q{id}"),
        state: "HI".into(),
        scale: 24000,
        bounds: b,
        date_on_map: Some(1995),
        imprint_year: None,
        datum: datum.into(),
        projection: "UTM".into(),
        print_release: "Standard".into(),
        publishers: String::new(),
        grid_size: "7.5 X 7.5 Minute".into(),
        geotiff_url: "http://x/y.tif".into(),
        variations: String::new(),
    }
}

#[test]
fn old_hawaiian_footprint_shifts_hundreds_of_metres() {
    let Ok(gdal) = Gdal::detect() else { return };
    if !gdal.supports(&Datum::OldHawaiian) {
        eprintln!("Old Hawaiian grid missing: skipped");
        return;
    }
    let b = Bounds { west: -155.625, south: 20.0, east: -155.5, north: 20.15 };
    let fps = TrueFootprints::compute(&gdal, &[sheet(1, "Old Hawaiian", b), sheet(2, "NAD83", b), sheet(3, "NAD27", b)]);
    let ohd = fps.get(&sheet(1, "Old Hawaiian", b));
    let nad83 = fps.get(&sheet(2, "NAD83", b));
    eprintln!("OHD shift {:?}, NW corner {:?}", ohd.shift, ohd.ring[(ohd.ring.len() - 1) / 4 * 3]);
    // NAD83 stays put; OHD -> NAD83 moves the NW corner by about +0.0028 deg lon / -0.0031 deg lat (~300 m each).
    assert_eq!(nad83.shift, [0.0, 0.0]);
    let d = (ohd.shift[0].powi(2) + ohd.shift[1].powi(2)).sqrt();
    assert!((0.0013..0.006).contains(&d), "OHD shift {:?} ({d} deg)", ohd.shift);
    // Densified: 4 edges x 4 segments + closing vertex.
    assert_eq!(ohd.ring.len(), 17);
    assert!(ohd.contains(-155.5 + ohd.shift[0] - 1e-4, 20.1 + ohd.shift[1]) && !ohd.contains(-155.5 + ohd.shift[0] + 1e-3, 20.1 + ohd.shift[1]));
    // Second call is served from the process cache and is identical.
    let again = TrueFootprints::compute(&gdal, &[sheet(1, "Old Hawaiian", b)]);
    assert_eq!(again.get(&sheet(1, "Old Hawaiian", b)), ohd);
}

//! Regional datums -> NAD83/WGS 84 through the PROJ grids, checked against `cs2cs`/`projinfo`
//! reference values (cs2cs -d 9 with PROJ_ONLY_BEST_DEFAULT=YES). Needs GDAL + the grids.

use histopo_core::{Datum, Gdal};

fn transform(gdal: &Gdal, epsg: u32, dst: &str, lon: f64, lat: f64) -> Option<(f64, f64)> {
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", &format!("EPSG:{epsg}"), "-t_srs", dst, "-output_xy"], Some(&format!("{lon} {lat}\n"))).ok()?;
    let mut it = out.split_whitespace().map(|v| v.parse::<f64>().ok());
    Some((it.next()??, it.next()??))
}

#[test]
fn regional_datums_use_their_grids() {
    let Ok(gdal) = Gdal::detect() else { return };
    // (datum, input lon/lat, target, cs2cs reference lon/lat)
    let cases = [
        (Datum::OldHawaiian, (-155.5, 19.7), "EPSG:4269", (-155.497363020, 19.696677766)),
        (Datum::PuertoRico, (-66.1, 18.2), "EPSG:4269", (-66.099610539, 18.198012578)),
        (Datum::Guam1963, (144.75, 13.45), "EPSG:4326", (144.752421082, 13.451431583)),
        (Datum::AmericanSamoa1962, (-170.7, -14.3), "EPSG:4326", (-170.701216582, -14.295046519)),
    ];
    for (d, (lon, lat), dst, (elon, elat)) in cases {
        let supported = gdal.supports(&d);
        let r = transform(&gdal, d.geographic_epsg().unwrap(), dst, lon, lat);
        if supported {
            let (x, y) = r.unwrap_or_else(|| panic!("{} supported but transform failed", d.name()));
            assert!((x - elon).abs() < 1e-7 && (y - elat).abs() < 1e-7, "{}: got {x},{y}, cs2cs {elon},{elat}", d.name());
            // The shift is real (hundreds of metres), not a ballpark identity.
            assert!((x - lon).abs() > 1e-4 || (y - lat).abs() > 1e-4, "{} unshifted", d.name());
        } else {
            eprintln!("{} grid missing on this machine: treated as unsupported", d.name());
        }
    }
    // OHD must be supported here (grid ships with PROJ's NADCON5 set on the dev machine).
    assert!(gdal.supports(&Datum::OldHawaiian) || !std::path::Path::new("/opt/homebrew/share/proj/us_noaa_nadcon5_ohd_nad83_1986_hawaii.tif").exists());
    // Datums without a grid are never supported.
    assert!(!gdal.supports(&Datum::Other("ASTRONOMICAL".into())));
}

#[test]
fn preflight_cache_roundtrip_matches_fresh_detection() {
    let Ok(fresh) = Gdal::detect() else { return };
    let dir = tempfile::tempdir().unwrap();
    let a = Gdal::detect_cached(dir.path()).unwrap(); // miss: writes the cache
    assert!(dir.path().join("cache/preflight.json").is_file());
    let b = Gdal::detect_cached(dir.path()).unwrap(); // hit
    assert_eq!(a.datum_report(), b.datum_report());
    assert_eq!(fresh.datum_report(), b.datum_report());
    assert_eq!(a.bin(), b.bin());
    // Tampering with the fingerprint forces a re-verify, which rewrites the cache.
    let p = dir.path().join("cache/preflight.json");
    let t = std::fs::read_to_string(&p).unwrap().replace("gdalwarp=", "gdalwarp=0");
    std::fs::write(&p, t).unwrap();
    let c = Gdal::detect_cached(dir.path()).unwrap();
    assert_eq!(c.datum_report(), fresh.datum_report());
    assert!(!std::fs::read_to_string(&p).unwrap().contains("gdalwarp=0"));
}

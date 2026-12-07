//! Manual check of the neatline locator on a real rasterised GeoPDF (not run by default):
//! `HISTOPO_UNREG_TIF=/path/349533.tif cargo test -p histopo-core --test selfgeoref_real -- --ignored --nocapture`
use histopo_core::selfgeoref::{ground_aspect, locate_neatline};
use histopo_core::Bounds;

#[test]
#[ignore = "needs HISTOPO_UNREG_TIF (a rasterised Mahukona 349533 GeoPDF)"]
fn locates_the_mahukona_neatline() {
    let p = std::env::var("HISTOPO_UNREG_TIF").expect("HISTOPO_UNREG_TIF");
    let b = Bounds { west: -156.0, south: 20.1833333, east: -155.875, north: 20.3083333 };
    let gdal = histopo_core::Gdal::detect().unwrap();
    let tmp = std::env::temp_dir().join(format!("selfgeo_{}.gray", std::process::id()));
    let (w, h, px) = histopo_core::selfgeoref::read_gray(&gdal, std::path::Path::new(&p), &tmp).unwrap();
    let r = locate_neatline(&px, w, h, ground_aspect(&b)).expect("neatline");
    println!("{w}x{h}: {r:?}");
    // the PDF's own registration puts the neatline near x 734.5..13937, y 1016.7..15000 (600 DPI render 0.9896 m/px)
    assert!((r.x0 - 737.0).abs() < 6.0 && (r.y0 - 1017.0).abs() < 6.0, "{r:?}");
}

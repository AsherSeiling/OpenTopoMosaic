//! GeoPDF-only ("Unregistered") scans: download the PDF, rasterise it to the GeoTIFF the clip stage reads.
use histopo_core::config::FetchConfig;
use histopo_core::Gdal;
use histopo_fetch::{fetch_all_with_backoff, FetchJob, GeoPdf};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const FX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures");

/// Tiny HTTP server answering every request with `body`; counts GETs.
fn serve(body: Vec<u8>) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let gets = Arc::new(AtomicUsize::new(0));
    let g = gets.clone();
    std::thread::spawn(move || {
        for sock in l.incoming() {
            let (mut sock, body, g) = (sock.unwrap(), body.clone(), g.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                if head.starts_with("GET") {
                    g.fetch_add(1, Ordering::SeqCst);
                }
                let h = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = sock.write_all(h.as_bytes());
                if head.starts_with("GET") {
                    let _ = sock.write_all(&body);
                }
            });
        }
    });
    (base, gets)
}

fn cfg() -> FetchConfig {
    FetchConfig { concurrency: 2, keep_downloads: false, retries: 1, timeout_secs: 30, max_pending: 8, pdf_dpi: 72 }
}

#[test]
fn geopdf_is_downloaded_and_rasterised_with_its_georeferencing() {
    let gdal = Gdal::detect().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("src.pdf");
    gdal.run("gdal_translate", &["-q", "-of", "PDF", &format!("{FX}/sheet_a_nad27.tif"), pdf.to_str().unwrap()]).unwrap();
    let (base, gets) = serve(std::fs::read(&pdf).unwrap());
    let dl = dir.path().join("dl");
    let job = |dpi: u32| FetchJob { scan_id: 7, url: format!("{base}/HI_X_7_1957_24000_geo.pdf"), dest: dl.join("7.tif"), geopdf: Some(GeoPdf { gdal: gdal.clone(), dpi, bounds: None }) };

    let rep = fetch_all_with_backoff(vec![job(72)], &cfg(), Duration::from_millis(10));
    assert_eq!((rep.ok, rep.failed), (1, 0), "{:?}", rep.outcomes);
    assert_eq!(gets.load(Ordering::SeqCst), 1);
    let dest = dl.join("7.tif");
    let info = gdal.info_json(&dest).unwrap();
    assert_eq!(info["driverShortName"], "GTiff");
    let gt: Vec<f64> = info["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert!((gt[0] + 7140.0).abs() < 1e-6 && (gt[3] - 8460.0).abs() < 1e-6, "georeferencing preserved: {gt:?}");
    assert!(dl.join("7.pdf").exists());

    // second run: already rasterised at this DPI -> skipped, no network
    let rep = fetch_all_with_backoff(vec![job(72)], &cfg(), Duration::from_millis(10));
    assert_eq!((rep.ok, rep.skipped), (1, 1));
    assert_eq!(gets.load(Ordering::SeqCst), 1);

    // another DPI: rebuilt from the cached PDF (HEAD only), different pixel size
    let rep = fetch_all_with_backoff(vec![job(144)], &cfg(), Duration::from_millis(10));
    assert_eq!((rep.ok, rep.skipped), (1, 0), "{:?}", rep.outcomes);
    assert_eq!(gets.load(Ordering::SeqCst), 1, "PDF reused");
    let info2 = gdal.info_json(&dest).unwrap();
    assert_eq!(info2["size"][0].as_u64().unwrap(), 2 * info["size"][0].as_u64().unwrap());
}

#[test]
fn non_pdf_body_is_rejected() {
    let gdal = Gdal::detect().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (base, _) = serve(b"<html>not a pdf</html>".to_vec());
    let job = FetchJob { scan_id: 8, url: format!("{base}/x_geo.pdf"), dest: dir.path().join("8.tif"), geopdf: Some(GeoPdf { gdal, dpi: 72, bounds: None }) };
    let rep = fetch_all_with_backoff(vec![job], &cfg(), Duration::from_millis(10));
    assert_eq!(rep.failed, 1);
    assert!(!Path::new(&dir.path().join("8.tif")).exists());
}

/// A PDF without registration: the printed neatline is located and the raster georeferenced from
/// the catalog bounds, within 1 px of the true neatline.
#[test]
fn unregistered_pdf_is_georeferenced_from_its_neatline() {
    use histopo_core::{Bounds, Datum};
    let gdal = Gdal::detect().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (w, h) = (900usize, 1000usize);
    // neatline rectangle (3 px black), grey-green map inside, white collar
    let (x0, y0, x1, y1) = (120usize, 90usize, 786usize, 913usize);
    let bounds = Bounds { west: -88.125, south: 36.375, east: -88.0, north: 36.5 };
    // aspect of the drawn rectangle must match the bounds' ground aspect
    let aspect = histopo_core::selfgeoref::ground_aspect(&bounds);
    assert!((((x1 - x0) as f64 / (y1 - y0) as f64) / aspect - 1.0).abs() < 0.004, "fixture aspect {aspect}");
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    for y in 0..h {
        for x in 0..w {
            let on = |a: usize, b: usize| a.abs_diff(b) <= 1;
            let line = (y >= y0 && y <= y1 && (on(x, x0) || on(x, x1))) || (x >= x0 && x <= x1 && (on(y, y0) || on(y, y1)));
            let inside = x > x0 && x < x1 && y > y0 && y < y1;
            let v: [u8; 3] = if line { [10, 10, 10] } else if inside { [200, 215, 190] } else { [250, 250, 245] };
            ppm.extend_from_slice(&v);
        }
    }
    let ppm_path = dir.path().join("sheet.ppm");
    std::fs::write(&ppm_path, ppm).unwrap();
    let pdf = dir.path().join("src.pdf");
    gdal.run("gdal_translate", &["-q", "-of", "PDF", ppm_path.to_str().unwrap(), pdf.to_str().unwrap()]).unwrap();
    assert!(gdal.info_json(&pdf).unwrap().pointer("/coordinateSystem/wkt").is_none_or(|v| v.as_str().unwrap_or("").is_empty()), "fixture PDF must be unregistered");
    let (base, _) = serve(std::fs::read(&pdf).unwrap());
    let dl = dir.path().join("dl");
    let mk = |bounds: Option<(Bounds, Datum)>| FetchJob { scan_id: 9, url: format!("{base}/X_9_geo.pdf"), dest: dl.join("9.tif"), geopdf: Some(GeoPdf { gdal: gdal.clone(), dpi: 72, bounds }) };

    // no bounds supplied: unregistered PDF fails (and leaves no raster behind)
    let rep = fetch_all_with_backoff(vec![mk(None)], &cfg(), Duration::from_millis(10));
    assert_eq!(rep.failed, 1, "{:?}", rep.outcomes);
    assert!(!dl.join("9.tif").exists());

    let rep = fetch_all_with_backoff(vec![mk(Some((bounds, Datum::Nad27)))], &cfg(), Duration::from_millis(10));
    assert_eq!((rep.ok, rep.failed), (1, 0), "{:?}", rep.outcomes);
    let info = gdal.info_json(&dl.join("9.tif")).unwrap();
    let gt: Vec<f64> = info["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let (psx, psy) = ((bounds.east - bounds.west) / (x1 - x0) as f64, (bounds.north - bounds.south) / (y1 - y0) as f64);
    // the neatline lines (centre x0 + 0.5 px) must sit on the bounds within 1 px
    let west_px = (bounds.west - gt[0]) / gt[1] - 0.5;
    let east_px = (bounds.east - gt[0]) / gt[1] - 0.5;
    let north_py = (bounds.north - gt[3]) / gt[5] - 0.5;
    let south_py = (bounds.south - gt[3]) / gt[5] - 0.5;
    for (got, want) in [(west_px, x0), (east_px, x1), (north_py, y0), (south_py, y1)] {
        assert!((got - want as f64).abs() < 1.0, "corner off by {} px", got - want as f64);
    }
    assert!((gt[1] - psx).abs() / psx < 0.005 && (gt[5] + psy).abs() / psy < 0.005, "pixel size {gt:?}");
    assert!(info["coordinateSystem"]["wkt"].as_str().unwrap().contains("NAD27"));
}

/// Network (13 MB): Mahukona 1957 (scan 349533, Hawaii, Old Hawaiian), whose catalog `geotiff_url` is
/// "Unregistered". Run with `cargo test -p histopo-fetch --test geopdf -- --ignored`.
#[test]
#[ignore = "network: downloads a 13 MB GeoPDF from prd-tnm.s3.amazonaws.com"]
fn network_mahukona_geopdf_is_registered_and_rasterised() {
    let gdal = Gdal::detect().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let job = FetchJob {
        scan_id: 349533,
        url: "https://prd-tnm.s3.amazonaws.com/StagedProducts/Maps/HistoricalTopo/PDF/HI/24000/HI_Mahukona_349533_1957_24000_geo.pdf".into(),
        dest: dir.path().join("349533.tif"),
        geopdf: Some(GeoPdf { gdal: gdal.clone(), dpi: 600, bounds: None }),
    };
    let cfg = FetchConfig { concurrency: 1, keep_downloads: true, retries: 2, timeout_secs: 300, max_pending: 4, pdf_dpi: 600 };
    let rep = fetch_all_with_backoff(vec![job], &cfg, Duration::from_millis(500));
    assert_eq!((rep.ok, rep.failed), (1, 0), "{:?}", rep.outcomes);
    assert_eq!(rep.outcomes[0].bytes, 13_235_265);
    let info = gdal.info_json(&dir.path().join("349533.tif")).unwrap();
    assert!(info["coordinateSystem"]["wkt"].as_str().unwrap().contains("Old Hawaiian"));
    let px = info["geoTransform"][1].as_f64().unwrap();
    assert!((px - 1.016).abs() < 0.01, "600 DPI at 1:24,000 is 1.016 m/px, got {px}");
}

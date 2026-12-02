//! `write_rgb_mask_overviews_geotiff` vs the old `gdal_translate -mask` + `gdaladdo -r average` path.
use histopo_core::raster::{read_band_u8, write_rgb_mask_overviews_geotiff};
use histopo_core::Gdal;
use std::ffi::OsString;
use std::path::Path;

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(Into::into).collect()
}

fn synth(w: usize, h: usize) -> Vec<u8> {
    let n = w * h;
    let mut bsq = vec![0u8; 4 * n];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            bsq[i] = (x * 255 / w) as u8;
            bsq[n + i] = (y * 255 / h) as u8;
            bsq[2 * n + i] = 20 + 200 * (((x / 7) + (y / 7)) % 2) as u8;
            let (dx, dy) = ((x as f64 - w as f64 / 2.0) / (0.43 * w as f64), (y as f64 - h as f64 / 2.0) / (0.4 * h as f64));
            let hole = (x % 53 < 5) && (y % 31 < 9);
            bsq[3 * n + i] = if dx * dx + dy * dy <= 1.0 && !hole { 255 } else { 0 };
        }
    }
    bsq
}

/// The previous implementation: ENVI BSQ -> gdal_translate -mask 4 -> gdaladdo.
fn old_patch(gdal: &Gdal, dir: &Path, w: usize, h: usize, bsq: &[u8], ext: [f64; 4]) -> std::path::PathBuf {
    let bin = dir.join("o.bin");
    std::fs::write(&bin, bsq).unwrap();
    std::fs::write(dir.join("o.hdr"), format!("ENVI\nsamples = {w}\nlines = {h}\nbands = 4\nheader offset = 0\nfile type = ENVI Standard\ndata type = 1\ninterleave = bsq\nbyte order = 0\n")).unwrap();
    let tif = dir.join("old.tif");
    let mut a = os(&["-q", "-of", "GTiff", "-co", "COMPRESS=ZSTD", "-b", "1", "-b", "2", "-b", "3", "-mask", "4", "-a_srs", "EPSG:3857", "-a_ullr"]);
    a.extend([ext[0].to_string(), ext[3].to_string(), ext[2].to_string(), ext[1].to_string()].map(OsString::from));
    a.extend([bin.as_os_str().to_owned(), tif.as_os_str().to_owned()]);
    gdal.run("gdal_translate", &a).unwrap();
    let mut a = os(&["-q", "-r", "average"]);
    a.push(tif.as_os_str().to_owned());
    a.extend(os(&["2", "4", "8", "16", "32"]));
    gdal.run("gdaladdo", &a).unwrap();
    tif
}

/// 4-band (RGB + mask) plain GTiff of one level (`ovr` = None -> full resolution).
fn dump(gdal: &Gdal, src: &Path, dst: &Path, ovr: Option<usize>) -> Vec<Vec<u8>> {
    let mut a = os(&["-q", "-of", "GTiff", "-b", "1", "-b", "2", "-b", "3", "-b", "mask"]);
    if let Some(o) = ovr {
        a.extend(os(&["-ovr", &o.to_string()]));
    }
    a.extend([src.as_os_str().to_owned(), dst.as_os_str().to_owned()]);
    gdal.run("gdal_translate", &a).unwrap();
    (1..=4).map(|b| read_band_u8(dst, b).unwrap().2).collect()
}

fn diff(a: &[u8], b: &[u8], valid: &[u8]) -> (f64, i32) {
    let (mut sum, mut mx, mut cnt) = (0f64, 0i32, 0usize);
    for i in 0..a.len() {
        if valid[i] != 0 {
            let d = (a[i] as i32 - b[i] as i32).abs();
            sum += d as f64;
            mx = mx.max(d);
            cnt += 1;
        }
    }
    (if cnt > 0 { sum / cnt as f64 } else { 0.0 }, mx)
}

#[test]
fn rgb_mask_overview_writer_matches_gdal() {
    let Ok(gdal) = Gdal::detect() else { return };
    for (w, h) in [(700usize, 500usize), (73, 301), (65, 11)] {
        let dir = tempfile::tempdir().unwrap();
        let bsq = synth(w, h);
        let ext = [-9_530_000.0, 4_330_000.0 - h as f64 * 2.39, -9_530_000.0 + w as f64 * 2.39, 4_330_000.0];
        let new = dir.path().join("new.tif");
        write_rgb_mask_overviews_geotiff(&new, w, h, &bsq, ext, &[2, 4, 8, 16, 32]).unwrap();
        let old = old_patch(&gdal, dir.path(), w, h, &bsq, ext);

        let info = gdal.info_json(&new).unwrap();
        let oinfo = gdal.info_json(&old).unwrap();
        assert_eq!(info["size"], oinfo["size"]);
        assert_eq!(info["bands"].as_array().unwrap().len(), 3);
        for b in info["bands"].as_array().unwrap() {
            assert_eq!(b["mask"]["flags"], serde_json::json!(["PER_DATASET"]));
            assert_eq!(b["overviews"].as_array().unwrap().len(), 5, "{w}x{h}");
            assert_eq!(b["mask"]["overviews"].as_array().unwrap().len(), 5, "{w}x{h}");
        }
        for (a, b) in info["bands"][0]["overviews"].as_array().unwrap().iter().zip(oinfo["bands"][0]["overviews"].as_array().unwrap()) {
            assert_eq!(a["size"], b["size"]);
        }
        for k in 0..2 {
            let g = (info["geoTransform"][k * 3].as_f64().unwrap(), oinfo["geoTransform"][k * 3].as_f64().unwrap());
            assert!((g.0 - g.1).abs() < 1e-6);
        }
        assert!((info["geoTransform"][1].as_f64().unwrap() - 2.39).abs() < 1e-9);
        assert!(info["coordinateSystem"]["wkt"].as_str().unwrap().contains("3857"));

        // full resolution: lossless
        let full = dump(&gdal, &new, &dir.path().join("f.tif"), None);
        for k in 0..3 {
            assert_eq!(&full[k][..], &bsq[k * w * h..(k + 1) * w * h], "band {k} {w}x{h}");
        }
        let want: Vec<u8> = bsq[3 * w * h..].iter().map(|&a| if a > 0 { 255 } else { 0 }).collect();
        assert_eq!(full[3], want, "mask {w}x{h}");

        for lvl in 0..5 {
            let a = dump(&gdal, &new, &dir.path().join("a.tif"), Some(lvl));
            let b = dump(&gdal, &old, &dir.path().join("b.tif"), Some(lvl));
            let mism = a[3].iter().zip(&b[3]).filter(|(x, y)| (**x != 0) != (**y != 0)).count();
            let valid: Vec<u8> = a[3].iter().zip(&b[3]).map(|(x, y)| x & y).collect();
            let rgb: Vec<(f64, i32)> = (0..3).map(|k| diff(&a[k], &b[k], &valid)).collect();
            eprintln!("{w}x{h} ovr{lvl} ({} px): mask mismatches {mism}, RGB mean/max diff {:?}", a[3].len(), rgb);
            assert_eq!(mism, 0);
            assert!(rgb.iter().all(|r| r.1 <= 1), "{rgb:?}");
        }
    }
}

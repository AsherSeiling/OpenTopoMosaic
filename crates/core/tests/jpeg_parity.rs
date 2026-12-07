//! Raw JPEG-in-TIFF decode parity with GDAL (libtiff + libjpeg-turbo). Target: max diff 0.

use histopo_core::raster::{read_band_u8, read_rgb_u8_interleaved, sample_rgb_full_grid_u8};
use histopo_core::Gdal;
use std::path::Path;

/// GDAL's decode as band-sequential bytes (ENVI is a raw BSQ dump), for a 3-band 8-bit raster.
fn gdal_bsq(gdal: &Gdal, src: &Path, dir: &Path) -> (usize, usize, Vec<u8>) {
    let out = dir.join("gdal.bin");
    gdal.run("gdal_translate", &["-q".as_ref(), "-of".as_ref(), "ENVI".as_ref(), "-co".as_ref(), "INTERLEAVE=BSQ".as_ref(), "-b".as_ref(), "1".as_ref(), "-b".as_ref(), "2".as_ref(), "-b".as_ref(), "3".as_ref(), src.as_os_str(), out.as_os_str()]).unwrap();
    let info = gdal.info_json(src).unwrap();
    let (w, h) = (info["size"][0].as_u64().unwrap() as usize, info["size"][1].as_u64().unwrap() as usize);
    (w, h, std::fs::read(&out).unwrap())
}

/// Returns (max abs diff, differing sample count) of the interleaved Rust decode vs GDAL.
fn compare(gdal: &Gdal, src: &Path, dir: &Path) -> (u8, usize) {
    let (gw, gh, bsq) = gdal_bsq(gdal, src, dir);
    let (w, h, rgb) = read_rgb_u8_interleaved(src).unwrap();
    assert_eq!((w, h), (gw, gh));
    assert_eq!(bsq.len(), 3 * w * h);
    let n = w * h;
    let (mut max, mut cnt) = (0u8, 0usize);
    for i in 0..n {
        for c in 0..3 {
            let d = rgb[i * 3 + c].abs_diff(bsq[c * n + i]);
            if d > 0 {
                cnt += 1;
                max = max.max(d);
            }
        }
    }
    // the single-band reader and the sampling grid must agree with the same decode
    let (_, _, b2) = read_band_u8(src, 2).unwrap();
    assert!((0..n).all(|i| b2[i] == rgb[i * 3 + 1]), "read_band_u8 differs from interleaved decode");
    let (sw, sh, grid) = sample_rgb_full_grid_u8(src, 400).unwrap();
    for dy in (0..sh).step_by(7) {
        for dx in (0..sw).step_by(7) {
            let sy = (((dy as f64 + 0.5) * h as f64 / sh as f64).floor() as usize).min(h - 1);
            let sx = (((dx as f64 + 0.5) * w as f64 / sw as f64).floor() as usize).min(w - 1);
            let p = grid[dy * sw + dx];
            let i = sy * w + sx;
            assert_eq!(p, [rgb[i * 3], rgb[i * 3 + 1], rgb[i * 3 + 2]], "grid sample differs at {dx},{dy}");
        }
    }
    (max, cnt)
}

#[test]
fn synthetic_jpeg_ycbcr_tiff_matches_gdal_exactly() {
    let Ok(gdal) = Gdal::detect() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (w, h) = (300usize, 200usize); // not tile multiples: exercises edge tiles
    let mut bsq = vec![0u8; 4 * w * h];
    let mut s = 12345u32;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (s >> 24) as u8 / 8;
            // paper background, dark thin lines, coloured blobs, noise: stresses chroma upsampling
            let line = x % 17 == 0 || y % 23 == 0;
            let blob = ((x as i32 - 150).pow(2) + (y as i32 - 100).pow(2)) < 2500;
            let (r, g, b): (u8, u8, u8) = if line { (35, 31, 32) } else if blob { (236, 245, 233) } else { (250, 248, 240) };
            bsq[i] = r.saturating_add(noise);
            bsq[w * h + i] = g.saturating_sub(noise);
            bsq[2 * w * h + i] = b;
            bsq[3 * w * h + i] = 255;
        }
    }
    let raw = dir.path().join("rgb.tif");
    histopo_core::raster::write_rgba_bsq_geotiff(&raw, w, h, &bsq, [-85.75, 36.125, -85.625, 36.25]).unwrap();
    for (name, tiled) in [("tiled.tif", "YES"), ("strip.tif", "NO")] {
        let jpg = dir.path().join(name);
        gdal.run(
            "gdal_translate",
            &["-q".as_ref(), "-b".as_ref(), "1".as_ref(), "-b".as_ref(), "2".as_ref(), "-b".as_ref(), "3".as_ref(), "-co".as_ref(), "COMPRESS=JPEG".as_ref(), "-co".as_ref(), "PHOTOMETRIC=YCBCR".as_ref(), "-co".as_ref(), "JPEG_QUALITY=90".as_ref(), "-co".as_ref(), format!("TILED={tiled}").as_ref(), raw.as_os_str(), jpg.as_os_str()],
        )
        .unwrap();
        let (max, cnt) = compare(&gdal, &jpg, dir.path());
        assert_eq!((max, cnt), (0, 0), "{name}: libjpeg-turbo decode must be bit-exact with GDAL");
    }
}

/// `HISTOPO_PARITY_DIR` (default the external work drive's raw cache), first `HISTOPO_PARITY_N` (4) scans.
#[test]
#[ignore = "needs real raw scans on the work drive"]
fn real_scans_match_gdal_exactly() {
    let gdal = Gdal::detect().unwrap();
    let dir = std::env::var("HISTOPO_PARITY_DIR").unwrap_or_else(|_| "/Volumes/Asher 2TB/histopo-work/cache/downloads".into());
    let n: usize = std::env::var("HISTOPO_PARITY_N").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "tif")).collect();
    files.sort();
    let step = (files.len() / n).max(1);
    let tmp = tempfile::tempdir().unwrap();
    for p in files.iter().step_by(step).take(n) {
        let (max, cnt) = compare(&gdal, p, tmp.path());
        println!("{}: max diff {max}, differing samples {cnt}", p.display());
        assert_eq!((max, cnt), (0, 0), "{} not bit-exact", p.display());
    }
}

/// Decode speed: pure-Rust `tiff` chunk decode (the previous path) vs libjpeg-turbo, one real scan.
#[test]
#[ignore = "benchmark on a real scan; run with --release --nocapture"]
fn bench_decode_vs_tiff_crate() {
    use rayon::prelude::*;
    use std::io::BufReader;
    use tiff::decoder::{Decoder, DecodingResult};
    let dir = std::env::var("HISTOPO_PARITY_DIR").unwrap_or_else(|_| "/Volumes/Asher 2TB/histopo-work/cache/downloads".into());
    let p = Path::new(&dir).join(std::env::var("HISTOPO_BENCH_SCAN").unwrap_or_else(|_| "100206.tif".into()));
    let old = |parallel: bool| {
        let mut d = Decoder::new(BufReader::new(std::fs::File::open(&p).unwrap())).unwrap();
        let (w, h) = d.dimensions().unwrap();
        let (cw, ch) = d.chunk_dimensions();
        let n = (w.div_ceil(cw) * h.div_ceil(ch)) as usize;
        drop(d);
        let work = |i: usize| {
            let mut d = Decoder::new(BufReader::new(std::fs::File::open(&p).unwrap())).unwrap();
            let DecodingResult::U8(v) = d.read_chunk(i as u32).unwrap() else { panic!() };
            v.len()
        };
        let t = std::time::Instant::now();
        let tot: usize = if parallel { (0..n).into_par_iter().map(work).sum() } else { (0..n).map(work).sum() };
        std::hint::black_box(tot);
        t.elapsed().as_secs_f64()
    };
    let new_par = || {
        let t = std::time::Instant::now();
        std::hint::black_box(read_rgb_u8_interleaved(&p).unwrap());
        t.elapsed().as_secs_f64()
    };
    let new_single = || {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        pool.install(new_par)
    };
    for _ in 0..1 {
        println!("{}: tiff crate (decode only, no colour conv) single {:.2}s / parallel {:.2}s; libjpeg-turbo (incl. RGB conv + assemble) single {:.2}s / parallel {:.2}s", p.display(), old(false), old(true), new_single(), new_par());
    }
}

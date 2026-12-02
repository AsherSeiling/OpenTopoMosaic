//! Rust COG writer vs `gdal_translate -of COG` on a synthetic multi-sheet layer.
use histopo_core::geom::zoom_res;
use histopo_core::Gdal;
use histopo_mosaic::cogwrite::{tiles_sidecar_path, write_cog, CogSource, SourceKind, WriteParams};
use std::path::{Path, PathBuf};
use std::time::Instant;

const H: f64 = 20037508.342789244;

fn gdal() -> Option<Gdal> {
    Gdal::detect().ok()
}

struct Layer {
    sources: Vec<CogSource>,
    paths: Vec<PathBuf>,
}

fn sheet_pixels(k: usize, w: usize, h: usize) -> Vec<u8> {
    let n = w * h;
    let mut bsq = vec![0u8; 4 * n];
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = ((x as f64 - cx) / (cx * 0.97), (y as f64 - cy) / (cy * 0.97));
            let inside = dx * dx + dy * dy <= 1.0 && !(x > w * 3 / 5 && x < w * 3 / 5 + 40 && y < h / 3);
            if !inside {
                continue;
            }
            let i = y * w + x;
            let line = x % 53 == 0 || y % 61 == 0 || (x + y) % 97 == 0;
            let base = [(x * 255 / w) as u8, (y * 255 / h) as u8, (40 + 40 * k) as u8];
            let c = if line { [35, 31, 32] } else if (x / 9 + y / 9) % 7 == 0 { [236, 245, 233] } else { base };
            bsq[i] = c[0];
            bsq[n + i] = c[1];
            bsq[2 * n + i] = c[2];
            bsq[3 * n + i] = 255;
        }
    }
    bsq
}

/// ~6 overlapping sheets (side `s` px) + one small seam patch at zoom `z`.
fn make_layer(dir: &Path, z: u8, s: usize) -> Layer {
    let res = zoom_res(z);
    let (gx0, gy0) = (1000 * 256 + 37, 1500 * 256 + 91);
    let offs = [(0usize, 0usize), (s * 9 / 10, 0), (0, s * 85 / 100), (s * 9 / 10, s * 85 / 100), (s * 18 / 10, s / 20), (s * 17 / 10, s * 9 / 10)];
    let mut sources = Vec::new();
    let mut paths = Vec::new();
    let add = |name: &str, gx: i64, gy: i64, w: usize, h: usize, bsq: Vec<u8>, sources: &mut Vec<CogSource>| {
        let p = dir.join(name);
        let ext = [gx as f64 * res - H, H - (gy + h as i64) as f64 * res, (gx + w as i64) as f64 * res - H, H - gy as f64 * res];
        histopo_core::raster::write_rgba_bsq_tiled_zstd_geotiff(&p, w, h, &bsq, ext).unwrap();
        sources.push(CogSource::new(p.clone(), name.into(), SourceKind::RgbaTiff, ext, w, h, z).unwrap());
        p
    };
    for (k, (ox, oy)) in offs.iter().enumerate() {
        let (w, h) = (s + k * 13, s - k * 7);
        let p = add(&format!("sheet{k}.tif"), gx0 + *ox as i64, gy0 + *oy as i64, w, h, sheet_pixels(k, w, h), &mut sources);
        paths.push(p);
    }
    let (pw, ph) = (60, 40);
    let mut bsq = vec![0u8; 4 * pw * ph];
    for i in 0..pw * ph {
        bsq[i] = 200;
        bsq[pw * ph + i] = 30;
        bsq[2 * pw * ph + i] = 120;
        bsq[3 * pw * ph + i] = 255;
    }
    let p = add("patch0.tif", gx0 + (s * 9 / 10) as i64 - 30, gy0 + 100, pw, ph, bsq, &mut sources);
    paths.push(p);
    Layer { sources, paths }
}

fn gdal_cog(g: &Gdal, dir: &Path, l: &Layer, z: u8, q: u8) -> (PathBuf, PathBuf, f64) {
    let list = dir.join("list.txt");
    std::fs::write(&list, l.paths.iter().map(|p| format!("{}\n", p.display())).collect::<String>()).unwrap();
    let vrt = dir.join("l.vrt");
    let r = format!("{}", zoom_res(z));
    g.run("gdalbuildvrt", &["-q".as_ref(), "-overwrite".as_ref(), "-input_file_list".as_ref(), list.as_os_str(), "-tr".as_ref(), r.as_ref(), r.as_ref(), "-tap".as_ref(), "-r".as_ref(), "nearest".as_ref(), vrt.as_os_str()] as &[&std::ffi::OsStr]).unwrap();
    let cog = dir.join("gdal.tif");
    let t = Instant::now();
    g.run(
        "gdal_translate",
        &["-q", "-of", "COG", "-co", "TILING_SCHEME=GoogleMapsCompatible", "-co", &format!("ZOOM_LEVEL={z}"), "-co", "COMPRESS=JPEG", "-co", &format!("QUALITY={q}"), "-co", "RESAMPLING=NEAREST", "-co", "OVERVIEW_RESAMPLING=AVERAGE", "-co", "NUM_THREADS=ALL_CPUS", "-co", "BIGTIFF=IF_SAFER", vrt.to_str().unwrap(), cog.to_str().unwrap()],
    )
    .unwrap();
    (vrt, cog, t.elapsed().as_secs_f64())
}

/// (w, h, planes R,G,B,mask) of `src` (optionally overview `ovr`), via GDAL.
fn read4(g: &Gdal, dir: &Path, src: &Path, ovr: Option<u32>, name: &str) -> (usize, usize, Vec<u8>, Vec<u8>) {
    let out = dir.join(format!("{name}.bin"));
    let mut a: Vec<String> = vec!["-q".into(), "-of".into(), "ENVI".into(), "-co".into(), "INTERLEAVE=BSQ".into()];
    if let Some(o) = ovr {
        a.extend(["-ovr".into(), o.to_string()]);
    }
    a.extend(["-b", "1", "-b", "2", "-b", "3", "-b", "mask"].map(String::from));
    a.push(src.display().to_string());
    a.push(out.display().to_string());
    g.run("gdal_translate", &a).unwrap();
    let raw = std::fs::read(&out).unwrap();
    let hdr = std::fs::read_to_string(dir.join(format!("{name}.hdr"))).unwrap();
    let get = |k: &str| -> usize { hdr.lines().find(|l| l.starts_with(k)).unwrap().split('=').nth(1).unwrap().trim().parse().unwrap() };
    let (w, h) = (get("samples"), get("lines"));
    let n = w * h;
    assert_eq!(raw.len(), 4 * n);
    (w, h, raw[..3 * n].to_vec(), raw[3 * n..].to_vec())
}

fn psnr(a: &[u8], b: &[u8], mask: &[u8], n: usize) -> (f64, f64, u8) {
    let (mut se, mut sa, mut mx, mut cnt) = (0f64, 0f64, 0u8, 0f64);
    for i in 0..n {
        if mask[i] == 0 {
            continue;
        }
        for c in 0..3 {
            let d = (a[c * n + i] as i32 - b[c * n + i] as i32).unsigned_abs();
            se += (d * d) as f64;
            sa += d as f64;
            mx = mx.max(d as u8);
            cnt += 1.0;
        }
    }
    let mse = se / cnt.max(1.0);
    (if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }, sa / cnt.max(1.0), mx)
}

fn params(z: u8, inc: bool) -> WriteParams<'static> {
    WriteParams { zoom: z, quality: 85, salt: "test", incremental: inc }
}

#[test]
fn rust_cog_matches_gdal() {
    let Some(g) = gdal() else { return };
    let dir = tempfile::tempdir().unwrap();
    let z = 15;
    let l = make_layer(dir.path(), z, 1500);
    let (vrt, gcog, _) = gdal_cog(&g, dir.path(), &l, z, 85);
    let rcog = dir.path().join("rust.tif");
    let st = write_cog(&l.sources, &params(z, false), &rcog).unwrap();
    eprintln!("stats {st:?}");
    if let Ok(d) = std::env::var("COG_KEEP") {
        std::fs::copy(&rcog, format!("{d}/rust.tif")).unwrap();
        std::fs::copy(&gcog, format!("{d}/gdal.tif")).unwrap();
    }

    // structure
    let gi = g.info_json(&gcog).unwrap();
    let ri = g.info_json(&rcog).unwrap();
    assert_eq!(gi["size"], ri["size"]);
    for (a, b) in gi["geoTransform"].as_array().unwrap().iter().zip(ri["geoTransform"].as_array().unwrap()) {
        assert!((a.as_f64().unwrap() - b.as_f64().unwrap()).abs() < 1e-6, "{a} vs {b}");
    }
    assert_eq!(gi["bands"].as_array().unwrap().len(), ri["bands"].as_array().unwrap().len());
    for (gb, rb) in gi["bands"].as_array().unwrap().iter().zip(ri["bands"].as_array().unwrap()) {
        assert_eq!(gb["overviews"].as_array().map(|o| o.iter().map(|x| x["size"].clone()).collect::<Vec<_>>()), rb["overviews"].as_array().map(|o| o.iter().map(|x| x["size"].clone()).collect::<Vec<_>>()));
        assert_eq!(gb["mask"]["flags"], rb["mask"]["flags"]);
        assert_eq!(gb["colorInterpretation"], rb["colorInterpretation"]);
    }

    // full-res parity vs the lossless composite
    let (w, h, ref_rgb, ref_mask) = read4(&g, dir.path(), &vrt, None, "ref");
    let _ = (w, h);
    // reference VRT is smaller than the COG: place it by origin offset
    let (cw, ch, g_rgb, g_mask) = read4(&g, dir.path(), &gcog, None, "g0");
    let (rw, rh, r_rgb, r_mask) = read4(&g, dir.path(), &rcog, None, "r0");
    assert_eq!((cw, ch), (rw, rh));
    assert_eq!(g_mask, r_mask, "full-res mask differs");
    let n = cw * ch;
    // reference embedded into COG canvas
    let vg: Vec<f64> = vrt_gt(&g, &vrt);
    let cg: Vec<f64> = gi["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let (ox, oy) = (((vg[0] - cg[0]) / cg[1]).round() as usize, ((vg[3] - cg[3]) / cg[5]).round() as usize);
    let vw = ref_mask.len() / (ref_rgb.len() / 3 / (ref_mask.len() / (ref_rgb.len() / 3)).max(1)).max(1);
    let _ = vw;
    let vsz = g.info_json(&vrt).unwrap()["size"].clone();
    let (vw, vh) = (vsz[0].as_u64().unwrap() as usize, vsz[1].as_u64().unwrap() as usize);
    let (mut canvas, mut cmask) = (vec![0u8; 3 * n], vec![0u8; n]);
    for y in 0..vh {
        for x in 0..vw {
            let (s, d) = (y * vw + x, (y + oy) * cw + x + ox);
            cmask[d] = ref_mask[s];
            for c in 0..3 {
                canvas[c * n + d] = ref_rgb[c * vw * vh + s];
            }
        }
    }
    assert_eq!(cmask, r_mask, "rust mask differs from lossless composite");
    let (gp, gm, gx) = psnr(&g_rgb, &canvas, &cmask, n);
    let (rp, rm, rx) = psnr(&r_rgb, &canvas, &cmask, n);
    let (rgp, rgm, rgx) = psnr(&r_rgb, &g_rgb, &cmask, n);
    let (gs, rs) = (std::fs::metadata(&gcog).unwrap().len(), std::fs::metadata(&rcog).unwrap().len());
    eprintln!("PARITY full-res: gdal-vs-src PSNR {gp:.2} mean {gm:.3} max {gx}; rust-vs-src PSNR {rp:.2} mean {rm:.3} max {rx}; rust-vs-gdal PSNR {rgp:.2} mean {rgm:.3} max {rgx}");
    eprintln!("PARITY size: gdal {gs} rust {rs} ratio {:.3}", rs as f64 / gs as f64);
    assert!(rp > gp - 0.3, "rust PSNR {rp} vs gdal {gp}");
    assert!((rs as f64 / gs as f64 - 1.0).abs() < 0.10, "size ratio");

    // overview 1
    let (_, _, g1, gm1) = read4(&g, dir.path(), &gcog, Some(0), "g1");
    let (_, _, r1, rm1) = read4(&g, dir.path(), &rcog, Some(0), "r1");
    let mism = gm1.iter().zip(&rm1).filter(|(a, b)| a != b).count();
    let (p1, m1, x1) = psnr(&r1, &g1, &gm1, gm1.len());
    eprintln!("PARITY ovr1: mask mismatches {mism}/{}; rust-vs-gdal PSNR {p1:.2} mean {m1:.3} max {x1}", gm1.len());
    assert_eq!(mism, 0);

    // validator
    let py = ["/opt/homebrew/lib/python3.13", "/opt/homebrew/lib/python3.12", "/opt/homebrew/lib/python3.14", "/opt/homebrew/lib/python3.15"].iter().map(|d| format!("{d}/site-packages/osgeo_utils/samples/validate_cloud_optimized_geotiff.py")).find(|p| Path::new(p).exists());
    if let Some(py) = py {
        for (name, f) in [("gdal", &gcog), ("rust", &rcog)] {
            let o = std::process::Command::new("python3").arg(&py).arg(f).output().unwrap();
            let t = String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
            eprintln!("VALIDATOR {name}: {}", t.trim());
            if name == "rust" {
                assert!(o.status.success(), "validator: {t}");
            }
        }
    }

    // GDAL-free readers
    let win = histopo_mosaic::cog::read_rgba_window(&rcog, 100, 100, 700, 500).unwrap();
    assert_eq!(win.len(), 4 * 700 * 500);
    assert!(win[3 * 700 * 500..].contains(&255));
    let pm = dir.path().join("o.pmtiles");
    let s = histopo_mosaic::pmtiles::export_raster(&g, &rcog, &pm, histopo_mosaic::pmtiles::TileFormat::Pmtiles, "t", 85).unwrap();
    eprintln!("pmtiles {s:?}");
    assert!(pm.exists());
}

fn vrt_gt(g: &Gdal, vrt: &Path) -> Vec<f64> {
    g.info_json(vrt).unwrap()["geoTransform"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect()
}

fn read_tiles(cog: &Path) -> Vec<Vec<u8>> {
    // raw bytes of every tile via the sidecar-independent IFD parse is private; compare whole files instead
    vec![std::fs::read(cog).unwrap()]
}

#[test]
fn incremental_rebuild_reuses_clean_tiles_and_matches_scratch() {
    let dir = tempfile::tempdir().unwrap();
    let z = 15;
    let mut l = make_layer(dir.path(), z, 1500);
    let out = dir.path().join("inc.tif");
    let s0 = write_cog(&l.sources, &params(z, true), &out).unwrap();
    assert_eq!(s0.tiles_reused, 0);
    // unchanged rebuild reuses everything
    let s1 = write_cog(&l.sources, &params(z, true), &out).unwrap();
    assert_eq!(s1.tiles_reused, s1.tiles_total);
    // change sheet 4 (right edge): new pixels + new id
    let k = 4;
    let (w, h) = (l.sources[k].w, l.sources[k].h);
    let res = zoom_res(z);
    let (gx, gy) = (l.sources[k].gx, l.sources[k].gy);
    let ext = [gx as f64 * res - H, H - (gy + h as i64) as f64 * res, (gx + w as i64) as f64 * res - H, H - gy as f64 * res];
    let mut bsq = sheet_pixels(9, w, h);
    bsq[0] = 1;
    histopo_core::raster::write_rgba_bsq_tiled_zstd_geotiff(&l.sources[k].path, w, h, &bsq, ext).unwrap();
    l.sources[k].id = "changed".into();
    let s2 = write_cog(&l.sources, &params(z, true), &out).unwrap();
    eprintln!("INCREMENTAL total {} reused {} (full-res {} / {})", s2.tiles_total, s2.tiles_reused, s2.full_tiles_reused, s2.full_tiles_total);
    assert!(s2.tiles_reused > 0 && s2.tiles_reused < s2.tiles_total);
    let scratch = dir.path().join("scratch.tif");
    let s3 = write_cog(&l.sources, &params(z, false), &scratch).unwrap();
    assert_eq!(s3.tiles_reused, 0);
    assert_eq!(read_tiles(&out), read_tiles(&scratch), "incremental output differs from scratch build");
    assert_eq!(std::fs::read(tiles_sidecar_path(&out)).unwrap(), std::fs::read(tiles_sidecar_path(&scratch)).unwrap());
}

#[test]
#[ignore]
fn bench_8k() {
    let Some(g) = gdal() else { return };
    let dir = tempfile::tempdir().unwrap();
    let z = 16;
    let l = make_layer(dir.path(), z, 4300);
    let (_, gcog, gs) = gdal_cog(&g, dir.path(), &l, z, 85);
    let rcog = dir.path().join("rust.tif");
    let t = Instant::now();
    let st = write_cog(&l.sources, &params(z, false), &rcog).unwrap();
    let rs = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let st2 = write_cog(&l.sources, &params(z, true), &rcog).unwrap();
    eprintln!("BENCH {}x{} gdal {gs:.2}s rust {rs:.2}s rust-noop-incremental {:.2}s ({}/{} reused); sizes gdal {} rust {}", st.width, st.height, t.elapsed().as_secs_f64(), st2.tiles_reused, st2.tiles_total, std::fs::metadata(&gcog).unwrap().len(), st.bytes);
}

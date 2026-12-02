#![allow(clippy::manual_checked_ops)]
//! External overviews of a combined VRT: Rust `.ovr` writer vs `gdaladdo`.
//! `OVR_KEEP=<dir>` keeps the generated files.
use histopo_core::geom::zoom_res;
use histopo_core::Gdal;
use histopo_mosaic::cogwrite::{write_cog, CogSource, SourceKind, WriteParams};
use std::path::{Path, PathBuf};

const H: f64 = 20037508.342789244;
const Z: u8 = 14;

fn ext_of(gx: i64, gy: i64, w: usize, h: usize) -> [f64; 4] {
    let res = zoom_res(Z);
    [gx as f64 * res - H, H - (gy + h as i64) as f64 * res, (gx + w as i64) as f64 * res - H, H - gy as f64 * res]
}

/// Sheet-like pixels: ellipse footprint, contour lines, green tint patches, a smooth gradient.
fn pixels(k: usize, w: usize, h: usize) -> Vec<u8> {
    let n = w * h;
    let mut bsq = vec![0u8; 4 * n];
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = ((x as f64 - cx) / (cx * 0.985), (y as f64 - cy) / (cy * 0.985));
            if dx * dx + dy * dy > 1.0 || (x > w * 3 / 5 && x < w * 3 / 5 + 30 && y < h / 3) {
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

pub struct Case {
    pub vrt: PathBuf,
    pub inputs: Vec<PathBuf>,
    pub patch: (i64, i64, usize, usize),
}

/// `nx` x `ny` block COGs of `bw` x `bh` px (tile multiples, block grid origin (gx0, gy0)), one
/// cross-block patch straddling the first inner corner, and the combined `-addalpha` VRT.
pub fn make_case(gdal: &Gdal, dir: &Path, nx: usize, ny: usize, bw: usize, bh: usize, skip: &[(usize, usize)]) -> Case {
    let (gx0, gy0) = (3000i64 * 256, 5000i64 * 256);
    let mut cogs = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            if skip.contains(&(i, j)) {
                continue;
            }
            let (gx, gy) = (gx0 + (i * bw) as i64, gy0 + (j * bh) as i64);
            let t = dir.join(format!("b{i}_{j}.tif"));
            let e = ext_of(gx, gy, bw, bh);
            histopo_core::raster::write_rgba_bsq_tiled_zstd_geotiff(&t, bw, bh, &pixels(i + 3 * j, bw, bh), e).unwrap();
            let src = CogSource::new(t, format!("b{i}_{j}"), SourceKind::RgbaTiff, e, bw, bh, Z).unwrap();
            let cog = dir.join(format!("cog{i}_{j}.tif"));
            write_cog(&[src], &WriteParams { zoom: Z, quality: 85, salt: "t", incremental: false }, &cog).unwrap();
            cogs.push(cog);
        }
    }
    let mut inputs = cogs.clone();
    let patch = (gx0 + bw as i64 - 77, gy0 + bh as i64 - 53, 300usize, 131usize);
    {
        let (pw, ph) = (patch.2, patch.3);
        let n = pw * ph;
        let mut bsq = vec![0u8; 4 * n];
        for y in 0..ph {
            for x in 0..pw {
                let i = y * pw + x;
                if (x as i64 - 150).pow(2) + ((y as i64 - 65) * 2).pow(2) < 140 * 140 {
                    bsq[i] = 210;
                    bsq[n + i] = (x * 255 / pw) as u8;
                    bsq[2 * n + i] = 60;
                    bsq[3 * n + i] = 255;
                }
            }
        }
        let p = dir.join("seam_a_b.m.tif");
        histopo_core::raster::write_rgb_mask_overviews_geotiff(&p, pw, ph, &bsq, ext_of(patch.0, patch.1, pw, ph), &[2, 4, 8, 16, 32]).unwrap();
        inputs.push(p);
    }
    let list = dir.join("list.txt");
    std::fs::write(&list, inputs.iter().map(|p| format!("{}\n", p.display())).collect::<String>()).unwrap();
    let vrt = dir.join("combined.vrt");
    gdal.run("gdalbuildvrt", &["-q".as_ref(), "-overwrite".as_ref(), "-addalpha".as_ref(), "-input_file_list".as_ref(), list.as_os_str(), vrt.as_os_str()] as &[&std::ffi::OsStr]).unwrap();
    Case { vrt, inputs, patch }
}

fn keep_dir() -> (Option<tempfile::TempDir>, PathBuf) {
    if let Some(d) = std::env::var_os("OVR_KEEP") {
        let d = PathBuf::from(d);
        std::fs::create_dir_all(&d).unwrap();
        (None, d)
    } else {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().to_path_buf();
        (Some(t), p)
    }
}

/// BSQ RGBA of level `k` (0 = full resolution) of `vrt`, decoded by GDAL (`-ovr k-1`).
fn read_level(gdal: &Gdal, vrt: &Path, k: usize, w: usize, h: usize, tmp: &Path) -> Vec<u8> {
    let bin = tmp.join(format!("lvl{k}.bin"));
    let mut a: Vec<std::ffi::OsString> = ["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ"].iter().map(Into::into).collect();
    if k > 0 {
        a.extend(["-ovr".into(), (k - 1).to_string().into()]);
    }
    a.extend([vrt.as_os_str().to_owned(), bin.as_os_str().to_owned()]);
    gdal.run("gdal_translate", &a).unwrap();
    let v = std::fs::read(&bin).unwrap();
    assert_eq!(v.len(), 4 * w * h, "level {k} size");
    v
}

fn dims(w: usize, h: usize, k: usize) -> (usize, usize) {
    let (mut w, mut h) = (w, h);
    for _ in 0..k {
        w = w.div_ceil(2);
        h = h.div_ceil(2);
    }
    (w, h)
}

/// Ideal cascade (opaque mean, alpha = any opaque) of BSQ RGBA.
fn ideal_down(src: &[u8], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let (dw, dh) = (w.div_ceil(2), h.div_ceil(2));
    let (n, dn) = (w * h, dw * dh);
    let mut out = vec![0u8; 4 * dn];
    for y in 0..dh {
        for x in 0..dw {
            let (mut sum, mut cnt) = ([0u32; 3], 0u32);
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let (sx, sy) = (2 * x + dx, 2 * y + dy);
                if sx < w && sy < h && src[3 * n + sy * w + sx] != 0 {
                    cnt += 1;
                    for k in 0..3 {
                        sum[k] += src[k * n + sy * w + sx] as u32;
                    }
                }
            }
            if cnt > 0 {
                for k in 0..3 {
                    out[k * dn + y * dw + x] = ((sum[k] + cnt / 2) / cnt) as u8;
                }
                out[3 * dn + y * dw + x] = 255;
            }
        }
    }
    (dw, dh, out)
}

struct Diff {
    mean: f64,
    max: i32,
    psnr: f64,
    alpha_mismatch: usize,
    n: usize,
}

/// RGB error over pixels opaque (alpha > 127) in both; alpha mismatches = disagreement of alpha > 127.
fn diff(a: &[u8], b: &[u8], mask: Option<&dyn Fn(usize) -> bool>) -> Diff {
    let n = a.len() / 4;
    let (mut sum, mut sq, mut max, mut cnt, mut am) = (0f64, 0f64, 0i32, 0usize, 0usize);
    for i in 0..n {
        if mask.is_some_and(|m| !m(i)) {
            continue;
        }
        let (oa, ob) = (a[3 * n + i] > 127, b[3 * n + i] > 127);
        am += (oa != ob) as usize;
        if oa && ob {
            for k in 0..3 {
                let d = (a[k * n + i] as i32 - b[k * n + i] as i32).abs();
                sum += d as f64;
                sq += (d * d) as f64;
                max = max.max(d);
            }
            cnt += 3;
        }
    }
    let mse = sq / cnt.max(1) as f64;
    Diff { mean: sum / cnt.max(1) as f64, max, psnr: if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }, alpha_mismatch: am, n }
}

fn vrt_copy(gdal: &Gdal, dir: &Path, c: &Case, name: &str) -> PathBuf {
    let list = dir.join(format!("{name}.txt"));
    std::fs::write(&list, c.inputs.iter().map(|p| format!("{}\n", p.display())).collect::<String>()).unwrap();
    let vrt = dir.join(format!("{name}.vrt"));
    gdal.run("gdalbuildvrt", &["-q".as_ref(), "-overwrite".as_ref(), "-addalpha".as_ref(), "-input_file_list".as_ref(), list.as_os_str(), vrt.as_os_str()] as &[&std::ffi::OsStr]).unwrap();
    vrt
}

fn size_of(gdal: &Gdal, vrt: &Path) -> (usize, usize) {
    let i = gdal.info_json(vrt).unwrap();
    (i["size"][0].as_u64().unwrap() as usize, i["size"][1].as_u64().unwrap() as usize)
}

#[test]
fn rust_ovr_matches_gdaladdo() {
    let Ok(gdal) = Gdal::detect() else { return };
    let (_t, dir) = keep_dir();
    let c = make_case(&gdal, &dir, 2, 2, 1536, 1024, &[]);
    let vg = vrt_copy(&gdal, &dir, &c, "g");
    let vr = vrt_copy(&gdal, &dir, &c, "r");
    let (w, h) = size_of(&gdal, &vg);
    let levels = histopo_mosaic::combine::overview_levels(w as i64, h as i64);
    histopo_mosaic::combine::gdaladdo_overviews(&gdal, &vg, 85, &levels).unwrap();
    let ovr = PathBuf::from(format!("{}.ovr", vr.display()));
    let st = histopo_mosaic::ovrwrite::write_ovr(&vr, &c.inputs, 85, levels.len(), &ovr).unwrap();
    eprintln!("rust ovr: {st:?}, {} bytes vs gdal {}", st.bytes, std::fs::metadata(format!("{}.ovr", vg.display())).unwrap().len());

    // structure: overview sizes of every band (incl. alpha and the per-dataset mask)
    let (ig, ir) = (gdal.info_json(&vg).unwrap(), gdal.info_json(&vr).unwrap());
    let (bg, br) = (ig["bands"].as_array().unwrap(), ir["bands"].as_array().unwrap());
    assert_eq!(bg.len(), 4);
    assert_eq!(br.len(), 4);
    for b in 0..4 {
        assert_eq!(bg[b]["overviews"], br[b]["overviews"], "band {} overview list", b + 1);
        assert_eq!(bg[b]["colorInterpretation"], br[b]["colorInterpretation"]);
    }
    assert_eq!(bg[0]["mask"], br[0]["mask"]);
    assert_eq!(br[3]["overviews"].as_array().unwrap().len(), levels.len());

    // full resolution reference + per level parity
    let mut ideal = read_level(&gdal, &vg, 0, w, h, &dir);
    let (mut iw, mut ih) = (w, h);
    for k in 1..=levels.len() {
        let (lw, lh) = dims(w, h, k);
        let (nw, nh, nx) = ideal_down(&ideal, iw, ih);
        assert_eq!((nw, nh), (lw, lh));
        ideal = nx;
        (iw, ih) = (nw, nh);
        let g = read_level(&gdal, &vg, k, lw, lh, &dir);
        let r = read_level(&gdal, &vr, k, lw, lh, &dir);
        let (rg, ri, gi) = (diff(&r, &g, None), diff(&r, &ideal, None), diff(&g, &ideal, None));
        let n = lw * lh;
        let ralpha_binary = r[3 * n..].iter().filter(|&&a| a > 2 && a < 253).count();
        let ralpha_dev = r[3 * n..].iter().map(|&a| a.min(255 - a)).max().unwrap();
        let galpha_binary = g[3 * n..].iter().filter(|&&a| a != 0 && a != 255).count();
        eprintln!(
            "L{k} {lw}x{lh}: rust-vs-gdal mean {:.3} max {} psnr {:.2} alphaMismatch {} | rust-vs-ideal mean {:.3} psnr {:.2} alphaMis {} | gdal-vs-ideal mean {:.3} psnr {:.2} alphaMis {} | non-binary alpha(>2 off) rust {} (max off {ralpha_dev}) gdal {}",
            rg.mean, rg.max, rg.psnr, rg.alpha_mismatch, ri.mean, ri.psnr, ri.alpha_mismatch, gi.mean, gi.psnr, gi.alpha_mismatch, ralpha_binary, galpha_binary
        );
        // GDAL cascades its 4-band alpha from the lossy JPEG level below and erodes fringe pixels
        // (rust keeps every pixel touched by an opaque source pixel, the rule of the COG overviews):
        // level 1 is directly comparable, deeper levels are judged against the ideal cascade.
        let gdal_only_opaque = (0..n).filter(|&i| g[3 * n + i] > 127 && r[3 * n + i] <= 127).count();
        assert_eq!(gdal_only_opaque, 0, "level {k}: pixels opaque in gdaladdo but transparent in rust");
        if k == 1 {
            assert!(rg.mean < 1.0 && rg.alpha_mismatch == 0, "level 1 rust vs gdal mean {} alpha {}", rg.mean, rg.alpha_mismatch);
        } else {
            assert!(rg.mean < 5.0, "level {k} rust vs gdal mean {}", rg.mean);
        }
        assert!(ri.alpha_mismatch == 0 && ralpha_binary == 0, "alpha differs from the ideal alpha");
        assert!(ri.mean <= gi.mean + 0.05, "rust not at least as close to the ideal as gdal");
        let _ = rg.n;

        if k == 1 {
            // the cross-block patch must show in level 1: compare the patch footprint with the ideal
            let (px, py, pw, ph) = c.patch;
            let (gx0, gy0) = (3000i64 * 256, 5000i64 * 256);
            let (x0, y0) = (((px - gx0) / 2) as usize, ((py - gy0) / 2) as usize);
            let (x1, y1) = (x0 + pw / 2 - 1, y0 + ph / 2 - 1);
            let in_patch = |i: usize| {
                let (x, y) = (i % lw, i / lw);
                x >= x0 + 8 && x <= x1 - 8 && y >= y0 + 8 && y <= y1 - 8
            };
            let pr = diff(&r, &ideal, Some(&in_patch));
            eprintln!("  patch area L1 rust-vs-ideal: mean {:.3} max {} alphaMis {}", pr.mean, pr.max, pr.alpha_mismatch);
            assert!(pr.mean < 2.5 && pr.alpha_mismatch == 0);
            // and it is not just the block content: patch pixels have R = 210 in the interior
            let nn = lw * lh;
            let (cx, cy) = (x0 + pw / 4, y0 + ph / 4);
            let v = r[cy * lw + cx];
            eprintln!("  patch centre-ish R = {v} (patch colour 210)");
            assert!((v as i32 - 210).abs() < 8);
            let _ = nn;
        }
    }
}

#[test]
fn sparse_tiles_and_bigtiff_ovr_are_readable() {
    let Ok(gdal) = Gdal::detect() else { return };
    let (_t, dir) = keep_dir();
    // one block missing -> a hole of fully transparent (sparse) tiles; BigTIFF layout forced
    let c = make_case(&gdal, &dir, 2, 2, 1536, 1024, &[(1, 1)]);
    let vg = vrt_copy(&gdal, &dir, &c, "g");
    let vr = vrt_copy(&gdal, &dir, &c, "r");
    let (w, h) = size_of(&gdal, &vg);
    let levels = histopo_mosaic::combine::overview_levels(w as i64, h as i64);
    let ovr = PathBuf::from(format!("{}.ovr", vr.display()));
    let st = histopo_mosaic::ovrwrite::write_ovr_with(&vr, &c.inputs, 85, levels.len(), &ovr, true).unwrap();
    eprintln!("{st:?}");
    assert!(st.bigtiff && st.tiles_sparse > 0);
    let ir = gdal.info_json(&vr).unwrap();
    assert_eq!(ir["bands"][3]["overviews"].as_array().unwrap().len(), levels.len());
    let mut ideal = read_level(&gdal, &vg, 0, w, h, &dir);
    let (mut iw, mut ih) = (w, h);
    for k in 1..=levels.len() {
        let (lw, lh) = dims(w, h, k);
        let (nw, nh, nx) = ideal_down(&ideal, iw, ih);
        ideal = nx;
        (iw, ih) = (nw, nh);
        let r = read_level(&gdal, &vr, k, lw, lh, &dir);
        let d = diff(&r, &ideal, None);
        eprintln!("L{k}: rust-vs-ideal mean {:.3} alphaMis {}", d.mean, d.alpha_mismatch);
        assert_eq!(d.alpha_mismatch, 0);
        // the hole stays fully transparent
        let n = lw * lh;
        let (hx, hy) = (lw * 3 / 4, lh * 3 / 4);
        assert_eq!(r[3 * n + hy * lw + hx], 0);
    }
}

/// `cargo test --release -p histopo-mosaic --test combine_ovr -- --ignored --nocapture`
#[test]
#[ignore]
fn timing_rust_vs_gdaladdo() {
    let Ok(gdal) = Gdal::detect() else { return };
    let (_t, dir) = keep_dir();
    let t0 = std::time::Instant::now();
    let c = make_case(&gdal, &dir, 2, 2, 8192, 4096, &[]);
    eprintln!("case built in {:.1}s", t0.elapsed().as_secs_f64());
    let vg = vrt_copy(&gdal, &dir, &c, "g");
    let vr = vrt_copy(&gdal, &dir, &c, "r");
    let (w, h) = size_of(&gdal, &vg);
    let levels = histopo_mosaic::combine::overview_levels(w as i64, h as i64);
    let t = std::time::Instant::now();
    let ovr = PathBuf::from(format!("{}.ovr", vr.display()));
    let st = histopo_mosaic::ovrwrite::write_ovr(&vr, &c.inputs, 85, levels.len(), &ovr).unwrap();
    let rust_s = t.elapsed().as_secs_f64();
    let t = std::time::Instant::now();
    histopo_mosaic::combine::gdaladdo_overviews(&gdal, &vg, 85, &levels).unwrap();
    let gdal_s = t.elapsed().as_secs_f64();
    eprintln!("{w}x{h} levels {levels:?}: rust {rust_s:.2}s ({} bytes) vs gdaladdo {gdal_s:.2}s ({} bytes)  speedup {:.1}x", st.bytes, std::fs::metadata(format!("{}.ovr", vg.display())).unwrap().len(), gdal_s / rust_s);
    let (ig, ir) = (gdal.info_json(&vg).unwrap(), gdal.info_json(&vr).unwrap());
    for b in 0..4 {
        assert_eq!(ig["bands"][b]["overviews"], ir["bands"][b]["overviews"]);
    }
    for k in 1..=2 {
        let (lw, lh) = dims(w, h, k);
        let g = read_level(&gdal, &vg, k, lw, lh, &dir);
        let r = read_level(&gdal, &vr, k, lw, lh, &dir);
        let d = diff(&r, &g, None);
        eprintln!("L{k}: rust-vs-gdal mean {:.3} max {} psnr {:.2} alphaMis {}", d.mean, d.max, d.psnr, d.alpha_mismatch);
    }
}

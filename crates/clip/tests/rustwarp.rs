//! Parity tests: `clip.warper = "rust"` vs the gdalwarp call `clip` makes. Skipped when GDAL is
//! unavailable. Run with `--nocapture` to see the parity tables. The timing test is `#[ignore]`
//! (use `cargo test --release -p histopo-clip --test rustwarp -- --ignored --nocapture`).

use histopo_clip::rustwarp::{self, Kernel};
use histopo_core::geom;
use histopo_core::{Bounds, Config, Datum, Gdal, Layout, Overrides, Plan, Sheet};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

const DENSIFY: usize = 100;

fn gdal() -> Option<Gdal> {
    Gdal::detect().ok()
}

// ---------------------------------------------------------------- synthetic scans

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.next()
    }
}

/// RGB canvas with antialiased ink strokes (coverage-max compositing).
struct Canvas {
    w: usize,
    h: usize,
    bg: Vec<u8>,
    ink: Vec<u8>,
    cov: Vec<f32>,
}

impl Canvas {
    fn new(w: usize, h: usize, paper: [u8; 3]) -> Canvas {
        let mut bg = vec![0u8; 3 * w * h];
        for p in bg.as_chunks_mut::<3>().0 {
            *p = paper;
        }
        Canvas { w, h, bg, ink: vec![0; 3 * w * h], cov: vec![0.0; w * h] }
    }
    fn stamp(&mut self, x: f64, y: f64, rad: f64, col: [u8; 3]) {
        let (x0, y0) = ((x - rad - 1.0).floor() as i64, (y - rad - 1.0).floor() as i64);
        for py in y0..=(y0 + (2.0 * rad) as i64 + 3) {
            for px in x0..=(x0 + (2.0 * rad) as i64 + 3) {
                if px < 0 || py < 0 || px >= self.w as i64 || py >= self.h as i64 {
                    continue;
                }
                let d = ((px as f64 + 0.5 - x).powi(2) + (py as f64 + 0.5 - y).powi(2)).sqrt();
                let c = (rad + 0.5 - d).clamp(0.0, 1.0) as f32;
                let i = py as usize * self.w + px as usize;
                if c > self.cov[i] {
                    self.cov[i] = c;
                    self.ink[3 * i..3 * i + 3].copy_from_slice(&col);
                }
            }
        }
    }
    fn line(&mut self, a: [f64; 2], b: [f64; 2], rad: f64, col: [u8; 3]) {
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        let n = (len / 0.4).ceil().max(1.0) as usize;
        for k in 0..=n {
            let t = k as f64 / n as f64;
            self.stamp(a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, rad, col);
        }
    }
    fn fill(&mut self, cx: f64, cy: f64, rx: f64, ry: f64, col: [u8; 3]) {
        for y in ((cy - ry).floor().max(0.0) as usize)..((cy + ry).ceil().min(self.h as f64) as usize) {
            for x in ((cx - rx).floor().max(0.0) as usize)..((cx + rx).ceil().min(self.w as f64) as usize) {
                if ((x as f64 - cx) / rx).powi(2) + ((y as f64 - cy) / ry).powi(2) <= 1.0 {
                    self.bg[3 * (y * self.w + x)..3 * (y * self.w + x) + 3].copy_from_slice(&col);
                }
            }
        }
    }
    fn finish(self) -> Vec<u8> {
        let mut out = self.bg;
        for (i, c) in self.cov.iter().enumerate() {
            if *c > 0.0 {
                for k in 0..3 {
                    let b = out[3 * i + k] as f32;
                    out[3 * i + k] = (b + (self.ink[3 * i + k] as f32 - b) * c).round() as u8;
                }
            }
        }
        out
    }
}

#[derive(Clone)]
struct Scan {
    path: PathBuf,
    w: usize,
    h: usize,
    /// Nominal georeferencing: west edge, north edge, ground pixel size (m).
    x0: f64,
    y1: f64,
    ground: f64,
    epsg: u32,
    bounds: Bounds,
    datum: Datum,
}

/// JPEG-YCbCr tiled GeoTIFF "scan": map-like content, white collar, 2 px neatline on the
/// neatline of `bounds` in the projected CRS `epsg` (26716 = NAD27 / UTM 16N, 26916 = NAD83).
fn synth_scan(gdal: &Gdal, dir: &Path, name: &str, bounds: Bounds, ground: f64, epsg: u32, seed: u64) -> Scan {
    let datum = if epsg == 26716 { Datum::Nad27 } else { Datum::Nad83 };
    let geo = format!("EPSG:{}", datum.geographic_epsg().unwrap());
    let ring = geom::densified_ring(&bounds, DENSIFY);
    let utm = geom::transform_points(gdal, &geo, &format!("EPSG:{epsg}"), &ring).unwrap();
    let (mut minx, mut miny, mut maxx, mut maxy) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for q in &utm {
        minx = minx.min(q[0]);
        maxx = maxx.max(q[0]);
        miny = miny.min(q[1]);
        maxy = maxy.max(q[1]);
    }
    let pad = (700.0 / ground) as usize;
    let x0 = (minx / ground).floor() * ground - pad as f64 * ground;
    let y1 = (maxy / ground).ceil() * ground + pad as f64 * ground;
    let w = ((maxx - x0) / ground).ceil() as usize + pad;
    let h = ((y1 - miny) / ground).ceil() as usize + pad;
    let poly: Vec<[f64; 2]> = utm.iter().map(|q| [(q[0] - x0) / ground, (y1 - q[1]) / ground]).collect();
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut inner = Canvas::new(w, h, [246, 244, 240]);
    let (fw, fh) = (w as f64, h as f64);
    for _ in 0..40 {
        inner.fill(rng.range(0.0, fw), rng.range(0.0, fh), rng.range(40.0, 260.0), rng.range(40.0, 260.0), [222, 240, 217]);
    }
    for _ in 0..8 {
        inner.fill(rng.range(0.0, fw), rng.range(0.0, fh), rng.range(20.0, 100.0), rng.range(10.0, 35.0), [200, 226, 245]);
    }
    // contours (brown, thin, curvy)
    for _ in 0..120 {
        let (y0, amp, per, ph) = (rng.range(0.0, fh), rng.range(20.0, 160.0), rng.range(120.0, 500.0), rng.range(0.0, 6.0));
        let mut prev = [0.0, y0 + amp * ph.sin()];
        let mut x = 6.0;
        while x < fw {
            let cur = [x, y0 + amp * (x / per + ph).sin()];
            inner.line(prev, cur, 0.55, [165, 95, 45]);
            prev = cur;
            x += 6.0;
        }
    }
    // roads / survey lines at random angles, 1-2 px black
    for i in 0..160 {
        let a = rng.range(0.0, std::f64::consts::PI);
        let (cx, cy, l) = (rng.range(0.0, fw), rng.range(0.0, fh), rng.range(100.0, 900.0));
        let d = [a.cos() * l, a.sin() * l];
        inner.line([cx - d[0], cy - d[1]], [cx + d[0], cy + d[1]], if i % 3 == 0 { 1.1 } else { 0.6 }, [30, 30, 30]);
    }
    // hachure clusters (very fine periodic detail) and text-like specks
    for _ in 0..500 {
        let (cx, cy) = (rng.range(0.0, fw), rng.range(0.0, fh));
        for k in 0..8 {
            inner.line([cx + k as f64 * 2.2, cy], [cx + k as f64 * 2.2, cy + 10.0], 0.5, [40, 40, 40]);
        }
    }
    for _ in 0..4000 {
        inner.fill(rng.range(0.0, fw), rng.range(0.0, fh), rng.range(0.7, 2.2), rng.range(0.7, 3.0), [28, 28, 28]);
    }
    let inner = inner.finish();
    // Compose: collar paper + speckle outside, inner map inside the neatline, black neatline ring.
    let mut out = Canvas::new(w, h, [250, 250, 248]);
    for _ in 0..1500 {
        out.fill(rng.range(0.0, fw), rng.range(0.0, fh), rng.range(0.7, 3.0), rng.range(0.7, 2.0), [32, 32, 32]);
    }
    let mut img = out.bg;
    let mut spans = Vec::new();
    for y in 0..h {
        rustwarp::row_spans(&poly, y, w, &mut spans);
        for &(a, b) in &spans {
            img[3 * (y * w + a)..3 * (y * w + b)].copy_from_slice(&inner[3 * (y * w + a)..3 * (y * w + b)]);
        }
    }
    let mut c = Canvas { w, h, bg: img, ink: vec![0; 3 * w * h], cov: vec![0.0; w * h] };
    for pair in poly.windows(2) {
        c.line(pair[0], pair[1], 1.0, [15, 15, 15]);
    }
    let rgb = c.finish();
    let n = w * h;
    let mut bsq = vec![255u8; 4 * n];
    for i in 0..n {
        for k in 0..3 {
            bsq[k * n + i] = rgb[3 * i + k];
        }
    }
    let raw = dir.join(format!("{name}_raw.tif"));
    histopo_core::raster::write_rgba_bsq_geotiff(&raw, w, h, &bsq, [0.0, 0.0, 1.0, 1.0]).unwrap();
    let path = dir.join(format!("{name}.tif"));
    let s = |v: f64| format!("{v:.6}");
    let args: Vec<String> = [
        "-q", "-b", "1", "-b", "2", "-b", "3", "-co", "COMPRESS=JPEG", "-co", "PHOTOMETRIC=YCBCR", "-co", "JPEG_QUALITY=90", "-co", "TILED=YES", "-a_srs",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([format!("EPSG:{epsg}"), "-a_ullr".into(), s(x0), s(y1), s(x0 + w as f64 * ground), s(y1 - h as f64 * ground), raw.display().to_string(), path.display().to_string()])
    .collect();
    gdal.run("gdal_translate", &args).unwrap();
    let _ = std::fs::remove_file(&raw);
    Scan { path, w, h, x0, y1, ground, epsg, bounds, datum }
}

/// VRT carrying a 5x5 GCP lattice that follows a smooth quadratic scan distortion (|d| <= ~4 px).
fn gcp_vrt(gdal: &Gdal, scan: &Scan, dir: &Path) -> PathBuf {
    let n = 5;
    let mut pix = Vec::new();
    let mut ground = Vec::new();
    for j in 0..n {
        for i in 0..n {
            let (px, py) = (scan.w as f64 * (0.1 + 0.8 * i as f64 / (n - 1) as f64), scan.h as f64 * (0.1 + 0.8 * j as f64 / (n - 1) as f64));
            let (u, v) = (px / scan.w as f64 - 0.5, py / scan.h as f64 - 0.5);
            // Where the feature printed at nominal (px,py) really is.
            let (dx, dy) = (2.5 * u + 3.0 * u * v - 1.5 * v * v, -2.0 * v + 3.5 * u * u + 1.0 * u * v);
            pix.push((px, py));
            ground.push([scan.x0 + (px + dx) * scan.ground, scan.y1 - (py + dy) * scan.ground]);
        }
    }
    let geo_epsg = scan.datum.geographic_epsg().unwrap();
    let ll = geom::transform_points(gdal, &format!("EPSG:{}", scan.epsg), &format!("EPSG:{geo_epsg}"), &ground).unwrap();
    let out = dir.join("gcp.vrt");
    let mut args: Vec<String> = vec!["-q".into(), "-of".into(), "VRT".into(), "-a_srs".into(), format!("EPSG:{geo_epsg}")];
    for ((px, py), g) in pix.iter().zip(&ll) {
        args.extend(["-gcp".into(), format!("{px:.3}"), format!("{py:.3}"), format!("{:.10}", g[0]), format!("{:.10}", g[1])]);
    }
    args.extend([scan.path.display().to_string(), out.display().to_string()]);
    gdal.run("gdal_translate", &args).unwrap();
    out
}

fn shift_vrt(gdal: &Gdal, scan: &Scan, dir: &Path, dx: f64, dy: f64) -> PathBuf {
    let out = dir.join("shift.vrt");
    let a = |v: f64| format!("{v:.9}");
    let args: Vec<String> = ["-q", "-of", "VRT", "-a_ullr"]
        .iter()
        .map(|s| s.to_string())
        .chain([
            a(scan.x0 + dx),
            a(scan.y1 + dy),
            a(scan.x0 + scan.w as f64 * scan.ground + dx),
            a(scan.y1 - scan.h as f64 * scan.ground + dy),
            scan.path.display().to_string(),
            out.display().to_string(),
        ])
        .collect();
    gdal.run("gdal_translate", &args).unwrap();
    out
}

/// Uncompressed RGB copy of a scan (decoded by GDAL): isolates warp geometry/kernels from JPEG decoding.
fn uncompressed_copy(gdal: &Gdal, scan: &Scan, dir: &Path) -> Scan {
    let out = dir.join(format!("{}_rgb.tif", scan.path.file_stem().unwrap().to_string_lossy()));
    gdal.run("gdal_translate", &["-q".as_ref(), "-co".as_ref(), "COMPRESS=NONE".as_ref(), "-co".as_ref(), "TILED=YES".as_ref(), scan.path.as_os_str(), out.as_os_str()]).unwrap();
    Scan { path: out, ..scan.clone() }
}

// ---------------------------------------------------------------- warps

struct Img {
    w: usize,
    h: usize,
    ext: [f64; 4],
    bsq: Vec<u8>,
}

#[allow(clippy::too_many_arguments)]
fn gdal_warp(gdal: &Gdal, scan: &Scan, input: &Path, order: u8, res: f64, resampling: &str, dir: &Path, exact: bool) -> (Img, f64) {
    let cut = dir.join("cut.geojson");
    std::fs::write(&cut, geom::cutline_geojson(&scan.bounds, &scan.datum, DENSIFY).unwrap()).unwrap();
    let out = dir.join("gdal_out.tif");
    let r = format!("{res:.12}");
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if order > 0 {
        args.extend(["-order".into(), order.to_string().into()]);
    }
    if exact {
        // Exact per-pixel transformation (no approximate transformer): the true reference.
        args.extend(["-et".into(), "0".into()]);
    }
    for a in [
        "-overwrite", "-q", "-of", "GTiff", "-cutline", cut.to_str().unwrap(), "-crop_to_cutline", "-t_srs", "EPSG:3857", "-tr", &r, &r, "-tap", "-r", resampling, "-dstalpha", "-multi", "-wo",
        "NUM_THREADS=4", "-co", "COMPRESS=NONE", "-co", "TILED=YES", "-co", "BIGTIFF=IF_SAFER",
    ] {
        args.push(a.into());
    }
    args.push(input.into());
    args.push((&out).into());
    let t = Instant::now();
    gdal.run("gdalwarp", &args).unwrap();
    let (w, h, ext, bsq) = histopo_core::raster::read_rgba_bsq_and_bounds(&out).unwrap();
    let secs = t.elapsed().as_secs_f64();
    let _ = std::fs::remove_file(&out);
    (Img { w, h, ext, bsq }, secs)
}

fn rust_warp(gdal: &Gdal, scan: &Scan, input: &Path, order: u8, res: f64, resampling: &str) -> (Img, rustwarp::WarpStats, f64) {
    let t = Instant::now();
    let wd = rustwarp::warp(&rustwarp::Params {
        fill: None,
        gdal,
        transform_src: input,
        pixel_src: &scan.path,
        order,
        bounds: &scan.bounds,
        datum: &scan.datum,
        densify: DENSIFY,
        res,
        kernel: Kernel::parse(resampling).unwrap(),
        src_size: (scan.w, scan.h),
    })
    .unwrap();
    let secs = t.elapsed().as_secs_f64();
    (Img { w: wd.w, h: wd.h, ext: wd.extent, bsq: wd.bsq }, wd.stats, secs)
}

#[derive(Debug, Default)]
struct Parity {
    same_grid: bool,
    alpha_mismatch: usize,
    /// Mismatches by Chebyshev distance (1, 2, >=3) to the nearest opposite-alpha pixel in the other image.
    mismatch_dist: [usize; 3],
    rgb_mean: f64,
    rgb_max: u8,
    rgb_psnr: f64,
    over2: f64,
    over8: f64,
    interior_px: usize,
    edge_max: u8,
    edge_over2: usize,
    opaque_ref: usize,
}

/// Distance (1, 2 or 3 = "3 or more") from pixel (x,y) to the nearest pixel whose alpha differs
/// from `a`'s alpha at (x,y), within a 5x5 window.
fn edge_dist(a: &[u8], w: usize, h: usize, x: usize, y: usize) -> usize {
    let me = a[y * w + x] > 0;
    for d in 1..=2i64 {
        for dy in -d..=d {
            for dx in -d..=d {
                if dx.abs().max(dy.abs()) != d {
                    continue;
                }
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                    continue;
                }
                if (a[ny as usize * w + nx as usize] > 0) != me {
                    return d as usize;
                }
            }
        }
    }
    3
}

fn compare(g: &Img, r: &Img) -> Parity {
    let mut p = Parity { same_grid: (g.w, g.h) == (r.w, r.h) && g.ext.iter().zip(&r.ext).all(|(a, b)| (a - b).abs() < 1e-6), ..Default::default() };
    if !p.same_grid {
        return p;
    }
    let (w, h) = (g.w, g.h);
    let n = w * h;
    let (ga, ra) = (&g.bsq[3 * n..], &r.bsq[3 * n..]);
    let (mut sum, mut sq, mut cnt, mut o2, mut o8) = (0f64, 0f64, 0usize, 0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let (a, b) = (ga[i] > 0, ra[i] > 0);
            if a {
                p.opaque_ref += 1;
            }
            if a != b {
                p.alpha_mismatch += 1;
                let d = if a { edge_dist(ra, w, h, x, y) } else { edge_dist(ga, w, h, x, y) };
                p.mismatch_dist[d - 1] += 1;
                continue;
            }
            if !a {
                continue;
            }
            let mut m = 0u8;
            let mut s = 0f64;
            for c in 0..3 {
                let d = (g.bsq[c * n + i] as i32 - r.bsq[c * n + i] as i32).unsigned_abs() as u8;
                m = m.max(d);
                s += d as f64;
            }
            // "Interior" = at least 3 px from any alpha edge in the reference.
            let interior = x >= 3 && y >= 3 && x + 3 < w && y + 3 < h && (-3i64..=3).all(|d| ga[(y as i64 + d) as usize * w + x] > 0 && ga[y * w + (x as i64 + d) as usize] > 0);
            if interior {
                sum += s;
                sq += (0..3).map(|c| ((g.bsq[c * n + i] as f64) - (r.bsq[c * n + i] as f64)).powi(2)).sum::<f64>();
                cnt += 1;
                p.rgb_max = p.rgb_max.max(m);
                if m > 2 {
                    o2 += 1;
                }
                if m > 8 {
                    o8 += 1;
                }
            } else {
                p.edge_max = p.edge_max.max(m);
                if m > 2 {
                    p.edge_over2 += 1;
                }
            }
        }
    }
    p.interior_px = cnt;
    p.rgb_mean = sum / (3 * cnt.max(1)) as f64;
    let mse = sq / (3 * cnt.max(1)) as f64;
    p.rgb_psnr = if mse > 0.0 { 10.0 * (255.0f64 * 255.0 / mse).log10() } else { 99.0 };
    p.over2 = o2 as f64 / cnt.max(1) as f64;
    p.over8 = o8 as f64 / cnt.max(1) as f64;
    p
}

struct Case {
    name: &'static str,
    scan: usize,
    zoom: u8,
    resampling: &'static str,
    gcp: bool,
    shift: bool,
}

fn run_case(gdal: &Gdal, scans: &[Scan], dir: &Path, c: &Case) -> Parity {
    let scan = &scans[c.scan];
    let work = dir.join(format!("{}{}", c.name, if scan.path.to_string_lossy().ends_with("_rgb.tif") { "_ctl" } else { "" }));
    std::fs::create_dir_all(&work).unwrap();
    let (input, order) = if c.gcp {
        (gcp_vrt(gdal, scan, &work), 2u8)
    } else if c.shift {
        (shift_vrt(gdal, scan, &work, 37.0, -23.0), 0)
    } else {
        (scan.path.clone(), 0)
    };
    let res = geom::zoom_res(c.zoom);
    let (g, gsecs) = gdal_warp(gdal, scan, &input, order, res, c.resampling, &work, false);
    let (r, st, rsecs) = rust_warp(gdal, scan, &input, order, res, c.resampling);
    let p = compare(&g, &r);
    if std::env::var("HISTOPO_TEST_ET0").is_ok() && scan.path.to_string_lossy().ends_with("_rgb.tif") {
        let (ge, _) = gdal_warp(gdal, scan, &input, order, res, c.resampling, &work, true);
        let pe = compare(&ge, &r);
        let pg = compare(&ge, &g);
        println!(
            "    vs gdalwarp -et 0: alpha_mismatch={} (d1={}) interior mean|d|={:.4} max={} PSNR={:.2} >2:{:.3}% | (default gdalwarp vs -et 0: mean|d|={:.4} PSNR={:.2} alpha_mismatch={})",
            pe.alpha_mismatch, pe.mismatch_dist[0], pe.rgb_mean, pe.rgb_max, pe.rgb_psnr, pe.over2 * 100.0, pg.rgb_mean, pg.rgb_psnr, pg.alpha_mismatch
        );
        // Against the exact reference the Rust warp is bit-near-identical (same kernels, same cutline rule).
        assert!(pe.same_grid && pe.rgb_mean < 0.01 && pe.rgb_max <= 2 && pe.edge_over2 <= 16, "{}: differs from gdalwarp -et 0 ({pe:?})", c.name);
        assert!(pe.alpha_mismatch <= 8 && pe.mismatch_dist[2] == 0, "{}: alpha vs -et 0", c.name);
    }
    println!(
        "{:<26} {}x{} grid_equal={} | alpha_mismatch={} (dist1={} dist2={} dist3+={}) of {} opaque | interior RGB mean|d|={:.4} max={} PSNR={:.2} dB  >2:{:.4}% >8:{:.4}% | edge-zone max={} | mapper step={} err={:.4}px scale=[{:.3},{:.3}] | gdalwarp+readback {:.2}s rust {:.2}s (decode {:.2} transform {:.2} resample {:.2})",
        c.name, g.w, g.h, p.same_grid, p.alpha_mismatch, p.mismatch_dist[0], p.mismatch_dist[1], p.mismatch_dist[2], p.opaque_ref, p.rgb_mean, p.rgb_max, p.rgb_psnr, p.over2 * 100.0, p.over8 * 100.0, p.edge_max,
        st.grid_step, st.max_err_px, st.scale[0], st.scale[1], gsecs, rsecs, st.decode_secs, st.transform_secs, st.resample_secs
    );
    p
}

fn quad(w: f64, s: f64, size: f64) -> Bounds {
    Bounds { west: w, south: s, east: w + size, north: s + size }
}

#[test]
fn parity_suite() {
    let Some(gdal) = gdal() else { return };
    let dir = tempfile::tempdir().unwrap();
    // 0: ~1:1 (4.0 m ground -> 4.96 m in 3857 vs z15 4.777 m); 1: 2 m ground half quad for 2x downsample;
    // 2: 3.5 m ground (z15 ratio ~1.1: GDAL's scaled bilinear regime); 3: NAD83 / UTM 16N.
    let scans = vec![
        synth_scan(&gdal, dir.path(), "s4m", quad(-85.625, 36.125, 0.125), 4.0, 26716, 1),
        synth_scan(&gdal, dir.path(), "s2m", quad(-85.625, 36.125, 0.0625), 2.0, 26716, 2),
        synth_scan(&gdal, dir.path(), "s35m", quad(-85.625, 36.125, 0.1), 3.5, 26716, 3),
        synth_scan(&gdal, dir.path(), "s4m83", quad(-85.5, 36.125, 0.125), 4.0, 26916, 4),
    ];
    println!("scans: {:?}", scans.iter().map(|s| (s.w, s.h)).collect::<Vec<_>>());
    let cases = [
        Case { name: "bilinear z15 (~1:1)", scan: 0, zoom: 15, resampling: "bilinear", gcp: false, shift: false },
        Case { name: "bilinear z16 (2x up)", scan: 0, zoom: 16, resampling: "bilinear", gcp: false, shift: false },
        Case { name: "average z15 (2x down)", scan: 1, zoom: 15, resampling: "average", gcp: false, shift: false },
        Case { name: "average z14 (4x down)", scan: 1, zoom: 14, resampling: "average", gcp: false, shift: false },
        Case { name: "bilinear z15 (1.1x down)", scan: 2, zoom: 15, resampling: "bilinear", gcp: false, shift: false },
        Case { name: "bilinear GCP order 2", scan: 0, zoom: 15, resampling: "bilinear", gcp: true, shift: false },
        Case { name: "average GCP order 2", scan: 1, zoom: 15, resampling: "average", gcp: true, shift: false },
        Case { name: "bilinear NAD83", scan: 3, zoom: 15, resampling: "bilinear", gcp: false, shift: false },
        Case { name: "bilinear shift vrt", scan: 0, zoom: 15, resampling: "bilinear", gcp: false, shift: true },
    ];
    let ctl: Vec<Scan> = scans.iter().map(|s| uncompressed_copy(&gdal, s, dir.path())).collect();
    println!("--- decode-controlled (both warpers read the same uncompressed RGB copy) ---");
    for c in &cases {
        let p = run_case(&gdal, &ctl, dir.path(), c);
        assert!(p.same_grid && p.mismatch_dist[2] == 0, "{}: grid/alpha", c.name);
        // Default gdalwarp itself deviates from the exact transform (approximate transformer, -et 0.125 px).
        assert!(p.rgb_mean < 1.0 && p.rgb_psnr > 38.0, "{}: controlled mean abs diff {} psnr {}", c.name, p.rgb_mean, p.rgb_psnr);
    }
    println!("--- full (gdalwarp decodes JPEG with libjpeg, rust with tiff/zune) ---");
    for c in &cases {
        let p = run_case(&gdal, &scans, dir.path(), c);
        assert!(p.same_grid, "{}: output grid differs from gdalwarp", c.name);
        // Alpha: only cutline-boundary pixels may differ.
        assert_eq!(p.mismatch_dist[2], 0, "{}: alpha mismatch away from the cutline edge", c.name);
        assert!(p.alpha_mismatch < 4 * (p.opaque_ref as f64).sqrt() as usize / 2, "{}: too many alpha mismatches", c.name);
        assert!(p.rgb_mean < 1.2, "{}: mean abs diff {}", c.name, p.rgb_mean);
        assert!(p.rgb_psnr > 38.0, "{}: PSNR {}", c.name, p.rgb_psnr);
    }
}

#[test]
#[ignore]
fn timing_release() {
    let Some(gdal) = gdal() else { return };
    let dir = tempfile::tempdir().unwrap();
    let scans = vec![
        synth_scan(&gdal, dir.path(), "s4m", quad(-85.625, 36.125, 0.125), 4.0, 26716, 1),
        synth_scan(&gdal, dir.path(), "s2m", quad(-85.625, 36.125, 0.125), 2.0, 26716, 2),
    ];
    for (name, scan, zoom, rs, gcp) in [
        ("bilinear z16 big", 0usize, 16u8, "bilinear", false),
        ("bilinear z16 big GCP", 0, 16, "bilinear", true),
        ("average z15 2x scan", 1, 15, "average", false),
        ("bilinear z16 2x scan", 1, 16, "bilinear", false),
    ] {
        run_case(&gdal, &scans, dir.path(), &Case { name, scan, zoom, resampling: rs, gcp, shift: false });
    }
}

// ---------------------------------------------------------------- end to end

fn cfg(warper: &str, resampling: &str, tol: f64) -> Config {
    serde_json::from_value(serde_json::json!({
        "work_dir": "/unused",
        "aoi": {"name": "t", "geoid": "00000"},
        "bands": [{"name": "24k", "scales": [24000]}],
        "epochs": [{"name": "latest", "rule": "latest"}],
        "fetch": {"concurrency": 1, "keep_downloads": true, "retries": 1, "timeout_secs": 10},
        "clip": {"jobs": 2, "threads_per_job": 2, "resampling": resampling, "densify": DENSIFY, "upsample_tolerance": tol, "warper": warper}
    }))
    .unwrap()
}

fn e2e(gdal: &Gdal, scan: &Scan, resampling: &str, tol: f64, expect_zoom: u8) {
    let mut outs = Vec::new();
    for warper in ["gdal", "rust"] {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(d.path(), "t");
        std::fs::create_dir_all(layout.downloads_dir()).unwrap();
        std::fs::copy(&scan.path, layout.download_path(7)).unwrap();
        let sheet = Sheet {
            scan_id: 7,
            map_name: "s".into(),
            state: "TN".into(),
            scale: 24000,
            bounds: scan.bounds,
            date_on_map: Some(1950),
            imprint_year: None,
            datum: "NAD27".into(),
            projection: "Polyconic".into(),
            print_release: "Standard".into(),
            publishers: "USGS".into(),
            grid_size: "7.5".into(),
            geotiff_url: String::new(),
            variations: String::new(),
        };
        let mut plan = Plan { fill_regions: Default::default(), aoi_name: "t".into(), created: String::new(), sheets: BTreeMap::new(), sheet_band: BTreeMap::new(), layers: vec![] };
        plan.sheets.insert(7, sheet);
        plan.sheet_band.insert(7, "24k".into());
        let c = cfg(warper, resampling, tol);
        let t = Instant::now();
        let rep = histopo_clip::run_clip(gdal, &c, &layout, &plan, &Overrides::default(), false).unwrap();
        let secs = t.elapsed().as_secs_f64();
        assert_eq!((rep.done, rep.errors, rep.quarantined), (1, 0, 0), "{warper}: {:?}", rep.sheets);
        println!("  e2e {warper}: {:?} engine={:?} {secs:.2}s", rep.band_res["24k"].zoom, rep.sheets[0].warper);
        assert_eq!(rep.band_res["24k"].zoom, expect_zoom);
        let sc: histopo_core::ClippedSheet = histopo_core::report::read_json(&layout.clipped_meta("24k", 7)).unwrap();
        let path = layout.clipped_path("24k", 7);
        let (w, h, ext, bsq) = histopo_core::raster::read_rgba_bsq_and_bounds(&path).unwrap();
        println!(
            "     color={:?} grid_cleaned={:?} distortion={:?}",
            sc.color.as_ref().map(|c| c.note.clone()),
            sc.grid.as_ref().map(|g| (g.report.clone(),)).is_some(),
            sc.distortion.as_ref().map(|d| (d.order, d.max_px))
        );
        if warper == "rust" {
            assert_eq!(rep.sheets[0].warper.as_deref(), Some("rust"));
            assert_ne!(sc.hash, "");
        }
        outs.push((Img { w, h, ext, bsq }, sc.hash.clone(), d));
    }
    assert_ne!(outs[0].1, outs[1].1, "switching warper must change the reuse hash");
    let p = compare(&outs[0].0, &outs[1].0);
    println!(
        "  e2e final clipped tif ({}x{}): grid_equal={} alpha_mismatch={} (dist1={} dist2={} dist3+={}) interior mean|d|={:.4} max={} PSNR={:.2} dB >2:{:.4}% >8:{:.4}% edge-max={}",
        outs[0].0.w, outs[0].0.h, p.same_grid, p.alpha_mismatch, p.mismatch_dist[0], p.mismatch_dist[1], p.mismatch_dist[2], p.rgb_mean, p.rgb_max, p.rgb_psnr, p.over2 * 100.0, p.over8 * 100.0, p.edge_max
    );
    assert!(p.same_grid);
    assert_eq!(p.mismatch_dist[2], 0);
    // The colour LUT / flat-field / grid steps amplify the (gdalwarp approximate-transform + JPEG-decode) differences.
    assert!(p.rgb_mean < 3.0 && p.rgb_psnr > 32.0, "e2e parity: mean {} psnr {}", p.rgb_mean, p.rgb_psnr);
}

#[test]
fn end_to_end_clip_parity() {
    let Some(gdal) = gdal() else { return };
    let dir = tempfile::tempdir().unwrap();
    let a = synth_scan(&gdal, dir.path(), "e2e_a", quad(-85.625, 36.125, 0.0625), 4.0, 26716, 11);
    println!("e2e bilinear (4 m scan, auto -> z15):");
    e2e(&gdal, &a, "auto", 0.10, 15);
    let b = synth_scan(&gdal, dir.path(), "e2e_b", quad(-85.625, 36.125, 0.0625), 2.0, 26716, 12);
    println!("e2e average (2 m scan, auto, tolerance 0 -> z15):");
    e2e(&gdal, &b, "auto", 0.0, 15);
}

#[test]
fn falls_back_on_unsupported_resampling_and_defaults_to_rust() {
    let c = cfg("gdal", "cubic", 0.0);
    assert_eq!(c.clip.warper, "gdal");
    assert!(Kernel::parse("cubic").is_none());
    let d: histopo_core::config::ClipConfig = toml_default();
    assert_eq!(d.warper, "rust");
}

fn toml_default() -> histopo_core::config::ClipConfig {
    serde_json::from_value(serde_json::json!({"resampling": "auto", "densify": 100, "upsample_tolerance": 0.1})).unwrap()
}

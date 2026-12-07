//! Real-data validation of the colour harmonisation (read-only on the clipped sheets).
//!
//! `HARM_BLOCK=<aoi dir> HARM_OUT=<scratch dir> [HARM_STRENGTH=1] cargo test --release -p histopo-mosaic --test harmonize_real -- --ignored --nocapture`

use histopo_core::raster::read_rgba_bsq;
use histopo_core::ClippedSheet;
use histopo_mosaic::harmonize::{self, Field, HSheet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn write_png(path: &Path, w: usize, h: usize, rgb: &[u8]) {
    let mut raw = Vec::with_capacity((w * 3 + 1) * h);
    for y in 0..h {
        raw.push(0);
        raw.extend_from_slice(&rgb[y * w * 3..(y + 1) * w * 3]);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(&raw).unwrap();
    let idat = z.finish().unwrap();
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |ty: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = ty.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &idat);
    chunk(b"IEND", &[]);
    std::fs::write(path, out).unwrap();
}

/// Composite sheets (in order, later on top) into a box-downsampled RGB canvas of the global rect.
fn render(sheets: &[HSheet], fields: Option<&[Field]>, rect: (i64, i64, i64, i64), down: usize) -> (usize, usize, Vec<u8>) {
    let (x0, y0, x1, y1) = rect;
    let (cw, ch) = (((x1 - x0) as usize).div_ceil(down), ((y1 - y0) as usize).div_ceil(down));
    let mut sum = vec![[0u32; 4]; cw * ch];
    let mut owner = vec![usize::MAX; cw * ch];
    for (i, s) in sheets.iter().enumerate() {
        let (xa, xb, ya, yb) = (x0.max(s.gx), x1.min(s.gx + s.w as i64), y0.max(s.gy), y1.min(s.gy + s.h as i64));
        if xa >= xb || ya >= yb {
            continue;
        }
        let (sx, sy, w, h) = ((xa - s.gx) as usize, (ya - s.gy) as usize, (xb - xa) as usize, (yb - ya) as usize);
        let mut buf = histopo_core::raster::read_rgba_window_bsq(&s.path, sx, sy, w, h).unwrap();
        if let Some(f) = fields {
            f[i].apply_bsq(&mut buf, sx, sy, w, h, s.w, s.h);
        }
        let n = w * h;
        for yy in 0..h {
            for xx in 0..w {
                if buf[3 * n + yy * w + xx] == 0 {
                    continue;
                }
                let (cx, cy) = (((xa - x0) as usize + xx) / down, ((ya - y0) as usize + yy) / down);
                if owner[cy * cw + cx] != i {
                    owner[cy * cw + cx] = i;
                    sum[cy * cw + cx] = [0; 4];
                }
                let a = &mut sum[cy * cw + cx];
                a[0] += buf[yy * w + xx] as u32;
                a[1] += buf[n + yy * w + xx] as u32;
                a[2] += buf[2 * n + yy * w + xx] as u32;
                a[3] += 1;
            }
        }
        // later sheets overwrite: the later sheet's pixels should win where it is opaque, so
        // reset cells it touches only when it covers the whole cell (approximation at overlaps).
        let _ = i;
    }
    let mut rgb = vec![255u8; cw * ch * 3];
    for (i, a) in sum.iter().enumerate() {
        for c in 0..3 {
            if let Some(v) = a[c].checked_div(a[3]) {
                rgb[i * 3 + c] = v as u8;
            }
        }
    }
    (cw, ch, rgb)
}

#[test]
#[ignore]
fn harmonize_real_block() {
    let block = PathBuf::from(std::env::var("HARM_BLOCK").unwrap_or_else(|_| "/Volumes/Asher 2TB/histopo-work/blocks/hawaii_v2/aois/hawaii_v2_w15800_2100".into()));
    let out = PathBuf::from(std::env::var("HARM_OUT").unwrap_or_else(|_| "/private/tmp/claude-503/-Users-Asher-Desktop-T---osaic/01c4c87d-d35f-495d-b542-ed93890f551d/scratchpad/tone".into()));
    let strength: f32 = std::env::var("HARM_STRENGTH").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let cap: f32 = std::env::var("HARM_CAP").ok().and_then(|v| v.parse().ok()).unwrap_or(24.0);
    std::fs::create_dir_all(&out).unwrap();
    let tag = block.file_name().unwrap().to_string_lossy().to_string();
    // plan order = layer order of plan.json when available, else scan id order
    let plan: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(block.join("plan.json")).unwrap()).unwrap();
    let order: Vec<u64> = plan["layers"][0]["sheets"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    let mut clipped: Vec<ClippedSheet> = Vec::new();
    for id in order {
        let p = block.join(format!("clipped/24k/{id}.json"));
        if let Ok(t) = std::fs::read_to_string(&p) {
            let mut cs: ClippedSheet = serde_json::from_str(&t).unwrap();
            cs.path = block.join(format!("clipped/24k/{id}.tif")).display().to_string();
            if Path::new(&cs.path).is_file() {
                clipped.push(cs);
            }
        }
    }
    println!("{tag}: {} sheets ({} followers)", clipped.len(), clipped.iter().filter(|c| c.fill_region.is_some()).count());
    let t0 = Instant::now();
    let h = harmonize::harmonize("nearest_1956", "24k", &clipped, strength, cap).unwrap();
    println!("harmonize total {:.1}s (measure {:.1}s solve {:.2}s)", t0.elapsed().as_secs_f64(), h.report.measure_s, h.report.solve_s);
    let sheets: Vec<HSheet> = clipped.iter().map(HSheet::from_clipped).collect();
    let before = harmonize::stats(&harmonize::measure(&sheets, None).unwrap());
    let t1 = Instant::now();
    let after_samples = harmonize::measure(&sheets, Some(&h.fields)).unwrap();
    let after = harmonize::stats(&after_samples);
    println!("re-measure on corrected pixels {:.1}s", t1.elapsed().as_secs_f64());
    println!("BEFORE  {before:?}");
    println!("AFTER   {after:?}");
    println!("PREDICT {:?}", h.report.predicted_after);
    println!("max offset {:.2}, adjusted {}/{}", h.report.max_offset, h.report.sheets_adjusted, sheets.len());
    for s in &h.report.sheets {
        println!("  {} follower={} max={:.2} mean={:?}", s.scan_id, s.follower, s.max_offset, s.mean_offset);
    }
    std::fs::write(out.join(format!("{tag}_report.json")), serde_json::to_string_pretty(&h.report).unwrap()).unwrap();
    // whole-block before/after, stacked
    let minx = sheets.iter().map(|s| s.gx).min().unwrap();
    let miny = sheets.iter().map(|s| s.gy).min().unwrap();
    let maxx = sheets.iter().map(|s| s.gx + s.w as i64).max().unwrap();
    let maxy = sheets.iter().map(|s| s.gy + s.h as i64).max().unwrap();
    let down = (((maxx - minx).max(maxy - miny)) as usize / 1400).max(1);
    let (w, hh, a) = render(&sheets, None, (minx, miny, maxx, maxy), down);
    let (_, _, b) = render(&sheets, Some(&h.fields), (minx, miny, maxx, maxy), down);
    let mut both = a.clone();
    both.extend_from_slice(&vec![0u8; w * 3 * 6]);
    both.extend_from_slice(&b);
    write_png(&out.join(format!("{tag}_overview_before_after.png")), w, hh * 2 + 6, &both);
    // three worst seams, side by side at 1/2 scale
    let mut worst: Vec<&harmonize::Sample> = after_samples.iter().collect();
    let idx = |id: u64| sheets.iter().position(|s| s.id == id).unwrap();
    // pick by the BEFORE colour difference of the same samples
    let before_s = harmonize::measure(&sheets, None).unwrap();
    let mut ranked: Vec<&harmonize::Sample> = before_s.iter().collect();
    ranked.sort_by(|p, q| harmonize::delta_e(q.ma, q.mb).total_cmp(&harmonize::delta_e(p.ma, p.mb)));
    worst.clear();
    let mut seen = std::collections::BTreeSet::new();
    for s in ranked {
        if seen.insert((s.a.min(s.b), s.a.max(s.b))) {
            worst.push(s);
        }
        if worst.len() == 3 {
            break;
        }
    }
    for (k, s) in worst.iter().enumerate() {
        let (a, b) = (&sheets[idx(s.a)], &sheets[idx(s.b)]);
        let cx = (a.gx as f64 + s.pa[0] as f64 * a.w as f64 + b.gx as f64 + s.pb[0] as f64 * b.w as f64) / 2.0;
        let cy = (a.gy as f64 + s.pa[1] as f64 * a.h as f64 + b.gy as f64 + s.pb[1] as f64 * b.h as f64) / 2.0;
        let rect = (cx as i64 - 768, cy as i64 - 768, cx as i64 + 768, cy as i64 + 768);
        let (w, hh, l) = render(&sheets, None, rect, 2);
        let (_, _, r) = render(&sheets, Some(&h.fields), rect, 2);
        let mut img = vec![255u8; (w * 2 + 8) * hh * 3];
        for y in 0..hh {
            img[y * (w * 2 + 8) * 3..y * (w * 2 + 8) * 3 + w * 3].copy_from_slice(&l[y * w * 3..(y + 1) * w * 3]);
            img[(y * (w * 2 + 8) + w + 8) * 3..(y * (w * 2 + 8) + 2 * w + 8) * 3].copy_from_slice(&r[y * w * 3..(y + 1) * w * 3]);
        }
        write_png(&out.join(format!("{tag}_seam{}_{}_{}_before_after.png", k + 1, s.a, s.b)), w * 2 + 8, hh, &img);
        println!("seam {} <-> {} class {} dE before {:.2}", s.a, s.b, s.class, harmonize::delta_e(s.ma, s.mb));
    }
    assert!(after.de_mean <= before.de_mean);
    let _ = read_rgba_bsq;
}

/// Full `build_layer_with` (grid reuse, harmonise, seams on corrected pixels, Rust COG) of a real
/// block into the scratch dir, with and without harmonisation; prints the stage timings.
#[test]
#[ignore]
fn harmonize_real_layer_build() {
    let block = PathBuf::from(std::env::var("HARM_BLOCK").unwrap_or_else(|_| "/Volumes/Asher 2TB/histopo-work/blocks/hawaii_v2/aois/hawaii_v2_w15800_2100".into()));
    let out = PathBuf::from(std::env::var("HARM_OUT").unwrap_or_else(|_| "/private/tmp/claude-503/-Users-Asher-Desktop-T---osaic/01c4c87d-d35f-495d-b542-ed93890f551d/scratchpad/tone".into()));
    let plan: histopo_core::Plan = serde_json::from_str(&std::fs::read_to_string(block.join("plan.json")).unwrap()).unwrap();
    let mut sheets: Vec<ClippedSheet> = Vec::new();
    for id in &plan.layers[0].sheets {
        let mut cs: ClippedSheet = serde_json::from_str(&std::fs::read_to_string(block.join(format!("clipped/24k/{id}.json"))).unwrap()).unwrap();
        cs.path = block.join(format!("clipped/24k/{id}.tif")).display().to_string();
        sheets.push(cs);
    }
    let gdal = histopo_core::Gdal::detect().unwrap();
    for harm in [false, true] {
        let cfg: histopo_core::Config = serde_json::from_value(serde_json::json!({
            "work_dir": "/unused", "aoi": {"name": "t", "geoid": "15003"},
            "bands": [{"name": "24k", "scales": [24000]}], "epochs": [{"name": "latest", "rule": "latest"}],
            "mosaic": {"jpeg_quality": 85, "harmonize": harm, "harmonize_max_offset": std::env::var("HARM_CAP").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(24.0)}
        }))
        .unwrap();
        let layout = histopo_core::Layout::new(out.join(format!("build_harm_{harm}")), "t");
        let t = Instant::now();
        histopo_mosaic::build_layer_with(&gdal, &cfg, &layout, "latest", "24k", &sheets, &plan.sheets).unwrap();
        println!("harmonize={harm}: layer build {:.1}s", t.elapsed().as_secs_f64());
        println!("{}", std::fs::read_to_string(layout.report("timing_latest_24k")).unwrap());
    }
}

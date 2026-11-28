//! Colour matching between scans. Each clipped sheet is sampled at low resolution and three
//! anchor colours are measured: paper (the brightest large colour cluster), ink (the darkest
//! 1% of pixels) and, when present, the woodland tint (the largest green cluster). Per layer,
//! targets are the median anchor over all sheets (or fixed values from `[mosaic.color]`), and
//! each sheet gets a per-channel piecewise-linear curve mapping its anchors onto the targets.
//! The curve is applied non-destructively as a VRT `<LUT>` on the sheet before gdalbuildvrt.

use anyhow::{Context, Result};
use histopo_core::{ClippedSheet, Gdal};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bump when the measurement or curve recipe changes.
pub const COLOR_VERSION: u32 = 4;

/// Long side of the sample image (px). Nearest-neighbour, so thin ink lines keep their colour.
const SAMPLE_PX: u32 = 1536;
/// A colour cluster must hold at least this share of the opaque pixels to count as a peak.
const PEAK_SHARE: f64 = 0.02;
/// Largest shift (per channel, per anchor) a curve may apply; beyond that the scan is treated
/// as unusual and the shift is capped.
const MAX_SHIFT: f64 = 70.0;

pub type Rgb = [f64; 3];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Anchors {
    pub paper: Rgb,
    pub ink: Rgb,
    /// Woodland (green) tint, if the sheet has enough of it.
    pub tint: Option<Rgb>,
    /// Opaque pixels sampled.
    pub samples: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetColor {
    pub scan_id: u64,
    pub anchors: Option<Anchors>,
    /// Per channel (r, g, b): the curve as (input, output) points. Empty = unchanged.
    pub curves: [Vec<(u8, u8)>; 3],
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerColor {
    pub epoch: String,
    pub band: String,
    pub target: Option<Anchors>,
    pub sheets: Vec<SheetColor>,
}

fn lum(c: &Rgb) -> f64 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

/// Green to yellow-green: much more green than blue, green not well below red. Excludes
/// water (blue), pinks/reds, browns and yellowed paper (too little chroma).
fn woodland(c: &Rgb) -> bool {
    c[1] - c[2] > 40.0 && c[1] >= c[0] - 15.0
}

fn dist2(a: &Rgb, b: &Rgb) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

/// Mean-shift refine of a colour towards the local density peak.
fn refine(px: &[[u8; 3]], mut c: Rgb, radius: f64) -> (Rgb, usize) {
    let mut n = 0;
    for _ in 0..4 {
        let mut sum = [0.0; 3];
        n = 0;
        for p in px {
            let q = [p[0] as f64, p[1] as f64, p[2] as f64];
            if dist2(&q, &c) <= radius * radius {
                for i in 0..3 {
                    sum[i] += q[i];
                }
                n += 1;
            }
        }
        if n == 0 {
            break;
        }
        c = [sum[0] / n as f64, sum[1] / n as f64, sum[2] / n as f64];
    }
    (c, n)
}

/// Measure the anchors of a set of opaque RGB pixels. None if there are too few pixels or no
/// plausible paper colour.
pub fn measure(px: &[[u8; 3]]) -> Option<Anchors> {
    if px.len() < 1000 {
        return None;
    }
    // Coarse 3-D histogram, 16 levels per channel.
    let mut hist = vec![0usize; 4096];
    for p in px {
        hist[((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4)] += 1;
    }
    let min = (px.len() as f64 * PEAK_SHARE) as usize;
    let centre = |i: usize| -> Rgb { [((i >> 8) * 16 + 8) as f64, (((i >> 4) & 15) * 16 + 8) as f64, ((i & 15) * 16 + 8) as f64] };
    let peaks: Vec<(Rgb, usize)> = (0..4096).filter(|&i| hist[i] >= min).map(|i| (centre(i), hist[i])).collect();

    // Paper: the brightest peak.
    let paper0 = peaks.iter().map(|p| p.0).max_by(|a, b| lum(a).total_cmp(&lum(b)))?;
    let (paper, _) = refine(px, paper0, 20.0);
    if lum(&paper) < 140.0 {
        return None;
    }

    // Ink: mean of the darkest 1%.
    let mut ls: Vec<(f64, usize)> = px.iter().enumerate().map(|(i, p)| (lum(&[p[0] as f64, p[1] as f64, p[2] as f64]), i)).collect();
    let k = (px.len() / 100).max(1);
    ls.select_nth_unstable_by(k - 1, |a, b| a.0.total_cmp(&b.0));
    let mut ink = [0.0; 3];
    for &(_, i) in &ls[..k] {
        for c in 0..3 {
            ink[c] += px[i][c] as f64 / k as f64;
        }
    }

    // Tint: largest woodland-coloured peak (green to yellow-green; old scans and inks drift
    // towards yellow) that is not the paper.
    let tint = peaks
        .iter()
        .filter(|(c, _)| woodland(c) && dist2(c, &paper) > 400.0 && lum(c) > lum(&ink) + 40.0)
        .max_by_key(|p| p.1)
        .map(|p| refine(px, p.0, 16.0))
        .filter(|(c, n)| *n >= min && woodland(c) && dist2(c, &paper) > 300.0)
        .map(|(c, _)| c);

    Some(Anchors { paper, ink, tint, samples: px.len() })
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Layer target: channel-wise median of every sheet's anchors, with fixed overrides.
pub fn target(all: &[&Anchors], paper: Option<[u8; 3]>, ink: Option<[u8; 3]>) -> Option<Anchors> {
    if all.is_empty() {
        return None;
    }
    let med = |f: &dyn Fn(&Anchors) -> Option<Rgb>| -> Option<Rgb> {
        let v: Vec<Rgb> = all.iter().filter_map(|a| f(a)).collect();
        (!v.is_empty()).then(|| [0, 1, 2].map(|c| median(v.iter().map(|x| x[c]).collect())))
    };
    let fixed = |o: Option<[u8; 3]>| o.map(|c| c.map(|v| v as f64));
    Some(Anchors {
        paper: fixed(paper).or_else(|| med(&|a| Some(a.paper)))?,
        ink: fixed(ink).or_else(|| med(&|a| Some(a.ink)))?,
        tint: med(&|a| a.tint),
        samples: all.iter().map(|a| a.samples).sum(),
    })
}

/// Per-channel curve mapping `src` anchors onto `dst` anchors.
pub fn curves(src: &Anchors, dst: &Anchors) -> [Vec<(u8, u8)>; 3] {
    [0, 1, 2].map(|c| {
        let cap = |s: f64, d: f64| s + (d - s).clamp(-MAX_SHIFT, MAX_SHIFT);
        let (si, di) = (src.ink[c], cap(src.ink[c], dst.ink[c]));
        let (sp, dp) = (src.paper[c], cap(src.paper[c], dst.paper[c]));
        if sp - si < 40.0 || dp <= di {
            return Vec::new(); // degenerate: leave the channel alone
        }
        let mut pts: Vec<(f64, f64)> = vec![(0.0, 0.0), (si, di)];
        if let (Some(st), Some(dt)) = (src.tint, dst.tint) {
            let (st, dt) = (st[c], cap(st[c], dt[c]));
            if st > si + 8.0 && st < sp - 8.0 && dt > di + 4.0 && dt < dp - 4.0 {
                pts.push((st, dt));
            }
        }
        pts.push((sp, dp));
        pts.push((255.0, (dp + (255.0 - sp)).min(255.0)));
        let mut out: Vec<(u8, u8)> = Vec::new();
        for (x, y) in pts {
            let (x, y) = (x.round().clamp(0.0, 255.0) as u8, y.round().clamp(0.0, 255.0) as u8);
            match out.last() {
                Some(&(px, py)) if x <= px => {
                    // keep x strictly increasing; keep y monotonic
                    if x == px && y > py {
                        out.pop();
                        out.push((x, y));
                    }
                }
                Some(&(_, py)) => out.push((x, y.max(py))),
                None => out.push((x, y)),
            }
        }
        if out.iter().all(|&(x, y)| x == y) {
            Vec::new()
        } else {
            out
        }
    })
}

/// Read a sheet's opaque pixels at sample resolution.
pub fn sample(gdal: &Gdal, path: &Path, tmp_dir: &Path) -> Result<Vec<[u8; 3]>> {
    let info = gdal.info_json(path)?;
    let (w, h) = (info["size"][0].as_u64().unwrap_or(0) as f64, info["size"][1].as_u64().unwrap_or(0) as f64);
    let bands = info["bands"].as_array().map(|b| b.len()).unwrap_or(0);
    anyhow::ensure!(w > 0.0 && h > 0.0 && bands >= 3, "unexpected raster {}x{} with {bands} bands", w, h);
    let scale = (SAMPLE_PX as f64 / w.max(h)).min(1.0);
    let (sw, sh) = (((w * scale).round() as usize).max(1), ((h * scale).round() as usize).max(1));
    std::fs::create_dir_all(tmp_dir)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("sheet");
    let out = tmp_dir.join(format!("{stem}.sample.bin"));
    let (sw_s, sh_s) = (sw.to_string(), sh.to_string());
    let mut args: Vec<std::ffi::OsString> = ["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-ot", "Byte", "-r", "nearest", "-outsize", &sw_s, &sh_s].iter().map(Into::into).collect();
    for b in 1..=bands.min(4) {
        args.push("-b".into());
        args.push(b.to_string().into());
    }
    args.push(path.as_os_str().to_owned());
    args.push(out.as_os_str().to_owned());
    gdal.run("gdal_translate", &args).with_context(|| format!("sampling {}", path.display()))?;
    let raw = std::fs::read(&out);
    for ext in ["", ".hdr", ".aux.xml"] {
        let _ = std::fs::remove_file(PathBuf::from(format!("{}{ext}", out.display())));
    }
    let _ = std::fs::remove_file(out.with_extension("hdr"));
    let raw = raw?;
    let n = sw * sh;
    let nb = bands.min(4);
    anyhow::ensure!(raw.len() >= n * nb, "short sample read");
    // ENVI default interleave is BSQ.
    Ok((0..n).filter(|&i| nb < 4 || raw[3 * n + i] == 255).map(|i| [raw[i], raw[n + i], raw[2 * n + i]]).collect())
}

fn lut(curve: &[(u8, u8)]) -> String {
    curve.iter().map(|(x, y)| format!("{x}:{y}")).collect::<Vec<_>>().join(",")
}

/// Write a VRT for `sheet` with the curves applied to bands 1-3 (alpha untouched). Returns the
/// VRT path, or the sheet path itself when no channel changes.
pub fn write_vrt(gdal: &Gdal, sheet: &ClippedSheet, curves: &[Vec<(u8, u8)>; 3], dir: &Path) -> Result<PathBuf> {
    if curves.iter().all(|c| c.is_empty()) {
        return Ok(PathBuf::from(&sheet.path));
    }
    std::fs::create_dir_all(dir)?;
    let vrt = dir.join(format!("{}.vrt", sheet.scan_id));
    let args: Vec<std::ffi::OsString> = vec!["-q".into(), "-of".into(), "VRT".into(), sheet.path.clone().into(), vrt.as_os_str().to_owned()];
    gdal.run("gdal_translate", &args).with_context(|| format!("VRT for sheet {}", sheet.scan_id))?;
    let xml = std::fs::read_to_string(&vrt)?;
    let mut parts: Vec<String> = xml.split("<VRTRasterBand").map(str::to_string).collect();
    for (b, curve) in curves.iter().enumerate() {
        let Some(part) = parts.get_mut(b + 1) else { break };
        if curve.is_empty() {
            continue;
        }
        anyhow::ensure!(part.contains("<SimpleSource>"), "unexpected VRT layout for sheet {}", sheet.scan_id);
        *part = part.replacen("<SimpleSource>", "<ComplexSource>", 1).replacen("</SimpleSource>", &format!("  <LUT>{}</LUT>\n    </ComplexSource>", lut(curve)), 1);
    }
    std::fs::write(&vrt, parts.join("<VRTRasterBand"))?;
    Ok(vrt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth(paper: [u8; 3], ink: [u8; 3], tint: [u8; 3]) -> Vec<[u8; 3]> {
        let mut v = Vec::new();
        for i in 0..10_000 {
            v.push(match i % 20 {
                0 => ink,
                1..=6 => tint,
                _ => paper,
            });
        }
        v
    }

    #[test]
    fn measures_anchors() {
        let a = measure(&synth([235, 225, 200], [40, 35, 30], [190, 220, 170])).unwrap();
        assert!(dist2(&a.paper, &[235.0, 225.0, 200.0]) < 1.0);
        assert!(dist2(&a.ink, &[40.0, 35.0, 30.0]) < 1.0);
        assert!(dist2(&a.tint.unwrap(), &[190.0, 220.0, 170.0]) < 1.0);
    }

    #[test]
    fn curve_maps_anchors_to_target() {
        let a = measure(&synth([235, 225, 200], [40, 35, 30], [190, 220, 170])).unwrap();
        let b = measure(&synth([250, 248, 240], [20, 20, 20], [200, 230, 190])).unwrap();
        let t = target(&[&a, &b], None, None).unwrap();
        let c = curves(&a, &t);
        let eval = |curve: &Vec<(u8, u8)>, x: f64| -> f64 {
            for w in curve.windows(2) {
                let ((x0, y0), (x1, y1)) = ((w[0].0 as f64, w[0].1 as f64), (w[1].0 as f64, w[1].1 as f64));
                if x >= x0 && x <= x1 {
                    return y0 + (y1 - y0) * (x - x0) / (x1 - x0);
                }
            }
            x
        };
        for ch in 0..3 {
            assert!((eval(&c[ch], a.paper[ch]) - t.paper[ch]).abs() <= 1.0, "paper ch{ch}");
            assert!((eval(&c[ch], a.ink[ch]) - t.ink[ch]).abs() <= 1.0, "ink ch{ch}");
            assert!(c[ch].windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1), "monotonic ch{ch}");
        }
        // identical sheets: no change
        assert!(curves(&a, &a).iter().all(|c| c.is_empty()));
    }

    #[test]
    fn rejects_dark_or_tiny_samples() {
        assert!(measure(&[[10, 10, 10]; 500]).is_none());
        assert!(measure(&vec![[60, 60, 60]; 5000]).is_none());
    }
}

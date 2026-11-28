//! Colour matching between scans. Each clipped sheet is sampled at low resolution and three
//! anchor colours are measured: paper (the brightest large colour cluster), ink (the darkest
//! 1% of pixels) and, when present, the woodland tint (the largest green cluster) and water
//! fill (modal cyan/blue colour). Per layer,
//! targets are the median anchor over all sheets (or fixed values from `[mosaic.color]`), and
//! each sheet gets an affine 3x3+offset colour matrix (ridge least squares, paper weighted
//! most) mapping its anchors onto the targets. Cross-channel terms correct hue casts such as
//! yellowed scans, which per-channel curves cannot. The matrix is applied non-destructively as
//! a VRT derived band on the sheet before gdalbuildvrt.

use anyhow::{Context, Result};
use histopo_core::{ClippedSheet, Gdal};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bump when the measurement or curve recipe changes.
pub const COLOR_VERSION: u32 = 10;

/// Long side of the sample image (px). Nearest-neighbour, so thin ink lines keep their colour.
const SAMPLE_PX: u32 = 1536;
/// A colour cluster must hold at least this share of the opaque pixels to count as a peak.
const PEAK_SHARE: f64 = 0.02;
/// Largest shift (per channel, per anchor) a curve may apply; beyond that the scan is treated
/// as unusual and the shift is capped.
const MAX_SHIFT: f64 = 70.0;
/// Share of opaque pixels that must be water-coloured for a water anchor.
const WATER_SHARE: f64 = 0.001;

pub type Rgb = [f64; 3];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Anchors {
    pub paper: Rgb,
    pub ink: Rgb,
    /// Woodland (green) tint, if the sheet has enough of it.
    pub tint: Option<Rgb>,
    /// Water (light cyan/blue fill), if the sheet has enough of it.
    #[serde(default)]
    pub water: Option<Rgb>,
    /// Opaque pixels sampled.
    pub samples: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetColor {
    pub scan_id: u64,
    pub anchors: Option<Anchors>,
    /// Affine colour transform applied to the sheet (None = unchanged).
    #[serde(default)]
    pub matrix: Option<Matrix>,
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

/// Water fill: clearly more blue and green than red, and light (not ink, line work or dark
/// blue-green print).
fn is_water(c: &Rgb) -> bool {
    c[2] - c[0] > 20.0 && c[1] - c[0] > 20.0 && lum(c) > 170.0
}

fn chroma(c: &Rgb) -> f64 {
    c.iter().cloned().fold(f64::MIN, f64::max) - c.iter().cloned().fold(f64::MAX, f64::min)
}

/// Pale woodland green: the brightest large cluster on mostly forested sheets.
fn pale_green(c: &Rgb) -> bool {
    c[1] - c[0] > 10.0 && c[1] - c[2] > 40.0
}

/// Plausible paper peak: near neutral (yellowed paper allowed: red ~ green, blue lower), not
/// pale woodland green.
fn paper_like(c: &Rgb) -> bool {
    chroma(c) < 70.0 && !pale_green(c)
}

/// Fallback paper when no histogram peak qualifies (noisy scans spread paper over many bins,
/// or strongly yellowed paper): median of the brightest 5% of pixels. Yellowing up to a
/// chroma of 90 is accepted here, since that is exactly what the correction should remove.
fn paper_fallback(px: &[[u8; 3]]) -> Option<Rgb> {
    let mut ls: Vec<(f64, usize)> = px.iter().enumerate().map(|(i, p)| (lum(&[p[0] as f64, p[1] as f64, p[2] as f64]), i)).collect();
    let k = (px.len() / 20).max(1);
    let n = ls.len();
    ls.select_nth_unstable_by(n - k, |a, b| a.0.total_cmp(&b.0));
    let top = &ls[n - k..];
    let c = [0, 1, 2].map(|ch| median(top.iter().map(|&(_, i)| px[i][ch] as f64).collect()));
    let (c, _) = refine(px, c, 20.0);
    (chroma(&c) < 90.0 && !pale_green(&c)).then_some(c)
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

    // Paper: the brightest paper-like peak, else the bright-pixel fallback.
    let peak = peaks.iter().map(|p| p.0).filter(paper_like).max_by(|a, b| lum(a).total_cmp(&lum(b))).map(|c| refine(px, c, 20.0).0).filter(paper_like);
    let paper = peak.or_else(|| paper_fallback(px))?;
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

    // Water: modal colour (5-bit bins) of the cyan/blue pixels well above ink.
    let wet: Vec<&[u8; 3]> = px.iter().filter(|p| is_water(&[p[0] as f64, p[1] as f64, p[2] as f64])).collect();
    let water = (wet.len() as f64 >= px.len() as f64 * WATER_SHARE).then(|| {
        let key = |p: &[u8; 3]| ((p[0] as usize >> 3) << 10) | ((p[1] as usize >> 3) << 5) | (p[2] as usize >> 3);
        let mut h = vec![0usize; 1 << 15];
        for p in &wet {
            h[key(p)] += 1;
        }
        let mode = (0..h.len()).max_by_key(|&i| h[i]).unwrap_or(0);
        let mut sum = [0.0; 3];
        let mut n = 0.0;
        for p in wet.iter().filter(|p| key(p) == mode) {
            for c in 0..3 {
                sum[c] += p[c] as f64;
            }
            n += 1.0;
        }
        sum.map(|v| v / n)
    });

    Some(Anchors { paper, ink, tint, water, samples: px.len() })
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
pub fn target(all: &[&Anchors], cfg: &histopo_core::config::ColorConfig) -> Option<Anchors> {
    if all.is_empty() {
        return None;
    }
    let med = |f: &dyn Fn(&Anchors) -> Option<Rgb>| -> Option<Rgb> {
        let v: Vec<Rgb> = all.iter().filter_map(|a| f(a)).collect();
        (!v.is_empty()).then(|| [0, 1, 2].map(|c| median(v.iter().map(|x| x[c]).collect())))
    };
    let fixed = |o: Option<[u8; 3]>| o.map(|c| c.map(|v| v as f64));
    Some(Anchors {
        paper: fixed(cfg.paper).or_else(|| med(&|a| Some(a.paper)))?,
        ink: fixed(cfg.ink).or_else(|| med(&|a| Some(a.ink)))?,
        tint: fixed(cfg.tint).or_else(|| med(&|a| a.tint)),
        water: fixed(cfg.water).or_else(|| med(&|a| a.water)),
        samples: all.iter().map(|a| a.samples).sum(),
    })
}

/// Affine colour transform: `out[c] = m[c][0]*r + m[c][1]*g + m[c][2]*b + m[c][3]`, on 0..255.
pub type Matrix = [[f64; 4]; 3];

/// Pull of the full fit towards the per-channel base (ridge weight, in units of 0..1 colour).
const RIDGE: f64 = 0.02;
/// Anchor weights in the fit: paper (white balance) dominates, then woodland, then ink.
const W_PAPER: f64 = 8.0;
const W_TINT: f64 = 3.0;
const W_INK: f64 = 1.0;
const W_WATER: f64 = 2.0;
/// Tint / water anchors closer than this (RGB distance) to the sheet's paper are ignored: a
/// faintly cyan or green paper read as "water"/"tint" would force a huge gain onto a tiny
/// colour difference.
const ANCHOR_MIN_DIST: f64 = 35.0;
/// Per-channel gain limits of the base transform, and the smallest paper-ink spread used.
const GAIN: (f64, f64) = (0.6, 1.8);
const MIN_SPREAD: f64 = 30.0;
/// Largest change (0-255, any channel) the cross-channel part of the fit may make to a typical
/// map colour beyond what the per-channel base does. Larger fits are shrunk towards the base.
const MAX_TWIST: f64 = 80.0;
/// Typical map colours the twist limit is checked on: contour browns, road reds, urban pink,
/// revision purple, greys, orange, tan, line blue, magenta.
const PALETTE: [Rgb; 10] = [
    [170.0, 110.0, 70.0],
    [220.0, 80.0, 70.0],
    [240.0, 180.0, 180.0],
    [200.0, 150.0, 220.0],
    [128.0, 128.0, 128.0],
    [90.0, 90.0, 90.0],
    [230.0, 160.0, 100.0],
    [200.0, 170.0, 140.0],
    [60.0, 120.0, 200.0],
    [180.0, 60.0, 160.0],
];

fn solve4(mut a: [[f64; 4]; 4], mut b: [f64; 4]) -> Option<[f64; 4]> {
    for i in 0..4 {
        let p = (i..4).max_by(|&x, &y| a[x][i].abs().total_cmp(&a[y][i].abs()))?;
        if a[p][i].abs() < 1e-12 {
            return None;
        }
        a.swap(i, p);
        b.swap(i, p);
        for r in 0..4 {
            if r != i {
                let f = a[r][i] / a[i][i];
                for c in i..4 {
                    a[r][c] -= f * a[i][c];
                }
                b[r] -= f * b[i];
            }
        }
    }
    Some([0, 1, 2, 3].map(|i| b[i] / a[i][i]))
}

/// Per-channel white/black point: maps the sheet's paper and ink onto the targets with one
/// gain and offset per channel (cannot twist hues).
fn base(src: &Anchors, dst: &Anchors) -> Matrix {
    let mut m = [[0.0; 4]; 3];
    for (c, row) in m.iter_mut().enumerate() {
        let spread = (src.paper[c] - src.ink[c]).max(MIN_SPREAD);
        let g = ((dst.paper[c] - dst.ink[c]) / spread).clamp(GAIN.0, GAIN.1);
        row[c] = g;
        row[3] = dst.paper[c] - g * src.paper[c];
    }
    m
}

fn blend(a: &Matrix, b: &Matrix, t: f64) -> Matrix {
    let mut m = *a;
    for (r, row) in m.iter_mut().enumerate() {
        for (k, v) in row.iter_mut().enumerate() {
            *v += t * (b[r][k] - a[r][k]);
        }
    }
    m
}

fn twist(m: &Matrix, d: &Matrix) -> f64 {
    PALETTE.iter().flat_map(|p| {
        let (x, y) = (apply(m, p), apply(d, p));
        (0..3).map(move |c| (x[c] - y[c]).abs())
    })
    .fold(0.0, f64::max)
}

/// Per-sheet affine colour matrix mapping the sheet's anchors onto the layer targets. Built
/// in two steps: a per-channel white/black point from paper and ink (the base), then a full
/// 3x3+offset weighted ridge fit over all anchors pulled towards that base. Cross-channel
/// terms can fix hue casts that per-channel gains cannot (yellowed "file copy" scans have
/// woodland and paper almost equal in red and differ only in blue), but they are limited to
/// MAX_TWIST on typical map colours, so a fit driven by a few nearly collinear anchors cannot
/// push reds, browns or purples off scale. Tint target is blended by `tint_strength` (0..1).
/// None when the result is (near) identity.
pub fn matrix(src: &Anchors, dst: &Anchors, tint_strength: f64) -> Option<Matrix> {
    let d = base(src, dst);
    let mut pts: Vec<(Rgb, Rgb, f64)> = vec![(src.paper, dst.paper, W_PAPER), (src.ink, dst.ink, W_INK)];
    let apart = |c: &Rgb| dist2(c, &src.paper).sqrt() > ANCHOR_MIN_DIST;
    if let (Some(st), Some(dt)) = (src.tint, dst.tint) {
        if apart(&st) {
            let k = tint_strength.clamp(0.0, 1.0);
            pts.push((st, [0, 1, 2].map(|c| st[c] + (dt[c] - st[c]) * k), W_TINT));
        }
    }
    if let (Some(sw), Some(dw)) = (src.water, dst.water) {
        if apart(&sw) {
            pts.push((sw, dw, W_WATER));
        }
    }
    let mut full = [[0.0; 4]; 3];
    for (c, row) in full.iter_mut().enumerate() {
        let mut a = [[0.0; 4]; 4];
        let mut b = [0.0; 4];
        for (s, t, w) in &pts {
            let x = [s[0] / 255.0, s[1] / 255.0, s[2] / 255.0, 1.0];
            let y = t[c].clamp(-MAX_SHIFT + s[c], MAX_SHIFT + s[c]) / 255.0;
            for i in 0..4 {
                for j in 0..4 {
                    a[i][j] += w * x[i] * x[j];
                }
                b[i] += w * x[i] * y;
            }
        }
        let prior = [d[c][0], d[c][1], d[c][2], d[c][3] / 255.0];
        for i in 0..4 {
            a[i][i] += RIDGE;
            b[i] += RIDGE * prior[i];
        }
        let w = solve4(a, b)?;
        *row = [w[0], w[1], w[2], w[3] * 255.0];
    }
    let m = if twist(&full, &d) <= MAX_TWIST {
        full
    } else {
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..20 {
            let t = (lo + hi) / 2.0;
            if twist(&blend(&d, &full, t), &d) <= MAX_TWIST {
                lo = t;
            } else {
                hi = t;
            }
        }
        blend(&d, &full, lo)
    };
    let identity = m.iter().enumerate().all(|(c, r)| (0..3).all(|k| (r[k] - if k == c { 1.0 } else { 0.0 }).abs() < 0.002) && r[3].abs() < 0.5);
    (!identity).then_some(m)
}

/// Apply a matrix to one colour (clamped to 0..255).
pub fn apply(m: &Matrix, c: &Rgb) -> Rgb {
    [0, 1, 2].map(|o| (m[o][0] * c[0] + m[o][1] * c[1] + m[o][2] * c[2] + m[o][3]).clamp(0.0, 255.0))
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

/// Write a VRT for `sheet` with the colour matrix applied to bands 1-3 (alpha untouched):
/// each output band is a `sum` pixel function over three scaled sources (Float32 transfer,
/// rounded and clamped to Byte). Returns the sheet path itself when there is no matrix.
pub fn write_vrt(gdal: &Gdal, sheet: &ClippedSheet, m: Option<&Matrix>, dir: &Path) -> Result<PathBuf> {
    let Some(m) = m else { return Ok(PathBuf::from(&sheet.path)) };
    std::fs::create_dir_all(dir)?;
    let vrt = dir.join(format!("{}.vrt", sheet.scan_id));
    let args: Vec<std::ffi::OsString> = vec!["-q".into(), "-of".into(), "VRT".into(), sheet.path.clone().into(), vrt.as_os_str().to_owned()];
    gdal.run("gdal_translate", &args).with_context(|| format!("VRT for sheet {}", sheet.scan_id))?;
    let xml = std::fs::read_to_string(&vrt)?;
    let mut parts: Vec<String> = xml.split("<VRTRasterBand").map(str::to_string).collect();
    anyhow::ensure!(parts.len() >= 4, "VRT for sheet {} has fewer than 3 bands", sheet.scan_id);
    let inner = |part: &str| -> Option<String> {
        let a = part.find("<SimpleSource>")? + "<SimpleSource>".len();
        let b = part.find("</SimpleSource>")?;
        Some(part[a..b].to_string())
    };
    let srcs: Vec<String> = (1..=3).map(|b| inner(&parts[b])).collect::<Option<_>>().with_context(|| format!("unexpected VRT layout for sheet {}", sheet.scan_id))?;
    for c in 0..3 {
        let part = &parts[c + 1];
        let (a, b) = (part.find("<SimpleSource>").unwrap(), part.find("</SimpleSource>").unwrap() + "</SimpleSource>".len());
        let mut body = String::from("<PixelFunctionType>sum</PixelFunctionType>\n    <SourceTransferType>Float32</SourceTransferType>\n");
        for (k, src) in srcs.iter().enumerate() {
            let off = if k == 0 { m[c][3] } else { 0.0 };
            body.push_str(&format!("    <ComplexSource>{src}  <ScaleOffset>{off:.6}</ScaleOffset>\n      <ScaleRatio>{:.6}</ScaleRatio>\n    </ComplexSource>\n", m[c][k]));
        }
        let head_end = part.find('>').unwrap();
        let new = format!("{} subClass=\"VRTDerivedRasterBand\"{}{}{}", &part[..head_end], &part[head_end..a], body, &part[b..]);
        parts[c + 1] = new;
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
    fn matrix_maps_anchors_to_target() {
        let a = measure(&synth([235, 225, 200], [40, 35, 30], [190, 220, 170])).unwrap();
        let b = measure(&synth([250, 248, 240], [20, 20, 20], [200, 230, 190])).unwrap();
        let t = target(&[&a, &b], &Default::default()).unwrap();
        let m = matrix(&a, &t, 1.0).unwrap();
        assert!(dist2(&apply(&m, &a.paper), &t.paper) < 4.0, "paper");
        // tint is approached, not forced: the cross-channel twist is capped (MAX_TWIST)
        assert!(dist2(&apply(&m, &a.tint.unwrap()), &t.tint.unwrap()) < 100.0, "tint {:?}", apply(&m, &a.tint.unwrap()));
        assert!(dist2(&apply(&m, &a.ink), &t.ink) < 36.0, "ink");
        // identical sheets: no change
        assert!(matrix(&a, &a, 1.0).is_none());
    }

    #[test]
    fn matrix_fixes_yellow_cast() {
        // Campbell Junction 1950 file copy -> Putnam layer target (measured 2026-11-28).
        let src = Anchors { paper: [250.0, 249.0, 215.0], ink: [56.0, 46.0, 15.0], tint: Some([244.0, 244.0, 143.0]), water: Some([156.0, 211.0, 195.0]), samples: 1 };
        let dst = Anchors { paper: [250.0, 251.0, 244.0], ink: [65.0, 54.0, 34.0], tint: Some([224.0, 249.0, 177.0]), water: Some([189.0, 245.0, 243.0]), samples: 1 };
        let m = matrix(&src, &dst, 1.0).unwrap();
        // paper and ink exact; tint and water approached within the twist cap (MAX_TWIST)
        for (s, d, tol) in [(src.paper, dst.paper, 5.0), (src.ink, dst.ink, 8.0), (src.tint.unwrap(), dst.tint.unwrap(), 15.0), (src.water.unwrap(), dst.water.unwrap(), 35.0)] {
            assert!(dist2(&apply(&m, &s), &d) < tol * tol, "{s:?} -> {:?} vs {d:?}", apply(&m, &s));
        }
        // the yellow cast is reduced: woodland blue moves most of the way to target
        assert!(apply(&m, &src.tint.unwrap())[2] > 165.0);
    }

    #[test]
    fn near_paper_water_does_not_twist_colours() {
        // Bristol 2003 (measured 2026-11-28): "water" anchor is faintly cyan paper. The old
        // fit mapped red with 2.19R - 1.03G and pushed every red/brown/purple off scale.
        let src = Anchors { paper: [249.2, 251.0, 247.8], ink: [21.5, 20.4, 13.0], tint: Some([230.8, 250.0, 197.9]), water: Some([227.4, 253.3, 253.7]), samples: 1 };
        let dst = Anchors { paper: [250.0, 251.0, 244.0], ink: [65.0, 54.0, 34.0], tint: Some([224.0, 249.0, 177.0]), water: Some([188.0, 243.0, 244.0]), samples: 1 };
        let m = matrix(&src, &dst, 1.0).unwrap();
        assert!(dist2(&apply(&m, &src.paper), &dst.paper) < 16.0, "paper {:?}", apply(&m, &src.paper));
        let d = base(&src, &dst);
        assert!(twist(&m, &d) <= MAX_TWIST + 1e-6);
        for (r, row) in m.iter().enumerate() {
            for (k, v) in row[..3].iter().enumerate() {
                assert!(r == k || v.abs() < 0.4, "cross term m[{r}][{k}] = {v}");
            }
        }
    }

    #[test]
    fn green_cluster_is_not_paper() {
        // mostly forested sheet: pale woodland is the biggest bright cluster, paper is scarce
        let mut v = vec![[225u8, 249, 190]; 7000];
        v.extend(vec![[248u8, 250, 240]; 600]);
        v.extend(vec![[40u8, 40, 20]; 400]);
        let a = measure(&v).unwrap();
        assert!(dist2(&a.paper, &[248.0, 250.0, 240.0]) < 4.0, "paper {:?}", a.paper);
        // no paper-coloured cluster at all: unchanged rather than greens turned white
        let mut v = vec![[206u8, 238, 143]; 9000];
        v.extend(vec![[40u8, 40, 20]; 1000]);
        assert!(measure(&v).is_none());
    }

    #[test]
    fn noisy_scan_still_gets_paper() {
        // grainy scan: paper spread over many histogram bins (no 2% peak), yellowed
        let mut v = Vec::new();
        let mut seed = 7u32;
        for i in 0..20_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let n = |s: u32, k: u32| ((s >> (8 * k)) % 48) as i32 - 24;
            let base: [i32; 3] = if i % 10 < 7 { [226, 216, 160] } else if i % 10 < 9 { [150, 120, 90] } else { [40, 35, 25] };
            v.push([0, 1, 2].map(|c| (base[c] + n(seed, c as u32)).clamp(0, 255) as u8));
        }
        let a = measure(&v).expect("fallback paper");
        assert!(dist2(&a.paper, &[226.0, 216.0, 160.0]) < 400.0, "paper {:?}", a.paper);
    }

    #[test]
    fn rejects_dark_or_tiny_samples() {
        assert!(measure(&[[10, 10, 10]; 500]).is_none());
        assert!(measure(&vec![[60, 60, 60]; 5000]).is_none());
    }
}

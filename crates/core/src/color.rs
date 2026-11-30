//! Colour correction to a fixed standard: the colours of the USGS "Topographic Map Symbols"
//! sheet (white paper, black line work, woodland tint), not to the other sheets of a layer.
//! Applied in the clip stage, as the first step after cropping: the raw scan is sampled (centre
//! window, so collar and scanner border are excluded), paper, ink and woodland are measured, and
//! each sheet gets
//!   1. white balance: per-channel gains that make its paper neutral;
//!   2. woodland hue: a small capped cross-channel term moving its woodland tint towards the
//!      standard's (paper and ink stay fixed), so faded yellow or over-strong green woodland
//!      prints all read as one green;
//!   3. a brightness curve: paper -> standard white, ink -> standard black, slope 1 at paper
//!      so light tints keep their strength (perceptual, not a hard linear stretch).
//!
//! Steps 1-2 are one affine matrix, step 3 a 256-entry LUT; both are VRTs read by the clip
//! gdalwarp (no extra pass). Water is measured for the report only.

use anyhow::{Context, Result};
use crate::Gdal;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bump when the measurement or curve recipe changes.
pub const COLOR_VERSION: u32 = 19;

/// Long side of the sample image (px). Nearest-neighbour, so thin ink lines keep their colour.
const SAMPLE_PX: u32 = 1536;
/// A colour cluster must hold at least this share of the opaque pixels to count as a peak.
const PEAK_SHARE: f64 = 0.02;
/// Share of opaque pixels that must be water-coloured for a water anchor.
const WATER_SHARE: f64 = 0.001;
/// Minimum share of the sample for the sparse-paper cluster (forested sheets).
const SPARSE_SHARE: f64 = 0.003;
/// Minimum share of woodland-coloured pixels for the scattered-woodland tint.
const TINT_SPARSE_SHARE: f64 = 0.005;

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SheetColor {
    pub scan_id: u64,
    pub anchors: Option<Anchors>,
    /// Affine colour transform applied to the sheet (None = unchanged).
    #[serde(default)]
    pub matrix: Option<Matrix>,
    /// Brightness curve applied after the matrix (None = none).
    #[serde(default)]
    pub curve: Option<Curve>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerColor {
    pub epoch: String,
    pub band: String,
    /// The fixed standard every sheet was corrected to.
    pub standard: Standard,
    pub sheets: Vec<SheetColor>,
}

/// Target colours: paper white and line-work black of the USGS symbol sheet (sampled from
/// the published PDF: paper 255,255,255; black 35,31,32).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Standard {
    pub paper: Rgb,
    pub ink: Rgb,
}

pub const USGS_STANDARD: Standard = Standard { paper: [255.0, 255.0, 255.0], ink: [35.0, 31.0, 32.0] };

impl Standard {
    /// The USGS standard with optional overrides from `[mosaic.color]`.
    pub fn from_config(cfg: &crate::config::ColorConfig) -> Standard {
        let f = |o: Option<[u8; 3]>, d: Rgb| o.map(|c| c.map(|v| v as f64)).unwrap_or(d);
        Standard { paper: f(cfg.paper, USGS_STANDARD.paper), ink: f(cfg.ink, USGS_STANDARD.ink) }
    }
}

fn lum(c: &Rgb) -> f64 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

/// Green to yellow-green: much more green than blue, green not well below red. Excludes
/// water (blue), pinks/reds, browns and yellowed paper (too little chroma).
fn woodland(c: &Rgb) -> bool {
    c[1] - c[2] > 40.0 && c[1] >= c[0] - 15.0
}

/// Any woodland shade after white balance: green clearly above blue and not below red
/// (looser than `woodland`, which picks the anchor peak).
fn woodland_like(c: &Rgb) -> bool {
    c[1] - c[2] > 20.0 && c[1] >= c[0] - 5.0 && lum(c) > 120.0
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
    chroma(c) < 70.0 && !pale_green(c) && !cyan(c)
}

/// Lake / water fill tone: red clearly below both green and blue (paper never is).
fn cyan(c: &Rgb) -> bool {
    c[1] - c[0] > 20.0 && c[2] - c[0] > 20.0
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
    (chroma(&c) < 90.0 && !pale_green(&c) && !cyan(&c)).then_some(c)
}

/// Paper on mostly forested sheets, where paper (clearings, roads) is under `PEAK_SHARE`
/// and the bright-pixel fallback lands in pale woodland: the brightest cluster of
/// paper-like pixels holding at least `SPARSE_SHARE` of the sample, refined over those
/// pixels only so it cannot drift into the green.
fn paper_sparse(px: &[[u8; 3]]) -> Option<Rgb> {
    let cand: Vec<[u8; 3]> = px
        .iter()
        .copied()
        .filter(|p| {
            let c = [p[0] as f64, p[1] as f64, p[2] as f64];
            lum(&c) > 150.0 && paper_like(&c)
        })
        .collect();
    let min = ((px.len() as f64 * SPARSE_SHARE) as usize).max(20);
    if cand.len() < min {
        return None;
    }
    let mut hist = vec![0usize; 4096];
    for p in &cand {
        hist[((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4)] += 1;
    }
    let centre = |i: usize| -> Rgb { [((i >> 8) * 16 + 8) as f64, (((i >> 4) & 15) * 16 + 8) as f64, ((i & 15) * 16 + 8) as f64] };
    let best = (0..4096).filter(|&i| hist[i] >= min).map(centre).filter(paper_like).max_by(|a, b| lum(a).total_cmp(&lum(b)))?;
    let (c, n) = refine(&cand, best, 20.0);
    (n >= min && paper_like(&c)).then_some(c)
}

/// Woodland tint on sheets with scattered woodland (no single histogram bin reaches
/// `PEAK_SHARE`, typically saturated green patches): the modal colour of the woodland
/// pixels that are clearly greener than the sheet's own paper (so a yellowed paper cast does
/// not count), refined over those pixels only.
fn tint_sparse(px: &[[u8; 3]], paper: &Rgb, ink: &Rgb) -> Option<Rgb> {
    let pgb = paper[1] - paper[2];
    let cand: Vec<[u8; 3]> = px
        .iter()
        .copied()
        .filter(|p| {
            let c = [p[0] as f64, p[1] as f64, p[2] as f64];
            woodland(&c) && c[1] - c[2] > pgb + 25.0 && dist2(&c, paper) > 400.0 && lum(&c) > lum(ink) + 40.0
        })
        .collect();
    let min = ((px.len() as f64 * TINT_SPARSE_SHARE) as usize).max(20);
    if cand.len() < min {
        return None;
    }
    let mut hist = vec![0usize; 4096];
    for p in &cand {
        hist[((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4)] += 1;
    }
    let bin = (0..4096).max_by_key(|&i| hist[i])?;
    let start = [((bin >> 8) * 16 + 8) as f64, (((bin >> 4) & 15) * 16 + 8) as f64, ((bin & 15) * 16 + 8) as f64];
    let (c, n) = refine(&cand, start, 16.0);
    (n * 4 >= min && woodland(&c) && dist2(&c, paper) > 300.0).then_some(c)
}

fn dist2(a: &Rgb, b: &Rgb) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

/// Mean-shift refine of a colour towards the local density peak (uniformly strided above 100k px).
fn refine(px: &[[u8; 3]], mut c: Rgb, radius: f64) -> (Rgb, usize) {
    let step = (px.len() / 100_000).max(1);
    let mut n = 0;
    for _ in 0..4 {
        let mut sum = [0.0; 3];
        n = 0;
        for p in px.iter().step_by(step) {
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
    (c, n * step)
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
    let peak = peaks.iter().map(|p| p.0).filter(|c| paper_like(c) && lum(c) >= 140.0).max_by(|a, b| lum(a).total_cmp(&lum(b))).map(|c| refine(px, c, 20.0).0).filter(|c| paper_like(c) && lum(c) >= 140.0);
    let paper = peak.or_else(|| paper_fallback(px)).or_else(|| paper_sparse(px))?;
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
        .map(|(c, _)| c)
        .or_else(|| tint_sparse(px, &paper, &ink));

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

/// Affine colour transform: `out[c] = m[c][0]*r + m[c][1]*g + m[c][2]*b + m[c][3]`, on 0..255.
/// The standard correction only uses the diagonal (one gain + offset per channel).
pub type Matrix = [[f64; 4]; 3];

/// White-balance gain limits per channel and the overall level-stretch limits.
const WB_GAIN: (f64, f64) = (0.7, 1.5);
const STRETCH: (f64, f64) = (0.8, 2.0);
/// Smallest paper-ink luminance spread for which the curve is set (else white balance only).
const MIN_SPREAD: f64 = 60.0;
/// Largest per-channel move of the woodland tint towards the standard (levels).
const MAX_TINT_SHIFT: f64 = 110.0;
/// The 99th percentile move of any sampled colour by the tint step may be at most this
/// multiple of the tint's own move (keeps browns and reds from being dragged along; water is
/// held fixed exactly).
const TINT_SPILL: f64 = 1.0;
/// Woodland closer than this to paper (RGB distance) carries no usable hue: no tint step.
const TINT_MIN_DIST: f64 = 25.0;

/// Woodland tint of the USGS symbol sheet (sampled from the published PDF).
pub const USGS_WOODLAND: Rgb = [236.0, 245.0, 233.0];

/// Woodland target from `[mosaic.color]`: `tint` if set, else the symbol sheet's woodland
/// with its depth below white scaled by `tint_strength` (0 = no woodland step).
pub fn woodland_target(cfg: &crate::config::ColorConfig) -> Option<Rgb> {
    if let Some(t) = cfg.tint {
        return Some(t.map(|v| v as f64));
    }
    (cfg.tint_strength > 0.0).then(|| USGS_WOODLAND.map(|v| 255.0 - cfg.tint_strength * (255.0 - v)))
}

/// Brightness curve on each (white-balanced) channel: with deficit d = `lp` - v below paper,
/// out = white - (d + k*d^2). Slope 1 at paper (light tints keep their strength), steeper
/// towards the ink, which lands on the standard black.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Curve {
    pub lp: f64,
    pub k: f64,
    pub white: f64,
}

impl Curve {
    pub fn eval(&self, v: f64) -> f64 {
        let d = self.lp - v;
        if d <= 0.0 {
            return (self.white - d).clamp(0.0, 255.0); // brighter than paper: plain shift
        }
        (self.white - (d + self.k * d * d)).clamp(0.0, 255.0)
    }
    /// Deficit before the curve that gives deficit `t` after it.
    fn inverse_deficit(&self, t: f64) -> f64 {
        if self.k.abs() < 1e-9 {
            t
        } else {
            ((1.0 + 4.0 * self.k * t).max(0.0).sqrt() - 1.0) / (2.0 * self.k)
        }
    }
    pub fn lut(&self) -> [u8; 256] {
        std::array::from_fn(|i| self.eval(i as f64).round() as u8)
    }
}

/// The correction of one sheet: a linear step (white balance gains, plus a small cross-channel
/// term that moves the woodland tint towards the standard's hue while keeping paper and ink
/// fixed), then the brightness curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Correction {
    pub matrix: Matrix,
    pub curve: Option<Curve>,
    /// Share of the woodland step applied after the spill cap (None = no woodland step).
    pub tint_scale: Option<f64>,
}

impl Correction {
    pub fn apply(&self, c: &Rgb) -> Rgb {
        let m = apply(&self.matrix, c);
        match &self.curve {
            Some(cv) => m.map(|v| cv.eval(v)),
            None => m,
        }
    }
    fn is_diagonal(&self) -> bool {
        (0..3).all(|o| (0..3).all(|i| o == i || self.matrix[o][i] == 0.0))
    }
}

/// The correction for one sheet, to the fixed standard:
///   1. white balance: paper -> neutral grey of the same luminance (per-channel gains);
///   2. woodland hue: when the sheet has a woodland tint, the smallest cross-channel change
///      (paper and ink stay put) that moves it towards the standard woodland (`tint_strength`
///      x the symbol sheet's tint depth), capped;
///   3. brightness curve: paper -> standard white, ink -> standard black luminance.
///
/// `px` are the sampled pixels (used to cap the tint step). None when (near) identity.
pub fn fix(a: &Anchors, std: &Standard, woodland: Option<Rgb>, px: &[[u8; 3]]) -> Option<Correction> {
    let lp = lum(&a.paper);
    let g = a.paper.map(|p| (lp / p.max(1.0)).clamp(WB_GAIN.0, WB_GAIN.1));
    let wb = |c: &Rgb| [0, 1, 2].map(|i| c[i] * g[i]);
    let ink_b = wb(&a.ink);
    let lk = lum(&ink_b);
    let (w, b) = (lum(&std.paper), lum(&std.ink));
    let spread = lp - lk;
    // a faint print (no real black) is darkened at most 2x (STRETCH), not forced to black
    let curve = if spread >= MIN_SPREAD {
        // d + k d^2 = w - b at d = spread; keep the curve monotonic (k > -1/(2*spread))
        let target = (w - b).clamp(STRETCH.0 * spread, STRETCH.1 * spread);
        let k = ((target - spread) / (spread * spread)).max(-0.45 / spread);
        Curve { lp, k, white: w }
    } else {
        Curve { lp, k: 0.0, white: w }
    };
    let mut m = [[0.0; 4]; 3];
    for c in 0..3 {
        m[c][c] = g[c];
    }
    let mut tint_scale = None;
    if let (Some(t), Some(wood)) = (a.tint, woodland) {
        let tb = wb(&t);
        let paper_b = [lp; 3];
        if dist2(&tb, &paper_b).sqrt() >= TINT_MIN_DIST {
            // target before the curve: same deficit-after-curve as the standard woodland
            let goal = [0, 1, 2].map(|c| lp - curve.inverse_deficit(w - wood[c]));
            let r = [0, 1, 2].map(|c| (goal[c] - tb[c]).clamp(-MAX_TINT_SHIFT, MAX_TINT_SHIFT));
            // rank-1 step: every channel c moves by r[c] * phi(x), with phi linear in x - paper,
            // phi = 0 on paper, ink (so on the whole neutral grey axis) and water (measured, or
            // a light cyan when the sheet has none), phi(tint) = 1
            let water_b = a.water.map(|w| wb(&w)).filter(|w| dist2(w, &paper_b).sqrt() >= TINT_MIN_DIST).unwrap_or([lp - 50.0, lp - 5.0, lp - 5.0]);
            let u = [0, 1, 2].map(|i| ink_b[i] - paper_b[i]);
            let q = [0, 1, 2].map(|i| water_b[i] - paper_b[i]);
            let v = [0, 1, 2].map(|i| tb[i] - paper_b[i]);
            let dot = |x: &Rgb, y: &Rgb| x[0] * y[0] + x[1] * y[1] + x[2] * y[2];
            let n = [u[1] * q[2] - u[2] * q[1], u[2] * q[0] - u[0] * q[2], u[0] * q[1] - u[1] * q[0]];
            let nv = dot(&n, &v);
            let mut delta = [[0.0; 4]; 3];
            // tint must stand clear of the ink-water plane (else phi blows up)
            let ok = nv.abs() > 0.05 * dot(&n, &n).sqrt() * dot(&v, &v).sqrt();
            if ok {
                let phi = n.map(|x| x / nv);
                let off = -dot(&phi, &paper_b);
                for c in 0..3 {
                    for k in 0..3 {
                        delta[c][k] = r[c] * phi[k];
                    }
                    delta[c][3] = r[c] * off;
                }
            }
            if ok {
                // cap the spill onto other colours (99th percentile of the sampled pixels)
                let tint_move = r.iter().fold(0.0f64, |m, v| m.max(v.abs())).max(1.0);
                // woodland-coloured pixels (any depth) are meant to move: only other colours count
                let mut moves: Vec<f64> = px
                    .iter()
                    .step_by((px.len() / 20_000).max(1))
                    .map(|p| wb(&[p[0] as f64, p[1] as f64, p[2] as f64]))
                    .filter(|x| !woodland_like(x))
                    .map(|x| {
                        (0..3).map(|c| (delta[c][0] * x[0] + delta[c][1] * x[1] + delta[c][2] * x[2] + delta[c][3]).abs()).fold(0.0, f64::max)
                    })
                    .collect();
                let p99 = if moves.is_empty() {
                    0.0
                } else {
                    let i = (moves.len() * 99 / 100).min(moves.len() - 1);
                    *moves.select_nth_unstable_by(i, f64::total_cmp).1
                };
                let scale = if p99 > TINT_SPILL * tint_move { TINT_SPILL * tint_move / p99 } else { 1.0 };
                // delta acts on white-balanced colours: fold the gains in
                for c in 0..3 {
                    for k in 0..3 {
                        m[c][k] += scale * delta[c][k] * g[k];
                    }
                    m[c][3] += scale * delta[c][3];
                }
                tint_scale = Some(scale);
            }
        }
    }
    let corr = Correction { matrix: m, curve: Some(curve), tint_scale };
    let identity = tint_scale.is_none() && (0..3).all(|c| (g[c] - 1.0).abs() < 0.002) && (curve.k * spread * spread).abs() < 0.5 && (w - lp).abs() < 0.5;
    (!identity).then_some(corr)
}

/// Apply a matrix to one colour (clamped to 0..255).
pub fn apply(m: &Matrix, c: &Rgb) -> Rgb {
    [0, 1, 2].map(|o| (m[o][0] * c[0] + m[o][1] * c[1] + m[o][2] * c[2] + m[o][3]).clamp(0.0, 255.0))
}

/// Read the centre window (`frac` of width and height) of a raster's first three bands at
/// sample resolution. The window keeps the map body and drops the collar and scanner border.
pub fn sample_window(gdal: &Gdal, path: &Path, frac: f64, tmp_dir: &Path) -> Result<Vec<[u8; 3]>> {
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff")) {
        if let Ok(px) = crate::raster::sample_rgb_window_u8(path, frac, SAMPLE_PX as usize) {
            return Ok(px);
        }
    }
    let info = gdal.info_json(path)?;
    sample_window_with_info(gdal, path, &info, frac, tmp_dir)
}

/// Same as `sample_window`, reusing an already-fetched `gdalinfo` JSON to avoid a duplicate subprocess.
pub fn sample_window_with_info(gdal: &Gdal, path: &Path, info: &serde_json::Value, frac: f64, tmp_dir: &Path) -> Result<Vec<[u8; 3]>> {
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff")) {
        if let Ok(px) = crate::raster::sample_rgb_window_u8(path, frac, SAMPLE_PX as usize) {
            return Ok(px);
        }
    }
    let (w, h) = (info["size"][0].as_u64().unwrap_or(0) as f64, info["size"][1].as_u64().unwrap_or(0) as f64);
    let bands = info["bands"].as_array().map(|b| b.len()).unwrap_or(0);
    anyhow::ensure!(w > 0.0 && h > 0.0 && bands >= 3, "unexpected raster {}x{} with {bands} bands", w, h);
    let (ww, wh) = ((w * frac).round(), (h * frac).round());
    let (x0, y0) = (((w - ww) / 2.0).round(), ((h - wh) / 2.0).round());
    let scale = (SAMPLE_PX as f64 / ww.max(wh)).min(1.0);
    let (sw, sh) = (((ww * scale).round() as usize).max(1), ((wh * scale).round() as usize).max(1));
    std::fs::create_dir_all(tmp_dir)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("sheet");
    let out = tmp_dir.join(format!("{stem}.sample.bin"));
    let mut args: Vec<std::ffi::OsString> = vec!["-q".into(), "-of".into(), "ENVI".into(), "-co".into(), "INTERLEAVE=BSQ".into(), "-ot".into(), "Byte".into(), "-r".into(), "nearest".into()];
    for v in ["-srcwin".to_string(), x0.to_string(), y0.to_string(), ww.to_string(), wh.to_string(), "-outsize".into(), sw.to_string(), sh.to_string()] {
        args.push(v.into());
    }
    for b in ["1", "2", "3"] {
        args.push("-b".into());
        args.push(b.into());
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
    anyhow::ensure!(raw.len() >= n * 3, "short sample read");
    // Drop pure black (scanner border / nodata) and pure white saturation is kept as paper.
    Ok((0..n).map(|i| [raw[i], raw[n + i], raw[2 * n + i]]).filter(|p| p[0] as u16 + p[1] as u16 + p[2] as u16 > 0).collect())
}

/// Write the correction as VRTs over `input` (first three bands): `<out>` stage 1 is the
/// linear step (VRT scale when diagonal, else derived bands summing the weighted channels),
/// then `out` applies the brightness curve as a per-band LUT. Byte output clamps to 0..255.
/// Returns `input` itself when `corr` is None.
pub fn write_vrt(gdal: &Gdal, input: &Path, corr: Option<&Correction>, out: &Path) -> Result<PathBuf> {
    let Some(corr) = corr else { return Ok(input.to_path_buf()) };
    let lin = out.with_extension("lin.vrt");
    let m = &corr.matrix;
    let mut args: Vec<std::ffi::OsString> = vec!["-q".into(), "-of".into(), "VRT".into(), "-ot".into(), "Byte".into()];
    for c in 0..3 {
        args.push("-b".into());
        args.push((c + 1).to_string().into());
    }
    if corr.is_diagonal() {
        for (c, row) in m.iter().enumerate() {
            // out = gain*in + offset, written as -scale_N src_min src_max dst_min dst_max
            args.push(format!("-scale_{}", c + 1).into());
            for v in [0.0, 255.0, row[3], row[c] * 255.0 + row[3]] {
                args.push(format!("{v:.6}").into());
            }
        }
    }
    args.push(input.as_os_str().to_owned());
    args.push(lin.as_os_str().to_owned());
    gdal.run("gdal_translate", &args).with_context(|| format!("colour VRT for {}", input.display()))?;
    if !corr.is_diagonal() {
        let xml = std::fs::read_to_string(&lin)?;
        let mut parts: Vec<String> = xml.split("<VRTRasterBand").map(str::to_string).collect();
        anyhow::ensure!(parts.len() == 4, "colour VRT for {} does not have 3 bands", input.display());
        let src = |part: &str| -> Option<(usize, usize, String)> {
            let a = part.find("<SimpleSource>")?;
            let b = part.find("</SimpleSource>")? + "</SimpleSource>".len();
            Some((a, b, part[a + "<SimpleSource>".len()..b - "</SimpleSource>".len()].to_string()))
        };
        let srcs: Vec<(usize, usize, String)> = (1..=3).map(|i| src(&parts[i])).collect::<Option<_>>().context("unexpected colour VRT layout")?;
        for c in 0..3 {
            let (a, b, _) = &srcs[c];
            let part = &parts[c + 1];
            let mut body = String::from("<PixelFunctionType>sum</PixelFunctionType>\n    <SourceTransferType>Float32</SourceTransferType>\n");
            for (k, (_, _, inner)) in srcs.iter().enumerate() {
                let off = if k == 0 { m[c][3] } else { 0.0 };
                body.push_str(&format!("    <ComplexSource>{inner}  <ScaleOffset>{off:.6}</ScaleOffset>\n      <ScaleRatio>{:.6}</ScaleRatio>\n    </ComplexSource>\n", m[c][k]));
            }
            let head_end = part.find('>').context("bad VRT band")?;
            parts[c + 1] = format!("{} subClass=\"VRTDerivedRasterBand\"{}{}{}", &part[..head_end], &part[head_end..*a], body, &part[*b..]);
        }
        std::fs::write(&lin, parts.join("<VRTRasterBand"))?;
    }
    let Some(curve) = &corr.curve else {
        std::fs::rename(&lin, out)?;
        return Ok(out.to_path_buf());
    };
    // Curve VRT written by hand: gdal_translate would flatten a VRT over a VRT, losing the
    // derived bands. Same dataset header (size, SRS, geotransform or GCPs), each band reads
    // the linear VRT's band through the LUT.
    let lin_xml = std::fs::read_to_string(&lin)?;
    let head = &lin_xml[..lin_xml.find("<VRTRasterBand").context("colour VRT has no bands")?];
    let attr = |name: &str| -> Option<String> {
        let i = head.find(&format!("{name}=\""))? + name.len() + 2;
        Some(head[i..i + head[i..].find('"')?].to_string())
    };
    let (w, h) = (attr("rasterXSize").context("VRT width")?, attr("rasterYSize").context("VRT height")?);
    let lut = curve.lut().iter().enumerate().map(|(i, v)| format!("{i}:{v}")).collect::<Vec<_>>().join(",");
    let lin_name = lin.file_name().and_then(|n| n.to_str()).context("VRT name")?;
    let mut xml = head.to_string();
    for (b, interp) in [(1, "Red"), (2, "Green"), (3, "Blue")] {
        xml.push_str(&format!(
            "<VRTRasterBand dataType=\"Byte\" band=\"{b}\">\n    <ColorInterp>{interp}</ColorInterp>\n    <ComplexSource>\n      <SourceFilename relativeToVRT=\"1\">{lin_name}</SourceFilename>\n      <SourceBand>{b}</SourceBand>\n      <SrcRect xOff=\"0\" yOff=\"0\" xSize=\"{w}\" ySize=\"{h}\" />\n      <DstRect xOff=\"0\" yOff=\"0\" xSize=\"{w}\" ySize=\"{h}\" />\n      <LUT>{lut}</LUT>\n    </ComplexSource>\n  </VRTRasterBand>\n  "
        ));
    }
    xml.push_str("</VRTDataset>\n");
    std::fs::write(out, xml)?;
    Ok(out.to_path_buf())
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
    fn yellowed_sheet_goes_to_white_paper_and_standard_black() {
        // Campbell Junction 1950 file copy (yellowed paper, warm ink), measured 2026-11-28
        let a = Anchors { paper: [250.0, 249.0, 215.0], ink: [56.0, 46.0, 15.0], tint: None, water: None, samples: 1 };
        let c = fix(&a, &USGS_STANDARD, None, &[]).unwrap();
        let p = c.apply(&a.paper);
        assert!(p.iter().all(|v| *v > 253.0), "paper {p:?}");
        let k = c.apply(&a.ink);
        assert!((lum(&k) - lum(&USGS_STANDARD.ink)).abs() < 4.0, "ink {k:?}");
        assert!(c.matrix[2][2] > c.matrix[0][0], "blue gain largest for yellow paper");
    }

    #[test]
    fn curve_keeps_light_tints_and_blackens_ink() {
        let a = Anchors { paper: [240.0, 240.0, 240.0], ink: [100.0, 100.0, 100.0], tint: None, water: None, samples: 1 };
        let c = fix(&a, &USGS_STANDARD, None, &[]).unwrap();
        // a light tone 20 below paper stays ~20 below white (a linear stretch would give ~32)
        let t = c.apply(&[220.0; 3]);
        assert!((255.0 - t[0] - 20.0).abs() < 4.0, "tint {t:?}");
        assert!(c.apply(&a.ink)[0] < 40.0);
        let mid = c.apply(&[130.0, 130.0, 130.0]);
        assert!((mid[0] - mid[1]).abs() < 0.5 && (mid[1] - mid[2]).abs() < 0.5, "grey stays grey {mid:?}");
        let lut = c.curve.unwrap().lut();
        assert!(lut.windows(2).all(|w| w[0] <= w[1]), "curve is monotonic");
        // an already-standard sheet is left alone
        let std = Anchors { paper: [255.0; 3], ink: [32.4; 3], tint: None, water: None, samples: 1 };
        assert!(fix(&std, &USGS_STANDARD, None, &[]).is_none());
    }

    #[test]
    fn faded_yellow_woodland_moves_towards_standard_green() {
        // Obey City 1950: yellowed paper, woodland faded to yellow (measured 2026-11-28)
        let a = Anchors { paper: [249.0, 249.0, 212.0], ink: [94.0, 89.0, 26.0], tint: Some([242.0, 241.0, 136.0]), water: None, samples: 1 };
        let px = synth([249, 249, 212], [94, 89, 26], [242, 241, 136]);
        let c = fix(&a, &USGS_STANDARD, Some(USGS_WOODLAND), &px).unwrap();
        let t = c.apply(&a.tint.unwrap());
        let plain = fix(&a, &USGS_STANDARD, None, &px).unwrap().apply(&a.tint.unwrap());
        assert!(t[2] > plain[2] + 20.0 && t[1] >= t[0], "woodland bluer/greener: {t:?} vs {plain:?}");
        // paper and ink unaffected by the woodland step
        assert!(c.apply(&a.paper).iter().all(|v| *v > 253.0), "paper {:?} m {:?}", c.apply(&a.paper), c.matrix);
        assert!((lum(&c.apply(&a.ink)) - lum(&fix(&a, &USGS_STANDARD, None, &px).unwrap().apply(&a.ink))).abs() < 1.0);
    }

    #[test]
    fn woodland_step_leaves_water_alone() {
        let a = Anchors { paper: [248.0, 249.0, 238.0], ink: [88.0, 102.0, 73.0], tint: Some([196.0, 220.0, 151.0]), water: Some([187.0, 243.0, 242.0]), samples: 1 };
        let px = synth([248, 249, 238], [88, 102, 73], [196, 220, 151]);
        let with = fix(&a, &USGS_STANDARD, Some(USGS_WOODLAND), &px).unwrap().apply(&a.water.unwrap());
        let without = fix(&a, &USGS_STANDARD, None, &px).unwrap().apply(&a.water.unwrap());
        assert!(dist2(&with, &without) < 4.0, "water {with:?} vs {without:?}");
    }

    #[test]
    fn faint_sheet_is_not_forced_to_black() {
        // Alpine (9476025): darkest 1% at ~180, no real black ink
        let a = Anchors { paper: [251.0, 250.0, 242.0], ink: [178.0, 184.0, 158.0], tint: None, water: None, samples: 1 };
        let c = fix(&a, &USGS_STANDARD, None, &[]).unwrap();
        let k = lum(&c.apply(&a.ink));
        assert!(k > 100.0 && k < 150.0, "{:?}", c.apply(&a.ink));
        assert!(c.apply(&a.paper).iter().all(|v| *v > 253.0));
    }

    #[test]
    fn lake_is_not_paper() {
        // Center Hill Dam: lake fill is the brightest big cluster
        let mut v = vec![[189u8, 240, 238]; 6000];
        v.extend(vec![[250u8, 250, 244]; 3000]);
        v.extend(vec![[60u8, 60, 50]; 1000]);
        let a = measure(&v).unwrap();
        assert!(dist2(&a.paper, &[250.0, 250.0, 244.0]) < 4.0, "paper {:?}", a.paper);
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
    fn scarce_paper_on_forested_sheet() {
        // paper ~1% (clearings), pale woodland dominates and its bright tail is greenish-white:
        // the peak and bright-pixel fallback both fail, the sparse tier finds the paper.
        let mut v = vec![[216u8, 248, 168]; 6000];
        v.extend(vec![[232u8, 248, 184]; 2500]);
        v.extend(vec![[240u8, 252, 200]; 800]);
        v.extend(vec![[248u8, 247, 205]; 120]);
        v.extend(vec![[60u8, 50, 30]; 580]);
        let a = measure(&v).expect("sparse paper");
        assert!(dist2(&a.paper, &[248.0, 247.0, 205.0]) < 25.0, "paper {:?}", a.paper);
        // faded-yellow woodland plate (white clearings): paper is the clearing, tint the yellow
        let mut v = vec![[248u8, 248, 136]; 8000];
        v.extend(vec![[250u8, 250, 220]; 150]);
        v.extend(vec![[60u8, 50, 30]; 300]);
        let a = measure(&v).expect("paper from clearings");
        assert!(dist2(&a.paper, &[250.0, 250.0, 220.0]) < 25.0, "paper {:?}", a.paper);
        assert!(a.tint.is_some());
    }

    #[test]
    fn scattered_woodland_still_gets_a_tint() {
        // vivid woodland patches spread over several bins (each < 2%), white paper
        let mut v = vec![[245u8, 244, 236]; 9000];
        for (i, g) in [[150u8, 205, 70], [158, 212, 78], [142, 198, 62], [165, 218, 90]].iter().enumerate() {
            v.extend(vec![*g; 150 + 10 * i]);
        }
        v.extend(vec![[60u8, 50, 30]; 300]);
        let a = measure(&v).unwrap();
        let t = a.tint.expect("sparse tint");
        assert!(t[1] - t[2] > 100.0 && t[1] > 190.0, "tint {t:?}");
        // yellowed paper with a slightly yellower margin is not woodland
        let mut v = vec![[240u8, 235, 185]; 9000];
        v.extend(vec![[236u8, 232, 168]; 400]);
        v.extend(vec![[60u8, 50, 30]; 300]);
        assert!(measure(&v).unwrap().tint.is_none());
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

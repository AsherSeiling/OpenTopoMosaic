//! Seam-driven low-frequency colour harmonisation (`mosaic.harmonize`).
//!
//! `clip` calibrates every sheet to a fixed colour standard, but scans still differ by a few levels
//! of paper tone and tint intensity, which shows as a patchwork of quads at overview zoom. Here the
//! remaining difference is measured where sheets touch and removed with a smooth per-sheet offset
//! field, without touching ink, lines or map detail:
//!
//! 1. `measure`: for every pair of sheets whose extents come within `REACH` px, flat background
//!    pixels (no ink/lines: all four +-3 px neighbours within `FLAT` levels, fully opaque, not
//!    covered by the other sheet) are classified as paper / woodland / water and summarised per
//!    256-px cell and class by the trimmed mean of each channel on each side (`Sample`).
//! 2. `solve`: per channel, a regularised least squares over all samples for the 3x3 node offset
//!    field of every sheet (bilinear in the sheet's own extent). The prior pulls every node to 0
//!    (the fixed standard stays the anchor) and neighbouring nodes together; offsets are capped at
//!    `MAX_OFFSET` levels. Primary sheets are solved first; gap-fill sheets (`fill_region`) are
//!    followers solved afterwards against the fixed primaries, so they adapt to the primaries and
//!    never the other way round.
//! 3. `Field::apply_bsq`: `v' = v + offset * omega(v)` per channel, with `omega` = 0 for dark
//!    pixels (ink, contours), a smooth ramp over luminance 120..200 and a linear fade to 0 over the
//!    last 6 levels below 255, so pure white paper stays 255 and ink stays dark.

use anyhow::{Context, Result};
use histopo_core::geom::zoom_res;
use histopo_core::raster::read_rgba_window_bsq;
use histopo_core::ClippedSheet;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

/// Bump when the measurement, solver or correction model changes.
pub const HARMONIZE_VERSION: u32 = 1;
/// Field nodes per axis (piecewise bilinear over the sheet extent).
pub const NODES: usize = 3;
/// Largest correction (levels, per channel, before the tone weight).
pub const MAX_OFFSET: f64 = 24.0;
/// Measurement cell (px, global zoom grid).
const CELL: i64 = 256;
/// Sheets are compared where their extents come within this many px.
const REACH: i64 = 96;
/// Minimum flat pixels per side and (cell, class).
const MIN_PX: u32 = 150;
/// Flatness: max luminance step to the +-3 px neighbours.
const FLAT: i32 = 8;
/// Cell rows per measured band (bounds memory).
const BAND_CELLS: i64 = 4;
/// Prior weights at `strength = 1` (units: squared levels per sample).
const LAMBDA0: f64 = 0.35;
const LAMBDA_SMOOTH: f64 = 0.6;
const WEB_HALF: f64 = 20037508.342789244;

// ---------------------------------------------------------------------------------------------
// Correction field

struct Tables {
    /// Tone weight from luminance (0..=255).
    lum: [f32; 256],
    /// Near-white fade from the channel value.
    fade: [f32; 256],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut lum = [0f32; 256];
        let mut fade = [0f32; 256];
        for i in 0..256 {
            let t = ((i as f32 - 120.0) / 80.0).clamp(0.0, 1.0);
            lum[i] = t * t * (3.0 - 2.0 * t);
            fade[i] = ((255.0 - i as f32) / 6.0).clamp(0.0, 1.0);
        }
        Tables { lum, fade }
    })
}

/// Tone weight of an (r, g, b) pixel for channel `c`: how much of the field offset it receives.
pub fn omega(r: u8, g: u8, b: u8, c: usize) -> f32 {
    let t = tables();
    let l = (r as u32 + g as u32 + b as u32) / 3;
    let v = [r, g, b][c];
    t.lum[l as usize] * t.fade[v as usize]
}

fn omega_f(m: [f32; 3], c: usize) -> f64 {
    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    omega(q(m[0]), q(m[1]), q(m[2]), c) as f64
}

fn seg(t: f32) -> (usize, f32) {
    let s = t.clamp(0.0, 1.0) * (NODES - 1) as f32;
    let i = (s.floor() as usize).min(NODES - 2);
    (i, s - i as f32)
}

/// Per-sheet smooth offset field: `NODES x NODES` nodes (row-major, top row first), one offset per
/// RGB channel in levels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub offsets: Vec<[f32; 3]>,
}

impl Default for Field {
    fn default() -> Self {
        Field::identity()
    }
}

impl Field {
    pub fn identity() -> Field {
        Field { offsets: vec![[0.0; 3]; NODES * NODES] }
    }
    pub fn is_identity(&self) -> bool {
        self.offsets.iter().all(|o| o.iter().all(|v| v.abs() < 0.005))
    }
    pub fn max_abs(&self) -> f32 {
        self.offsets.iter().flat_map(|o| o.iter()).fold(0.0, |m, v| m.max(v.abs()))
    }
    /// Offsets at normalised sheet coordinates (u east, v south, both 0..1).
    pub fn eval(&self, u: f32, v: f32) -> [f32; 3] {
        let ((i, fy), (j, fx)) = (seg(v), seg(u));
        let mut out = [0f32; 3];
        for (c, o) in out.iter_mut().enumerate() {
            let at = |ii: usize, jj: usize| self.offsets[ii * NODES + jj][c];
            let top = at(i, j) * (1.0 - fx) + at(i, j + 1) * fx;
            let bot = at(i + 1, j) * (1.0 - fx) + at(i + 1, j + 1) * fx;
            *o = top * (1.0 - fy) + bot * fy;
        }
        out
    }
    /// Stable identity of the field values (folded into the COG tile hashes).
    pub fn digest(&self) -> String {
        if self.is_identity() {
            return "id".into();
        }
        histopo_core::hash::hash_json(&self.offsets)
    }
    /// Apply to the BSQ RGBA window `[x0, x0+cw) x [y0, y0+ch)` of a `sw x sh` sheet.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_bsq(&self, buf: &mut [u8], x0: usize, y0: usize, cw: usize, ch: usize, sw: usize, sh: usize) {
        if self.is_identity() || cw == 0 || ch == 0 {
            return;
        }
        let n = cw * ch;
        let colw: Vec<(usize, f32)> = (0..cw).map(|x| seg(((x0 + x) as f32 + 0.5) / sw as f32)).collect();
        for y in 0..ch {
            let (i, fy) = seg(((y0 + y) as f32 + 0.5) / sh as f32);
            let mut col = [[0f32; 3]; NODES];
            for (j, cj) in col.iter_mut().enumerate() {
                for (c, o) in cj.iter_mut().enumerate() {
                    *o = self.offsets[i * NODES + j][c] * (1.0 - fy) + self.offsets[(i + 1) * NODES + j][c] * fy;
                }
            }
            for (x, &(j, fx)) in colw.iter().enumerate() {
                let idx = y * cw + x;
                if buf[3 * n + idx] == 0 {
                    continue;
                }
                let (r, g, b) = (buf[idx], buf[n + idx], buf[2 * n + idx]);
                for c in 0..3 {
                    let d = col[j][c] * (1.0 - fx) + col[j + 1][c] * fx;
                    if d == 0.0 {
                        continue;
                    }
                    let w = omega(r, g, b, c);
                    if w > 0.0 {
                        let v = buf[c * n + idx] as f32;
                        buf[c * n + idx] = (v + d * w).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Measurement

/// A clipped sheet as seen by the harmonizer.
#[derive(Clone, Debug)]
pub struct HSheet {
    pub id: u64,
    pub path: PathBuf,
    /// Global pixel (zoom grid) of the top-left corner.
    pub gx: i64,
    pub gy: i64,
    pub w: usize,
    pub h: usize,
    /// Gap-fill sheet: adapts to the primaries, never the reverse.
    pub follower: bool,
}

impl HSheet {
    pub fn from_clipped(cs: &ClippedSheet) -> HSheet {
        let res = zoom_res(cs.zoom);
        HSheet {
            id: cs.scan_id,
            path: PathBuf::from(&cs.path),
            gx: ((cs.extent[0] + WEB_HALF) / res).round() as i64,
            gy: ((WEB_HALF - cs.extent[3]) / res).round() as i64,
            w: cs.width as usize,
            h: cs.height as usize,
            follower: cs.fill_region.is_some(),
        }
    }
}

/// Background colour of one (cell, class) on both sides of a contact.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sample {
    pub a: u64,
    pub b: u64,
    /// 0 paper, 1 woodland, 2 water.
    pub class: u8,
    /// Flat pixels on the smaller side.
    pub n: u32,
    pub ma: [f32; 3],
    pub mb: [f32; 3],
    /// Centroid of the used pixels in each sheet's normalised coordinates.
    pub pa: [f32; 2],
    pub pb: [f32; 2],
}

fn class_of(r: u8, g: u8, b: u8) -> Option<u8> {
    let (ri, gi, bi) = (r as i32, g as i32, b as i32);
    let lum = (ri + gi + bi) / 3;
    let (mx, mn) = (ri.max(gi).max(bi), ri.min(gi).min(bi));
    if gi - ri >= 5 && gi - bi >= 8 && (185..=248).contains(&lum) {
        Some(1)
    } else if bi - ri >= 15 && gi - ri >= 8 && (170..=240).contains(&lum) {
        Some(2)
    } else if lum >= 225 && mx - mn <= 60 && gi - ri < 5 {
        Some(0)
    } else {
        None
    }
}

struct Win {
    x0: i64,
    y0: i64,
    w: usize,
    h: usize,
    buf: Vec<u8>,
}

impl Win {
    fn empty() -> Win {
        Win { x0: 0, y0: 0, w: 0, h: 0, buf: vec![] }
    }
    fn rgba(&self, x: i64, y: i64) -> Option<[u8; 4]> {
        let (lx, ly) = (x - self.x0, y - self.y0);
        if lx < 0 || ly < 0 || lx >= self.w as i64 || ly >= self.h as i64 {
            return None;
        }
        let n = self.w * self.h;
        let i = ly as usize * self.w + lx as usize;
        Some([self.buf[i], self.buf[n + i], self.buf[2 * n + i], self.buf[3 * n + i]])
    }
}

#[derive(Clone)]
struct Acc {
    h: Box<[[[u32; 256]; 3]; 2]>,
    n: [u32; 2],
    sx: [f64; 2],
    sy: [f64; 2],
}

impl Acc {
    fn new() -> Acc {
        Acc { h: Box::new([[[0; 256]; 3]; 2]), n: [0; 2], sx: [0.0; 2], sy: [0.0; 2] }
    }
}

/// Mean of the central 50% of a histogram (sub-level precision, robust to outliers).
fn trimmed_mean(h: &[u32; 256], n: u32) -> f32 {
    let (lo, hi) = (n / 4, n - n / 4);
    let (mut cum, mut sum, mut cnt) = (0u32, 0f64, 0u32);
    for (v, &c) in h.iter().enumerate() {
        let (a, b) = (cum.max(lo), (cum + c).min(hi));
        if b > a {
            sum += v as f64 * (b - a) as f64;
            cnt += b - a;
        }
        cum += c;
    }
    if cnt == 0 {
        0.0
    } else {
        (sum / cnt as f64) as f32
    }
}

/// Accumulate flat background pixels of `me` that `other` does not cover.
fn accumulate(me: &Win, other: &Win, side: usize, x_rng: (i64, i64), y_rng: (i64, i64), accs: &mut BTreeMap<(i64, i64, u8), Acc>) {
    if me.w == 0 {
        return;
    }
    let (xa, xb) = (x_rng.0.max(me.x0 + 3), x_rng.1.min(me.x0 + me.w as i64 - 3));
    let (ya, yb) = (y_rng.0.max(me.y0 + 3), y_rng.1.min(me.y0 + me.h as i64 - 3));
    let n = me.w * me.h;
    let lum = |lx: usize, ly: usize| -> i32 {
        let i = ly * me.w + lx;
        (me.buf[i] as i32 + me.buf[n + i] as i32 + me.buf[2 * n + i] as i32) / 3
    };
    let opaque = |lx: usize, ly: usize| me.buf[3 * n + ly * me.w + lx] == 255;
    for y in ya..yb {
        let ly = (y - me.y0) as usize;
        for x in xa..xb {
            let lx = (x - me.x0) as usize;
            if !opaque(lx, ly) {
                continue;
            }
            let i = ly * me.w + lx;
            let (r, g, b) = (me.buf[i], me.buf[n + i], me.buf[2 * n + i]);
            let Some(cl) = class_of(r, g, b) else { continue };
            let l0 = lum(lx, ly);
            let nb = [(lx + 3, ly), (lx - 3, ly), (lx, ly + 3), (lx, ly - 3)];
            if nb.iter().any(|&(px, py)| !opaque(px, py) || (lum(px, py) - l0).abs() > FLAT) {
                continue;
            }
            if other.rgba(x, y).is_some_and(|p| p[3] > 0) {
                continue;
            }
            let acc = accs.entry((x.div_euclid(CELL), y.div_euclid(CELL), cl)).or_insert_with(Acc::new);
            acc.h[side][0][r as usize] += 1;
            acc.h[side][1][g as usize] += 1;
            acc.h[side][2][b as usize] += 1;
            acc.n[side] += 1;
            acc.sx[side] += x as f64;
            acc.sy[side] += y as f64;
        }
    }
}

fn read_win(s: &HSheet, f: Option<&Field>, x0: i64, y0: i64, x1: i64, y1: i64) -> Result<Win> {
    let (xa, xb) = (x0.max(s.gx), x1.min(s.gx + s.w as i64));
    let (ya, yb) = (y0.max(s.gy), y1.min(s.gy + s.h as i64));
    if xa >= xb || ya >= yb {
        return Ok(Win::empty());
    }
    let (sx, sy, cw, ch) = ((xa - s.gx) as usize, (ya - s.gy) as usize, (xb - xa) as usize, (yb - ya) as usize);
    let mut buf = read_rgba_window_bsq(&s.path, sx, sy, cw, ch).with_context(|| format!("reading {}", s.path.display()))?;
    if let Some(f) = f {
        f.apply_bsq(&mut buf, sx, sy, cw, ch, s.w, s.h);
    }
    Ok(Win { x0: xa, y0: ya, w: cw, h: ch, buf })
}

pub(crate) fn measure_pair(a: &HSheet, b: &HSheet, fa: Option<&Field>, fb: Option<&Field>) -> Result<Vec<Sample>> {
    let x0 = (a.gx - REACH).max(b.gx - REACH);
    let x1 = (a.gx + a.w as i64 + REACH).min(b.gx + b.w as i64 + REACH);
    let y0 = (a.gy - REACH).max(b.gy - REACH);
    let y1 = (a.gy + a.h as i64 + REACH).min(b.gy + b.h as i64 + REACH);
    let own = |s: &HSheet| x0.max(s.gx) < x1.min(s.gx + s.w as i64) && y0.max(s.gy) < y1.min(s.gy + s.h as i64);
    if x0 >= x1 || y0 >= y1 || !own(a) || !own(b) {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    let mut by = y0.div_euclid(CELL) * CELL;
    while by < y1 {
        let bend = (by + BAND_CELLS * CELL).min((y1 + CELL - 1).div_euclid(CELL) * CELL);
        let (ry0, ry1) = (by.max(y0), bend.min(y1));
        if ry0 < ry1 {
            let wa = read_win(a, fa, x0, ry0, x1, ry1)?;
            let wb = read_win(b, fb, x0, ry0, x1, ry1)?;
            let mut accs: BTreeMap<(i64, i64, u8), Acc> = BTreeMap::new();
            accumulate(&wa, &wb, 0, (x0, x1), (ry0, ry1), &mut accs);
            accumulate(&wb, &wa, 1, (x0, x1), (ry0, ry1), &mut accs);
            for ((_, _, cl), acc) in accs {
                if acc.n[0] < MIN_PX || acc.n[1] < MIN_PX {
                    continue;
                }
                let mean = |side: usize| -> [f32; 3] { [0, 1, 2].map(|c| trimmed_mean(&acc.h[side][c], acc.n[side])) };
                let pos = |side: usize, s: &HSheet| -> [f32; 2] {
                    let (cx, cy) = (acc.sx[side] / acc.n[side] as f64, acc.sy[side] / acc.n[side] as f64);
                    [((cx - s.gx as f64 + 0.5) / s.w as f64) as f32, ((cy - s.gy as f64 + 0.5) / s.h as f64) as f32]
                };
                out.push(Sample { a: a.id, b: b.id, class: cl, n: acc.n[0].min(acc.n[1]), ma: mean(0), mb: mean(1), pa: pos(0, a), pb: pos(1, b) });
            }
        }
        by = bend;
    }
    Ok(out)
}

/// Measure every touching pair of sheets; `fields` (parallel to `sheets`) are applied to the pixels
/// first, which gives the true seam difference after harmonisation.
pub fn measure(sheets: &[HSheet], fields: Option<&[Field]>) -> Result<Vec<Sample>> {
    let mut pairs = Vec::new();
    for i in 0..sheets.len() {
        for j in i + 1..sheets.len() {
            pairs.push((i, j));
        }
    }
    let per: Vec<Vec<Sample>> = pairs
        .par_iter()
        .map(|&(i, j)| measure_pair(&sheets[i], &sheets[j], fields.map(|f| &f[i]), fields.map(|f| &f[j])))
        .collect::<Result<_>>()?;
    Ok(per.into_iter().flatten().collect())
}

// ---------------------------------------------------------------------------------------------
// Statistics

fn lab(c: [f32; 3]) -> [f64; 3] {
    let lin = |v: f32| {
        let v = (v as f64 / 255.0).clamp(0.0, 1.0);
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (lin(c[0]), lin(c[1]), lin(c[2]));
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let f = |t: f64| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

pub fn delta_e(a: [f32; 3], b: [f32; 3]) -> f64 {
    let (la, lb) = (lab(a), lab(b));
    ((la[0] - lb[0]).powi(2) + (la[1] - lb[1]).powi(2) + (la[2] - lb[2]).powi(2)).sqrt()
}

/// Seam colour-difference statistics over samples (CIE76 dE of the two sides' background colour
/// and the absolute per-channel difference in levels).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SeamStats {
    pub samples: usize,
    pub de_mean: f64,
    pub de_p50: f64,
    pub de_p95: f64,
    pub chan_mean: [f64; 3],
    pub chan_p95: [f64; 3],
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

pub fn stats(samples: &[Sample]) -> SeamStats {
    if samples.is_empty() {
        return SeamStats::default();
    }
    let mut de: Vec<f64> = samples.iter().map(|s| delta_e(s.ma, s.mb)).collect();
    let mut st = SeamStats { samples: samples.len(), de_mean: de.iter().sum::<f64>() / de.len() as f64, ..Default::default() };
    for c in 0..3 {
        let mut d: Vec<f64> = samples.iter().map(|s| (s.mb[c] - s.ma[c]).abs() as f64).collect();
        st.chan_mean[c] = d.iter().sum::<f64>() / d.len() as f64;
        st.chan_p95[c] = pct(&mut d, 0.95);
    }
    st.de_p50 = pct(&mut de, 0.5);
    st.de_p95 = pct(&mut de, 0.95);
    st
}

// ---------------------------------------------------------------------------------------------
// Solver

fn bil(u: f32, v: f32) -> [(usize, f64); 4] {
    let ((i, fy), (j, fx)) = (seg(v), seg(u));
    let (fx, fy) = (fx as f64, fy as f64);
    [
        (i * NODES + j, (1.0 - fy) * (1.0 - fx)),
        (i * NODES + j + 1, (1.0 - fy) * fx),
        ((i + 1) * NODES + j, fy * (1.0 - fx)),
        ((i + 1) * NODES + j + 1, fy * fx),
    ]
}

/// In-place Cholesky solve of the dense SPD system `a x = b` (row-major `n x n`).
fn cholesky_solve(a: &mut [f64], b: &mut [f64], n: usize) -> bool {
    for i in 0..n {
        for j in 0..=i {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= a[i * n + k] * a[j * n + k];
            }
            if i == j {
                if s <= 1e-12 {
                    return false;
                }
                a[i * n + i] = s.sqrt();
            } else {
                a[i * n + j] = s / a[j * n + j];
            }
        }
    }
    for i in 0..n {
        let mut s = b[i];
        for k in 0..i {
            s -= a[i * n + k] * b[k];
        }
        b[i] = s / a[i * n + i];
    }
    for i in (0..n).rev() {
        let mut s = b[i];
        for k in i + 1..n {
            s -= a[k * n + i] * b[k];
        }
        b[i] = s / a[i * n + i];
    }
    true
}

/// Solve the offsets of the `free` sheets given everything else in `x` (`x[c][sheet*9 + node]`).
pub(crate) fn solve_phase(free: &[bool], idx: &BTreeMap<u64, usize>, samples: &[&Sample], strength: f64, cap: f64, x: &mut [Vec<f64>; 3]) {
    let nodes = NODES * NODES;
    let mut fmap = vec![usize::MAX; free.len()];
    let mut nf = 0;
    for (s, &f) in free.iter().enumerate() {
        if f {
            fmap[s] = nf;
            nf += 1;
        }
    }
    if nf == 0 {
        return;
    }
    let n = nf * nodes;
    let (l0, ls) = (LAMBDA0 / strength, LAMBDA_SMOOTH / strength);
    for c in 0..3 {
        let mut a = vec![0f64; n * n];
        let mut rhs = vec![0f64; n];
        for s in samples {
            let (ia, ib) = (idx[&s.a], idx[&s.b]);
            let (wa, wb) = (omega_f(s.ma, c), omega_f(s.mb, c));
            let w = (s.n as f64 / 1500.0).clamp(0.3, 1.5);
            let mut r0 = (s.mb[c] - s.ma[c]) as f64;
            let mut terms: Vec<(usize, f64)> = Vec::with_capacity(8);
            for (sh, om, p, sign) in [(ia, wa, s.pa, -1.0), (ib, wb, s.pb, 1.0)] {
                for (k, bw) in bil(p[0], p[1]) {
                    let coef = sign * om * bw;
                    if free[sh] {
                        terms.push((fmap[sh] * nodes + k, coef));
                    } else {
                        r0 += coef * x[c][sh * nodes + k];
                    }
                }
            }
            for &(i, ci) in &terms {
                rhs[i] -= w * r0 * ci;
                for &(j, cj) in &terms {
                    a[i * n + j] += w * ci * cj;
                }
            }
        }
        for f in 0..nf {
            for k in 0..nodes {
                a[(f * nodes + k) * n + f * nodes + k] += l0;
            }
            for i in 0..NODES {
                for j in 0..NODES {
                    let k = i * NODES + j;
                    for k2 in [(j + 1 < NODES).then(|| k + 1), (i + 1 < NODES).then(|| k + NODES)].into_iter().flatten() {
                        let (p, q) = (f * nodes + k, f * nodes + k2);
                        a[p * n + p] += ls;
                        a[q * n + q] += ls;
                        a[p * n + q] -= ls;
                        a[q * n + p] -= ls;
                    }
                }
            }
        }
        if !cholesky_solve(&mut a, &mut rhs, n) {
            continue;
        }
        for (s, &f) in free.iter().enumerate() {
            if f {
                for k in 0..nodes {
                    x[c][s * nodes + k] = rhs[fmap[s] * nodes + k].clamp(-cap, cap);
                }
            }
        }
    }
}

/// Solve one correction `Field` per sheet (parallel to `sheets`). `strength` scales the prior:
/// 1.0 default, larger = freer fields, <= 0 = identity.
pub fn solve(sheets: &[HSheet], samples: &[Sample], strength: f32) -> Vec<Field> {
    solve_capped(sheets, samples, strength, MAX_OFFSET as f32)
}

/// As `solve` with an explicit offset cap (levels).
pub fn solve_capped(sheets: &[HSheet], samples: &[Sample], strength: f32, cap: f32) -> Vec<Field> {
    let cap = cap as f64;
    let nodes = NODES * NODES;
    if strength <= 0.0 || samples.is_empty() {
        return vec![Field::identity(); sheets.len()];
    }
    let idx: BTreeMap<u64, usize> = sheets.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    let mut x: [Vec<f64>; 3] = [0, 1, 2].map(|_| vec![0.0; sheets.len() * nodes]);
    let follower: Vec<bool> = sheets.iter().map(|s| s.follower).collect();
    let prim: Vec<&Sample> = samples.iter().filter(|s| !follower[idx[&s.a]] && !follower[idx[&s.b]]).collect();
    let foll: Vec<&Sample> = samples.iter().filter(|s| follower[idx[&s.a]] || follower[idx[&s.b]]).collect();
    let free1: Vec<bool> = follower.iter().map(|f| !f).collect();
    solve_phase(&free1, &idx, &prim, strength as f64, cap, &mut x);
    solve_phase(&follower, &idx, &foll, strength as f64, cap, &mut x);
    fields_from(&x, sheets.len())
}

fn fields_from(x: &[Vec<f64>; 3], n: usize) -> Vec<Field> {
    let nodes = NODES * NODES;
    (0..n).map(|s| Field { offsets: (0..nodes).map(|k| [0, 1, 2].map(|c| ((x[c][s * nodes + k] * 100.0).round() / 100.0) as f32)).collect() }).collect()
}

/// One joint solve of the `free` units' fields against everything else (fixed at identity), in a single phase.
/// `units` are pseudo sheets (the cross-block pass uses whole blocks); sample ids refer to `units[..].id`.
pub fn solve_free(units: &[HSheet], free: &[bool], samples: &[Sample], strength: f32, cap: f32) -> Vec<Field> {
    let nodes = NODES * NODES;
    if strength <= 0.0 || samples.is_empty() || !free.iter().any(|f| *f) {
        return vec![Field::identity(); units.len()];
    }
    let idx: BTreeMap<u64, usize> = units.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    let mut x: [Vec<f64>; 3] = [0, 1, 2].map(|_| vec![0.0; units.len() * nodes]);
    let refs: Vec<&Sample> = samples.iter().collect();
    solve_phase(free, &idx, &refs, strength as f64, cap as f64, &mut x);
    fields_from(&x, units.len())
}

/// Model prediction of the samples after applying `fields` (the two sides' means shifted by the
/// field at the sample centroid times the tone weight).
pub fn predict(sheets: &[HSheet], samples: &[Sample], fields: &[Field]) -> Vec<Sample> {
    let idx: BTreeMap<u64, usize> = sheets.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    samples
        .iter()
        .map(|s| {
            let mut t = s.clone();
            for (m, id, p) in [(&mut t.ma, s.a, s.pa), (&mut t.mb, s.b, s.pb)] {
                let o = fields[idx[&id]].eval(p[0], p[1]);
                let before = *m;
                for c in 0..3 {
                    m[c] = (before[c] + o[c] * omega_f(before, c) as f32).clamp(0.0, 255.0);
                }
            }
            t
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Layer entry point and report

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SheetHarm {
    pub scan_id: u64,
    pub follower: bool,
    pub max_offset: f32,
    pub mean_offset: [f32; 3],
    /// The sheet's own solve (what the cross-block pass measures against).
    pub offsets: Vec<[f32; 3]>,
    /// Offsets actually applied when a cross-block field (`blockharm`) is added on top of `offsets`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_offsets: Option<Vec<[f32; 3]>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HarmonizeReport {
    pub version: u32,
    pub epoch: String,
    pub band: String,
    pub strength: f32,
    pub samples: usize,
    pub sheets_adjusted: usize,
    pub max_offset: f32,
    /// Measured on the clipped sheets.
    pub before: SeamStats,
    /// Model prediction after applying the fields.
    pub predicted_after: SeamStats,
    pub measure_s: f64,
    pub solve_s: f64,
    pub sheets: Vec<SheetHarm>,
    /// Digest of the cross-block field added on top (`blockharm`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_field: Option<String>,
}

pub struct Harmonized {
    /// Parallel to the input sheets.
    pub fields: Vec<Field>,
    pub report: HarmonizeReport,
}

/// Measure the seams of one layer's clipped sheets and solve their correction fields.
pub fn harmonize(epoch: &str, band: &str, clipped: &[ClippedSheet], strength: f32, cap: f32) -> Result<Harmonized> {
    let sheets: Vec<HSheet> = clipped.iter().map(HSheet::from_clipped).collect();
    let t0 = std::time::Instant::now();
    let samples = measure(&sheets, None)?;
    let measure_s = t0.elapsed().as_secs_f64();
    let t1 = std::time::Instant::now();
    let fields = solve_capped(&sheets, &samples, strength, cap);
    let solve_s = t1.elapsed().as_secs_f64();
    let predicted = predict(&sheets, &samples, &fields);
    let recs: Vec<SheetHarm> = sheets
        .iter()
        .zip(&fields)
        .map(|(s, f)| {
            let mut mean = [0f32; 3];
            for o in &f.offsets {
                for c in 0..3 {
                    mean[c] += o[c] / f.offsets.len() as f32;
                }
            }
            SheetHarm { scan_id: s.id, follower: s.follower, max_offset: f.max_abs(), mean_offset: mean, offsets: f.offsets.clone(), applied_offsets: None }
        })
        .collect();
    let report = HarmonizeReport {
        version: HARMONIZE_VERSION,
        epoch: epoch.into(),
        band: band.into(),
        strength,
        samples: samples.len(),
        sheets_adjusted: fields.iter().filter(|f| !f.is_identity()).count(),
        max_offset: fields.iter().map(Field::max_abs).fold(0.0, f32::max),
        before: stats(&samples),
        predicted_after: stats(&predicted),
        measure_s,
        solve_s,
        sheets: recs,
        block_field: None,
    };
    Ok(Harmonized { fields, report })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_and_ink_are_protected() {
        let f = Field { offsets: vec![[-6.0, -6.0, -6.0]; NODES * NODES] };
        // pixels: white paper, tinted paper, woodland, ink
        let px: [[u8; 3]; 4] = [[255, 255, 255], [250, 250, 250], [230, 242, 228], [30, 30, 30]];
        let mut buf = vec![0u8; 4 * 4];
        for (i, p) in px.iter().enumerate() {
            for c in 0..3 {
                buf[c * 4 + i] = p[c];
            }
            buf[12 + i] = 255;
        }
        f.apply_bsq(&mut buf, 0, 0, 4, 1, 4, 1);
        assert_eq!([buf[0], buf[4], buf[8]], [255, 255, 255]);
        assert!(buf[1] < 250 && buf[1] >= 244);
        assert!(buf[2] < 230);
        assert_eq!([buf[3], buf[7], buf[11]], [30, 30, 30]);
    }

    #[test]
    fn identity_digest_is_stable() {
        assert!(Field::identity().is_identity());
        assert_eq!(Field::identity().digest(), "id");
    }

    #[test]
    fn cholesky_solves() {
        let mut a = vec![4.0, 1.0, 1.0, 3.0];
        let mut b = vec![1.0, 2.0];
        assert!(cholesky_solve(&mut a, &mut b, 2));
        assert!((b[0] - 1.0 / 11.0).abs() < 1e-9 && (b[1] - 7.0 / 11.0).abs() < 1e-9);
    }
}

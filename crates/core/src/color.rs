//! Colour correction to a fixed standard: the colours of the USGS "Topographic Map Symbols"
//! sheet (white paper, black line work, woodland tint, and cyan water), not relative to
//! neighbouring sheets of a layer. Applied in the clip stage: the raw scan is sampled (interior
//! 70% window plus margin collar strips), paper, ink, woodland, and water are measured, an
//! optional low-order 2D spatial paper flat-field removes illumination gradients, and a smooth
//! 33x33x33 tetrahedral 3D LUT calibrates:
//!   1. white balance & tonal curve: paper -> neutral standard white, neutral black linework ->
//!      standard black (faint prints protected against over-darkening), slope 1 at paper;
//!   2. woodland hue-cone & chroma calibration -> standard woodland tint;
//!   3. water hue-cone & chroma calibration -> standard USGS water cyan-blue;
//!
//! Leaving brown contours, red highways, and intermediate shading untouched.

use anyhow::{Context, Result};
use crate::Gdal;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bump when the measurement or LUT calibration recipe changes.
pub const COLOR_VERSION: u32 = 25;

/// Long side of the sample grid (px). Nearest-neighbour, so thin ink lines keep their colour.
const SAMPLE_PX: u32 = 1600;
/// A colour cluster must hold at least this share of opaque pixels to count as a dense peak.
const PEAK_SHARE: f64 = 0.02;
/// Share of opaque pixels that must be water-coloured for a water anchor.
const WATER_SHARE: f64 = 0.001;
/// Minimum share of opaque pixels for crisp neutral-clearing paper.
const NEUTRAL_SPARSE_SHARE: f64 = 0.0005;
/// Minimum share of opaque pixels for the fallback paper tier.
const SPARSE_SHARE: f64 = 0.001;
/// Minimum share of woodland-coloured pixels for a woodland tint anchor.
const TINT_SPARSE_SHARE: f64 = 0.005;

pub type Rgb = [f64; 3];

/// Interior samples + optional margin collar paper + downsampled full grid for spatial flattening.
#[derive(Debug, Clone)]
pub struct ScanSample {
    pub interior: Vec<[u8; 3]>,
    pub collar: Option<Rgb>,
    pub grid_w: usize,
    pub grid_h: usize,
    pub full: Vec<[u8; 3]>,
}

/// Low-order 2D linear illumination plane over normalized sheet coords `(u, v) in [-1, 1]^2`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct SpatialPlane {
    pub center: Rgb,
    pub dx: Rgb,
    pub dy: Rgb,
}

impl SpatialPlane {
    /// Flatten local scanner illumination/vignetting drift back towards the global paper tone.
    pub fn apply(&self, u: f64, v: f64, rgb: [u8; 3]) -> [u8; 3] {
        [0, 1, 2].map(|c| {
            let local = (self.center[c] + self.dx[c] * u + self.dy[c] * v).clamp(120.0, 265.0);
            let ratio = (self.center[c] / local).clamp(0.85, 1.18);
            (rgb[c] as f64 * ratio).round().clamp(0.0, 255.0) as u8
        })
    }
}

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
    /// Linear white-balance matrix summary applied to the sheet (None = unchanged).
    #[serde(default)]
    pub matrix: Option<Matrix>,
    /// Brightness curve applied after white balance (None = none).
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
/// Woodland tint of the USGS symbol sheet (sampled from the published PDF).
pub const USGS_WOODLAND: Rgb = [236.0, 245.0, 233.0];
/// Standard USGS hydrography water tint (legible sky cyan-blue matching clean quads).
pub const USGS_WATER: Rgb = [208.0, 240.0, 248.0];

impl Standard {
    /// The USGS standard with optional overrides from `[mosaic.color]`.
    pub fn from_config(cfg: &crate::config::ColorConfig) -> Standard {
        let f = |o: Option<[u8; 3]>, d: Rgb| o.map(|c| c.map(|v| v as f64)).unwrap_or(d);
        Standard { paper: f(cfg.paper, USGS_STANDARD.paper), ink: f(cfg.ink, USGS_STANDARD.ink) }
    }
}

/// Woodland target from `[mosaic.color]`: `tint` if set, else the symbol sheet's woodland
/// with its depth below white scaled by `tint_strength` (0 = no woodland step).
pub fn woodland_target(cfg: &crate::config::ColorConfig) -> Option<Rgb> {
    if let Some(t) = cfg.tint {
        return Some(t.map(|v| v as f64));
    }
    (cfg.tint_strength > 0.0).then(|| USGS_WOODLAND.map(|v| 255.0 - cfg.tint_strength * (255.0 - v)))
}

/// Water target from `[mosaic.color]`: `water` override if set, else [`USGS_WATER`].
pub fn water_target(cfg: &crate::config::ColorConfig) -> Option<Rgb> {
    Some(cfg.water.map(|c| c.map(|v| v as f64)).unwrap_or(USGS_WATER))
}

fn lum(c: &Rgb) -> f64 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

fn chroma(c: &Rgb) -> f64 {
    c.iter().cloned().fold(f64::MIN, f64::max) - c.iter().cloned().fold(f64::MAX, f64::min)
}

fn dist2(a: &Rgb, b: &Rgb) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum()
}

/// Strict paper-plausibility predicate for an interior cluster/pixel above `lum_floor`:
/// rejects woodland greens, cyan water (even on yellowed sheets where B is depressed), and
/// contour-contaminated midtones well below sheet brightness.
fn paper_like(c: &Rgb, lum_floor: f64, max_chroma: f64) -> bool {
    if lum(c) < lum_floor || chroma(c) >= max_chroma {
        return false;
    }
    if c[1] - c[0] > 22.0 || (c[2] - c[0] > 14.0 && c[1] - c[0] > 10.0) || c[2] - c[0] > 20.0 {
        return false;
    }
    // Pale woodland (green > red + 8.5 and green well above blue) is not paper.
    !(c[1] - c[0] > 8.5 && c[1] - c[2] > 28.0)
}

/// Woodland pixel classifier in paper-normalized WB space (`paper = [255, 255, 255]`).
fn is_woodland_wb(wb: &Rgb) -> bool {
    let l = lum(wb);
    if l <= 120.0 || dist2(wb, &[255.0; 3]) <= 140.0 {
        return false;
    }
    let strong_yg = wb[1] - wb[2] > 22.0 && wb[1] >= wb[0] - 5.0 && (wb[1] - wb[0] > 4.0 || wb[1] - wb[2] > 35.0);
    let pale_mint = wb[1] - wb[0] > 10.0 && wb[1] - wb[2] > 8.0;
    strong_yg || pale_mint
}

/// Water pixel classifier in paper-normalized WB space (`paper = [255, 255, 255]`):
/// invariant to yellowed scans where raw B-R is small.
fn is_water_wb(wb: &Rgb) -> bool {
    lum(wb) > 120.0 && wb[2] - wb[0] > WATER_MIN_BR && wb[1] - wb[0] > WATER_MIN_GR && wb[2] >= wb[1] - 12.0
}

/// Mean-shift refine towards the local density peak over a candidate slice (strided above 100k px).
fn refine_f64(pts: &[Rgb], mut c: Rgb, radius: f64) -> (Rgb, usize) {
    if pts.is_empty() {
        return (c, 0);
    }
    let step = (pts.len() / 100_000).max(1);
    let r2 = radius * radius;
    let mut n = 0;
    for _ in 0..4 {
        let mut sum = [0.0; 3];
        n = 0;
        for q in pts.iter().step_by(step) {
            if dist2(q, &c) <= r2 {
                sum[0] += q[0];
                sum[1] += q[1];
                sum[2] += q[2];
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

fn percentile_lum(px: &[[u8; 3]], pct: f64) -> f64 {
    let step = (px.len() / 100_000).max(1);
    let mut ls: Vec<f64> = px.iter().step_by(step).map(|p| lum(&p.map(|v| v as f64))).collect();
    if ls.is_empty() {
        return 0.0;
    }
    let idx = (((ls.len() - 1) as f64 * pct.clamp(0.0, 1.0)).round() as usize).min(ls.len() - 1);
    *ls.select_nth_unstable_by(idx, f64::total_cmp).1
}

/// Extract printed margin paper from the outer collar strips of a full scan grid (`2.5%..6.5%`
/// inset along the middle 70% of each border). Rejects black scanner margins and dark text;
/// tolerates mild scanner green/cyan casts when at least 2 (or 3 for strong casts) borders agree.
pub fn extract_collar_paper(grid_w: usize, grid_h: usize, full: &[[u8; 3]]) -> Option<Rgb> {
    if grid_w < 32 || grid_h < 32 || full.len() != grid_w * grid_h {
        return None;
    }
    let x0 = (grid_w * 15) / 100;
    let x1 = (grid_w * 85) / 100;
    let y0 = (grid_h * 15) / 100;
    let y1 = (grid_h * 85) / 100;
    let strip_boxes = [
        (x0, (grid_h * 25) / 1000, x1, (grid_h * 65) / 1000),
        (x0, (grid_h * 935) / 1000, x1, (grid_h * 975) / 1000),
        ((grid_w * 25) / 1000, y0, (grid_w * 65) / 1000, y1),
        ((grid_w * 935) / 1000, y0, (grid_w * 975) / 1000, y1),
    ];

    let mut strip_meds: Vec<Rgb> = Vec::new();
    for (sx0, sy0, sx1, sy1) in strip_boxes {
        let mut bright: Vec<(f64, Rgb)> = Vec::new();
        for yy in sy0..sy1.min(grid_h) {
            let row = &full[yy * grid_w..yy * grid_w + grid_w];
            for px in &row[sx0..sx1.min(grid_w)] {
                let c = px.map(|v| v as f64);
                let l = lum(&c);
                if l >= 140.0 {
                    bright.push((l, c));
                }
            }
        }
        if bright.len() < 40 {
            continue;
        }
        let cut_idx = (bright.len() * 70) / 100;
        bright.select_nth_unstable_by(cut_idx, |a, b| a.0.total_cmp(&b.0));
        let top = &bright[cut_idx..];
        let med = [0, 1, 2].map(|ch| median(top.iter().map(|(_, c)| c[ch]).collect()));
        if lum(&med) >= 155.0 && chroma(&med) < 75.0 && med[1] - med[0] <= 38.0 && med[2] - med[0] <= 30.0 {
            strip_meds.push(med);
        }
    }
    if strip_meds.len() < 2 {
        return None;
    }
    let out = [0, 1, 2].map(|ch| median(strip_meds.iter().map(|m| m[ch]).collect()));
    // Strong green/cyan casts (G - R > 24) require >= 3 consistent borders so uncropped woodland/ocean cannot mimic a collar.
    if out[1] - out[0] > 24.0 && strip_meds.len() < 3 {
        return None;
    }
    Some(out)
}

/// Measure the anchors of opaque RGB pixels without a collar fallback.
pub fn measure(px: &[[u8; 3]]) -> Option<Anchors> {
    measure_with_collar(px, None)
}

/// Measure paper, ink, woodland tint, and water anchors from interior pixels plus an optional
/// physical collar paper prior (rescues 99% forested / 99% ocean quads where interior clearings
/// are below threshold). None if too few samples or no plausible paper colour.
pub fn measure_with_collar(px: &[[u8; 3]], collar: Option<Rgb>) -> Option<Anchors> {
    if px.len() < 1000 {
        return None;
    }
    let lum_p98 = percentile_lum(px, 0.98);
    let lum_floor = (lum_p98 - 22.0).max(140.0);

    // Tier 1: Crisp near-neutral bright clearings (down to 0.05%) — strict chroma < 12 excludes
    // pale cyan lake fills (e.g. [237, 252, 252]) that would otherwise add a warm peach cast.
    let neut_floor = (lum_p98 - 18.0).max(160.0);
    let neut_cand: Vec<(u8, u8, u8, Rgb)> = px
        .iter()
        .filter_map(|p| {
            let c = p.map(|v| v as f64);
            (chroma(&c) < 12.0 && lum(&c) >= neut_floor && c[1] - c[0] <= 10.0 && c[2] - c[0] <= 10.0)
                .then_some((p[0], p[1], p[2], c))
        })
        .collect();
    let mut paper: Option<Rgb> = None;
    let neut_min = ((px.len() as f64 * NEUTRAL_SPARSE_SHARE) as usize).max(60);
    if neut_cand.len() >= neut_min {
        let mut hist = vec![0usize; 4096];
        for &(r, g, b, _) in &neut_cand {
            hist[((r as usize >> 4) << 8) | ((g as usize >> 4) << 4) | (b as usize >> 4)] += 1;
        }
        let bin_min = (neut_cand.len() / 20).max(30);
        let centre = |i: usize| -> Rgb { [((i >> 8) * 16 + 8) as f64, (((i >> 4) & 15) * 16 + 8) as f64, ((i & 15) * 16 + 8) as f64] };
        let best_bin = (0..4096)
            .filter(|&i| hist[i] >= bin_min)
            .max_by(|&a, &b| lum(&centre(a)).total_cmp(&lum(&centre(b))));
        let seed = match best_bin {
            Some(bin) => {
                let mut sum = [0.0; 3];
                let mut n = 0.0_f64;
                for &(r, g, b, c) in &neut_cand {
                    if (((r as usize >> 4) << 8) | ((g as usize >> 4) << 4) | (b as usize >> 4)) == bin {
                        sum[0] += c[0];
                        sum[1] += c[1];
                        sum[2] += c[2];
                        n += 1.0;
                    }
                }
                sum.map(|v| v / n.max(1.0))
            }
            None => [0, 1, 2].map(|ch| median(neut_cand.iter().map(|x| x.3[ch]).collect())),
        };
        let neut_pts: Vec<Rgb> = neut_cand.into_iter().map(|x| x.3).collect();
        let (refined, _) = refine_f64(&neut_pts, seed, 9.0);
        if lum(&refined) >= lum_floor {
            paper = Some(refined);
        }
    }

    // Tier 2: Dense (>= 2%) histogram peak passing strict paper_like, refined ONLY inside paper_like
    // pixels with tight radius 9.0 so nearby large water/woodland peaks cannot drag paper down.
    if paper.is_none() {
        let mut hist = vec![0usize; 4096];
        for p in px {
            hist[((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4)] += 1;
        }
        let min_peak = (px.len() as f64 * PEAK_SHARE) as usize;
        let centre = |i: usize| -> Rgb { [((i >> 8) * 16 + 8) as f64, (((i >> 4) & 15) * 16 + 8) as f64, ((i & 15) * 16 + 8) as f64] };
        let mut cand_peaks: Vec<Rgb> = (0..4096)
            .filter(|&i| hist[i] >= min_peak)
            .map(centre)
            .filter(|c| paper_like(c, lum_floor, 75.0))
            .collect();
        cand_peaks.sort_by(|a, b| lum(b).total_cmp(&lum(a)));
        if !cand_peaks.is_empty() {
            let pl_pts: Vec<Rgb> = px.iter().map(|p| p.map(|v| v as f64)).filter(|c| paper_like(c, lum_floor, 75.0)).collect();
            for seed in cand_peaks {
                let (refined, n) = refine_f64(&pl_pts, seed, 9.0);
                if n * 2 >= min_peak && paper_like(&refined, lum_floor, 75.0) {
                    paper = Some(refined);
                    break;
                }
            }
        }
    }

    // Tier 3: Physical collar paper from outer printed margin when interior clearings are scarce/obscured.
    if paper.is_none() {
        if let Some(c) = collar {
            if lum(&c) >= 150.0 && chroma(&c) < 75.0 && c[1] - c[0] <= 38.0 && c[2] - c[0] <= 30.0 {
                paper = Some(c);
            }
        }
    }

    // Tier 4: Brightest 20% of interior paper-like pixels (handles noisy or sparse yellowed scans).
    if paper.is_none() {
        let mut pl: Vec<(f64, Rgb)> = px
            .iter()
            .filter_map(|p| {
                let c = p.map(|v| v as f64);
                paper_like(&c, lum_floor, 85.0).then_some((lum(&c), c))
            })
            .collect();
        let min_sp = ((px.len() as f64 * SPARSE_SHARE) as usize).max(50);
        if pl.len() >= min_sp {
            let cut = (pl.len() * 80) / 100;
            pl.select_nth_unstable_by(cut, |a, b| a.0.total_cmp(&b.0));
            let top = &pl[cut..];
            let med = [0, 1, 2].map(|ch| median(top.iter().map(|(_, c)| c[ch]).collect()));
            let pts: Vec<Rgb> = pl.into_iter().map(|(_, c)| c).collect();
            let (refined, _) = refine_f64(&pts, med, 10.0);
            if paper_like(&refined, lum_floor, 85.0) {
                paper = Some(refined);
            }
        }
    }

    let paper = paper?;
    if lum(&paper) < 140.0 {
        return None;
    }

    // Paper-normalize all samples so ink, woodland, and water classification is invariant to yellowed
    // or scanner-cast paper.
    let g_norm = paper.map(|p| (255.0 / p.max(1.0)).clamp(0.55, 1.85));
    let to_wb = |p: &[u8; 3]| -> Rgb { [p[0] as f64 * g_norm[0], p[1] as f64 * g_norm[1], p[2] as f64 * g_norm[2]] };

    // Ink: darkest ~1% of pixels, preferring near-neutral dark linework when available so dark forest
    // or brown contours do not pollute black-point neutralization.
    let mut dark_neut: Vec<(f64, [u8; 3])> = Vec::new();
    let mut all_ls: Vec<(f64, usize)> = Vec::with_capacity(px.len());
    for (i, p) in px.iter().enumerate() {
        let wb = to_wb(p);
        let l = lum(&wb);
        all_ls.push((l, i));
        if l < 145.0 && chroma(&wb) < 40.0 {
            dark_neut.push((l, *p));
        }
    }
    let neut_ink_min = (px.len() / 1000).max(50);
    let ink = if dark_neut.len() >= neut_ink_min && px.len() >= 1000 {
        let k = ((px.len() * 15) / 1000).min(dark_neut.len()).max(1);
        dark_neut.select_nth_unstable_by(k - 1, |a, b| a.0.total_cmp(&b.0));
        let mut sum = [0.0; 3];
        for &(_, p) in &dark_neut[..k] {
            for c in 0..3 {
                sum[c] += p[c] as f64 / k as f64;
            }
        }
        sum
    } else {
        let k = (px.len() / 100).max(1);
        all_ls.select_nth_unstable_by(k - 1, |a, b| a.0.total_cmp(&b.0));
        let mut sum = [0.0; 3];
        for &(_, i) in &all_ls[..k] {
            for c in 0..3 {
                sum[c] += px[i][c] as f64 / k as f64;
            }
        }
        sum
    };

    // Woodland tint (paper-normalized green / yellow-green cluster).
    let wood_min = ((px.len() as f64 * TINT_SPARSE_SHARE) as usize).max(20);
    let wood_raw: Vec<[u8; 3]> = px.iter().copied().filter(|p| is_woodland_wb(&to_wb(p))).collect();
    let tint = if wood_raw.len() >= wood_min {
        let mut hist = vec![0usize; 4096];
        for p in &wood_raw {
            hist[((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4)] += 1;
        }
        let bin = (0..4096).max_by_key(|&i| hist[i]).unwrap_or(0);
        let seed_pts: Vec<Rgb> = wood_raw
            .iter()
            .filter(|p| (((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4)) == bin)
            .map(|p| p.map(|v| v as f64))
            .collect();
        let seed = if seed_pts.is_empty() {
            [((bin >> 8) * 16 + 8) as f64, (((bin >> 4) & 15) * 16 + 8) as f64, ((bin & 15) * 16 + 8) as f64]
        } else {
            [0, 1, 2].map(|ch| seed_pts.iter().map(|q| q[ch]).sum::<f64>() / seed_pts.len() as f64)
        };
        let all_pts: Vec<Rgb> = wood_raw.iter().map(|p| p.map(|v| v as f64)).collect();
        let (c, n) = refine_f64(&all_pts, seed, 12.0);
        (n * 4 >= wood_min && lum(&c) > lum(&ink) + 25.0).then_some(c)
    } else {
        None
    };

    // Water fill (paper-normalized cyan/blue cluster).
    let wet_raw: Vec<[u8; 3]> = px.iter().copied().filter(|p| is_water_wb(&to_wb(p))).collect();
    let water = (wet_raw.len() as f64 >= px.len() as f64 * WATER_SHARE).then(|| {
        let key = |p: &[u8; 3]| ((p[0] as usize >> 3) << 10) | ((p[1] as usize >> 3) << 5) | (p[2] as usize >> 3);
        let mut h = vec![0usize; 1 << 15];
        for p in &wet_raw {
            h[key(p)] += 1;
        }
        let mode = (0..h.len()).max_by_key(|&i| h[i]).unwrap_or(0);
        let mut sum = [0.0; 3];
        let mut cnt = 0.0_f64;
        for p in wet_raw.iter().filter(|p| key(p) == mode) {
            for c in 0..3 {
                sum[c] += p[c] as f64;
            }
            cnt += 1.0;
        }
        let seed = sum.map(|v| v / cnt.max(1.0));
        let all_pts: Vec<Rgb> = wet_raw.iter().map(|p| p.map(|v| v as f64)).collect();
        refine_f64(&all_pts, seed, 12.0).0
    });

    Some(Anchors { paper, ink, tint, water, samples: px.len() })
}

/// Fit a conservative 2D illumination plane `p_c(u, v) = center_c + dx_c*u + dy_c*v` over a
/// `6 x 6` grid of the interior 70% window when uneven scanner lighting/foxing exceeds 3 RGB
/// across quadrants and explains >= 35% of spatial paper variance. Returns `None` on uniform
/// sheets or sheets without well-distributed interior paper.
pub fn fit_spatial_plane(scan: &ScanSample, paper: &Rgb) -> Option<SpatialPlane> {
    let (w, h) = (scan.grid_w, scan.grid_h);
    if w < 64 || h < 64 || scan.full.len() != w * h {
        return None;
    }
    let ix0 = (w * 15) / 100;
    let ix1 = (w * 85) / 100;
    let iy0 = (h * 15) / 100;
    let iy1 = (h * 85) / 100;
    let iw = (ix1 - ix0).max(1);
    let ih = (iy1 - iy0).max(1);

    const G: usize = 6;
    let mut sum_rgb = [[[0.0f64; 3]; G]; G];
    let mut count = [[0usize; G]; G];
    let tol2 = 18.0 * 18.0;
    let min_lum = lum(paper) - 18.0;

    for y in iy0..iy1 {
        let gy = (((y - iy0) * G) / ih).min(G - 1);
        let row = &scan.full[y * w..y * w + w];
        for (x, &p) in row.iter().enumerate().take(ix1).skip(ix0) {
            if p[0] as u16 + p[1] as u16 + p[2] as u16 == 0 {
                continue;
            }
            let c = p.map(|v| v as f64);
            if lum(&c) >= min_lum && dist2(&c, paper) <= tol2 {
                let gx = (((x - ix0) * G) / iw).min(G - 1);
                sum_rgb[gy][gx][0] += c[0];
                sum_rgb[gy][gx][1] += c[1];
                sum_rgb[gy][gx][2] += c[2];
                count[gy][gx] += 1;
            }
        }
    }

    let mut obs: Vec<(f64, f64, Rgb)> = Vec::new();
    let (mut min_u, mut max_u, mut min_v, mut max_v) = (1.0f64, -1.0f64, 1.0f64, -1.0f64);
    for gy in 0..G {
        for gx in 0..G {
            let n = count[gy][gx];
            if n >= 40 {
                let u = ((gx as f64 + 0.5) / G as f64) * 2.0 - 1.0;
                let v = ((gy as f64 + 0.5) / G as f64) * 2.0 - 1.0;
                min_u = min_u.min(u);
                max_u = max_u.max(u);
                min_v = min_v.min(v);
                max_v = max_v.max(v);
                obs.push((u, v, [sum_rgb[gy][gx][0] / n as f64, sum_rgb[gy][gx][1] / n as f64, sum_rgb[gy][gx][2] / n as f64]));
            }
        }
    }
    if obs.len() < 10 || (max_u - min_u) < 0.8 || (max_v - min_v) < 0.8 {
        return None;
    }

    // Solve 3x3 normal equations for (1, u, v) once, apply to each channel.
    let mut xtx = [[0.0f64; 3]; 3];
    for &(u, v, _) in &obs {
        let r = [1.0, u, v];
        for i in 0..3 {
            for j in 0..3 {
                xtx[i][j] += r[i] * r[j];
            }
        }
    }
    let det = xtx[0][0] * (xtx[1][1] * xtx[2][2] - xtx[1][2] * xtx[2][1])
        - xtx[0][1] * (xtx[1][0] * xtx[2][2] - xtx[1][2] * xtx[2][0])
        + xtx[0][2] * (xtx[1][0] * xtx[2][1] - xtx[1][1] * xtx[2][0]);
    if det.abs() < 1e-6 {
        return None;
    }

    let mut dx = [0.0; 3];
    let mut dy = [0.0; 3];
    let mut max_amp = 0.0f64;
    let (mut var0, mut var_r) = (0.0f64, 0.0f64);

    for ch in 0..3 {
        let mut xty = [0.0f64; 3];
        let mut mean_y = 0.0f64;
        for &(u, v, c) in &obs {
            mean_y += c[ch];
            xty[0] += c[ch];
            xty[1] += u * c[ch];
            xty[2] += v * c[ch];
        }
        mean_y /= obs.len() as f64;
        let sol = solve_3x3(xtx, xty)?;
        let (a, mut bx, mut cy) = (sol[0], sol[1], sol[2]);
        let amp = bx.abs() + cy.abs();
        if amp > 18.0 {
            let s = 18.0 / amp;
            bx *= s;
            cy *= s;
        }
        max_amp = max_amp.max(bx.abs() + cy.abs());
        dx[ch] = bx;
        dy[ch] = cy;
        for &(u, v, c) in &obs {
            var0 += (c[ch] - mean_y).powi(2);
            var_r += (c[ch] - (a + bx * u + cy * v)).powi(2);
        }
    }

    if max_amp < 3.0 || var0 <= 1e-6 || var_r > 0.65 * var0 {
        return None;
    }
    Some(SpatialPlane { center: *paper, dx, dy })
}

fn solve_3x3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for i in 0..3 {
        let piv = (i..3).max_by(|&r1, &r2| a[r1][i].abs().total_cmp(&a[r2][i].abs()))?;
        a.swap(i, piv);
        b.swap(i, piv);
        let d = a[i][i];
        if d.abs() < 1e-9 {
            return None;
        }
        for r in (i + 1)..3 {
            let f = a[r][i] / d;
            for c in i..3 {
                a[r][c] -= f * a[i][c];
            }
            b[r] -= f * b[i];
        }
    }
    let mut x = [0.0; 3];
    for i in (0..3).rev() {
        let mut s = b[i];
        for c in (i + 1)..3 {
            s -= a[i][c] * x[c];
        }
        x[i] = s / a[i][i];
    }
    Some(x)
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

/// Affine colour transform summary: `out[c] = m[c][0]*r + m[c][1]*g + m[c][2]*b + m[c][3]`, on 0..255.
pub type Matrix = [[f64; 4]; 3];

/// White-balance gain limits per channel and overall tonal-stretch limits.
const WB_GAIN: (f64, f64) = (0.55, 1.85);
const STRETCH: (f64, f64) = (0.8, 2.0);
/// Smallest paper-ink luminance spread for which the contrast curve bends (else linear slope 1).
const MIN_SPREAD: f64 = 60.0;
/// Anchor closer than this in opponent chroma after Stage 1 is indistinguishable from paper noise.
const MIN_ANCHOR_CHROMA: f64 = 8.0;
/// Pale/faded printed water is still water: lower detection floors (paper-normalized B-R, G-R).
/// Paper stays untouched because the LUT weight ramps from `PAPER_NOISE_CHROMA` upwards.
const WATER_MIN_BR: f64 = 10.0;
const WATER_MIN_GR: f64 = 5.5;
/// Smallest opponent chroma of a water anchor (after Stage 1) that is still distinguishable.
const MIN_WATER_ANCHOR_CHROMA: f64 = 6.0;
/// Pixels below this opponent chroma (after Stage 1) are paper noise: zero hue-anchor weight.
const PAPER_NOISE_CHROMA: f64 = 4.0;
/// Per-sheet chroma-gain range applied to a pixel's deviation from the measured anchor
/// (`target chroma / anchor chroma`, clamped): a saturated/misdetected anchor cannot keep excess
/// plate chroma, a pale one cannot over-amplify.
const CHROMA_GAIN: (f64, f64) = (0.5, 2.5);
/// Calibrated opponent chroma saturates (tanh) at `target * factor + slack`: the fixed target
/// colour is the anchor, never exceeded by more than this.
const WOOD_CAP_FACTOR: f64 = 1.3;
const WATER_CAP_FACTOR: f64 = 1.2;
const CAP_SLACK: f64 = 2.0;
/// Hue gate on pixels relative to the TARGET hue (cosine ramp lo..hi): yellow/tan never dragged.
const WOOD_HUE_GATE: (f64, f64) = (0.6, 0.85);
/// Woodland-family gate (cosine to the target hue, ramp lo..hi) for the "lime" branch: yellow-green
/// plate pixels far from the sheet's measured anchor hue (1950s yellow-green woodland plates) are
/// pulled to the target woodland colour instead of being left untouched.
const WOOD_LIME_GATE: (f64, f64) = (0.4, 0.65);
/// A measured woodland anchor further than this (cosine to target hue, in stage-1 space) is a
/// lime/yellow plate, not target-like woodland: the sheet is calibrated from the target colour itself.
const WOOD_ANCHOR_MIN_COS: f64 = 0.8;
/// Brightness of the lime branch's (R+G)/2 plateau below which line-work darkening is kept.
const LIME_RG_PLATEAU: f64 = 236.0;
const WATER_HUE_GATE: (f64, f64) = (0.4, 0.65);

/// Brightness curve on each (neutralized) channel: with deficit `d = lp - v` below paper,
/// `out = white - (d + k*d^2)`. Slope 1 at paper, steeper towards ink -> standard black.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Curve {
    pub lp: f64,
    pub k: f64,
    pub white: f64,
}

impl Curve {
    pub fn eval_unclamped(&self, v: f64) -> f64 {
        let d = self.lp - v;
        if d <= 0.0 {
            self.white - d
        } else {
            self.white - (d + self.k * d * d)
        }
    }
    pub fn eval(&self, v: f64) -> f64 {
        self.eval_unclamped(v).clamp(0.0, 255.0)
    }
    pub fn lut(&self) -> [u8; 256] {
        std::array::from_fn(|i| self.eval(i as f64).round() as u8)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct HueAnchor {
    is_tint: bool,
    s1: Rgb,
    unit: Rgb,
    chroma: f64,
    lum: f64,
    delta: Rgb,
    /// Opponent-space unit hue and chroma of the fixed target colour.
    tgt_unit: Rgb,
    tgt_chroma: f64,
    /// Chroma gain on a pixel's deviation from the anchor (`CHROMA_GAIN` clamped).
    gain_k: f64,
    /// Fixed target colour (the lime branch maps woodland-family pixels onto it).
    target: Rgb,
}

/// High-precision 33x33x33 tetrahedral 3D colour lookup table storing unclamped/interpolated
/// `[f32; 3]` targets so bright highlights (`>= paper`) interpolate cleanly to 255 without
/// boundary clipping.
#[derive(Debug, Clone)]
pub struct Lut3d {
    table: Vec<[f32; 3]>,
}

const LUT_N: usize = 33;

impl Lut3d {
    #[inline]
    fn idx(r: usize, g: usize, b: usize) -> usize {
        (r * LUT_N + g) * LUT_N + b
    }

    #[inline]
    pub fn eval_rgb(&self, rgb: &Rgb) -> Rgb {
        let scale = (LUT_N - 1) as f64 / 255.0;
        let sr = (rgb[0] * scale).clamp(0.0, (LUT_N - 1) as f64 - 1e-6);
        let sg = (rgb[1] * scale).clamp(0.0, (LUT_N - 1) as f64 - 1e-6);
        let sb = (rgb[2] * scale).clamp(0.0, (LUT_N - 1) as f64 - 1e-6);
        let (ir, ig, ib) = (sr.floor() as usize, sg.floor() as usize, sb.floor() as usize);
        let (fx, fy, fz) = (sr - ir as f64, sg - ig as f64, sb - ib as f64);

        let p000 = self.table[Self::idx(ir, ig, ib)];
        let p111 = self.table[Self::idx(ir + 1, ig + 1, ib + 1)];
        let (v1, v2, w0, w1, w2, w3) = if fx >= fy {
            if fy >= fz {
                (self.table[Self::idx(ir + 1, ig, ib)], self.table[Self::idx(ir + 1, ig + 1, ib)], 1.0 - fx, fx - fy, fy - fz, fz)
            } else if fx >= fz {
                (self.table[Self::idx(ir + 1, ig, ib)], self.table[Self::idx(ir + 1, ig, ib + 1)], 1.0 - fx, fx - fz, fz - fy, fy)
            } else {
                (self.table[Self::idx(ir, ig, ib + 1)], self.table[Self::idx(ir + 1, ig, ib + 1)], 1.0 - fz, fz - fx, fx - fy, fy)
            }
        } else if fz > fy {
            (self.table[Self::idx(ir, ig, ib + 1)], self.table[Self::idx(ir, ig + 1, ib + 1)], 1.0 - fz, fz - fy, fy - fx, fx)
        } else if fz > fx {
            (self.table[Self::idx(ir, ig + 1, ib)], self.table[Self::idx(ir, ig + 1, ib + 1)], 1.0 - fy, fy - fz, fz - fx, fx)
        } else {
            (self.table[Self::idx(ir, ig + 1, ib)], self.table[Self::idx(ir + 1, ig + 1, ib)], 1.0 - fy, fy - fx, fx - fz, fz)
        };
        [0, 1, 2].map(|c| (w0 * p000[c] as f64 + w1 * v1[c] as f64 + w2 * v2[c] as f64 + w3 * p111[c] as f64).clamp(0.0, 255.0))
    }

    #[inline]
    pub fn eval_u8(&self, rgb: [u8; 3]) -> [u8; 3] {
        let out = self.eval_rgb(&rgb.map(|v| v as f64));
        [out[0].round() as u8, out[1].round() as u8, out[2].round() as u8]
    }
}

/// Complete colour correction for one sheet: white balance + neutral ink alignment + contrast
/// curve + selective hue-cone placement for woodland and water.
#[derive(Debug, Clone, PartialEq)]
pub struct Correction {
    pub matrix: Matrix,
    pub curve: Option<Curve>,
    pub gains: Rgb,
    lp: f64,
    spread: f64,
    ink_wb: Rgb,
    d_ink: Rgb,
    neutralize_ink: bool,
    hue_anchors: Vec<HueAnchor>,
    pub has_tint: bool,
    pub has_water: bool,
}

impl Correction {
    /// Evaluate Stage 1 (white balance, neutral-dark ink cast removal, brightness curve) without
    /// hard clamping highlights so 3D LUT interpolation remains smooth across `paper`.
    fn stage1_unclamped(&self, c: &Rgb) -> Rgb {
        let mut x = [0, 1, 2].map(|i| c[i] * self.gains[i]);
        if self.neutralize_ink && self.spread >= 50.0 {
            let xl = lum(&x);
            let xch = chroma(&x);
            let t_dark = ((self.lp - xl) / self.spread).clamp(0.0, 1.0).powf(2.0);
            let w_neut = (-(xch / 75.0).powi(2)).exp();
            for i in 0..3 {
                x[i] -= (t_dark * w_neut) * self.d_ink[i];
            }
        }
        match &self.curve {
            Some(cv) => x.map(|v| cv.eval_unclamped(v).max(0.0)),
            None => x.map(|v| v.max(0.0)),
        }
    }

    /// Evaluate the exact continuous transform on one `[r, g, b]` colour in `0..255`.
    pub fn apply_unclamped(&self, c: &Rgb) -> Rgb {
        let s1 = self.stage1_unclamped(c);
        if self.hue_anchors.is_empty() {
            return s1;
        }
        let s1_c = s1.map(|v| v.clamp(0.0, 255.0));
        let s1_lum = lum(&s1_c);
        let mean = (s1_c[0] + s1_c[1] + s1_c[2]) / 3.0;
        let vec = [s1_c[0] - mean, s1_c[1] - mean, s1_c[2] - mean];
        let norm = (vec[0] * vec[0] + vec[1] * vec[1] + vec[2] * vec[2]).sqrt();
        if norm < 1e-6 {
            return s1;
        }
        let u_hat = vec.map(|v| v / norm);

        let mut shift = [0.0; 3];
        let mut total_w = 0.0;
        let (mut cap_num, mut tc_num) = (0.0, 0.0);
        let has_stretch = self.curve.is_some_and(|cv| cv.k > 0.0015);
        for a in &self.hue_anchors {
            let cos_th = u_hat[0] * a.unit[0] + u_hat[1] * a.unit[1] + u_hat[2] * a.unit[2];
            let mut ang = ((cos_th - 0.68) / 0.25).clamp(0.0, 1.0);
            ang = ang * ang * (3.0 - 2.0 * ang);
            let cos_t = u_hat[0] * a.tgt_unit[0] + u_hat[1] * a.tgt_unit[1] + u_hat[2] * a.tgt_unit[2];
            let gate = if a.is_tint { WOOD_HUE_GATE } else { WATER_HUE_GATE };
            let mut hg = ((cos_t - gate.0) / (gate.1 - gate.0)).clamp(0.0, 1.0);
            hg = hg * hg * (3.0 - 2.0 * hg);
            ang *= hg;
            if a.is_tint {
                // Lime branch: woodland-family pixels outside the anchor cone (yellow-green plate on
                // yellowed 1950s sheets) go to the target colour; (R+G)/2 sets the plateau so line
                // work over the plate keeps its darkness.
                let mut hl = ((cos_t - WOOD_LIME_GATE.0) / (WOOD_LIME_GATE.1 - WOOD_LIME_GATE.0)).clamp(0.0, 1.0);
                hl = hl * hl * (3.0 - 2.0 * hl);
                // Family: green >= red, with R-G tolerance growing only for a deep blue deficit (G-B > 70: yellow-olive
                // plate) so tan/khaki and orange-brown contours are excluded and clearly above blue (cyan water and
                // blue-greens excluded: G-B must exceed the cyan range, ramping in over 8..18).
                let rg_allow = 8.0 + 14.0 * ((s1_c[1] - s1_c[2] - 70.0) / 40.0).clamp(0.0, 1.0);
                let fam = ((s1_c[1] - s1_c[0] + rg_allow) / 8.0).clamp(0.0, 1.0) * ((s1_c[1] - s1_c[2] - 8.0) / 10.0).clamp(0.0, 1.0);
                let outside = 1.0 - ang;
                if hl > 0.0 && fam > 0.0 && outside > 0.0 {
                    let mut c_w = ((norm - PAPER_NOISE_CHROMA) / (a.tgt_chroma.max(8.0) - PAPER_NOISE_CHROMA)).clamp(0.0, 1.0);
                    c_w = c_w * c_w * (3.0 - 2.0 * c_w);
                    let l_w = ((s1_lum - 45.0) / (0.65 * a.lum - 45.0).max(30.0)).clamp(0.0, 1.0);
                    let w2 = hl * fam * outside * c_w * l_w;
                    if w2 > 0.0 {
                        let dev = (s1_c[0] + s1_c[1]) * 0.5 - LIME_RG_PLATEAU;
                        let d_eff = if dev < 0.0 { dev * ((-dev - 6.0) / 24.0).clamp(0.0, 1.0) } else { 0.0 };
                        for ch in 0..3 {
                            shift[ch] += w2 * (a.target[ch] + d_eff - s1_c[ch]);
                        }
                        cap_num += w2 * (a.tgt_chroma * WOOD_CAP_FACTOR + CAP_SLACK);
                        tc_num += w2 * a.tgt_chroma;
                        total_w += w2;
                    }
                }
            }
            if ang <= 0.0 {
                continue;
            }
            if a.is_tint {
                // Allow slightly yellowed green woodland grains (R up to G+10) while still rejecting warm brown/red contours.
                ang *= ((s1_c[1] - s1_c[0] + 12.0) / 10.0).clamp(0.0, 1.0);
                ang *= ((s1_c[1] - s1_c[2] + 6.0) / 10.0).clamp(0.0, 1.0);
            } else {
                ang *= ((s1_c[2] - s1_c[0] - 3.0) / 7.0).clamp(0.0, 1.0);
                ang *= ((s1_c[1] - s1_c[0] - 0.5) / 6.0).clamp(0.0, 1.0);
            }
            let ratio = norm / a.chroma.max(1e-6);
            // Smooth ramp in absolute chroma: paper noise (< PAPER_NOISE_CHROMA) gets zero weight,
            // full weight from 60% of the anchor chroma (pale anchors ramp over a few counts).
            let full_at = (0.6 * a.chroma).max(PAPER_NOISE_CHROMA + 3.0);
            let mut c_w = ((norm - PAPER_NOISE_CHROMA) / (full_at - PAPER_NOISE_CHROMA)).clamp(0.0, 1.0);
            c_w = c_w * c_w * (3.0 - 2.0 * c_w);
            let denom_l = (0.65 * a.lum - 45.0).max(30.0);
            let l_w = ((s1_lum - 45.0) / denom_l).clamp(0.0, 1.0);
            let w = ang * c_w * l_w;
            if w > 0.0 {
                // When the sheet's contrast curve stretched plate grain around the anchor, gently
                // compress local plate variation back toward the clean target inside the plateau.
                let damp = if has_stretch {
                    0.35 * ang * ((ratio - 0.6) / 0.4).clamp(0.0, 1.0) * ((s1_lum - 0.75 * a.lum) / (0.25 * a.lum).max(10.0)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dev = [0, 1, 2].map(|ch| s1_c[ch] - a.s1[ch]);
                let dev_mean = (dev[0] + dev[1] + dev[2]) / 3.0;
                for ch in 0..3 {
                    let s_ch = a.delta[ch] - damp * dev[ch] + (a.gain_k - 1.0) * (dev[ch] - dev_mean);
                    shift[ch] += w * s_ch;
                }
                let f = if a.is_tint { WOOD_CAP_FACTOR } else { WATER_CAP_FACTOR };
                cap_num += w * (a.tgt_chroma * f + CAP_SLACK);
                tc_num += w * a.tgt_chroma;
                total_w += w;
            }
        }
        if total_w <= 0.0 {
            return s1;
        }
        let denom = total_w.max(1.0);
        let clamp_blend = total_w.min(1.0);
        let out: Rgb = [0, 1, 2].map(|ch| {
            let base = s1[ch] + (s1_c[ch] - s1[ch]) * clamp_blend;
            base + shift[ch] / denom
        });
        // Soft cap: calibrated chroma saturates just above the fixed target chroma (the target
        // colour is the anchor), so saturated lime woodland / over-strong water cannot survive.
        let (tc, cap) = (tc_num / total_w, cap_num / total_w);
        let (ov, on) = opp_chroma(&out);
        if on > tc && cap > tc + 1e-6 {
            let new_n = tc + (cap - tc) * ((on - tc) / (cap - tc)).tanh();
            let scale = 1.0 + (new_n / on - 1.0) * clamp_blend;
            let mean = (out[0] + out[1] + out[2]) / 3.0;
            return [0, 1, 2].map(|ch| mean + ov[ch] * scale);
        }
        out
    }

    pub fn apply(&self, c: &Rgb) -> Rgb {
        self.apply_unclamped(c).map(|v| v.clamp(0.0, 255.0))
    }

    pub fn build_lut(&self) -> Lut3d {
        let mut table = Vec::with_capacity(LUT_N * LUT_N * LUT_N);
        let step = 255.0 / (LUT_N - 1) as f64;
        for ir in 0..LUT_N {
            let r = ir as f64 * step;
            for ig in 0..LUT_N {
                let g = ig as f64 * step;
                for ib in 0..LUT_N {
                    let b = ib as f64 * step;
                    let out = self.apply_unclamped(&[r, g, b]);
                    table.push([out[0] as f32, out[1] as f32, out[2] as f32]);
                }
            }
        }
        Lut3d { table }
    }

    fn is_diagonal(&self) -> bool {
        (0..3).all(|o| (0..3).all(|i| o == i || self.matrix[o][i] == 0.0))
    }
}

fn opp_chroma(c: &Rgb) -> (Rgb, f64) {
    let mean = (c[0] + c[1] + c[2]) / 3.0;
    let v = [c[0] - mean, c[1] - mean, c[2] - mean];
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (v, n)
}

/// Compute the full nonlinear colour calibration for one sheet to the fixed USGS standard:
///   1. white balance gains: paper -> neutral standard paper luminance;
///   2. neutral-dark black-point alignment: neutral black ink -> `std.ink` cast;
///   3. tonal brightness curve: paper -> standard white, ink -> standard black (faint sheets protected);
///   4. selective hue-cone & chroma-ratio calibration for woodland tint and water fill.
///
/// Returns `None` when the correction is already within identity tolerance.
pub fn fix(a: &Anchors, std: &Standard, woodland: Option<Rgb>, water: Option<Rgb>, _px: &[[u8; 3]]) -> Option<Correction> {
    let lp = lum(&a.paper);
    let gains = a.paper.map(|p| (lp / p.max(1.0)).clamp(WB_GAIN.0, WB_GAIN.1));
    let wb = |c: &Rgb| [0, 1, 2].map(|i| c[i] * gains[i]);
    let ink_wb = wb(&a.ink);
    let lk = lum(&ink_wb);
    let (w, b) = (lum(&std.paper), lum(&std.ink));
    let spread = lp - lk;

    let curve = if spread >= MIN_SPREAD {
        let target = (w - b).clamp(STRETCH.0 * spread, STRETCH.1 * spread);
        let k = ((target - spread) / (spread * spread)).max(-0.45 / spread);
        Curve { lp, k, white: w }
    } else {
        Curve { lp, k: 0.0, white: w }
    };

    let mut matrix = [[0.0; 4]; 3];
    for c in 0..3 {
        matrix[c][c] = gains[c];
    }

    let ink_ch = chroma(&ink_wb);
    let neutralize_ink = spread >= 50.0 && ink_ch < 55.0;
    let d_ink = if neutralize_ink {
        ink_wb.map(|v| v - lk)
    } else {
        [0.0; 3]
    };

    let mut base = Correction {
        matrix,
        curve: Some(curve),
        gains,
        lp,
        spread,
        ink_wb,
        d_ink,
        neutralize_ink,
        hue_anchors: Vec::new(),
        has_tint: false,
        has_water: false,
    };

    if let (Some(t), Some(wood)) = (a.tint, woodland) {
        let t1 = base.stage1_unclamped(&t).map(|v| v.clamp(0.0, 255.0));
        let (v, n) = opp_chroma(&t1);
        let unit = v.map(|x| x / n.max(1e-9));
        let (tv, tn) = opp_chroma(&wood);
        let (tgt_unit, cos_tgt) = if tn >= 1.0 {
            let tu = tv.map(|x| x / tn);
            (tu, unit[0] * tu[0] + unit[1] * tu[1] + unit[2] * tu[2])
        } else {
            (unit, 1.0)
        };
        // The anchor and the hue gate live in the white-balanced + curved space (stage 1), so
        // yellowed paper is already neutralised here. A cluster far from the target hue is a
        // lime / yellow-green plate (not a rejection: that plate IS the sheet's woodland): calibrate from the target colour itself and let the
        // lime branch pull the plate onto it. Only a cluster outside the woodland family at all
        // (khaki, tan) is rejected.
        let lime_plate = tn >= 1.0 && cos_tgt < WOOD_ANCHOR_MIN_COS;
        if n >= MIN_ANCHOR_CHROMA && t1[1] - t1[2] > 6.0 && t1[1] >= t1[0] - 8.0 && cos_tgt >= WOOD_LIME_GATE.0 {
            let (s1, unit, chroma, gain_k) = if lime_plate && tn >= 1.0 {
                (wood, tgt_unit, tn, 1.0)
            } else {
                (t1, unit, n, (tn / n).clamp(CHROMA_GAIN.0, CHROMA_GAIN.1))
            };
            base.hue_anchors.push(HueAnchor {
                is_tint: true,
                s1,
                unit,
                chroma,
                lum: lum(&s1),
                delta: [0, 1, 2].map(|c| wood[c] - s1[c]),
                tgt_unit,
                tgt_chroma: tn,
                gain_k,
                target: wood,
            });
            base.has_tint = true;
        }
    }
    if let (Some(wat), Some(w_tgt)) = (a.water, water) {
        let w1 = base.stage1_unclamped(&wat).map(|v| v.clamp(0.0, 255.0));
        let (v, n) = opp_chroma(&w1);
        let (tv, tn) = opp_chroma(&w_tgt);
        let unit = v.map(|x| x / n.max(1e-9));
        let tgt_unit = if tn >= 1.0 { tv.map(|x| x / tn) } else { unit };
        if n >= MIN_WATER_ANCHOR_CHROMA && w1[2] - w1[0] > 6.0 {
            base.hue_anchors.push(HueAnchor {
                is_tint: false,
                s1: w1,
                unit,
                chroma: n,
                lum: lum(&w1),
                delta: [0, 1, 2].map(|c| w_tgt[c] - w1[c]),
                tgt_unit,
                tgt_chroma: tn,
                gain_k: (tn / n).clamp(CHROMA_GAIN.0, CHROMA_GAIN.1),
                target: w_tgt,
            });
            base.has_water = true;
        }
    }

    let identity = !base.has_tint
        && !base.has_water
        && (!neutralize_ink || d_ink.iter().all(|v| v.abs() < 2.0))
        && (0..3).all(|c| (gains[c] - 1.0).abs() < 0.002)
        && (curve.k * spread * spread).abs() < 0.5
        && (w - lp).abs() < 0.5;
    (!identity).then_some(base)
}

/// Apply a matrix to one colour (clamped to 0..255).
pub fn apply(m: &Matrix, c: &Rgb) -> Rgb {
    [0, 1, 2].map(|o| (m[o][0] * c[0] + m[o][1] * c[1] + m[o][2] * c[2] + m[o][3]).clamp(0.0, 255.0))
}

/// Sample the full raw scan (`~1600px` long side) into interior pixels (`frac` center window),
/// printed collar paper estimate (outside neatline), and full downsampled grid.
pub fn sample_scan_with_info(gdal: &Gdal, src: &Path, info: &serde_json::Value, frac: f64, work_stem: &Path) -> Result<ScanSample> {
    if let Ok((sw, sh, full)) = crate::raster::sample_rgb_full_grid_u8(src, SAMPLE_PX as usize) {
        if !full.is_empty() {
            return Ok(build_scan_sample(sw, sh, full, frac));
        }
    }
    let size = info.get("size").and_then(|v| v.as_array()).context("size missing in gdalinfo")?;
    let w = size.first().and_then(|v| v.as_f64()).context("width")?;
    let h = size.get(1).and_then(|v| v.as_f64()).context("height")?;
    let scale = (SAMPLE_PX as f64 / w.max(h)).min(1.0);
    let (sw, sh) = ((w * scale).round().max(1.0) as usize, (h * scale).round().max(1.0) as usize);
    let bin = work_stem.with_extension("sample.bin");
    if let Some(p) = bin.parent() {
        std::fs::create_dir_all(p)?;
    }
    let args: Vec<std::ffi::OsString> = [
        "-q",
        "-of",
        "ENVI",
        "-co",
        "INTERLEAVE=BIP",
        "-ot",
        "Byte",
        "-b",
        "1",
        "-b",
        "2",
        "-b",
        "3",
        "-r",
        "nearest",
        "-outsize",
    ]
    .iter()
    .map(Into::into)
    .chain([sw.to_string().into(), sh.to_string().into(), src.as_os_str().to_owned(), bin.as_os_str().to_owned()])
    .collect();
    let res = gdal.run("gdal_translate", &args).with_context(|| format!("sampling {}", src.display()));
    let raw = if res.is_ok() { std::fs::read(&bin) } else { Err(std::io::Error::other("skipped")) };
    for ext in ["sample.bin", "sample.hdr"] {
        let _ = std::fs::remove_file(work_stem.with_extension(ext));
    }
    let _ = std::fs::remove_file(PathBuf::from(format!("{}.sample.bin.aux.xml", work_stem.display())));
    res?;
    let raw = raw?;
    anyhow::ensure!(raw.len() >= sw * sh * 3, "short colour sample");
    let full: Vec<[u8; 3]> = raw[..sw * sh * 3].as_chunks::<3>().0.to_vec();
    Ok(build_scan_sample(sw, sh, full, frac))
}

fn build_scan_sample(sw: usize, sh: usize, full: Vec<[u8; 3]>, frac: f64) -> ScanSample {
    let f = frac.clamp(0.1, 1.0);
    let margin = (1.0 - f) * 0.5;
    let x0 = (sw as f64 * margin).round() as usize;
    let x1 = (sw as f64 * (1.0 - margin)).round().min(sw as f64) as usize;
    let y0 = (sh as f64 * margin).round() as usize;
    let y1 = (sh as f64 * (1.0 - margin)).round().min(sh as f64) as usize;
    let mut interior = Vec::with_capacity((x1.saturating_sub(x0)) * (y1.saturating_sub(y0)));
    for y in y0..y1 {
        let row = &full[y * sw..y * sw + sw];
        for &p in &row[x0..x1] {
            if p[0] as u16 + p[1] as u16 + p[2] as u16 > 0 {
                interior.push(p);
            }
        }
    }
    let collar = extract_collar_paper(sw, sh, &full);
    ScanSample { interior, collar, grid_w: sw, grid_h: sh, full }
}

/// Sample the centre `frac` of a raster directly into RGB triples (nearest-neighbour).
pub fn sample_window(gdal: &Gdal, src: &Path, frac: f64, work_stem: &Path) -> Result<Vec<[u8; 3]>> {
    let info = gdal.info_json(src)?;
    sample_window_with_info(gdal, src, &info, frac, work_stem)
}

/// Sample the centre `frac` of a raster using already-fetched `gdalinfo` JSON (or direct Rust TIFF decode).
pub fn sample_window_with_info(gdal: &Gdal, src: &Path, info: &serde_json::Value, frac: f64, work_stem: &Path) -> Result<Vec<[u8; 3]>> {
    if let Ok(px) = crate::raster::sample_rgb_window_u8(src, frac, SAMPLE_PX as usize) {
        if !px.is_empty() {
            return Ok(px);
        }
    }
    Ok(sample_scan_with_info(gdal, src, info, frac, work_stem)?.interior)
}

/// Wrap `src` in a lightweight VRT fallback when direct uncompressed TIFF transformation cannot be used.
pub fn write_vrt(gdal: &Gdal, src: &Path, corr: Option<&Correction>, out: &Path) -> Result<PathBuf> {
    let Some(corr) = corr else {
        return Ok(src.to_path_buf());
    };
    let lin = out.with_extension("lin.vrt");
    gdal.run("gdal_translate", &["-q".as_ref(), "-of".as_ref(), "VRT".as_ref(), "-b".as_ref(), "1".as_ref(), "-b".as_ref(), "2".as_ref(), "-b".as_ref(), "3".as_ref(), src.as_os_str(), lin.as_os_str()])?;
    let m = &corr.matrix;
    if corr.is_diagonal() {
        let mut xml = std::fs::read_to_string(&lin)?;
        let bands: Vec<_> = xml.match_indices("</SimpleSource>").map(|(i, _)| i).collect();
        anyhow::ensure!(bands.len() == 3, "expected 3 RGB bands in {}", lin.display());
        for c in (0..3).rev() {
            let pos = bands[c];
            xml.insert_str(pos, &format!("  <ScaleOffset>{:.6}</ScaleOffset>\n      <ScaleRatio>{:.6}</ScaleRatio>\n    ", m[c][3], m[c][c]));
        }
        std::fs::write(&lin, xml)?;
    } else {
        let xml = std::fs::read_to_string(&lin)?;
        let mut parts: Vec<String> = xml.split("<VRTRasterBand").map(str::to_string).collect();
        anyhow::ensure!(parts.len() == 4, "expected 3 RGB bands in {}", lin.display());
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

    fn srgb_lab(c: &Rgb) -> [f64; 3] {
        let f = |v: f64| {
            let v = v / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        let (r, g, b) = (f(c[0]), f(c[1]), f(c[2]));
        let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
        let t = |v: f64| if v > 0.008856 { v.cbrt() } else { 7.787 * v + 16.0 / 116.0 };
        let (fx, fy, fz) = (t(x), t(y), t(z));
        [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
    }

    /// Real-scan diagnostic (ignored): `HISTOPO_COLOR_SCANS=id,id,.. HISTOPO_COLOR_TAG=old|new`.
    /// Prints woodland Lab / lime fraction per sheet and dumps the corrected sample as PPM.
    #[test]
    #[ignore]
    fn real_scan_woodland_report() {
        let ids = std::env::var("HISTOPO_COLOR_SCANS").unwrap_or_default();
        let tag = std::env::var("HISTOPO_COLOR_TAG").unwrap_or_else(|_| "new".into());
        let out = std::env::var("HISTOPO_COLOR_OUT").unwrap_or_else(|_| "/tmp".into());
        let dl = std::env::var("HISTOPO_COLOR_DL").unwrap_or_else(|_| "/Volumes/Asher 2TB/histopo-work/cache/downloads".into());
        let std = Standard::from_config(&crate::config::ColorConfig::default());
        let cfg = crate::config::ColorConfig::default();
        let tgt = woodland_target(&cfg).unwrap();
        let tl = srgb_lab(&tgt);
        let tc = (tl[1] * tl[1] + tl[2] * tl[2]).sqrt();
        println!("target wood {:?} Lab {:?} chroma {:.1}", tgt, tl, tc);
        for id in ids.split(',').filter(|s| !s.is_empty()) {
            let path = std::path::PathBuf::from(&dl).join(format!("{id}.tif"));
            let (sw, sh, full) = crate::raster::sample_rgb_full_grid_u8(&path, SAMPLE_PX as usize).unwrap();
            let scan = build_scan_sample(sw, sh, full.clone(), 0.7);
            let a = measure_with_collar(&scan.interior, scan.collar).unwrap();
            let plane = fit_spatial_plane(&scan, &a.paper);
            let corr = fix(&a, &std, woodland_target(&cfg), water_target(&cfg), &scan.interior);
            let lut = corr.as_ref().map(|c| c.build_lut());
            let g = a.paper.map(|p| (255.0 / p.max(1.0)).clamp(0.55, 1.85));
            let mut ppm = Vec::with_capacity(sw * sh * 3);
            let (mut n, mut sl, mut sa, mut sb, mut sc, mut lime) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            let mut sp = [0.0; 3];
            let mut np: f64 = 0.0;
            for y in 0..sh {
                for x in 0..sw {
                    let p = full[y * sw + x];
                    let q = match &plane {
                        Some(pl) => pl.apply(x as f64 / sw as f64 * 2.0 - 1.0, y as f64 / sh as f64 * 2.0 - 1.0, p),
                        None => p,
                    };
                    let o = match &lut {
                        Some(l) => l.eval_u8(q),
                        None => q,
                    };
                    ppm.extend_from_slice(&o);
                    let inside = x * 100 >= sw * 15 && x * 100 <= sw * 85 && y * 100 >= sh * 15 && y * 100 <= sh * 85;
                    if !inside {
                        continue;
                    }
                    let wbp = [p[0] as f64 * g[0], p[1] as f64 * g[1], p[2] as f64 * g[2]];
                    if is_woodland_wb(&wbp) {
                        let l = srgb_lab(&o.map(|v| v as f64));
                        let c = (l[1] * l[1] + l[2] * l[2]).sqrt();
                        let h = l[2].atan2(l[1]).to_degrees().rem_euclid(360.0);
                        n += 1.0;
                        sl += l[0];
                        sa += l[1];
                        sb += l[2];
                        sc += c;
                        if (70.0..110.0).contains(&h) && c > tc * 1.3 {
                            lime += 1.0;
                        }
                    }
                    if chroma(&wbp) < 12.0 && lum(&wbp) > 235.0 {
                        for i in 0..3 {
                            sp[i] += o[i] as f64;
                        }
                        np += 1.0;
                    }
                }
            }
            let m = |v: f64| if n > 0.0 { v / n } else { f64::NAN };
            let nn = np.max(1.0);
            println!(
                "{id} [{tag}] tint={:?} has_tint={} woodpx={} Lab=({:.1},{:.1},{:.1}) chroma={:.1} lime={:.3} paper_out=({:.0},{:.0},{:.0})",
                a.tint.map(|t| t.map(|v| v.round())),
                corr.as_ref().is_some_and(|c| c.has_tint),
                n as usize,
                m(sl), m(sa), m(sb), m(sc), m(lime),
                sp[0] / nn, sp[1] / nn, sp[2] / nn
            );
            if let Some(c) = &corr {
                if std::env::var("HISTOPO_COLOR_DEBUG").is_ok() {
                    for an in &c.hue_anchors {
                        println!("  anchor tint={} s1={:?} unit={:?} chroma={:.1} tgt_unit={:?} tgt_c={:.1} gain_k={:.2}", an.is_tint, an.s1.map(|v| v.round()), an.unit.map(|v| (v * 100.0).round() / 100.0), an.chroma, an.tgt_unit.map(|v| (v * 100.0).round() / 100.0), an.tgt_chroma, an.gain_k);
                    }
                    // bins: (cos to anchor) x lime-ness of output
                    let mut cnt = [[0usize; 2]; 6];
                    let mut samp = Vec::new();
                    for (i, p) in full.iter().enumerate() {
                        let wbp = [p[0] as f64 * g[0], p[1] as f64 * g[1], p[2] as f64 * g[2]];
                        if !is_woodland_wb(&wbp) { continue; }
                        let s1 = c.stage1_unclamped(&p.map(|v| v as f64)).map(|v| v.clamp(0.0, 255.0));
                        let (v, n) = opp_chroma(&s1);
                        let an = &c.hue_anchors[0];
                        let cos_a = (v[0] * an.unit[0] + v[1] * an.unit[1] + v[2] * an.unit[2]) / n.max(1e-9);
                        let cos_t = (v[0] * an.tgt_unit[0] + v[1] * an.tgt_unit[1] + v[2] * an.tgt_unit[2]) / n.max(1e-9);
                        let o = c.apply(&p.map(|v| v as f64));
                        let l = srgb_lab(&o);
                        let ch = (l[1] * l[1] + l[2] * l[2]).sqrt();
                        let bi = ((cos_a + 1.0) * 2.5).floor().clamp(0.0, 5.0) as usize;
                        cnt[bi][(ch > 14.0) as usize] += 1;
                        if i % 9973 == 0 && samp.len() < 14 { samp.push((p.map(|v| v), s1.map(|v| v.round()), n.round(), (cos_a * 100.0).round() / 100.0, (cos_t * 100.0).round() / 100.0, o.map(|v| v.round()))); }
                    }
                    println!("  cos_anchor bins (low..high) [ok, hi-chroma]: {:?}", cnt);
                    for x in samp { println!("   raw {:?} s1 {:?} n {} cosA {} cosT {} out {:?}", x.0, x.1, x.2, x.3, x.4, x.5); }
                }
            }
            let mut f = std::fs::File::create(format!("{out}/{id}_{tag}.ppm")).unwrap();
            use std::io::Write;
            write!(f, "P6\n{sw} {sh}\n255\n").unwrap();
            f.write_all(&ppm).unwrap();
        }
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
        let c = fix(&a, &USGS_STANDARD, None, None, &[]).unwrap();
        let lut = c.build_lut();
        let p = lut.eval_rgb(&a.paper);
        assert!(p.iter().all(|v| *v > 253.0), "paper {p:?}");
        let k = lut.eval_rgb(&a.ink);
        assert!((lum(&k) - lum(&USGS_STANDARD.ink)).abs() < 4.0, "ink {k:?}");
        assert!(c.matrix[2][2] > c.matrix[0][0], "blue gain largest for yellow paper");
    }

    #[test]
    fn curve_keeps_light_tints_and_blackens_ink() {
        let a = Anchors { paper: [240.0, 240.0, 240.0], ink: [100.0, 100.0, 100.0], tint: None, water: None, samples: 1 };
        let c = fix(&a, &USGS_STANDARD, None, None, &[]).unwrap();
        let lut = c.build_lut();
        let t = lut.eval_rgb(&[220.0; 3]);
        assert!((255.0 - t[0] - 20.0).abs() < 4.0, "tint {t:?}");
        assert!(lut.eval_rgb(&a.ink)[0] < 40.0);
        let mid = lut.eval_rgb(&[130.0, 130.0, 130.0]);
        assert!((mid[0] - mid[1]).abs() < 0.5 && (mid[1] - mid[2]).abs() < 0.5, "grey stays grey {mid:?}");
        let c_lut = c.curve.unwrap().lut();
        assert!(c_lut.windows(2).all(|w| w[0] <= w[1]), "curve is monotonic");
        // an already-standard sheet is left alone
        let std = Anchors { paper: [255.0; 3], ink: [32.4; 3], tint: None, water: None, samples: 1 };
        assert!(fix(&std, &USGS_STANDARD, None, None, &[]).is_none());
    }

    #[test]
    fn faded_yellow_woodland_and_water_hit_targets_without_cross_spill() {
        // Obey City 1950: yellowed paper, woodland faded to yellow
        let a = Anchors { paper: [249.0, 249.0, 212.0], ink: [94.0, 89.0, 26.0], tint: Some([242.0, 241.0, 136.0]), water: None, samples: 1 };
        let px = synth([249, 249, 212], [94, 89, 26], [242, 241, 136]);
        let c = fix(&a, &USGS_STANDARD, Some(USGS_WOODLAND), None, &px).unwrap();
        let lut = c.build_lut();
        let t = lut.eval_rgb(&a.tint.unwrap());
        let plain = fix(&a, &USGS_STANDARD, None, None, &px).unwrap().apply(&a.tint.unwrap());
        assert!(t[2] > plain[2] + 20.0 && t[1] >= t[0], "woodland bluer/greener: {t:?} vs {plain:?}");
        assert!(lut.eval_rgb(&a.paper).iter().all(|v| *v > 253.0));
        assert!((lum(&lut.eval_rgb(&a.ink)) - lum(&fix(&a, &USGS_STANDARD, None, None, &px).unwrap().apply(&a.ink))).abs() < 1.0);

        // Woodland + water calibrated independently without cross-talk, brown/red untouched by tint/water deltas
        let bw = Anchors { paper: [244.0, 254.0, 195.5], ink: [94.0, 111.0, 75.0], tint: Some([112.7, 223.8, 37.4]), water: Some([155.6, 220.7, 197.9]), samples: 1 };
        let wood_t = [226.5, 240.0, 222.0];
        let cw = fix(&bw, &USGS_STANDARD, Some(wood_t), Some(USGS_WATER), &[]).unwrap().build_lut();
        let out_wood = cw.eval_rgb(&bw.tint.unwrap());
        let out_water = cw.eval_rgb(&bw.water.unwrap());
        assert!(dist2(&out_wood, &wood_t) < 16.0, "wood {out_wood:?}");
        assert!(dist2(&out_water, &USGS_WATER) < 16.0, "water {out_water:?}");
        let brown_with = cw.eval_rgb(&[165.0, 110.0, 75.0]);
        let brown_plain = fix(&bw, &USGS_STANDARD, None, None, &[]).unwrap().build_lut().eval_rgb(&[165.0, 110.0, 75.0]);
        assert!(dist2(&brown_with, &brown_plain) < 4.0, "brown spilled: {brown_with:?} vs {brown_plain:?}");
    }

    #[test]
    fn woodland_step_leaves_water_alone_when_water_target_none() {
        let a = Anchors { paper: [248.0, 249.0, 238.0], ink: [88.0, 102.0, 73.0], tint: Some([196.0, 220.0, 151.0]), water: Some([187.0, 243.0, 242.0]), samples: 1 };
        let px = synth([248, 249, 238], [88, 102, 73], [196, 220, 151]);
        let with = fix(&a, &USGS_STANDARD, Some(USGS_WOODLAND), None, &px).unwrap().apply(&a.water.unwrap());
        let without = fix(&a, &USGS_STANDARD, None, None, &px).unwrap().apply(&a.water.unwrap());
        assert!(dist2(&with, &without) < 4.0, "water {with:?} vs {without:?}");
    }

    const DEEP_WOOD: Rgb = [226.5, 240.0, 222.0];

    fn std_sheet(tint: Option<Rgb>, water: Option<Rgb>) -> Anchors {
        Anchors { paper: [255.0; 3], ink: [35.0, 31.0, 32.0], tint, water, samples: 1 }
    }

    #[test]
    fn saturated_lime_woodland_is_capped_near_target_chroma() {
        let a = std_sheet(Some([150.0, 225.0, 60.0]), None);
        let lut = fix(&a, &USGS_STANDARD, Some(DEEP_WOOD), None, &[]).unwrap().build_lut();
        let tgt_c = chroma(&DEEP_WOOD);
        let (_, anchor_n) = opp_chroma(&lut.eval_rgb(&a.tint.unwrap()));
        assert!(anchor_n <= tgt_c * WOOD_CAP_FACTOR + CAP_SLACK + 0.5, "anchor chroma {anchor_n}");
        // even stronger lime pixels near the anchor never exceed the cap
        for p in [[140.0, 235.0, 40.0], [170.0, 230.0, 70.0], [150.0, 225.0, 60.0]] {
            let (_, n) = opp_chroma(&lut.eval_rgb(&p));
            assert!(n <= tgt_c * WOOD_CAP_FACTOR + CAP_SLACK + 0.5, "{p:?} -> chroma {n}");
        }
    }

    #[test]
    fn pale_woodland_is_deepened_to_target() {
        let a = std_sheet(Some([244.0, 250.0, 238.0]), None);
        let c = fix(&a, &USGS_STANDARD, Some(DEEP_WOOD), None, &[]).unwrap();
        let exact = c.apply(&a.tint.unwrap());
        assert!(dist2(&exact, &DEEP_WOOD) < 2.0, "pale woodland exact {exact:?}");
        // 33^3 grid spacing (~8) limits the interpolated result on a very pale anchor
        let out = c.build_lut().eval_rgb(&a.tint.unwrap());
        assert!(dist2(&out, &DEEP_WOOD) < 60.0 && out[1] - out[2] > 12.0, "pale woodland lut {out:?}");
    }

    #[test]
    fn yellow_tan_is_not_dragged_to_green() {
        let a = std_sheet(Some([196.0, 220.0, 151.0]), None);
        let c = fix(&a, &USGS_STANDARD, Some(DEEP_WOOD), None, &[]).unwrap();
        let plain = fix(&a, &USGS_STANDARD, None, None, &[]).map(|c| c.build_lut());
        let lut = c.build_lut();
        for tan in [[230.0, 220.0, 170.0], [225.0, 215.0, 160.0], [215.0, 205.0, 150.0]] {
            let out = lut.eval_rgb(&tan);
            let base = plain.as_ref().map_or(tan, |l| l.eval_rgb(&tan));
            assert!(dist2(&out, &base) < 36.0, "tan {tan:?} dragged: {out:?} vs {base:?}");
            assert!(out[1] - out[0] < 8.0, "tan turned green {out:?}");
        }
    }

    #[test]
    fn yellowed_paper_lime_plate_woodland_lands_on_target() {
        // Kaneohe 1954: strongly yellowed paper, pale woodland anchor, but the bulk of the plate is
        // yellow-green (lime) far outside the anchor cone.
        let a = Anchors { paper: [253.4, 252.0, 203.8], ink: [38.5, 38.8, 15.4], tint: Some([213.5, 232.9, 176.5]), water: Some([211.4, 232.0, 182.2]), samples: 1 };
        let c = fix(&a, &USGS_STANDARD, Some(DEEP_WOOD), Some(USGS_WATER), &[]).unwrap();
        assert!(c.has_tint);
        let lut = c.build_lut();
        let tc = chroma(&DEEP_WOOD);
        for p in [[217.0, 241.0, 85.0], [210.0, 242.0, 71.0], [215.0, 230.0, 51.0], [219.0, 234.0, 179.0]] {
            let o = lut.eval_rgb(&p);
            let (_, n) = opp_chroma(&o);
            assert!(dist2(&o, &DEEP_WOOD) < 20.0f64.powi(2), "{p:?} -> {o:?}");
            assert!(n <= tc * WOOD_CAP_FACTOR + CAP_SLACK + 1.0, "{p:?} chroma {n}");
        }
        // paper stays white, brown contour and red/pink untouched by the woodland step
        let plain = fix(&a, &USGS_STANDARD, None, Some(USGS_WATER), &[]).unwrap().build_lut();
        assert!(lut.eval_rgb(&a.paper).iter().all(|v| *v > 253.0));
        for p in [[165.0, 110.0, 75.0], [225.0, 150.0, 140.0], [230.0, 220.0, 170.0], [215.0, 242.0, 246.0]] {
            assert!(dist2(&lut.eval_rgb(&p), &plain.eval_rgb(&p)) < 16.0, "{p:?} spilled: {:?} vs {:?}", lut.eval_rgb(&p), plain.eval_rgb(&p));
        }
    }

    #[test]
    fn yellow_plate_anchor_is_remapped_to_woodland_not_left_yellow() {
        // Hauula 1953: the measured "tint" is a yellow plate [246,249,134] (hue far from woodland).
        let a = Anchors { paper: [252.0, 253.0, 245.4], ink: [38.0, 38.0, 30.0], tint: Some([245.7, 249.2, 133.7]), water: None, samples: 1 };
        let c = fix(&a, &USGS_STANDARD, Some(DEEP_WOOD), None, &[]).unwrap();
        assert!(c.has_tint);
        let lut = c.build_lut();
        for p in [[246.0, 245.0, 129.0], [232.0, 246.0, 125.0], [251.0, 248.0, 133.0]] {
            let o = lut.eval_rgb(&p);
            assert!(dist2(&o, &DEEP_WOOD) < 20.0f64.powi(2), "yellow plate {p:?} -> {o:?}");
            assert!(o[1] >= o[0] - 2.0, "{o:?}");
        }
        // line work over the plate keeps its darkness; paper white; brown and tan untouched
        let dark = lut.eval_rgb(&[120.0, 125.0, 40.0]);
        assert!(lum(&dark) < 160.0, "dark line over plate washed out: {dark:?}");
        assert!(lut.eval_rgb(&a.paper).iter().all(|v| *v > 253.0));
        let plain = fix(&a, &USGS_STANDARD, None, None, &[]).unwrap().build_lut();
        for p in [[165.0, 110.0, 75.0], [230.0, 220.0, 170.0]] {
            assert!(dist2(&lut.eval_rgb(&p), &plain.eval_rgb(&p)) < 16.0, "{p:?}");
        }
    }

    #[test]
    fn khaki_woodland_anchor_is_rejected() {
        // misdetected yellow-tan "woodland": hue far from target, no woodland step at all
        let a = std_sheet(Some([225.0, 215.0, 150.0]), None);
        let c = fix(&a, &USGS_STANDARD, Some(DEEP_WOOD), None, &[]);
        assert!(c.is_none_or(|c| !c.has_tint));
    }

    #[test]
    fn faded_and_strong_water_both_land_near_target() {
        let mut outs = Vec::new();
        for w in [[236.0, 249.0, 250.0], [212.0, 238.0, 246.0], [150.0, 215.0, 240.0], [110.0, 190.0, 235.0]] {
            let a = std_sheet(None, Some(w));
            let lut = fix(&a, &USGS_STANDARD, None, Some(USGS_WATER), &[]).unwrap().build_lut();
            let out = lut.eval_rgb(&w);
            assert!(dist2(&out, &USGS_WATER) < 25.0, "water {w:?} -> {out:?}");
            outs.push(out);
        }
        // paper stays neutral on a sheet with faded water
        let a = std_sheet(None, Some([236.0, 249.0, 250.0]));
        let lut = fix(&a, &USGS_STANDARD, None, Some(USGS_WATER), &[]).unwrap().build_lut();
        let p = lut.eval_rgb(&[255.0; 3]);
        assert!(p.iter().all(|v| (*v - 255.0).abs() < 0.6), "paper {p:?}");
        let near = lut.eval_rgb(&[253.0, 254.0, 255.0]);
        assert!(near.iter().all(|v| *v > 251.0), "near paper {near:?}");
    }

    #[test]
    fn faded_water_is_detected_from_pixels() {
        let mut v = vec![[250u8, 250, 248]; 6000];
        v.extend(vec![[236u8, 246, 252]; 3000]);
        v.extend(vec![[40u8, 40, 40]; 400]);
        let a = measure(&v).unwrap();
        assert!(a.water.is_some(), "faded water not detected");
        assert!(a.paper.iter().all(|c| *c > 245.0));
    }

    #[test]
    fn faint_sheet_is_not_forced_to_black() {
        let a = Anchors { paper: [251.0, 250.0, 242.0], ink: [178.0, 184.0, 158.0], tint: None, water: None, samples: 1 };
        let c = fix(&a, &USGS_STANDARD, None, None, &[]).unwrap();
        let k = lum(&c.apply(&a.ink));
        assert!(k > 100.0 && k < 150.0, "{:?}", c.apply(&a.ink));
        assert!(c.apply(&a.paper).iter().all(|v| *v > 253.0));
    }

    #[test]
    fn rejects_water_woodland_and_contour_contamination_as_paper() {
        // Center Hill Dam lake
        let mut v = vec![[189u8, 240, 238]; 6000];
        v.extend(vec![[250u8, 250, 244]; 3000]);
        v.extend(vec![[60u8, 60, 50]; 1000]);
        let a = measure(&v).unwrap();
        assert!(dist2(&a.paper, &[250.0, 250.0, 244.0]) < 4.0, "paper {:?}", a.paper);

        // Pale woodland (102702 style: 60% pale green [232,252,213], 2.5% white paper [250,252,248])
        let mut v = vec![[232u8, 252, 213]; 6000];
        v.extend(vec![[250u8, 252, 248]; 250]);
        v.extend(vec![[60u8, 60, 50]; 400]);
        let a = measure(&v).unwrap();
        assert!(dist2(&a.paper, &[250.0, 252.0, 248.0]) < 9.0, "woodland grabbed as paper: {:?}", a.paper);

        // Shaded contour-woodland midtones below bright woodland (105071 style) must not become paper
        let mut v = vec![[218u8, 248, 180]; 5000];
        v.extend(vec![[194u8, 199, 136]; 1500]);
        v.extend(vec![[60u8, 50, 30]; 400]);
        assert!(measure(&v).is_none());
        // With collar paper supplied, rescues the dense forested sheet cleanly
        let a = measure_with_collar(&v, Some([252.0, 252.0, 252.0])).unwrap();
        assert!(dist2(&a.paper, &[252.0, 252.0, 252.0]) < 4.0);

        // Yellowed lake water (806657/807027 style) must never pose as paper
        let mut v = vec![[182u8, 226, 190]; 7000];
        v.extend(vec![[172u8, 227, 196]; 2000]);
        v.extend(vec![[73u8, 100, 68]; 400]);
        assert!(measure(&v).is_none());
        let a = measure_with_collar(&v, Some([234.0, 245.0, 181.0])).unwrap();
        assert!(dist2(&a.paper, &[234.0, 245.0, 181.0]) < 4.0);
        assert!(a.water.is_some());

        // Pale cyan water ([237, 252, 252]) must not drown out 0.8% crisp white paper ([248, 254, 252])
        let mut v = vec![[237u8, 252, 252]; 9000];
        v.extend(vec![[248u8, 254, 252]; 80]);
        v.extend(vec![[60u8, 60, 60]; 920]);
        let a = measure(&v).unwrap();
        assert!(dist2(&a.paper, &[248.0, 254.0, 252.0]) < 9.0, "pale water grabbed as paper: {:?}", a.paper);
    }

    #[test]
    fn green_cluster_is_not_paper() {
        let mut v = vec![[225u8, 249, 190]; 7000];
        v.extend(vec![[248u8, 250, 240]; 600]);
        v.extend(vec![[40u8, 40, 20]; 400]);
        let a = measure(&v).unwrap();
        assert!(dist2(&a.paper, &[248.0, 250.0, 240.0]) < 4.0, "paper {:?}", a.paper);
        let mut v = vec![[206u8, 238, 143]; 9000];
        v.extend(vec![[40u8, 40, 20]; 1000]);
        assert!(measure(&v).is_none());
    }

    #[test]
    fn scarce_paper_on_forested_sheet() {
        let mut v = vec![[216u8, 248, 168]; 6000];
        v.extend(vec![[232u8, 248, 184]; 2500]);
        v.extend(vec![[240u8, 252, 200]; 800]);
        v.extend(vec![[248u8, 247, 205]; 120]);
        v.extend(vec![[60u8, 50, 30]; 580]);
        let a = measure(&v).expect("sparse paper");
        assert!(dist2(&a.paper, &[248.0, 247.0, 205.0]) < 25.0, "paper {:?}", a.paper);
        let mut v = vec![[248u8, 248, 136]; 8000];
        v.extend(vec![[250u8, 250, 220]; 150]);
        v.extend(vec![[60u8, 50, 30]; 300]);
        let a = measure(&v).expect("paper from clearings");
        assert!(dist2(&a.paper, &[250.0, 250.0, 220.0]) < 25.0, "paper {:?}", a.paper);
        assert!(a.tint.is_some());
    }

    #[test]
    fn scattered_woodland_still_gets_a_tint() {
        let mut v = vec![[245u8, 244, 236]; 9000];
        for (i, g) in [[150u8, 205, 70], [158, 212, 78], [142, 198, 62], [165, 218, 90]].iter().enumerate() {
            v.extend(vec![*g; 150 + 10 * i]);
        }
        v.extend(vec![[60u8, 50, 30]; 300]);
        let a = measure(&v).unwrap();
        let t = a.tint.expect("sparse tint");
        assert!(t[1] - t[2] > 100.0 && t[1] > 190.0, "tint {t:?}");
        let mut v = vec![[240u8, 235, 185]; 9000];
        v.extend(vec![[236u8, 232, 168]; 400]);
        v.extend(vec![[60u8, 50, 30]; 300]);
        assert!(measure(&v).unwrap().tint.is_none());
    }

    #[test]
    fn noisy_scan_still_gets_paper() {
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

    #[test]
    fn spatial_plane_recovers_illumination_tilt_and_skips_uniform() {
        let (w, h) = (120usize, 120usize);
        let mut uniform = vec![[248u8, 249, 245]; w * h];
        let s_u = build_scan_sample(w, h, uniform.clone(), 0.7);
        assert!(fit_spatial_plane(&s_u, &[248.0, 249.0, 245.0]).is_none());

        for y in 0..h {
            let v = (y as f64 / h as f64 - 0.5) / 0.35;
            for x in 0..w {
                let u = (x as f64 / w as f64 - 0.5) / 0.35;
                uniform[y * w + x] = [
                    (244.0 + 8.0 * u).clamp(0.0, 255.0) as u8,
                    (246.0 + 6.0 * v).clamp(0.0, 255.0) as u8,
                    (240.0 + 8.0 * u).clamp(0.0, 255.0) as u8,
                ];
            }
        }
        let s_t = build_scan_sample(w, h, uniform, 0.7);
        let plane = fit_spatial_plane(&s_t, &[244.0, 246.0, 240.0]).expect("plane fitted");
        assert!(plane.dx[0] > 4.0 && plane.dy[1] > 3.0, "plane {plane:?}");
    }
}

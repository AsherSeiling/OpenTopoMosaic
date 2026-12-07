//! In-process warp (`clip.warper = "rust"`, the default; `"gdal"` selects per-sheet gdalwarp).
//!
//! Reproduces the one `gdalwarp` call `clip` makes (cutline + `-crop_to_cutline`, `-t_srs
//! EPSG:3857`, `-tr R R -tap`, `-r bilinear|average`, `-dstalpha`, optional GCP `-order n`) as
//! RGBA band-sequential bytes in memory:
//!
//! * Output window: cutline ring -> EPSG:3857 (PROJ, via `gdaltransform`), envelope snapped with
//!   gdalwarp's `-tap` rule (`floor(min/R + 1e-10)`, `ceil(max/R - 1e-10)`, size
//!   `(int)((max-min+R/2)/R)`).
//! * Coordinates: ONE `gdaltransform -i -t_srs EPSG:3857 [-order n] <dataset>` call maps a regular
//!   grid of target positions (every `S` px, S = 16, refined to 8/4 when needed) to source
//!   pixel/line. The datum shift / projection / GCP polynomial all stay in GDAL + PROJ. Pixels are
//!   mapped by bilinear interpolation between nodes; extra check points guarantee the
//!   interpolation error stays below `MAX_ERR_PX` (gdalwarp's own approximation limit is 0.125).
//! * Kernels: GDAL's 4-sample bilinear (up to 1.25x downsampling) and GDAL's area-weighted average.
//! * Cutline: polygon scan-converted at pixel centres (GDAL `GDALdllImageFilledPolygon` rule).
//!
//! Anything that cannot be reproduced returns `Err`; the caller then runs gdalwarp.

use anyhow::{bail, ensure, Context, Result};
use histopo_core::model::Bounds;
use histopo_core::{geom, Datum, Gdal};
use rayon::prelude::*;
use std::path::Path;

/// Bump when the Rust warp output could change for identical inputs (part of the reuse hash).
pub const RUST_WARP_VERSION: u32 = 2;
/// Max accepted source-pixel error of the node interpolation (gdalwarp's `-et` default is 0.125).
pub const MAX_ERR_PX: f64 = 0.05;
const STEPS: [usize; 3] = [16, 8, 4];
/// Bilinear stays GDAL's 4-sample formula over the whole `auto` range (target/native <= 1.2, i.e.
/// scale >= 0.83; verified bit-near-identical to `gdalwarp -et 0`). Stronger downsampling with an
/// explicit `bilinear` uses a stretched kernel in GDAL that is not reproduced: fall back.
const MIN_BILINEAR_SCALE: f64 = 0.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kernel {
    Bilinear,
    Average,
}

impl Kernel {
    /// Kernel for a gdalwarp `-r` name; None when the Rust warp does not implement it.
    pub fn parse(name: &str) -> Option<Kernel> {
        match name {
            "bilinear" => Some(Kernel::Bilinear),
            "average" => Some(Kernel::Average),
            _ => None,
        }
    }
}

pub struct Params<'a> {
    pub gdal: &'a Gdal,
    /// Dataset gdalwarp would read (source, or its `_shift.vrt` / `_gcp.vrt`); georeferencing only.
    pub transform_src: &'a Path,
    /// Raw 8-bit RGB / YCbCr-JPEG GeoTIFF that holds the pixels (same raster grid as `transform_src`).
    pub pixel_src: &'a Path,
    /// `-order n` for GCP sources (0 = none).
    pub order: u8,
    pub bounds: &'a Bounds,
    /// Gap-fill region: the cutline is this MultiPolygon (disjoint rectangles inside `bounds`)
    /// instead of the whole neatline. None for primary sheets.
    pub fill: Option<&'a histopo_core::FillRegion>,
    pub datum: &'a Datum,
    /// Vertices per neatline edge (`clip.densify`).
    pub densify: usize,
    /// Target pixel size (m, EPSG:3857).
    pub res: f64,
    pub kernel: Kernel,
    /// Raster size of `transform_src` (from gdalinfo); must equal the decoded pixel source.
    pub src_size: (usize, usize),
}

#[derive(Debug, Clone, Default)]
pub struct WarpStats {
    pub grid_step: usize,
    pub nodes: usize,
    pub max_err_px: f64,
    pub scale: [f64; 2],
    pub decode_secs: f64,
    pub transform_secs: f64,
    pub resample_secs: f64,
}

pub struct Warped {
    pub w: usize,
    pub h: usize,
    /// `[minx, miny, maxx, maxy]` in EPSG:3857.
    pub extent: [f64; 4],
    /// `[R | G | B | A]` planes, each `w * h`.
    pub bsq: Vec<u8>,
    pub stats: WarpStats,
}

/// gdalwarp's output grid for a cutline envelope with `-tap -tr res res`.
/// Returns `(x0, y1, w, h)` (west edge, north edge, pixels).
pub fn tap_window(env: [f64; 4], res: f64) -> (f64, f64, usize, usize) {
    let x0 = (env[0] / res + 1e-10).floor() * res;
    let y0 = (env[1] / res + 1e-10).floor() * res;
    let x1 = (env[2] / res - 1e-10).ceil() * res;
    let y1 = (env[3] / res - 1e-10).ceil() * res;
    let w = ((x1 - x0 + res / 2.0) / res) as usize;
    let h = ((y1 - y0 + res / 2.0) / res) as usize;
    (x0, y1, w, h)
}

/// Node grid: source pixel/line for target continuous pixel coordinates `(u, v)` (u = x, v = y,
/// pixel `i` covers `[i, i+1)`).
struct Mapper {
    s: usize,
    nx: usize,
    ny: usize,
    sx: Vec<f64>,
    sy: Vec<f64>,
}

impl Mapper {
    #[inline]
    fn eval(&self, u: f64, v: f64) -> (f64, f64) {
        let s = self.s as f64;
        let fu = u / s;
        let fv = v / s;
        let i = (fu.max(0.0) as usize).min(self.nx - 2);
        let j = (fv.max(0.0) as usize).min(self.ny - 2);
        let tu = fu - i as f64;
        let tv = fv - j as f64;
        let k00 = j * self.nx + i;
        let k10 = k00 + 1;
        let k01 = k00 + self.nx;
        let k11 = k01 + 1;
        let (w00, w10, w01, w11) = ((1.0 - tu) * (1.0 - tv), tu * (1.0 - tv), (1.0 - tu) * tv, tu * tv);
        (
            w00 * self.sx[k00] + w10 * self.sx[k10] + w01 * self.sx[k01] + w11 * self.sx[k11],
            w00 * self.sy[k00] + w10 * self.sy[k10] + w01 * self.sy[k01] + w11 * self.sy[k11],
        )
    }

    /// Source pixels per target pixel along target x and y near the window centre.
    fn local_src_per_dst(&self) -> [f64; 2] {
        let (ci, cj) = ((self.nx - 1) / 2, (self.ny - 1) / 2);
        let k = cj * self.nx + ci;
        let s = self.s as f64;
        let dx = ((self.sx[k + 1] - self.sx[k]).hypot(self.sy[k + 1] - self.sy[k])) / s;
        let dy = ((self.sx[k + self.nx] - self.sx[k]).hypot(self.sy[k + self.nx] - self.sy[k])) / s;
        [dx, dy]
    }
}

struct Built {
    mapper: Mapper,
    max_err: f64,
    /// Cutline vertices (EPSG:3857) in source pixel/line.
    ring_src: Vec<[f64; 2]>,
    secs: f64,
}

fn parse_pairs(out: &str, expect: usize) -> Result<Vec<[f64; 2]>> {
    let v: Vec<[f64; 2]> = out
        .lines()
        .map(|l| {
            let mut it = l.split_whitespace().map(|t| t.parse::<f64>());
            match (it.next(), it.next()) {
                (Some(Ok(a)), Some(Ok(b))) if a.is_finite() && b.is_finite() => Ok([a, b]),
                _ => bail!("gdaltransform: unusable line {l:?}"),
            }
        })
        .collect::<Result<_>>()?;
    ensure!(v.len() == expect, "gdaltransform returned {} of {expect} points", v.len());
    Ok(v)
}

/// Build the node mapping with one `gdaltransform` call (plus a second only when refining).
#[allow(clippy::too_many_arguments)]
fn build_mapper(p: &Params, x0: f64, y1: f64, w: usize, h: usize, ring3857: &[[f64; 2]]) -> Result<Built> {
    let t0 = std::time::Instant::now();
    let mut args: Vec<std::ffi::OsString> = vec!["-i".into(), "-t_srs".into(), "EPSG:3857".into(), "-output_xy".into()];
    if p.order > 0 {
        args.extend(["-order".into(), p.order.to_string().into()]);
    }
    args.push(p.transform_src.as_os_str().into());
    let mut ring_src = Vec::new();
    for (round, &s) in STEPS.iter().enumerate() {
        let nx = w.div_ceil(s) + 1;
        let ny = h.div_ceil(s) + 1;
        let nx = nx.max(2);
        let ny = ny.max(2);
        let mut input = String::with_capacity((nx * ny + 2048) * 40);
        let push = |input: &mut String, u: f64, v: f64| {
            use std::fmt::Write;
            let _ = writeln!(input, "{:.9} {:.9}", x0 + u * p.res, y1 - v * p.res);
        };
        for j in 0..ny {
            for i in 0..nx {
                push(&mut input, (i * s) as f64, (j * s) as f64);
            }
        }
        // Check points: centre and edge midpoints of an even spread of cells.
        let cells = (nx - 1) * (ny - 1);
        let nchk = cells.min(400);
        let mut checks: Vec<(f64, f64)> = Vec::new();
        for c in 0..nchk {
            let idx = if nchk == cells { c } else { (c as u128 * cells as u128 / nchk as u128) as usize };
            let (ci, cj) = (idx % (nx - 1), idx / (nx - 1));
            let (u, v) = ((ci * s) as f64, (cj * s) as f64);
            let hs = s as f64 / 2.0;
            for (du, dv) in [(hs, hs), (hs, 0.0), (0.0, hs)] {
                checks.push((u + du, v + dv));
            }
        }
        for &(u, v) in &checks {
            push(&mut input, u, v);
        }
        let ring_start_pts = if round == 0 { ring3857.len() } else { 0 };
        if round == 0 {
            for q in ring3857 {
                use std::fmt::Write;
                let _ = writeln!(input, "{:.9} {:.9}", q[0], q[1]);
            }
        }
        let out = p.gdal.run_stdin("gdaltransform", &args, Some(&input)).context("gdaltransform mapping")?;
        let total = nx * ny + checks.len() + ring_start_pts;
        let pts = parse_pairs(&out, total)?;
        let (nodes, rest) = pts.split_at(nx * ny);
        let (chk, ring) = rest.split_at(checks.len());
        if round == 0 {
            ring_src = ring.to_vec();
        }
        let mapper = Mapper { s, nx, ny, sx: nodes.iter().map(|q| q[0]).collect(), sy: nodes.iter().map(|q| q[1]).collect() };
        let mut max_err = 0.0f64;
        for (&(u, v), exact) in checks.iter().zip(chk) {
            let (ex, ey) = mapper.eval(u, v);
            max_err = max_err.max((ex - exact[0]).hypot(ey - exact[1]));
        }
        if max_err <= MAX_ERR_PX {
            return Ok(Built { mapper, max_err, ring_src, secs: t0.elapsed().as_secs_f64() });
        }
        if round == STEPS.len() - 1 {
            bail!("node interpolation error {max_err:.3} px exceeds {MAX_ERR_PX} px even at {s}-px spacing");
        }
    }
    unreachable!()
}

/// Scan-convert a polygon (target pixel space, closed or open ring) with GDAL's pixel-centre rule.
/// Returns half-open `[x_start, x_end)` spans for row `y`, clipped to `[0, w)`.
pub fn row_spans(ring: &[[f64; 2]], y: usize, w: usize, out: &mut Vec<(usize, usize)>) {
    out.clear();
    let dy = y as f64 + 0.5;
    let mut xs: Vec<f64> = Vec::new();
    let n = ring.len();
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        let (lo, hi) = if a[1] < b[1] { (a, b) } else { (b, a) };
        if lo[1] == hi[1] {
            continue;
        }
        if dy >= lo[1] && dy < hi[1] {
            xs.push(lo[0] + (dy - lo[1]) * (hi[0] - lo[0]) / (hi[1] - lo[1]));
        }
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    for pair in xs.as_chunks::<2>().0 {
        let s = (pair[0] + 0.5).floor().max(0.0);
        let e = (pair[1] + 0.5).floor().min(w as f64);
        if e > s {
            out.push((s as usize, e as usize));
        }
    }
}

struct Src<'a> {
    w: usize,
    h: usize,
    px: &'a [u8],
    /// Source pixels outside the cutline have density 0: they never become output pixels and are
    /// left out of every kernel's weights (renormalised), exactly like gdalwarp.
    mask: &'a SrcMask,
}

/// Cutline rasterised in SOURCE pixel space (what gdalwarp does: the cutline becomes a per-source-pixel
/// density, and a target pixel is written only when the source pixel it samples is inside).
struct SrcMask {
    row_start: Vec<u32>,
    spans: Vec<(u32, u32)>,
}

impl SrcMask {
    /// `rings` are disjoint polygons (a single one for a plain neatline).
    fn new(rings: &[&[[f64; 2]]], w: usize, h: usize) -> SrcMask {
        let mut row_start = Vec::with_capacity(h + 1);
        let mut spans = Vec::new();
        let mut tmp = Vec::new();
        for y in 0..h {
            row_start.push(spans.len() as u32);
            for ring in rings {
                row_spans(ring, y, w, &mut tmp);
                spans.extend(tmp.iter().map(|&(a, b)| (a as u32, b as u32)));
            }
        }
        row_start.push(spans.len() as u32);
        SrcMask { row_start, spans }
    }
    #[inline]
    fn inside(&self, x: i64, y: i64) -> bool {
        if x < 0 || y < 0 || y as usize + 1 >= self.row_start.len() {
            return false;
        }
        let (a, b) = (self.row_start[y as usize] as usize, self.row_start[y as usize + 1] as usize);
        self.spans[a..b].iter().any(|&(s, e)| (x as u32) >= s && (x as u32) < e)
    }
}

#[inline]
fn to_u8(v: f64) -> u8 {
    (v + 0.5).clamp(0.0, 255.0) as u8
}

impl Src<'_> {
    /// GDAL's 4-sample bilinear (`GWKBilinearResample4Sample`): source coordinate in pixel space.
    #[inline]
    fn bilinear4(&self, sx: f64, sy: f64) -> Option<[u8; 3]> {
        let (isx, isy) = ((sx + 1e-10).floor(), (sy + 1e-10).floor());
        if isx < 0.0 || isy < 0.0 || isx >= self.w as f64 || isy >= self.h as f64 || !self.mask.inside(isx as i64, isy as i64) {
            return None;
        }
        let (fx, fy) = (sx - 0.5, sy - 0.5);
        let (ix, iy) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - ix, fy - iy);
        let (ix, iy) = (ix as i64, iy as i64);
        let wts = [(1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty];
        let offs = [(0i64, 0i64), (1, 0), (0, 1), (1, 1)];
        let mut acc = [0.0f64; 3];
        let mut wsum = 0.0;
        for (wt, (dx, dy)) in wts.iter().zip(offs) {
            let (x, y) = (ix + dx, iy + dy);
            if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 || !self.mask.inside(x, y) {
                continue;
            }
            let o = (y as usize * self.w + x as usize) * 3;
            for c in 0..3 {
                acc[c] += wt * self.px[o + c] as f64;
            }
            wsum += wt;
        }
        if wsum <= 0.0 {
            return None;
        }
        Some([to_u8(acc[0] / wsum), to_u8(acc[1] / wsum), to_u8(acc[2] / wsum)])
    }

    /// GDAL's area-weighted average over the source footprint of a target pixel
    /// (bounding box of its UL / LR corners mapped to source space).
    #[inline]
    fn average(&self, (ax, ay): (f64, f64), (bx, by): (f64, f64)) -> Option<[u8; 3]> {
        let (xmin, xmax) = (ax.min(bx), ax.max(bx));
        let (ymin, ymax) = (ay.min(by), ay.max(by));
        let ix0 = ((xmin + 1e-10).floor().max(0.0)) as usize;
        let iy0 = ((ymin + 1e-10).floor().max(0.0)) as usize;
        let ix1 = ((xmax - 1e-10).ceil().min(self.w as f64)).max(0.0) as usize;
        let iy1 = ((ymax - 1e-10).ceil().min(self.h as f64)).max(0.0) as usize;
        if ix0 >= ix1 || iy0 >= iy1 {
            return None;
        }
        let mut acc = [0.0f64; 3];
        let mut wsum = 0.0;
        for y in iy0..iy1 {
            let wy = (ymax.min(y as f64 + 1.0) - ymin.max(y as f64)).max(0.0);
            if wy <= 0.0 {
                continue;
            }
            for x in ix0..ix1 {
                let wx = (xmax.min(x as f64 + 1.0) - xmin.max(x as f64)).max(0.0);
                if wx <= 0.0 || !self.mask.inside(x as i64, y as i64) {
                    continue;
                }
                let o = (y * self.w + x) * 3;
                let wt = wx * wy;
                for c in 0..3 {
                    acc[c] += wt * self.px[o + c] as f64;
                }
                wsum += wt;
            }
        }
        if wsum <= 0.0 {
            return None;
        }
        Some([to_u8(acc[0] / wsum), to_u8(acc[1] / wsum), to_u8(acc[2] / wsum)])
    }
}

/// Warp one sheet. See the module docs; any `Err` means "run gdalwarp instead".
pub fn warp(p: &Params) -> Result<Warped> {
    ensure!(p.res > 0.0 && p.res.is_finite(), "bad target resolution");
    let epsg = p.datum.geographic_epsg().context("no geographic CRS for datum")?;
    // Cutline exactly as written to the GeoJSON gdalwarp reads (9 decimals).
    let rings: Vec<Vec<[f64; 2]>> = match p.fill {
        Some(f) => geom::region_rings(f, p.densify),
        None => vec![geom::densified_ring(p.bounds, p.densify)],
    };
    let ring_lens: Vec<usize> = rings.iter().map(|r| r.len()).collect();
    let ring: Vec<[f64; 2]> = rings
        .into_iter()
        .flatten()
        .map(|q| [format!("{:.9}", q[0]).parse().unwrap_or(q[0]), format!("{:.9}", q[1]).parse().unwrap_or(q[1])])
        .collect();
    let ring3857 = geom::transform_points(p.gdal, &format!("EPSG:{epsg}"), "EPSG:3857", &ring)?;
    let mut env = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for q in &ring3857 {
        env = [env[0].min(q[0]), env[1].min(q[1]), env[2].max(q[0]), env[3].max(q[1])];
    }
    let (x0, y1, w, h) = tap_window(env, p.res);
    ensure!(w >= 2 && h >= 2 && w * h <= 1_500_000_000 / 4, "unreasonable output size {w}x{h}");

    let t0 = std::time::Instant::now();
    let (decoded, built) = rayon::join(|| histopo_core::raster::read_rgb_u8_interleaved(p.pixel_src), || build_mapper(p, x0, y1, w, h, &ring3857));
    let decode_secs = t0.elapsed().as_secs_f64();
    let (sw, sh, px) = decoded?;
    let built = built?;
    ensure!((sw, sh) == p.src_size, "pixel source is {sw}x{sh}, georeferenced dataset is {}x{}", p.src_size.0, p.src_size.1);
    // gdalwarp would intersect the crop window with the source footprint; we only reproduce the
    // case where the whole neatline lies inside the scan.
    for q in &built.ring_src {
        ensure!(q[0] >= -0.5 && q[1] >= -0.5 && q[0] <= sw as f64 + 0.5 && q[1] <= sh as f64 + 0.5, "cutline reaches outside the scan");
    }
    let mapper = &built.mapper;
    let per = mapper.local_src_per_dst();
    let scale = [1.0 / per[0], 1.0 / per[1]];
    if p.kernel == Kernel::Bilinear {
        ensure!(scale[0] >= MIN_BILINEAR_SCALE && scale[1] >= MIN_BILINEAR_SCALE, "bilinear downsampling by more than 1.25x is not reproduced (scale {scale:?})");
    }

    let mut ring_slices: Vec<&[[f64; 2]]> = Vec::with_capacity(ring_lens.len());
    let mut off = 0;
    for len in &ring_lens {
        ring_slices.push(&built.ring_src[off..off + len]);
        off += len;
    }
    let mask = SrcMask::new(&ring_slices, sw, sh);
    let src = Src { w: sw, h: sh, px: &px, mask: &mask };
    let n = w * h;
    let mut bsq = vec![0u8; 4 * n];
    let t1 = std::time::Instant::now();
    {
        let (r_p, rest) = bsq.split_at_mut(n);
        let (g_p, rest) = rest.split_at_mut(n);
        let (b_p, a_p) = rest.split_at_mut(n);
        let kernel = p.kernel;
        r_p.par_chunks_mut(w)
            .zip(g_p.par_chunks_mut(w))
            .zip(b_p.par_chunks_mut(w))
            .zip(a_p.par_chunks_mut(w))
            .enumerate()
            .for_each(|(y, (((rr, gg), bb), aa))| {
                let vc = y as f64 + 0.5;
                {
                    for x in 0..w {
                        let uc = x as f64 + 0.5;
                        let rgb = match kernel {
                            Kernel::Bilinear => {
                                let (sx, sy) = mapper.eval(uc, vc);
                                src.bilinear4(sx, sy)
                            }
                            Kernel::Average => {
                                let a = mapper.eval(x as f64, y as f64);
                                let b = mapper.eval(x as f64 + 1.0, y as f64 + 1.0);
                                src.average(a, b)
                            }
                        };
                        if let Some(c) = rgb {
                            rr[x] = c[0];
                            gg[x] = c[1];
                            bb[x] = c[2];
                            aa[x] = 255;
                        }
                    }
                }
            });
    }
    let stats = WarpStats {
        grid_step: mapper.s,
        nodes: mapper.nx * mapper.ny,
        max_err_px: built.max_err,
        scale,
        decode_secs,
        transform_secs: built.secs,
        resample_secs: t1.elapsed().as_secs_f64(),
    };
    Ok(Warped { w, h, extent: [x0, y1 - h as f64 * p.res, x0 + w as f64 * p.res, y1], bsq, stats })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_window_snaps_like_gdalwarp() {
        let res = 4.777314267823516;
        let env = [-9531729.17585571, 4317842.98082218, -9517813.69201244, 4335083.69491805];
        let (x0, y1, w, h) = tap_window(env, res);
        assert_eq!((w, h), (2914, 3610));
        assert!((x0 - -9531730.868361354).abs() < 1e-6 && (y1 - 4335087.840679629).abs() < 1e-6);
    }

    #[test]
    fn spans_use_pixel_centres() {
        // Square 2.0..6.0 x 1.0..3.0: rows 1,2 (centres 1.5, 2.5) inside; columns 2..6.
        let ring = [[2.0, 1.0], [6.0, 1.0], [6.0, 3.0], [2.0, 3.0], [2.0, 1.0]];
        let mut s = Vec::new();
        row_spans(&ring, 0, 10, &mut s);
        assert!(s.is_empty());
        row_spans(&ring, 1, 10, &mut s);
        assert_eq!(s, vec![(2, 6)]);
        row_spans(&ring, 2, 10, &mut s);
        assert_eq!(s, vec![(2, 6)]);
        row_spans(&ring, 3, 10, &mut s);
        assert!(s.is_empty());
        // Centres exactly on an edge follow GDAL's (left, right] rule: pixel 2 (centre 2.5) is out, pixel 5 (centre 5.5) is in.
        let ring = [[2.5, 1.0], [5.5, 1.0], [5.5, 3.0], [2.5, 3.0]];
        row_spans(&ring, 1, 10, &mut s);
        assert_eq!(s, vec![(3, 6)]);
    }

    #[test]
    fn kernels_on_ramp() {
        // 8x8 horizontal ramp, value = 10 * x.
        let mut px = vec![0u8; 8 * 8 * 3];
        for y in 0..8 {
            for x in 0..8 {
                for c in 0..3 {
                    px[(y * 8 + x) * 3 + c] = (10 * x) as u8;
                }
            }
        }
        let mask = SrcMask::new(&[&[[0.0, 0.0], [8.0, 0.0], [8.0, 8.0], [0.0, 8.0]][..]], 8, 8);
        let s = Src { w: 8, h: 8, px: &px, mask: &mask };
        // Pixel centre of column 3 (x = 3.5) -> exactly its value.
        assert_eq!(s.bilinear4(3.5, 4.5).unwrap()[0], 30);
        // Halfway between columns 3 and 4.
        assert_eq!(s.bilinear4(4.0, 4.5).unwrap()[0], 35);
        assert!(s.bilinear4(-0.2, 4.0).is_none());
        // Average of a 2x2 footprint over columns 2..4 = (20+30)/2 = 25.
        assert_eq!(s.average((2.0, 2.0), (4.0, 4.0)).unwrap()[0], 25);
    }
}

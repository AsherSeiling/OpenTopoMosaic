//! Pure-Rust external overviews (`<vrt>.ovr`) for the combined block VRT of `histopo combine`.
//!
//! Replaces the single huge `gdaladdo -ro -r average` process. The `.ovr` has the structure GDAL
//! itself writes for a 4-band (`-addalpha`) VRT, so `gdalinfo`/QGIS/MapServer pick it up exactly
//! as before (`GDALDefaultOverviews`: first IFD = overview 0, the rest are reduced-resolution
//! IFDs of it):
//!
//! * one IFD per level, `NewSubfileType = 1`, sizes `ceil(w / 2^k)` (cascaded `ceil(prev / 2)`,
//!   identical to gdaladdo's `ceil(w / f)`), no georeferencing tags;
//! * 4 samples (R, G, B, alpha), PHOTOMETRIC=RGB, ExtraSamples = unassociated alpha, JPEG
//!   compression with a shared `JPEGTables`, pixel interleaved, **no** colour transform and no
//!   chroma subsampling (a 4-component JPEG, as libtiff writes it for RGBA);
//! * tiles are 256 px (gdaladdo uses 128; any size is valid), fully transparent tiles are sparse
//!   (offset/bytecount 0, which GDAL reads as zeros = transparent).
//!
//! Pixels: level 1 is composited straight from the VRT's sources in VRT order (block COGs decoded
//! with `cog`, cross-block seam patches decoded here, later source on top where its alpha > 0),
//! so repaired seams show up. Higher levels are cascaded from the previous level's *unquantised*
//! pixels with the alpha-aware 2x2 rule of `cogwrite::downsample` (mean of the opaque pixels,
//! alpha 255 if any is opaque), the rule measured to match GDAL's average on RGBA VRTs.
//!
//! Differences from gdaladdo, all quality-neutral or better (see docs/specs/mosaic.md):
//! * the alpha component uses a unit quantisation table (RGB keeps the libjpeg quality table), so
//!   alpha stays exactly 0/255 instead of showing JPEG ringing;
//! * partial edge tiles are padded by replicating the last row/column instead of zeros;
//! * BigTIFF is chosen from the real encoded size.
//!
//! Memory model (state scale, e.g. 400k x 110k px): work proceeds in bands of 512 full-resolution
//! rows. A band is composited in column chunks of `CHUNK` px (bounded, one chunk per rayon task)
//! and reduced to one 256-row level-1 strip (`W/2 * 256 * 4` B = ~200 MB at 400k px); upper
//! levels cascade strip pairs, so at most one pending strip per level is alive (geometric sum
//! ~ 2x the level-1 strip). Encoded tiles are spooled to per-level temp files. No full level is
//! ever held.

use crate::cog::{tiffmini, Cog};
use crate::cogwrite::{build_ifd, downsample, e_arr, e_ascii, e_long, e_short, jpeg_segments, set_next_ifd, Ent, Strip};
use anyhow::{bail, ensure, Context, Result};
use rayon::prelude::*;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Output tile size (px).
const T: usize = 256;
/// Full-resolution column chunk composited per task (multiple of 2*T; tile aligned).
const CHUNK: usize = 4096;
const GDAL_META: &str = "<GDALMetadata><Item name=\"RESAMPLING\" sample=\"0\">AVERAGE</Item></GDALMetadata>";

#[derive(Debug, Clone, Default)]
pub struct OvrStats {
    pub levels: usize,
    pub tiles: usize,
    pub tiles_sparse: usize,
    pub bytes: u64,
    pub bigtiff: bool,
}

// ---------------------------------------------------------------- sources

/// libjpeg `jpeg_set_quality` luma table (Annex K scaled), natural order.
fn luma_table(quality: u8) -> Box<[u16; 64]> {
    const BASE: [u16; 64] = [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87,
        103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
    ];
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut t = Box::new([0u16; 64]);
    for i in 0..64 {
        t[i] = ((BASE[i] as u32 * scale + 50) / 100).clamp(1, 255) as u16;
    }
    t
}

/// 4-component (R, G, B, A) JPEG tile encoder, no colour transform, 1x1 sampling.
struct Jpeg4 {
    rgb_table: Box<[u16; 64]>,
    /// SOI + DQT.. + EOI as stored in `JPEGTables`.
    tables: Vec<u8>,
}

impl Jpeg4 {
    fn raw(&self, rgba: &[u8]) -> Result<Vec<u8>> {
        use jpeg_encoder::{ColorType, Encoder, QuantizationTableType, SamplingFactor};
        // jpeg-encoder's Cmyk path stores `255 - v` (Adobe convention); invert so the stored
        // components are R, G, B, A. Components 0-2 use quantisation slot 1, component 3 slot 0.
        let inv: Vec<u8> = rgba.iter().map(|v| 255 - v).collect();
        let mut out = Vec::with_capacity(32 * 1024);
        let mut enc = Encoder::new(&mut out, 100);
        enc.set_sampling_factor(SamplingFactor::F_1_1);
        enc.set_quantization_tables(QuantizationTableType::Custom(Box::new([1u16; 64])), QuantizationTableType::Custom(self.rgb_table.clone()));
        enc.set_optimized_huffman_tables(true);
        enc.encode(&inv, T as u16, T as u16, ColorType::Cmyk)?;
        Ok(out)
    }

    fn new(quality: u8) -> Result<Jpeg4> {
        let mut j = Jpeg4 { rgb_table: luma_table(quality), tables: Vec::new() };
        let probe = j.raw(&vec![128u8; T * T * 4])?;
        let mut tables = vec![0xFF, 0xD8];
        for (m, seg) in jpeg_segments(&probe)? {
            if m == 0xDB {
                tables.extend_from_slice(seg);
            }
        }
        tables.extend_from_slice(&[0xFF, 0xD9]);
        j.tables = tables;
        Ok(j)
    }

    /// Abbreviated tile stream: SOI + everything except JFIF APP0, Adobe APP14 and the DQT tables.
    fn tile(&self, rgba: &[u8]) -> Result<Vec<u8>> {
        let full = self.raw(rgba)?;
        let mut out = Vec::with_capacity(full.len());
        out.extend_from_slice(&[0xFF, 0xD8]);
        for (m, seg) in jpeg_segments(&full)? {
            match m {
                0xE0 | 0xEE | 0xDB => {}
                _ => out.extend_from_slice(seg),
            }
        }
        Ok(out)
    }
}

enum Reader {
    Cog(Cog),
    Patch(Patch),
}

/// `write_rgb_mask_overviews_geotiff` patch: ZSTD + horizontal predictor RGB tiles, 1-bit Deflate mask IFD.
struct Patch {
    file: File,
    img: tiffmini::Ifd,
    mask: tiffmini::Ifd,
}

impl Patch {
    fn open(path: &Path) -> Result<Patch> {
        let mut file = File::open(path)?;
        let ifds = tiffmini::parse_ifds(&mut file, 2)?;
        ensure!(ifds.len() >= 2, "patch has no mask IFD");
        let (img, mask) = (ifds[0].clone(), ifds[1].clone());
        ensure!(img.compression == 50000 && img.predictor == 2 && img.samples == 3 && img.bits == 8, "patch image IFD is not 8-bit RGB ZSTD+predictor");
        ensure!(img.tile_w > 0 && img.tile_h > 0 && img.tile_w % 8 == 0, "patch is not tiled");
        ensure!(mask.bits == 1 && matches!(mask.compression, 8 | 32946), "patch mask is not 1-bit Deflate");
        ensure!((mask.width, mask.height, mask.tile_w, mask.tile_h) == (img.width, img.height, img.tile_w, img.tile_h), "patch mask geometry differs");
        let n = (img.width.div_ceil(img.tile_w) * img.height.div_ceil(img.tile_h)) as usize;
        ensure!(img.offsets.len() == n && img.counts.len() == n && mask.offsets.len() == n && mask.counts.len() == n, "patch tile arrays do not match its size");
        Ok(Patch { file, img, mask })
    }

    fn read_at(&self, off: u64, len: u64) -> Result<Vec<u8>> {
        let mut v = vec![0u8; len as usize];
        self.file.read_exact_at(&mut v, off)?;
        Ok(v)
    }

    /// BSQ RGBA window (alpha 255 where the mask is set, RGB 0 elsewhere); window inside the patch.
    fn window(&self, x0: usize, y0: usize, w: usize, h: usize) -> Result<Vec<u8>> {
        let (tw, th) = (self.img.tile_w as usize, self.img.tile_h as usize);
        let across = (self.img.width as usize).div_ceil(tw);
        let n = w * h;
        let mut out = vec![0u8; 4 * n];
        let (tx0, tx1, ty0, ty1) = (x0 / tw, (x0 + w - 1) / tw, y0 / th, (y0 + h - 1) / th);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let i = ty * across + tx;
                if self.mask.counts[i] == 0 || self.img.counts[i] == 0 {
                    continue;
                }
                let mut bits = Vec::new();
                flate2::read::ZlibDecoder::new(&self.read_at(self.mask.offsets[i], self.mask.counts[i])?[..]).read_to_end(&mut bits).context("inflating patch mask")?;
                let rb = tw * 3;
                let mut px = zstd::bulk::decompress(&self.read_at(self.img.offsets[i], self.img.counts[i])?, th * rb).context("decoding patch tile")?;
                ensure!(px.len() >= th * rb && bits.len() >= th * tw / 8, "short patch tile");
                for row in px.chunks_exact_mut(rb) {
                    for k in 3..rb {
                        row[k] = row[k].wrapping_add(row[k - 3]);
                    }
                }
                let (ax, bx) = (x0.max(tx * tw), (x0 + w).min((tx + 1) * tw));
                let (ay, by) = (y0.max(ty * th), (y0 + h).min((ty + 1) * th));
                for y in ay..by {
                    for x in ax..bx {
                        let (lx, ly) = (x - tx * tw, y - ty * th);
                        if bits[ly * (tw / 8) + lx / 8] & (0x80 >> (lx % 8)) != 0 {
                            let (s, d) = ((ly * tw + lx) * 3, (y - y0) * w + (x - x0));
                            out[d] = px[s];
                            out[n + d] = px[s + 1];
                            out[2 * n + d] = px[s + 2];
                            out[3 * n + d] = 255;
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

/// One VRT source in VRT pixel coordinates. The decoded reader is opened lazily and released at
/// the end of every band so a state's hundreds of patches never hold more than a band's worth of
/// file descriptors.
struct Src {
    path: PathBuf,
    gx: i64,
    gy: i64,
    w: usize,
    h: usize,
    open: Mutex<Option<Arc<Reader>>>,
}

impl Src {
    fn reader(&self) -> Result<Arc<Reader>> {
        let mut g = self.open.lock().unwrap();
        if let Some(r) = &*g {
            return Ok(r.clone());
        }
        let r = Arc::new(match Cog::open(&self.path) {
            Ok(c) => Reader::Cog(c),
            Err(_) => Reader::Patch(Patch::open(&self.path).with_context(|| format!("{} is neither a mosaic COG nor a seam patch", self.path.display()))?),
        });
        *g = Some(r.clone());
        Ok(r)
    }
    fn release(&self) {
        *self.open.lock().unwrap() = None;
    }
    /// BSQ RGBA window in source-local pixels.
    fn window(&self, x: usize, y: usize, w: usize, h: usize) -> Result<Vec<u8>> {
        match &*self.reader()? {
            Reader::Cog(c) => c.read_window(x as i64, y as i64, w, h),
            Reader::Patch(p) => p.window(x, y, w, h),
        }
    }
}

fn locate_sources(inputs: &[PathBuf], gt: [f64; 6]) -> Result<Vec<Src>> {
    ensure!(gt[1] > 0.0 && gt[5] < 0.0 && gt[2] == 0.0 && gt[4] == 0.0, "VRT is not north-up");
    let (rx, ry) = (gt[1], -gt[5]);
    inputs
        .iter()
        .map(|p| -> Result<Src> {
            let mut f = File::open(p).with_context(|| format!("opening {}", p.display()))?;
            let ifd = tiffmini::parse_ifds(&mut f, 1)?.into_iter().next().context("no IFD")?;
            let (sc, tp) = (ifd.scale.context("no ModelPixelScale")?, ifd.tiepoint.context("no ModelTiepoint")?);
            ensure!(((sc[0] - rx) / rx).abs() < 1e-9 && ((sc[1] - ry) / ry).abs() < 1e-9, "{} resolution differs from the VRT", p.display());
            let (fx, fy) = ((tp[3] - gt[0]) / rx, (gt[3] - tp[4]) / ry);
            let (gx, gy) = (fx.round(), fy.round());
            ensure!((fx - gx).abs() < 0.02 && (fy - gy).abs() < 0.02, "{} is not aligned to the VRT pixel grid", p.display());
            let s = Src { path: p.clone(), gx: gx as i64, gy: gy as i64, w: ifd.width as usize, h: ifd.height as usize, open: Mutex::new(None) };
            s.reader()?; // validates the format up front (fallback to gdaladdo on anything unknown)
            s.release();
            Ok(s)
        })
        .collect()
}

/// Composite the VRT window `[x0, x0+w) x [y0, y0+h)` (sources in VRT order, later on top where
/// its alpha > 0) into interleaved RGBA. `None` when no source overlaps.
fn compose(srcs: &[Src], x0: i64, y0: i64, w: usize, h: usize) -> Result<Option<Vec<u8>>> {
    let mut out: Option<Vec<u8>> = None;
    for s in srcs {
        let (ax, bx) = (x0.max(s.gx), (x0 + w as i64).min(s.gx + s.w as i64));
        let (ay, by) = (y0.max(s.gy), (y0 + h as i64).min(s.gy + s.h as i64));
        if ax >= bx || ay >= by {
            continue;
        }
        let (cw, ch) = ((bx - ax) as usize, (by - ay) as usize);
        let sub = s.window((ax - s.gx) as usize, (ay - s.gy) as usize, cw, ch).with_context(|| format!("reading {}", s.path.display()))?;
        let n = cw * ch;
        let buf = out.get_or_insert_with(|| vec![0u8; w * h * 4]);
        for yy in 0..ch {
            let drow = ((ay - y0) as usize + yy) * w + (ax - x0) as usize;
            for xx in 0..cw {
                let si = yy * cw + xx;
                let a = sub[3 * n + si];
                if a > 0 {
                    let d = (drow + xx) * 4;
                    buf[d] = sub[si];
                    buf[d + 1] = sub[n + si];
                    buf[d + 2] = sub[2 * n + si];
                    buf[d + 3] = 255;
                }
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- the builder

struct Sink {
    w: BufWriter<File>,
    path: PathBuf,
    pos: u64,
    /// per tile: (offset in this spool, length); length 0 = sparse
    recs: Vec<(u64, u64)>,
}

struct SpoolGuard(Vec<PathBuf>);
impl Drop for SpoolGuard {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct Builder<'a> {
    srcs: &'a [Src],
    /// (w, h) per level, 0 = full resolution
    dims: Vec<(usize, usize)>,
    jpeg: Jpeg4,
    sinks: Vec<Option<Sink>>,
    pending: Vec<Option<Strip>>,
    sparse: usize,
}

impl Builder<'_> {
    fn nlev(&self) -> usize {
        self.dims.len()
    }

    /// Level-1 strip `ty` (256 rows): composite 512 full-res rows in column chunks, reduce 2x2.
    fn level1_strip(&self, ty: usize) -> Result<Strip> {
        let (w0, h0) = self.dims[0];
        let (w1, _) = self.dims[1];
        let y0 = (ty * 2 * T) as i64;
        let rows = (h0 as i64 - y0).clamp(0, 2 * T as i64) as usize;
        let mut strip = vec![0u8; w1 * T * 4];
        if rows == 0 {
            return Ok(strip);
        }
        let chunks: Vec<usize> = (0..w0).step_by(CHUNK).collect();
        let pieces: Vec<Option<Strip>> = chunks
            .par_iter()
            .map(|&cx| -> Result<Option<Strip>> {
                let cw = (w0 - cx).min(CHUNK);
                let Some(full) = compose(self.srcs, cx as i64, y0, cw, rows)? else { return Ok(None) };
                // pad to 512 rows so the two child halves are whole strips
                let mut buf = full;
                buf.resize(cw * 2 * T * 4, 0);
                let (a, b) = buf.split_at(cw * T * 4);
                Ok(Some(downsample(Some(a), Some(b), cw, cw.div_ceil(2))))
            })
            .collect::<Result<_>>()?;
        for (&cx, piece) in chunks.iter().zip(&pieces) {
            let Some(p) = piece else { continue };
            let pw = (w0 - cx).min(CHUNK).div_ceil(2);
            for y in 0..T {
                let d = (y * w1 + cx / 2) * 4;
                strip[d..d + pw * 4].copy_from_slice(&p[y * pw * 4..(y + 1) * pw * 4]);
            }
        }
        for s in self.srcs {
            s.release();
        }
        Ok(strip)
    }

    /// One 256x256 RGBA tile of `strip` (level `l`), edge-replicated; `None` = fully transparent.
    fn encode_tile(&self, strip: &[u8], l: usize, ty: usize, tx: usize) -> Result<Option<Vec<u8>>> {
        let (wl, hl) = self.dims[l];
        let (x0, y0) = (tx * T, ty * T);
        let (cw, ch) = ((wl - x0).min(T), (hl - y0).min(T));
        let mut tile = vec![0u8; T * T * 4];
        let mut any = false;
        for y in 0..T {
            let sy = y.min(ch - 1);
            let src = &strip[(sy * wl + x0) * 4..(sy * wl + x0 + cw) * 4];
            let dst = &mut tile[y * T * 4..(y + 1) * T * 4];
            dst[..cw * 4].copy_from_slice(src);
            if y < ch {
                any |= src.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
            }
            let last = [dst[(cw - 1) * 4], dst[(cw - 1) * 4 + 1], dst[(cw - 1) * 4 + 2], dst[(cw - 1) * 4 + 3]];
            for x in cw..T {
                dst[x * 4..x * 4 + 4].copy_from_slice(&last);
            }
        }
        if !any {
            return Ok(None);
        }
        Ok(Some(self.jpeg.tile(&tile)?))
    }

    fn commit(&mut self, l: usize, ty: usize, strip: Strip) -> Result<()> {
        let tw = self.dims[l].0.div_ceil(T);
        let encs: Vec<Option<Vec<u8>>> = (0..tw).into_par_iter().map(|tx| self.encode_tile(&strip, l, ty, tx)).collect::<Result<_>>()?;
        let sink = self.sinks[l].as_mut().context("no spool for level")?;
        for e in &encs {
            match e {
                Some(d) => {
                    sink.w.write_all(d)?;
                    sink.recs.push((sink.pos, d.len() as u64));
                    sink.pos += d.len() as u64;
                }
                None => {
                    sink.recs.push((0, 0));
                    self.sparse += 1;
                }
            }
        }
        if l + 1 >= self.nlev() {
            return Ok(());
        }
        let last = ty + 1 == self.dims[l].1.div_ceil(T);
        if ty.is_multiple_of(2) {
            if last {
                self.parent(l, ty / 2, strip, None)?;
            } else {
                self.pending[l] = Some(strip);
            }
        } else {
            let a = self.pending[l].take().context("missing even child strip")?;
            self.parent(l, ty / 2, a, Some(strip))?;
        }
        Ok(())
    }

    fn parent(&mut self, l: usize, pty: usize, a: Strip, b: Option<Strip>) -> Result<()> {
        let s = downsample(Some(&a), b.as_deref(), self.dims[l].0, self.dims[l + 1].0);
        drop((a, b));
        self.commit(l + 1, pty, s)
    }
}

fn ifd_entries(dims: (usize, usize), tables: &[u8], offs: &[u64], cnts: &[u64], big: bool) -> Vec<Ent> {
    vec![
        e_long(254, 1),
        e_long(256, dims.0 as u32),
        e_long(257, dims.1 as u32),
        e_short(258, &[8, 8, 8, 8]),
        e_short(259, &[7]),
        e_short(262, &[2]),
        e_short(277, &[4]),
        e_short(284, &[1]),
        e_short(322, &[T as u16]),
        e_short(323, &[T as u16]),
        e_arr(324, offs, big),
        e_arr(325, cnts, big),
        e_short(338, &[2]),
        e_short(339, &[1, 1, 1, 1]),
        Ent { tag: 347, typ: 7, count: tables.len() as u64, val: tables.to_vec() },
        e_ascii(42112, GDAL_META),
    ]
}

/// Overview dimensions of the cascade `ceil(prev / 2)` for `nov` overview levels (index 0 = full).
fn level_dims(w: usize, h: usize, nov: usize) -> Vec<(usize, usize)> {
    let mut d = vec![(w, h)];
    for _ in 0..nov {
        let (pw, ph) = *d.last().unwrap();
        d.push((pw.div_ceil(2).max(1), ph.div_ceil(2).max(1)));
    }
    d
}

/// Build `out` (`<vrt>.ovr`) with `nov` overview levels for the VRT `vrt` whose sources are
/// `inputs` (VRT order). Written via `<out>.tmp`.
pub fn write_ovr(vrt: &Path, inputs: &[PathBuf], quality: u8, nov: usize, out: &Path) -> Result<OvrStats> {
    write_ovr_with(vrt, inputs, quality, nov, out, false)
}

/// `write_ovr`, optionally forcing BigTIFF (tests of the >4 GB layout).
pub fn write_ovr_with(vrt: &Path, inputs: &[PathBuf], quality: u8, nov: usize, out: &Path, force_big: bool) -> Result<OvrStats> {
    ensure!(nov >= 1, "no overview levels requested");
    let ((w, h), gt) = crate::vrt_size_and_gt(vrt)?;
    let (w, h) = (w as usize, h as usize);
    let srcs = locate_sources(inputs, gt)?;
    let dims = level_dims(w, h, nov);
    let spool_paths: Vec<PathBuf> = (0..=nov)
        .map(|l| {
            let mut s = out.as_os_str().to_owned();
            s.push(format!(".lvl{l}.spool"));
            PathBuf::from(s)
        })
        .collect();
    let tmp = {
        let mut s = out.as_os_str().to_owned();
        s.push(".tmp");
        PathBuf::from(s)
    };
    let _guard = SpoolGuard(spool_paths.iter().cloned().chain([tmp.clone()]).collect());
    let mut sinks: Vec<Option<Sink>> = Vec::new();
    for (l, p) in spool_paths.iter().enumerate() {
        sinks.push(if l == 0 { None } else { Some(Sink { w: BufWriter::with_capacity(1 << 20, File::create(p)?), path: p.clone(), pos: 0, recs: Vec::new() }) });
    }
    let mut b = Builder { srcs: &srcs, dims: dims.clone(), jpeg: Jpeg4::new(quality)?, sinks, pending: (0..=nov).map(|_| None).collect(), sparse: 0 };
    for ty in 0..dims[1].1.div_ceil(T) {
        let strip = b.level1_strip(ty)?;
        b.commit(1, ty, strip)?;
    }
    ensure!(b.pending.iter().all(Option::is_none), "unfinished strip cascade");
    for s in b.sinks.iter_mut().flatten() {
        s.w.flush()?;
    }

    // ---- layout: header, IFD chain (levels 1..=nov), data smallest level first
    let total: u64 = b.sinks.iter().flatten().map(|s| s.pos).sum();
    let mut big = force_big;
    let (ifd_start, ifd_bytes) = loop {
        let start: u64 = if big { 16 } else { 8 };
        let mut at = start;
        for l in 1..=nov {
            let z = vec![0u64; b.sinks[l].as_ref().unwrap().recs.len()];
            at += build_ifd(ifd_entries(dims[l], &b.jpeg.tables, &z, &z, big), big, at, 0).len() as u64;
        }
        if !big && at + total >= 4_000_000_000 {
            big = true;
            continue;
        }
        break (start, at - start);
    };
    let mut base = vec![0u64; nov + 1];
    let mut cur = ifd_start + ifd_bytes;
    for l in (1..=nov).rev() {
        base[l] = cur;
        cur += b.sinks[l].as_ref().unwrap().pos;
    }
    let mut body = Vec::with_capacity(ifd_bytes as usize);
    let mut at = ifd_start;
    for l in 1..=nov {
        let sink = b.sinks[l].as_ref().unwrap();
        let offs: Vec<u64> = sink.recs.iter().map(|&(o, c)| if c == 0 { 0 } else { base[l] + o }).collect();
        let cnts: Vec<u64> = sink.recs.iter().map(|&(_, c)| c).collect();
        let mut bytes = build_ifd(ifd_entries(dims[l], &b.jpeg.tables, &offs, &cnts, big), big, at, 0);
        let next = if l < nov { at + bytes.len() as u64 } else { 0 };
        set_next_ifd(&mut bytes, big, next);
        at += bytes.len() as u64;
        body.extend_from_slice(&bytes);
    }
    ensure!(at == ifd_start + ifd_bytes, "IFD layout mismatch");

    let mut f = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
    if big {
        f.write_all(b"II")?;
        f.write_all(&43u16.to_le_bytes())?;
        f.write_all(&8u16.to_le_bytes())?;
        f.write_all(&0u16.to_le_bytes())?;
        f.write_all(&ifd_start.to_le_bytes())?;
    } else {
        f.write_all(b"II")?;
        f.write_all(&42u16.to_le_bytes())?;
        f.write_all(&(ifd_start as u32).to_le_bytes())?;
    }
    f.write_all(&body)?;
    for l in (1..=nov).rev() {
        let mut r = BufReader::with_capacity(1 << 20, File::open(&b.sinks[l].as_ref().unwrap().path)?);
        std::io::copy(&mut r, &mut f)?;
    }
    f.flush()?;
    drop(f);
    let bytes = std::fs::metadata(&tmp)?.len();
    if bytes == 0 {
        bail!("empty overview file");
    }
    std::fs::rename(&tmp, out)?;
    Ok(OvrStats { levels: nov, tiles: (1..=nov).map(|l| b.sinks[l].as_ref().unwrap().recs.len()).sum(), tiles_sparse: b.sparse, bytes, bigtiff: big })
}

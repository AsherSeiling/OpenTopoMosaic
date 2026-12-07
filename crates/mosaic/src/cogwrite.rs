//! Pure-Rust GoogleMapsCompatible JPEG COG writer (`mosaic.writer = "rust"`).
//!
//! Composites an ordered list of RGBA sources (clipped sheets, seam/grid patches, or mosaic JPEG
//! COGs) into 256 px tiles of the XYZ grid at one zoom, exactly as the layer VRT would (later
//! source on top where its alpha is non-zero), JPEG-encodes the RGB (YCbCr 4:2:0, quality q,
//! abbreviated streams + shared `JPEGTables`, as GDAL's JPEG-in-TIFF), stores a 1-bit Deflate mask
//! per tile, builds alpha-aware AVERAGE overviews and writes a COG with GDAL's layout:
//! `GDAL_STRUCTURAL_METADATA` ghost header (IFDS_BEFORE_DATA, ROW_MAJOR, block leader/trailer,
//! mask interleaved), IFDs `full, full mask, ov1..ovN, mask ov1..ovN`, then tile data from the
//! smallest overview to full resolution, each image tile followed by its mask tile.
//!
//! Differences from `gdal_translate -of COG` (all deliberate, see docs/specs/mosaic.md):
//! * fully transparent tiles are sparse (offset/bytecount 0) instead of an all-black JPEG;
//! * overviews are cascaded from the previous level's *unquantised* pixels (as GDAL does) but with
//!   the pmtiles rule (mean of opaque pixels, alpha = any opaque), measured against GDAL;
//! * BigTIFF is chosen from the real encoded size, not the uncompressed estimate.
//!
//! Incremental rebuild: every tile of every level carries a content hash (contributing source
//! ids + positions + settings; overviews hash their four children). `<cog>.tiles.json` stores
//! them; a rebuild copies the encoded bytes of tiles whose hash is already in the old COG and
//! only composes/encodes the rest (plus the siblings needed to recompute dirty overviews).

#![allow(clippy::manual_checked_ops, clippy::type_complexity, clippy::needless_range_loop)]

use crate::cog::{tiffmini, MASK_BYTES, TS, TS_PX};
use anyhow::{bail, ensure, Context, Result};
use histopo_core::geom::zoom_res;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Bump when the encoder output (JPEG settings, mask, overview rule, layout) changes.
pub const WRITER_VERSION: u32 = 1;
const WEB_HALF: f64 = 20037508.342789244;
const GHOST: &str = "LAYOUT=IFDS_BEFORE_DATA\nBLOCK_ORDER=ROW_MAJOR\nBLOCK_LEADER=SIZE_AS_UINT4\nBLOCK_TRAILER=LAST_4_BYTES_REPEATED\nKNOWN_INCOMPATIBLE_EDITION=NO\n MASK_INTERLEAVED_WITH_IMAGERY=YES\n";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceKind {
    /// 8-bit RGBA TIFF readable by `raster::read_rgba_window_bsq` (clipped sheets, in-stage patches).
    RgbaTiff,
    /// A mosaic GoogleMapsCompatible JPEG COG (`cog::read_rgba_window`).
    JpegCog,
}

/// One composite input: north-up, pixel-aligned to the zoom grid.
#[derive(Clone, Debug)]
pub struct CogSource {
    pub path: PathBuf,
    /// Content identity for incremental rebuilds (e.g. `scan_id:hash`, or a patch file hash).
    pub id: String,
    pub kind: SourceKind,
    /// Global pixel (zoom grid) of the top-left corner.
    pub gx: i64,
    pub gy: i64,
    pub w: usize,
    pub h: usize,
    /// Colour harmonisation field applied to the pixels read from this source (its digest is part
    /// of `id`, so tiles are rebuilt when it changes).
    pub harm: Option<std::sync::Arc<crate::harmonize::Field>>,
}

impl CogSource {
    /// Attach a harmonisation field (identity fields are ignored).
    pub fn with_field(mut self, f: Option<std::sync::Arc<crate::harmonize::Field>>) -> Self {
        if let Some(f) = f.filter(|f| !f.is_identity()) {
            self.id = format!("{}+h{}", self.id, f.digest());
            self.harm = Some(f);
        }
        self
    }

    /// `extent` = `[minx, miny, maxx, maxy]` in EPSG:3857; must sit on the zoom's pixel grid.
    pub fn new(path: PathBuf, id: String, kind: SourceKind, extent: [f64; 4], w: usize, h: usize, zoom: u8) -> Result<Self> {
        let res = zoom_res(zoom);
        let fx = (extent[0] + WEB_HALF) / res;
        let fy = (WEB_HALF - extent[3]) / res;
        let (gx, gy) = (fx.round(), fy.round());
        ensure!((fx - gx).abs() < 0.02 && (fy - gy).abs() < 0.02, "{} is not aligned to the z{zoom} pixel grid", path.display());
        let (ew, eh) = ((extent[2] - extent[0]) / res, (extent[3] - extent[1]) / res);
        ensure!((ew - w as f64).abs() < 0.05 && (eh - h as f64).abs() < 0.05, "{} pixel size differs from the z{zoom} resolution", path.display());
        Ok(CogSource { path, id, kind, gx: gx as i64, gy: gy as i64, w, h, harm: None })
    }
}

pub struct WriteParams<'a> {
    pub zoom: u8,
    pub quality: u8,
    /// Extra identity folded into every tile hash (MOSAIC/COLOR/GRID versions ...).
    pub salt: &'a str,
    /// Reuse tiles of the existing `out` + `<out>.tiles.json` whose hash is unchanged.
    pub incremental: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CogWriteStats {
    pub width: usize,
    pub height: usize,
    pub overviews: usize,
    /// Tiles over all levels (full resolution + overviews).
    pub tiles_total: usize,
    pub tiles_reused: usize,
    /// Tiles actually JPEG-encoded / copied from the old COG, full resolution only.
    pub full_tiles_total: usize,
    pub full_tiles_reused: usize,
    /// Tiles that were fully transparent (written sparse), all levels.
    pub tiles_sparse: usize,
    pub bigtiff: bool,
    pub bytes: u64,
}

pub fn tiles_sidecar_path(cog: &Path) -> PathBuf {
    let mut s = cog.as_os_str().to_owned();
    s.push(".tiles.json");
    PathBuf::from(s)
}

#[derive(Serialize, Deserialize)]
struct TilesSidecar {
    writer: u32,
    salt: String,
    z: u8,
    quality: u8,
    /// Hex tile hashes per level (0 = full resolution), row-major.
    levels: Vec<Vec<String>>,
}

type Hash = [u8; 16];

fn hex(h: &Hash) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Option<Hash> {
    if s.len() != 32 {
        return None;
    }
    let mut h = [0u8; 16];
    for (i, b) in h.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(h)
}
fn digest(h: Sha256) -> Hash {
    let d = h.finalize();
    let mut o = [0u8; 16];
    o.copy_from_slice(&d[..16]);
    o
}

/// Encoded tile: empty `img` = fully transparent (sparse).
#[derive(Default, Clone)]
struct Enc {
    img: Vec<u8>,
    mask: Vec<u8>,
}

// ---------------------------------------------------------------- JPEG tables / tile encoding

struct Jpeg {
    quality: u8,
    /// SOI + DQT.. + EOI as stored in the `JPEGTables` tag.
    tables: Vec<u8>,
}

pub(crate) fn jpeg_segments(j: &[u8]) -> Result<Vec<(u8, &[u8])>> {
    // returns (marker, full segment bytes incl. marker+length) up to and including SOS header;
    // the remaining entropy data is returned as marker 0 with the rest of the stream
    ensure!(j.len() > 4 && j[0] == 0xFF && j[1] == 0xD8, "not a JPEG");
    let mut i = 2;
    let mut v = Vec::new();
    while i + 4 <= j.len() {
        ensure!(j[i] == 0xFF, "bad JPEG marker");
        let m = j[i + 1];
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        ensure!(i + 2 + len <= j.len(), "truncated JPEG segment");
        v.push((m, &j[i..i + 2 + len]));
        i += 2 + len;
        if m == 0xDA {
            v.push((0, &j[i..]));
            return Ok(v);
        }
    }
    bail!("JPEG without SOS")
}

/// RGB -> YCbCr (libjpeg fixed-point constants) with libjpeg's h2v2 chroma box downsampling
/// (bias 1/2 alternating by output column) written to the even sample positions, because
/// jpeg-encoder's own 4:2:0 path *point-samples* chroma (measurably worse than libjpeg).
fn ycc_420(rgb: &[u8]) -> Vec<u8> {
    const ONE_HALF: i32 = 1 << 15;
    const CBCR_OFF: i32 = (128 << 16) + ONE_HALF - 1;
    let n = TS_PX;
    let (mut y, mut cb, mut cr) = (vec![0u8; n], vec![0i32; n], vec![0i32; n]);
    for i in 0..n {
        let (r, g, b) = (rgb[3 * i] as i32, rgb[3 * i + 1] as i32, rgb[3 * i + 2] as i32);
        y[i] = ((19595 * r + 38470 * g + 7471 * b + ONE_HALF) >> 16) as u8;
        cb[i] = (-11059 * r - 21709 * g + 32768 * b + CBCR_OFF) >> 16;
        cr[i] = (32768 * r - 27439 * g - 5329 * b + CBCR_OFF) >> 16;
    }
    let mut out = vec![0u8; n * 3];
    for j in 0..TS / 2 {
        for i in 0..TS / 2 {
            let bias = if i % 2 == 0 { 1 } else { 2 };
            let p = [2 * j * TS + 2 * i, 2 * j * TS + 2 * i + 1, (2 * j + 1) * TS + 2 * i, (2 * j + 1) * TS + 2 * i + 1];
            let (sb, sr): (i32, i32) = (p.iter().map(|&k| cb[k]).sum(), p.iter().map(|&k| cr[k]).sum());
            let o = p[0];
            out[3 * o + 1] = ((sb + bias) >> 2) as u8;
            out[3 * o + 2] = ((sr + bias) >> 2) as u8;
        }
    }
    for i in 0..n {
        out[3 * i] = y[i];
    }
    out
}

fn raw_jpeg(rgb: &[u8], quality: u8) -> Result<Vec<u8>> {
    use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
    let ycc = ycc_420(rgb);
    let mut out = Vec::with_capacity(24 * 1024);
    let mut enc = Encoder::new(&mut out, quality.clamp(1, 100));
    enc.set_sampling_factor(SamplingFactor::R_4_2_0);
    enc.set_optimized_huffman_tables(true);
    enc.encode(&ycc, TS as u16, TS as u16, ColorType::Ycbcr)?;
    Ok(out)
}

impl Jpeg {
    fn new(quality: u8) -> Result<Jpeg> {
        let probe = raw_jpeg(&vec![128u8; TS_PX * 3], quality)?;
        let mut tables = vec![0xFF, 0xD8];
        for (m, seg) in jpeg_segments(&probe)? {
            if m == 0xDB {
                tables.extend_from_slice(seg);
            }
        }
        tables.extend_from_slice(&[0xFF, 0xD9]);
        Ok(Jpeg { quality, tables })
    }

    /// Abbreviated tile stream: SOI + everything except JFIF APP0 and the DQT tables.
    fn tile(&self, rgb: &[u8]) -> Result<Vec<u8>> {
        let full = raw_jpeg(rgb, self.quality)?;
        let mut out = Vec::with_capacity(full.len());
        out.extend_from_slice(&[0xFF, 0xD8]);
        for (m, seg) in jpeg_segments(&full)? {
            match m {
                0xE0 | 0xDB => {}
                _ => out.extend_from_slice(seg),
            }
        }
        Ok(out)
    }
}

fn deflate(bits: &[u8]) -> Result<Vec<u8>> {
    let mut z = flate2::read::ZlibEncoder::new(bits, flate2::Compression::new(6));
    let mut v = Vec::new();
    z.read_to_end(&mut v)?;
    Ok(v)
}

// ---------------------------------------------------------------- geometry

struct Geo {
    col0: i64,
    row0: i64,
    /// pixel size per level
    dims: Vec<(usize, usize)>,
    tw: Vec<usize>,
    th: Vec<usize>,
}

impl Geo {
    fn new(col0: i64, row0: i64, across: usize, down: usize) -> Geo {
        let (mut w, mut h) = (across * TS, down * TS);
        let mut dims = vec![(w, h)];
        while w > TS || h > TS {
            w = w.div_ceil(2);
            h = h.div_ceil(2);
            dims.push((w, h));
        }
        let tw = dims.iter().map(|d| d.0.div_ceil(TS)).collect();
        let th = dims.iter().map(|d| d.1.div_ceil(TS)).collect();
        Geo { col0, row0, dims, tw, th }
    }
    fn nlev(&self) -> usize {
        self.dims.len()
    }
}

// ---------------------------------------------------------------- old COG (incremental)

struct OldCog {
    file: File,
    ifds: Vec<tiffmini::Ifd>,
    nov: usize,
    map: HashMap<Hash, (usize, usize)>,
}

impl OldCog {
    fn open(cog: &Path, side: &TilesSidecar, jpeg: &Jpeg) -> Result<OldCog> {
        let mut file = File::open(cog)?;
        let len = file.metadata()?.len();
        let ifds = tiffmini::parse_ifds(&mut file, 64)?;
        let nlev = side.levels.len();
        ensure!(nlev >= 1 && ifds.len() == 2 * nlev, "IFD count does not match the tile sidecar");
        let nov = nlev - 1;
        let mut map = HashMap::new();
        for (l, hashes) in side.levels.iter().enumerate() {
            let (ii, mi) = Self::idx(nov, l);
            let (img, mask) = (&ifds[ii], &ifds[mi]);
            ensure!(img.offsets.len() == hashes.len() && mask.offsets.len() == hashes.len(), "level {l} tile count mismatch");
            ensure!(img.jpeg_tables.as_deref() == Some(&jpeg.tables[..]), "JPEG tables differ");
            for i in 0..hashes.len() {
                ensure!(img.offsets[i] + img.counts[i] <= len && mask.offsets[i] + mask.counts[i] <= len, "tile beyond end of file");
                if let Some(h) = unhex(&hashes[i]) {
                    map.entry(h).or_insert((l, i));
                }
            }
        }
        Ok(OldCog { file, ifds, nov, map })
    }
    fn idx(nov: usize, l: usize) -> (usize, usize) {
        if l == 0 {
            (0, 1)
        } else {
            (1 + l, 1 + nov + l)
        }
    }
    fn tile(&self, l: usize, i: usize) -> Result<Enc> {
        let (ii, mi) = Self::idx(self.nov, l);
        let rd = |ifd: &tiffmini::Ifd| -> Result<Vec<u8>> {
            let n = ifd.counts[i] as usize;
            let mut v = vec![0u8; n];
            if n > 0 {
                self.file.read_exact_at(&mut v, ifd.offsets[i])?;
            }
            Ok(v)
        };
        Ok(Enc { img: rd(&self.ifds[ii])?, mask: rd(&self.ifds[mi])? })
    }
}

// ---------------------------------------------------------------- spools

struct Sink {
    w: BufWriter<File>,
    path: PathBuf,
    pos: u64,
    /// per tile: (img off, img len, mask off, mask len); offsets are of the data (after leader)
    recs: Vec<[u64; 4]>,
}

impl Sink {
    fn new(path: PathBuf) -> Result<Sink> {
        Ok(Sink { w: BufWriter::with_capacity(1 << 20, File::create(&path)?), path, pos: 0, recs: Vec::new() })
    }
    fn part(&mut self, d: &[u8]) -> Result<(u64, u64)> {
        if d.is_empty() {
            return Ok((0, 0));
        }
        ensure!(d.len() >= 4, "tile payload shorter than the 4-byte trailer");
        self.w.write_all(&(d.len() as u32).to_le_bytes())?;
        self.w.write_all(d)?;
        self.w.write_all(&d[d.len() - 4..])?;
        let off = self.pos + 4;
        self.pos += 8 + d.len() as u64;
        Ok((off, d.len() as u64))
    }
    fn push(&mut self, e: &Enc) -> Result<()> {
        let (io, il) = self.part(&e.img)?;
        let (mo, ml) = self.part(&e.mask)?;
        self.recs.push([io, il, mo, ml]);
        Ok(())
    }
}

struct SpoolGuard(Vec<PathBuf>);
impl Drop for SpoolGuard {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

// ---------------------------------------------------------------- the writer

struct Writer<'a> {
    sources: &'a [CogSource],
    geo: Geo,
    jpeg: Jpeg,
    hashes: Vec<Vec<Hash>>,
    dirty: Vec<Vec<bool>>,
    need: Vec<Vec<bool>>,
    old: Option<OldCog>,
    sinks: Vec<Sink>,
    pending: Vec<Option<Option<Vec<u8>>>>,
    reused: usize,
    sparse: usize,
    full_reused: usize,
}

pub(crate) type Strip = Vec<u8>; // RGBA interleaved, width(level) x 256 rows

impl Writer<'_> {
    fn nt(&self, l: usize) -> usize {
        self.geo.tw[l] * self.geo.th[l]
    }

    /// Compose columns `[c0, c1)` (tile columns) of full-res tile row `ty` into a full-width strip.
    fn compose_row(&self, ty: usize, c0: usize, c1: usize) -> Result<Strip> {
        let w = self.geo.dims[0].0;
        let mut strip = vec![0u8; w * TS * 4];
        let gx0 = self.geo.col0 * TS as i64; // global px of strip column 0
        let gy0 = (self.geo.row0 + ty as i64) * TS as i64;
        let (xa, xb) = (gx0 + (c0 * TS) as i64, gx0 + (c1 * TS) as i64);
        let wins: Vec<Option<(usize, i64, i64, usize, usize, Vec<u8>)>> = self
            .sources
            .par_iter()
            .enumerate()
            .map(|(si, s)| -> Result<_> {
                let (x0, x1) = (xa.max(s.gx), xb.min(s.gx + s.w as i64));
                let (y0, y1) = (gy0.max(s.gy), (gy0 + TS as i64).min(s.gy + s.h as i64));
                if x0 >= x1 || y0 >= y1 {
                    return Ok(None);
                }
                let (sx, sy, cw, ch) = ((x0 - s.gx) as usize, (y0 - s.gy) as usize, (x1 - x0) as usize, (y1 - y0) as usize);
                let sub = match s.kind {
                    SourceKind::RgbaTiff => histopo_core::raster::read_rgba_window_bsq(&s.path, sx, sy, cw, ch),
                    SourceKind::JpegCog => crate::cog::read_rgba_window(&s.path, sx as i64, sy as i64, cw, ch),
                }
                .with_context(|| format!("reading {}", s.path.display()))?;
                let mut sub = sub;
                if let Some(f) = &s.harm {
                    f.apply_bsq(&mut sub, sx, sy, cw, ch, s.w, s.h);
                }
                Ok(Some((si, x0, y0, cw, ch, sub)))
            })
            .collect::<Result<_>>()?;
        // later sources on top where alpha > 0 (VRT semantics)
        for (_, x0, y0, cw, ch, sub) in wins.into_iter().flatten() {
            let n = cw * ch;
            for yy in 0..ch {
                let dy = (y0 - gy0) as usize + yy;
                for xx in 0..cw {
                    let si = yy * cw + xx;
                    let a = sub[3 * n + si];
                    if a > 0 {
                        let d = (dy * w + (x0 - gx0) as usize + xx) * 4;
                        strip[d] = sub[si];
                        strip[d + 1] = sub[n + si];
                        strip[d + 2] = sub[2 * n + si];
                        strip[d + 3] = a;
                    }
                }
            }
        }
        Ok(strip)
    }

    fn encode_tile(&self, strip: &[u8], l: usize, tx: usize) -> Result<Enc> {
        let w = self.geo.dims[l].0;
        let x0 = tx * TS;
        let cw = (w - x0).min(TS);
        let mut rgb = vec![0u8; TS_PX * 3];
        let mut bits = vec![0u8; MASK_BYTES];
        let mut any = false;
        for y in 0..TS {
            let row = &strip[(y * w + x0) * 4..(y * w + x0 + cw) * 4];
            for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                let o = (y * TS + x) * 3;
                rgb[o..o + 3].copy_from_slice(&px[..3]);
                if px[3] != 0 {
                    bits[y * (TS / 8) + x / 8] |= 0x80 >> (x % 8);
                    any = true;
                }
            }
        }
        if !any {
            return Ok(Enc::default());
        }
        Ok(Enc { img: self.jpeg.tile(&rgb)?, mask: deflate(&bits)? })
    }

    /// Encoded tiles of one row of level `l`: dirty ones are encoded from `strip`, clean ones copied.
    fn encode_row(&self, l: usize, ty: usize, strip: Option<&Strip>) -> Result<Vec<(Enc, bool)>> {
        let tw = self.geo.tw[l];
        (0..tw)
            .into_par_iter()
            .map(|tx| {
                let i = ty * tw + tx;
                if self.dirty[l][i] {
                    let s = strip.context("dirty tile without composed pixels")?;
                    Ok((self.encode_tile(s, l, tx)?, false))
                } else {
                    let old = self.old.as_ref().context("clean tile without an old COG")?;
                    let (ol, oi) = old.map[&self.hashes[l][i]];
                    Ok((old.tile(ol, oi)?, true))
                }
            })
            .collect()
    }

    fn commit_row(&mut self, l: usize, ty: usize, encs: Vec<(Enc, bool)>, strip: Option<Strip>) -> Result<()> {
        for (e, reused) in &encs {
            self.sinks[l].push(e)?;
            self.reused += *reused as usize;
            if l == 0 {
                self.full_reused += *reused as usize;
            }
            self.sparse += e.img.is_empty() as usize;
        }
        if l + 1 >= self.geo.nlev() {
            return Ok(());
        }
        let last = ty + 1 == self.geo.th[l];
        if ty.is_multiple_of(2) {
            if last {
                self.parent_row(l, ty / 2, strip, None)?;
            } else {
                self.pending[l] = Some(strip);
            }
        } else {
            let a = self.pending[l].take().context("missing even child row")?;
            self.parent_row(l, ty / 2, a, strip)?;
        }
        Ok(())
    }

    fn parent_row(&mut self, l: usize, pty: usize, a: Option<Strip>, b: Option<Strip>) -> Result<()> {
        let p = l + 1;
        let tw = self.geo.tw[p];
        let row_need = (0..tw).any(|tx| self.need[p][pty * tw + tx]);
        let strip = if row_need { Some(downsample(a.as_deref(), b.as_deref(), self.geo.dims[l].0, self.geo.dims[p].0)) } else { None };
        let encs = self.encode_row(p, pty, strip.as_ref())?;
        self.commit_row(p, pty, encs, strip)
    }
}

/// Alpha-aware 2x2 box downsample of two stacked child strips (rows 0..127 of the parent come from
/// `a`, 128..255 from `b`). Mean of the opaque pixels, alpha 255 if any is opaque; a block with no
/// opaque pixel takes the plain mean of its (transparent, black) pixels. Pixels beyond the child
/// raster are absent.
pub(crate) fn downsample(a: Option<&[u8]>, b: Option<&[u8]>, wc: usize, wp: usize) -> Strip {
    let mut out = vec![0u8; wp * TS * 4];
    out.par_chunks_mut(wp * 4).enumerate().for_each(|(y, row)| {
        let (src, ly) = if y < TS / 2 { (a, 2 * y) } else { (b, 2 * (y - TS / 2)) };
        let Some(src) = src else { return };
        for x in 0..wp {
            let (mut sum, mut all, mut cnt, mut n) = ([0u32; 3], [0u32; 3], 0u32, 0u32);
            for (dy, dx) in [(0usize, 0usize), (0, 1), (1, 0), (1, 1)] {
                let (cx, cy) = (2 * x + dx, ly + dy);
                if cx >= wc || cy >= TS {
                    continue;
                }
                let px = &src[(cy * wc + cx) * 4..(cy * wc + cx) * 4 + 4];
                n += 1;
                for k in 0..3 {
                    all[k] += px[k] as u32;
                }
                if px[3] != 0 {
                    cnt += 1;
                    for k in 0..3 {
                        sum[k] += px[k] as u32;
                    }
                }
            }
            let o = &mut row[x * 4..x * 4 + 4];
            if cnt > 0 {
                for k in 0..3 {
                    o[k] = ((sum[k] + cnt / 2) / cnt) as u8;
                }
                o[3] = 255;
            } else if n > 0 {
                for k in 0..3 {
                    o[k] = ((all[k] + n / 2) / n) as u8;
                }
            }
        }
    });
    out
}

// ---------------------------------------------------------------- TIFF structure

pub(crate) struct Ent {
    pub(crate) tag: u16,
    pub(crate) typ: u16,
    pub(crate) count: u64,
    pub(crate) val: Vec<u8>,
}

pub(crate) fn e_short(tag: u16, v: &[u16]) -> Ent {
    Ent { tag, typ: 3, count: v.len() as u64, val: v.iter().flat_map(|x| x.to_le_bytes()).collect() }
}
fn e_uint(tag: u16, v: u64) -> Ent {
    if v < 65536 {
        e_short(tag, &[v as u16])
    } else {
        Ent { tag, typ: 4, count: 1, val: (v as u32).to_le_bytes().to_vec() }
    }
}
pub(crate) fn e_long(tag: u16, v: u32) -> Ent {
    Ent { tag, typ: 4, count: 1, val: v.to_le_bytes().to_vec() }
}
fn e_doubles(tag: u16, v: &[f64]) -> Ent {
    Ent { tag, typ: 12, count: v.len() as u64, val: v.iter().flat_map(|x| x.to_le_bytes()).collect() }
}
pub(crate) fn e_ascii(tag: u16, s: &str) -> Ent {
    let mut val = s.as_bytes().to_vec();
    val.push(0);
    Ent { tag, typ: 2, count: val.len() as u64, val }
}
pub(crate) fn e_arr(tag: u16, v: &[u64], big: bool) -> Ent {
    if big {
        Ent { tag, typ: 16, count: v.len() as u64, val: v.iter().flat_map(|x| x.to_le_bytes()).collect() }
    } else {
        Ent { tag, typ: 4, count: v.len() as u64, val: v.iter().flat_map(|x| (*x as u32).to_le_bytes()).collect() }
    }
}

/// Serialise one IFD placed at `at`: table, then out-of-line values.
pub(crate) fn build_ifd(mut ents: Vec<Ent>, big: bool, at: u64, next: u64) -> Vec<u8> {
    ents.sort_by_key(|e| e.tag);
    let (inline, esz) = if big { (8usize, 20usize) } else { (4, 12) };
    let head = if big { 8 } else { 2 };
    let tail = if big { 8 } else { 4 };
    let table = head + esz * ents.len() + tail;
    let align = if big { 8 } else { 2 };
    let mut out: Vec<u8> = Vec::with_capacity(table + 1024);
    if big {
        out.extend_from_slice(&(ents.len() as u64).to_le_bytes());
    } else {
        out.extend_from_slice(&(ents.len() as u16).to_le_bytes());
    }
    let mut ext: Vec<u8> = Vec::new();
    let ext_base = at + table as u64;
    for e in &ents {
        out.extend_from_slice(&e.tag.to_le_bytes());
        out.extend_from_slice(&e.typ.to_le_bytes());
        if big {
            out.extend_from_slice(&e.count.to_le_bytes());
        } else {
            out.extend_from_slice(&(e.count as u32).to_le_bytes());
        }
        if e.val.len() <= inline {
            out.extend_from_slice(&e.val);
            out.extend(std::iter::repeat_n(0u8, inline - e.val.len()));
        } else {
            while !(ext_base + ext.len() as u64).is_multiple_of(align) {
                ext.push(0);
            }
            let off = ext_base + ext.len() as u64;
            if big {
                out.extend_from_slice(&off.to_le_bytes());
            } else {
                out.extend_from_slice(&(off as u32).to_le_bytes());
            }
            ext.extend_from_slice(&e.val);
        }
    }
    if big {
        out.extend_from_slice(&next.to_le_bytes());
    } else {
        out.extend_from_slice(&(next as u32).to_le_bytes());
    }
    out.extend_from_slice(&ext);
    while !(at + out.len() as u64).is_multiple_of(align) {
        out.push(0);
    }
    out
}

/// Patch the `next IFD` offset of an IFD serialised by `build_ifd` (it sits right after the entry table).
pub(crate) fn set_next_ifd(bytes: &mut [u8], big: bool, next: u64) {
    let nent = if big { u64::from_le_bytes(bytes[..8].try_into().unwrap()) as usize } else { u16::from_le_bytes([bytes[0], bytes[1]]) as usize };
    let table_end = (if big { 8 } else { 2 }) + (if big { 20 } else { 12 }) * nent;
    if big {
        bytes[table_end..table_end + 8].copy_from_slice(&next.to_le_bytes());
    } else {
        bytes[table_end..table_end + 4].copy_from_slice(&(next as u32).to_le_bytes());
    }
}

struct IfdSpec {
    level: usize,
    mask: bool,
}

fn ifd_entries(spec: &IfdSpec, geo: &Geo, jpeg: &Jpeg, zoom: u8, big: bool, offs: &[u64], cnts: &[u64]) -> Vec<Ent> {
    let (w, h) = geo.dims[spec.level];
    let mut e = vec![e_uint(256, w as u64), e_uint(257, h as u64), e_uint(322, TS as u64), e_uint(323, TS as u64), e_arr(324, offs, big), e_arr(325, cnts, big)];
    if spec.mask {
        e.push(e_long(254, if spec.level == 0 { 4 } else { 5 }));
        e.extend([e_short(258, &[1]), e_short(259, &[8]), e_short(262, &[4]), e_short(277, &[1]), e_short(284, &[1]), e_short(317, &[1]), e_short(339, &[1])]);
        return e;
    }
    if spec.level > 0 {
        e.push(e_long(254, 1));
    }
    e.extend([e_short(258, &[8, 8, 8]), e_short(259, &[7]), e_short(262, &[6]), e_short(277, &[3]), e_short(284, &[1]), e_short(339, &[1, 1, 1])]);
    e.push(Ent { tag: 347, typ: 7, count: jpeg.tables.len() as u64, val: jpeg.tables.clone() });
    e.push(e_short(530, &[2, 2]));
    let rbw: Vec<u8> = [0u32, 1, 255, 1, 128, 1, 255, 1, 128, 1, 255, 1].iter().flat_map(|x| x.to_le_bytes()).collect();
    e.push(Ent { tag: 532, typ: 5, count: 6, val: rbw });
    if spec.level == 0 {
        let res = zoom_res(zoom);
        let tx = geo.col0 as f64 * TS as f64 * res - WEB_HALF;
        let ty = WEB_HALF - geo.row0 as f64 * TS as f64 * res;
        e.push(e_doubles(33550, &[res, res, 0.0]));
        e.push(e_doubles(33922, &[0.0, 0.0, 0.0, tx, ty, 0.0]));
        e.push(e_short(34735, &[1, 1, 0, 7, 1024, 0, 1, 1, 1025, 0, 1, 1, 1026, 34737, 25, 0, 2049, 34737, 7, 25, 2054, 0, 1, 9102, 3072, 0, 1, 3857, 3076, 0, 1, 9001]));
        e.push(e_ascii(34737, "WGS 84 / Pseudo-Mercator|WGS 84|"));
        e.push(e_ascii(
            42112,
            &format!("<GDALMetadata>\n  <Item name=\"NAME\" domain=\"TILING_SCHEME\">GoogleMapsCompatible</Item>\n  <Item name=\"ZOOM_LEVEL\" domain=\"TILING_SCHEME\">{zoom}</Item>\n  <Item name=\"OVERVIEW_RESAMPLING\" domain=\"IMAGE_STRUCTURE\">AVERAGE</Item>\n</GDALMetadata>\n"),
        ));
    }
    e
}

// ---------------------------------------------------------------- driver

/// Write the COG for `sources` (bottom -> top) to `out` (atomically, via `<out>.tmp.tif`) together
/// with `<out>.tiles.json`.
pub fn write_cog(sources: &[CogSource], p: &WriteParams, out: &Path) -> Result<CogWriteStats> {
    ensure!(!sources.is_empty(), "no sources");
    ensure!(p.zoom <= 24, "zoom {} out of range", p.zoom);
    let t = TS as i64;
    let col0 = sources.iter().map(|s| s.gx.div_euclid(t)).min().unwrap();
    let row0 = sources.iter().map(|s| s.gy.div_euclid(t)).min().unwrap();
    let col1 = sources.iter().map(|s| (s.gx + s.w as i64 + t - 1).div_euclid(t)).max().unwrap();
    let row1 = sources.iter().map(|s| (s.gy + s.h as i64 + t - 1).div_euclid(t)).max().unwrap();
    let span = 1i64 << p.zoom;
    ensure!(col0 >= 0 && row0 >= 0 && col1 <= span && row1 <= span, "sources exceed the z{} grid", p.zoom);
    let geo = Geo::new(col0, row0, (col1 - col0) as usize, (row1 - row0) as usize);
    let nlev = geo.nlev();
    let jpeg = Jpeg::new(p.quality)?;

    // ---- tile hashes for every level
    let salt = format!("w{WRITER_VERSION}/{}/q{}/z{}", p.salt, p.quality, p.zoom);
    let mut hashes: Vec<Vec<Hash>> = Vec::with_capacity(nlev);
    let l0: Vec<Hash> = (0..geo.th[0] * geo.tw[0])
        .into_par_iter()
        .map(|i| {
            let (cx, cy) = ((i % geo.tw[0]) as i64, (i / geo.tw[0]) as i64);
            let (ax, ay) = (geo.col0 + cx, geo.row0 + cy);
            let (x0, y0) = (ax * t, ay * t);
            let mut h = Sha256::new();
            h.update(salt.as_bytes());
            h.update(b"|L0|");
            h.update(ax.to_le_bytes());
            h.update(ay.to_le_bytes());
            for s in sources {
                if s.gx < x0 + t && s.gx + s.w as i64 > x0 && s.gy < y0 + t && s.gy + s.h as i64 > y0 {
                    h.update(s.id.as_bytes());
                    h.update([0]);
                    h.update(s.gx.to_le_bytes());
                    h.update(s.gy.to_le_bytes());
                    h.update((s.w as u64).to_le_bytes());
                    h.update((s.h as u64).to_le_bytes());
                }
            }
            digest(h)
        })
        .collect();
    hashes.push(l0);
    for l in 1..nlev {
        let prev = &hashes[l - 1];
        let (ptw, pth) = (geo.tw[l - 1], geo.th[l - 1]);
        let mut v = Vec::with_capacity(geo.tw[l] * geo.th[l]);
        for ty in 0..geo.th[l] {
            for tx in 0..geo.tw[l] {
                let mut h = Sha256::new();
                h.update(salt.as_bytes());
                h.update(b"|OV|");
                h.update((l as u64).to_le_bytes());
                for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let (cx, cy) = (2 * tx + dx, 2 * ty + dy);
                    if cx < ptw && cy < pth {
                        h.update(prev[cy * ptw + cx]);
                    } else {
                        h.update([0u8; 16]);
                    }
                }
                v.push(digest(h));
            }
        }
        hashes.push(v);
    }

    // ---- old COG, dirty / needed-raw sets
    let old = if p.incremental {
        let side: Option<TilesSidecar> = std::fs::read_to_string(tiles_sidecar_path(out)).ok().and_then(|s| serde_json::from_str(&s).ok());
        match side {
            Some(s) if s.writer == WRITER_VERSION && s.salt == salt && s.z == p.zoom && s.quality == p.quality && out.exists() => match OldCog::open(out, &s, &jpeg) {
                Ok(o) => Some(o),
                Err(e) => {
                    tracing::warn!("previous COG not reusable: {e:#}");
                    None
                }
            },
            _ => None,
        }
    } else {
        None
    };
    let dirty: Vec<Vec<bool>> = hashes.iter().map(|lv| lv.iter().map(|h| old.as_ref().is_none_or(|o| !o.map.contains_key(h))).collect()).collect();
    let mut need = dirty.clone();
    for l in (0..nlev - 1).rev() {
        for ty in 0..geo.th[l] {
            for tx in 0..geo.tw[l] {
                if need[l + 1][(ty / 2) * geo.tw[l + 1] + tx / 2] {
                    need[l][ty * geo.tw[l] + tx] = true;
                }
            }
        }
    }

    let tmp = {
        let mut s = out.as_os_str().to_owned();
        s.push(".tmp.tif");
        PathBuf::from(s)
    };
    let spool_paths: Vec<PathBuf> = (0..nlev)
        .map(|l| {
            let mut s = out.as_os_str().to_owned();
            s.push(format!(".lvl{l}.spool"));
            PathBuf::from(s)
        })
        .collect();
    let _guard = SpoolGuard(spool_paths.iter().cloned().chain([tmp.clone()]).collect());
    let sinks = spool_paths.iter().map(|p| Sink::new(p.clone())).collect::<Result<Vec<_>>>()?;

    let mut w = Writer { sources, geo, jpeg, hashes, dirty, need, old, sinks, pending: vec![None; nlev], reused: 0, sparse: 0, full_reused: 0 };

    // ---- full-resolution rows in parallel groups, committed (and cascaded) in order
    let rows = w.geo.th[0];
    let strip_bytes = w.geo.dims[0].0 * TS * 4;
    let group = (1_500_000_000usize / (strip_bytes * 3).max(1)).clamp(1, rayon::current_num_threads().max(1));
    let mut ty = 0;
    while ty < rows {
        let end = (ty + group).min(rows);
        let results: Vec<(usize, Vec<(Enc, bool)>, Option<Strip>)> = (ty..end)
            .into_par_iter()
            .map(|r| -> Result<_> {
                let tw = w.geo.tw[0];
                let needed: Vec<usize> = (0..tw).filter(|&tx| w.need[0][r * tw + tx]).collect();
                let strip = if let (Some(&a), Some(&b)) = (needed.first(), needed.last()) { Some(w.compose_row(r, a, b + 1)?) } else { None };
                let encs = w.encode_row(0, r, strip.as_ref())?;
                Ok((r, encs, strip))
            })
            .collect::<Result<_>>()?;
        for (r, encs, strip) in results {
            w.commit_row(0, r, encs, strip)?;
        }
        ty = end;
    }
    for s in &mut w.sinks {
        s.w.flush()?;
    }

    // ---- layout
    let nov = nlev - 1;
    let total_spool: u64 = w.sinks.iter().map(|s| s.pos).sum();
    let mut big = false;
    let ifd_order: Vec<IfdSpec> = std::iter::once(IfdSpec { level: 0, mask: false })
        .chain(std::iter::once(IfdSpec { level: 0, mask: true }))
        .chain((1..=nov).map(|l| IfdSpec { level: l, mask: false }))
        .chain((1..=nov).map(|l| IfdSpec { level: l, mask: true }))
        .collect();
    let ghost_len = GHOST.len();
    let ghost = format!("GDAL_STRUCTURAL_METADATA_SIZE={ghost_len:06} bytes\n{GHOST}");
    let (ifd_start, ifd_bytes) = loop {
        let hdr = if big { 16 } else { 8 };
        let start = (hdr + ghost.len()).next_multiple_of(if big { 8 } else { 2 }) as u64;
        let mut at = start;
        for spec in &ifd_order {
            let n = w.nt(spec.level);
            let z = vec![0u64; n];
            at += build_ifd(ifd_entries(spec, &w.geo, &w.jpeg, p.zoom, big, &z, &z), big, at, 0).len() as u64;
        }
        if !big && at + total_spool >= 4_000_000_000 {
            big = true;
            continue;
        }
        break (start, at - start);
    };
    // data base per level: smallest overview first, full resolution last
    let mut base = vec![0u64; nlev];
    let mut cur = ifd_start + ifd_bytes;
    for l in (0..nlev).rev() {
        base[l] = cur;
        cur += w.sinks[l].pos;
    }
    let mut body: Vec<u8> = Vec::with_capacity(ifd_bytes as usize);
    let mut at = ifd_start;
    for (k, spec) in ifd_order.iter().enumerate() {
        let sink = &w.sinks[spec.level];
        let (mut offs, mut cnts) = (Vec::with_capacity(sink.recs.len()), Vec::with_capacity(sink.recs.len()));
        for r in &sink.recs {
            let (o, c) = if spec.mask { (r[2], r[3]) } else { (r[0], r[1]) };
            offs.push(if c == 0 { 0 } else { base[spec.level] + o });
            cnts.push(c);
        }
        let ents = ifd_entries(spec, &w.geo, &w.jpeg, p.zoom, big, &offs, &cnts);
        let mut bytes = build_ifd(ents, big, at, 0);
        let next = if k + 1 < ifd_order.len() { at + bytes.len() as u64 } else { 0 };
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
    f.write_all(ghost.as_bytes())?;
    let hdr = if big { 16 } else { 8 };
    f.write_all(&vec![0u8; ifd_start as usize - hdr - ghost.len()])?;
    f.write_all(&body)?;
    for l in (0..nlev).rev() {
        let mut r = BufReader::with_capacity(1 << 20, File::open(&w.sinks[l].path)?);
        std::io::copy(&mut r, &mut f)?;
    }
    f.flush()?;
    drop(f);

    let side = TilesSidecar { writer: WRITER_VERSION, salt, z: p.zoom, quality: p.quality, levels: w.hashes.iter().map(|lv| lv.iter().map(hex).collect()).collect() };
    let side_path = tiles_sidecar_path(out);
    let side_tmp = {
        let mut s = side_path.as_os_str().to_owned();
        s.push(".tmp");
        PathBuf::from(s)
    };
    std::fs::write(&side_tmp, serde_json::to_vec(&side)?)?;
    let bytes = std::fs::metadata(&tmp)?.len();
    std::fs::rename(&tmp, out)?;
    std::fs::rename(&side_tmp, &side_path)?;
    Ok(CogWriteStats {
        width: w.geo.dims[0].0,
        height: w.geo.dims[0].1,
        overviews: nov,
        tiles_total: w.hashes.iter().map(|l| l.len()).sum(),
        tiles_reused: w.reused,
        full_tiles_total: w.hashes[0].len(),
        full_tiles_reused: w.full_reused,
        tiles_sparse: w.sparse,
        bigtiff: big,
        bytes,
    })
}

//! Static PMTiles v3 & MBTiles exporter over built Cloud Optimized GeoTIFFs / combined VRTs.

use anyhow::{Context, Result};
use histopo_core::Gdal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TileFormat {
    Pmtiles,
    Mbtiles,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportSummary {
    pub source: String,
    pub output: String,
    pub format: TileFormat,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub tiles: u64,
    pub unique_blobs: u64,
    pub bytes: u64,
}

/// Convert TMS `(z, x, y_xyz)` into PMTiles v3 Hilbert tile ID.
pub fn zxy_to_tile_id(z: u8, x: u32, y: u32) -> u64 {
    if z == 0 {
        return 0;
    }
    let acc = ((1u64 << (2 * z as u32)) - 1) / 3;
    let n = 1u64 << z;
    let mut px = x as u64;
    let mut py = y as u64;
    let mut d = 0u64;
    let mut s = n >> 1;
    while s > 0 {
        let rx = u64::from((px & s) != 0);
        let ry = u64::from((py & s) != 0);
        d += s * s * ((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                px = (n - 1).wrapping_sub(px);
                py = (n - 1).wrapping_sub(py);
            }
            std::mem::swap(&mut px, &mut py);
        }
        s >>= 1;
    }
    acc + d
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirEntry {
    tile_id: u64,
    offset: u64,
    length: u32,
    run_length: u32,
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn encode_directory(entries: &[DirEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 6 + 8);
    put_varint(&mut out, entries.len() as u64);
    let mut last_id = 0u64;
    for e in entries {
        put_varint(&mut out, e.tile_id - last_id);
        last_id = e.tile_id;
    }
    for e in entries {
        put_varint(&mut out, e.run_length as u64);
    }
    for e in entries {
        put_varint(&mut out, e.length as u64);
    }
    for (i, e) in entries.iter().enumerate() {
        if i > 0 && e.offset == entries[i - 1].offset + entries[i - 1].length as u64 {
            put_varint(&mut out, 0);
        } else {
            put_varint(&mut out, e.offset + 1);
        }
    }
    out
}

fn gzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data)?;
    Ok(e.finish()?)
}

/// Max gzip root directory size so header + root fit the first 16 KiB range clients fetch.
const ROOT_BUDGET: usize = 16384 - 127;

/// Gzip-compressed `(root, leaves)` like the reference `optimize_directories`: a single root when
/// it fits the 16 KiB budget, otherwise entries are split into leaf directories of `N` entries
/// (N starts at 4096 and doubles until the root fits); root entries point at leaves with
/// `run_length = 0`, and `leaves` is the concatenated leaf section.
fn build_directories(entries: &[DirEntry]) -> Result<(Vec<u8>, Vec<u8>)> {
    let root = gzip(&encode_directory(entries))?;
    if root.len() <= ROOT_BUDGET {
        return Ok((root, Vec::new()));
    }
    let mut n = 4096usize;
    loop {
        let mut leaves = Vec::new();
        let mut root_entries = Vec::new();
        for chunk in entries.chunks(n) {
            let blob = gzip(&encode_directory(chunk))?;
            root_entries.push(DirEntry { tile_id: chunk[0].tile_id, offset: leaves.len() as u64, length: blob.len() as u32, run_length: 0 });
            leaves.extend_from_slice(&blob);
        }
        let root = gzip(&encode_directory(&root_entries))?;
        if root.len() <= ROOT_BUDGET || n >= entries.len() {
            return Ok((root, leaves));
        }
        n *= 2;
    }
}

/// Shared PMTiles v3 writer tail: sha256 dedupe of tile blobs into a spool file, run-length
/// directory entries, header + metadata, atomic temp-file rename.
///
/// Tiles must be pushed in strictly ascending tile-id order (clustered archive).
struct PmtilesSink {
    spool: BufWriter<tempfile::NamedTempFile>,
    seen: HashMap<[u8; 32], (u64, u32)>,
    entries: Vec<DirEntry>,
    cursor: u64,
    unique_blobs: u64,
    addressed: u64,
}

impl PmtilesSink {
    fn new(pmtiles: &Path) -> Result<Self> {
        if let Some(p) = pmtiles.parent() {
            std::fs::create_dir_all(p)?;
        }
        let out_parent = pmtiles.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        Ok(Self {
            spool: BufWriter::with_capacity(256 * 1024, tempfile::NamedTempFile::new_in(out_parent)?),
            seen: HashMap::new(),
            entries: Vec::new(),
            cursor: 0,
            unique_blobs: 0,
            addressed: 0,
        })
    }

    fn push(&mut self, tile_id: u64, data: &[u8]) -> Result<()> {
        let digest: [u8; 32] = Sha256::digest(data).into();
        let (offset, length) = if let Some(&cached) = self.seen.get(&digest) {
            cached
        } else {
            let off = self.cursor;
            let len = data.len() as u32;
            self.spool.write_all(data)?;
            self.cursor += data.len() as u64;
            self.unique_blobs += 1;
            self.seen.insert(digest, (off, len));
            (off, len)
        };
        self.addressed += 1;
        if let Some(last) = self.entries.last_mut() {
            if last.offset == offset && last.length == length && last.tile_id + last.run_length as u64 == tile_id {
                last.run_length += 1;
                return Ok(());
            }
        }
        self.entries.push(DirEntry { tile_id, offset, length, run_length: 1 });
        Ok(())
    }

    fn finish(self, pmtiles: &Path, layer_name: &str, tile_type: u8, min_z: u8, max_z: u8, bounds: [f64; 4]) -> Result<ExportSummary> {
        let PmtilesSink { spool, entries, cursor: data_cursor, unique_blobs, addressed: addressed_tiles, .. } = self;
        let mut blob_file = spool.into_inner().map_err(|e| e.into_error())?;
        std::io::Seek::seek(&mut blob_file, std::io::SeekFrom::Start(0))?;

        let center_lon = (bounds[0] + bounds[2]) * 0.5;
        let center_lat = (bounds[1] + bounds[3]) * 0.5;
        let center_zoom = ((min_z as u16 + max_z as u16) / 2) as u8;

        let tilejson = serde_json::json!({
            "name": layer_name,
            "format": match tile_type { 3 => "png", 5 => "webp", _ => "jpg" },
            "bounds": bounds,
            "center": [center_lon, center_lat, center_zoom],
            "minzoom": min_z,
            "maxzoom": max_z,
        });
        let meta_bytes = serde_json::to_vec(&tilejson)?;
        let meta_bytes = gzip(&meta_bytes)?;
        let (root_dir, leaves) = build_directories(&entries)?;

        let root_off = 127u64;
        let root_len = root_dir.len() as u64;
        let meta_off = root_off + root_len;
        let meta_len = meta_bytes.len() as u64;
        let leaf_off = meta_off + meta_len;
        let leaf_len = leaves.len() as u64;
        let data_off = leaf_off + leaf_len;

        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = pmtiles.with_extension(format!("pmtiles.tmp.{}.{seq}", std::process::id()));
        let mut w = BufWriter::with_capacity(256 * 1024, File::create(&tmp)?);
        let mut hdr = [0u8; 127];
        hdr[0..7].copy_from_slice(b"PMTiles");
        hdr[7] = 3;
        let put_u64 = |buf: &mut [u8], pos: usize, val: u64| buf[pos..pos + 8].copy_from_slice(&val.to_le_bytes());
        let put_i32 = |buf: &mut [u8], pos: usize, val: i32| buf[pos..pos + 4].copy_from_slice(&val.to_le_bytes());
        put_u64(&mut hdr, 8, root_off);
        put_u64(&mut hdr, 16, root_len);
        put_u64(&mut hdr, 24, meta_off);
        put_u64(&mut hdr, 32, meta_len);
        put_u64(&mut hdr, 40, leaf_off);
        put_u64(&mut hdr, 48, leaf_len);
        put_u64(&mut hdr, 56, data_off);
        put_u64(&mut hdr, 64, data_cursor);
        put_u64(&mut hdr, 72, addressed_tiles);
        put_u64(&mut hdr, 80, entries.len() as u64);
        put_u64(&mut hdr, 88, unique_blobs);
        hdr[96] = 1; // clustered = true
        hdr[97] = 2; // internal_compression = gzip
        hdr[98] = 1; // tile_compression = None
        hdr[99] = tile_type;
        hdr[100] = min_z;
        hdr[101] = max_z;
        put_i32(&mut hdr, 102, (bounds[0] * 1e7).round() as i32);
        put_i32(&mut hdr, 106, (bounds[1] * 1e7).round() as i32);
        put_i32(&mut hdr, 110, (bounds[2] * 1e7).round() as i32);
        put_i32(&mut hdr, 114, (bounds[3] * 1e7).round() as i32);
        hdr[118] = center_zoom;
        put_i32(&mut hdr, 119, (center_lon * 1e7).round() as i32);
        put_i32(&mut hdr, 123, (center_lat * 1e7).round() as i32);

        w.write_all(&hdr)?;
        w.write_all(&root_dir)?;
        w.write_all(&meta_bytes)?;
        w.write_all(&leaves)?;
        std::io::copy(&mut blob_file, &mut w)?;
        w.flush()?;
        drop(w);
        drop(blob_file);
        std::fs::rename(&tmp, pmtiles)?;

        Ok(ExportSummary {
            source: String::new(),
            output: pmtiles.display().to_string(),
            format: TileFormat::Pmtiles,
            min_zoom: min_z,
            max_zoom: max_z,
            tiles: addressed_tiles,
            unique_blobs,
            bytes: std::fs::metadata(pmtiles).map(|m| m.len()).unwrap_or(0),
        })
    }
}

/// Convert an `.mbtiles` SQLite raster pyramid into a valid PMTiles v3 archive.
pub fn mbtiles_to_pmtiles(mbtiles: &Path, pmtiles: &Path, layer_name: &str) -> Result<ExportSummary> {
    let conn = rusqlite::Connection::open_with_flags(
        mbtiles,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .with_context(|| format!("opening MBTiles {}", mbtiles.display()))?;

    let mut meta: HashMap<String, String> = HashMap::new();
    if let Ok(mut st) = conn.prepare("SELECT name, value FROM metadata") {
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows {
            let (k, v) = r?;
            meta.insert(k, v);
        }
    }

    let tile_type: u8 = match meta.get("format").map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("png") => 3,
        Some("webp") => 5,
        _ => 2, // JPEG
    };

    let mut stmt = conn.prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles")?;
    let mut raw_tiles: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut min_z = u8::MAX;
    let mut max_z = 0u8;
    for row in stmt.query_map([], |r| {
        Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?, r.get::<_, u32>(2)?, r.get::<_, Vec<u8>>(3)?))
    })? {
        let (z32, x, tms_y, data) = row?;
        if z32 > 24 || data.is_empty() {
            continue;
        }
        let z = z32 as u8;
        let max_row = (1u32 << z).saturating_sub(1);
        let xyz_y = max_row.saturating_sub(tms_y);
        let id = zxy_to_tile_id(z, x, xyz_y);
        min_z = min_z.min(z);
        max_z = max_z.max(z);
        raw_tiles.push((id, data));
    }
    anyhow::ensure!(!raw_tiles.is_empty(), "MBTiles {} contains no raster tiles", mbtiles.display());
    raw_tiles.sort_by_key(|t| t.0);

    let mut sink = PmtilesSink::new(pmtiles)?;
    for (tile_id, data) in raw_tiles {
        sink.push(tile_id, &data)?;
    }

    let bounds: [f64; 4] = meta
        .get("bounds")
        .and_then(|b| {
            let v: Vec<f64> = b.split(',').filter_map(|p| p.trim().parse::<f64>().ok()).collect();
            (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
        })
        .unwrap_or([-125.5, 24.0, -66.5, 50.0]);
    let mut sum = sink.finish(pmtiles, layer_name, tile_type, min_z, max_z, bounds)?;
    sum.source = mbtiles.display().to_string();
    Ok(sum)
}

// ---------------------------------------------------------------------------------------------
// Direct COG -> PMTiles (no GDAL)
// ---------------------------------------------------------------------------------------------

use crate::cog::{classify_bits, decode_jpeg_rgb, pack_bits, unpack_bits, AlphaClass, Cog, TS, TS_PX};
use rayon::prelude::*;
use std::os::unix::fs::FileExt;

/// Where a tile's JPEG bytes live.
#[derive(Clone, Copy, Debug)]
enum Loc {
    /// Tile index in the source COG's full-resolution IFD (needs JPEGTables splicing).
    Cog(usize),
    /// Complete JPEG in the owning level's spool file.
    Spool { off: u64, len: u32 },
}

/// Per-tile alpha coverage.
enum Alpha {
    Opaque,
    /// Packed 1 bpp mask (MSB first, 32 B/row), only for partially transparent tiles.
    Bits(Box<[u8]>),
    /// Max-zoom partial tile: re-read the COG mask tile on demand instead of holding 8 KB.
    CogMask(usize),
}

struct Rec {
    loc: Loc,
    alpha: Alpha,
}

struct Level {
    z: u8,
    tiles: HashMap<(u32, u32), Rec>,
    spool: Option<tempfile::NamedTempFile>,
}

/// One decoded child tile: interleaved RGB and an optional per-pixel 0/1 alpha (None = opaque).
struct ChildTile<'a> {
    rgb: &'a [u8],
    alpha: Option<&'a [u8]>,
}

/// Alpha-aware 2x2 box downsample of four 256x256 children (order: NW, NE, SW, SE) into one
/// parent tile.
///
/// * parent RGB = mean of the *opaque* child pixels of each 2x2 block (transparent pixels do
///   not darken edges); a block with no opaque pixel takes the plain mean of its four pixels
///   (what the children carried);
/// * parent alpha = 1 if ANY of the four pixels is opaque (edges never erode);
/// * a missing child is transparent and black (0), matching the black GDAL leaves under masked
///   pixels in the full-res tiles and in the GDAL fallback path.
#[allow(clippy::manual_checked_ops)]
fn downsample_quad(children: &[Option<ChildTile>; 4]) -> (Vec<u8>, Vec<u8>) {
    let mut rgb = vec![0u8; TS_PX * 3];
    let mut alpha = vec![0u8; TS_PX];
    let half = TS / 2;
    for (q, child) in children.iter().enumerate() {
        let Some(c) = child else { continue };
        let (ox, oy) = ((q & 1) * half, (q >> 1) * half);
        for j in 0..half {
            for i in 0..half {
                let mut sum = [0u32; 3];
                let mut all = [0u32; 3];
                let mut cnt = 0u32;
                for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let p = (2 * j + dy) * TS + 2 * i + dx;
                    let opaque = c.alpha.is_none_or(|a| a[p] != 0);
                    for ch in 0..3 {
                        let v = c.rgb[p * 3 + ch] as u32;
                        all[ch] += v;
                        if opaque {
                            sum[ch] += v;
                        }
                    }
                    cnt += opaque as u32;
                }
                let o = (oy + j) * TS + ox + i;
                if cnt > 0 {
                    for ch in 0..3 {
                        rgb[o * 3 + ch] = ((sum[ch] + cnt / 2) / cnt) as u8;
                    }
                    alpha[o] = 1;
                } else {
                    for ch in 0..3 {
                        rgb[o * 3 + ch] = ((all[ch] + 2) / 4) as u8;
                    }
                }
            }
        }
    }
    (rgb, alpha)
}

fn encode_jpeg(rgb: &[u8], quality: u8) -> Result<Vec<u8>> {
    use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
    let mut out = Vec::with_capacity(24 * 1024);
    let mut enc = Encoder::new(&mut out, quality.clamp(1, 100));
    enc.set_sampling_factor(SamplingFactor::R_4_2_0);
    enc.encode(rgb, TS as u16, TS as u16, ColorType::Rgb)?;
    Ok(out)
}

/// Decoded RGB + optional per-pixel alpha.
type DecodedTile = (Vec<u8>, Option<Vec<u8>>);

impl Cog {
    fn blob(&self, spool: Option<&File>, loc: &Loc) -> Result<Vec<u8>> {
        match *loc {
            Loc::Cog(i) => self.cog_jpeg(i),
            Loc::Spool { off, len } => {
                let f = spool.context("spool-backed tile without spool")?;
                let mut v = vec![0u8; len as usize];
                f.read_exact_at(&mut v, off)?;
                Ok(v)
            }
        }
    }

    /// Decode a tile to RGB + optional per-pixel alpha.
    fn load(&self, lvl: &Level, rec: &Rec) -> Result<DecodedTile> {
        let rgb = decode_jpeg_rgb(&self.blob(lvl.spool.as_ref().map(|s| s.as_file()), &rec.loc)?)?;
        let alpha = match &rec.alpha {
            Alpha::Opaque => None,
            Alpha::Bits(b) => Some(unpack_bits(b)),
            Alpha::CogMask(i) => Some(unpack_bits(&self.cog_mask_bits(*i)?.context("mask vanished")?)),
        };
        Ok((rgb, alpha))
    }

    /// Scan every full-res tile: skip fully transparent ones, remember partial ones.
    fn scan_max_level(&self) -> Result<Level> {
        let n = self.across as usize * self.down as usize;
        let found: Vec<Option<Rec>> = (0..n)
            .into_par_iter()
            .map(|i| -> Result<Option<Rec>> {
                if self.img.counts[i] == 0 {
                    return Ok(None);
                }
                let Some(bits) = self.cog_mask_bits(i)? else { return Ok(None) };
                Ok(match classify_bits(&bits) {
                    AlphaClass::Transparent => None,
                    AlphaClass::Opaque => Some(Rec { loc: Loc::Cog(i), alpha: Alpha::Opaque }),
                    AlphaClass::Partial => Some(Rec { loc: Loc::Cog(i), alpha: Alpha::CogMask(i) }),
                })
            })
            .collect::<Result<_>>()?;
        let mut tiles = HashMap::new();
        for (i, rec) in found.into_iter().enumerate() {
            if let Some(rec) = rec {
                let tx = self.col0 + (i % self.across as usize) as u32;
                let ty = self.row0 + (i / self.across as usize) as u32;
                tiles.insert((tx, ty), rec);
            }
        }
        anyhow::ensure!(!tiles.is_empty(), "COG has no opaque tiles");
        Ok(Level { z: self.z, tiles, spool: None })
    }

    fn build_parent(&self, src: &Level, px: u32, py: u32, quality: u8) -> Result<Option<(Vec<u8>, Alpha)>> {
        let mut loaded: [Option<DecodedTile>; 4] = [None, None, None, None];
        for (k, slot) in loaded.iter_mut().enumerate() {
            let key = (2 * px + (k as u32 & 1), 2 * py + (k as u32 >> 1));
            if let Some(rec) = src.tiles.get(&key) {
                *slot = Some(self.load(src, rec)?);
            }
        }
        let kids: [Option<ChildTile>; 4] = std::array::from_fn(|k| loaded[k].as_ref().map(|(rgb, a)| ChildTile { rgb, alpha: a.as_deref() }));
        let (rgb, alpha) = downsample_quad(&kids);
        let bits = pack_bits(&alpha);
        let class = match classify_bits(&bits) {
            AlphaClass::Transparent => return Ok(None),
            AlphaClass::Opaque => Alpha::Opaque,
            AlphaClass::Partial => Alpha::Bits(bits.into_boxed_slice()),
        };
        Ok(Some((encode_jpeg(&rgb, quality)?, class)))
    }

    /// Produce level `z-1` from level `z`. Parents are processed in parallel; each task decodes
    /// at most four children (~1 MB transient) and returns only its encoded JPEG, so peak memory
    /// is the tile index + partial-alpha masks of two adjacent levels + ~threads x 1 MB.
    fn build_parent_level(&self, src: &Level, quality: u8, spool_dir: &Path) -> Result<Level> {
        let mut parents: Vec<(u32, u32)> = src.tiles.keys().map(|&(x, y)| (y / 2, x / 2)).collect();
        parents.sort_unstable();
        parents.dedup();
        let mut spool = BufWriter::with_capacity(256 * 1024, tempfile::NamedTempFile::new_in(spool_dir)?);
        let mut cursor = 0u64;
        let mut tiles = HashMap::with_capacity(parents.len());
        for chunk in parents.chunks(512) {
            let built: Vec<Option<(Vec<u8>, Alpha)>> = chunk
                .par_iter()
                .map(|&(py, px)| self.build_parent(src, px, py, quality))
                .collect::<Result<_>>()?;
            for (&(py, px), b) in chunk.iter().zip(built) {
                if let Some((bytes, alpha)) = b {
                    spool.write_all(&bytes)?;
                    tiles.insert((px, py), Rec { loc: Loc::Spool { off: cursor, len: bytes.len() as u32 }, alpha });
                    cursor += bytes.len() as u64;
                }
            }
        }
        let spool = spool.into_inner().map_err(|e| e.into_error())?;
        Ok(Level { z: src.z - 1, tiles, spool: Some(spool) })
    }
}

fn tile_lonlat(z: u8, x: f64, y: f64) -> (f64, f64) {
    let n = (1u64 << z) as f64;
    let lon = x / n * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * y / n)).sinh().atan().to_degrees();
    (lon, lat)
}

/// Write a PMTiles archive straight from a mosaic-built GoogleMapsCompatible JPEG COG, without GDAL.
///
/// * Max zoom: every non-transparent full-res tile is remuxed byte-for-byte (JPEGTables spliced
///   onto the tile stream) - zero generation loss, no decode. Fully transparent tiles (mask
///   all-zero or empty) are omitted.
/// * Lower zooms are built in Rust from the level below (alpha-aware 2x2 average, any-opaque
///   alpha, JPEG q=`jpeg_quality` 4:2:0) until the data fits one tile. COG overviews are not
///   tile-aligned, so they are not reused.
/// * Memory is bounded: per level an index (key -> spool offset + alpha class), the packed alpha
///   masks of partial tiles for the levels being converted, and encoded tiles in per-level
///   temp spool files; parents are decoded per task (<= 4 children) and dropped.
fn export_cog_direct(src: &Path, out: &Path, layer_name: &str, jpeg_quality: u8) -> Result<ExportSummary> {
    let cog = Cog::open(src)?;
    let out_parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(out_parent)?;

    let mut cur = cog.scan_max_level()?;
    let max_z = cur.z;
    let (mut minx, mut maxx, mut miny, mut maxy) = (u32::MAX, 0u32, u32::MAX, 0u32);
    for &(x, y) in cur.tiles.keys() {
        minx = minx.min(x);
        maxx = maxx.max(x);
        miny = miny.min(y);
        maxy = maxy.max(y);
    }
    let (west, north) = tile_lonlat(max_z, minx as f64, miny as f64);
    let (east, south) = tile_lonlat(max_z, maxx as f64 + 1.0, maxy as f64 + 1.0);

    let mut levels: Vec<Level> = Vec::new();
    loop {
        let (mut x0, mut x1, mut y0, mut y1) = (u32::MAX, 0u32, u32::MAX, 0u32);
        for &(x, y) in cur.tiles.keys() {
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
        if cur.z == 0 || (x0 == x1 && y0 == y1) {
            break;
        }
        let next = cog.build_parent_level(&cur, jpeg_quality, out_parent)?;
        // The alpha masks of the finished source level are no longer needed.
        for rec in cur.tiles.values_mut() {
            rec.alpha = Alpha::Opaque;
        }
        levels.push(cur);
        cur = next;
    }
    let min_z = cur.z;
    levels.push(cur);

    let mut order: Vec<(u64, usize, Loc)> = Vec::new();
    for (li, lvl) in levels.iter().enumerate() {
        for (&(x, y), rec) in &lvl.tiles {
            order.push((zxy_to_tile_id(lvl.z, x, y), li, rec.loc));
        }
    }
    order.sort_unstable_by_key(|t| t.0);

    let mut sink = PmtilesSink::new(out)?;
    for (id, li, loc) in &order {
        let blob = cog.blob(levels[*li].spool.as_ref().map(|s| s.as_file()), loc)?;
        sink.push(*id, &blob)?;
    }
    let mut sum = sink.finish(out, layer_name, 2, min_z, max_z, [west, south, east, north])?;
    sum.source = src.display().to_string();
    Ok(sum)
}

/// Export a built COG or combined `.vrt` raster into a standalone `.pmtiles` or `.mbtiles` archive.
///
/// For PMTiles output from a mosaic-built GoogleMapsCompatible `.tif` COG the direct, GDAL-free
/// path (`export_cog_direct`) is tried first; any mismatch or error falls back to the GDAL route.
pub fn export_raster(gdal: &Gdal, src: &Path, out: &Path, format: TileFormat, layer_name: &str, jpeg_quality: u8) -> Result<ExportSummary> {
    anyhow::ensure!(src.exists(), "source raster not found: {}", src.display());
    let is_tif = src.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    if format == TileFormat::Pmtiles && is_tif {
        match export_cog_direct(src, out, layer_name, jpeg_quality) {
            Ok(sum) => return Ok(sum),
            Err(e) => tracing::warn!(src = %src.display(), error = %format!("{e:#}"), "direct COG->PMTiles unavailable; falling back to GDAL export"),
        }
    }
    export_via_gdal(gdal, src, out, format, layer_name, jpeg_quality)
}

/// GDAL route: `gdal_translate -of MBTiles` + `gdaladdo`, then (for PMTiles) MBTiles conversion.
fn export_via_gdal(gdal: &Gdal, src: &Path, out: &Path, format: TileFormat, layer_name: &str, jpeg_quality: u8) -> Result<ExportSummary> {
    anyhow::ensure!(src.exists(), "source raster not found: {}", src.display());
    if let Some(p) = out.parent() {
        std::fs::create_dir_all(p)?;
    }
    let tmp_dir;
    let mbtiles_path = match format {
        TileFormat::Mbtiles => out.to_path_buf(),
        TileFormat::Pmtiles => {
            tmp_dir = tempfile::tempdir_in(out.parent().unwrap_or_else(|| Path::new(".")))?;
            tmp_dir.path().join("export.mbtiles")
        }
    };
    let _ = std::fs::remove_file(&mbtiles_path);
    let q_str = format!("QUALITY={jpeg_quality}");
    let args: Vec<std::ffi::OsString> = vec![
        "-q".into(),
        "-of".into(),
        "MBTiles".into(),
        "-co".into(),
        "TILE_FORMAT=JPEG".into(),
        "-co".into(),
        q_str.into(),
        "-co".into(),
        "BLOCKSIZE=256".into(),
        "-r".into(),
        "bilinear".into(),
        src.as_os_str().to_owned(),
        mbtiles_path.as_os_str().to_owned(),
    ];
    gdal.run("gdal_translate", &args).with_context(|| format!("exporting {} to MBTiles", src.display()))?;

    let info = gdal.info_json(&mbtiles_path)?;
    let w = info["size"][0].as_i64().unwrap_or(256);
    let h = info["size"][1].as_i64().unwrap_or(256);
    let mut ovr = Vec::new();
    let mut f = 2i64;
    while w.max(h) / (f / 2) > 256 {
        ovr.push(f.to_string());
        f *= 2;
    }
    if !ovr.is_empty() {
        let mut ovr_args: Vec<std::ffi::OsString> = vec!["-q".into(), "-r".into(), "average".into(), mbtiles_path.as_os_str().to_owned()];
        ovr_args.extend(ovr.into_iter().map(Into::into));
        gdal.run("gdaladdo", &ovr_args).with_context(|| format!("building overviews for {}", mbtiles_path.display()))?;
    }

    match format {
        TileFormat::Mbtiles => {
            let conn = rusqlite::Connection::open_with_flags(&mbtiles_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let (tiles, min_z, max_z): (u64, u8, u8) = conn.query_row(
                "SELECT count(*), coalesce(min(zoom_level), 0), coalesce(max(zoom_level), 0) FROM tiles",
                [],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u8, r.get::<_, i64>(2)? as u8)),
            )?;
            Ok(ExportSummary {
                source: src.display().to_string(),
                output: out.display().to_string(),
                format,
                min_zoom: min_z,
                max_zoom: max_z,
                tiles,
                unique_blobs: tiles,
                bytes: std::fs::metadata(out).map(|m| m.len()).unwrap_or(0),
            })
        }
        TileFormat::Pmtiles => {
            let mut sum = mbtiles_to_pmtiles(&mbtiles_path, out, layer_name)?;
            sum.source = src.display().to_string();
            Ok(sum)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hilbert_tile_id_matches_pmtiles_v3() {
        assert_eq!(zxy_to_tile_id(0, 0, 0), 0);
        assert_eq!(zxy_to_tile_id(1, 0, 0), 1);
        assert_eq!(zxy_to_tile_id(1, 0, 1), 2);
        assert_eq!(zxy_to_tile_id(1, 1, 1), 3);
        assert_eq!(zxy_to_tile_id(1, 1, 0), 4);
        assert_eq!(zxy_to_tile_id(2, 0, 0), 5);
        assert_eq!(zxy_to_tile_id(2, 1, 0), 6);
        assert_eq!(zxy_to_tile_id(2, 1, 1), 7);
        assert_eq!(zxy_to_tile_id(2, 0, 1), 8);
    }

    #[test]
    fn mbtiles_converts_to_valid_pmtiles_header_and_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let mb = dir.path().join("in.mbtiles");
        let pm = dir.path().join("out.pmtiles");
        {
            let conn = rusqlite::Connection::open(&mb).unwrap();
            conn.execute_batch(
                "CREATE TABLE metadata (name text, value text);
                 CREATE TABLE tiles (zoom_level integer, tile_column integer, tile_row integer, tile_data blob);
                 INSERT INTO metadata VALUES ('bounds', '-85.7,36.0,-85.3,36.4'), ('format', 'jpg');",
            )
            .unwrap();
            let same_blob = vec![0xFFu8, 0xD8, 0xFF, 0xD9];
            let unique_blob = vec![0xFFu8, 0xD8, 0x01, 0xD9];
            conn.execute("INSERT INTO tiles VALUES (1, 0, 0, ?1)", [&same_blob]).unwrap();
            conn.execute("INSERT INTO tiles VALUES (1, 0, 1, ?1)", [&same_blob]).unwrap();
            conn.execute("INSERT INTO tiles VALUES (1, 1, 1, ?1)", [&unique_blob]).unwrap();
        }
        let sum = mbtiles_to_pmtiles(&mb, &pm, "test_layer").unwrap();
        assert_eq!(sum.tiles, 3);
        assert_eq!(sum.unique_blobs, 2);
        assert_eq!((sum.min_zoom, sum.max_zoom), (1, 1));
        let raw = std::fs::read(&pm).unwrap();
        assert_eq!(&raw[0..8], b"PMTiles\x03");
        assert_eq!(raw[99], 2); // JPEG
        assert_eq!(raw[100], 1);
        assert_eq!(raw[101], 1);
    }

    // ---- direct COG -> PMTiles ----

    #[test]
    #[allow(clippy::chunks_exact_to_as_chunks)]
    fn downsample_is_alpha_aware() {
        let mut a0 = vec![0u8; TS_PX * 3];
        for px in a0.chunks_exact_mut(3) {
            px.copy_from_slice(&[100, 110, 120]);
        }
        let mut a1 = vec![0u8; TS_PX * 3]; // transparent px are black, even columns opaque 200
        let mut al1 = vec![0u8; TS_PX];
        for p in 0..TS_PX {
            if p % 2 == 0 {
                a1[p * 3..p * 3 + 3].copy_from_slice(&[200, 200, 200]);
                al1[p] = 1;
            }
        }
        let a2 = vec![50u8; TS_PX * 3];
        let al2 = vec![0u8; TS_PX];
        let kids = [
            Some(ChildTile { rgb: &a0, alpha: None }),
            Some(ChildTile { rgb: &a1, alpha: Some(&al1) }),
            Some(ChildTile { rgb: &a2, alpha: Some(&al2) }),
            None,
        ];
        let (rgb, alpha) = downsample_quad(&kids);
        let at = |x: usize, y: usize| (&rgb[(y * TS + x) * 3..(y * TS + x) * 3 + 3], alpha[y * TS + x]);
        assert_eq!(at(0, 0), (&[100u8, 110, 120][..], 1));
        assert_eq!(at(130, 3), (&[200u8, 200, 200][..], 1)); // black masked px do not darken
        assert_eq!(at(3, 200), (&[50u8, 50, 50][..], 0)); // no opaque px: child mean, alpha 0
        assert_eq!(at(200, 200), (&[0u8, 0, 0][..], 0)); // missing child
        let bits = pack_bits(&alpha);
        assert_eq!(unpack_bits(&bits), alpha);
    }

    fn gunzip(b: &[u8]) -> Vec<u8> {
        use std::io::Read;
        let mut v = Vec::new();
        flate2::read::GzDecoder::new(b).read_to_end(&mut v).unwrap();
        v
    }

    /// Decode a directory into (tile_id, offset, length, run_length).
    fn parse_dir(dir: &[u8]) -> Vec<(u64, u64, u64, u64)> {
        let mut pos = 0usize;
        let mut vi = || {
            let mut v = 0u64;
            let mut sh = 0;
            loop {
                let b = dir[pos];
                pos += 1;
                v |= ((b & 0x7F) as u64) << sh;
                if b < 0x80 {
                    return v;
                }
                sh += 7;
            }
        };
        let n = vi() as usize;
        let mut ids = Vec::new();
        let mut last = 0;
        for _ in 0..n {
            last += vi();
            ids.push(last);
        }
        let runs: Vec<u64> = (0..n).map(|_| vi()).collect();
        let lens: Vec<u64> = (0..n).map(|_| vi()).collect();
        let mut offs: Vec<u64> = Vec::new();
        for i in 0..n {
            let v = vi();
            offs.push(if v == 0 && i > 0 { offs[i - 1] + lens[i - 1] } else { v - 1 });
        }
        (0..n).map(|i| (ids[i], offs[i], lens[i], runs[i])).collect()
    }

    struct PmReader {
        raw: Vec<u8>,
    }

    impl PmReader {
        fn u64at(&self, p: usize) -> usize {
            u64::from_le_bytes(self.raw[p..p + 8].try_into().unwrap()) as usize
        }
        fn dir_at(&self, off: usize, len: usize) -> Vec<(u64, u64, u64, u64)> {
            parse_dir(&gunzip(&self.raw[off..off + len]))
        }
        fn root(&self) -> Vec<(u64, u64, u64, u64)> {
            self.dir_at(self.u64at(8), self.u64at(16))
        }
        /// Resolve a tile id by walking root -> leaf like a client.
        fn lookup(&self, id: u64) -> Option<Vec<u8>> {
            let mut dir = self.root();
            for _ in 0..3 {
                let idx = dir.partition_point(|e| e.0 <= id);
                if idx == 0 {
                    return None;
                }
                let (eid, off, len, run) = dir[idx - 1];
                if run == 0 {
                    dir = self.dir_at(self.u64at(40) + off as usize, len as usize);
                } else if id < eid + run {
                    let d = self.u64at(56) + off as usize;
                    return Some(self.raw[d..d + len as usize].to_vec());
                } else {
                    return None;
                }
            }
            None
        }
    }

    fn read_pm(path: &Path) -> (u8, u8, HashMap<u64, Vec<u8>>) {
        let r = PmReader { raw: std::fs::read(path).unwrap() };
        assert_eq!(r.u64at(40), r.u64at(24) + r.u64at(32), "leaf section follows metadata");
        let mut ents = Vec::new();
        for e in r.root() {
            if e.3 == 0 {
                ents.extend(r.dir_at(r.u64at(40) + e.1 as usize, e.2 as usize));
            } else {
                ents.push(e);
            }
        }
        let mut tiles = HashMap::new();
        for (id, off, len, run) in ents {
            let d = r.u64at(56) + off as usize;
            let blob = r.raw[d..d + len as usize].to_vec();
            for k in 0..run {
                tiles.insert(id + k, blob.clone());
            }
        }
        (r.raw[100], r.raw[101], tiles)
    }

    #[test]
    fn large_archives_use_leaf_directories() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("big.pmtiles");
        let mut sink = PmtilesSink::new(&out).unwrap();
        let n = 300_000u64;
        let mut rng = 0x9E3779B97F4A7C15u64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut ids = Vec::new();
        let mut blobs = Vec::new();
        let mut id = 0u64;
        for _ in 0..n {
            id += 2 + next() % 9; // irregular gaps defeat run-length merging
            let len = 8 + (next() % 40) as usize;
            let blob: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            sink.push(id, &blob).unwrap();
            ids.push(id);
            blobs.push(blob);
        }
        sink.finish(&out, "big", 2, 10, 16, [-10.0, 30.0, -9.0, 31.0]).unwrap();
        let r = PmReader { raw: std::fs::read(&out).unwrap() };
        let (root_len, leaf_len) = (r.u64at(16), r.u64at(48));
        eprintln!("300k tiles: root {root_len} B (budget {}), leaves {leaf_len} B, file {} B", ROOT_BUDGET, r.raw.len());
        assert!(127 + root_len <= 16384);
        assert!(leaf_len > 0);
        assert_eq!(r.raw[96], 1, "clustered");
        assert_eq!(r.raw[97], 2, "gzip internal compression");
        assert_eq!(r.u64at(56), 127 + root_len + r.u64at(32) + leaf_len);
        assert!(r.root().iter().all(|e| e.3 == 0), "root points only at leaves");
        for i in [0usize, 1, 4095, 4096, 77_777, 150_001, 299_999] {
            assert_eq!(r.lookup(ids[i]).unwrap(), blobs[i], "tile {i}");
            assert!(r.lookup(ids[i] + 1).is_none());
        }
        let (_, _, all) = read_pm(&out);
        assert_eq!(all.len() as u64, n);
    }

    #[test]
    fn small_archives_keep_single_root() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("s.pmtiles");
        let mut sink = PmtilesSink::new(&out).unwrap();
        for i in 0..50u64 {
            sink.push(i, format!("t{i}").as_bytes()).unwrap();
        }
        sink.finish(&out, "s", 2, 0, 3, [-1.0, -1.0, 1.0, 1.0]).unwrap();
        let r = PmReader { raw: std::fs::read(&out).unwrap() };
        assert_eq!(r.u64at(48), 0);
        assert_eq!(r.lookup(7).unwrap(), b"t7");
    }

    fn level_range(z: u8) -> std::ops::Range<u64> {
        let acc = |z: u32| ((1u64 << (2 * z)) - 1) / 3;
        acc(z as u32)..acc(z as u32 + 1)
    }

    #[test]
    fn direct_cog_to_pmtiles_matches_gdal_path() {
        let Ok(gdal) = Gdal::detect() else { return };
        let dir = tempfile::tempdir().unwrap();
        let cog = crate::cog::make_test_cog(&gdal, dir.path());

        let t = std::time::Instant::now();
        let direct = dir.path().join("direct.pmtiles");
        let sum = export_cog_direct(&cog, &direct, "t", 85).unwrap();
        let t_direct = t.elapsed();
        let t = std::time::Instant::now();
        let viag = dir.path().join("gdal.pmtiles");
        let sum_g = export_via_gdal(&gdal, &cog, &viag, TileFormat::Pmtiles, "t", 85).unwrap();
        let t_gdal = t.elapsed();
        eprintln!("COG->PMTiles timing: direct {t_direct:?} ({} tiles) vs gdal fallback {t_gdal:?} ({} tiles)", sum.tiles, sum_g.tiles);

        assert_eq!(sum.max_zoom, 16);
        let (min_z, max_z, tiles) = read_pm(&direct);
        assert_eq!((min_z, max_z), (sum.min_zoom, 16));
        assert_eq!(tiles.keys().filter(|id| level_range(min_z).contains(id)).count(), 1, "top level must be a single tile");
        assert!(tiles.values().all(|b| decode_jpeg_rgb(b).is_ok()), "every tile must decode as 256x256 JPEG");

        // Presence at max zoom == non-empty mask; at least one transparent tile omitted.
        let c = Cog::open(&cog).unwrap();
        assert_eq!(c.z, 16);
        let mut absent = 0;
        let mut opaque_idx = None;
        for i in 0..(c.across * c.down) as usize {
            let (tx, ty) = (c.col0 + i as u32 % c.across, c.row0 + i as u32 / c.across);
            let id = zxy_to_tile_id(16, tx, ty);
            let expect = match c.cog_mask_bits(i).unwrap() {
                None => false,
                Some(b) => !matches!(classify_bits(&b), AlphaClass::Transparent),
            };
            assert_eq!(tiles.contains_key(&id), expect, "tile {tx},{ty}");
            if !expect {
                absent += 1;
            } else if opaque_idx.is_none() && matches!(classify_bits(&c.cog_mask_bits(i).unwrap().unwrap()), AlphaClass::Opaque) {
                opaque_idx = Some((i, id));
            }
        }
        assert!(absent >= 1, "expected transparent corner tiles to be omitted");

        // Byte-copy at max zoom, and GDAL (libjpeg) decodes it to the same pixels as the COG tile.
        let (i, id) = opaque_idx.expect("an opaque tile");
        assert_eq!(tiles[&id], c.cog_jpeg(i).unwrap());
        let jpg = dir.path().join("tile.jpg");
        std::fs::write(&jpg, &tiles[&id]).unwrap();
        let a = dir.path().join("a.tif");
        let b = dir.path().join("b.tif");
        gdal.run("gdal_translate", &["-q".as_ref(), "-of".as_ref(), "GTiff".as_ref(), jpg.as_os_str(), a.as_os_str()]).unwrap();
        let (sx, sy) = ((i as u32 % c.across) * 256, (i as u32 / c.across) * 256);
        let win: Vec<std::ffi::OsString> = ["-q", "-of", "GTiff", "-b", "1", "-b", "2", "-b", "3", "-srcwin", &sx.to_string(), &sy.to_string(), "256", "256"]
            .iter()
            .map(Into::into)
            .chain([cog.as_os_str().to_owned(), b.as_os_str().to_owned()])
            .collect();
        gdal.run("gdal_translate", &win).unwrap();
        let mut maxd = 0i32;
        for band in 1..=3 {
            let (_, _, pa) = histopo_core::raster::read_band_u8(&a, band).unwrap();
            let (_, _, pb) = histopo_core::raster::read_band_u8(&b, band).unwrap();
            assert_eq!(pa.len(), pb.len());
            maxd = maxd.max(pa.iter().zip(&pb).map(|(x, y)| (*x as i32 - *y as i32).abs()).max().unwrap());
        }
        eprintln!("max-zoom tile pixel diff vs COG (GDAL decode of both): {maxd}");
        assert!(maxd <= 3, "remuxed tile differs from COG pixels by {maxd}");

        // Fallback path: same tile set at max zoom, close pixels one zoom down.
        let (_, gmax, gtiles) = read_pm(&viag);
        assert_eq!(gmax, 16);
        let set = |t: &HashMap<u64, Vec<u8>>, z: u8| -> std::collections::BTreeSet<u64> { t.keys().copied().filter(|k| level_range(z).contains(k)).collect() };
        let (d16, g16) = (set(&tiles, 16), set(&gtiles, 16));
        eprintln!("z16 tiles: direct {} gdal {} (only-direct {}, only-gdal {})", d16.len(), g16.len(), d16.difference(&g16).count(), g16.difference(&d16).count());
        assert_eq!(d16, g16);
        let common: Vec<u64> = set(&tiles, 15).intersection(&set(&gtiles, 15)).copied().collect();
        assert!(!common.is_empty());
        let mut worst = 0.0f64;
        for id in common {
            let (da, db) = (decode_jpeg_rgb(&tiles[&id]).unwrap(), decode_jpeg_rgb(&gtiles[&id]).unwrap());
            let mad = da.iter().zip(&db).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / da.len() as f64;
            eprintln!("z15 tile {id}: mean abs diff {mad:.2}");
            worst = worst.max(mad);
        }
        assert!(worst < 6.0, "z15 tiles differ by {worst}");

        // Dispatcher uses the direct path and gives the same archive summary.
        let via = dir.path().join("via_export.pmtiles");
        let s3 = export_raster(&gdal, &cog, &via, TileFormat::Pmtiles, "t", 85).unwrap();
        assert_eq!((s3.tiles, s3.unique_blobs, s3.min_zoom, s3.max_zoom), (sum.tiles, sum.unique_blobs, sum.min_zoom, sum.max_zoom));
    }
}

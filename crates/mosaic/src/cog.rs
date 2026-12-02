//! Minimal reader for mosaic-built GoogleMapsCompatible JPEG COGs (256 px YCbCr JPEG tiles +
//! 1-bit Deflate mask): a hand-rolled IFD parser, tile/mask decoding and windowed RGBA reads,
//! all without GDAL.

use anyhow::{Context, Result};
use rayon::prelude::*;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

/// Minimal TIFF IFD reader (classic + BigTIFF, both byte orders) for the tags needed to remux a
/// GoogleMapsCompatible JPEG COG.
#[allow(clippy::chunks_exact_to_as_chunks)]
pub(crate) mod tiffmini {
    use anyhow::{bail, Context, Result};
    use std::io::{Read, Seek, SeekFrom};

    #[derive(Debug, Default, Clone)]
    pub struct Ifd {
        pub subfile_type: u32,
        pub width: u32,
        pub height: u32,
        pub bits: u16,
        pub compression: u16,
        pub photometric: u16,
        pub samples: u16,
        pub predictor: u16,
        pub tile_w: u32,
        pub tile_h: u32,
        pub offsets: Vec<u64>,
        pub counts: Vec<u64>,
        pub jpeg_tables: Option<Vec<u8>>,
        pub scale: Option<[f64; 3]>,
        pub tiepoint: Option<[f64; 6]>,
    }

    #[derive(Clone, Copy)]
    struct Endian {
        le: bool,
    }

    impl Endian {
        fn u16(self, b: &[u8]) -> u16 {
            let a = [b[0], b[1]];
            if self.le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }
        }
        fn u32(self, b: &[u8]) -> u32 {
            let a = [b[0], b[1], b[2], b[3]];
            if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
        }
        fn u64(self, b: &[u8]) -> u64 {
            let mut a = [0u8; 8];
            a.copy_from_slice(&b[..8]);
            if self.le { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) }
        }
        fn f64(self, b: &[u8]) -> f64 {
            f64::from_bits(self.u64(b))
        }
    }

    struct Entry {
        tag: u16,
        typ: u16,
        count: u64,
        val: [u8; 8],
    }

    fn type_size(t: u16) -> Option<u64> {
        Some(match t {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 => 4,
            5 | 10 | 12 | 16 | 17 | 18 => 8,
            _ => return None,
        })
    }

    fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            let k = r.read(&mut buf[n..])?;
            if k == 0 {
                break;
            }
            n += k;
        }
        Ok(n)
    }

    /// Parse up to `max` IFDs of the chain.
    pub fn parse_ifds<R: Read + Seek>(r: &mut R, max: usize) -> Result<Vec<Ifd>> {
        r.seek(SeekFrom::Start(0))?;
        let mut h = [0u8; 16];
        let n = read_full(r, &mut h)?;
        if n < 8 {
            bail!("file too short for a TIFF header");
        }
        let en = match &h[0..2] {
            b"II" => Endian { le: true },
            b"MM" => Endian { le: false },
            _ => bail!("not a TIFF (bad byte-order mark)"),
        };
        let (big, mut next) = match en.u16(&h[2..4]) {
            42 => (false, en.u32(&h[4..8]) as u64),
            43 => {
                anyhow::ensure!(n >= 16 && en.u16(&h[4..6]) == 8, "malformed BigTIFF header");
                (true, en.u64(&h[8..16]))
            }
            m => bail!("unsupported TIFF magic {m}"),
        };
        let mut out = Vec::new();
        while next != 0 && out.len() < max {
            r.seek(SeekFrom::Start(next))?;
            let (count, esz, noff) = if big {
                let mut b = [0u8; 8];
                r.read_exact(&mut b)?;
                (en.u64(&b), 20usize, 8usize)
            } else {
                let mut b = [0u8; 2];
                r.read_exact(&mut b)?;
                (en.u16(&b) as u64, 12usize, 4usize)
            };
            anyhow::ensure!(count < 65536, "implausible IFD entry count {count}");
            let mut buf = vec![0u8; count as usize * esz + noff];
            r.read_exact(&mut buf).context("truncated IFD")?;
            let mut entries = Vec::with_capacity(count as usize);
            for i in 0..count as usize {
                let e = &buf[i * esz..(i + 1) * esz];
                let tag = en.u16(&e[0..2]);
                let typ = en.u16(&e[2..4]);
                let (cnt, vstart) = if big { (en.u64(&e[4..12]), 12) } else { (en.u32(&e[4..8]) as u64, 8) };
                let mut val = [0u8; 8];
                let vl = if big { 8 } else { 4 };
                val[..vl].copy_from_slice(&e[vstart..vstart + vl]);
                entries.push(Entry { tag, typ, count: cnt, val });
            }
            let nb = &buf[count as usize * esz..];
            let following = if big { en.u64(nb) } else { en.u32(nb) as u64 };

            let inline = if big { 8u64 } else { 4u64 };
            let raw = |r: &mut R, e: &Entry| -> Result<Vec<u8>> {
                let sz = type_size(e.typ).with_context(|| format!("tag {} has unknown type {}", e.tag, e.typ))?;
                let total = sz.checked_mul(e.count).filter(|t| *t < (1 << 32)).context("implausible tag size")?;
                if total <= inline {
                    Ok(e.val[..total as usize].to_vec())
                } else {
                    let off = if big { en.u64(&e.val) } else { en.u32(&e.val) as u64 };
                    r.seek(SeekFrom::Start(off))?;
                    let mut v = vec![0u8; total as usize];
                    r.read_exact(&mut v).with_context(|| format!("reading tag {}", e.tag))?;
                    Ok(v)
                }
            };
            let ints = |r: &mut R, e: &Entry| -> Result<Vec<u64>> {
                let b = raw(r, e)?;
                Ok(match e.typ {
                    1 | 7 => b.iter().map(|&x| x as u64).collect(),
                    3 => b.chunks_exact(2).map(|c| en.u16(c) as u64).collect(),
                    4 => b.chunks_exact(4).map(|c| en.u32(c) as u64).collect(),
                    16 | 18 => b.chunks_exact(8).map(|c| en.u64(c)).collect(),
                    t => bail!("tag {} has non-integer type {t}", e.tag),
                })
            };
            let doubles = |r: &mut R, e: &Entry| -> Result<Vec<f64>> {
                anyhow::ensure!(e.typ == 12, "tag {} is not DOUBLE", e.tag);
                Ok(raw(r, e)?.chunks_exact(8).map(|c| en.f64(c)).collect())
            };

            let mut ifd = Ifd { predictor: 1, bits: 8, samples: 1, ..Default::default() };
            for e in &entries {
                let first = |v: Vec<u64>| v.first().copied().unwrap_or(0);
                match e.tag {
                    254 => ifd.subfile_type = first(ints(r, e)?) as u32,
                    256 => ifd.width = first(ints(r, e)?) as u32,
                    257 => ifd.height = first(ints(r, e)?) as u32,
                    258 => ifd.bits = first(ints(r, e)?) as u16,
                    259 => ifd.compression = first(ints(r, e)?) as u16,
                    262 => ifd.photometric = first(ints(r, e)?) as u16,
                    277 => ifd.samples = first(ints(r, e)?) as u16,
                    317 => ifd.predictor = first(ints(r, e)?) as u16,
                    322 => ifd.tile_w = first(ints(r, e)?) as u32,
                    323 => ifd.tile_h = first(ints(r, e)?) as u32,
                    324 => ifd.offsets = ints(r, e)?,
                    325 => ifd.counts = ints(r, e)?,
                    347 => ifd.jpeg_tables = Some(raw(r, e)?),
                    33550 => {
                        let v = doubles(r, e)?;
                        if v.len() >= 3 {
                            ifd.scale = Some([v[0], v[1], v[2]]);
                        }
                    }
                    33922 => {
                        let v = doubles(r, e)?;
                        if v.len() >= 6 {
                            ifd.tiepoint = Some([v[0], v[1], v[2], v[3], v[4], v[5]]);
                        }
                    }
                    _ => {}
                }
            }
            out.push(ifd);
            next = following;
        }
        Ok(out)
    }

    /// Rebuild a standalone JPEG from JPEG-in-TIFF `JPEGTables` + an abbreviated tile stream:
    /// tables minus trailing EOI, tile minus leading SOI. Without tables the tile is complete.
    pub fn splice_jpeg(tables: Option<&[u8]>, tile: &[u8]) -> Vec<u8> {
        match tables {
            None => tile.to_vec(),
            Some(t) => {
                let t = if t.ends_with(&[0xFF, 0xD9]) { &t[..t.len() - 2] } else { t };
                let tile = if tile.starts_with(&[0xFF, 0xD8]) { &tile[2..] } else { tile };
                let mut v = Vec::with_capacity(t.len() + tile.len());
                v.extend_from_slice(t);
                v.extend_from_slice(tile);
                v
            }
        }
    }
}

pub(crate) const TS: usize = 256;
pub(crate) const TS_PX: usize = TS * TS;
pub(crate) const MASK_BYTES: usize = TS * TS / 8;
pub(crate) const WEB_HALF: f64 = 20037508.342789244;

pub(crate) enum AlphaClass {
    Transparent,
    Opaque,
    Partial,
}

pub(crate) fn classify_bits(bits: &[u8]) -> AlphaClass {
    if bits.iter().all(|&b| b == 0) {
        AlphaClass::Transparent
    } else if bits.iter().all(|&b| b == 0xFF) {
        AlphaClass::Opaque
    } else {
        AlphaClass::Partial
    }
}

pub(crate) fn unpack_bits(bits: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; TS_PX];
    for y in 0..TS {
        for x in 0..TS {
            out[y * TS + x] = (bits[y * (TS / 8) + x / 8] >> (7 - (x % 8))) & 1;
        }
    }
    out
}

pub(crate) fn pack_bits(alpha: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; MASK_BYTES];
    for y in 0..TS {
        for x in 0..TS {
            if alpha[y * TS + x] != 0 {
                out[y * (TS / 8) + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    out
}

pub(crate) fn decode_jpeg_rgb(bytes: &[u8]) -> Result<Vec<u8>> {
    // jpeg-decoder implements libjpeg's "fancy" h2v2 chroma upsampling: max diff 3 / mean 0.04-0.08
    // vs GDAL (libjpeg-turbo) on the parity corpus, versus max 4 / mean 0.24-0.37 for zune-jpeg.
    let mut d = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
    let px = d.decode().map_err(|e| anyhow::anyhow!("JPEG decode: {e}"))?;
    anyhow::ensure!(px.len() == TS_PX * 3, "unexpected JPEG tile size ({} bytes decoded)", px.len());
    Ok(px)
}

pub(crate) struct Cog {
    pub(crate) file: File,
    pub(crate) img: tiffmini::Ifd,
    pub(crate) mask: tiffmini::Ifd,
    pub(crate) z: u8,
    pub(crate) col0: u32,
    pub(crate) row0: u32,
    pub(crate) across: u32,
    pub(crate) down: u32,
}

impl Cog {
    /// Open and validate a GoogleMapsCompatible JPEG COG written by the mosaic stage.
    pub(crate) fn open(path: &Path) -> Result<Cog> {
        let mut file = File::open(path)?;
        let ifds = tiffmini::parse_ifds(&mut file, 2)?;
        anyhow::ensure!(ifds.len() >= 2, "COG has no full-res mask IFD");
        let (img, mask) = (ifds[0].clone(), ifds[1].clone());
        anyhow::ensure!(img.compression == 7 && img.photometric == 6 && img.samples == 3 && img.bits == 8, "full-res IFD is not 8-bit YCbCr JPEG");
        anyhow::ensure!(img.tile_w == TS as u32 && img.tile_h == TS as u32, "tile size is not 256x256");
        anyhow::ensure!(img.width % TS as u32 == 0 && img.height % TS as u32 == 0, "raster is not a whole number of tiles");
        anyhow::ensure!(mask.subfile_type & 4 != 0 && mask.bits == 1, "second IFD is not a 1-bit transparency mask");
        anyhow::ensure!(matches!(mask.compression, 8 | 32946) && mask.predictor == 1, "mask is not plain Deflate");
        anyhow::ensure!((mask.width, mask.height, mask.tile_w, mask.tile_h) == (img.width, img.height, img.tile_w, img.tile_h), "mask geometry differs");
        let across = img.width / TS as u32;
        let down = img.height / TS as u32;
        let n = across as usize * down as usize;
        anyhow::ensure!(img.offsets.len() == n && img.counts.len() == n && mask.offsets.len() == n && mask.counts.len() == n, "tile arrays do not match raster size");
        let sc = img.scale.context("no ModelPixelScale")?;
        let tp = img.tiepoint.context("no ModelTiepoint")?;
        let res0 = 2.0 * WEB_HALF / TS as f64;
        let zf = (res0 / sc[0]).log2();
        let z = zf.round();
        anyhow::ensure!((0.0..=24.0).contains(&z), "pixel size {} is not a Web Mercator zoom", sc[0]);
        let zres = res0 / (1u64 << z as u32) as f64;
        anyhow::ensure!(((zres - sc[0]) / zres).abs() < 1e-6 && ((zres - sc[1]) / zres).abs() < 1e-6, "pixel size {} does not match an integer zoom", sc[0]);
        let cx = (tp[3] + WEB_HALF) / (TS as f64 * zres);
        let cy = (WEB_HALF - tp[4]) / (TS as f64 * zres);
        anyhow::ensure!((cx - cx.round()).abs() < 1e-3 && (cy - cy.round()).abs() < 1e-3, "origin is not aligned to the XYZ tile grid");
        let (col0, row0) = (cx.round(), cy.round());
        anyhow::ensure!(col0 >= 0.0 && row0 >= 0.0, "origin outside the Web Mercator square");
        let span = (1u64 << z as u32) as f64;
        anyhow::ensure!(col0 + across as f64 <= span && row0 + down as f64 <= span, "raster exceeds the zoom grid");
        Ok(Cog { file, img, mask, z: z as u8, col0: col0 as u32, row0: row0 as u32, across, down })
    }

    pub(crate) fn read_range(&self, off: u64, len: u64) -> Result<Vec<u8>> {
        let mut v = vec![0u8; len as usize];
        self.file.read_exact_at(&mut v, off)?;
        Ok(v)
    }

    pub(crate) fn cog_jpeg(&self, i: usize) -> Result<Vec<u8>> {
        let raw = self.read_range(self.img.offsets[i], self.img.counts[i])?;
        Ok(tiffmini::splice_jpeg(self.img.jpeg_tables.as_deref(), &raw))
    }

    /// Packed alpha bits of full-res tile `i` (None = no mask data = fully transparent).
    pub(crate) fn cog_mask_bits(&self, i: usize) -> Result<Option<Vec<u8>>> {
        use std::io::Read;
        if self.mask.counts[i] == 0 {
            return Ok(None);
        }
        let raw = self.read_range(self.mask.offsets[i], self.mask.counts[i])?;
        let mut bits = Vec::with_capacity(MASK_BYTES);
        flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut bits).context("inflating mask tile")?;
        anyhow::ensure!(bits.len() >= MASK_BYTES, "short mask tile ({} bytes)", bits.len());
        bits.truncate(MASK_BYTES);
        Ok(Some(bits))
    }
}

/// Size and EPSG:3857 extent `[minx, miny, maxx, maxy]` of a mosaic COG, from its IFDs only.
pub fn cog_extent(cog: &Path) -> Result<(usize, usize, [f64; 4])> {
    let c = Cog::open(cog)?;
    let (w, h) = (c.img.width as usize, c.img.height as usize);
    let (sc, tp) = (c.img.scale.context("no ModelPixelScale")?, c.img.tiepoint.context("no ModelTiepoint")?);
    Ok((w, h, [tp[3], tp[4] - h as f64 * sc[1], tp[3] + w as f64 * sc[0], tp[4]]))
}

/// Read an arbitrary full-resolution pixel window of a mosaic COG as band-sequential RGBA
/// (`[R plane | G plane | B plane | A plane]`, each `w*h`; alpha 255/0 from the 1-bit mask).
///
/// Only the tiles the window touches are decoded. Pixels outside the raster, in empty tiles, or
/// in tiles without mask data are RGB 0 / alpha 0. `x0`/`y0` may be negative.
pub fn read_rgba_window(cog: &Path, x0: i64, y0: i64, w: usize, h: usize) -> Result<Vec<u8>> {
    Cog::open(cog)?.read_window(x0, y0, w, h)
}

impl Cog {
    /// `read_rgba_window` on an already opened COG (callers that read many windows of one file).
    pub(crate) fn read_window(&self, x0: i64, y0: i64, w: usize, h: usize) -> Result<Vec<u8>> {
        read_window_of(self, x0, y0, w, h)
    }
}

fn read_window_of(c: &Cog, x0: i64, y0: i64, w: usize, h: usize) -> Result<Vec<u8>> {
    let n = w * h;
    let mut out = vec![0u8; 4 * n];
    if w == 0 || h == 0 {
        return Ok(out);
    }
    let ts = TS as i64;
    let (x1, y1) = (x0 + w as i64, y0 + h as i64);
    let tx0 = (x0.div_euclid(ts)).max(0);
    let ty0 = (y0.div_euclid(ts)).max(0);
    let tx1 = ((x1 - 1).div_euclid(ts)).min(c.across as i64 - 1);
    let ty1 = ((y1 - 1).div_euclid(ts)).min(c.down as i64 - 1);
    if tx0 > tx1 || ty0 > ty1 {
        return Ok(out);
    }
    let coords: Vec<(i64, i64)> = (ty0..=ty1).flat_map(|ty| (tx0..=tx1).map(move |tx| (tx, ty))).collect();
    let decoded: Vec<Option<(Vec<u8>, Vec<u8>)>> = coords
        .par_iter()
        .map(|&(tx, ty)| -> Result<Option<(Vec<u8>, Vec<u8>)>> {
            let i = ty as usize * c.across as usize + tx as usize;
            if c.img.counts[i] == 0 {
                return Ok(None);
            }
            let Some(bits) = c.cog_mask_bits(i)? else { return Ok(None) };
            if matches!(classify_bits(&bits), AlphaClass::Transparent) {
                return Ok(None);
            }
            Ok(Some((decode_jpeg_rgb(&c.cog_jpeg(i)?)?, unpack_bits(&bits))))
        })
        .collect::<Result<_>>()?;
    for (&(tx, ty), tile) in coords.iter().zip(&decoded) {
        let Some((rgb, alpha)) = tile else { continue };
        let (tpx, tpy) = (tx * ts, ty * ts);
        let (ax, bx) = (x0.max(tpx), x1.min(tpx + ts));
        let (ay, by) = (y0.max(tpy), y1.min(tpy + ts));
        for y in ay..by {
            for x in ax..bx {
                let src = ((y - tpy) * ts + (x - tpx)) as usize;
                let dst = ((y - y0) as usize) * w + (x - x0) as usize;
                if alpha[src] != 0 {
                    out[dst] = rgb[src * 3];
                    out[n + dst] = rgb[src * 3 + 1];
                    out[2 * n + dst] = rgb[src * 3 + 2];
                    out[3 * n + dst] = 255;
                } else {
                    out[dst] = rgb[src * 3];
                    out[n + dst] = rgb[src * 3 + 1];
                    out[2 * n + dst] = rgb[src * 3 + 2];
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) fn make_test_cog(gdal: &histopo_core::Gdal, dir: &Path) -> std::path::PathBuf {
    let src = dir.join("src.tif");
    let (w, h) = (1200usize, 900usize);
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            rgba[i] = (x * 255 / w) as u8;
            rgba[i + 1] = (y * 255 / h) as u8;
            rgba[i + 2] = 50 + 100 * (((x / 16) + (y / 16)) % 2) as u8;
            let (dx, dy) = ((x as f64 - 600.0) / 420.0, (y as f64 - 450.0) / 320.0);
            rgba[i + 3] = if dx * dx + dy * dy <= 1.0 { 255 } else { 0 };
        }
    }
    let (x0, y0, res) = (-9_530_000.0, 4_330_000.0, 2.39);
    histopo_core::raster::write_rgba_geotiff(&src, w, h, &rgba, [x0, y0 - h as f64 * res, x0 + w as f64 * res, y0]).unwrap();
    let cog = dir.join("cog.tif");
    let args: Vec<std::ffi::OsString> = [
        "-q", "-of", "COG", "-co", "TILING_SCHEME=GoogleMapsCompatible", "-co", "ZOOM_LEVEL=16", "-co", "COMPRESS=JPEG", "-co", "QUALITY=85", "-co",
        "RESAMPLING=NEAREST", "-co", "OVERVIEW_RESAMPLING=AVERAGE", "-co", "NUM_THREADS=ALL_CPUS", "-co", "BIGTIFF=IF_SAFER",
    ]
    .iter()
    .map(Into::into)
    .chain([src.as_os_str().to_owned(), cog.as_os_str().to_owned()])
    .collect();
    gdal.run("gdal_translate", &args).unwrap();
    cog
}

#[cfg(test)]
mod tests {
    use super::*;
    use histopo_core::Gdal;

    fn le16(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_le_bytes());
    }
    fn le32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    #[test]
    fn ifd_parser_reads_hand_built_classic_tiff() {
        let mut b = Vec::new();
        b.extend_from_slice(b"II");
        le16(&mut b, 42);
        le32(&mut b, 8);
        le16(&mut b, 7);
        let entry = |b: &mut Vec<u8>, tag: u16, typ: u16, cnt: u32, val: [u8; 4]| {
            le16(b, tag);
            le16(b, typ);
            le32(b, cnt);
            b.extend_from_slice(&val);
        };
        entry(&mut b, 256, 4, 1, 512u32.to_le_bytes());
        entry(&mut b, 257, 3, 1, [0x00, 0x01, 0, 0]);
        entry(&mut b, 322, 4, 1, 256u32.to_le_bytes());
        entry(&mut b, 323, 4, 1, 256u32.to_le_bytes());
        entry(&mut b, 324, 4, 2, 98u32.to_le_bytes());
        entry(&mut b, 325, 4, 2, 106u32.to_le_bytes());
        entry(&mut b, 347, 7, 4, [0xFF, 0xD8, 0xFF, 0xD9]);
        le32(&mut b, 0);
        assert_eq!(b.len(), 98);
        for v in [1000u32, 2000, 10, 20] {
            le32(&mut b, v);
        }
        let ifds = tiffmini::parse_ifds(&mut std::io::Cursor::new(b), 4).unwrap();
        assert_eq!(ifds.len(), 1);
        let i = &ifds[0];
        assert_eq!((i.width, i.height, i.tile_w, i.tile_h), (512, 256, 256, 256));
        assert_eq!(i.offsets, vec![1000, 2000]);
        assert_eq!(i.counts, vec![10, 20]);
        assert_eq!(i.jpeg_tables.as_deref(), Some(&[0xFF, 0xD8, 0xFF, 0xD9][..]));
        assert!(tiffmini::parse_ifds(&mut std::io::Cursor::new(b"nope".to_vec()), 1).is_err());
    }

    #[test]
    fn jpeg_table_splicing_drops_inner_markers() {
        let tables = [0xFF, 0xD8, 0xFF, 0xDB, 1, 2, 0xFF, 0xD9];
        let tile = [0xFF, 0xD8, 0xFF, 0xC0, 9, 9, 0xFF, 0xD9];
        assert_eq!(tiffmini::splice_jpeg(Some(&tables), &tile), vec![0xFF, 0xD8, 0xFF, 0xDB, 1, 2, 0xFF, 0xC0, 9, 9, 0xFF, 0xD9]);
        assert_eq!(tiffmini::splice_jpeg(None, &tile), tile.to_vec());
    }

    #[test]
    fn read_rgba_window_matches_gdal_srcwin() {
        let Ok(gdal) = Gdal::detect() else { return };
        let dir = tempfile::tempdir().unwrap();
        let cog = make_test_cog(&gdal, dir.path());
        let c = Cog::open(&cog).unwrap();
        let (cw, ch) = (c.across as i64 * 256, c.down as i64 * 256);
        // Windows straddling tile boundaries, plus one covering a transparent corner.
        for (x0, y0, w, h) in [(200i64, 130i64, 300usize, 260usize), (0, 0, 256, 256), (cw - 300, ch - 280, 300, 280), (255, 255, 2, 2)] {
            let got = read_rgba_window(&cog, x0, y0, w, h).unwrap();
            assert_eq!(got.len(), 4 * w * h);
            let tif = dir.path().join("win.tif");
            let win: Vec<std::ffi::OsString> = ["-q", "-of", "GTiff", "-b", "1", "-b", "2", "-b", "3", "-b", "mask", "-srcwin", &x0.to_string(), &y0.to_string(), &w.to_string(), &h.to_string()]
                .iter()
                .map(Into::into)
                .chain([cog.as_os_str().to_owned(), tif.as_os_str().to_owned()])
                .collect();
            gdal.run("gdal_translate", &win).unwrap();
            let n = w * h;
            let mut maxd = 0i32;
            let (_, _, ga) = histopo_core::raster::read_band_u8(&tif, 4).unwrap();
            assert_eq!(&got[3 * n..], &ga[..], "alpha must match exactly for window {x0},{y0}");
            for band in 1..=3 {
                let (_, _, g) = histopo_core::raster::read_band_u8(&tif, band).unwrap();
                for i in 0..n {
                    if ga[i] != 0 {
                        maxd = maxd.max((got[(band - 1) * n + i] as i32 - g[i] as i32).abs());
                    }
                }
            }
            eprintln!("window ({x0},{y0},{w},{h}): max RGB diff vs GDAL = {maxd}");
            assert!(maxd <= 6, "decode tolerance exceeded: {maxd}");
        }
        // Outside the raster / negative origin: zeros, with the in-raster part still decoded.
        let got = read_rgba_window(&cog, -40, -30, 100, 100).unwrap();
        let inner = read_rgba_window(&cog, 0, 0, 60, 70).unwrap();
        let n = 100 * 100;
        for y in 0..100usize {
            for x in 0..100usize {
                let inside = x >= 40 && y >= 30;
                for p in 0..4 {
                    let v = got[p * n + y * 100 + x];
                    if inside {
                        assert_eq!(v, inner[p * 60 * 70 + (y - 30) * 60 + (x - 40)]);
                    } else {
                        assert_eq!(v, 0);
                    }
                }
            }
        }
        assert!(read_rgba_window(&cog, cw + 10, 0, 8, 8).unwrap().iter().all(|&v| v == 0));
    }

    /// High-contrast "map ink" source: thin black lines + thin coloured contours on white.
    fn make_ink_cog(gdal: &Gdal, dir: &Path) -> std::path::PathBuf {
        let src = dir.join("ink.tif");
        let (w, h) = (1200usize, 900usize);
        let mut rgba = vec![255u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let mut c = [255u8, 255, 255];
                if (y + x / 3) % 29 < 2 {
                    c = [150, 80, 30];
                }
                if (x % 41) < 1 || (y % 53) < 1 || (x + y) % 67 < 1 {
                    c = [0, 0, 0];
                }
                if ((x / 5) * 7 + (y / 5) * 3) % 11 == 0 {
                    c = [0, 90, 220];
                }
                rgba[i..i + 3].copy_from_slice(&c);
                rgba[i + 3] = if (x / 37 + y / 23) % 7 == 0 || (x % 211 < 6 && y > 300) { 0 } else { 255 };
            }
        }
        let (x0, y0, res) = (-9_530_000.0, 4_330_000.0, 2.39);
        histopo_core::raster::write_rgba_geotiff(&src, w, h, &rgba, [x0, y0 - h as f64 * res, x0 + w as f64 * res, y0]).unwrap();
        let cog = dir.join("ink_cog.tif");
        let args: Vec<std::ffi::OsString> = [
            "-q", "-of", "COG", "-co", "TILING_SCHEME=GoogleMapsCompatible", "-co", "ZOOM_LEVEL=16", "-co", "COMPRESS=JPEG", "-co", "QUALITY=85", "-co", "RESAMPLING=NEAREST",
        ]
        .iter()
        .map(Into::into)
        .chain([src.as_os_str().to_owned(), cog.as_os_str().to_owned()])
        .collect();
        gdal.run("gdal_translate", &args).unwrap();
        cog
    }

    fn decode_stats(gdal: &Gdal, cog: &Path, dir: &Path, name: &str, dec: &dyn Fn(&[u8]) -> Result<Vec<u8>>) -> (i32, f64, usize, usize, f64) {
        let c = Cog::open(cog).unwrap();
        let tif = dir.join("ref.tif");
        let args: Vec<std::ffi::OsString> = ["-q", "-of", "GTiff", "-b", "1", "-b", "2", "-b", "3"].iter().map(Into::into).chain([cog.as_os_str().to_owned(), tif.as_os_str().to_owned()]).collect();
        gdal.run("gdal_translate", &args).unwrap();
        let planes: Vec<Vec<u8>> = (1..=3).map(|b| histopo_core::raster::read_band_u8(&tif, b).unwrap().2).collect();
        let fw = c.across as usize * TS;
        let (mut mx, mut sum, mut over, mut cnt) = (0i32, 0f64, 0usize, 0usize);
        let t0 = std::time::Instant::now();
        let mut ntiles = 0;
        for ty in 0..c.down as usize {
            for tx in 0..c.across as usize {
                let i = ty * c.across as usize + tx;
                let Some(bits) = c.cog_mask_bits(i).unwrap() else { continue };
                if matches!(classify_bits(&bits), AlphaClass::Transparent) {
                    continue;
                }
                let alpha = unpack_bits(&bits);
                let jpg = c.cog_jpeg(i).unwrap();
                let rgb = dec(&jpg).unwrap();
                ntiles += 1;
                for y in 0..TS {
                    for x in 0..TS {
                        if alpha[y * TS + x] != 0 {
                            for k in 0..3 {
                                let g = planes[k][(ty * TS + y) * fw + tx * TS + x] as i32;
                                let d = (rgb[(y * TS + x) * 3 + k] as i32 - g).abs();
                                mx = mx.max(d);
                                sum += d as f64;
                                over += (d > 4) as usize;
                                cnt += 1;
                            }
                        }
                    }
                }
            }
        }
        let secs = t0.elapsed().as_secs_f64();
        eprintln!("{name}: max {mx} mean {:.4} >4: {over} of {cnt} ({ntiles} tiles, {:.0} tiles/s incl. compare)", sum / cnt as f64, ntiles as f64 / secs);
        (mx, sum / cnt as f64, over, cnt, secs)
    }

    fn zune_decode(bytes: &[u8]) -> Result<Vec<u8>> {
        use zune_jpeg::zune_core::bytestream::ZCursor;
        let px = zune_jpeg::JpegDecoder::new(ZCursor::new(bytes)).decode().map_err(|e| anyhow::anyhow!("{e:?}"))?;
        anyhow::ensure!(px.len() == TS_PX * 3);
        Ok(px)
    }


    #[test]
    fn decoder_parity_report() {
        let Ok(gdal) = Gdal::detect() else { return };
        let dir = tempfile::tempdir().unwrap();
        let smooth = make_test_cog(&gdal, dir.path());
        let ink = make_ink_cog(&gdal, dir.path());
        for (label, cog) in [("smooth", &smooth), ("ink", &ink)] {
            decode_stats(&gdal, cog, dir.path(), &format!("{label} zune"), &zune_decode);
            decode_stats(&gdal, cog, dir.path(), &format!("{label} decode_jpeg_rgb"), &decode_jpeg_rgb);
            let (mx, mean, ..) = decode_stats(&gdal, cog, dir.path(), &format!("{label} (assert)"), &decode_jpeg_rgb);
            assert!(mx <= 3 && mean < 0.1, "{label}: max {mx} mean {mean}");
        }
        // decode-only throughput (single thread)
        let c = Cog::open(&ink).unwrap();
        let jpgs: Vec<Vec<u8>> = (0..c.across as usize * c.down as usize).filter(|&i| c.img.counts[i] > 0).map(|i| c.cog_jpeg(i).unwrap()).collect();
        let reps = 20;
        for (name, f) in [("zune", &zune_decode as &dyn Fn(&[u8]) -> Result<Vec<u8>>), ("decode_jpeg_rgb", &decode_jpeg_rgb)] {
            let t0 = std::time::Instant::now();
            for _ in 0..reps {
                for j in &jpgs {
                    std::hint::black_box(f(j).unwrap());
                }
            }
            eprintln!("decode-only {name}: {:.0} tiles/s (single thread)", (reps * jpgs.len()) as f64 / t0.elapsed().as_secs_f64());
        }
    }
}

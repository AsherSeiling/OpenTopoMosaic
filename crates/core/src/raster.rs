//! Fast in-process GeoTIFF decoding via `tiff` (supporting ZSTD + Predictor=2, LZW, Deflate,
//! striped and tiled layouts) so QA, grid removal, and distortion avoid spawning `gdal_translate`
//! and writing large uncompressed ENVI scratch files to disk.

use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use tiff::decoder::{Decoder, DecodingResult};
use tiff::tags::Tag;
use tiff::ColorType;

fn samples_and_ycbcr(ct: ColorType) -> Result<(usize, bool)> {
    match ct {
        ColorType::Gray(8) => Ok((1, false)),
        ColorType::RGB(8) => Ok((3, false)),
        ColorType::RGBA(8) => Ok((4, false)),
        ColorType::YCbCr(8) => Ok((3, true)),
        other => bail!("unsupported TIFF color type for direct decode: {other:?}"),
    }
}

#[inline]
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let yf = y as i32;
    let cbf = cb as i32 - 128;
    let crf = cr as i32 - 128;
    [
        (yf + ((91881 * crf + 32768) >> 16)).clamp(0, 255) as u8,
        (yf - ((22554 * cbf + 46802 * crf + 32768) >> 16)).clamp(0, 255) as u8,
        (yf + ((116130 * cbf + 32768) >> 16)).clamp(0, 255) as u8,
    ]
}

/// Raw JPEG-in-TIFF chunk reader decoding through libjpeg-turbo, bit-exact with GDAL/libtiff
/// (which use the same library: ISLOW DCT, fancy upsampling, RGB output). The `tiff` crate's
/// pure-Rust JPEG decoder differs on high-contrast edges, which the colour LUT amplifies.
pub struct JpegChunks {
    file: File,
    tables: Vec<u8>,
    offsets: Vec<u64>,
    counts: Vec<u64>,
}

impl JpegChunks {
    /// `Ok(None)` unless the file is new-style JPEG (compression 7) with 3 samples per pixel.
    fn detect(dec: &mut Decoder<BufReader<File>>, path: &Path) -> Result<Option<JpegChunks>> {
        if dec.get_tag_u32(Tag::Compression).ok() != Some(7) || dec.get_tag_u32(Tag::SamplesPerPixel).ok() != Some(3) {
            return Ok(None);
        }
        let tiled = dec.get_tag_u64_vec(Tag::TileOffsets).is_ok();
        let (ot, ct) = if tiled { (Tag::TileOffsets, Tag::TileByteCounts) } else { (Tag::StripOffsets, Tag::StripByteCounts) };
        let (Ok(offsets), Ok(counts)) = (dec.get_tag_u64_vec(ot), dec.get_tag_u64_vec(ct)) else { return Ok(None) };
        let tables = dec.get_tag_u8_vec(Tag::JPEGTables).unwrap_or_default();
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        Ok(Some(JpegChunks { file, tables, offsets, counts }))
    }

    /// Decode chunk `idx` to interleaved RGB cropped to the data window `(dw, dh)` (edge tiles are
    /// stored padded to the full tile size).
    pub fn decode_cropped(&self, idx: usize, dw: usize, dh: usize) -> Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        anyhow::ensure!(idx < self.offsets.len() && idx < self.counts.len(), "chunk {idx} out of range");
        let mut raw = vec![0u8; self.counts[idx] as usize];
        self.file.read_exact_at(&mut raw, self.offsets[idx]).context("reading JPEG chunk")?;
        let d = crate::turbojpeg::decode(&crate::turbojpeg::splice_tables(&self.tables, &raw))?;
        anyhow::ensure!(d.channels == 3, "JPEG chunk is not 3-component");
        let (w, h) = (d.width, d.height);
        if (w, h) == (dw, dh) {
            return Ok(d.data);
        }
        anyhow::ensure!(w >= dw && h >= dh, "JPEG chunk {w}x{h} smaller than expected {dw}x{dh}");
        let mut out = Vec::with_capacity(dw * dh * 3);
        for y in 0..dh {
            out.extend_from_slice(&d.data[y * w * 3..(y * w + dw) * 3]);
        }
        Ok(out)
    }
}

/// Read one chunk as raw samples (already RGB when `jpeg` is set).
fn read_chunk_u8(dec: &mut Decoder<BufReader<File>>, jpeg: Option<&JpegChunks>, idx: u32) -> Result<Vec<u8>> {
    if let Some(j) = jpeg {
        let (dw, dh) = dec.chunk_data_dimensions(idx);
        return j.decode_cropped(idx as usize, dw as usize, dh as usize);
    }
    match dec.read_chunk(idx)? {
        DecodingResult::U8(v) => Ok(v),
        _ => bail!("non-u8 chunk"),
    }
}

fn check_chunky(dec: &mut Decoder<BufReader<File>>) -> Result<()> {
    if let Ok(pc) = dec.get_tag_u32(Tag::PlanarConfiguration) {
        if pc != 1 {
            bail!("planar TIFF configuration {pc} not handled by direct reader");
        }
    }
    Ok(())
}

/// Read an entire 8-bit 4-band RGBA TIFF into band-sequential `[R | G | B | A]` byte layout.
pub fn read_rgba_bsq(path: &Path) -> Result<(usize, usize, Vec<u8>)> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    decode_rgba_bsq_from_dec(&mut dec, path)
}

fn decode_rgba_bsq_from_dec(dec: &mut Decoder<BufReader<File>>, path: &Path) -> Result<(usize, usize, Vec<u8>)> {
    let (w, h) = dec.dimensions()?;
    if dec.colortype()? != ColorType::RGBA(8) {
        bail!("{} is not 8-bit RGBA", path.display());
    }
    check_chunky(dec)?;
    let (w, h) = (w as usize, h as usize);
    let n = w * h;
    let DecodingResult::U8(raw) = dec.read_image()? else {
        bail!("{} decoded non-u8 pixels", path.display());
    };
    anyhow::ensure!(raw.len() >= 4 * n, "short TIFF image decode");
    let mut bsq = vec![0u8; 4 * n];
    let (r_p, rest) = bsq.split_at_mut(n);
    let (g_p, rest) = rest.split_at_mut(n);
    let (b_p, a_p) = rest.split_at_mut(n);
    for (i, px) in raw[..4 * n].as_chunks::<4>().0.iter().enumerate() {
        r_p[i] = px[0];
        g_p[i] = px[1];
        b_p[i] = px[2];
        a_p[i] = px[3];
    }
    Ok((w, h, bsq))
}

fn bounds_from_dec(dec: &mut Decoder<BufReader<File>>, path: &Path, w: u32, h: u32) -> Result<[f64; 4]> {
    anyhow::ensure!(w > 0 && h > 0, "empty TIFF {}", path.display());
    if dec.get_tag_f64_vec(Tag::ModelTransformationTag).is_ok() {
        bail!("ModelTransformationTag present in {}; use GDAL fallback", path.display());
    }
    let scale = dec.get_tag_f64_vec(Tag::ModelPixelScaleTag).context("missing ModelPixelScaleTag")?;
    let tie = dec.get_tag_f64_vec(Tag::ModelTiepointTag).context("missing ModelTiepointTag")?;
    anyhow::ensure!(scale.len() >= 2 && scale[0] > 0.0 && scale[1] > 0.0, "invalid ModelPixelScaleTag");
    anyhow::ensure!(tie.len() >= 6, "invalid ModelTiepointTag");
    let (sx, sy) = (scale[0], scale[1]);
    let ulx = tie[3] - tie[0] * sx;
    let uly = tie[4] + tie[1] * sy;
    Ok([ulx, uly - sy * h as f64, ulx + sx * w as f64, uly])
}

/// Read dimensions, north-up GeoTIFF bounds, and 8-bit RGBA BSQ pixels in a single file open.
pub fn read_rgba_bsq_and_bounds(path: &Path) -> Result<(usize, usize, [f64; 4], Vec<u8>)> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let extent = bounds_from_dec(&mut dec, path, w, h)?;
    let (rw, rh, bsq) = decode_rgba_bsq_from_dec(&mut dec, path)?;
    Ok((rw, rh, extent, bsq))
}

/// Read only the alpha band (band 4) for signed window `[x0..x0+ww, y0..y0+wh]`,
/// zero-padding any out-of-bounds pixels (matching GDAL `-projwin` behavior on nodata).
pub fn read_alpha_window_padded(path: &Path, x0: i64, y0: i64, ww: usize, wh: usize) -> Result<Vec<u8>> {
    anyhow::ensure!(ww > 0 && wh > 0, "empty alpha window");
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let (wi, hi) = (w as i64, h as i64);
    if dec.colortype()? != ColorType::RGBA(8) {
        bail!("{} is not 8-bit RGBA", path.display());
    }
    check_chunky(&mut dec)?;
    let (cw, ch) = dec.chunk_dimensions();
    let (cw, ch) = (cw as usize, ch as usize);
    anyhow::ensure!(cw > 0 && ch > 0, "zero TIFF chunk size");

    let mut alpha = vec![0u8; ww * wh];
    let ix0 = x0.max(0);
    let iy0 = y0.max(0);
    let ix1 = (x0 + ww as i64).min(wi);
    let iy1 = (y0 + wh as i64).min(hi);
    if ix1 <= ix0 || iy1 <= iy0 {
        return Ok(alpha);
    }

    let (cx0, cy0, cx1, cy1) = (ix0 as usize, iy0 as usize, ix1 as usize, iy1 as usize);
    let tiles_x = (w as usize).div_ceil(cw);
    let tx0 = cx0 / cw;
    let tx1 = (cx1 - 1) / cw;
    let ty0 = cy0 / ch;
    let ty1 = (cy1 - 1) / ch;
    for ty in ty0..=ty1 {
        let cy = ty * ch;
        for tx in tx0..=tx1 {
            let cx = tx * cw;
            let chunk_idx = (ty * tiles_x + tx) as u32;
            let (dw, dh) = dec.chunk_data_dimensions(chunk_idx);
            let (dw, dh) = (dw as usize, dh as usize);
            let DecodingResult::U8(chunk) = dec.read_chunk(chunk_idx)? else {
                bail!("non-u8 chunk");
            };
            let rx0 = cx0.max(cx);
            let rx1 = cx1.min(cx + dw);
            let ry0 = cy0.max(cy);
            let ry1 = cy1.min(cy + dh);
            for yy in ry0..ry1 {
                let sy = yy - cy;
                let dy = (yy as i64 - y0) as usize;
                let dst_row = &mut alpha[dy * ww..];
                let src_row = &chunk[(sy * dw) * 4..];
                for xx in rx0..rx1 {
                    let sx = xx - cx;
                    let dx = (xx as i64 - x0) as usize;
                    dst_row[dx] = src_row[sx * 4 + 3];
                }
            }
        }
    }
    Ok(alpha)
}

/// Read a pixel window `[x0..x0+ww, y0..y0+wh]` of an 8-bit RGBA TIFF by decoding only overlapping chunks.
/// Returns BSQ `[R | G | B | A]` of size `4 * ww * wh`.
pub fn read_rgba_window_bsq(path: &Path, x0: usize, y0: usize, ww: usize, wh: usize) -> Result<Vec<u8>> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let (w, h) = (w as usize, h as usize);
    if dec.colortype()? != ColorType::RGBA(8) {
        bail!("{} is not 8-bit RGBA", path.display());
    }
    check_chunky(&mut dec)?;
    anyhow::ensure!(ww > 0 && wh > 0 && x0 + ww <= w && y0 + wh <= h, "window out of bounds");
    let (cw, ch) = dec.chunk_dimensions();
    let (cw, ch) = (cw as usize, ch as usize);
    anyhow::ensure!(cw > 0 && ch > 0, "zero TIFF chunk size");
    let tiles_x = w.div_ceil(cw);
    let tx0 = x0 / cw;
    let tx1 = (x0 + ww - 1) / cw;
    let ty0 = y0 / ch;
    let ty1 = (y0 + wh - 1) / ch;
    let n = ww * wh;
    let mut bsq = vec![0u8; 4 * n];
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let chunk_idx = (ty * tiles_x + tx) as u32;
            let (dw, dh) = dec.chunk_data_dimensions(chunk_idx);
            let (dw, dh) = (dw as usize, dh as usize);
            let DecodingResult::U8(chunk) = dec.read_chunk(chunk_idx)? else {
                bail!("non-u8 chunk");
            };
            let cx = tx * cw;
            let cy = ty * ch;
            let rx0 = x0.max(cx);
            let rx1 = (x0 + ww).min(cx + dw);
            let ry0 = y0.max(cy);
            let ry1 = (y0 + wh).min(cy + dh);
            for yy in ry0..ry1 {
                let sy = yy - cy;
                let dy = yy - y0;
                for xx in rx0..rx1 {
                    let sx = xx - cx;
                    let dx = xx - x0;
                    let si = (sy * dw + sx) * 4;
                    let di = dy * ww + dx;
                    bsq[di] = chunk[si];
                    bsq[n + di] = chunk[si + 1];
                    bsq[2 * n + di] = chunk[si + 2];
                    bsq[3 * n + di] = chunk[si + 3];
                }
            }
        }
    }
    Ok(bsq)
}

/// Read one 1-based band of an 8-bit Gray/RGB/RGBA/YCbCr TIFF directly in Rust.
pub fn read_band_u8(path: &Path, band_1based: usize) -> Result<(usize, usize, Vec<u8>)> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let (spp, is_ycbcr) = samples_and_ycbcr(dec.colortype()?)?;
    anyhow::ensure!(band_1based >= 1 && band_1based <= spp, "band {band_1based} out of range {spp}");
    check_chunky(&mut dec)?;
    if is_ycbcr && JpegChunks::detect(&mut dec, path)?.is_some() {
        let (w, h, rgb) = read_rgb_u8_interleaved(path)?;
        return Ok((w, h, rgb.as_chunks::<3>().0.iter().map(|p| p[band_1based - 1]).collect()));
    }
    let (w, h) = (w as usize, h as usize);
    let n = w * h;
    let DecodingResult::U8(raw) = dec.read_image()? else {
        bail!("{} decoded non-u8 pixels", path.display());
    };
    anyhow::ensure!(raw.len() >= spp * n, "short TIFF image decode");
    if spp == 1 {
        return Ok((w, h, raw[..n].to_vec()));
    }
    let ch = band_1based - 1;
    let out: Vec<u8> = raw[..spp * n]
        .chunks_exact(spp)
        .map(|px| if is_ycbcr { ycbcr_to_rgb(px[0], px[1], px[2])[ch] } else { px[ch] })
        .collect();
    Ok((w, h, out))
}

/// Read an entire 8-bit 3-band RGB (or JPEG-YCbCr) TIFF as interleaved `R,G,B` bytes
/// (`3 * w * h`). Chunk rows (tile rows / strips) are decoded in parallel with one `tiff`
/// decoder per task. Errors on anything else (gray, RGBA, planar, 16-bit) so callers can fall
/// back to GDAL.
pub fn read_rgb_u8_interleaved(path: &Path) -> Result<(usize, usize, Vec<u8>)> {
    use rayon::prelude::*;
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let (spp, is_ycbcr) = samples_and_ycbcr(dec.colortype()?)?;
    anyhow::ensure!(spp == 3, "{} is not a 3-band 8-bit TIFF", path.display());
    check_chunky(&mut dec)?;
    let (w, h) = (w as usize, h as usize);
    anyhow::ensure!(w > 0 && h > 0, "empty TIFF {}", path.display());
    let (cw, ch) = dec.chunk_dimensions();
    let (cw, ch) = (cw as usize, ch as usize);
    anyhow::ensure!(cw > 0 && ch > 0, "zero TIFF chunk size");
    let jpeg = if is_ycbcr { JpegChunks::detect(&mut dec, path)? } else { None };
    drop(dec);
    let is_ycbcr = is_ycbcr && jpeg.is_none();
    let tiles_x = w.div_ceil(cw);
    let mut out = vec![0u8; 3 * w * h];
    out.par_chunks_mut(3 * w * ch).enumerate().try_for_each(|(ty, band)| -> Result<()> {
        let mut dec = if jpeg.is_some() {
            None
        } else {
            let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
            Some(Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?)
        };
        let rows = band.len() / (3 * w);
        for tx in 0..tiles_x {
            let idx = (ty * tiles_x + tx) as u32;
            let chunk = match (&jpeg, dec.as_mut()) {
                (Some(j), _) => j.decode_cropped(idx as usize, cw.min(w - tx * cw), rows)?,
                (None, Some(d)) => read_chunk_u8(d, None, idx)?,
                (None, None) => unreachable!(),
            };
            let dw = cw.min(w - tx * cw);
            let dh = chunk.len() / (3 * dw);
            let dh = dh.min(rows);
            anyhow::ensure!(chunk.len() >= dw * dh * 3, "short TIFF chunk");
            let x0 = tx * cw;
            for ly in 0..dh {
                let src = &chunk[ly * dw * 3..(ly + 1) * dw * 3];
                let dst = &mut band[(ly * w + x0) * 3..(ly * w + x0 + dw) * 3];
                if is_ycbcr {
                    for (d, s) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src.as_chunks::<3>().0) {
                        *d = ycbcr_to_rgb(s[0], s[1], s[2]);
                    }
                } else {
                    dst.copy_from_slice(src);
                }
            }
        }
        Ok(())
    })?;
    Ok((w, h, out))
}

/// Read dimensions and north-up GeoTIFF extent `[west, south, east, north]` directly from
/// TIFF header tags (`ModelPixelScaleTag` + `ModelTiepointTag`), avoiding a `gdalinfo` spawn.
pub fn read_geotiff_bounds(path: &Path) -> Result<(u32, u32, [f64; 4])> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    anyhow::ensure!(w > 0 && h > 0, "empty TIFF {}", path.display());
    if dec.get_tag_f64_vec(Tag::ModelTransformationTag).is_ok() {
        bail!("ModelTransformationTag present in {}; use GDAL fallback", path.display());
    }
    let scale = dec.get_tag_f64_vec(Tag::ModelPixelScaleTag).context("missing ModelPixelScaleTag")?;
    let tie = dec.get_tag_f64_vec(Tag::ModelTiepointTag).context("missing ModelTiepointTag")?;
    anyhow::ensure!(scale.len() >= 2 && scale[0] > 0.0 && scale[1] > 0.0, "invalid ModelPixelScaleTag");
    anyhow::ensure!(tie.len() >= 6, "invalid ModelTiepointTag");
    let (sx, sy) = (scale[0], scale[1]);
    let ulx = tie[3] - tie[0] * sx;
    let uly = tie[4] + tie[1] * sy;
    Ok((w, h, [ulx, uly - sy * h as f64, ulx + sx * w as f64, uly]))
}

/// Sample the center `frac` window of an 8-bit RGB/RGBA/YCbCr TIFF down to at most `max_px` on the
/// longer side using nearest-neighbor chunk decoding, skipping outer border and unsampled strips/tiles.
pub fn sample_rgb_window_u8(path: &Path, frac: f64, max_px: usize) -> Result<Vec<[u8; 3]>> {
    use std::collections::BTreeMap;

    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let (spp, is_ycbcr) = samples_and_ycbcr(dec.colortype()?)?;
    anyhow::ensure!(spp >= 3 && w > 0 && h > 0, "unsupported TIFF {}x{} ({spp} spp) for RGB sample", w, h);
    check_chunky(&mut dec)?;
    let jpeg = if is_ycbcr { JpegChunks::detect(&mut dec, path)? } else { None };
    let is_ycbcr = is_ycbcr && jpeg.is_none();
    let (w, h) = (w as usize, h as usize);
    let (ww, wh) = ((w as f64 * frac).round(), (h as f64 * frac).round());
    let (x0, y0) = (((w as f64 - ww) / 2.0).round(), ((h as f64 - wh) / 2.0).round());
    let scale = (max_px as f64 / ww.max(wh)).min(1.0);
    let (sw, sh) = (((ww * scale).round() as usize).max(1), ((wh * scale).round() as usize).max(1));
    let (cw, ch) = dec.chunk_dimensions();
    let (cw, ch) = (cw as usize, ch as usize);
    anyhow::ensure!(cw > 0 && ch > 0, "zero TIFF chunk size");
    let tiles_x = w.div_ceil(cw);

    let mut rows_by_ty: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    for dy in 0..sh {
        let sy = ((y0 + (dy as f64 + 0.5) * wh / sh as f64).floor() as isize).clamp(0, h as isize - 1) as usize;
        rows_by_ty.entry(sy / ch).or_default().push((dy, sy));
    }
    let mut cols_by_tx: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    for dx in 0..sw {
        let sx = ((x0 + (dx as f64 + 0.5) * ww / sw as f64).floor() as isize).clamp(0, w as isize - 1) as usize;
        cols_by_tx.entry(sx / cw).or_default().push((dx, sx));
    }

    let mut grid = vec![[0u8; 3]; sw * sh];
    for (&ty, dys) in &rows_by_ty {
        let cy = ty * ch;
        for (&tx, dxs) in &cols_by_tx {
            let cx = tx * cw;
            let chunk_idx = (ty * tiles_x + tx) as u32;
            let (dw, dh) = dec.chunk_data_dimensions(chunk_idx);
            let (dw, dh) = (dw as usize, dh as usize);
            let chunk = read_chunk_u8(&mut dec, jpeg.as_ref(), chunk_idx)?;
            for &(dy, sy) in dys {
                let ly = sy - cy;
                if ly >= dh {
                    continue;
                }
                for &(dx, sx) in dxs {
                    let lx = sx - cx;
                    if lx >= dw {
                        continue;
                    }
                    let si = (ly * dw + lx) * spp;
                    grid[dy * sw + dx] = if is_ycbcr {
                        ycbcr_to_rgb(chunk[si], chunk[si + 1], chunk[si + 2])
                    } else {
                        [chunk[si], chunk[si + 1], chunk[si + 2]]
                    };
                }
            }
        }
    }
    Ok(grid.into_iter().filter(|p| p[0] as u16 + p[1] as u16 + p[2] as u16 > 0).collect())
}

/// Chunk-sparse single-band 8-bit image holding only the TIFF strips/tiles needed for specific boxes.
pub struct SparseBandU8 {
    pub w: usize,
    pub h: usize,
    cw: usize,
    ch: usize,
    chunks: std::collections::HashMap<(usize, usize), (usize, usize, Vec<u8>)>,
}

impl SparseBandU8 {
    pub fn at(&self, x: usize, y: usize) -> Option<u8> {
        if x >= self.w || y >= self.h {
            return None;
        }
        let tx = x / self.cw;
        let ty = y / self.ch;
        let (dw, dh, ref px) = *self.chunks.get(&(tx, ty))?;
        let lx = x - tx * self.cw;
        let ly = y - ty * self.ch;
        (lx < dw && ly < dh).then(|| px[ly * dw + lx])
    }
}

/// Decode only the TIFF chunks intersecting any pixel box `(x0, y0, x1, y1)` for one 1-based band.
pub fn read_band_boxes_u8(path: &Path, band_1based: usize, boxes: &[(usize, usize, usize, usize)]) -> Result<SparseBandU8> {
    use std::collections::{BTreeSet, HashMap};

    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let (spp, is_ycbcr) = samples_and_ycbcr(dec.colortype()?)?;
    anyhow::ensure!(band_1based >= 1 && band_1based <= spp, "band {band_1based} out of range {spp}");
    check_chunky(&mut dec)?;
    let jpeg = if is_ycbcr { JpegChunks::detect(&mut dec, path)? } else { None };
    let is_ycbcr = is_ycbcr && jpeg.is_none();
    let (w, h) = (w as usize, h as usize);
    let (cw, ch) = dec.chunk_dimensions();
    let (cw, ch) = (cw as usize, ch as usize);
    anyhow::ensure!(cw > 0 && ch > 0, "zero TIFF chunk size");
    let tiles_x = w.div_ceil(cw);
    let tiles_y = h.div_ceil(ch);

    let mut needed: BTreeSet<(usize, usize)> = BTreeSet::new();
    for &(bx0, by0, bx1, by1) in boxes {
        let x0 = bx0.min(w.saturating_sub(1));
        let y0 = by0.min(h.saturating_sub(1));
        let x1 = bx1.min(w);
        let y1 = by1.min(h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let tx0 = x0 / cw;
        let tx1 = ((x1 - 1) / cw).min(tiles_x - 1);
        let ty0 = y0 / ch;
        let ty1 = ((y1 - 1) / ch).min(tiles_y - 1);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                needed.insert((tx, ty));
            }
        }
    }

    let b = band_1based - 1;
    let mut chunks = HashMap::with_capacity(needed.len());
    for (tx, ty) in needed {
        let chunk_idx = (ty * tiles_x + tx) as u32;
        let (dw, dh) = dec.chunk_data_dimensions(chunk_idx);
        let (dw, dh) = (dw as usize, dh as usize);
        let raw = read_chunk_u8(&mut dec, jpeg.as_ref(), chunk_idx)?;
        let n = dw * dh;
        anyhow::ensure!(raw.len() >= n * spp, "short TIFF chunk");
        let band_px = if spp == 1 {
            raw[..n].to_vec()
        } else if is_ycbcr {
            raw[..n * spp].chunks_exact(spp).map(|px| ycbcr_to_rgb(px[0], px[1], px[2])[b]).collect()
        } else {
            raw[..n * spp].chunks_exact(spp).map(|px| px[b]).collect()
        };
        chunks.insert((tx, ty), (dw, dh, band_px));
    }
    Ok(SparseBandU8 { w, h, cw, ch, chunks })
}

/// Sample the full `[0..w, 0..h]` grid of an 8-bit RGB/RGBA/YCbCr TIFF down to at most `max_px`
/// on the longer side using nearest-neighbour chunk decoding. Preserves row-major `(sw, sh)`
/// layout so callers can extract both the central map region and margin collar strips.
pub fn sample_rgb_full_grid_u8(path: &Path, max_px: usize) -> Result<(usize, usize, Vec<[u8; 3]>)> {
    use std::collections::BTreeMap;

    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let (spp, is_ycbcr) = samples_and_ycbcr(dec.colortype()?)?;
    anyhow::ensure!(spp >= 3 && w > 0 && h > 0, "unsupported TIFF {}x{} ({spp} spp) for grid sample", w, h);
    check_chunky(&mut dec)?;
    let jpeg = if is_ycbcr { JpegChunks::detect(&mut dec, path)? } else { None };
    let is_ycbcr = is_ycbcr && jpeg.is_none();
    let (w, h) = (w as usize, h as usize);
    let scale = (max_px as f64 / w.max(h) as f64).min(1.0);
    let (sw, sh) = (((w as f64 * scale).round() as usize).max(1), ((h as f64 * scale).round() as usize).max(1));
    let (cw, ch) = dec.chunk_dimensions();
    let (cw, ch) = (cw as usize, ch as usize);
    anyhow::ensure!(cw > 0 && ch > 0, "zero TIFF chunk size");
    let tiles_x = w.div_ceil(cw);

    let mut rows_by_ty: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    for dy in 0..sh {
        let sy = (((dy as f64 + 0.5) * h as f64 / sh as f64).floor() as isize).clamp(0, h as isize - 1) as usize;
        rows_by_ty.entry(sy / ch).or_default().push((dy, sy));
    }
    let mut cols_by_tx: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    for dx in 0..sw {
        let sx = (((dx as f64 + 0.5) * w as f64 / sw as f64).floor() as isize).clamp(0, w as isize - 1) as usize;
        cols_by_tx.entry(sx / cw).or_default().push((dx, sx));
    }

    let mut grid = vec![[0u8; 3]; sw * sh];
    for (&ty, dys) in &rows_by_ty {
        let cy = ty * ch;
        for (&tx, dxs) in &cols_by_tx {
            let cx = tx * cw;
            let chunk_idx = (ty * tiles_x + tx) as u32;
            let (dw, dh) = dec.chunk_data_dimensions(chunk_idx);
            let (dw, dh) = (dw as usize, dh as usize);
            let chunk = read_chunk_u8(&mut dec, jpeg.as_ref(), chunk_idx)?;
            for &(dy, sy) in dys {
                let ly = sy - cy;
                if ly >= dh {
                    continue;
                }
                for &(dx, sx) in dxs {
                    let lx = sx - cx;
                    if lx >= dw {
                        continue;
                    }
                    let si = (ly * dw + lx) * spp;
                    grid[dy * sw + dx] = if is_ycbcr {
                        ycbcr_to_rgb(chunk[si], chunk[si + 1], chunk[si + 2])
                    } else {
                        [chunk[si], chunk[si + 1], chunk[si + 2]]
                    };
                }
            }
        }
    }
    Ok((sw, sh, grid))
}

/// Transform all non-transparent RGB pixels of an uncompressed chunky 8-bit RGBA GeoTIFF
/// in-place, preserving every GeoTIFF tag and layout without extra copies.
/// `map` receives normalized image coordinates `(u, v)` in `[-1.0, 1.0]^2` and `[r, g, b]`.
pub fn transform_uncompressed_rgba_tif<F>(path: &Path, mut map: F) -> Result<()>
where
    F: FnMut(f64, f64, [u8; 3]) -> [u8; 3],
{
    use std::io::{Read, Seek, SeekFrom, Write};

    let (w, h, cw, ch, offsets, counts, is_tiled) = {
        let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
        let (w, h) = dec.dimensions()?;
        anyhow::ensure!(dec.colortype()? == ColorType::RGBA(8), "{} is not 8-bit RGBA", path.display());
        check_chunky(&mut dec)?;
        if let Ok(comp) = dec.get_tag_u32(Tag::Compression) {
            anyhow::ensure!(comp == 1, "{} is compressed (method {comp})", path.display());
        }
        let (cw, ch) = dec.chunk_dimensions();
        let is_tiled = dec.find_tag(Tag::TileOffsets).ok().flatten().is_some();
        let (off_tag, cnt_tag) = if is_tiled {
            (Tag::TileOffsets, Tag::TileByteCounts)
        } else {
            (Tag::StripOffsets, Tag::StripByteCounts)
        };
        let offsets = dec.get_tag_u64_vec(off_tag).context("reading chunk offsets")?;
        let counts = dec.get_tag_u64_vec(cnt_tag).context("reading chunk byte counts")?;
        anyhow::ensure!(offsets.len() == counts.len(), "mismatched chunk offsets/counts");
        (w as usize, h as usize, cw as usize, ch as usize, offsets, counts, is_tiled)
    };
    anyhow::ensure!(w > 0 && h > 0 && cw > 0 && ch > 0, "invalid TIFF dimensions");
    let tiles_x = w.div_ceil(cw);
    let max_chunk_bytes = offsets.iter().zip(&counts).filter(|(o, _)| **o > 0).map(|(_, &c)| c as usize).max().unwrap_or(0);
    let mut buf = vec![0u8; max_chunk_bytes];
    let inv_w = if w > 1 { 2.0 / (w as f64 - 1.0) } else { 0.0 };
    let inv_h = if h > 1 { 2.0 / (h as f64 - 1.0) } else { 0.0 };

    let mut file = std::fs::OpenOptions::new().read(true).write(true).open(path).with_context(|| format!("opening {} r/w", path.display()))?;
    for (idx, (&off, &cnt)) in offsets.iter().zip(&counts).enumerate() {
        if off == 0 || cnt == 0 {
            continue;
        }
        let nbytes = cnt as usize;
        let expected_px = nbytes / 4;
        if expected_px == 0 || !nbytes.is_multiple_of(4) {
            continue;
        }
        let slice = &mut buf[..nbytes];
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(slice)?;

        let tx = if is_tiled { idx % tiles_x } else { 0 };
        let ty = if is_tiled { idx / tiles_x } else { idx };
        let x0 = tx * cw;
        let y0 = ty * ch;
        let stride = cw;
        let mut modified = false;
        for (p_idx, px) in slice.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if px[3] == 0 {
                continue;
            }
            let lx = p_idx % stride;
            let ly = p_idx / stride;
            let gx = x0 + lx;
            let gy = y0 + ly;
            if gx >= w || gy >= h {
                continue;
            }
            let u = gx as f64 * inv_w - 1.0;
            let v = gy as f64 * inv_h - 1.0;
            let out = map(u, v, [px[0], px[1], px[2]]);
            if out != [px[0], px[1], px[2]] {
                px[0] = out[0];
                px[1] = out[1];
                px[2] = out[2];
                modified = true;
            }
        }
        if modified {
            file.seek(SeekFrom::Start(off))?;
            file.write_all(slice)?;
        }
    }
    Ok(())
}

/// Write an EPSG:3857 8-bit chunky RGBA GeoTIFF with fast Deflate compression directly in Rust,
/// avoiding `gdal_translate` subprocess overhead and intermediate ENVI files for temporary patches.
pub fn write_rgba_geotiff(path: &Path, w: usize, h: usize, rgba_interleaved: &[u8], extent: [f64; 4]) -> Result<()> {
    use std::io::BufWriter;
    use tiff::encoder::colortype::RGBA8;
    use tiff::encoder::{Compression, DeflateLevel, TiffEncoder};

    anyhow::ensure!(w > 0 && h > 0, "empty GeoTIFF dimensions {w}x{h}");
    anyhow::ensure!(rgba_interleaved.len() >= 4 * w * h, "short RGBA buffer for {w}x{h}");
    let rx = (extent[2] - extent[0]) / w as f64;
    let ry = (extent[3] - extent[1]) / h as f64;
    anyhow::ensure!(rx > 0.0 && ry > 0.0, "invalid extent {extent:?}");

    let f = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = TiffEncoder::new(BufWriter::new(f))?.with_compression(Compression::Deflate(DeflateLevel::Fast));
    let mut img = enc.new_image::<RGBA8>(w as u32, h as u32)?;
    // RGBA8 already counts 4 samples in row_samples; write ExtraSamples directly so GDAL maps band 4 to Alpha.
    img.encoder().write_tag(Tag::ExtraSamples, &[2u16][..])?;
    img.encoder().write_tag(Tag::ModelPixelScaleTag, &[rx, ry, 0.0_f64][..])?;
    img.encoder().write_tag(Tag::ModelTiepointTag, &[0.0_f64, 0.0, 0.0, extent[0], extent[3], 0.0][..])?;
    // GeoTIFF keys: ModelTypeProjected=1, RasterTypePixelIsArea=1, ProjectedCSType=EPSG:3857.
    img.encoder().write_tag(Tag::GeoKeyDirectoryTag, &[1u16, 1, 0, 3, 1024, 0, 1, 1, 1025, 0, 1, 1, 3072, 0, 1, 3857][..])?;
    img.write_data(&rgba_interleaved[..4 * w * h])?;
    Ok(())
}

/// Convert a band-sequential `[R | G | B | A]` byte buffer into an EPSG:3857 Deflate RGBA GeoTIFF.
pub fn write_rgba_bsq_geotiff(path: &Path, w: usize, h: usize, bsq: &[u8], extent: [f64; 4]) -> Result<()> {
    write_rgba_bsq_geotiff_compressed(path, w, h, bsq, extent, true)
}

/// Convert a band-sequential `[R | G | B | A]` byte buffer into an EPSG:3857 RGBA GeoTIFF
/// (uncompressed when writing fast scratch for immediate `gdal_translate ZSTD`).
pub fn write_rgba_bsq_geotiff_compressed(path: &Path, w: usize, h: usize, bsq: &[u8], extent: [f64; 4], deflate: bool) -> Result<()> {
    use std::io::BufWriter;
    use tiff::encoder::colortype::RGBA8;
    use tiff::encoder::{Compression, DeflateLevel, TiffEncoder};

    let n = w * h;
    anyhow::ensure!(bsq.len() >= 4 * n, "short BSQ RGBA buffer for {w}x{h}");
    let (r, rest) = bsq.split_at(n);
    let (g, rest) = rest.split_at(n);
    let (b, a) = rest.split_at(n);
    let mut interleaved = vec![0u8; 4 * n];
    for (i, dst) in interleaved.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        dst[0] = r[i];
        dst[1] = g[i];
        dst[2] = b[i];
        dst[3] = a[i];
    }
    if deflate {
        return write_rgba_geotiff(path, w, h, &interleaved, extent);
    }
    let rx = (extent[2] - extent[0]) / w as f64;
    let ry = (extent[3] - extent[1]) / h as f64;
    anyhow::ensure!(rx > 0.0 && ry > 0.0, "invalid extent {extent:?}");
    let f = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut enc = TiffEncoder::new(BufWriter::new(f))?.with_compression(Compression::Uncompressed);
    let mut img = enc.new_image::<RGBA8>(w as u32, h as u32)?;
    let _ = DeflateLevel::Fast;
    img.encoder().write_tag(Tag::ExtraSamples, &[2u16][..])?;
    img.encoder().write_tag(Tag::ModelPixelScaleTag, &[rx, ry, 0.0_f64][..])?;
    img.encoder().write_tag(Tag::ModelTiepointTag, &[0.0_f64, 0.0, 0.0, extent[0], extent[3], 0.0][..])?;
    img.encoder().write_tag(Tag::GeoKeyDirectoryTag, &[1u16, 1, 0, 3, 1024, 0, 1, 1, 1025, 0, 1, 1, 3072, 0, 1, 3857][..])?;
    img.write_data(&interleaved)?;
    Ok(())
}

/// ZSTD level for intermediate clipped tiles (lossless; see `bench_zstd_levels`).
pub const CLIP_TILE_ZSTD_LEVEL: i32 = 1;

/// Write an EPSG:3857 256x256 tiled ZSTD (`COMPRESS=ZSTD`, `PREDICTOR=2`) RGBA GeoTIFF directly
/// from an in-memory band-sequential `[R | G | B | A]` buffer using parallel tile compression,
/// bypassing intermediate uncompressed disk writes and `gdal_translate`.
pub fn write_rgba_bsq_tiled_zstd_geotiff(path: &Path, w: usize, h: usize, bsq: &[u8], extent: [f64; 4]) -> Result<()> {
    use rayon::prelude::*;
    use std::io::{BufWriter, Write};

    const TILE: usize = 256;
    const COMPRESSION_ZSTD: u32 = 50000;
    const PREDICTOR_HORIZONTAL: u32 = 2;
    const TYPE_SHORT: u16 = 3;
    const TYPE_LONG: u16 = 4;
    const TYPE_DOUBLE: u16 = 12;

    anyhow::ensure!(w > 0 && h > 0, "empty GeoTIFF dimensions {w}x{h}");
    let n = w * h;
    anyhow::ensure!(bsq.len() >= 4 * n, "short BSQ RGBA buffer for {w}x{h}");
    let rx = (extent[2] - extent[0]) / w as f64;
    let ry = (extent[3] - extent[1]) / h as f64;
    anyhow::ensure!(rx > 0.0 && ry > 0.0, "invalid extent {extent:?}");

    let (r_p, rest) = bsq.split_at(n);
    let (g_p, rest) = rest.split_at(n);
    let (b_p, a_p) = rest.split_at(n);

    let tiles_x = w.div_ceil(TILE);
    let tiles_y = h.div_ceil(TILE);
    let n_tiles = tiles_x * tiles_y;
    let row_bytes = TILE * 4;

    let compressed_tiles: Vec<Vec<u8>> = (0..n_tiles)
        .into_par_iter()
        .map(|t_idx| {
            let tx = t_idx % tiles_x;
            let ty = t_idx / tiles_x;
            let x0 = tx * TILE;
            let y0 = ty * TILE;
            let dw = (w - x0).min(TILE);
            let dh = (h - y0).min(TILE);
            let mut tile = vec![0u8; TILE * row_bytes];
            for ly in 0..dh {
                let src_row = (y0 + ly) * w + x0;
                let dst = &mut tile[ly * row_bytes..ly * row_bytes + dw * 4];
                for (lx, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let si = src_row + lx;
                    px[0] = r_p[si];
                    px[1] = g_p[si];
                    px[2] = b_p[si];
                    px[3] = a_p[si];
                }
                // Apply TIFF Predictor=2 horizontal differencing on the entire padded tile row.
                let full_row = &mut tile[ly * row_bytes..(ly + 1) * row_bytes];
                for i in (4..row_bytes).rev() {
                    full_row[i] = full_row[i].wrapping_sub(full_row[i - 4]);
                }
            }
            zstd::bulk::compress(&tile, CLIP_TILE_ZSTD_LEVEL).map_err(anyhow::Error::from)
        })
        .collect::<Result<_>>()?;

    let mut tile_counts: Vec<u32> = Vec::with_capacity(n_tiles);
    let mut total_tile_bytes = 0u64;
    for t in &compressed_tiles {
        let len = u32::try_from(t.len()).context("tile > 4GB")?;
        tile_counts.push(len);
        total_tile_bytes += t.len() as u64;
    }

    // ClassicTIFF layout: header (8) + IFD (2 + 16*12 + 4 = 198) + 2-byte align pad -> offset 208.
    let ifd_entries: u16 = 16;
    let ext_start: u32 = 208;
    let bps_off = ext_start; // 8 bytes (BitsPerSample: [8,8,8,8])
    let mut cursor = bps_off + 8;
    let tile_arr_bytes = if n_tiles > 1 { (n_tiles * 4) as u32 } else { 0 };
    let offsets_off = cursor;
    cursor += tile_arr_bytes;
    let counts_off = cursor;
    cursor += tile_arr_bytes;
    // Align DOUBLE tags to 8 bytes.
    let align_pad = ((8 - (cursor % 8)) % 8) as usize;
    cursor += align_pad as u32;
    let scale_off = cursor;
    cursor += 24;
    let tie_off = cursor;
    cursor += 48;
    let geo_off = cursor;
    cursor += 32;

    anyhow::ensure!(u64::from(cursor) + total_tile_bytes < u32::MAX as u64 - 1024, "GeoTIFF exceeds ClassicTIFF 4GB limit");
    let mut tile_offsets: Vec<u32> = Vec::with_capacity(n_tiles);
    let mut tc = cursor;
    for &len in &tile_counts {
        tile_offsets.push(tc);
        tc += len;
    }

    let f = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut out = BufWriter::with_capacity(256 * 1024, f);
    // TIFF Little-Endian header ("II", 42, IFD at offset 8)
    out.write_all(&[b'I', b'I', 42, 0, 8, 0, 0, 0])?;
    out.write_all(&ifd_entries.to_le_bytes())?;

    let mut write_tag = |tag: u16, ty: u16, count: u32, val_or_off: u32| -> Result<()> {
        out.write_all(&tag.to_le_bytes())?;
        out.write_all(&ty.to_le_bytes())?;
        out.write_all(&count.to_le_bytes())?;
        out.write_all(&val_or_off.to_le_bytes())?;
        Ok(())
    };
    let short_inline = |v: u32| -> u32 { v }; // Little-endian SHORT in low 16 bits of 4-byte field.

    write_tag(256, TYPE_LONG, 1, w as u32)?; // ImageWidth
    write_tag(257, TYPE_LONG, 1, h as u32)?; // ImageLength
    write_tag(258, TYPE_SHORT, 4, bps_off)?; // BitsPerSample
    write_tag(259, TYPE_SHORT, 1, short_inline(COMPRESSION_ZSTD))?; // Compression
    write_tag(262, TYPE_SHORT, 1, short_inline(2))?; // PhotometricInterpretation = RGB
    write_tag(277, TYPE_SHORT, 1, short_inline(4))?; // SamplesPerPixel
    write_tag(284, TYPE_SHORT, 1, short_inline(1))?; // PlanarConfiguration = Chunky
    write_tag(317, TYPE_SHORT, 1, short_inline(PREDICTOR_HORIZONTAL))?; // Predictor = Horizontal
    write_tag(322, TYPE_LONG, 1, TILE as u32)?; // TileWidth
    write_tag(323, TYPE_LONG, 1, TILE as u32)?; // TileLength
    write_tag(324, TYPE_LONG, n_tiles as u32, if n_tiles == 1 { tile_offsets[0] } else { offsets_off })?;
    write_tag(325, TYPE_LONG, n_tiles as u32, if n_tiles == 1 { tile_counts[0] } else { counts_off })?;
    write_tag(338, TYPE_SHORT, 1, short_inline(2))?; // ExtraSamples = Unassociated Alpha
    write_tag(33550, TYPE_DOUBLE, 3, scale_off)?; // ModelPixelScaleTag
    write_tag(33922, TYPE_DOUBLE, 6, tie_off)?; // ModelTiepointTag
    write_tag(34735, TYPE_SHORT, 16, geo_off)?; // GeoKeyDirectoryTag
    out.write_all(&0u32.to_le_bytes())?; // Next IFD = 0
    out.write_all(&[0u8; 2])?; // Pad 206 -> 208

    for &bps in &[8u16, 8, 8, 8] {
        out.write_all(&bps.to_le_bytes())?;
    }
    if n_tiles > 1 {
        for &off in &tile_offsets {
            out.write_all(&off.to_le_bytes())?;
        }
        for &cnt in &tile_counts {
            out.write_all(&cnt.to_le_bytes())?;
        }
    }
    if align_pad > 0 {
        out.write_all(&vec![0u8; align_pad])?;
    }
    for d in [rx, ry, 0.0_f64] {
        out.write_all(&d.to_le_bytes())?;
    }
    for d in [0.0_f64, 0.0, 0.0, extent[0], extent[3], 0.0] {
        out.write_all(&d.to_le_bytes())?;
    }
    for gk in [1u16, 1, 0, 3, 1024, 0, 1, 1, 1025, 0, 1, 1, 3072, 0, 1, 3857] {
        out.write_all(&gk.to_le_bytes())?;
    }
    for t in &compressed_tiles {
        out.write_all(t)?;
    }
    out.flush()?;
    Ok(())
}

/// One resolution level of a masked RGB raster: three 8-bit colour planes + 0/255 validity.
struct MaskedLevel {
    w: usize,
    h: usize,
    rgb: [Vec<u8>; 3],
    alpha: Vec<u8>,
}

/// Per-axis footprint of destination index `d` over a source axis of `sn` samples when `dn`
/// destination samples cover it: `(first source index, weights of the contiguous run)`.
/// Fractional overlap weights, exactly like GDAL's average resampler.
fn axis_footprint(d: usize, sn: usize, dn: usize) -> (usize, Vec<f64>) {
    let ratio = sn as f64 / dn as f64;
    let (lo, hi) = (d as f64 * ratio, (d + 1) as f64 * ratio);
    let i0 = (lo + 1e-10).floor() as usize;
    let i1 = ((hi - 1e-10).ceil() as usize).min(sn);
    let weights = (i0..i1).map(|i| ((i + 1) as f64).min(hi) - (i as f64).max(lo)).collect();
    (i0, weights)
}

/// `gdaladdo -r average` on a dataset with a per-dataset mask, one level: valid source pixels
/// only, weighted by footprint overlap, rounded half up; the output is valid wherever any valid
/// source pixel contributes (this is also what GDAL stores in the mask overview).
fn downsample_masked(src: &MaskedLevel, dw: usize, dh: usize) -> MaskedLevel {
    let cols: Vec<(usize, Vec<f64>)> = (0..dw).map(|x| axis_footprint(x, src.w, dw)).collect();
    let rows: Vec<(usize, Vec<f64>)> = (0..dh).map(|y| axis_footprint(y, src.h, dh)).collect();
    let mut out = MaskedLevel { w: dw, h: dh, rgb: [vec![0; dw * dh], vec![0; dw * dh], vec![0; dw * dh]], alpha: vec![0; dw * dh] };
    for (y, (sy0, wy)) in rows.iter().enumerate() {
        for (x, (sx0, wx)) in cols.iter().enumerate() {
            let (mut sw, mut acc) = (0.0f64, [0.0f64; 3]);
            for (j, &wyj) in wy.iter().enumerate() {
                let row = (sy0 + j) * src.w;
                for (i, &wxi) in wx.iter().enumerate() {
                    let si = row + sx0 + i;
                    if src.alpha[si] != 0 {
                        let wgt = wxi * wyj;
                        sw += wgt;
                        for (a, plane) in acc.iter_mut().zip(&src.rgb) {
                            *a += wgt * plane[si] as f64;
                        }
                    }
                }
            }
            if sw > 0.0 {
                let o = y * dw + x;
                out.alpha[o] = 255;
                for k in 0..3 {
                    out.rgb[k][o] = (acc[k] / sw + 0.5).floor().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    out
}

/// Write a masked 3-band RGB GeoTIFF the way `gdal_translate -b 1 -b 2 -b 3 -mask 4` followed by
/// `gdaladdo -r average <factors>` would, but in-process: EPSG:3857, pixel-interleaved ZSTD
/// (Predictor 2) tiles, a 1-bit Deflate internal transparency mask, and internal overviews
/// (`factors`, each from the previous level, sizes `ceil(w/f)`), each with its own mask overview.
/// IFD order as GDAL writes it: full image, full mask, image overviews, mask overviews.
/// `bsq` = `[R | G | B | A]` planes (A > 0 = valid); `extent` = `[minx, miny, maxx, maxy]`.
pub fn write_rgb_mask_overviews_geotiff(path: &Path, w: usize, h: usize, bsq: &[u8], extent: [f64; 4], factors: &[usize]) -> Result<()> {
    use rayon::prelude::*;
    use std::io::{Read, Write};

    anyhow::ensure!(w > 0 && h > 0, "empty GeoTIFF dimensions {w}x{h}");
    let n = w * h;
    anyhow::ensure!(bsq.len() >= 4 * n, "short BSQ RGBA buffer for {w}x{h}");
    let rx = (extent[2] - extent[0]) / w as f64;
    let ry = (extent[3] - extent[1]) / h as f64;
    anyhow::ensure!(rx > 0.0 && ry > 0.0, "invalid extent {extent:?}");

    let base = MaskedLevel {
        w,
        h,
        rgb: [bsq[..n].to_vec(), bsq[n..2 * n].to_vec(), bsq[2 * n..3 * n].to_vec()],
        alpha: bsq[3 * n..4 * n].iter().map(|&a| if a > 0 { 255 } else { 0 }).collect(),
    };
    let mut levels = vec![base];
    for &f in factors {
        let (dw, dh) = (w.div_ceil(f).max(1), h.div_ceil(f).max(1));
        let next = downsample_masked(levels.last().unwrap(), dw, dh);
        levels.push(next);
    }

    /// (tag, TIFF type, count, little-endian value bytes)
    type Ent = (u16, u16, u32, Vec<u8>);
    fn short(tag: u16, v: u16) -> Ent {
        (tag, 3, 1, v.to_le_bytes().to_vec())
    }
    fn long(tag: u16, v: u32) -> Ent {
        (tag, 4, 1, v.to_le_bytes().to_vec())
    }
    fn longs(tag: u16, vals: &[u32]) -> Ent {
        (tag, 4, vals.len() as u32, vals.iter().flat_map(|v| v.to_le_bytes()).collect())
    }
    fn doubles(tag: u16, vals: &[f64]) -> Ent {
        (tag, 12, vals.len() as u32, vals.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    // Compressed tiles of one level: (image tiles, mask tiles, tile size).
    #[allow(clippy::type_complexity)]
    let encode = |lv: &MaskedLevel, tile: usize| -> Result<(Vec<Vec<u8>>, Vec<Vec<u8>>)> {
        let (tx, ty) = (lv.w.div_ceil(tile), lv.h.div_ceil(tile));
        let rb = tile * 3;
        let rbits = tile / 8;
        let enc: Vec<(Vec<u8>, Vec<u8>)> = (0..tx * ty)
            .into_par_iter()
            .map(|t| -> Result<(Vec<u8>, Vec<u8>)> {
                let (x0, y0) = ((t % tx) * tile, (t / tx) * tile);
                let (dw, dh) = ((lv.w - x0).min(tile), (lv.h - y0).min(tile));
                let mut img = vec![0u8; tile * rb];
                let mut bits = vec![0u8; tile * rbits];
                for ly in 0..dh {
                    let si = (y0 + ly) * lv.w + x0;
                    let dst = &mut img[ly * rb..ly * rb + dw * 3];
                    for (lx, px) in dst.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        px[0] = lv.rgb[0][si + lx];
                        px[1] = lv.rgb[1][si + lx];
                        px[2] = lv.rgb[2][si + lx];
                        if lv.alpha[si + lx] != 0 {
                            bits[ly * rbits + lx / 8] |= 0x80 >> (lx % 8);
                        }
                    }
                    let row = &mut img[ly * rb..(ly + 1) * rb];
                    for i in (3..rb).rev() {
                        row[i] = row[i].wrapping_sub(row[i - 3]);
                    }
                }
                let mut z = flate2::read::ZlibEncoder::new(&bits[..], flate2::Compression::new(6));
                let mut mask = Vec::new();
                z.read_to_end(&mut mask)?;
                Ok((zstd::bulk::compress(&img, 3)?, mask))
            })
            .collect::<Result<_>>()?;
        Ok(enc.into_iter().unzip())
    };

    // Build every IFD: (entries, tile payloads).
    let mut ifds: Vec<(Vec<Ent>, Vec<Vec<u8>>)> = Vec::new();
    let mut mask_ifds: Vec<(Vec<Ent>, Vec<Vec<u8>>)> = Vec::new();
    for (i, lv) in levels.iter().enumerate() {
        let tile = if i == 0 { 256 } else { 128 };
        let (img_tiles, mask_tiles) = encode(lv, tile)?;
        let mut e: Vec<Ent> = Vec::new();
        if i > 0 {
            e.push(long(254, 1));
        }
        e.push(long(256, lv.w as u32));
        e.push(long(257, lv.h as u32));
        e.push((258, 3, 3, [8u16, 8, 8].iter().flat_map(|v| v.to_le_bytes()).collect()));
        e.push(short(259, 50000));
        e.push(short(262, 2));
        e.push(short(277, 3));
        e.push(short(284, 1));
        e.push(short(317, 2));
        e.push(long(322, tile as u32));
        e.push(long(323, tile as u32));
        e.push(longs(324, &vec![0; img_tiles.len()]));
        e.push(longs(325, &vec![0; img_tiles.len()]));
        e.push(short(339, 1));
        if i == 0 {
            e.push(doubles(33550, &[rx, ry, 0.0]));
            e.push(doubles(33922, &[0.0, 0.0, 0.0, extent[0], extent[3], 0.0]));
            e.push((34735, 3, 16, [1u16, 1, 0, 3, 1024, 0, 1, 1, 1025, 0, 1, 1, 3072, 0, 1, 3857].iter().flat_map(|v| v.to_le_bytes()).collect()));
        }
        let mut m: Vec<Ent> = vec![long(254, if i == 0 { 4 } else { 5 }), long(256, lv.w as u32), long(257, lv.h as u32), short(258, 1), short(259, 8), short(262, 4), short(277, 1), short(284, 1)];
        m.push(long(322, tile as u32));
        m.push(long(323, tile as u32));
        m.push(longs(324, &vec![0; mask_tiles.len()]));
        m.push(longs(325, &vec![0; mask_tiles.len()]));
        ifds.push((e, img_tiles));
        mask_ifds.push((m, mask_tiles));
    }
    // GDAL order: full image, full mask, image overviews, mask overviews.
    let mut order: Vec<(Vec<Ent>, Vec<Vec<u8>>)> = Vec::new();
    let mut ifds = ifds.into_iter();
    let mut mask_ifds = mask_ifds.into_iter();
    order.push(ifds.next().unwrap());
    order.push(mask_ifds.next().unwrap());
    order.extend(ifds);
    order.extend(mask_ifds);

    let mut buf: Vec<u8> = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
    let last = order.len() - 1;
    for (k, (mut ents, tiles)) in order.into_iter().enumerate() {
        ents.sort_by_key(|e| e.0);
        let ifd_start = buf.len();
        anyhow::ensure!(ifd_start.is_multiple_of(2), "odd IFD offset");
        let table = 2 + 12 * ents.len() + 4;
        // external values (> 4 bytes), 8-aligned, after the table; tile payloads after those
        let mut cursor = ifd_start + table;
        let mut ext_pos: Vec<Option<usize>> = Vec::new();
        for e in &ents {
            if e.3.len() > 4 {
                cursor = cursor.div_ceil(8) * 8;
                ext_pos.push(Some(cursor));
                cursor += e.3.len();
            } else {
                ext_pos.push(None);
            }
        }
        let mut tile_pos = cursor;
        let mut offs: Vec<u32> = Vec::with_capacity(tiles.len());
        let mut cnts: Vec<u32> = Vec::with_capacity(tiles.len());
        for t in &tiles {
            offs.push(u32::try_from(tile_pos).context("patch exceeds ClassicTIFF 4GB")?);
            cnts.push(t.len() as u32);
            tile_pos += t.len();
        }
        for e in ents.iter_mut() {
            match e.0 {
                324 => e.3 = offs.iter().flat_map(|v| v.to_le_bytes()).collect(),
                325 => e.3 = cnts.iter().flat_map(|v| v.to_le_bytes()).collect(),
                _ => {}
            }
        }
        buf.extend_from_slice(&(ents.len() as u16).to_le_bytes());
        for (e, pos) in ents.iter().zip(&ext_pos) {
            buf.extend_from_slice(&e.0.to_le_bytes());
            buf.extend_from_slice(&e.1.to_le_bytes());
            buf.extend_from_slice(&e.2.to_le_bytes());
            match pos {
                Some(p) => buf.extend_from_slice(&(*p as u32).to_le_bytes()),
                None => {
                    let mut v = e.3.clone();
                    v.resize(4, 0);
                    buf.extend_from_slice(&v);
                }
            }
        }
        let next = if k == last { 0u32 } else { u32::try_from(tile_pos.div_ceil(2) * 2)? };
        buf.extend_from_slice(&next.to_le_bytes());
        for (e, pos) in ents.iter().zip(&ext_pos) {
            if let Some(p) = pos {
                buf.resize(*p, 0);
                buf.extend_from_slice(&e.3);
            }
        }
        for t in &tiles {
            buf.extend_from_slice(t);
        }
        if !buf.len().is_multiple_of(2) {
            buf.push(0);
        }
    }
    let mut f = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    f.write_all(&buf)?;
    f.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tiff::encoder::colortype::{Gray8, RGBA8};
    use tiff::encoder::TiffEncoder;

    #[test]
    fn roundtrip_rgba_and_window_and_band() {
        let dir = tempfile::tempdir().unwrap();
        let rgba_path = dir.path().join("rgba.tif");
        let w = 6u32;
        let h = 4u32;
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                pixels.push((x * 10 + y) as u8);
                pixels.push((100 + x + y * 5) as u8);
                pixels.push((200 + x) as u8);
                pixels.push(if x < 3 { 255 } else { 0 });
            }
        }
        {
            let mut buf = Cursor::new(Vec::new());
            let mut enc = TiffEncoder::new(&mut buf).unwrap();
            enc.write_image::<RGBA8>(w, h, &pixels).unwrap();
            std::fs::write(&rgba_path, buf.into_inner()).unwrap();
        }

        let (dw, dh, bsq) = read_rgba_bsq(&rgba_path).unwrap();
        assert_eq!((dw, dh), (6, 4));
        let n = 24;
        assert_eq!(bsq[0], 0);
        assert_eq!(bsq[n + (2 * 6 + 3)], (100 + 3 + 2 * 5) as u8);
        assert_eq!(bsq[3 * n + 2], 255);
        assert_eq!(bsq[3 * n + 3], 0);

        let win = read_rgba_window_bsq(&rgba_path, 2, 1, 3, 2).unwrap();
        assert_eq!(win.len(), 4 * 3 * 2);
        // Window (0,0) -> image (2,1): R = 2*10+1 = 21, A = 255
        assert_eq!(win[0], 21);
        assert_eq!(win[3 * 6], 255);
        // Window (1,1) -> image (3,2): R = 3*10+2 = 32, A = 0
        assert_eq!(win[3 + 1], 32);
        assert_eq!(win[3 * 6 + 4], 0);

        let (_bw, _bh, band2) = read_band_u8(&rgba_path, 2).unwrap();
        assert_eq!(band2[2 * 6 + 3], (100 + 3 + 2 * 5) as u8);

        let gray_path = dir.path().join("gray.tif");
        {
            let mut buf = Cursor::new(Vec::new());
            let mut enc = TiffEncoder::new(&mut buf).unwrap();
            let gpx: Vec<u8> = (0u8..12).collect();
            enc.write_image::<Gray8>(4, 3, &gpx).unwrap();
            std::fs::write(&gray_path, buf.into_inner()).unwrap();
        }
        let (gw, gh, gband) = read_band_u8(&gray_path, 1).unwrap();
        assert_eq!((gw, gh), (4, 3));
        assert_eq!(gband, (0u8..12).collect::<Vec<_>>());
    }

    #[test]
    fn sample_rgb_window_skips_black_and_border() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rgb_sample.tif");
        let (w, h) = (10u32, 10u32);
        let mut pixels = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                if (2..8).contains(&x) && (2..8).contains(&y) {
                    pixels.extend_from_slice(&[250, 240, 230]);
                } else {
                    pixels.extend_from_slice(&[0, 0, 0]);
                }
            }
        }
        let mut buf = Cursor::new(Vec::new());
        let mut enc = TiffEncoder::new(&mut buf).unwrap();
        enc.write_image::<tiff::encoder::colortype::RGB8>(w, h, &pixels).unwrap();
        std::fs::write(&path, buf.into_inner()).unwrap();

        let px = sample_rgb_window_u8(&path, 0.7, 6).unwrap();
        assert!(!px.is_empty());
        assert!(px.iter().all(|&p| p == [250, 240, 230]));
    }

    #[test]
    fn geotiff_bounds_matches_tags() {
        use tiff::encoder::TiffEncoder;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("geo.tif");
        let (w, h) = (8u32, 6u32);
        let pixels = vec![200u8; (w * h * 4) as usize];
        let mut buf = Cursor::new(Vec::new());
        {
            let mut enc = TiffEncoder::new(&mut buf).unwrap();
            let mut img = enc.new_image::<RGBA8>(w, h).unwrap();
            img.encoder().write_tag(Tag::ModelPixelScaleTag, &[2.5_f64, 2.5_f64, 0.0][..]).unwrap();
            img.encoder().write_tag(Tag::ModelTiepointTag, &[0.0_f64, 0.0, 0.0, 100.0, 200.0, 0.0][..]).unwrap();
            img.write_data(&pixels).unwrap();
        }
        std::fs::write(&path, buf.into_inner()).unwrap();
        let (rw, rh, ext) = read_geotiff_bounds(&path).unwrap();
        assert_eq!((rw, rh), (8, 6));
        assert_eq!(ext, [100.0, 200.0 - 15.0, 100.0 + 20.0, 200.0]);
    }

    #[test]
    fn sparse_band_reads_requested_box_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sparse.tif");
        let (w, h) = (12u32, 12u32);
        let mut pixels = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                pixels.push((x * 5 + y) as u8);
                pixels.push((100 + x + y) as u8);
                pixels.push(50);
            }
        }
        let mut buf = Cursor::new(Vec::new());
        let mut enc = TiffEncoder::new(&mut buf).unwrap();
        enc.write_image::<tiff::encoder::colortype::RGB8>(w, h, &pixels).unwrap();
        std::fs::write(&path, buf.into_inner()).unwrap();

        let sp = read_band_boxes_u8(&path, 2, &[(3, 4, 6, 7)]).unwrap();
        assert_eq!(sp.at(4, 5), Some((100 + 4 + 5) as u8));
        assert_eq!(sp.at(5, 6), Some((100 + 5 + 6) as u8));
    }

    #[test]
    fn padded_alpha_and_bsq_with_bounds_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pad.tif");
        let (w, h) = (4u32, 3u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for i in 0..(w * h) as usize {
            pixels[i * 4] = (10 + i) as u8;
            pixels[i * 4 + 1] = 20;
            pixels[i * 4 + 2] = 30;
            pixels[i * 4 + 3] = if i % 2 == 0 { 255 } else { 128 };
        }
        {
            use tiff::encoder::colortype::RGBA8;
            use tiff::encoder::TiffEncoder;
            let f = File::create(&path).unwrap();
            let mut enc = TiffEncoder::new(std::io::BufWriter::new(f)).unwrap();
            let mut img = enc.new_image::<RGBA8>(w, h).unwrap();
            img.encoder().write_tag(Tag::ExtraSamples, &[2u16][..]).unwrap();
            img.encoder().write_tag(Tag::ModelPixelScaleTag, &[2.0_f64, 2.0_f64, 0.0][..]).unwrap();
            img.encoder().write_tag(Tag::ModelTiepointTag, &[0.0_f64, 0.0, 0.0, 100.0, 200.0, 0.0][..]).unwrap();
            img.write_data(&pixels).unwrap();
        }
        let (rw, rh, ext, bsq) = read_rgba_bsq_and_bounds(&path).unwrap();
        assert_eq!((rw, rh), (4, 3));
        assert_eq!(ext, [100.0, 194.0, 108.0, 200.0]);
        assert_eq!(bsq[0], 10);

        let alpha = read_alpha_window_padded(&path, -1, -1, 4, 3).unwrap();
        assert_eq!(alpha.len(), 12);
        assert_eq!(alpha[0], 0); // (-1, -1) padded
        assert_eq!(alpha[5], 255); // (0, 0)
        assert_eq!(alpha[6], 128); // (1, 0)
    }

    #[test]
    fn full_grid_sample_and_inplace_rgba_transform() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inplace.tif");
        let (w, h) = (8u32, 6u32);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let alpha = if x == 0 && y == 0 { 0 } else { 255 };
                pixels.extend_from_slice(&[200, 150, 100, alpha]);
            }
        }
        let mut buf = Cursor::new(Vec::new());
        {
            let mut enc = TiffEncoder::new(&mut buf).unwrap();
            let mut img = enc.new_image::<RGBA8>(w, h).unwrap();
            img.encoder().write_tag(Tag::ModelPixelScaleTag, &[2.0_f64, 2.0_f64, 0.0][..]).unwrap();
            img.write_data(&pixels).unwrap();
        }
        std::fs::write(&path, buf.into_inner()).unwrap();

        let (gw, gh, grid) = sample_rgb_full_grid_u8(&path, 8).unwrap();
        assert_eq!((gw, gh), (8, 6));
        assert_eq!(grid[0], [200, 150, 100]);

        transform_uncompressed_rgba_tif(&path, |u, _v, rgb| {
            let add = if u >= 0.0 { 10 } else { 0 };
            [rgb[0] + add, rgb[1], rgb[2]]
        })
        .unwrap();

        let (dw, dh, bsq) = read_rgba_bsq(&path).unwrap();
        assert_eq!((dw, dh), (8, 6));
        // transparent pixel at (0,0) untouched
        assert_eq!(bsq[0], 200);
        // right-side opaque pixel transformed
        assert_eq!(bsq[7], 210);
        // GeoTIFF tag preserved
        let f = File::open(&path).unwrap();
        let mut dec = Decoder::new(BufReader::new(f)).unwrap();
        assert_eq!(dec.get_tag_f64_vec(Tag::ModelPixelScaleTag).unwrap(), vec![2.0, 2.0, 0.0]);
    }

    #[test]
    fn write_rgba_bsq_geotiff_roundtrips_with_georef_and_gdal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("patch.tif");
        let (w, h) = (10usize, 8usize);
        let n = w * h;
        let mut bsq = vec![0u8; 4 * n];
        for i in 0..n {
            bsq[i] = (i % 255) as u8;
            bsq[n + i] = 120;
            bsq[2 * n + i] = 200;
            bsq[3 * n + i] = if i % 2 == 0 { 255 } else { 0 };
        }
        let extent = [-7900000.0, 5600000.0, -7899950.0, 5600040.0];
        write_rgba_bsq_geotiff(&path, w, h, &bsq, extent).unwrap();
        let (rw, rh, ext) = read_geotiff_bounds(&path).unwrap();
        assert_eq!((rw, rh), (10, 8));
        assert_eq!(ext, extent);
        let (dw, dh, back) = read_rgba_bsq(&path).unwrap();
        assert_eq!((dw, dh), (10, 8));
        assert_eq!(back, bsq);
        if let Ok(gdal) = crate::Gdal::detect() {
            let info = gdal.info_json(&path).unwrap();
            let bands = info["bands"].as_array().unwrap();
            assert_eq!(bands.len(), 4);
            assert_eq!(bands[3]["colorInterpretation"].as_str(), Some("Alpha"));
        }
    }

    /// Micro-benchmark: `cargo test -p histopo-core --release bench_zstd_levels -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_zstd_levels() {
        const TILE: usize = 256;
        let row_bytes = TILE * 4;
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut tiles: Vec<Vec<u8>> = Vec::new();
        for t in 0..256usize {
            let mut tile = vec![0u8; TILE * row_bytes];
            let wood = t % 3 == 0;
            for y in 0..TILE {
                for x in 0..TILE {
                    let mut px = [255u8, 255, 255, 255];
                    // woodland patches (blob-ish via low-frequency test)
                    if wood && ((x / 40 + y / 56) % 3 != 1) {
                        px = [236, 245, 233, 255];
                    }
                    // thin dark contour/road lines
                    if (y * 7 + x * 3 + t * 5) % 61 < 2 || (x + 13 * t) % 97 == 0 {
                        px = [35, 31, 32, 255];
                    }
                    for v in px.iter_mut().take(3) {
                        let n = (rnd() % 7) as i32 - 3;
                        *v = (*v as i32 + n).clamp(0, 255) as u8;
                    }
                    tile[y * row_bytes + x * 4..y * row_bytes + x * 4 + 4].copy_from_slice(&px);
                }
                let row = &mut tile[y * row_bytes..(y + 1) * row_bytes];
                for i in (4..row_bytes).rev() {
                    row[i] = row[i].wrapping_sub(row[i - 4]);
                }
            }
            tiles.push(tile);
        }
        let raw: usize = tiles.iter().map(Vec::len).sum();
        println!("level  MB/s   ratio  size_vs_L3");
        let mut base = 0usize;
        for level in [3, 1, 2, 3] {
            let t0 = std::time::Instant::now();
            let mut total = 0usize;
            for _ in 0..3 {
                total = tiles.iter().map(|t| zstd::bulk::compress(t, level).unwrap().len()).sum();
            }
            let secs = t0.elapsed().as_secs_f64() / 3.0;
            if level == 3 && base == 0 {
                base = total;
                continue; // warm-up pass
            }
            println!("{level:>5} {:>6.0} {:>6.2} {:>8.3}", raw as f64 / 1e6 / secs, raw as f64 / total as f64, total as f64 / base as f64);
        }
    }

    #[test]
    fn write_tiled_zstd_roundtrips_with_gdal_and_tiff() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tiled_zstd.tif");
        let (w, h) = (300usize, 280usize); // crosses 256x256 tile boundary (2x2 tiles, partial right/bottom)
        let n = w * h;
        let mut bsq = vec![0u8; 4 * n];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                bsq[i] = ((x * 3 + y) % 256) as u8;
                bsq[n + i] = ((x + y * 5) % 256) as u8;
                bsq[2 * n + i] = ((x ^ y) % 256) as u8;
                bsq[3 * n + i] = if x >= 4 && y >= 3 { 255 } else { 0 };
            }
        }
        let extent = [-8000000.0, 5000000.0, -7999400.0, 5000560.0];
        write_rgba_bsq_tiled_zstd_geotiff(&path, w, h, &bsq, extent).unwrap();
        let (dw, dh, ext, back) = read_rgba_bsq_and_bounds(&path).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(ext, extent);
        assert_eq!(back, bsq);
        let alpha_win = read_alpha_window_padded(&path, -1, 0, 6, 4).unwrap();
        assert_eq!(alpha_win[0], 0);
        assert_eq!(alpha_win[3 * 6 + 5], 255); // image (4, 3) -> 255
        if let Ok(gdal) = crate::Gdal::detect() {
            let info = gdal.info_json(&path).unwrap();
            assert_eq!(info["bands"].as_array().unwrap().len(), 4);
            assert_eq!(info["bands"][0]["block"][0].as_u64(), Some(256));
            assert_eq!(info["metadata"]["IMAGE_STRUCTURE"]["COMPRESSION"].as_str(), Some("ZSTD"));
        }
    }

    #[test]
    fn ycbcr_jpeg_tiff_direct_decode_matches_rgb() {
        let Ok(gdal) = crate::Gdal::detect() else { return };
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("rgb.tif");
        let jpg = dir.path().join("ycbcr.tif");
        let (w, h) = (64usize, 64usize);
        let mut bsq = vec![0u8; 4 * w * h];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                // Green interior, white collar outside 8 px
                let inner = (8..56).contains(&x) && (8..56).contains(&y);
                bsq[i] = if inner { 60 } else { 250 };
                bsq[w * h + i] = if inner { 210 } else { 250 };
                bsq[2 * w * h + i] = if inner { 70 } else { 250 };
                bsq[3 * w * h + i] = 255;
            }
        }
        write_rgba_bsq_geotiff(&raw, w, h, &bsq, [-85.75, 36.125, -85.625, 36.25]).unwrap();
        gdal.run(
            "gdal_translate",
            &[
                "-q".as_ref(),
                "-b".as_ref(),
                "1".as_ref(),
                "-b".as_ref(),
                "2".as_ref(),
                "-b".as_ref(),
                "3".as_ref(),
                "-co".as_ref(),
                "COMPRESS=JPEG".as_ref(),
                "-co".as_ref(),
                "PHOTOMETRIC=YCBCR".as_ref(),
                "-co".as_ref(),
                "TILED=YES".as_ref(),
                raw.as_os_str(),
                jpg.as_os_str(),
            ],
        )
        .unwrap();

        let (gw, gh, grid) = sample_rgb_full_grid_u8(&jpg, 64).unwrap();
        assert_eq!((gw, gh), (64, 64));
        let mid = grid[32 * 64 + 32];
        assert!(mid[1] > mid[0] + 80 && mid[1] > mid[2] + 80, "expected green center, got {mid:?}");
        let sp = read_band_boxes_u8(&jpg, 2, &[(0, 0, 8, 8), (28, 28, 36, 36)]).unwrap();
        assert!(sp.at(2, 2).unwrap() > 235);
        assert!(sp.at(32, 32).unwrap() > 180);
    }
}

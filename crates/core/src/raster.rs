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

fn samples_per_pixel(ct: ColorType) -> Result<usize> {
    match ct {
        ColorType::Gray(8) => Ok(1),
        ColorType::RGB(8) => Ok(3),
        ColorType::RGBA(8) => Ok(4),
        other => bail!("unsupported TIFF color type for direct decode: {other:?}"),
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
    let (w, h) = dec.dimensions()?;
    if dec.colortype()? != ColorType::RGBA(8) {
        bail!("{} is not 8-bit RGBA", path.display());
    }
    check_chunky(&mut dec)?;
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

/// Read one 1-based band of an 8-bit Gray/RGB/RGBA TIFF directly in Rust.
pub fn read_band_u8(path: &Path, band_1based: usize) -> Result<(usize, usize, Vec<u8>)> {
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut dec = Decoder::new(BufReader::new(f)).with_context(|| format!("TIFF header {}", path.display()))?;
    let (w, h) = dec.dimensions()?;
    let spp = samples_per_pixel(dec.colortype()?)?;
    anyhow::ensure!(band_1based >= 1 && band_1based <= spp, "band {band_1based} out of range {spp}");
    check_chunky(&mut dec)?;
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
    let out: Vec<u8> = raw[..spp * n].chunks_exact(spp).map(|px| px[ch]).collect();
    Ok((w, h, out))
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
}

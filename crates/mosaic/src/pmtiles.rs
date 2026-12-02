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

    if let Some(p) = pmtiles.parent() {
        std::fs::create_dir_all(p)?;
    }
    let out_parent = pmtiles.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let mut blob_spool = BufWriter::with_capacity(256 * 1024, tempfile::NamedTempFile::new_in(out_parent)?);
    let mut seen: HashMap<[u8; 32], (u64, u32)> = HashMap::new();
    let mut unique_blobs = 0u64;
    let mut data_cursor = 0u64;
    let mut entries: Vec<DirEntry> = Vec::with_capacity(raw_tiles.len());
    let addressed_tiles = raw_tiles.len() as u64;

    for (tile_id, data) in raw_tiles {
        let digest: [u8; 32] = Sha256::digest(&data).into();
        let (offset, length) = if let Some(&cached) = seen.get(&digest) {
            cached
        } else {
            let off = data_cursor;
            let len = data.len() as u32;
            blob_spool.write_all(&data)?;
            data_cursor += data.len() as u64;
            unique_blobs += 1;
            seen.insert(digest, (off, len));
            (off, len)
        };
        if let Some(last) = entries.last_mut() {
            if last.offset == offset && last.length == length && last.tile_id + last.run_length as u64 == tile_id {
                last.run_length += 1;
                continue;
            }
        }
        entries.push(DirEntry { tile_id, offset, length, run_length: 1 });
    }
    let mut blob_file = blob_spool.into_inner().map_err(|e| e.into_error())?;
    std::io::Seek::seek(&mut blob_file, std::io::SeekFrom::Start(0))?;

    let bounds: [f64; 4] = meta
        .get("bounds")
        .and_then(|b| {
            let v: Vec<f64> = b.split(',').filter_map(|p| p.trim().parse::<f64>().ok()).collect();
            (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
        })
        .unwrap_or([-125.5, 24.0, -66.5, 50.0]);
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
    let root_dir = encode_directory(&entries);

    let root_off = 127u64;
    let root_len = root_dir.len() as u64;
    let meta_off = root_off + root_len;
    let meta_len = meta_bytes.len() as u64;
    let leaf_off = meta_off + meta_len;
    let data_off = leaf_off;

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
    put_u64(&mut hdr, 48, 0);
    put_u64(&mut hdr, 56, data_off);
    put_u64(&mut hdr, 64, data_cursor);
    put_u64(&mut hdr, 72, addressed_tiles);
    put_u64(&mut hdr, 80, entries.len() as u64);
    put_u64(&mut hdr, 88, unique_blobs);
    hdr[96] = 1; // clustered = true
    hdr[97] = 1; // internal_compression = None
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
    std::io::copy(&mut blob_file, &mut w)?;
    w.flush()?;
    drop(w);
    drop(blob_file);
    std::fs::rename(&tmp, pmtiles)?;

    Ok(ExportSummary {
        source: mbtiles.display().to_string(),
        output: pmtiles.display().to_string(),
        format: TileFormat::Pmtiles,
        min_zoom: min_z,
        max_zoom: max_z,
        tiles: addressed_tiles,
        unique_blobs,
        bytes: std::fs::metadata(pmtiles).map(|m| m.len()).unwrap_or(0),
    })
}

/// Export a built COG or combined `.vrt` raster into a standalone `.pmtiles` or `.mbtiles` archive.
pub fn export_raster(gdal: &Gdal, src: &Path, out: &Path, format: TileFormat, layer_name: &str, jpeg_quality: u8) -> Result<ExportSummary> {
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
}

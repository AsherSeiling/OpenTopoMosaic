//! histopo-mosaic: per published (epoch, band) a gdalbuildvrt over the clipped sheets
//! (plan order, bottom -> top) and then a Cloud Optimized GeoTIFF. See docs/specs/mosaic.md.

use anyhow::{bail, Context, Result};
use histopo_core::geom::zoom_res;
use histopo_core::hash::hash_json;
use histopo_core::report::{read_json, write_json};
use histopo_core::{ClippedSheet, Config, Gdal, Layout, Plan, Quarantine};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Bump when the build recipe changes so old COGs are rebuilt.
pub const MOSAIC_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerMosaic {
    pub epoch: String,
    pub band: String,
    /// "built" | "reused" | "skipped_policy" | "empty"
    pub status: String,
    pub sheets_used: Vec<u64>,
    /// Quarantined or no sidecar.
    pub sheets_dropped: Vec<u64>,
    pub vrt: Option<String>,
    pub cog: Option<String>,
    pub zoom: Option<u8>,
    pub bytes: u64,
    pub seconds: f64,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MosaicReport {
    pub layers: Vec<LayerMosaic>,
    pub built: usize,
    pub reused: usize,
    pub seconds: f64,
}

#[derive(Serialize, Deserialize)]
struct CogSidecar {
    hash: String,
}

fn cog_sidecar_path(cog: &Path) -> PathBuf {
    let mut s = cog.as_os_str().to_owned();
    s.push(".json");
    PathBuf::from(s)
}

fn remove_stale(cog: &Path) {
    let _ = std::fs::remove_file(cog);
    let _ = std::fs::remove_file(cog_sidecar_path(cog));
}

fn layer_hash(cfg: &Config, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> String {
    let items: Vec<(u64, &str, u8)> = sheets.iter().map(|s| (s.scan_id, s.hash.as_str(), s.zoom)).collect();
    hash_json(&(MOSAIC_VERSION, epoch, band, items, cfg.mosaic.jpeg_quality))
}

fn common_zoom(sheets: &[ClippedSheet]) -> Result<u8> {
    let first = sheets.first().context("no sheets")?;
    if let Some(s) = sheets.iter().find(|s| s.zoom != first.zoom) {
        bail!("mixed zoom levels in one layer: sheet {} is z{}, sheet {} is z{}", first.scan_id, first.zoom, s.scan_id, s.zoom);
    }
    Ok(first.zoom)
}

/// Build one layer from an explicit ordered list of clipped sheets (bottom -> top).
pub fn build_layer(gdal: &Gdal, cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> Result<(PathBuf, PathBuf)> {
    let zoom = common_zoom(sheets)?;
    let res = zoom_res(zoom);
    let vrt_dir = layout.vrt_dir();
    std::fs::create_dir_all(&vrt_dir)?;
    let vrt = layout.vrt_path(epoch, band);
    let list = vrt_dir.join(format!("{epoch}_{band}.txt"));
    let mut text = String::new();
    for s in sheets {
        text.push_str(&s.path);
        text.push('\n');
    }
    std::fs::write(&list, text)?;

    let res_s = format!("{res}");
    gdal.run(
        "gdalbuildvrt",
        &[
            "-q".as_ref(),
            "-overwrite".as_ref(),
            "-input_file_list".as_ref(),
            list.as_os_str(),
            "-tr".as_ref(),
            res_s.as_ref(),
            res_s.as_ref(),
            "-tap".as_ref(),
            "-r".as_ref(),
            "nearest".as_ref(),
            vrt.as_os_str(),
        ],
    )
    .with_context(|| format!("gdalbuildvrt for {epoch}/{band}"))?;

    let cog = layout.cog_path(epoch, band);
    if let Some(d) = cog.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = {
        let mut s = cog.as_os_str().to_owned();
        s.push(".tmp.tif");
        PathBuf::from(s)
    };
    let _ = std::fs::remove_file(&tmp);
    let opts = [
        "-q".to_string(),
        "-of".into(),
        "COG".into(),
        "-co".into(),
        "TILING_SCHEME=GoogleMapsCompatible".into(),
        "-co".into(),
        format!("ZOOM_LEVEL={zoom}"),
        "-co".into(),
        "COMPRESS=JPEG".into(),
        "-co".into(),
        format!("QUALITY={}", cfg.mosaic.jpeg_quality),
        "-co".into(),
        "RESAMPLING=NEAREST".into(),
        "-co".into(),
        "OVERVIEW_RESAMPLING=AVERAGE".into(),
        "-co".into(),
        "NUM_THREADS=ALL_CPUS".into(),
        "-co".into(),
        "BIGTIFF=IF_SAFER".into(),
    ];
    let mut args: Vec<std::ffi::OsString> = opts.iter().map(Into::into).collect();
    args.push(vrt.as_os_str().to_owned());
    args.push(tmp.as_os_str().to_owned());
    if let Err(e) = gdal.run("gdal_translate", &args) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("gdal_translate COG for {epoch}/{band}"));
    }
    std::fs::rename(&tmp, &cog)?;
    write_json(&cog_sidecar_path(&cog), &CogSidecar { hash: layer_hash(cfg, epoch, band, sheets) })?;
    Ok((vrt, cog))
}

pub fn run_mosaic(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, resume: bool) -> Result<MosaicReport> {
    let t0 = Instant::now();
    let quarantine = Quarantine::load(layout);
    let mut layers = Vec::new();
    let (mut built, mut reused) = (0usize, 0usize);

    for pl in &plan.layers {
        let lt = Instant::now();
        let cog = layout.cog_path(&pl.epoch, &pl.band);
        let mut rec = LayerMosaic {
            epoch: pl.epoch.clone(),
            band: pl.band.clone(),
            status: String::new(),
            sheets_used: vec![],
            sheets_dropped: vec![],
            vrt: None,
            cog: None,
            zoom: None,
            bytes: 0,
            seconds: 0.0,
            hash: String::new(),
        };
        if !pl.publish {
            remove_stale(&cog);
            rec.status = "skipped_policy".into();
            layers.push(rec);
            continue;
        }
        let mut sources = Vec::new();
        for &id in &pl.sheets {
            if quarantine.contains(id) {
                rec.sheets_dropped.push(id);
                continue;
            }
            let sidecar: Option<ClippedSheet> = read_json(&layout.clipped_meta(&pl.band, id)).ok();
            match sidecar {
                Some(s) if Path::new(&s.path).exists() => sources.push(s),
                _ => rec.sheets_dropped.push(id),
            }
        }
        if sources.is_empty() {
            remove_stale(&cog);
            rec.status = "empty".into();
            rec.seconds = lt.elapsed().as_secs_f64();
            layers.push(rec);
            continue;
        }
        rec.sheets_used = sources.iter().map(|s| s.scan_id).collect();
        rec.zoom = Some(common_zoom(&sources).with_context(|| format!("layer {}/{}", pl.epoch, pl.band))?);
        rec.hash = layer_hash(cfg, &pl.epoch, &pl.band, &sources);
        let stored: Option<CogSidecar> = read_json(&cog_sidecar_path(&cog)).ok();
        if resume && cog.exists() && stored.is_some_and(|s| s.hash == rec.hash) {
            rec.status = "reused".into();
            reused += 1;
        } else {
            tracing::info!(epoch = %pl.epoch, band = %pl.band, sheets = sources.len(), "building mosaic");
            build_layer(gdal, cfg, layout, &pl.epoch, &pl.band, &sources)?;
            rec.status = "built".into();
            built += 1;
        }
        rec.vrt = layout.vrt_path(&pl.epoch, &pl.band).exists().then(|| layout.vrt_path(&pl.epoch, &pl.band).display().to_string());
        rec.cog = Some(cog.display().to_string());
        rec.bytes = std::fs::metadata(&cog).map(|m| m.len()).unwrap_or(0);
        rec.seconds = lt.elapsed().as_secs_f64();
        layers.push(rec);
    }
    Ok(MosaicReport { layers, built, reused, seconds: t0.elapsed().as_secs_f64() })
}

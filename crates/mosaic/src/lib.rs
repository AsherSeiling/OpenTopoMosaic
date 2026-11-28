//! histopo-mosaic: per published (epoch, band) a gdalbuildvrt over the clipped sheets
//! (plan order, bottom -> top) and then a Cloud Optimized GeoTIFF. See docs/specs/mosaic.md.

use anyhow::{bail, Context, Result};
use histopo_core::geom::zoom_res;
use histopo_core::hash::hash_json;
use histopo_core::report::{read_json, write_json};
use histopo_core::{ClippedSheet, Config, Gdal, Layout, Plan, Quarantine, Sheet};
use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub mod color;
pub mod combine;
pub mod grid;
pub mod seams;

/// Bump when the build recipe changes so old COGs are rebuilt.
pub const MOSAIC_VERSION: u32 = 6;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerMosaic {
    pub epoch: String,
    pub band: String,
    /// "built" | "reused" | "skipped_policy" | "empty" | "needs_restore" (must be rebuilt but
    /// some of its clipped sheets were pruned; the old COG is kept)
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
    /// Pruned sheets that must be re-fetched and re-clipped before their layers can be rebuilt.
    #[serde(default)]
    pub needs_restore: Vec<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PruneReport {
    pub sheets: usize,
    pub bytes: u64,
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
    let col = cfg.mosaic.color.enabled.then_some((color::COLOR_VERSION, &cfg.mosaic.color));
    let grid = cfg.mosaic.remove_grid.then_some(grid::GRID_VERSION);
    hash_json(&(MOSAIC_VERSION, epoch, band, items, cfg.mosaic.jpeg_quality, col, cfg.mosaic.seam_fix_px, grid))
}

fn common_zoom(sheets: &[ClippedSheet]) -> Result<u8> {
    let first = sheets.first().context("no sheets")?;
    if let Some(s) = sheets.iter().find(|s| s.zoom != first.zoom) {
        bail!("mixed zoom levels in one layer: sheet {} is z{}, sheet {} is z{}", first.scan_id, first.zoom, s.scan_id, s.zoom);
    }
    Ok(first.zoom)
}

/// Build one layer from an explicit ordered list of clipped sheets (bottom -> top), without
/// seam processing (no sheet metadata).
pub fn build_layer(gdal: &Gdal, cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> Result<(PathBuf, PathBuf)> {
    build_layer_with(gdal, cfg, layout, epoch, band, sheets, &BTreeMap::new())
}

/// Per-layer seam report path.
pub fn seam_report_path(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.report(&format!("seams_{epoch}_{band}"))
}

fn seam_dir(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.vrt_dir().join(format!("seams_{epoch}_{band}"))
}

/// Per-layer grid-line report path.
pub fn grid_report_path(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.report(&format!("grid_{epoch}_{band}"))
}

/// Find and remove printed grid lines on each (colour-matched) sheet; returns patch rasters.
#[allow(clippy::too_many_arguments)]
fn process_grid(gdal: &Gdal, layout: &Layout, epoch: &str, band: &str, srcs: &[PathBuf], sheets: &[ClippedSheet], meta: &BTreeMap<u64, Sheet>) -> Result<Vec<PathBuf>> {
    use rayon::prelude::*;
    let t0 = Instant::now();
    let dir = layout.vrt_dir().join(format!("grid_{epoch}_{band}"));
    let _ = std::fs::remove_dir_all(&dir);
    let results: Vec<grid::SheetGrid> = sheets
        .par_iter()
        .zip(srcs.par_iter())
        .filter_map(|(cs, src)| {
            let sheet = meta.get(&cs.scan_id)?;
            match grid::process(gdal, src, cs, sheet, &dir) {
                Ok(r) => {
                    tracing::debug!(sheet = r.scan_id, lines_expected = r.lines_expected, lines_found = r.lines_found, removed = r.removed, fixed_px = r.fixed_px, "grid");
                    Some(r)
                }
                Err(e) => {
                    tracing::warn!(sheet = cs.scan_id, "grid lines not processed: {e:#}");
                    None
                }
            }
        })
        .collect();
    let removed = results.iter().filter(|r| r.removed).count();
    tracing::info!(epoch, band, sheets = results.len(), removed, seconds = t0.elapsed().as_secs_f64(), "grid lines checked");
    write_json(&grid_report_path(layout, epoch, band), &results)?;
    Ok(results.iter().flat_map(|r| r.lines.iter().filter_map(|l| l.patch.as_ref().map(PathBuf::from))).collect())
}

/// Measure and repair the seams of a built layer VRT; returns the patch rasters.
#[allow(clippy::too_many_arguments)]
fn process_seams(gdal: &Gdal, cfg: &Config, layout: &Layout, epoch: &str, band: &str, vrt: &Path, sheets: &[ClippedSheet], meta: &BTreeMap<u64, Sheet>) -> Result<Vec<PathBuf>> {
    use rayon::prelude::*;
    let t0 = Instant::now();
    let dir = seam_dir(layout, epoch, band);
    let _ = std::fs::remove_dir_all(&dir);
    let ids: Vec<u64> = sheets.iter().map(|s| s.scan_id).collect();
    let located = seams::locate(gdal, meta, &ids)?;
    let info = gdal.info_json(vrt)?;
    let size = (info["size"][0].as_i64().unwrap_or(0), info["size"][1].as_i64().unwrap_or(0));
    let g: Vec<f64> = info["geoTransform"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).collect()).unwrap_or_default();
    anyhow::ensure!(g.len() == 6, "no geotransform for {}", vrt.display());
    let gt = [g[0], g[1], g[2], g[3], g[4], g[5]];
    let results: Vec<seams::Seam> = located
        .par_iter()
        .filter_map(|s| match seams::process(gdal, vrt, size, gt, *s, cfg.mosaic.seam_fix_px, &dir) {
            Ok(r) => {
                tracing::debug!(a = r.a, b = r.b, orient = %r.orient, residue_before = r.residue_before, residue_after = r.residue_after, gap_rows = r.gap_rows, color_step = r.color_step, line_offset_px = r.line_offset_px, "seam");
                Some(r)
            }
            Err(e) => {
                tracing::warn!(a = s.0, b = s.1, "seam not processed: {e:#}");
                None
            }
        })
        .collect();
    tracing::info!(epoch, band, seams = results.len(), seconds = t0.elapsed().as_secs_f64(), "seams measured and repaired");
    write_json(&seam_report_path(layout, epoch, band), &results)?;
    Ok(results.iter().filter_map(|r| r.patch.as_ref().map(PathBuf::from)).collect())
}

/// As `build_layer`; `meta` (plan sheets) enables seam measurement and repair.
#[allow(clippy::too_many_arguments)]
pub fn build_layer_with(gdal: &Gdal, cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet], meta: &BTreeMap<u64, Sheet>) -> Result<(PathBuf, PathBuf)> {
    let zoom = common_zoom(sheets)?;
    let res = zoom_res(zoom);
    let vrt_dir = layout.vrt_dir();
    std::fs::create_dir_all(&vrt_dir)?;
    let vrt = layout.vrt_path(epoch, band);
    let list = vrt_dir.join(format!("{epoch}_{band}.txt"));
    let res_s = format!("{res}");
    let buildvrt = |inputs: &[PathBuf]| -> Result<()> {
        let mut text = String::new();
        for p in inputs {
            text.push_str(&p.display().to_string());
            text.push('\n');
        }
        std::fs::write(&list, text)?;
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
        Ok(())
    };
    let tc = Instant::now();
    let mut inputs = color_inputs(gdal, cfg, layout, epoch, band, sheets)?;
    let color_s = tc.elapsed().as_secs_f64();
    let tg = Instant::now();
    if cfg.mosaic.remove_grid && !meta.is_empty() {
        let patches = process_grid(gdal, layout, epoch, band, &inputs.rendered, sheets, meta)?;
        inputs.rendered.extend(patches.iter().cloned());
        inputs.light.extend(patches);
    }
    let grid_s = tg.elapsed().as_secs_f64();
    buildvrt(&inputs.rendered)?;
    let ts = Instant::now();
    if !meta.is_empty() {
        let patches = process_seams(gdal, cfg, layout, epoch, band, &vrt, sheets, meta)?;
        if !patches.is_empty() {
            inputs.rendered.extend(patches.iter().cloned());
            inputs.light.extend(patches);
            buildvrt(&inputs.rendered)?;
        }
    }
    let seams_s = ts.elapsed().as_secs_f64();
    let tcog = Instant::now();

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
    let cog_s = tcog.elapsed().as_secs_f64();
    write_json(&layout.report(&format!("timing_{epoch}_{band}")), &serde_json::json!({"color_s": color_s, "grid_s": grid_s, "seams_s": seams_s, "cog_s": cog_s, "sheets": sheets.len()}))?;
    write_json(&cog_sidecar_path(&cog), &CogSidecar { hash: layer_hash(cfg, epoch, band, sheets) })?;
    // The kept layer VRT points at the light LUT VRTs; the rendered temp tifs go.
    if inputs.rendered != inputs.light {
        buildvrt(&inputs.light)?;
        for p in inputs.rendered.iter().filter(|p| !inputs.light.contains(p)) {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok((vrt, cog))
}

/// Per-layer colour report path.
pub fn color_report_path(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.report(&format!("color_{epoch}_{band}"))
}

fn color_dir(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.vrt_dir().join(format!("color_{epoch}_{band}"))
}

/// gdalbuildvrt inputs per sheet, in sheet order.
struct Inputs {
    /// For building the COG: colour-matched sheets rendered to temporary tifs (in parallel; a
    /// per-pixel VRT LUT read is ~3x slower than a plain tif read).
    rendered: Vec<PathBuf>,
    /// For the kept layer VRT: the sheet, or its LUT VRT.
    light: Vec<PathBuf>,
}

/// Colour-match the sheets when enabled. Writes reports/color_<epoch>_<band>.json.
fn color_inputs(gdal: &Gdal, cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> Result<Inputs> {
    use rayon::prelude::*;
    let dir = color_dir(layout, epoch, band);
    let _ = std::fs::remove_dir_all(&dir);
    let report = color_report_path(layout, epoch, band);
    if !cfg.mosaic.color.enabled {
        let _ = std::fs::remove_file(&report);
        let plain: Vec<PathBuf> = sheets.iter().map(|s| PathBuf::from(&s.path)).collect();
        return Ok(Inputs { rendered: plain.clone(), light: plain });
    }
    let t0 = Instant::now();
    let tmp = dir.join("samples");
    let measured: Vec<(Option<color::Anchors>, String)> = sheets
        .par_iter()
        .map(|s| match color::sample(gdal, Path::new(&s.path), &tmp) {
            Ok(px) => match color::measure(&px) {
                Some(a) => (Some(a), String::new()),
                None => (None, "no plausible paper colour; left unchanged".into()),
            },
            Err(e) => (None, format!("sampling failed: {e:#}; left unchanged")),
        })
        .collect();
    let _ = std::fs::remove_dir_all(&tmp);
    let all: Vec<&color::Anchors> = measured.iter().filter_map(|m| m.0.as_ref()).collect();
    let target = color::target(&all, &cfg.mosaic.color);
    let mut out = Vec::with_capacity(sheets.len());
    let mut recs = Vec::with_capacity(sheets.len());
    for (s, (anchors, note)) in sheets.iter().zip(measured) {
        let matrix = match (&anchors, &target) {
            (Some(a), Some(t)) => color::matrix(a, t, cfg.mosaic.color.tint_strength),
            _ => None,
        };
        if !note.is_empty() {
            tracing::warn!(sheet = s.scan_id, "colour matching: {note}");
        }
        out.push(color::write_vrt(gdal, s, matrix.as_ref(), &dir)?);
        recs.push(color::SheetColor { scan_id: s.scan_id, anchors, matrix, note });
    }
    write_json(&report, &color::LayerColor { epoch: epoch.into(), band: band.into(), target, sheets: recs })?;
    let rendered: Vec<PathBuf> = out
        .par_iter()
        .map(|p| -> Result<PathBuf> {
            if p.extension().and_then(|e| e.to_str()) != Some("vrt") {
                return Ok(p.clone());
            }
            let tif = p.with_extension("tif");
            let args: Vec<std::ffi::OsString> =
                ["-q", "-co", "COMPRESS=ZSTD", "-co", "TILED=YES", "-co", "BIGTIFF=IF_SAFER"].iter().map(Into::into).chain([p.as_os_str().to_owned(), tif.as_os_str().to_owned()]).collect();
            gdal.run("gdal_translate", &args).with_context(|| format!("rendering {}", p.display()))?;
            Ok(tif)
        })
        .collect::<Result<_>>()?;
    tracing::info!(epoch, band, seconds = t0.elapsed().as_secs_f64(), "colour matching measured and applied");
    Ok(Inputs { rendered, light: out })
}

pub fn run_mosaic(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, resume: bool) -> Result<MosaicReport> {
    let t0 = Instant::now();
    let quarantine = Quarantine::load(layout);
    let mut layers = Vec::new();
    let (mut built, mut reused) = (0usize, 0usize);
    let mut needs_restore: Vec<u64> = Vec::new();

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
                Some(s) if s.pruned || Path::new(&s.path).exists() => sources.push(s),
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
        } else if sources.iter().any(|s| !Path::new(&s.path).exists()) {
            let missing: Vec<u64> = sources.iter().filter(|s| !Path::new(&s.path).exists()).map(|s| s.scan_id).collect();
            tracing::warn!(epoch = %pl.epoch, band = %pl.band, ?missing, "layer must be rebuilt but sheets were pruned");
            needs_restore.extend(missing);
            rec.status = "needs_restore".into();
        } else {
            tracing::info!(epoch = %pl.epoch, band = %pl.band, sheets = sources.len(), "building mosaic");
            build_layer_with(gdal, cfg, layout, &pl.epoch, &pl.band, &sources, &plan.sheets)?;
            rec.status = "built".into();
            built += 1;
        }
        rec.vrt = layout.vrt_path(&pl.epoch, &pl.band).exists().then(|| layout.vrt_path(&pl.epoch, &pl.band).display().to_string());
        rec.cog = Some(cog.display().to_string());
        rec.bytes = std::fs::metadata(&cog).map(|m| m.len()).unwrap_or(0);
        rec.seconds = lt.elapsed().as_secs_f64();
        layers.push(rec);
    }
    needs_restore.sort_unstable();
    needs_restore.dedup();
    remove_unplanned_cogs(layout, plan);
    Ok(MosaicReport { layers, built, reused, seconds: t0.elapsed().as_secs_f64(), needs_restore })
}

/// Pruned sheets that the next mosaic run will need: layers whose COG is missing or stale
/// (a sheet without a sidecar, or a changed layer hash). Call before fetch so they are
/// re-fetched in the same pass instead of a separate restore pass.
pub fn pruned_needed(cfg: &Config, layout: &Layout, plan: &Plan) -> Vec<u64> {
    let quarantine = Quarantine::load(layout);
    let mut out = Vec::new();
    for pl in plan.layers.iter().filter(|l| l.publish) {
        let mut sources = Vec::new();
        let mut complete = true;
        for &id in pl.sheets.iter().filter(|id| !quarantine.contains(**id)) {
            match read_json::<ClippedSheet>(&layout.clipped_meta(&pl.band, id)) {
                Ok(s) => sources.push(s),
                Err(_) => complete = false,
            }
        }
        let cog = layout.cog_path(&pl.epoch, &pl.band);
        let stored: Option<CogSidecar> = read_json(&cog_sidecar_path(&cog)).ok();
        let fresh = complete && cog.exists() && stored.is_some_and(|s| s.hash == layer_hash(cfg, &pl.epoch, &pl.band, &sources));
        if !fresh {
            out.extend(sources.iter().filter(|s| s.pruned && !Path::new(&s.path).exists()).map(|s| s.scan_id));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Delete the clipped GeoTIFFs of every sheet used by a built/reused layer, mark their sidecars
/// `pruned`, and remove the layers' VRTs (which point at them). Quarantined sheets are not in
/// any layer, so they keep their intermediates for review. Call only after a mosaic run with
/// no `needs_restore`.
pub fn prune_clipped(layout: &Layout, report: &MosaicReport) -> Result<PruneReport> {
    let mut out = PruneReport::default();
    let mut done = std::collections::BTreeSet::new();
    for l in report.layers.iter().filter(|l| l.status == "built" || l.status == "reused") {
        for &id in &l.sheets_used {
            if !done.insert(id) {
                continue;
            }
            let meta = layout.clipped_meta(&l.band, id);
            let Ok(mut sc) = read_json::<ClippedSheet>(&meta) else { continue };
            let tif = PathBuf::from(&sc.path);
            if let Ok(m) = std::fs::metadata(&tif) {
                std::fs::remove_file(&tif).with_context(|| format!("removing {}", tif.display()))?;
                out.bytes += m.len();
            }
            if !sc.pruned {
                sc.pruned = true;
                write_json(&meta, &sc)?;
                out.sheets += 1;
            }
        }
        let _ = std::fs::remove_file(layout.vrt_path(&l.epoch, &l.band));
        let _ = std::fs::remove_file(layout.vrt_dir().join(format!("{}_{}.txt", l.epoch, l.band)));
        let _ = std::fs::remove_dir_all(color_dir(layout, &l.epoch, &l.band));
        let _ = std::fs::remove_dir_all(seam_dir(layout, &l.epoch, &l.band));
        let _ = std::fs::remove_dir_all(layout.vrt_dir().join(format!("grid_{}_{}", l.epoch, l.band)));
    }
    Ok(out)
}

/// Delete clipped outputs (tif + sidecar) of sheets no longer in the plan (e.g. after a
/// selection change). Returns the number of sheets and bytes removed.
pub fn remove_orphans(layout: &Layout, plan: &Plan, bands: &[String]) -> Result<PruneReport> {
    let mut out = PruneReport::default();
    for band in bands {
        let Ok(rd) = std::fs::read_dir(layout.clipped_dir(band)) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            let Some(id) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok()) else { continue };
            if plan.sheet_band.get(&id).is_some_and(|b| b == band) {
                continue;
            }
            let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("");
            if ext == "tif" || ext == "json" {
                out.bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
                if ext == "json" {
                    out.sheets += 1;
                }
            }
        }
    }
    Ok(out)
}

/// Remove COGs (and their sidecars) of layers that are no longer in the plan, e.g. after an
/// epoch or band was dropped from the config.
fn remove_unplanned_cogs(layout: &Layout, plan: &Plan) {
    let keep: std::collections::BTreeSet<PathBuf> = plan.layers.iter().map(|l| layout.cog_path(&l.epoch, &l.band)).collect();
    let suffix = format!("_{}.tif", plan.aoi_name);
    let Ok(rd) = std::fs::read_dir(layout.aoi_dir()) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("histopo_") && name.ends_with(&suffix) && !keep.contains(&p) {
            tracing::info!("removing COG of unconfigured layer: {name}");
            remove_stale(&p);
        }
    }
}

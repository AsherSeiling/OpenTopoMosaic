//! histopo-mosaic: per published (epoch, band) a gdalbuildvrt over the clipped sheets
//! (plan order, bottom -> top) and then a Cloud Optimized GeoTIFF. See docs/specs/mosaic.md.

use anyhow::{bail, Context, Result};
use histopo_core::geom::zoom_res;
use histopo_core::hash::hash_json;
use histopo_core::report::{read_json, write_json};
use histopo_core::{color, ClippedSheet, Config, Gdal, Layout, Plan, Quarantine, Sheet};
use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub mod combine;
pub use histopo_core::grid;
pub mod blockharm;
pub mod cog;
pub mod cogwrite;
pub mod harmonize;
pub mod ovrwrite;
pub mod pmtiles;
pub mod seams;

/// Bump when the build recipe changes so old COGs are rebuilt.
/// 14: seams between a gap filler and a primary / another filler are repaired along their coincident
/// neatline stretch (`seams::find_with_fillers`).
pub const MOSAIC_VERSION: u32 = 14;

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

fn layer_hash(cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> String {
    let base = layer_hash_base(cfg, epoch, band, sheets);
    // A cross-block colour field (blockharm) re-composes the layer; absent = the hash is unchanged.
    match blockharm::load_block_field(cfg, layout, epoch, band, sheets) {
        Some(bf) => hash_json(&(base, "block_field", blockharm::BLOCK_HARMONIZE_VERSION, bf.digest)),
        None => base,
    }
}

fn layer_hash_base(cfg: &Config, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> String {
    let items: Vec<(u64, &str, u8)> = sheets.iter().map(|s| (s.scan_id, s.hash.as_str(), s.zoom)).collect();
    let grid = cfg.mosaic.remove_grid.then_some(grid::GRID_VERSION);
    let harm = harmonize_enabled(cfg).then(|| (harmonize::HARMONIZE_VERSION, cfg.mosaic.harmonize_strength.to_bits(), cfg.mosaic.harmonize_max_offset.to_bits()));
    let base = hash_json(&(MOSAIC_VERSION, epoch, band, items, cfg.mosaic.jpeg_quality, cfg.mosaic.seam_fix_px, grid, harm));
    // gdal-built layers keep the bare hash (so `writer = "gdal"` layers built before the default
    // flipped to "rust" stay fresh); a rust-writer layer is marked, so switching writer rebuilds once.
    if cfg.mosaic.writer == "rust" {
        hash_json(&(base, "rust", cogwrite::WRITER_VERSION))
    } else {
        base
    }
}

/// Colour harmonisation runs only with the in-process COG writer (the gdal writer composites the
/// uncorrected VRT).
pub fn harmonize_enabled(cfg: &Config) -> bool {
    cfg.mosaic.harmonize && cfg.mosaic.harmonize_strength > 0.0 && cfg.mosaic.writer == "rust"
}

/// Per-layer harmonisation report path.
pub fn harmonize_report_path(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.report(&format!("harmonize_{epoch}_{band}"))
}

type HarmFields = Vec<Option<std::sync::Arc<harmonize::Field>>>;

/// Solve the per-sheet colour harmonisation fields of a layer (all `None` when off or not possible).
fn harmonize_layer(cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet], rendered: &[PathBuf]) -> HarmFields {
    let none: HarmFields = vec![None; sheets.len()];
    let report = harmonize_report_path(layout, epoch, band);
    if !harmonize_enabled(cfg) || sheets.is_empty() {
        let _ = std::fs::remove_file(&report);
        return none;
    }
    if rendered.len() != sheets.len() || sheets.iter().any(|s| s.pruned || !Path::new(&s.path).is_file()) {
        tracing::warn!(epoch, band, "colour harmonisation skipped: grid patch overlays or pruned sheets present");
        let _ = std::fs::remove_file(&report);
        return none;
    }
    match harmonize::harmonize(epoch, band, sheets, cfg.mosaic.harmonize_strength, cfg.mosaic.harmonize_max_offset) {
        Ok(mut h) => {
            // cross-block field (blockharm): added to each sheet's own field; the report keeps the own offsets
            let bf = blockharm::load_block_field(cfg, layout, epoch, band, sheets);
            if let Some(bf) = &bf {
                let mut total = Vec::with_capacity(h.fields.len());
                for ((f, cs), rec) in h.fields.iter().zip(sheets).zip(h.report.sheets.iter_mut()) {
                    let mut t = bf.compose(f, &harmonize::HSheet::from_clipped(cs));
                    // Own + cross-block offsets together never exceed the configured cap.
                    let cap = cfg.mosaic.harmonize_max_offset;
                    for v in t.offsets.iter_mut().flat_map(|o| o.iter_mut()) {
                        *v = v.clamp(-cap, cap);
                    }
                    rec.applied_offsets = Some(t.offsets.clone());
                    total.push(t);
                }
                h.report.block_field = Some(bf.digest.clone());
                h.fields = total;
                tracing::info!(epoch, band, digest = %bf.digest, "cross-block colour field applied");
            }
            tracing::info!(epoch, band, samples = h.report.samples, adjusted = h.report.sheets_adjusted, max_offset = h.report.max_offset, de_before = h.report.before.de_mean, de_after = h.report.predicted_after.de_mean, de95_before = h.report.before.de_p95, de95_after = h.report.predicted_after.de_p95, "colour harmonised");
            let _ = write_json(&report, &h.report);
            h.fields.into_iter().map(|f| (!f.is_identity()).then(|| std::sync::Arc::new(f))).collect()
        }
        Err(e) => {
            tracing::warn!(epoch, band, "colour harmonisation failed: {e:#}");
            let _ = std::fs::remove_file(&report);
            none
        }
    }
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
fn process_grid(gdal: &Gdal, cfg: &Config, layout: &Layout, epoch: &str, band: &str, srcs: &[PathBuf], sheets: &[ClippedSheet], meta: &BTreeMap<u64, Sheet>) -> Result<Vec<PathBuf>> {
    use rayon::prelude::*;
    let t0 = Instant::now();
    let dir = layout.vrt_dir().join(format!("grid_{epoch}_{band}"));
    let _ = std::fs::remove_dir_all(&dir);
    let results: Vec<grid::SheetGrid> = sheets
        .par_iter()
        .zip(srcs.par_iter())
        .filter_map(|(cs, src)| {
            if let Some(pre) = cs.grid.as_ref().filter(|g| g.version == grid::GRID_VERSION && g.allow_red == cfg.mosaic.remove_red_grid) {
                return Some(pre.report.clone());
            }
            let sheet = meta.get(&cs.scan_id)?;
            match grid::process_with(gdal, src, cs, sheet, &dir, cfg.mosaic.remove_red_grid) {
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

/// Parse raster dimensions and 6-element GeoTransform directly from a GDAL `.vrt` XML file,
/// avoiding a `gdalinfo` subprocess per layer build.
pub(crate) fn vrt_size_and_gt(vrt: &Path) -> Result<((i64, i64), [f64; 6])> {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let xml = std::fs::read_to_string(vrt).with_context(|| format!("reading VRT {}", vrt.display()))?;
    let mut reader = Reader::from_str(&xml);
    let mut size: Option<(i64, i64)> = None;
    let mut gt: Option<[f64; 6]> = None;
    let mut in_gt = false;
    let mut gt_text = String::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Start(ref e) if e.name().as_ref() == b"VRTDataset" => {
                let (mut w, mut h) = (None, None);
                for a in e.attributes().flatten() {
                    match a.key.as_ref() {
                        b"rasterXSize" => w = a.unescape_value().ok().and_then(|v| v.parse::<i64>().ok()),
                        b"rasterYSize" => h = a.unescape_value().ok().and_then(|v| v.parse::<i64>().ok()),
                        _ => {}
                    }
                }
                if let (Some(w), Some(h)) = (w, h) {
                    size = Some((w, h));
                }
            }
            Event::Start(ref e) if e.name().as_ref() == b"GeoTransform" => {
                in_gt = true;
                gt_text.clear();
            }
            Event::Text(e) if in_gt => {
                gt_text.push_str(&e.unescape()?);
            }
            Event::End(ref e) if e.name().as_ref() == b"GeoTransform" => {
                in_gt = false;
                let vals: Vec<f64> = gt_text.split(',').filter_map(|p| p.trim().parse::<f64>().ok()).collect();
                if vals.len() == 6 {
                    gt = Some([vals[0], vals[1], vals[2], vals[3], vals[4], vals[5]]);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok((
        size.with_context(|| format!("missing VRTDataset size in {}", vrt.display()))?,
        gt.with_context(|| format!("missing GeoTransform in {}", vrt.display()))?,
    ))
}

/// Measure and repair the seams of a built layer VRT; returns the patch rasters.
#[allow(clippy::too_many_arguments)]
fn process_seams(
    gdal: &Gdal,
    cfg: &Config,
    layout: &Layout,
    epoch: &str,
    band: &str,
    vrt: &Path,
    rendered: &[PathBuf],
    sheets: &[ClippedSheet],
    fields: &HarmFields,
    meta: &BTreeMap<u64, Sheet>,
) -> Result<Vec<PathBuf>> {
    use rayon::prelude::*;
    let t0 = Instant::now();
    let dir = seam_dir(layout, epoch, band);
    let _ = std::fs::remove_dir_all(&dir);
    // Gap-fill sheets are cut to a fill region: their alpha edge is a neatline only where the region
    // reaches it. Seams with a filler are repaired along that stretch of a coincident neatline edge.
    let ids: Vec<u64> = sheets.iter().map(|s| s.scan_id).collect();
    let regions: BTreeMap<u64, &histopo_core::FillRegion> = sheets.iter().filter_map(|s| s.fill_region.as_ref().map(|r| (s.scan_id, r))).collect();
    let located = seams::locate_with_fillers(gdal, meta, &ids, &regions)?;
    let (size, gt) = match vrt_size_and_gt(vrt) {
        Ok(parsed) => parsed,
        Err(_) => {
            let info = gdal.info_json(vrt)?;
            let sz = (info["size"][0].as_i64().unwrap_or(0), info["size"][1].as_i64().unwrap_or(0));
            let g: Vec<f64> = info["geoTransform"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).collect()).unwrap_or_default();
            anyhow::ensure!(g.len() == 6, "no geotransform for {}", vrt.display());
            (sz, [g[0], g[1], g[2], g[3], g[4], g[5]])
        }
    };
    // Direct TIFF window compositing works whenever every rendered layer input is an already-georeferenced .tif
    // (no color VRT wrapper) and grid patch overlays won't need re-compositing across seams.
    let (direct_sources, direct_fields): (Vec<(PathBuf, [f64; 4])>, HarmFields) = if rendered.iter().all(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("tif"))) && rendered.len() == sheets.len() {
        sheets
            .iter()
            .enumerate()
            .filter_map(|(i, cs)| {
                let p = PathBuf::from(&cs.path);
                (cs.width > 0 && cs.height > 0 && p.is_file()).then(|| ((p, cs.extent), fields.get(i).cloned().flatten()))
            })
            .unzip()
    } else {
        (Vec::new(), Vec::new())
    };
    let harmonised = direct_fields.iter().any(Option::is_some);
    anyhow::ensure!(!harmonised || direct_sources.len() == sheets.len(), "harmonised layer needs every sheet as a direct seam source");
    let results: Vec<seams::Seam> = located
        .par_iter()
        .filter_map(|s| match if harmonised { seams::process_with_sources_harm(gdal, vrt, &direct_sources, &direct_fields, size, gt, *s, cfg.mosaic.seam_fix_px, &dir) } else { seams::process_with_sources(gdal, vrt, &direct_sources, size, gt, *s, cfg.mosaic.seam_fix_px, &dir, false) } {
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
    let mut inputs = color_inputs(cfg, layout, epoch, band, sheets)?;
    let color_s = tc.elapsed().as_secs_f64();
    let tg = Instant::now();
    if cfg.mosaic.remove_grid && !meta.is_empty() {
        let patches = process_grid(gdal, cfg, layout, epoch, band, &inputs.rendered, sheets, meta)?;
        inputs.rendered.extend(patches.iter().cloned());
        inputs.light.extend(patches);
    }
    let grid_s = tg.elapsed().as_secs_f64();
    let th = Instant::now();
    let fields = harmonize_layer(cfg, layout, epoch, band, sheets, &inputs.rendered);
    let harmonize_s = th.elapsed().as_secs_f64();
    buildvrt(&inputs.rendered)?;
    let pre_seam_rendered = inputs.rendered.clone();
    let ts = Instant::now();
    if !meta.is_empty() {
        let patches = process_seams(gdal, cfg, layout, epoch, band, &vrt, &inputs.rendered, sheets, &fields, meta)?;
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
    let mut cog_tiles: Option<cogwrite::CogWriteStats> = None;
    if cfg.mosaic.writer == "rust" {
        match rust_cog(cfg, zoom, sheets, &fields, &inputs.rendered, &cog) {
            Ok(st) => {
                tracing::info!(epoch, band, tiles = st.tiles_total, reused = st.tiles_reused, full_tiles = st.full_tiles_total, full_reused = st.full_tiles_reused, sparse = st.tiles_sparse, bigtiff = st.bigtiff, "rust COG writer");
                cog_tiles = Some(st);
            }
            Err(e) if fields.iter().any(Option::is_some) => {
                // The harmonised pixels exist only inside the in-process writer, so the gdal
                // fallback must not reuse the harmonised seam patches: redo the seams on the
                // uncorrected sheets, then let gdal_translate build an unharmonised COG.
                tracing::warn!(epoch, band, "rust COG writer failed on a harmonised layer; rebuilding seams without harmonisation and falling back to gdal_translate: {e:#}");
                inputs.rendered = pre_seam_rendered.clone();
                buildvrt(&inputs.rendered)?;
                if !meta.is_empty() {
                    let none: HarmFields = vec![None; fields.len()];
                    let patches = process_seams(gdal, cfg, layout, epoch, band, &vrt, &inputs.rendered, sheets, &none, meta)?;
                    if !patches.is_empty() {
                        inputs.rendered.extend(patches.iter().cloned());
                        buildvrt(&inputs.rendered)?;
                    }
                }
            }
            Err(e) => tracing::warn!(epoch, band, "rust COG writer failed, falling back to gdal_translate: {e:#}"),
        }
    }
    if cog_tiles.is_none() {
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
    let _ = std::fs::remove_file(cogwrite::tiles_sidecar_path(&cog));
    }
    let cog_s = tcog.elapsed().as_secs_f64();
    write_json(
        &layout.report(&format!("timing_{epoch}_{band}")),
        &serde_json::json!({"color_s": color_s, "grid_s": grid_s, "harmonize_s": harmonize_s, "seams_s": seams_s, "cog_s": cog_s, "sheets": sheets.len(), "cog_writer": if cog_tiles.is_some() {"rust"} else {"gdal"}, "cog_tiles_total": cog_tiles.as_ref().map(|c| c.tiles_total), "cog_tiles_reused": cog_tiles.as_ref().map(|c| c.tiles_reused)}),
    )?;
    write_json(&cog_sidecar_path(&cog), &CogSidecar { hash: layer_hash(cfg, layout, epoch, band, sheets) })?;
    // The kept layer VRT points at the light LUT VRTs; the rendered temp tifs go.
    if inputs.rendered != inputs.light {
        buildvrt(&inputs.light)?;
        for p in inputs.rendered.iter().filter(|p| !inputs.light.contains(p)) {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok((vrt, cog))
}

/// Build the layer COG in-process from the ordered sheet + patch rasters.
fn rust_cog(cfg: &Config, zoom: u8, sheets: &[ClippedSheet], fields: &HarmFields, rendered: &[PathBuf], cog: &Path) -> Result<cogwrite::CogWriteStats> {
    use cogwrite::{CogSource, SourceKind};
    let mut srcs = Vec::with_capacity(rendered.len());
    for (i, p) in rendered.iter().enumerate() {
        if let Some(s) = sheets.get(i).filter(|s| Path::new(&s.path) == p.as_path()) {
            srcs.push(CogSource::new(p.clone(), format!("{}:{}", s.scan_id, s.hash), SourceKind::RgbaTiff, s.extent, s.width as usize, s.height as usize, zoom)?.with_field(fields.get(i).cloned().flatten()));
        } else {
            let (w, h, ext) = histopo_core::raster::read_geotiff_bounds(p)?;
            let id = format!("patch:{}", histopo_core::hash::hash_file(p)?);
            srcs.push(CogSource::new(p.clone(), id, SourceKind::RgbaTiff, ext, w as usize, h as usize, zoom)?);
        }
    }
    let salt = format!("m{MOSAIC_VERSION}/c{}/g{}/h{}", color::COLOR_VERSION, grid::GRID_VERSION, harmonize::HARMONIZE_VERSION);
    cogwrite::write_cog(&srcs, &cogwrite::WriteParams { zoom, quality: cfg.mosaic.jpeg_quality, salt: &salt, incremental: true }, cog)
}

/// Per-layer colour report path.
pub fn color_report_path(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.report(&format!("color_{epoch}_{band}"))
}

fn color_dir(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.vrt_dir().join(format!("color_{epoch}_{band}"))
}

/// gdalbuildvrt inputs per sheet, in sheet order (the clipped sheets are already
/// colour-corrected; grid and seam patches are appended).
struct Inputs {
    rendered: Vec<PathBuf>,
    light: Vec<PathBuf>,
}

/// Collect the per-sheet colour corrections (applied in clip) into
/// reports/color_<epoch>_<band>.json.
fn color_inputs(cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> Result<Inputs> {
    let _ = std::fs::remove_dir_all(color_dir(layout, epoch, band)); // pre-v11 colour VRTs
    let report = color_report_path(layout, epoch, band);
    if cfg.mosaic.color.enabled {
        let recs: Vec<color::SheetColor> = sheets
            .iter()
            .map(|s| s.color.clone().unwrap_or(color::SheetColor { scan_id: s.scan_id, anchors: None, matrix: None, curve: None, note: "clipped without colour correction".into() }))
            .collect();
        write_json(&report, &color::LayerColor { epoch: epoch.into(), band: band.into(), standard: color::Standard::from_config(&cfg.mosaic.color), sheets: recs })?;
    } else {
        let _ = std::fs::remove_file(&report);
    }
    let plain: Vec<PathBuf> = sheets.iter().map(|s| PathBuf::from(&s.path)).collect();
    Ok(Inputs { rendered: plain.clone(), light: plain })
}

pub fn run_mosaic(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, resume: bool) -> Result<MosaicReport> {
    use rayon::prelude::*;

    let t0 = Instant::now();
    let quarantine = Quarantine::load(layout);
    let mut layers: Vec<Option<LayerMosaic>> = vec![None; plan.layers.len()];
    let mut built = 0usize;
    let mut reused = 0usize;
    let mut needs_restore: Vec<u64> = Vec::new();
    let mut to_build: Vec<(usize, String, String, PathBuf, Vec<ClippedSheet>, LayerMosaic)> = Vec::new();

    for (idx, pl) in plan.layers.iter().enumerate() {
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
            layers[idx] = Some(rec);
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
            layers[idx] = Some(rec);
            continue;
        }
        rec.sheets_used = sources.iter().map(|s| s.scan_id).collect();
        rec.zoom = Some(common_zoom(&sources).with_context(|| format!("layer {}/{}", pl.epoch, pl.band))?);
        rec.hash = layer_hash(cfg, layout, &pl.epoch, &pl.band, &sources);
        let stored: Option<CogSidecar> = read_json(&cog_sidecar_path(&cog)).ok();
        if resume && cog.exists() && stored.is_some_and(|s| s.hash == rec.hash) {
            rec.status = "reused".into();
            reused += 1;
            rec.vrt = layout.vrt_path(&pl.epoch, &pl.band).exists().then(|| layout.vrt_path(&pl.epoch, &pl.band).display().to_string());
            rec.cog = Some(cog.display().to_string());
            rec.bytes = std::fs::metadata(&cog).map(|m| m.len()).unwrap_or(0);
            rec.seconds = lt.elapsed().as_secs_f64();
            layers[idx] = Some(rec);
        } else if sources.iter().any(|s| !Path::new(&s.path).exists()) {
            let missing: Vec<u64> = sources.iter().filter(|s| !Path::new(&s.path).exists()).map(|s| s.scan_id).collect();
            tracing::warn!(epoch = %pl.epoch, band = %pl.band, ?missing, "layer must be rebuilt but sheets were pruned");
            needs_restore.extend(missing);
            rec.status = "needs_restore".into();
            rec.vrt = layout.vrt_path(&pl.epoch, &pl.band).exists().then(|| layout.vrt_path(&pl.epoch, &pl.band).display().to_string());
            rec.cog = Some(cog.display().to_string());
            rec.bytes = std::fs::metadata(&cog).map(|m| m.len()).unwrap_or(0);
            rec.seconds = lt.elapsed().as_secs_f64();
            layers[idx] = Some(rec);
        } else {
            to_build.push((idx, pl.epoch.clone(), pl.band.clone(), cog, sources, rec));
        }
    }

    if !to_build.is_empty() {
        let build_results: Vec<(usize, LayerMosaic)> = if to_build.len() == 1 {
            to_build
                .into_iter()
                .map(|(idx, epoch, band, cog, sources, mut rec)| {
                    let lt = Instant::now();
                    tracing::info!(epoch = %epoch, band = %band, sheets = sources.len(), "building mosaic");
                    build_layer_with(gdal, cfg, layout, &epoch, &band, &sources, &plan.sheets)?;
                    rec.status = "built".into();
                    rec.vrt = layout.vrt_path(&epoch, &band).exists().then(|| layout.vrt_path(&epoch, &band).display().to_string());
                    rec.cog = Some(cog.display().to_string());
                    rec.bytes = std::fs::metadata(&cog).map(|m| m.len()).unwrap_or(0);
                    rec.seconds = lt.elapsed().as_secs_f64();
                    Ok((idx, rec))
                })
                .collect::<Result<_>>()?
        } else {
            let max_concurrent = cfg.clip.effective_jobs().clamp(1, to_build.len());
            let pool = rayon::ThreadPoolBuilder::new().num_threads(max_concurrent).build().context("building mosaic pool")?;
            pool.install(|| {
                to_build
                    .into_par_iter()
                    .map(|(idx, epoch, band, cog, sources, mut rec)| {
                        let lt = Instant::now();
                        tracing::info!(epoch = %epoch, band = %band, sheets = sources.len(), "building mosaic");
                        build_layer_with(gdal, cfg, layout, &epoch, &band, &sources, &plan.sheets)?;
                        rec.status = "built".into();
                        rec.vrt = layout.vrt_path(&epoch, &band).exists().then(|| layout.vrt_path(&epoch, &band).display().to_string());
                        rec.cog = Some(cog.display().to_string());
                        rec.bytes = std::fs::metadata(&cog).map(|m| m.len()).unwrap_or(0);
                        rec.seconds = lt.elapsed().as_secs_f64();
                        Ok((idx, rec))
                    })
                    .collect::<Result<_>>()
            })?
        };
        built += build_results.len();
        for (idx, rec) in build_results {
            layers[idx] = Some(rec);
        }
    }

    let layers: Vec<LayerMosaic> = layers.into_iter().flatten().collect();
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
        let fresh = complete && cog.exists() && stored.is_some_and(|s| s.hash == layer_hash(cfg, layout, &pl.epoch, &pl.band, &sources));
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

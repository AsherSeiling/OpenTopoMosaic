//! histopo-clip: one gdalwarp per sheet. Neatline cutline (catalog corners, in the map's own
//! datum, densified) -> EPSG:3857 at the band's web zoom resolution, lossless ZSTD GeoTIFF
//! with alpha. See docs/specs/clip.md.

pub mod rustwarp;

use anyhow::{anyhow, bail, Context, Result};
use histopo_core::{color, distortion, geom};
use histopo_core::hash::hash_json;
use histopo_core::overrides::Shift;
use histopo_core::report::{read_json, write_json};
use histopo_core::{ClippedSheet, Config, Datum, FillRegion, Gdal, Layout, Overrides, Plan, Quarantine, Sheet};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Bump when the clip algorithm changes in a way that invalidates earlier outputs.
pub const CLIP_VERSION: u32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandRes {
    pub zoom: u8,
    pub res: f64,
    pub native_median: f64,
    pub samples: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetClipRecord {
    pub scan_id: u64,
    pub band: String,
    /// "done" | "reused" | "quarantined" | "missing_source" | "error"
    pub status: String,
    /// For quarantined: "crs" | "no_crs" | "warp"
    pub check: Option<String>,
    pub error: Option<String>,
    pub seconds: f64,
    pub raw_mb: f64,
    pub out_mb: f64,
    /// Engine that produced a "done" sheet: "gdal", "rust", or "gdal (rust fallback)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warper: Option<String>,
    /// `"self"` for a scan without a published GeoTIFF: its GeoPDF was rasterised and georeferenced
    /// by us (PDF registration refined by the neatline fit). Set for every status of such a sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub georef: Option<String>,
}

/// Bump when the GeoPDF self-georeferencing gate or rasterisation changes (hashed for GeoPDF scans only).
pub const GEOPDF_VERSION: u32 = 1;
/// A GeoPDF scan is only accepted when the neatline fit finds at least this many edges (both axes
/// among them) and no fitted neatline point sits further than `GEOPDF_MAX_DEV_PX` from where the
/// PDF's own registration puts it (source px, ~1 m at the default 600 DPI). Otherwise the
/// georeferencing is not trusted and the sheet is quarantined (`georef`).
pub const GEOPDF_MIN_EDGES: usize = 3;
pub const GEOPDF_MAX_DEV_PX: f64 = 20.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipReport {
    pub band_res: BTreeMap<String, BandRes>,
    pub sheets: Vec<SheetClipRecord>,
    pub done: usize,
    pub reused: usize,
    pub quarantined: usize,
    pub missing: usize,
    pub errors: usize,
    pub seconds: f64,
}

/// Result of inspecting a source GeoTIFF.
struct Probe {
    /// Native pixel size in EPSG:3857 metres; None when there is no usable CRS.
    native: Option<f64>,
    datum: Option<Datum>,
    info: serde_json::Value,
}

fn probe_inner(gdal: &Gdal, src: &Path, sheet: &Sheet) -> Result<Probe> {
    probe_from_info(gdal.info_json(src)?, sheet)
}

/// Header-only probe of a sheet's GeoTIFF at its URL (GDAL /vsicurl/ range reads, a few KB),
/// used to pick the band zoom before downloads finish. Non-http URLs are read as local paths.
fn probe_url(gdal: &Gdal, url: &str, sheet: &Sheet) -> Result<Probe> {
    if sheet.is_geopdf() {
        bail!("GeoPDF scans cannot be probed remotely (their raster is rendered by fetch)");
    }
    let path = if url.starts_with("http://") || url.starts_with("https://") { format!("/vsicurl/{url}") } else { url.to_string() };
    let out = gdal.run(
        "gdalinfo",
        &["--config", "GDAL_DISABLE_READDIR_ON_OPEN", "EMPTY_DIR", "--config", "GDAL_HTTP_USERAGENT", "histopo/0.1", "-json", &path],
    )?;
    probe_from_info(serde_json::from_str(&out)?, sheet)
}

/// Probe a sheet: its verified cached download when present (local read), else its URL
/// (/vsicurl/ header read).
fn probe_sheet_source(gdal: &Gdal, layout: &Layout, sheet: &Sheet) -> Result<Probe> {
    match layout.verified_download_path(sheet.scan_id) {
        Some(p) => probe_inner(gdal, &p, sheet),
        None => probe_url(gdal, &sheet.geotiff_url, sheet),
    }
}

fn probe_from_info(info: serde_json::Value, sheet: &Sheet) -> Result<Probe> {
    let wkt = info.pointer("/coordinateSystem/wkt").and_then(|v| v.as_str()).unwrap_or("");
    if wkt.trim().is_empty() {
        return Ok(Probe { native: None, datum: None, info });
    }
    let gt: Vec<f64> = info
        .get("geoTransform")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
        .unwrap_or_default();
    if gt.len() != 6 {
        return Ok(Probe { native: None, datum: None, info });
    }
    let datum = Datum::from_wkt(wkt);
    let lat = sheet.bounds.center().1;
    let native = if wkt.trim_start().starts_with("PROJ") {
        // Linear unit of the projected CS (after the "CS[Cartesian" marker).
        let tail = wkt.rsplit("CS[Cartesian").next().unwrap_or("");
        let factor = if tail.contains("US survey foot") {
            1200.0 / 3937.0
        } else if tail.contains("\"foot\"") {
            0.3048
        } else {
            1.0
        };
        geom::ground_to_3857(gt[1].abs() * factor, lat)
    } else {
        geom::ground_to_3857(gt[1].abs() * 111320.0 * lat.to_radians().cos(), lat)
    };
    Ok(Probe { native: Some(native), datum: Some(datum), info })
}

/// Native pixel size of a source GeoTIFF converted to EPSG:3857 metres at the sheet centre
/// latitude, plus the datum read from the file's CRS.
pub fn probe_native_res(gdal: &Gdal, src: &Path, sheet: &Sheet) -> Result<(f64, Datum)> {
    let p = probe_inner(gdal, src, sheet)?;
    match (p.native, p.datum) {
        (Some(n), Some(d)) => Ok((n, d)),
        _ => bail!("{} has no usable CRS", src.display()),
    }
}

/// Hash of everything that determines the output except the zoom.
pub fn input_hash(sheet: &Sheet, band: &str, cfg: &Config, shift: Option<Shift>, force_datum: Option<&Datum>) -> String {
    input_hash_fill(sheet, band, cfg, shift, force_datum, None)
}

/// As `input_hash`; a gap-fill sheet's `Plan::fill_regions` entry is part of its output, so part of the hash.
pub fn input_hash_fill(sheet: &Sheet, band: &str, cfg: &Config, shift: Option<Shift>, force_datum: Option<&Datum>, fill: Option<&FillRegion>) -> String {
    let c = &cfg.clip;
    let color = cfg.mosaic.color.enabled.then(|| {
        (
            color::COLOR_VERSION,
            color::Standard::from_config(&cfg.mosaic.color),
            color::woodland_target(&cfg.mosaic.color),
            color::water_target(&cfg.mosaic.color),
        )
    });
    let dist = (c.distortion && shift.is_none()).then_some(distortion::DISTORTION_VERSION);
    let grid = cfg.mosaic.remove_grid.then_some((histopo_core::grid::GRID_VERSION, cfg.mosaic.remove_red_grid));
    let mut base = hash_json(&(CLIP_VERSION, histopo_core::edge::EDGE_VERSION, sheet.scan_id, band, sheet.bounds, &sheet.datum, c.densify, &c.resampling, shift, force_datum, color, dist, grid));
    if sheet.is_geopdf() {
        // Self-georeferenced GeoPDF: the rasterisation DPI and the acceptance gate shape the output.
        // (Registered GeoTIFF sheets keep their hashes.)
        base = hash_json(&(base, "geopdf", GEOPDF_VERSION, cfg.fetch.pdf_dpi, shift.is_none().then_some(distortion::DISTORTION_VERSION)));
    }
    let map_datum = sheet.catalog_datum();
    if map_datum != Datum::from_catalog(&sheet.datum) {
        // A generic NAD27 label that means a regional datum (Hawaii: Old Hawaiian) changes the cutline
        // transform. (Sheets whose label means what it says keep their hashes.)
        base = hash_json(&(base, "map-datum", &map_datum));
    }
    if let Some(f) = fill {
        base = hash_json(&(base, "fill", &f.rects));
    }
    if c.warper == "rust" {
        // Default ("gdal") hashes stay exactly as before; switching engine re-clips.
        hash_json(&(base, "rust", rustwarp::RUST_WARP_VERSION))
    } else {
        base
    }
}

fn read_sidecar(layout: &Layout, band: &str, id: u64) -> Option<ClippedSheet> {
    read_json::<ClippedSheet>(&layout.clipped_meta(band, id)).ok()
}

fn sidecar_reusable(layout: &Layout, sheet: &Sheet, band: &str, cfg: &Config, ov: &Overrides, fill: Option<&FillRegion>, zoom: Option<u8>) -> Option<ClippedSheet> {
    let sc = read_sidecar(layout, band, sheet.scan_id)?;
    let hash = input_hash_fill(sheet, band, cfg, ov.shift_for(sheet.scan_id), ov.datum_for(sheet.scan_id).as_ref(), fill);
    if sc.hash != hash || !(sc.pruned || layout.clipped_path(band, sheet.scan_id).exists()) {
        return None;
    }
    let z = zoom.unwrap_or_else(|| geom::pick_zoom(sc.native_res_3857, cfg.clip.upsample_tolerance));
    (sc.zoom == z).then_some(sc)
}

/// Band zoom pinned in the config (`[[bands]] zoom = N`): used as is, no probes.
fn pinned_zoom(cfg: &Config, band: &str) -> Option<u8> {
    cfg.band(band).and_then(|b| b.zoom)
}

/// Sheets in the plan that need their raw GeoTIFF (no reusable clipped output).
pub fn needs_source(cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides, resume: bool) -> Vec<u64> {
    let q = Quarantine::load(layout);
    // Reuse is judged against the band zoom (median of the band), not each sheet's own ideal zoom.
    let band_res: BTreeMap<String, BandRes> = read_json(&layout.report("band_res")).unwrap_or_default();
    let mut out = Vec::new();
    for (&id, band) in &plan.sheet_band {
        let Some(sheet) = plan.sheets.get(&id) else { continue };
        // Entries from the clip stage are re-evaluated on the next run, so they still need the source.
        if q.entries.iter().any(|e| e.scan_id == id && e.stage != "clip") {
            continue;
        }
        if resume && sidecar_reusable(layout, sheet, band, cfg, overrides, plan.fill_regions.get(&id), pinned_zoom(cfg, band).or_else(|| band_res.get(band).map(|b| b.zoom))).is_some() {
            continue;
        }
        out.push(id);
    }
    out
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn datum_name(d: &Datum) -> String {
    d.name()
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

struct Outcome {
    rec: SheetClipRecord,
    quarantine: Option<(String, String)>,
    /// Native pixel size (EPSG:3857 m) when known, for the band_res report.
    native: Option<f64>,
}

struct Ctx<'a> {
    gdal: &'a Gdal,
    cfg: &'a Config,
    layout: &'a Layout,
    overrides: &'a Overrides,
    /// `Plan::fill_regions`: gap-fill sheets are cut to their region.
    fills: &'a BTreeMap<u64, FillRegion>,
    resume: bool,
}

fn clip_one(ctx: &Ctx, sheet: &Sheet, band: &str, probe: Option<Probe>, zoom: Option<u8>) -> Outcome {
    let start = Instant::now();
    let id = sheet.scan_id;
    let src = ctx.layout.existing_download_path(id);
    let mut rec = SheetClipRecord {
        scan_id: id,
        band: band.to_string(),
        status: "error".into(),
        check: None,
        error: None,
        seconds: 0.0,
        raw_mb: 0.0,
        out_mb: 0.0,
        warper: None,
        georef: sheet.is_geopdf().then(|| "self".to_string()),
    };
    let has_src = src.exists();
    let mut quarantine = None;
    let mut native = None;

    let res = (|| -> Result<()> {
        if ctx.resume {
            if let Some(z) = zoom {
                if let Some(sc) = sidecar_reusable(ctx.layout, sheet, band, ctx.cfg, ctx.overrides, ctx.fills.get(&id), Some(z)) {
                    rec.status = "reused".into();
                    native = Some(sc.native_res_3857).filter(|n| *n > 0.0);
                    if has_src {
                        finish_src(ctx, &src); // stale or unneeded raw download
                    }
                    rec.raw_mb = mb(sc.raw_bytes);
                    rec.out_mb = mb(std::fs::metadata(ctx.layout.clipped_path(band, id)).map(|m| m.len()).unwrap_or(0));
                    return Ok(());
                }
            }
        }
        let Some(zoom) = zoom.filter(|_| has_src) else {
            rec.status = "missing_source".into();
            return Ok(());
        };
        let raw_bytes = std::fs::metadata(&src)?.len();
        rec.raw_mb = mb(raw_bytes);
        let probe = match probe {
            Some(p) => p,
            None => probe_inner(ctx.gdal, &src, sheet)?,
        };
        native = probe.native;

        // CRS checks (respecting explicit `[[force_datum]]` overrides when present).
        // A datum is usable when this GDAL/PROJ can transform it through a grid
        // (`Gdal::supports`): NAD27/NAD83 and the regional datums with an installed NADCON5 grid.
        let cat = sheet.catalog_datum();
        let mut return_datum: Option<Datum> = None;
        let file_datum = match &probe.datum {
            None => {
                quarantine = Some(("no_crs".to_string(), "source GeoTIFF has no CRS".to_string()));
                None
            }
            Some(d) => {
                if let Some(forced) = ctx.overrides.datum_for(id) {
                    if !ctx.gdal.supports(&forced) {
                        quarantine = Some(("crs".to_string(), format!("forced datum {} is not supported (not NAD27/NAD83 and no grid transform)", forced.name())));
                    } else {
                        tracing::info!(sheet = id, ?forced, "using forced datum override");
                        return_datum = Some(forced);
                    }
                } else {
                    let wgs84 = matches!(d, Datum::Other(w) if w.to_ascii_uppercase().contains("WGS"));
                    if !ctx.gdal.supports(&cat) {
                        quarantine = Some((
                            "crs".to_string(),
                            format!("catalog datum '{}' is not supported (not NAD27/NAD83 and no NADCON5 grid transform on this machine)", sheet.datum),
                        ));
                    } else if wgs84 {
                        // Some HTMC files are re-georeferenced in WGS 84. The neatline stays in the
                        // map datum (cutline in its geographic CRS, reprojected by gdalwarp with the
                        // NADCON5 grid); QA's footprint-offset check verifies the result.
                        tracing::warn!(sheet = id, "file georeferenced in WGS 84; cutline from catalog datum {}", datum_name(&cat));
                        return_datum = Some(cat.clone());
                    } else if cat.is_regional() && *d == Datum::Nad27 {
                        // USGS tags the regional-datum scans (Old Hawaiian, Puerto Rico, Guam,
                        // American Samoa) with the generic NAD27 CRS although the printed neatline
                        // coordinates are on the map datum: `warp_sheet` re-labels the base
                        // datum so the NADCON5 grid of the map datum is applied.
                        tracing::info!(sheet = id, "file CRS says NAD27, catalog datum {}: coordinates re-labelled to the map datum", datum_name(&cat));
                        return_datum = Some(cat.clone());
                    } else if *d != cat {
                        quarantine = Some((
                            "crs".to_string(),
                            format!("file {}, catalog {} (datum string '{}')", datum_name(d), datum_name(&cat), sheet.datum),
                        ));
                    }
                }
                Some(return_datum.take().unwrap_or_else(|| d.clone()))
            }
        };
        if quarantine.is_some() {
            write_thumbnail(ctx, &src, &probe.info, id);
            finish_src(ctx, &src);
            rec.status = "quarantined".into();
            return Ok(());
        }
        let datum = file_datum.expect("datum present when not quarantined");

        let scratch = ctx.layout.scratch_dir();
        std::fs::create_dir_all(&scratch)?;
        let cut_path = scratch.join(format!("{id}_cut.geojson"));
        let mut scratch_files = vec![cut_path.clone()];
        let result = warp_sheet(ctx, sheet, band, zoom, &src, &probe.info, &datum, &cut_path, &mut scratch_files, raw_bytes, start, probe.native.unwrap_or(0.0));
        for f in &scratch_files {
            let _ = std::fs::remove_file(f);
        }
        match result {
            Ok((out_bytes, engine)) => {
                rec.status = "done".into();
                rec.warper = Some(engine.into());
                rec.out_mb = mb(out_bytes);
                finish_src(ctx, &src);
            }
            Err(e @ (WarpError::Warp(_) | WarpError::Georef(_))) => {
                let _ = std::fs::remove_file(ctx.layout.clipped_dir(band).join(format!("{id}.tmp.tif")));
                quarantine = Some(match e {
                    WarpError::Georef(e) => ("georef".to_string(), format!("{e:#}")),
                    WarpError::Warp(e) => ("warp".to_string(), e.to_string()),
                    WarpError::Other(_) => unreachable!(),
                });
                write_thumbnail(ctx, &src, &probe.info, id);
                finish_src(ctx, &src);
                rec.status = "quarantined".into();
            }
            Err(WarpError::Other(e)) => return Err(e),
        }
        Ok(())
    })();

    if let Err(e) = res {
        rec.status = "error".into();
        rec.error = Some(format!("{e:#}"));
    }
    if let Some((check, reason)) = &quarantine {
        rec.check = Some(check.clone());
        rec.error = Some(reason.clone());
    }
    rec.seconds = start.elapsed().as_secs_f64();
    Outcome { rec, quarantine, native }
}

fn finish_src(ctx: &Ctx, src: &Path) {
    if !ctx.cfg.fetch.keep_downloads {
        let _ = std::fs::remove_file(src);
        if let (Some(parent), Some(name)) = (src.parent(), src.file_name().and_then(|s| s.to_str())) {
            let _ = std::fs::remove_file(parent.join(".verified").join(format!("{name}.len")));
            // GeoPDF scans: the rasterisation marker and the downloaded PDF go with the raster.
            let _ = std::fs::remove_file(parent.join(".verified").join(format!("{name}.src")));
            let pdf = src.with_extension("pdf");
            if pdf.exists() {
                let _ = std::fs::remove_file(&pdf);
                if let Some(pn) = pdf.file_name().and_then(|s| s.to_str()) {
                    let _ = std::fs::remove_file(parent.join(".verified").join(format!("{pn}.len")));
                }
            }
        }
    }
}

fn write_thumbnail(ctx: &Ctx, src: &Path, info: &serde_json::Value, id: u64) {
    let dir = ctx.layout.quarantine_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let out = dir.join(format!("{id}.png"));
    let mut args: Vec<std::ffi::OsString> = ["-q", "-of", "PNG", "-ot", "Byte", "-outsize", "512", "0", "-r", "average"].iter().map(Into::into).collect();
    if is_paletted(info) {
        args.extend(["-expand", "rgb"].iter().map(Into::into));
    } else if info.get("bands").and_then(|b| b.as_array()).map(|b| b.len()).unwrap_or(0) >= 3 {
        for b in ["1", "2", "3"] {
            args.extend(["-b", b].iter().map(Into::into));
        }
    } else {
        args.extend(["-b", "1"].iter().map(Into::into));
    }
    args.push(src.into());
    args.push((&out).into());
    if let Err(e) = ctx.gdal.run("gdal_translate", &args) {
        tracing::warn!("thumbnail for {id} failed: {e:#}");
    }
}

fn is_paletted(info: &serde_json::Value) -> bool {
    info.pointer("/bands/0/colorInterpretation").and_then(|v| v.as_str()) == Some("Palette") || info.pointer("/bands/0/colorTable").is_some()
}

/// Accept a GeoPDF's georeferencing only when the neatline fit confirms it (see `GEOPDF_MAX_DEV_PX`).
pub fn geopdf_gate(rec: &distortion::Correction) -> Result<()> {
    let edges = rec.edges_found.iter().filter(|f| **f).count();
    let both_axes = (rec.edges_found[0] || rec.edges_found[2]) && (rec.edges_found[1] || rec.edges_found[3]);
    if edges < GEOPDF_MIN_EDGES || !both_axes {
        bail!("self-georeferencing not confident: neatline found on {edges}/4 edges ({:?})", rec.edges_found);
    }
    if rec.max_px > GEOPDF_MAX_DEV_PX {
        bail!(
            "self-georeferencing not confident: neatline {:.1} px (max) from the GeoPDF registration, limit {GEOPDF_MAX_DEV_PX} px",
            rec.max_px
        );
    }
    Ok(())
}

enum WarpError {
    Warp(anyhow::Error),
    /// A GeoPDF scan whose own georeferencing could not be confirmed by the neatline fit.
    Georef(anyhow::Error),
    Other(anyhow::Error),
}

#[allow(clippy::too_many_arguments)]
fn warp_sheet(
    ctx: &Ctx,
    sheet: &Sheet,
    band: &str,
    zoom: u8,
    src: &Path,
    info: &serde_json::Value,
    datum: &Datum,
    cut_path: &Path,
    scratch_files: &mut Vec<PathBuf>,
    raw_bytes: u64,
    start: Instant,
    native: f64,
) -> std::result::Result<(u64, &'static str), WarpError> {
    let id = sheet.scan_id;
    let other = WarpError::Other;
    let fill = ctx.fills.get(&id);
    let cut = match fill {
        Some(f) => geom::cutline_geojson_region(f, datum, ctx.cfg.clip.densify),
        None => geom::cutline_geojson(&sheet.bounds, datum, ctx.cfg.clip.densify),
    }
    .ok_or_else(|| other(anyhow!("no geographic CRS for datum")))?;
    std::fs::write(cut_path, cut).map_err(|e| other(e.into()))?;

    let scratch = ctx.layout.scratch_dir();
    let mut input = src.to_path_buf();
    if is_paletted(info) {
        let vrt = scratch.join(format!("{id}_rgb.vrt"));
        scratch_files.push(vrt.clone());
        ctx.gdal
            .run("gdal_translate", &[os("-q"), os("-of"), os("VRT"), os("-expand"), os("rgb"), input.as_os_str().into(), vrt.as_os_str().into()])
            .map_err(|e| other(e.context("palette expand")))?;
        input = vrt;
    }
    let src_rgb = input.clone();
    // Regional datum on a NAD27-labelled scan: re-label the base datum (VRT with `-a_srs`) so every
    // later step (distortion fit, gdaltransform, gdalwarp) reads the coordinates as the map datum.
    let relabelled_info;
    let mut info = info;
    {
        let file_wkt = info.pointer("/coordinateSystem/wkt").and_then(|v| v.as_str()).unwrap_or("");
        if datum.is_regional() && Datum::from_wkt(file_wkt) == Datum::Nad27 {
            let srs = if file_wkt.trim_start().starts_with("GEOG") {
                format!("EPSG:{}", datum.geographic_epsg().unwrap_or_default())
            } else {
                datum
                    .relabel_projected_wkt(file_wkt)
                    .ok_or_else(|| WarpError::Warp(anyhow!("cannot re-label the CRS of a NAD27-tagged scan to {}", datum.name())))?
            };
            let vrt = scratch.join(format!("{id}_datum.vrt"));
            scratch_files.push(vrt.clone());
            ctx.gdal
                .run("gdal_translate", &[os("-q"), os("-of"), os("VRT"), os("-a_srs"), os(&srs), input.as_os_str().into(), vrt.as_os_str().into()])
                .map_err(|e| other(e.context("datum re-label")))?;
            let mut patched = info.clone();
            if let Some(w) = patched.pointer_mut("/coordinateSystem/wkt") {
                *w = serde_json::Value::String(srs);
            }
            relabelled_info = patched;
            info = &relabelled_info;
            input = vrt;
        }
    }
    if let Some(sh) = ctx.overrides.shift_for(id) {
        let gt: Vec<f64> = info.get("geoTransform").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
        let size: Vec<f64> = info.get("size").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
        if gt.len() != 6 || size.len() != 2 {
            return Err(other(anyhow!("missing geoTransform/size for shift")));
        }
        let ulx = gt[0] + sh.dx;
        let uly = gt[3] + sh.dy;
        let lrx = gt[0] + gt[1] * size[0] + sh.dx;
        let lry = gt[3] + gt[5] * size[1] + sh.dy;
        let vrt = scratch.join(format!("{id}_shift.vrt"));
        scratch_files.push(vrt.clone());
        ctx.gdal
            .run(
                "gdal_translate",
                &[
                    os("-q"),
                    os("-of"),
                    os("VRT"),
                    os("-a_ullr"),
                    os(&format!("{ulx:.9}")),
                    os(&format!("{uly:.9}")),
                    os(&format!("{lrx:.9}")),
                    os(&format!("{lry:.9}")),
                    input.as_os_str().into(),
                    vrt.as_os_str().into(),
                ],
            )
            .map_err(|e| other(e.context("shift")))?;
        input = vrt;
    }

    // Distortion correction: neatline-fitted GCPs replace the file's geotransform (skipped when
    // a manual shift override is set).
    let mut order = 0u8;
    let mut dist_rec = None;
    // A GeoPDF scan (no published GeoTIFF) is georeferenced by the PDF's own registration; the
    // neatline fit is its verification and is therefore run even when `clip.distortion` is off.
    let geopdf = sheet.is_geopdf() && ctx.overrides.shift_for(id).is_none();
    if (ctx.cfg.clip.distortion || geopdf) && ctx.overrides.shift_for(id).is_none() {
        let vrt = scratch.join(format!("{id}_gcp.vrt"));
        scratch_files.push(vrt.clone());
        match distortion::correct(ctx.gdal, &input, info, &sheet.bounds, datum, &vrt) {
            Ok((rec, path)) => {
                if geopdf {
                    geopdf_gate(&rec).map_err(WarpError::Georef)?;
                }
                if let Some(p) = path {
                    order = rec.order;
                    input = p;
                }
                dist_rec = Some(rec);
            }
            Err(e) if geopdf => return Err(WarpError::Georef(e.context("neatline fit failed"))),
            Err(e) => tracing::warn!(sheet = id, "distortion check failed, georeferencing kept: {e:#}"),
        }
    }
    // Colour correction parameters (measured from center 70% + margin collar before warping;
    // applied as an in-place 2D flat-field + 33x33x33 tetrahedral 3D LUT right after gdalwarp).
    let mut color_rec = None;
    let mut color_corr: Option<color::Correction> = None;
    let mut color_plane: Option<color::SpatialPlane> = None;
    if ctx.cfg.mosaic.color.enabled {
        let std = color::Standard::from_config(&ctx.cfg.mosaic.color);
        let sampled = color::sample_scan_with_info(ctx.gdal, src_rgb.as_path(), info, 0.7, &scratch.join(format!("{id}_sample")));
        let _ = std::fs::remove_dir_all(scratch.join(format!("{id}_sample")));
        let (anchors, mut note, plane, corr) = match sampled {
            Ok(scan) => match color::measure_with_collar(&scan.interior, scan.collar) {
                Some(a) => {
                    let plane = color::fit_spatial_plane(&scan, &a.paper);
                    let corr = color::fix(
                        &a,
                        &std,
                        color::woodland_target(&ctx.cfg.mosaic.color),
                        color::water_target(&ctx.cfg.mosaic.color),
                        &scan.interior,
                    );
                    let used_collar = scan.collar.is_some_and(|col| {
                        (0..3).map(|i| (a.paper[i] - col[i]).powi(2)).sum::<f64>() < 1e-6
                    });
                    let mut tags = Vec::new();
                    if used_collar {
                        tags.push("collar");
                    }
                    if corr.as_ref().is_some_and(|c| c.has_tint) {
                        tags.push("woodland");
                    }
                    if corr.as_ref().is_some_and(|c| c.has_water) {
                        tags.push("water");
                    }
                    if plane.is_some() {
                        tags.push("flat-field");
                    }
                    (Some(a), tags.join("+"), plane, corr)
                }
                None => (None, "no plausible paper colour; left unchanged".into(), None, None),
            },
            Err(e) => (None, format!("sampling failed: {e:#}; left unchanged"), None, None),
        };
        if note.starts_with("no plausible") || note.starts_with("sampling failed") {
            tracing::warn!(sheet = id, "colour: {note}");
        }
        if corr.is_none() && plane.is_some() && !note.is_empty() {
            note = "flat-field".into();
        }
        let (matrix, curve) = (corr.as_ref().map(|c| c.matrix), corr.as_ref().and_then(|c| c.curve));
        color_plane = plane;
        color_corr = corr;
        color_rec = Some(color::SheetColor { scan_id: id, anchors, matrix, curve, note });
    }

    let dir = ctx.layout.clipped_dir(band);
    std::fs::create_dir_all(&dir).map_err(|e| other(e.into()))?;
    let final_path = ctx.layout.clipped_path(band, id);
    let tmp = dir.join(format!("{id}.tmp.tif"));
    let zoom_m = geom::zoom_res(zoom);
    let r = format!("{:.12}", zoom_m);
    let has_lut = color_corr.is_some() || color_plane.is_some();
    // Always raw: the in-memory pass (neatline fringe scrub) runs on every sheet.
    let use_raw = true;
    let resampling = resampling_for(&ctx.cfg.clip.resampling, native, zoom_m);

    // Optional in-process warp. Any unsupported case or error falls back to gdalwarp below.
    let mut engine: &'static str = "gdal";
    let mut rust_buf: Option<(usize, usize, [f64; 4], Vec<u8>)> = None;
    if ctx.cfg.clip.warper == "rust" {
        engine = "gdal (rust fallback)";
        match rust_warp(ctx, sheet, fill, info, datum, &resampling, zoom_m, &input, src, order) {
            Ok(wd) => {
                tracing::info!(
                    sheet = id,
                    step = wd.stats.grid_step,
                    err_px = format!("{:.4}", wd.stats.max_err_px),
                    decode_s = format!("{:.2}", wd.stats.decode_secs),
                    transform_s = format!("{:.2}", wd.stats.transform_secs),
                    resample_s = format!("{:.2}", wd.stats.resample_secs),
                    "rust warp"
                );
                engine = "rust";
                rust_buf = Some((wd.w, wd.h, wd.extent, wd.bsq));
            }
            Err(e) => tracing::warn!(sheet = id, "rust warp unavailable, using gdalwarp: {e:#}"),
        }
    }
    let raw_like = use_raw || rust_buf.is_some();
    let warp_target = if raw_like {
        match histopo_core::sys::raw_scratch_dir(ctx.cfg.clip.scratch_dir.as_deref(), &ctx.cfg.work_dir(), ctx.cfg.clip.effective_jobs()) {
            Some(d) => d.join(histopo_core::sys::unique_scratch_name(id)),
            None => dir.join(format!("{id}.raw.tmp.tif")),
        }
    } else {
        tmp.clone()
    };
    if raw_like {
        scratch_files.push(warp_target.clone());
    }
    let threads_opt = format!("NUM_THREADS={}", ctx.cfg.clip.effective_threads().max(1));
    if rust_buf.is_none() {
        let mut args: Vec<std::ffi::OsString> = vec![
            os("-overwrite"),
            os("-q"),
            os("-of"),
            os("GTiff"),
            os("-cutline"),
            cut_path.as_os_str().into(),
            os("-crop_to_cutline"),
            os("-t_srs"),
            os("EPSG:3857"),
            os("-tr"),
            os(&r),
            os(&r),
            os("-tap"),
            os("-r"),
            os(&resampling),
            os("-dstalpha"),
            os("-multi"),
            os("-wo"),
            os(&threads_opt),
            os("-co"),
            os(if use_raw { "COMPRESS=NONE" } else { "COMPRESS=ZSTD" }),
            os("-co"),
            os("TILED=YES"),
            os("-co"),
            os("BIGTIFF=IF_SAFER"),
        ];
        if !use_raw {
            args.extend([os("-co"), os("PREDICTOR=2")]);
        }
        if let Some(wm) = ctx.cfg.clip.effective_warp_mem_mb() {
            args.extend([os("-wm"), os(&wm.to_string())]);
        }
        if let Some(cm) = ctx.cfg.clip.effective_cache_mb() {
            args.extend([os("--config"), os("GDAL_CACHEMAX"), os(&cm.to_string())]);
        }
        args.extend([input.as_os_str().into(), warp_target.as_os_str().into()]);
        if order > 0 {
            args.splice(0..0, [os("-order"), os(&order.to_string())]);
        }
        ctx.gdal.run("gdalwarp", &args).map_err(WarpError::Warp)?;
    }
    let mut qa_stats = None;
    let mut grid_rec = None;
    let mut known_bounds: Option<(u64, u64, [f64; 4])> = None;
    if raw_like {
        let mut handled_in_mem = false;
        let mut wrote_zstd_directly = false;
        let from_rust = rust_buf.is_some();
        let readback = match rust_buf.take() {
            Some(b) => Ok(b),
            None => histopo_core::raster::read_rgba_bsq_and_bounds(&warp_target),
        };
        if let Ok((bw, bh, ext, mut bsq)) = readback {
            handled_in_mem = true;
            if has_lut {
                let lut = color_corr.as_ref().map(|c| c.build_lut());
                let n = bw * bh;
                let (r_p, rest) = bsq.split_at_mut(n);
                let (g_p, rest) = rest.split_at_mut(n);
                let (b_p, a_p) = rest.split_at_mut(n);
                let inv_w = if bw > 1 { 2.0 / (bw as f64 - 1.0) } else { 0.0 };
                let inv_h = if bh > 1 { 2.0 / (bh as f64 - 1.0) } else { 0.0 };
                for y in 0..bh {
                    let v = y as f64 * inv_h - 1.0;
                    let row = y * bw;
                    for x in 0..bw {
                        let idx = row + x;
                        if a_p[idx] == 0 {
                            continue;
                        }
                        let u = x as f64 * inv_w - 1.0;
                        let mut px = [r_p[idx], g_p[idx], b_p[idx]];
                        if let Some(sp) = &color_plane {
                            px = sp.apply(u, v, px);
                        }
                        if let Some(l) = &lut {
                            px = l.eval_u8(px);
                        }
                        r_p[idx] = px[0];
                        g_p[idx] = px[1];
                        b_p[idx] = px[2];
                    }
                }
            }
            let edge_rep = histopo_core::edge::scrub_neatline_fringe(&mut bsq, bw, bh);
            if edge_rep.pixels > 0 {
                tracing::debug!(sheet = id, sides = ?edge_rep.sides, pixels = edge_rep.pixels, "scrubbed neatline fringe");
            }
            qa_stats = Some(histopo_core::model::analyze_rgba_bsq(&bsq, bw, bh, ctx.cfg.qa.white_threshold));
            let mut grid_changed = false;
            if ctx.cfg.mosaic.remove_grid {
                match histopo_core::grid::process_bsq_in_place(ctx.gdal, &mut bsq, bw, bh, ext, zoom_m, sheet, ctx.cfg.mosaic.remove_red_grid) {
                    Ok((rep, changed)) => {
                        grid_changed = changed;
                        grid_rec = Some(histopo_core::model::ClippedGridRecord {
                            version: histopo_core::grid::GRID_VERSION,
                            allow_red: ctx.cfg.mosaic.remove_red_grid,
                            report: rep,
                        });
                    }
                    Err(e) => tracing::warn!(sheet = id, "grid removal in clip failed, deferring to mosaic: {e:#}"),
                }
            }
            if histopo_core::raster::write_rgba_bsq_tiled_zstd_geotiff(&tmp, bw, bh, &bsq, ext).is_ok() {
                wrote_zstd_directly = true;
                known_bounds = Some((bw as u64, bh as u64, ext));
            } else if has_lut || grid_changed || from_rust || edge_rep.pixels > 0 {
                histopo_core::raster::write_rgba_bsq_geotiff_compressed(&warp_target, bw, bh, &bsq, ext, false)
                    .map_err(|e| other(e.context("writing calibrated/cleaned raster")))?;
            }
        }
        if !handled_in_mem && has_lut {
            let lut = color_corr.as_ref().map(|c| c.build_lut());
            histopo_core::raster::transform_uncompressed_rgba_tif(&warp_target, |u, v, px| {
                let p = match &color_plane {
                    Some(sp) => sp.apply(u, v, px),
                    None => px,
                };
                match &lut {
                    Some(l) => l.eval_u8(p),
                    None => p,
                }
            })
            .map_err(|e| other(e.context("applying 3D colour LUT")))?;
        }
        if !wrote_zstd_directly {
            let t_args: Vec<std::ffi::OsString> = vec![
                os("-q"),
                os("-co"),
                os("COMPRESS=ZSTD"),
                os("-co"),
                os("PREDICTOR=2"),
                os("-co"),
                os("TILED=YES"),
                os("-co"),
                os("BIGTIFF=IF_SAFER"),
                os("-co"),
                os(&threads_opt),
                warp_target.as_os_str().into(),
                tmp.as_os_str().into(),
            ];
            ctx.gdal.run("gdal_translate", &t_args).map_err(WarpError::Warp)?;
        }
        let _ = std::fs::remove_file(&warp_target);
    }
    std::fs::rename(&tmp, &final_path).map_err(|e| other(e.into()))?;

    let (w, h, extent) = if let Some(kb) = known_bounds {
        kb
    } else if let Ok((tw, th, ext)) = histopo_core::raster::read_geotiff_bounds(&final_path) {
        (tw as u64, th as u64, ext)
    } else {
        let oinfo = ctx.gdal.info_json(&final_path).map_err(|e| other(e.context("reading back output")))?;
        let size: Vec<u64> = oinfo.get("size").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
        let gt: Vec<f64> = oinfo.get("geoTransform").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
        if size.len() != 2 || gt.len() != 6 {
            return Err(other(anyhow!("output has no size/geoTransform")));
        }
        let (w, h) = (size[0], size[1]);
        (w, h, [gt[0], gt[3] + gt[5] * h as f64, gt[0] + gt[1] * w as f64, gt[3]])
    };
    let out_bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    let abs = std::fs::canonicalize(&final_path).unwrap_or(final_path.clone());
    let sidecar = ClippedSheet {
        scan_id: id,
        band: band.to_string(),
        path: abs.to_string_lossy().into_owned(),
        hash: input_hash_fill(sheet, band, ctx.cfg, ctx.overrides.shift_for(id), ctx.overrides.datum_for(id).as_ref(), fill),
        zoom,
        res: geom::zoom_res(zoom),
        native_res_3857: native,
        file_datum: datum.clone(),
        extent,
        width: w as u32,
        height: h as u32,
        seconds: start.elapsed().as_secs_f64(),
        raw_bytes,
        pruned: false,
        color: color_rec,
        distortion: dist_rec,
        qa_stats,
        grid: grid_rec,
        fill_region: fill.cloned(),
        georef: sheet.is_geopdf().then(|| "self".to_string()),
    };
    write_json(&ctx.layout.clipped_meta(band, id), &sidecar).map_err(other)?;
    Ok((out_bytes, engine))
}

/// Try the in-process warp for one sheet. `Err` = unsupported or failed; the caller runs gdalwarp.
#[allow(clippy::too_many_arguments)]
fn rust_warp(
    ctx: &Ctx,
    sheet: &Sheet,
    fill: Option<&FillRegion>,
    info: &serde_json::Value,
    datum: &Datum,
    resampling: &str,
    res: f64,
    transform_src: &Path,
    pixel_src: &Path,
    order: u8,
) -> Result<rustwarp::Warped> {
    let kernel = rustwarp::Kernel::parse(resampling).ok_or_else(|| anyhow!("resampling '{resampling}' is not implemented in the rust warp"))?;
    if is_paletted(info) {
        bail!("paletted source");
    }
    let bands = info.get("bands").and_then(|b| b.as_array()).ok_or_else(|| anyhow!("no band info"))?;
    if bands.len() != 3 {
        bail!("{} bands (rust warp needs 3)", bands.len());
    }
    for b in bands {
        if b.get("type").and_then(|t| t.as_str()) != Some("Byte") {
            bail!("non-Byte band");
        }
        if b.get("noDataValue").is_some() {
            bail!("source has a NoData value");
        }
        if let Some(flags) = b.pointer("/mask/flags").and_then(|f| f.as_array()) {
            if flags.iter().any(|f| f.as_str() != Some("ALL_VALID")) {
                bail!("source has a mask band");
            }
        }
    }
    let size: Vec<usize> = info.get("size").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x as usize).collect()).unwrap_or_default();
    if size.len() != 2 {
        bail!("no raster size");
    }
    rustwarp::warp(&rustwarp::Params {
        gdal: ctx.gdal,
        transform_src,
        pixel_src,
        order,
        bounds: &sheet.bounds,
        fill,
        datum,
        densify: ctx.cfg.clip.densify,
        res,
        kernel,
        src_size: (size[0], size[1]),
    })
}

/// Resolve `clip.resampling`. "auto": bilinear when the target pixel is close to native
/// (sharp, no blocky upsampling), average when it is a real downsample (antialiased).
pub fn resampling_for(configured: &str, native: f64, target: f64) -> String {
    if configured != "auto" {
        return configured.to_string();
    }
    if native > 0.0 && target / native > 1.2 {
        "average".into()
    } else {
        "bilinear".into()
    }
}

fn os(s: &str) -> std::ffi::OsString {
    s.into()
}

/// Downloads that finish while clip runs (fetch -> clip pipelining).
pub struct Arrivals {
    /// Sheets whose source is being downloaded; each is clipped once announced on `rx`.
    pub expected: BTreeSet<u64>,
    /// `(scan_id, ok)` per finished download. Failed ones are skipped (the caller quarantines them).
    pub rx: std::sync::mpsc::Receiver<(u64, bool)>,
    /// Called once per message, after that sheet's raw file is no longer needed.
    pub release: Box<dyn Fn() + Send + Sync>,
}

/// Clip all plan sheets. Updates the quarantine, writes sidecars, deletes raw downloads after
/// a successful clip unless `cfg.fetch.keep_downloads`. Does not write reports/clip.json.
pub fn run_clip(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides, resume: bool) -> Result<ClipReport> {
    run_clip_streaming(gdal, cfg, layout, plan, overrides, resume, None)
}

/// Median native resolution -> band zoom.
fn band_res_from(samples: &mut [f64], cfg: &Config) -> Option<BandRes> {
    if samples.is_empty() {
        return None;
    }
    let med = median(samples);
    let zoom = geom::pick_zoom(med, cfg.clip.upsample_tolerance);
    Some(BandRes { zoom, res: geom::zoom_res(zoom), native_median: med, samples: samples.len() })
}

/// Up to `n` items spread evenly over `v` (deterministic sample).
fn spread<T: Copy>(v: &[T], n: usize) -> Vec<T> {
    if v.len() <= n {
        return v.to_vec();
    }
    (0..n).map(|i| v[i * (v.len() - 1) / (n - 1).max(1)]).collect()
}

/// As `run_clip`, but sheets in `arrivals.expected` are clipped as their downloads finish.
/// Band zoom must be known before the first clip: it comes from sources already on disk and
/// sidecars, else from header-only probes of a few sheets at their URL, else the previous
/// band_res.json; a band with none of those waits for all of its downloads.
#[allow(clippy::too_many_arguments)]
pub fn run_clip_streaming(
    gdal: &Gdal,
    cfg: &Config,
    layout: &Layout,
    plan: &Plan,
    overrides: &Overrides,
    resume: bool,
    arrivals: Option<Arrivals>,
) -> Result<ClipReport> {
    let start = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(cfg.clip.effective_jobs().max(1)).build().context("building rayon pool")?;

    let mut quarantine = Quarantine::load(layout);
    quarantine.clear_stage("clip");

    // Plan sheets to process, skipping ones quarantined by another stage.
    let work: Vec<(&Sheet, &String)> = plan
        .sheet_band
        .iter()
        .filter_map(|(id, band)| plan.sheets.get(id).map(|s| (s, band)))
        .filter(|(s, _)| !quarantine.contains(s.scan_id))
        .collect();
    let expected: BTreeSet<u64> = arrivals.as_ref().map(|a| a.expected.clone()).unwrap_or_default();

    // Probe sources already on disk (expected ones may still be replaced by the download).
    let mut probes: BTreeMap<u64, Probe> = pool.install(|| {
        work.par_iter()
            .filter(|(s, b)| !expected.contains(&s.scan_id) && pinned_zoom(cfg, b).is_none() && layout.existing_download_path(s.scan_id).exists())
            .filter_map(|(s, _)| match probe_inner(gdal, &layout.existing_download_path(s.scan_id), s) {
                Ok(p) => Some((s.scan_id, p)),
                Err(e) => {
                    tracing::warn!("probe of {} failed: {e:#}", s.scan_id);
                    None
                }
            })
            .collect::<Vec<_>>()
            .into_iter()
            .collect()
    });

    // Band zoom.
    let previous: BTreeMap<String, BandRes> = read_json(&layout.report("band_res")).unwrap_or_default();
    let mut bands: Vec<&String> = work.iter().map(|(_, b)| *b).collect();
    bands.sort();
    bands.dedup();
    let mut zooms: BTreeMap<String, u8> = BTreeMap::new();
    for band in bands {
        if let Some(z) = pinned_zoom(cfg, band) {
            tracing::info!(band = %band, zoom = z, "band zoom pinned by config: probes skipped");
            zooms.insert(band.clone(), z);
            continue;
        }
        let primary_scales: &[u32] = cfg.band(band).map(|bc| bc.scales.as_slice()).unwrap_or(&[]);
        let mut samples = Vec::new();
        for &prefer_primary in &[true, false] {
            if !samples.is_empty() {
                break;
            }
            for (s, b) in work.iter().filter(|(_, b)| *b == band) {
                if prefer_primary && !primary_scales.is_empty() && !primary_scales.contains(&s.scale) {
                    continue;
                }
                if let Some(n) = probes.get(&s.scan_id).and_then(|p| p.native) {
                    samples.push(n);
                } else if let Some(sc) = read_sidecar(layout, b, s.scan_id).filter(|sc| sc.native_res_3857 > 0.0) {
                    samples.push(sc.native_res_3857);
                }
            }
        }
        if samples.is_empty() {
            let mut pending: Vec<&Sheet> = work
                .iter()
                .filter(|(s, b)| *b == band && expected.contains(&s.scan_id) && (primary_scales.is_empty() || primary_scales.contains(&s.scale)))
                .map(|(s, _)| *s)
                .collect();
            if pending.is_empty() {
                pending = work.iter().filter(|(s, b)| *b == band && expected.contains(&s.scan_id)).map(|(s, _)| *s).collect();
            }
            let picks = spread(&pending, 5);
            samples = pool.install(|| {
                picks
                    .par_iter()
                    .filter_map(|s| match probe_sheet_source(gdal, layout, s) {
                        Ok(p) => p.native,
                        Err(e) => {
                            tracing::warn!("remote probe of {} failed: {e:#}", s.scan_id);
                            None
                        }
                    })
                    .collect()
            });
        }
        if let Some(br) = band_res_from(&mut samples, cfg) {
            zooms.insert(band.clone(), br.zoom);
        } else if let Some(prev) = previous.get(band) {
            zooms.insert(band.clone(), prev.zoom);
        }
    }

    // Per-sheet phase.
    let ctx = Ctx { gdal, cfg, layout, overrides, fills: &plan.fill_regions, resume };
    let outcomes: std::sync::Mutex<Vec<Outcome>> = std::sync::Mutex::new(Vec::new());
    let push = |o: Outcome| outcomes.lock().expect("outcomes lock").push(o);
    let mut deferred: Vec<(&Sheet, &String)> = Vec::new();
    pool.in_place_scope(|sc| {
        for &(s, b) in work.iter().filter(|(s, _)| !expected.contains(&s.scan_id)) {
            let (probe, zoom, ctx, push) = (probes.remove(&s.scan_id), zooms.get(b.as_str()).copied(), &ctx, &push);
            sc.spawn(move |_| push(clip_one(ctx, s, b, probe, zoom)));
        }
        let Some(a) = arrivals.as_ref() else { return };
        let release: &(dyn Fn() + Send + Sync) = &*a.release;
        let by_id: BTreeMap<u64, (&Sheet, &String)> = work.iter().filter(|(s, _)| expected.contains(&s.scan_id)).map(|&(s, b)| (s.scan_id, (s, b))).collect();
        let mut seen = BTreeSet::new();
        for (id, ok) in a.rx.iter() {
            seen.insert(id);
            let Some(&(s, b)) = by_id.get(&id).filter(|_| ok) else {
                (a.release)();
                continue;
            };
            match zooms.get(b.as_str()).copied() {
                Some(z) => {
                    let (ctx, push) = (&ctx, &push);
                    sc.spawn(move |_| {
                        push(clip_one(ctx, s, b, None, Some(z)));
                        release();
                    });
                }
                None => {
                    // Zoom unknown: hold until all downloads are in. Release now so fetch can't stall.
                    (a.release)();
                    deferred.push((s, b));
                }
            }
        }
        // Expected but never announced (fetch task died): clip_one reports missing_source.
        deferred.extend(by_id.iter().filter(|(id, _)| !seen.contains(*id)).map(|(_, v)| *v));
    });
    if !deferred.is_empty() {
        let mut by_band: BTreeMap<&String, Vec<f64>> = BTreeMap::new();
        let local: BTreeMap<u64, Probe> = pool.install(|| {
            deferred
                .par_iter()
                .filter(|(s, _)| layout.existing_download_path(s.scan_id).exists())
                .filter_map(|(s, _)| probe_inner(gdal, &layout.existing_download_path(s.scan_id), s).ok().map(|p| (s.scan_id, p)))
                .collect::<Vec<_>>()
                .into_iter()
                .collect()
        });
        for (s, b) in &deferred {
            if let Some(n) = local.get(&s.scan_id).and_then(|p| p.native) {
                by_band.entry(b).or_default().push(n);
            }
        }
        for (b, mut v) in by_band {
            if !zooms.contains_key(b.as_str()) {
                if let Some(br) = band_res_from(&mut v, cfg) {
                    zooms.insert(b.clone(), br.zoom);
                }
            }
        }
        let mut local = local;
        let items: Vec<(&Sheet, &String, Option<Probe>)> = deferred.iter().map(|&(s, b)| (s, b, local.remove(&s.scan_id))).collect();
        let more: Vec<Outcome> = pool.install(|| {
            items.into_par_iter().map(|(s, b, p)| clip_one(&ctx, s, b, p, zooms.get(b.as_str()).copied())).collect()
        });
        outcomes.lock().expect("outcomes lock").extend(more);
    }
    let mut outcomes = outcomes.into_inner().expect("outcomes lock");
    outcomes.sort_by_key(|o| o.rec.scan_id);

    // band_res report: zoom used + median of every native resolution seen.
    let mut band_res: BTreeMap<String, BandRes> = BTreeMap::new();
    for (band, &zoom) in &zooms {
        let mut v: Vec<f64> = outcomes.iter().filter(|o| &o.rec.band == band).filter_map(|o| o.native).collect();
        match band_res_from(&mut v, cfg) {
            Some(mut br) => {
                if br.zoom != zoom && pinned_zoom(cfg, band).is_none() {
                    tracing::warn!(band = %band, used = zoom, full_median = br.zoom, "band zoom from early sample differs from the full median");
                }
                br.zoom = zoom;
                br.res = geom::zoom_res(zoom);
                band_res.insert(band.clone(), br);
            }
            None => {
                let prev = previous.get(band).cloned().unwrap_or(BandRes { zoom, res: geom::zoom_res(zoom), native_median: 0.0, samples: 0 });
                band_res.insert(band.clone(), prev);
            }
        }
    }
    write_json(&layout.report("band_res"), &band_res)?;

    let mut report = ClipReport { band_res, sheets: Vec::new(), done: 0, reused: 0, quarantined: 0, missing: 0, errors: 0, seconds: 0.0 };
    for o in outcomes {
        match o.rec.status.as_str() {
            "done" => report.done += 1,
            "reused" => report.reused += 1,
            "quarantined" => report.quarantined += 1,
            "missing_source" => report.missing += 1,
            _ => report.errors += 1,
        }
        if let Some((check, reason)) = o.quarantine {
            quarantine.add(o.rec.scan_id, "clip", &check, reason);
        }
        report.sheets.push(o.rec);
    }
    quarantine.save(layout)?;
    report.seconds = start.elapsed().as_secs_f64();
    Ok(report)
}

/// Share of woodland-tint pixels in a scan, measured on the whole sheet at low resolution.
/// Woodland = clearly greener-than-blue relative to the sheet's own paper colour, so a
/// yellowed paper cast does not count. Used to pick between scans of the same edition.
pub fn woodland_share(gdal: &Gdal, url: &str, tmp_dir: &Path) -> Result<f64> {
    let path = if url.starts_with("http://") || url.starts_with("https://") { format!("/vsicurl/{url}") } else { url.to_string() };
    let cfgs = ["--config", "GDAL_DISABLE_READDIR_ON_OPEN", "EMPTY_DIR", "--config", "GDAL_HTTP_USERAGENT", "histopo/0.1"];
    let mut a: Vec<&str> = cfgs.to_vec();
    a.extend(["-json", &path]);
    let info: serde_json::Value = serde_json::from_str(&gdal.run("gdalinfo", &a)?)?;
    let (w, h) = (info["size"][0].as_u64().unwrap_or(0), info["size"][1].as_u64().unwrap_or(0));
    anyhow::ensure!(w > 0 && h > 0, "no size for {url}");
    let palette = info["bands"][0]["colorInterpretation"].as_str() == Some("Palette");
    let nb = info["bands"].as_array().map(|b| b.len()).unwrap_or(0);
    anyhow::ensure!(palette || nb >= 3, "unexpected band layout for {url}");
    // Whole sheet at ~800 px wide: served from the source's internal overviews when present
    // (HTMC GeoTIFFs are tiled with overviews), so only a few hundred KB are read.
    let ow = 800u64.min(w);
    let oh = (h * ow / w).max(1);
    std::fs::create_dir_all(tmp_dir)?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let out = tmp_dir.join(format!("wood_{}_{}.bin", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let (ows, ohs) = (ow.to_string(), oh.to_string());
    // EMPTY_DIR would also hide the local output dir from the ENVI writer (exit 1).
    let mut args: Vec<&str> = vec!["--config", "CPL_VSIL_CURL_ALLOWED_EXTENSIONS", ".tif", "--config", "GDAL_HTTP_USERAGENT", "histopo/0.1"];
    // (no -r: default nearest; an explicit "-r nearest" makes this GDAL build exit 1 on /vsicurl/)
    args.extend(["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-ot", "Byte", "-outsize", &ows, &ohs]);
    if palette {
        args.extend(["-expand", "rgb"]);
    } else {
        args.extend(["-b", "1", "-b", "2", "-b", "3"]);
    }
    let outs = out.display().to_string();
    args.extend([path.as_str(), outs.as_str()]);
    gdal.run("gdal_translate", &args)?;
    let raw = std::fs::read(&out);
    for ext in ["hdr", "bin.aux.xml"] {
        let _ = std::fs::remove_file(out.with_extension(ext));
    }
    let _ = std::fs::remove_file(&out);
    let raw = raw?;
    let n = (ow * oh) as usize;
    anyhow::ensure!(raw.len() >= 3 * n, "short woodland sample");
    let px: Vec<[f64; 3]> = (0..n).map(|i| [raw[i] as f64, raw[n + i] as f64, raw[2 * n + i] as f64]).collect();
    Ok(woodland_share_of(&px))
}

/// See `woodland_share`. Paper = most common bright colour (16-level bins).
pub fn woodland_share_of(px: &[[f64; 3]]) -> f64 {
    if px.is_empty() {
        return 0.0;
    }
    let lum = |c: &[f64; 3]| 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    let mut hist = vec![0usize; 4096];
    for p in px.iter().filter(|p| lum(p) > 150.0) {
        hist[((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4)] += 1;
    }
    let Some((bin, _)) = hist.iter().enumerate().max_by_key(|(_, c)| **c) else { return 0.0 };
    let paper = [((bin >> 8) * 16 + 8) as f64, (((bin >> 4) & 15) * 16 + 8) as f64, ((bin & 15) * 16 + 8) as f64];
    let pgb = paper[1] - paper[2];
    let wood = px.iter().filter(|p| p[1] - p[2] > pgb + 25.0 && p[1] >= p[0] - 15.0 && lum(p) < lum(&paper) - 6.0 && lum(p) > 110.0).count();
    wood as f64 / px.len() as f64
}

#[cfg(test)]
mod woodland_tests {
    use super::woodland_share_of;
    #[test]
    fn woodland_vs_yellowed_paper() {
        let mut white = vec![[248.0, 246.0, 236.0]; 900];
        white.extend(vec![[120.0, 80.0, 50.0]; 100]); // brown contours
        let mut yellowed = vec![[240.0, 235.0, 180.0]; 1000];
        yellowed.extend(vec![[100.0, 90.0, 60.0]; 50]);
        let mut green = vec![[248.0, 246.0, 236.0]; 600];
        green.extend(vec![[210.0, 240.0, 170.0]; 400]);
        assert!(woodland_share_of(&white) < 0.01);
        assert!(woodland_share_of(&yellowed) < 0.01);
        assert!(woodland_share_of(&green) > 0.3);
    }
}

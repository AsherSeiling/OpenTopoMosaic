//! histopo-clip: one gdalwarp per sheet. Neatline cutline (catalog corners, in the map's own
//! datum, densified) -> EPSG:3857 at the band's web zoom resolution, lossless ZSTD GeoTIFF
//! with alpha. See docs/specs/clip.md.

use anyhow::{anyhow, bail, Context, Result};
use histopo_core::config::ClipConfig;
use histopo_core::geom;
use histopo_core::hash::hash_json;
use histopo_core::overrides::Shift;
use histopo_core::report::{read_json, write_json};
use histopo_core::{ClippedSheet, Config, Datum, Gdal, Layout, Overrides, Plan, Quarantine, Sheet};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Bump when the clip algorithm changes in a way that invalidates earlier outputs.
pub const CLIP_VERSION: u32 = 1;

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
}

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
    let info = gdal.info_json(src)?;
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
pub fn input_hash(sheet: &Sheet, band: &str, cfg: &ClipConfig, shift: Option<Shift>) -> String {
    hash_json(&(CLIP_VERSION, sheet.scan_id, band, sheet.bounds, &sheet.datum, cfg.densify, &cfg.resampling, shift))
}

fn read_sidecar(layout: &Layout, band: &str, id: u64) -> Option<ClippedSheet> {
    read_json::<ClippedSheet>(&layout.clipped_meta(band, id)).ok()
}

fn sidecar_reusable(layout: &Layout, sheet: &Sheet, band: &str, cfg: &Config, ov: &Overrides, zoom: Option<u8>) -> Option<ClippedSheet> {
    let sc = read_sidecar(layout, band, sheet.scan_id)?;
    let hash = input_hash(sheet, band, &cfg.clip, ov.shift_for(sheet.scan_id));
    if sc.hash != hash || !layout.clipped_path(band, sheet.scan_id).exists() {
        return None;
    }
    let z = zoom.unwrap_or_else(|| geom::pick_zoom(sc.native_res_3857, cfg.clip.upsample_tolerance));
    (sc.zoom == z).then_some(sc)
}

/// Sheets in the plan that need their raw GeoTIFF (no reusable clipped output).
pub fn needs_source(cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides, resume: bool) -> Vec<u64> {
    let q = Quarantine::load(layout);
    let mut out = Vec::new();
    for (&id, band) in &plan.sheet_band {
        let Some(sheet) = plan.sheets.get(&id) else { continue };
        // Entries from the clip stage are re-evaluated on the next run, so they still need the source.
        if q.entries.iter().any(|e| e.scan_id == id && e.stage != "clip") {
            continue;
        }
        if resume && sidecar_reusable(layout, sheet, band, cfg, overrides, None).is_some() {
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
    match d {
        Datum::Nad27 => "NAD27".into(),
        Datum::Nad83 => "NAD83".into(),
        Datum::Other(s) => s.clone(),
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

struct Outcome {
    rec: SheetClipRecord,
    quarantine: Option<(String, String)>,
}

struct Ctx<'a> {
    gdal: &'a Gdal,
    cfg: &'a Config,
    layout: &'a Layout,
    overrides: &'a Overrides,
    resume: bool,
    zooms: &'a BTreeMap<String, BandRes>,
    probes: &'a BTreeMap<u64, Probe>,
}

fn clip_one(ctx: &Ctx, sheet: &Sheet, band: &str) -> Outcome {
    let start = Instant::now();
    let id = sheet.scan_id;
    let src = ctx.layout.download_path(id);
    let mut rec = SheetClipRecord {
        scan_id: id,
        band: band.to_string(),
        status: "error".into(),
        check: None,
        error: None,
        seconds: 0.0,
        raw_mb: 0.0,
        out_mb: 0.0,
    };
    let zoom = ctx.zooms.get(band).map(|b| b.zoom);
    let has_src = src.exists();
    let mut quarantine = None;

    let res = (|| -> Result<()> {
        if ctx.resume {
            if let Some(z) = zoom {
                if let Some(sc) = sidecar_reusable(ctx.layout, sheet, band, ctx.cfg, ctx.overrides, Some(z)) {
                    rec.status = "reused".into();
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
        let probe = ctx.probes.get(&id).ok_or_else(|| anyhow!("source was not probed"))?;

        // CRS checks.
        let cat = sheet.catalog_datum();
        let file_datum = match &probe.datum {
            None => {
                quarantine = Some(("no_crs".to_string(), "source GeoTIFF has no CRS".to_string()));
                None
            }
            Some(d) => {
                if matches!(cat, Datum::Other(_)) {
                    quarantine = Some(("crs".to_string(), format!("catalog datum '{}' is not NAD27/NAD83", sheet.datum)));
                } else if *d != cat {
                    quarantine = Some((
                        "crs".to_string(),
                        format!("file {}, catalog {} (datum string '{}')", datum_name(d), datum_name(&cat), sheet.datum),
                    ));
                }
                Some(d.clone())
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
        let result = warp_sheet(ctx, sheet, band, zoom, &src, &probe.info, &datum, &cut_path, &mut scratch_files, raw_bytes, start);
        for f in &scratch_files {
            let _ = std::fs::remove_file(f);
        }
        match result {
            Ok(out_bytes) => {
                rec.status = "done".into();
                rec.out_mb = mb(out_bytes);
                finish_src(ctx, &src);
            }
            Err(WarpError::Warp(e)) => {
                let _ = std::fs::remove_file(ctx.layout.clipped_dir(band).join(format!("{id}.tmp.tif")));
                quarantine = Some(("warp".to_string(), e.to_string()));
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
    Outcome { rec, quarantine }
}

fn finish_src(ctx: &Ctx, src: &Path) {
    if !ctx.cfg.fetch.keep_downloads {
        let _ = std::fs::remove_file(src);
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

enum WarpError {
    Warp(anyhow::Error),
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
) -> std::result::Result<u64, WarpError> {
    let id = sheet.scan_id;
    let other = WarpError::Other;
    let cut = geom::cutline_geojson(&sheet.bounds, datum, ctx.cfg.clip.densify).ok_or_else(|| other(anyhow!("no geographic CRS for datum")))?;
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

    let dir = ctx.layout.clipped_dir(band);
    std::fs::create_dir_all(&dir).map_err(|e| other(e.into()))?;
    let final_path = ctx.layout.clipped_path(band, id);
    let tmp = dir.join(format!("{id}.tmp.tif"));
    let r = format!("{:.12}", geom::zoom_res(zoom));
    let args: Vec<std::ffi::OsString> = vec![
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
        os(&resampling_for(&ctx.cfg.clip.resampling, ctx.probes.get(&id).and_then(|p| p.native).unwrap_or(0.0), geom::zoom_res(zoom))),
        os("-dstalpha"),
        os("-multi"),
        os("-wo"),
        os(&format!("NUM_THREADS={}", ctx.cfg.clip.threads_per_job.max(1))),
        os("-co"),
        os("COMPRESS=ZSTD"),
        os("-co"),
        os("PREDICTOR=2"),
        os("-co"),
        os("TILED=YES"),
        os("-co"),
        os("BIGTIFF=IF_SAFER"),
        input.as_os_str().into(),
        tmp.as_os_str().into(),
    ];
    ctx.gdal.run("gdalwarp", &args).map_err(WarpError::Warp)?;
    std::fs::rename(&tmp, &final_path).map_err(|e| other(e.into()))?;

    let oinfo = ctx.gdal.info_json(&final_path).map_err(|e| other(e.context("reading back output")))?;
    let size: Vec<u64> = oinfo.get("size").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_u64()).collect()).unwrap_or_default();
    let gt: Vec<f64> = oinfo.get("geoTransform").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
    if size.len() != 2 || gt.len() != 6 {
        return Err(other(anyhow!("output has no size/geoTransform")));
    }
    let (w, h) = (size[0], size[1]);
    let extent = [gt[0], gt[3] + gt[5] * h as f64, gt[0] + gt[1] * w as f64, gt[3]];
    let out_bytes = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    let abs = std::fs::canonicalize(&final_path).unwrap_or(final_path.clone());
    let native = ctx.probes.get(&id).and_then(|p| p.native).unwrap_or(0.0);
    let sidecar = ClippedSheet {
        scan_id: id,
        band: band.to_string(),
        path: abs.to_string_lossy().into_owned(),
        hash: input_hash(sheet, band, &ctx.cfg.clip, ctx.overrides.shift_for(id)),
        zoom,
        res: geom::zoom_res(zoom),
        native_res_3857: native,
        file_datum: datum.clone(),
        extent,
        width: w as u32,
        height: h as u32,
        seconds: start.elapsed().as_secs_f64(),
        raw_bytes,
    };
    write_json(&ctx.layout.clipped_meta(band, id), &sidecar).map_err(other)?;
    Ok(out_bytes)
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

/// Clip all plan sheets. Updates the quarantine, writes sidecars, deletes raw downloads after
/// a successful clip unless `cfg.fetch.keep_downloads`. Does not write reports/clip.json.
pub fn run_clip(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides, resume: bool) -> Result<ClipReport> {
    let start = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(cfg.clip.jobs.max(1)).build().context("building rayon pool")?;

    let mut quarantine = Quarantine::load(layout);
    quarantine.clear_stage("clip");

    // Plan sheets to process, skipping ones quarantined by another stage.
    let work: Vec<(&Sheet, &String)> = plan
        .sheet_band
        .iter()
        .filter_map(|(id, band)| plan.sheets.get(id).map(|s| (s, band)))
        .filter(|(s, _)| !quarantine.contains(s.scan_id))
        .collect();

    // Probe phase.
    let probes: BTreeMap<u64, Probe> = pool.install(|| {
        work.par_iter()
            .filter(|(s, _)| layout.download_path(s.scan_id).exists())
            .filter_map(|(s, _)| match probe_inner(gdal, &layout.download_path(s.scan_id), s) {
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
    let mut band_res: BTreeMap<String, BandRes> = BTreeMap::new();
    let mut bands: Vec<&String> = work.iter().map(|(_, b)| *b).collect();
    bands.sort();
    bands.dedup();
    for band in bands {
        let mut samples = Vec::new();
        for (s, b) in &work {
            if *b != band {
                continue;
            }
            if let Some(n) = probes.get(&s.scan_id).and_then(|p| p.native) {
                samples.push(n);
            } else if let Some(sc) = read_sidecar(layout, band, s.scan_id) {
                if sc.native_res_3857 > 0.0 {
                    samples.push(sc.native_res_3857);
                }
            }
        }
        if samples.is_empty() {
            if let Some(prev) = previous.get(band) {
                band_res.insert(band.clone(), prev.clone());
            }
            continue;
        }
        let n = samples.len();
        let med = median(&mut samples);
        let zoom = geom::pick_zoom(med, cfg.clip.upsample_tolerance);
        band_res.insert(band.clone(), BandRes { zoom, res: geom::zoom_res(zoom), native_median: med, samples: n });
    }
    write_json(&layout.report("band_res"), &band_res)?;

    // Per-sheet phase.
    let ctx = Ctx { gdal, cfg, layout, overrides, resume, zooms: &band_res, probes: &probes };
    let outcomes: Vec<Outcome> = pool.install(|| work.par_iter().map(|(s, b)| clip_one(&ctx, s, b)).collect());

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

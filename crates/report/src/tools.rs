//! Dedicated per-tool PDF reports written to `<aoi>/reports/pdf/<tool>_report.pdf`
//! (and `<work>/catalog/reports/catalog_report.pdf` for `catalog sync`).

use crate::{aoi_rings, decade_color, f, hms, s, save_pdf_file, year_stats, yr, Doc, M, PT, PW};
use anyhow::Result;
use histopo_core::report::read_json;
use histopo_core::{Config, Layout, Plan, Quarantine, Sheet};
use serde_json::Value;
use std::path::PathBuf;

fn now_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string()
}

fn new_tool_doc(tool: &str, aoi: &str, subtitle: &str) -> Result<Doc> {
    let ts = now_utc();
    let mut d = Doc::new(&format!("histopo {tool} report - {aoi}"), format!("histopo {tool}  |  {aoi}  |  {ts}"))?;
    d.line(&format!("histopo {tool} report: {aoi}"), 18.0, true);
    d.line(subtitle, 8.5, false);
    d.gap(2.0);
    Ok(d)
}

fn num_u64(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

/// 1. Catalog sync PDF (`histopo catalog sync`).
pub fn write_catalog_pdf(layout: &Layout, r: &Value) -> Result<Vec<PathBuf>> {
    let mut d = new_tool_doc("catalog", &layout.aoi_name, "USGS HTMC catalog ingest and schema verification report.")?;
    let facts = vec![
        ("source".into(), s(&r["source"])),
        ("synced at".into(), s(&r["synced_at"])),
        ("rows read".into(), num_u64(&r["rows_read"]).to_string()),
        ("rows inserted".into(), num_u64(&r["rows_inserted"]).to_string()),
        ("rows skipped".into(), num_u64(&r["rows_skipped"]).to_string()),
        ("schema ok".into(), if r["schema_ok"] == true { "yes" } else { "NO" }.into()),
        ("elapsed".into(), hms(f(&r["seconds"]))),
        ("etag".into(), if r["etag"].is_null() { "-".into() } else { s(&r["etag"]) }),
    ];
    d.facts(&facts);
    if !r["url"].is_null() {
        d.line(&format!("Source URL: {}", s(&r["url"])), 8.0, false);
    }
    let cols: Vec<String> = r["columns"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    if !cols.is_empty() {
        d.heading("Schema columns verified");
        let joined = cols.join(", ");
        for chunk in joined.as_bytes().chunks(95) {
            d.line(&String::from_utf8_lossy(chunk), 7.5, false);
        }
    }
    let warns: Vec<Vec<String>> = r["warnings"].as_array().into_iter().flatten().map(|w| vec![s(w)]).collect();
    if !warns.is_empty() {
        d.heading("Warnings");
        d.table(&["warning"], &[180.0], &warns, 7.5);
    }
    let sk: Vec<Vec<String>> = r["skipped_examples"].as_array().into_iter().flatten().map(|w| vec![s(w)]).collect();
    if !sk.is_empty() {
        d.heading("Skipped row samples");
        d.table(&["example"], &[180.0], &sk, 7.5);
    }
    let cat_pdf = layout.catalog_report_pdf();
    save_pdf_file(d, &cat_pdf)?;
    let aoi_pdf = layout.tool_report_pdf("catalog");
    if let Some(p) = aoi_pdf.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::copy(&cat_pdf, &aoi_pdf)?;
    Ok(vec![cat_pdf, aoi_pdf])
}

/// 2. Plan & selection PDF (`histopo plan`).
pub fn write_plan_pdf(cfg: &Config, layout: &Layout, plan: &Plan, cov: &Value, available: &[Sheet]) -> Result<PathBuf> {
    let mut d = new_tool_doc("plan", &cfg.aoi.name, "AOI geometry, band/epoch selection, and coverage summary.")?;
    let ys = year_stats(plan, available);
    let pub_layers = plan.layers.iter().filter(|l| l.publish).count();
    let facts = vec![
        ("AOI geoid".into(), cfg.aoi.geoid.clone()),
        ("selected sheets".into(), plan.sheets.len().to_string()),
        ("published layers".into(), format!("{pub_layers} / {}", plan.layers.len())),
        ("decade policy".into(), format!("{:?}", cfg.decade_policy).to_lowercase()),
        ("edition years".into(), format!("{} - {} (median {})", yr(ys.min), yr(ys.max), yr(ys.median))),
        ("available scans".into(), ys.available_editions.to_string()),
    ];
    d.facts(&facts);

    let layer_rows: Vec<Vec<String>> = cov["layers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|l| {
                    vec![
                        s(&l["epoch"]),
                        s(&l["band"]),
                        if l["published"] == true { "yes".into() } else { "no".into() },
                        format!("{:.1}%", 100.0 * f(&l["coverage"])),
                        format!("{:.1}%", 100.0 * f(&l["aoi_coverage"])),
                        l["sheets"].as_array().map(|a| a.len()).unwrap_or(0).to_string(),
                        l["missing_cells"].as_array().map(|a| a.len()).unwrap_or(0).to_string(),
                        s(&l["reason"]),
                    ]
                })
                .collect()
        })
        .unwrap_or_else(|| {
            plan.layers
                .iter()
                .map(|l| {
                    vec![
                        l.epoch.clone(),
                        l.band.clone(),
                        if l.publish { "yes".into() } else { "no".into() },
                        format!("{:.1}%", 100.0 * l.coverage),
                        format!("{:.1}%", 100.0 * l.aoi_coverage),
                        l.sheets.len().to_string(),
                        l.missing_cells.len().to_string(),
                        if l.publish { "ok".into() } else { "skipped".into() },
                    ]
                })
                .collect()
        });
    if !layer_rows.is_empty() {
        d.heading("Layer coverage plan");
        d.table(&["epoch", "band", "pub", "band%", "AOI%", "sheets", "miss", "reason"], &[24.0, 14.0, 10.0, 15.0, 15.0, 15.0, 12.0, 75.0], &layer_rows, 7.5);
    }

    let excl_rows: Vec<Vec<String>> = cov["excluded"]
        .as_array()
        .into_iter()
        .flatten()
        .take(40)
        .map(|e| vec![num_u64(&e["scan_id"]).to_string(), s(&e["reason"])])
        .collect();
    if !excl_rows.is_empty() {
        d.heading("Excluded candidate scans (sample)");
        d.table(&["scan_id", "reason"], &[28.0, 152.0], &excl_rows, 7.5);
    }

    // Mini quad map coloured by edition decade
    let used: Vec<&Sheet> = ys.used.iter().filter_map(|(id, _)| plan.sheets.get(id)).collect();
    if !used.is_empty() && used.len() <= 800 {
        d.new_page();
        d.line("Planned quads by edition decade", 15.0, true);
        let rings = aoi_rings(layout);
        let (mut w, mut so, mut e, mut n) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for sh in &used {
            w = w.min(sh.bounds.west);
            so = so.min(sh.bounds.south);
            e = e.max(sh.bounds.east);
            n = n.max(sh.bounds.north);
        }
        let k = ((so + n) / 2.0).to_radians().cos().max(0.1);
        let (bw, bh) = (((e - w) * k).max(1e-6), (n - so).max(1e-6));
        let (boxw, boxh) = (PW - 2.0 * M, 180.0f32);
        let scale = (boxw as f64 / bw).min(boxh as f64 / bh);
        let ox = M + (boxw - (bw * scale) as f32) / 2.0;
        let oy = d.y - 4.0 - (bh * scale) as f32;
        let tx = |lon: f64, lat: f64| -> (f32, f32) { (ox + ((lon - w) * k * scale) as f32, oy + ((lat - so) * scale) as f32) };
        for sh in &used {
            let (x0, y0) = tx(sh.bounds.west, sh.bounds.south);
            let (x1, y1) = tx(sh.bounds.east, sh.bounds.north);
            let yv = sh.date_on_map.unwrap_or(0);
            d.rect(x0, y0, (x1 - x0).max(0.4), (y1 - y0).max(0.4), Some(decade_color(yv / 10 * 10)), Some((1.0, 1.0, 1.0)));
            if x1 - x0 >= 12.0 {
                let fs = ((x1 - x0) / 5.5).clamp(5.5, 10.0);
                d.text_at(&yv.to_string(), fs, (x0 + x1) / 2.0 - fs * PT * 1.1, (y0 + y1) / 2.0, true);
            }
        }
        for ring in &rings {
            let pts: Vec<(f32, f32)> = ring.iter().map(|&(x, y)| tx(x, y)).collect();
            d.polyline(&pts, true, (0.1, 0.1, 0.1), 1.0);
        }
    }
    save_pdf_file(d, &layout.tool_report_pdf("plan"))
}

/// 3. Fetch PDF (`histopo run --stage fetch` / `run`).
pub fn write_fetch_pdf(layout: &Layout, r: &Value) -> Result<PathBuf> {
    let mut d = new_tool_doc("fetch", &layout.aoi_name, "Resumable parallel USGS scan downloads & shared-cache hit summary.")?;
    let total_mb = f(&r["total_bytes"]) / 1e6;
    let secs = f(&r["seconds"]);
    let rate = if secs > 0.01 { total_mb / secs } else { 0.0 };
    let facts = vec![
        ("download cache".into(), layout.downloads_dir().display().to_string()),
        ("jobs".into(), num_u64(&r["jobs"]).to_string()),
        ("ok / skipped".into(), format!("{} / {}", num_u64(&r["ok"]), num_u64(&r["skipped"]))),
        ("failed".into(), num_u64(&r["failed"]).to_string()),
        ("bytes handled".into(), format!("{total_mb:.1} MB")),
        ("throughput".into(), format!("{rate:.1} MB/s ({})", hms(secs))),
    ];
    d.facts(&facts);
    let mut outcomes: Vec<&Value> = r["outcomes"].as_array().into_iter().flatten().collect();
    outcomes.sort_by(|a, b| a["ok"].as_bool().cmp(&b["ok"].as_bool()).then_with(|| f(&b["seconds"]).total_cmp(&f(&a["seconds"]))));
    let rows: Vec<Vec<String>> = outcomes
        .into_iter()
        .take(60)
        .map(|o| {
            vec![
                num_u64(&o["scan_id"]).to_string(),
                if o["ok"] == true { if o["skipped"] == true { "cached" } else if o["resumed"] == true { "resumed" } else { "fetched" } } else { "FAIL" }.into(),
                format!("{:.1} MB", f(&o["bytes"]) / 1e6),
                format!("{:.1}s", f(&o["seconds"])),
                num_u64(&o["attempts"]).to_string(),
                o["error"].as_str().unwrap_or("-").into(),
            ]
        })
        .collect();
    if !rows.is_empty() {
        d.heading("Download outcomes (failures & slowest scans first)");
        d.table(&["scan_id", "status", "size", "time", "tries", "note"], &[20.0, 18.0, 20.0, 15.0, 13.0, 94.0], &rows, 7.5);
    }
    save_pdf_file(d, &layout.tool_report_pdf("fetch"))
}

/// 4. Clip PDF (`histopo run --stage clip` / `run`).
pub fn write_clip_pdf(layout: &Layout, r: &Value) -> Result<PathBuf> {
    let mut d = new_tool_doc("clip", &layout.aoi_name, "Neatline crop, distortion GCP correction, colour anchoring, and EPSG:3857 warp.")?;
    let sheets = r["sheets"].as_array().cloned().unwrap_or_default();
    let raw_mb: f64 = sheets.iter().map(|x| f(&x["raw_mb"])).sum();
    let out_mb: f64 = sheets.iter().map(|x| f(&x["out_mb"])).sum();
    let mut facts = vec![
        ("done / reused".into(), format!("{} / {}", num_u64(&r["done"]), num_u64(&r["reused"]))),
        ("quarantined".into(), num_u64(&r["quarantined"]).to_string()),
        ("missing / errors".into(), format!("{} / {}", num_u64(&r["missing"]), num_u64(&r["errors"]))),
        ("raw total".into(), format!("{raw_mb:.1} MB")),
        ("clipped ZSTD".into(), format!("{out_mb:.1} MB")),
        ("elapsed".into(), hms(f(&r["seconds"]))),
    ];
    for (b, v) in r["band_res"].as_object().into_iter().flatten() {
        facts.push((format!("band {b}"), format!("z{} = {:.2} m/px (scan {:.2})", num_u64(&v["zoom"]), f(&v["res"]), f(&v["native_median"]))));
    }
    d.facts(&facts);
    let mut sorted: Vec<&Value> = sheets.iter().collect();
    sorted.sort_by(|a, b| {
        let rank = |s: &str| match s { "error" | "missing_source" => 0, "quarantined" => 1, "done" => 2, _ => 3 };
        rank(a["status"].as_str().unwrap_or("")).cmp(&rank(b["status"].as_str().unwrap_or(""))).then_with(|| f(&b["seconds"]).total_cmp(&f(&a["seconds"])))
    });
    let rows: Vec<Vec<String>> = sorted
        .into_iter()
        .take(65)
        .map(|sh| {
            vec![
                num_u64(&sh["scan_id"]).to_string(),
                s(&sh["band"]),
                s(&sh["status"]),
                format!("{:.1}", f(&sh["raw_mb"])),
                format!("{:.1}", f(&sh["out_mb"])),
                format!("{:.1}s", f(&sh["seconds"])),
                sh["error"].as_str().unwrap_or("-").into(),
            ]
        })
        .collect();
    if !rows.is_empty() {
        d.heading("Sheet clip details (issues & slowest first)");
        d.table(&["scan_id", "band", "status", "raw MB", "out MB", "time", "detail"], &[18.0, 12.0, 22.0, 16.0, 16.0, 14.0, 82.0], &rows, 7.0);
    }
    save_pdf_file(d, &layout.tool_report_pdf("clip"))
}

/// 5. QA PDF (`histopo qa`).
pub fn write_qa_pdf(layout: &Layout, r: &Value, q: &Quarantine) -> Result<PathBuf> {
    let mut d = new_tool_doc("qa", &layout.aoi_name, "Collar residue, footprint offset, CRS verification, and cross-sheet seam QA.")?;
    let facts = vec![
        ("sheets checked".into(), num_u64(&r["sheets_checked"]).to_string()),
        ("carried forward".into(), num_u64(&r["carried_forward"]).to_string()),
        ("sheets failed".into(), num_u64(&r["sheets_failed"]).to_string()),
        ("quarantined".into(), num_u64(&r["sheets_quarantined"]).to_string()),
        ("seams checked".into(), num_u64(&r["seams_checked"]).to_string()),
        ("seams failed".into(), num_u64(&r["seams_failed"]).to_string()),
    ];
    d.facts(&facts);
    if !q.entries.is_empty() {
        d.heading("Quarantine entries");
        let qrows: Vec<Vec<String>> = q.entries.iter().take(60).map(|e| vec![e.scan_id.to_string(), e.stage.clone(), e.check.clone(), e.reason.clone()]).collect();
        d.table(&["scan_id", "stage", "check", "reason"], &[20.0, 18.0, 22.0, 120.0], &qrows, 7.5);
    }
    let sh_rows: Vec<Vec<String>> = r["sheets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|x| x["passed"] != true)
        .take(60)
        .map(|x| {
            vec![
                num_u64(&x["scan_id"]).to_string(),
                format!("{:.2} px", f(&x["offset_px"])),
                x["failures"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("; ")).unwrap_or_default(),
            ]
        })
        .collect();
    if !sh_rows.is_empty() {
        d.heading("QA failures");
        d.table(&["scan_id", "offset", "failures"], &[22.0, 22.0, 136.0], &sh_rows, 7.5);
    }
    save_pdf_file(d, &layout.tool_report_pdf("qa"))
}

/// 6. Mosaic PDF (`histopo run --stage mosaic`).
pub fn write_mosaic_pdf(cfg: &Config, layout: &Layout, r: &Value) -> Result<PathBuf> {
    let mut d = new_tool_doc("mosaic", &cfg.aoi.name, "Colour lookup VRT, grid line removal, seam repair, and COG generation.")?;
    let layers = r["layers"].as_array().cloned().unwrap_or_default();
    let total_mb: f64 = layers.iter().map(|l| f(&l["bytes"])).sum::<f64>() / 1e6;
    let facts = vec![
        ("built / reused".into(), format!("{} / {}", num_u64(&r["built"]), num_u64(&r["reused"]))),
        ("COG output total".into(), format!("{total_mb:.1} MB")),
        ("jpeg quality".into(), cfg.mosaic.jpeg_quality.to_string()),
        ("prune clipped".into(), cfg.mosaic.prune_clipped.to_string()),
        ("colour match".into(), cfg.mosaic.color.enabled.to_string()),
        ("elapsed".into(), hms(f(&r["seconds"]))),
    ];
    d.facts(&facts);
    let mut rows = Vec::new();
    for l in &layers {
        let ep = s(&l["epoch"]);
        let bd = s(&l["band"]);
        let tm = read_json::<Value>(&layout.report(&format!("timing_{ep}_{bd}"))).unwrap_or(Value::Null);
        rows.push(vec![
            format!("{ep}/{bd}"),
            s(&l["status"]),
            format!("{:.1} MB", f(&l["bytes"]) / 1e6),
            l["sheets_used"].as_array().map(|a| a.len()).unwrap_or(0).to_string(),
            hms(f(&tm["color_s"])),
            hms(f(&tm["grid_s"])),
            hms(f(&tm["seams_s"])),
            hms(f(&tm["cog_s"])),
        ]);
    }
    if !rows.is_empty() {
        d.heading("Layer outputs & timing breakdown");
        d.table(&["layer", "status", "COG size", "sheets", "colour", "grid", "seams", "COG write"], &[34.0, 18.0, 22.0, 16.0, 22.0, 22.0, 22.0, 24.0], &rows, 7.5);
    }
    let pr = read_json::<Value>(&layout.report("prune")).unwrap_or(Value::Null);
    if !pr.is_null() {
        d.line(&format!("Intermediate prune: {} clipped sheets freed ({:.1} MB).", num_u64(&pr["sheets"]), f(&pr["bytes"]) / 1e6), 8.5, false);
    }
    save_pdf_file(d, &layout.tool_report_pdf("mosaic"))
}

/// 7. Publish PDF (`histopo publish`).
pub fn write_publish_pdf(cfg: &Config, layout: &Layout, r: &Value) -> Result<PathBuf> {
    let mut d = new_tool_doc("publish", &cfg.aoi.name, "Footprints GeoPackage, QGIS project, and shapefile exports.")?;
    let layers = r["layers"].as_array().cloned().unwrap_or_default();
    let shapes = read_json::<Value>(&layout.report("shapes")).unwrap_or(Value::Null);
    let facts = vec![
        ("QGIS project".into(), s(&r["qgs"])),
        ("published layers".into(), layers.len().to_string()),
        ("footprints".into(), num_u64(&r["footprint_features"]).to_string()),
        ("frames shp".into(), num_u64(&shapes["frames_features"]).to_string()),
        ("quads_all shp".into(), num_u64(&shapes["quads_all_features"]).to_string()),
        ("seams shp".into(), num_u64(&shapes["seams_features"]).to_string()),
    ];
    d.facts(&facts);
    let rows: Vec<Vec<String>> = layers
        .iter()
        .map(|l| vec![s(&l["epoch"]), s(&l["band"]), s(&l["path"]), l["visible_below"].as_u64().map(|v| format!("1:{v}")).unwrap_or_else(|| "always".into())])
        .collect();
    if !rows.is_empty() {
        d.heading("Published raster layers");
        d.table(&["epoch", "band", "COG / VRT path", "visible"], &[28.0, 16.0, 114.0, 22.0], &rows, 7.5);
    }
    save_pdf_file(d, &layout.tool_report_pdf("publish"))
}

/// 8. Combine PDF (`histopo combine`).
pub fn write_combine_pdf(cfg: &Config, layout: &Layout, r: &Value) -> Result<PathBuf> {
    let mut d = new_tool_doc("combine", &cfg.aoi.name, "Multi-block state/region VRT combination & cross-block seam repair.")?;
    let layers = r["layers"].as_array().cloned().unwrap_or_default();
    let total_gb: f64 = layers.iter().map(|l| f(&l["bytes"])).sum::<f64>() / 1e9;
    let cross: u64 = layers.iter().map(|l| num_u64(&l["cross_seams"])).sum();
    let facts = vec![
        ("blocks combined".into(), num_u64(&r["blocks"]).to_string()),
        ("layers combined".into(), layers.len().to_string()),
        ("cross-block seams".into(), cross.to_string()),
        ("block COGs total".into(), format!("{total_gb:.2} GB")),
        ("QGIS project".into(), s(&r["qgs"])),
        ("elapsed".into(), hms(f(&r["seconds"]))),
    ];
    d.facts(&facts);
    let rows: Vec<Vec<String>> = layers
        .iter()
        .map(|l| {
            vec![
                s(&l["epoch"]),
                s(&l["band"]),
                num_u64(&l["blocks"]).to_string(),
                num_u64(&l["sheets"]).to_string(),
                num_u64(&l["cross_seams"]).to_string(),
                format!("{:.2} GB", f(&l["bytes"]) / 1e9),
                s(&l["vrt"]),
            ]
        })
        .collect();
    if !rows.is_empty() {
        d.heading("Combined layers");
        d.table(&["epoch", "band", "blocks", "sheets", "seams", "COGs", "output VRT"], &[22.0, 14.0, 14.0, 16.0, 16.0, 20.0, 78.0], &rows, 7.0);
    }
    save_pdf_file(d, &layout.tool_report_pdf("combine"))
}

/// 9. Storage Clean / Dedupe PDF (`histopo clean`).
pub fn write_clean_pdf(layout: &Layout, r: &Value) -> Result<PathBuf> {
    let dry = r["dry_run"] == true;
    let mut d = new_tool_doc("clean", &layout.aoi_name, if dry { "Storage & download deduplication dry-run preview (no files modified)." } else { "Storage & download deduplication summary." })?;
    let total_mb = f(&r["reclaimed_bytes"]) / 1e6;
    let facts = vec![
        ("mode".into(), if dry { "DRY RUN" } else { "EXECUTED" }.into()),
        ("shared download cache".into(), layout.downloads_dir().display().to_string()),
        ("downloads moved".into(), num_u64(&r["downloads_moved"]).to_string()),
        ("duplicates removed".into(), num_u64(&r["duplicates_removed"]).to_string()),
        ("clips/ovr/tmp removed".into(), format!("{} / {} / {}", num_u64(&r["clipped_removed"]), num_u64(&r["ovr_removed"]), num_u64(&r["tmp_removed"]))),
        ("reclaimed space".into(), format!("{total_mb:.1} MB")),
    ];
    d.facts(&facts);
    let actions: Vec<Vec<String>> = r["items"]
        .as_array()
        .into_iter()
        .flatten()
        .take(65)
        .map(|it| vec![s(&it["category"]), s(&it["action"]), format!("{:.1} MB", f(&it["bytes"]) / 1e6), s(&it["path"])])
        .collect();
    if !actions.is_empty() {
        d.heading("Cleanup actions (sample)");
        d.table(&["category", "action", "size", "path"], &[24.0, 24.0, 20.0, 112.0], &actions, 7.0);
    }
    save_pdf_file(d, &layout.tool_report_pdf("clean"))
}

//! RUN_SUMMARY.md, assembled from the JSON reports on disk (so a single-stage run still
//! produces a complete summary from earlier stage reports).

use histopo_core::{Config, Layout};
use serde_json::Value;
use std::fmt::Write;

fn load(layout: &Layout, stage: &str) -> Value {
    std::fs::read(layout.report(stage)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn u(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

pub fn render(cfg: &Config, layout: &Layout, run: &Value, wall: f64) -> String {
    let mut s = String::new();
    let plan = load(layout, "plan");
    let cov = load(layout, "coverage");
    let fetch = load(layout, "fetch");
    let clip = load(layout, "clip");
    let qa = load(layout, "qa");
    let mosaic = load(layout, "mosaic");
    let publish = load(layout, "publish");
    let quar = load(layout, "quarantine");

    let _ = writeln!(s, "# histopo run summary — {}\n", cfg.aoi.name);
    let _ = writeln!(
        s,
        "- finished: {}  \n- exit code: **{}**  \n- config: `{}`  \n- resume: {}  \n- wall time this invocation: {:.1} s",
        run["finished"].as_str().unwrap_or("?"),
        u(&run["exit_code"]),
        run["config"].as_str().unwrap_or("?"),
        run["resume"],
        wall
    );
    if let Some(e) = run["error"].as_str() {
        let _ = writeln!(s, "- **error:** {e}");
    }

    let built = mosaic["layers"].as_array().map(|l| l.iter().filter(|x| matches!(x["status"].as_str(), Some("built" | "reused"))).count()).unwrap_or(0);
    if built == 0 {
        let _ = writeln!(s, "- **no sheets built:** no layer was mosaicked (every planned sheet was quarantined or unavailable, or nothing was planned)");
    }

    let _ = writeln!(s, "\n## Stages (this invocation)\n\n| stage | ok | seconds | note |\n|---|---|---:|---|");
    for st in run["stages"].as_array().cloned().unwrap_or_default() {
        let _ = writeln!(
            s,
            "| {} | {} | {:.1} | {} |",
            st["stage"].as_str().unwrap_or(""),
            if st["ok"].as_bool().unwrap_or(false) { "yes" } else { "**NO**" },
            f(&st["seconds"]),
            st["note"].as_str().unwrap_or("").replace('|', "/")
        );
    }

    // Counts
    let _ = writeln!(s, "\n## Counts\n");
    let _ = writeln!(
        s,
        "- catalog candidates in AOI bbox: {}  \n- selected sheets (quads): {}  \n- layers published: {} of {}",
        u(&plan["candidates"]),
        u(&plan["sheets"]),
        plan["layers_published"].as_array().map(|a| a.len()).unwrap_or(0),
        u(&plan["layers_total"])
    );

    // Per-quad performance
    let fetched: Vec<&Value> = fetch["outcomes"].as_array().map(|a| a.iter().filter(|o| o["ok"] == true && o["skipped"] != true).collect()).unwrap_or_default();
    let clipped: Vec<&Value> = clip["sheets"].as_array().map(|a| a.iter().filter(|r| r["status"] == "done").collect()).unwrap_or_default();
    let _ = writeln!(s, "\n## Performance per quad\n");
    if !fetched.is_empty() {
        let mb: f64 = fetched.iter().map(|o| f(&o["bytes"])).sum::<f64>() / 1e6;
        let secs: f64 = fetched.iter().map(|o| f(&o["seconds"])).sum();
        let _ = writeln!(
            s,
            "- download: {} files, {:.1} MB total, **{:.1} MB/quad**, {:.1} s/quad (per-file wall, {} parallel), stage {:.1} s",
            fetched.len(),
            mb,
            mb / fetched.len() as f64,
            secs / fetched.len() as f64,
            cfg.fetch.concurrency,
            f(&fetch["seconds"])
        );
    } else {
        let _ = writeln!(s, "- download: nothing downloaded in this run (outputs reused)");
    }
    // Totals from the per-sheet sidecars (survive --resume runs that did no new work).
    let mut side: Vec<(f64, f64, f64)> = Vec::new(); // (raw MB, clipped MB, clip seconds)
    let mut pruned = 0usize;
    for b in &cfg.bands {
        if let Ok(rd) = std::fs::read_dir(layout.clipped_dir(&b.name)) {
            for e in rd.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json")) {
                if let Ok(v) = std::fs::read(e.path()).map(|b| serde_json::from_slice::<Value>(&b).unwrap_or(Value::Null)) {
                    if v["pruned"] == true {
                        pruned += 1;
                        continue;
                    }
                    let out_mb = std::fs::metadata(e.path().with_extension("tif")).map(|m| m.len() as f64 / 1e6).unwrap_or(0.0);
                    side.push((f(&v["raw_bytes"]) / 1e6, out_mb, f(&v["seconds"])));
                }
            }
        }
    }
    if !side.is_empty() {
        let n = side.len() as f64;
        let _ = writeln!(
            s,
            "- all clipped quads on disk ({}): raw {:.1} MB/quad, clipped {:.1} MB/quad, gdalwarp {:.1} s/quad (when last clipped)",
            side.len(),
            side.iter().map(|x| x.0).sum::<f64>() / n,
            side.iter().map(|x| x.1).sum::<f64>() / n,
            side.iter().map(|x| x.2).sum::<f64>() / n
        );
    }
    if pruned > 0 {
        let prune = load(layout, "prune");
        let _ = writeln!(
            s,
            "- pruned intermediates: {pruned} sheets (last prune freed {:.0} MB); `--resume` reuses them unless a layer must be rebuilt",
            f(&prune["bytes"]) / 1e6
        );
    }
    if !clipped.is_empty() {
        let n = clipped.len() as f64;
        let secs: f64 = clipped.iter().map(|r| f(&r["seconds"])).sum();
        let raw: f64 = clipped.iter().map(|r| f(&r["raw_mb"])).sum();
        let out: f64 = clipped.iter().map(|r| f(&r["out_mb"])).sum();
        let _ = writeln!(
            s,
            "- clip: {} sheets, **{:.1} s/quad** (gdalwarp, {} parallel), raw {:.1} MB/quad -> clipped {:.1} MB/quad, stage {:.1} s",
            clipped.len(),
            secs / n,
            cfg.clip.effective_jobs(),
            raw / n,
            out / n,
            f(&clip["seconds"])
        );
    }
    if let Some(br) = clip["band_res"].as_object() {
        let parts: Vec<String> = br
            .iter()
            .map(|(b, v)| format!("{b}: z{} ({:.2} m, native {:.2} m)", u(&v["zoom"]), f(&v["res"]), f(&v["native_median"])))
            .collect();
        let _ = writeln!(s, "- band resolution: {}", parts.join("; "));
    }
    let mut cog_mb = 0.0;
    if let Some(layers) = mosaic["layers"].as_array() {
        for l in layers {
            cog_mb += f(&l["bytes"]) / 1e6;
        }
        let _ = writeln!(s, "- mosaics: {:.1} MB of COGs, stage {:.1} s", cog_mb, f(&mosaic["seconds"]));
    }

    // Coverage
    if let Some(layers) = cov["layers"].as_array() {
        let _ = writeln!(
            s,
            "\n## Coverage (policy: {})\n\n| epoch | band | sheets | coverage of available | AOI coverage | published | reason |\n|---|---|---:|---:|---:|---|---|",
            cov["policy"].as_str().unwrap_or("?")
        );
        for l in layers {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {:.1}% | {:.1}% | {} | {} |",
                l["epoch"].as_str().unwrap_or(""),
                l["band"].as_str().unwrap_or(""),
                l["sheets"].as_array().map(|a| a.len()).unwrap_or(0),
                100.0 * f(&l["coverage"]),
                100.0 * f(&l["aoi_coverage"]),
                if l["published"].as_bool().unwrap_or(false) { "yes" } else { "no" },
                l["reason"].as_str().unwrap_or("")
            );
        }
    }

    // QA
    if !qa.is_null() {
        let _ = writeln!(
            s,
            "\n## QA\n\n- sheets checked {}, failed {}, quarantined {}  \n- seams checked {}, failed {}  \n- pruned sheets {} ({} results carried forward from the previous QA run)",
            u(&qa["sheets_checked"]),
            u(&qa["sheets_failed"]),
            u(&qa["sheets_quarantined"]),
            u(&qa["seams_checked"]),
            u(&qa["seams_failed"]),
            u(&qa["sheets_pruned"]),
            u(&qa["carried_forward"])
        );
        for seam in qa["seams"].as_array().cloned().unwrap_or_default().iter().filter(|x| x["passed"] == false) {
            let _ = writeln!(
                s,
                "  - seam {}/{} {}|{} ({}): gap {} px, overlap {} px",
                seam["epoch"].as_str().unwrap_or(""),
                seam["band"].as_str().unwrap_or(""),
                seam["a"],
                seam["b"],
                seam["edge"].as_str().unwrap_or(""),
                seam["max_gap_px"],
                seam["max_overlap_px"]
            );
        }
    }

    // Scans without a published GeoTIFF: rasterised from the GeoPDF and georeferenced by clip.
    let selfgeo: Vec<&Value> = clip["sheets"].as_array().map(|a| a.iter().filter(|r| r["georef"] == "self").collect()).unwrap_or_default();
    if !selfgeo.is_empty() {
        let _ = writeln!(s, "\n## Self-georeferenced sheets ({})\n", selfgeo.len());
        let _ = writeln!(s, "GeoPDF-only (\"Unregistered\") scans: the PDF registration is confirmed by the neatline fit, else the sheet is quarantined (check `georef`).\n");
        let _ = writeln!(s, "| scan_id | band | clip status | note |\n|---|---|---|---|");
        for r in selfgeo {
            let _ = writeln!(s, "| {} | {} | {} | {} |", r["scan_id"], r["band"].as_str().unwrap_or(""), r["status"].as_str().unwrap_or(""), r["error"].as_str().unwrap_or("").replace('|', "/"));
        }
    }

    // Quarantine
    let entries = quar["entries"].as_array().cloned().unwrap_or_default();
    let _ = writeln!(s, "\n## Quarantined sheets ({})\n", entries.len());
    if entries.is_empty() {
        let _ = writeln!(s, "None.");
    } else {
        let _ = writeln!(s, "| scan_id | stage | check | reason |\n|---|---|---|---|");
        for e in &entries {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {} |",
                e["scan_id"],
                e["stage"].as_str().unwrap_or(""),
                e["check"].as_str().unwrap_or(""),
                e["reason"].as_str().unwrap_or("").replace('|', "/")
            );
        }
        let _ = writeln!(s, "\nThumbnails: `{}`. Fix via `{}`.", layout.quarantine_dir().display(), layout.overrides().display());
    }

    // Failures of other kinds
    let fetch_fail: Vec<String> = fetch["outcomes"]
        .as_array()
        .map(|a| a.iter().filter(|o| o["ok"] == false).map(|o| format!("{}: {}", o["scan_id"], o["error"].as_str().unwrap_or(""))).collect())
        .unwrap_or_default();
    let clip_fail: Vec<String> = clip["sheets"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| r["status"] == "error" || r["status"] == "missing_source")
                .map(|r| format!("{} {}: {}", r["scan_id"], r["status"].as_str().unwrap_or(""), r["error"].as_str().unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    if !fetch_fail.is_empty() || !clip_fail.is_empty() {
        let _ = writeln!(s, "\n## Failures\n");
        for x in fetch_fail.iter().chain(clip_fail.iter()) {
            let _ = writeln!(s, "- {x}");
        }
    }

    // Outputs
    let _ = writeln!(s, "\n## Outputs\n");
    if let Some(q) = publish["qgs"].as_str() {
        let _ = writeln!(s, "- QGIS project: `{q}`");
    }
    if let Some(layers) = publish["layers"].as_array() {
        for l in layers {
            let _ = writeln!(s, "- `{}`", l["path"].as_str().unwrap_or(""));
        }
    }
    let _ = writeln!(s, "- reports: `{}`", layout.reports_dir().display());
    s
}

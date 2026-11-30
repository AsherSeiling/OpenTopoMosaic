//! `histopo clean`: deduplicate legacy downloads into `<work>/cache/downloads/`, prune
//! redundant clipped/scratch files, and optionally remove large external `.vrt.ovr` pyramids.

use anyhow::{Context, Result};
use histopo_core::report::{read_json, write_report};
use histopo_core::{Config, Layout, Plan};
use serde::Serialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize)]
pub struct CleanItem {
    pub category: String,
    pub action: String,
    pub bytes: u64,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CleanReport {
    pub dry_run: bool,
    pub downloads_moved: usize,
    pub duplicates_removed: usize,
    pub clipped_removed: usize,
    pub ovr_removed: usize,
    pub tmp_removed: usize,
    pub reclaimed_bytes: u64,
    pub items: Vec<CleanItem>,
}

pub fn run(
    cfg: &Config,
    layout: &Layout,
    dedupe_downloads: bool,
    all_aois: bool,
    prune_clipped: bool,
    drop_ovr: bool,
    dry_run: bool,
) -> Result<CleanReport> {
    let mut rep = CleanReport { dry_run, ..Default::default() };

    // 1. Deduplicate legacy per-AOI `downloads/` into shared `<work>/cache/downloads/`.
    if dedupe_downloads {
        let mut dirs: Vec<PathBuf> = vec![layout.legacy_downloads_dir()];
        if all_aois {
            collect_legacy_download_dirs(&layout.work, &mut dirs);
        }
        dirs.sort();
        dirs.dedup();
        let shared_dir = layout.downloads_dir();
        if !dry_run {
            std::fs::create_dir_all(&shared_dir)?;
        }
        for d in dirs {
            dedupe_download_dir(&d, &shared_dir, dry_run, &mut rep)?;
        }
    }

    // 2. Clean orphaned / built clipped TIFFs when requested.
    let bands: Vec<String> = cfg.bands.iter().map(|b| b.name.clone()).collect();
    if prune_clipped {
        if let Ok(plan) = read_json::<Plan>(&layout.plan_json()) {
            let mrep = read_json::<histopo_mosaic::MosaicReport>(&layout.report("mosaic")).ok();
            if dry_run {
                count_prunable_clipped(layout, &plan, mrep.as_ref(), &bands, &mut rep);
            } else {
                let mut total = 0usize;
                let mut bytes = 0u64;
                if let Some(mr) = &mrep {
                    if let Ok(pr) = histopo_mosaic::prune_clipped(layout, mr) {
                        total += pr.sheets;
                        bytes += pr.bytes;
                    }
                }
                if let Ok(orp) = histopo_mosaic::remove_orphans(layout, &plan, &bands) {
                    total += orp.sheets;
                    bytes += orp.bytes;
                }
                rep.clipped_removed += total;
                rep.reclaimed_bytes += bytes;
                if total > 0 {
                    rep.items.push(CleanItem {
                        category: "clipped".into(),
                        action: "pruned".into(),
                        bytes,
                        path: layout.aoi_dir().join("clipped").display().to_string(),
                    });
                }
            }
        }
    }

    // 3. Drop external `.vrt.ovr` (+ `.ovr.hash`) when matching `.vrt` exists.
    if drop_ovr {
        let aoi_dirs = target_aoi_dirs(layout, all_aois);
        for dir in aoi_dirs {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if name.starts_with("histopo_") && name.ends_with(".vrt.ovr") {
                        let vrt = PathBuf::from(p.to_string_lossy().trim_end_matches(".ovr"));
                        if vrt.is_file() {
                            let bytes = e.metadata().map(|m| m.len()).unwrap_or(0);
                            let hash = PathBuf::from(format!("{}.hash", p.display()));
                            if !dry_run {
                                std::fs::remove_file(&p).with_context(|| format!("removing {}", p.display()))?;
                                let _ = std::fs::remove_file(&hash);
                            }
                            rep.ovr_removed += 1;
                            rep.reclaimed_bytes += bytes;
                            rep.items.push(CleanItem {
                                category: "ovr".into(),
                                action: if dry_run { "would_remove" } else { "removed" }.into(),
                                bytes,
                                path: p.display().to_string(),
                            });
                        }
                    }
                }
            }
        }
    }

    // 4. Remove stale `tmp/` entries inside target AOIs.
    for dir in target_aoi_dirs(layout, all_aois) {
        let tmp = dir.join("tmp");
        if let Ok(rd) = std::fs::read_dir(&tmp) {
            for e in rd.flatten() {
                let p = e.path();
                let bytes = dir_or_file_size(&p);
                if !dry_run {
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                }
                rep.tmp_removed += 1;
                rep.reclaimed_bytes += bytes;
                rep.items.push(CleanItem {
                    category: "tmp".into(),
                    action: if dry_run { "would_remove" } else { "removed" }.into(),
                    bytes,
                    path: p.display().to_string(),
                });
            }
        }
    }

    if !dry_run {
        write_report(layout, "clean", &rep)?;
    }
    Ok(rep)
}

fn target_aoi_dirs(layout: &Layout, all_aois: bool) -> Vec<PathBuf> {
    let mut out = vec![layout.aoi_dir()];
    if !all_aois {
        return out;
    }
    if let Ok(rd) = std::fs::read_dir(&layout.work) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n != "catalog" && n != "cache" && n != "blocks") {
                out.push(p);
            }
        }
    }
    let blocks_root = layout.work.join("blocks");
    if let Ok(rd) = std::fs::read_dir(&blocks_root) {
        for area in rd.flatten() {
            let aois = area.path().join("aois");
            if let Ok(ard) = std::fs::read_dir(&aois) {
                for b in ard.flatten() {
                    if b.path().is_dir() {
                        out.push(b.path());
                    }
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn collect_legacy_download_dirs(work: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(work) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == "catalog" || name == "cache" {
            continue;
        }
        let dl = p.join("downloads");
        if dl.is_dir() {
            out.push(dl);
        }
        if name == "blocks" {
            if let Ok(bd) = std::fs::read_dir(&p) {
                for area in bd.flatten() {
                    if let Ok(ard) = std::fs::read_dir(area.path().join("aois")) {
                        for b in ard.flatten() {
                            let bdl = b.path().join("downloads");
                            if bdl.is_dir() {
                                out.push(bdl);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn dedupe_download_dir(src_dir: &std::path::Path, shared_dir: &std::path::Path, dry_run: bool, rep: &mut CleanReport) -> Result<()> {
    let Ok(rd) = std::fs::read_dir(src_dir) else { return Ok(()) };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if !name.ends_with(".tif") {
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        let dst = shared_dir.join(name);
        if dst.exists() {
            let dst_len = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
            if dst_len >= size {
                if !dry_run {
                    std::fs::remove_file(&p).with_context(|| format!("removing duplicate {}", p.display()))?;
                }
                rep.duplicates_removed += 1;
                rep.reclaimed_bytes += size;
                rep.items.push(CleanItem {
                    category: "downloads".into(),
                    action: if dry_run { "would_dedupe" } else { "deduped" }.into(),
                    bytes: size,
                    path: p.display().to_string(),
                });
                continue;
            }
        }
        if !dry_run {
            move_file(&p, &dst)?;
        }
        rep.downloads_moved += 1;
        rep.items.push(CleanItem {
            category: "downloads".into(),
            action: if dry_run { "would_move" } else { "moved_to_cache" }.into(),
            bytes: size,
            path: p.display().to_string(),
        });
    }
    if !dry_run && std::fs::read_dir(src_dir).map(|mut it| it.next().is_none()).unwrap_or(false) {
        let _ = std::fs::remove_dir(src_dir);
    }
    Ok(())
}

fn move_file(src: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dst).with_context(|| format!("copying {} -> {}", src.display(), dst.display()))?;
    std::fs::remove_file(src).with_context(|| format!("removing {}", src.display()))?;
    Ok(())
}

fn dir_or_file_size(p: &std::path::Path) -> u64 {
    if p.is_file() {
        return std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    }
    let mut sum = 0u64;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            sum += dir_or_file_size(&e.path());
        }
    }
    sum
}

fn count_prunable_clipped(
    layout: &Layout,
    plan: &Plan,
    mrep: Option<&histopo_mosaic::MosaicReport>,
    bands: &[String],
    rep: &mut CleanReport,
) {
    let mut bytes = 0u64;
    let mut count = 0usize;
    if let Some(mr) = mrep {
        for l in mr.layers.iter().filter(|l| l.status == "built" || l.status == "reused") {
            for &id in &l.sheets_used {
                let p = layout.clipped_path(&l.band, id);
                if let Ok(m) = std::fs::metadata(&p) {
                    bytes += m.len();
                    count += 1;
                }
            }
        }
    }
    for band in bands {
        if let Ok(rd) = std::fs::read_dir(layout.clipped_dir(band)) {
            for e in rd.flatten() {
                let p = e.path();
                if let Some(id) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok()) {
                    if !plan.sheet_band.get(&id).is_some_and(|b| b == band) {
                        bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                        count += 1;
                    }
                }
            }
        }
    }
    rep.clipped_removed += count;
    rep.reclaimed_bytes += bytes;
    if count > 0 {
        rep.items.push(CleanItem {
            category: "clipped".into(),
            action: "would_prune".into(),
            bytes,
            path: layout.aoi_dir().join("clipped").display().to_string(),
        });
    }
}

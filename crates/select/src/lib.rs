//! histopo-select: AOI loading + epoch/band selection -> `Plan` + coverage report.

use anyhow::Result;
use geo::{Area, BooleanOps, Contains, Point, Rect};
use histopo_core::config::{EpochConfig, EpochRule};
use histopo_core::{Config, DecadePolicy, Overrides, Plan, PlannedLayer, Sheet};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub mod aoi;

/// Lattice step (degrees) used to estimate coverage.
pub const LATTICE_STEP_DEG: f64 = 0.0025;
const MIN_INTERSECT_AREA: f64 = 1e-9;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    pub aoi: String,
    pub policy: String,
    pub lattice_step_deg: f64,
    pub aoi_points: usize,
    pub layers: Vec<LayerCoverage>,
    pub excluded: Vec<Excluded>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerCoverage {
    pub epoch: String,
    pub band: String,
    pub coverage: f64,
    pub aoi_coverage: f64,
    pub available_coverage: f64,
    pub published: bool,
    pub reason: String,
    pub sheets: Vec<u64>,
    pub missing_cells: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Excluded {
    pub scan_id: u64,
    pub reason: String,
}

/// A sheet that passed band/blacklist/url/intersection checks.
struct Cand<'a> {
    sheet: &'a Sheet,
    band: String,
    cell: String,
    /// Indices of lattice points (inside AOI) covered by this sheet.
    points: Vec<usize>,
}

fn intersects_aoi(aoi: &aoi::Aoi, s: &Sheet) -> bool {
    let b = &s.bounds;
    if !(b.west < aoi.bbox.east
        && b.east > aoi.bbox.west
        && b.south < aoi.bbox.north
        && b.north > aoi.bbox.south)
    {
        return false;
    }
    let rect = Rect::new((b.west, b.south), (b.east, b.north)).to_polygon();
    aoi.polygon.intersection(&rect).unsigned_area() > MIN_INTERSECT_AREA
}

fn lattice(aoi: &aoi::Aoi) -> Vec<(f64, f64)> {
    let b = &aoi.bbox;
    let nx = ((b.east - b.west) / LATTICE_STEP_DEG).ceil() as usize;
    let ny = ((b.north - b.south) / LATTICE_STEP_DEG).ceil() as usize;
    let mut pts = Vec::new();
    for j in 0..ny {
        let lat = b.south + (j as f64 + 0.5) * LATTICE_STEP_DEG;
        for i in 0..nx {
            let lon = b.west + (i as f64 + 0.5) * LATTICE_STEP_DEG;
            if aoi.polygon.contains(&Point::new(lon, lat)) {
                pts.push((lon, lat));
            }
        }
    }
    pts
}

fn standard_first(a: &Sheet, b: &Sheet) -> Ordering {
    // Greater = better; "Standard" beats others.
    (a.print_release == "Standard").cmp(&(b.print_release == "Standard"))
}

/// Ordering where Greater means "preferred" under the `latest` rule.
fn latest_cmp(a: &Sheet, b: &Sheet) -> Ordering {
    a.date_on_map
        .cmp(&b.date_on_map)
        .then_with(|| standard_first(a, b))
        .then_with(|| a.imprint_year.cmp(&b.imprint_year)) // None < Some => None last
        .then_with(|| a.scan_id.cmp(&b.scan_id))
}

/// Ordering where Greater means "preferred" under the `earliest` rule.
fn earliest_cmp(a: &Sheet, b: &Sheet) -> Ordering {
    let imp = |s: &Sheet| s.imprint_year.or(s.date_on_map);
    b.date_on_map
        .cmp(&a.date_on_map)
        .then_with(|| standard_first(a, b))
        .then_with(|| imp(b).cmp(&imp(a)))
        .then_with(|| b.scan_id.cmp(&a.scan_id))
}

fn pick_best<'a>(
    items: impl Iterator<Item = &'a Cand<'a>>,
    cmp: fn(&Sheet, &Sheet) -> Ordering,
) -> Option<&'a Cand<'a>> {
    items.max_by(|a, b| cmp(a.sheet, b.sheet))
}

fn ratio(n: usize, d: usize) -> f64 {
    if d == 0 {
        0.0
    } else {
        n as f64 / d as f64
    }
}

/// Build the plan. `candidates` = catalog rows intersecting the AOI bbox (any scale).
pub fn build_plan(
    cfg: &Config,
    aoi: &aoi::Aoi,
    candidates: &[Sheet],
    overrides: &Overrides,
) -> Result<(Plan, CoverageReport)> {
    let pts = lattice(aoi);
    let mut excluded = Vec::new();
    let mut seen = HashSet::new();
    // eligible (dated) and forceable (eligible except date)
    let mut eligible: Vec<Cand> = Vec::new();
    let mut undated: Vec<Cand> = Vec::new();

    for s in candidates {
        if !seen.insert(s.scan_id) {
            continue;
        }
        let Some(band) = cfg.band_for_scale(s.scale) else { continue };
        if !intersects_aoi(aoi, s) {
            continue;
        }
        if overrides.is_blacklisted(s.scan_id) {
            excluded.push(Excluded { scan_id: s.scan_id, reason: "blacklisted".into() });
            continue;
        }
        if s.geotiff_url.trim().is_empty() {
            excluded.push(Excluded { scan_id: s.scan_id, reason: "no geotiff_url".into() });
            continue;
        }
        let points: Vec<usize> = pts
            .iter()
            .enumerate()
            .filter(|(_, (x, y))| s.bounds.contains_point(*x, *y))
            .map(|(i, _)| i)
            .collect();
        let cand = Cand { sheet: s, band: band.name.clone(), cell: s.cell_key(), points };
        if s.date_on_map.is_none() {
            excluded.push(Excluded { scan_id: s.scan_id, reason: "no date_on_map".into() });
            undated.push(cand);
        } else {
            eligible.push(cand);
        }
    }

    let policy = match cfg.decade_policy {
        DecadePolicy::Strict => "strict",
        DecadePolicy::Partial => "partial",
    };

    let mut layers = Vec::new();
    let mut cov_layers = Vec::new();

    for epoch in &cfg.epochs {
        for band in &cfg.bands {
            let band_c: Vec<&Cand> = eligible.iter().filter(|c| c.band == band.name).collect();
            let forced_ids = overrides.forced_for_epoch(&epoch.name);
            let forced: Vec<&Cand> = band_c
                .iter()
                .copied()
                .chain(undated.iter().filter(|c| c.band == band.name))
                .filter(|c| forced_ids.contains(&c.sheet.scan_id))
                .collect();

            let cells: BTreeSet<&str> = band_c.iter().map(|c| c.cell.as_str()).collect();
            let mut selected: Vec<&Cand> = Vec::new();
            let mut missing = Vec::new();
            for cell in cells {
                let pick = pick_best(forced.iter().copied().filter(|c| c.cell == cell), latest_cmp)
                    .or_else(|| {
                        let in_cell = band_c.iter().copied().filter(|c| c.cell == cell);
                        select_for_epoch(epoch, in_cell)
                    });
                match pick {
                    Some(c) => selected.push(c),
                    None => missing.push(cell.to_string()),
                }
            }
            // Forced sheets in cells with no dated candidates at all.
            for f in &forced {
                if !selected.iter().any(|c| c.cell == f.cell) {
                    selected.push(f);
                }
            }

            selected.sort_by(|a, b| {
                let da = a.sheet.date_on_map;
                let db = b.sheet.date_on_map;
                let o = if epoch.rule == EpochRule::Earliest { db.cmp(&da) } else { da.cmp(&db) };
                o.then(a.sheet.scan_id.cmp(&b.sheet.scan_id))
            });

            let mut avail = vec![false; pts.len()];
            for c in band_c.iter().chain(forced.iter()) {
                for &i in &c.points {
                    avail[i] = true;
                }
            }
            let mut sel = vec![false; pts.len()];
            for c in &selected {
                for &i in &c.points {
                    sel[i] = true;
                }
            }
            let n_avail = avail.iter().filter(|b| **b).count();
            let n_sel = sel.iter().filter(|b| **b).count();
            let coverage = if n_avail == 0 { 1.0 } else { n_sel as f64 / n_avail as f64 };
            let aoi_cov = ratio(n_sel, pts.len());
            let avail_cov = ratio(n_avail, pts.len());

            let (publish, reason) = if selected.is_empty() {
                (false, "no sheets".to_string())
            } else if epoch.rule == EpochRule::Decade && cfg.decade_policy == DecadePolicy::Strict {
                if coverage >= 0.9999 {
                    (true, "ok".to_string())
                } else {
                    (false, format!("strict: coverage {coverage:.2} < 1.0"))
                }
            } else {
                (true, "ok".to_string())
            };

            let ids: Vec<u64> = selected.iter().map(|c| c.sheet.scan_id).collect();
            layers.push((
                PlannedLayer {
                    epoch: epoch.name.clone(),
                    band: band.name.clone(),
                    publish,
                    coverage,
                    aoi_coverage: aoi_cov,
                    sheets: ids.clone(),
                    missing_cells: missing.clone(),
                },
                selected.iter().map(|c| c.sheet).collect::<Vec<_>>(),
            ));
            cov_layers.push(LayerCoverage {
                epoch: epoch.name.clone(),
                band: band.name.clone(),
                coverage,
                aoi_coverage: aoi_cov,
                available_coverage: avail_cov,
                published: publish,
                reason,
                sheets: ids,
                missing_cells: missing,
            });
        }
    }

    let mut sheets: BTreeMap<u64, Sheet> = BTreeMap::new();
    let mut sheet_band = BTreeMap::new();
    for (l, ss) in &layers {
        if l.publish {
            for s in ss {
                sheets.insert(s.scan_id, (*s).clone());
                sheet_band.insert(s.scan_id, l.band.clone());
            }
        }
    }
    let plan = Plan {
        aoi_name: cfg.aoi.name.clone(),
        created: chrono::Utc::now().to_rfc3339(),
        sheets,
        sheet_band,
        layers: layers.into_iter().map(|(l, _)| l).collect(),
    };
    let report = CoverageReport {
        aoi: cfg.aoi.name.clone(),
        policy: policy.into(),
        lattice_step_deg: LATTICE_STEP_DEG,
        aoi_points: pts.len(),
        layers: cov_layers,
        excluded,
    };
    Ok((plan, report))
}

fn select_for_epoch<'a>(
    epoch: &EpochConfig,
    items: impl Iterator<Item = &'a Cand<'a>>,
) -> Option<&'a Cand<'a>> {
    match epoch.rule {
        EpochRule::Latest => pick_best(items, latest_cmp),
        EpochRule::Earliest => pick_best(items, earliest_cmp),
        EpochRule::Decade => {
            let d = epoch.decade?;
            pick_best(
                items.filter(|c| c.sheet.date_on_map.is_some_and(|y| y >= d && y <= d + 9)),
                latest_cmp,
            )
        }
    }
}

#[cfg(test)]
mod tests;

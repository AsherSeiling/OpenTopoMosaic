//! histopo-select: AOI loading + epoch/band selection -> `Plan` + coverage report.

use anyhow::Result;
use geo::{Area, BooleanOps, Contains, Point, Rect};
use histopo_core::config::{EpochConfig, EpochRule};
use histopo_core::{Config, DecadePolicy, Overrides, Plan, PlannedLayer, Sheet};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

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

/// A scan counts as having the woodland tint at or above this share of sampled pixels.
pub const WOODLAND_MIN_SHARE: f64 = 0.01;

/// Ordering where Greater means "preferred" under the `latest` rule (scans of one edition:
/// the one with the woodland tint wins, see `build_plan_with`).
fn latest_cmp(a: &Sheet, b: &Sheet, wood: &dyn Fn(&Sheet) -> bool) -> Ordering {
    a.date_on_map
        .cmp(&b.date_on_map)
        .then_with(|| wood(a).cmp(&wood(b)))
        .then_with(|| standard_first(a, b))
        .then_with(|| a.imprint_year.cmp(&b.imprint_year)) // None < Some => None last
        .then_with(|| a.scan_id.cmp(&b.scan_id))
}

/// Ordering where Greater means "preferred" under the `earliest` rule.
fn earliest_cmp(a: &Sheet, b: &Sheet, wood: &dyn Fn(&Sheet) -> bool) -> Ordering {
    let imp = |s: &Sheet| s.imprint_year.or(s.date_on_map);
    b.date_on_map
        .cmp(&a.date_on_map)
        .then_with(|| wood(a).cmp(&wood(b)))
        .then_with(|| standard_first(a, b))
        .then_with(|| imp(b).cmp(&imp(a)))
        .then_with(|| b.scan_id.cmp(&a.scan_id))
}

/// Years between a sheet's date and the series window (0 inside; undated = far).
fn series_distance(s: &Sheet, from: i32, to: i32) -> i32 {
    match s.date_on_map {
        Some(y) if y < from => from - y,
        Some(y) if y > to => y - to,
        Some(_) => 0,
        None => i32::MAX,
    }
}

/// Ordering where Greater means "preferred" under the `series` rule: editions inside the
/// window first, then the one nearest the window; ties as `latest` (latest version wins).
fn series_cmp(a: &Sheet, b: &Sheet, from: i32, to: i32, wood: &dyn Fn(&Sheet) -> bool) -> Ordering {
    series_distance(b, from, to).cmp(&series_distance(a, from, to)).then_with(|| latest_cmp(a, b, wood))
}

/// Score `(wrong_side, eff_dist_micros, is_rev, matched_year)` for matching one year (`date_on_map`
/// or photorevised `imprint_year`) against `target` with directional `bias` in `-1.0..=1.0`.
/// Lower tuple = closer / higher priority.
fn nearest_year_score(yr: i32, is_rev: bool, target: i32, bias: f64) -> (bool, i64, bool, i32) {
    let delta = yr - target;
    let bias = bias.clamp(-1.0, 1.0);
    let (wrong_side, eff_dist) = if delta == 0 {
        (false, 0.0)
    } else if bias <= -0.999 {
        (delta > 0, delta.abs() as f64)
    } else if bias >= 0.999 {
        (delta < 0, delta.abs() as f64)
    } else if bias < 0.0 {
        let d = if delta < 0 {
            (-delta) as f64
        } else {
            (delta as f64) / (1.0 + bias)
        };
        (false, d)
    } else if bias > 0.0 {
        let d = if delta > 0 {
            delta as f64
        } else {
            ((-delta) as f64) / (1.0 - bias)
        };
        (false, d)
    } else {
        (false, delta.abs() as f64)
    };
    let dist_scaled = (eff_dist * 1_000_000.0).round() as i64;
    (wrong_side, dist_scaled, is_rev, yr)
}

/// Pick whichever of base `date_on_map` or photorevised/reprint `imprint_year` places `s` closest
/// to `target` (base year wins any equal-distance tie).
fn best_nearest_match(s: &Sheet, target: i32, bias: f64) -> (bool, i64, bool, i32) {
    let base = s.date_on_map.map(|y| nearest_year_score(y, false, target, bias));
    let rev = s
        .imprint_year
        .filter(|&imp| Some(imp) != s.date_on_map)
        .map(|imp| nearest_year_score(imp, true, target, bias));
    match (base, rev) {
        (Some(bk), Some(rk)) => {
            // (wrong_side, dist_scaled, is_rev) compares smaller = better; is_rev=false < true
            // guarantees base year wins if weighted distance is equal.
            if (bk.0, bk.1, bk.2) <= (rk.0, rk.1, rk.2) {
                bk
            } else {
                rk
            }
        }
        (Some(bk), None) => bk,
        (None, Some(rk)) => rk,
        (None, None) => (true, i64::MAX / 2, true, i32::MIN),
    }
}

/// Ordering where Greater means "preferred" under the `nearest` (target-year distribution) rule:
/// 1. Smallest weighted distance to `target` across base year (`date_on_map`) and photorevised /
///    imprint year (`imprint_year`), honoring `bias` (`< 0` favors older maps, `> 0` favors newer).
/// 2. Base year strictly beats photorevised/imprint at equal distance (`is_rev: false` wins).
/// 3. Exact weighted-distance ties prefer older when `bias < 0`, newer when `bias >= 0`.
/// 4. Scans with woodland tint, then Standard release, then base/imprint proximity, then scan_id.
fn nearest_cmp(a: &Sheet, b: &Sheet, target: i32, bias: f64, wood: &dyn Fn(&Sheet) -> bool) -> Ordering {
    let ka = best_nearest_match(a, target, bias);
    let kb = best_nearest_match(b, target, bias);
    let prefer_older = bias < 0.0;
    let cmp_dir_year = |ya: i32, yb: i32| {
        if prefer_older {
            yb.cmp(&ya)
        } else {
            ya.cmp(&yb)
        }
    };
    kb.0.cmp(&ka.0)
        .then_with(|| kb.1.cmp(&ka.1))
        .then_with(|| kb.2.cmp(&ka.2))
        .then_with(|| cmp_dir_year(ka.3, kb.3))
        .then_with(|| wood(a).cmp(&wood(b)))
        .then_with(|| standard_first(a, b))
        .then_with(|| cmp_dir_year(a.date_on_map.unwrap_or(0), b.date_on_map.unwrap_or(0)))
        .then_with(|| cmp_dir_year(a.imprint_year.unwrap_or(0), b.imprint_year.unwrap_or(0)))
        .then_with(|| a.scan_id.cmp(&b.scan_id))
}

fn ratio(n: usize, d: usize) -> f64 {
    if d == 0 {
        0.0
    } else {
        n as f64 / d as f64
    }
}

/// Build the plan. `candidates` = catalog rows intersecting the AOI bbox (any scale).
pub fn build_plan(cfg: &Config, aoi: &aoi::Aoi, candidates: &[Sheet], overrides: &Overrides) -> Result<(Plan, CoverageReport)> {
    build_plan_with(cfg, aoi, candidates, overrides, &HashMap::new())
}

fn has_valid_url(url: &str) -> bool {
    let u = url.trim();
    u.starts_with("http://") || u.starts_with("https://")
}

/// Scans of one edition (same map, same date_on_map) that tie with a selected sheet, keyed
/// by the selected scan id (selected one included). Probe these for woodland tint.
pub fn edition_twins(plan: &Plan, candidates: &[Sheet]) -> BTreeMap<u64, Vec<Sheet>> {
    let mut out = BTreeMap::new();
    for s in plan.sheets.values() {
        let twins: Vec<Sheet> = candidates
            .iter()
            .filter(|c| c.map_name == s.map_name && c.state == s.state && c.date_on_map == s.date_on_map && c.scale == s.scale && c.grid_size == s.grid_size && has_valid_url(&c.geotiff_url))
            .cloned()
            .collect();
        if twins.len() > 1 {
            out.insert(s.scan_id, twins);
        }
    }
    out
}

/// As `build_plan`; `woodland` = measured woodland-tint share per scan id. Between scans of
/// the same edition year the one with the tint (>= WOODLAND_MIN_SHARE) is preferred.
pub fn build_plan_with(
    cfg: &Config,
    aoi: &aoi::Aoi,
    candidates: &[Sheet],
    overrides: &Overrides,
    woodland: &HashMap<u64, f64>,
) -> Result<(Plan, CoverageReport)> {
    let wood = |s: &Sheet| woodland.get(&s.scan_id).is_some_and(|&v| v >= WOODLAND_MIN_SHARE);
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
        let Some(band) = cfg.band_for_sheet(s.scale, &s.grid_size) else { continue };
        if !intersects_aoi(aoi, s) {
            continue;
        }
        if overrides.is_blacklisted(s.scan_id) {
            excluded.push(Excluded { scan_id: s.scan_id, reason: "blacklisted".into() });
            continue;
        }
        if s.has_variation(&band.exclude_variations) {
            excluded.push(Excluded { scan_id: s.scan_id, reason: format!("map type {}", s.variations) });
            continue;
        }
        if !has_valid_url(&s.geotiff_url) {
            excluded.push(Excluded { scan_id: s.scan_id, reason: format!("invalid geotiff_url ({})", s.geotiff_url.trim()) });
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

    use rayon::prelude::*;

    let pairs: Vec<(&EpochConfig, &histopo_core::config::BandConfig)> = cfg
        .epochs
        .iter()
        .flat_map(|epoch| cfg.bands.iter().map(move |band| (epoch, band)))
        .collect();
    let compute_layer = |&(epoch, band): &(&EpochConfig, &histopo_core::config::BandConfig)| {
        let band_c: Vec<&Cand> = eligible.iter().filter(|c| c.band == band.name).collect();
        let forced_ids = overrides.forced_for_epoch(&epoch.name);
        let forced: Vec<&Cand> = band_c
            .iter()
            .copied()
            .chain(undated.iter().filter(|c| c.band == band.name))
            .filter(|c| forced_ids.contains(&c.sheet.scan_id))
            .collect();

        // Bands mix sheet grids (e.g. 30'x30' and 30'x60' in 100k), so the edition is chosen
        // per AOI lattice point, not per footprint: each point gets the preferred sheet
        // covering it (forced first, then the epoch rule). Sheets are then ordered by that
        // same preference (bottom -> top), so wherever selected sheets overlap the winner is on top.
        let forced_set: HashSet<u64> = forced.iter().map(|c| c.sheet.scan_id).collect();
        let rule_cmp = |a: &Sheet, b: &Sheet| -> Ordering {
            match epoch.rule {
                EpochRule::Earliest => earliest_cmp(a, b, &wood),
                EpochRule::Series => series_cmp(a, b, epoch.from.unwrap_or(i32::MIN), epoch.to.unwrap_or(i32::MAX), &wood),
                EpochRule::Nearest => nearest_cmp(a, b, epoch.year.unwrap_or(1975), epoch.bias.unwrap_or(0.0), &wood),
                _ => latest_cmp(a, b, &wood),
            }
        };
        let pref = |a: &Cand, b: &Cand| -> Ordering {
            forced_set.contains(&a.sheet.scan_id).cmp(&forced_set.contains(&b.sheet.scan_id)).then_with(|| rule_cmp(a.sheet, b.sheet))
        };
        let pool: Vec<&Cand> = {
            let mut v: Vec<&Cand> = forced.clone();
            v.extend(band_c.iter().copied().filter(|c| !forced_set.contains(&c.sheet.scan_id) && in_epoch(epoch, c)));
            v
        };
        let mut winner: Vec<Option<usize>> = vec![None; pts.len()];
        for (k, c) in pool.iter().enumerate() {
            for &i in &c.points {
                match winner[i] {
                    Some(w) if pref(pool[w], c) != Ordering::Less => {}
                    _ => winner[i] = Some(k),
                }
            }
        }
        let won: BTreeSet<usize> = winner.iter().flatten().copied().collect();
        let mut selected: Vec<&Cand> = won.into_iter().map(|k| pool[k]).collect();
        selected.sort_by(|a, b| pref(a, b));

        // If `fallback_scales` is configured on this band, fill any AOI cells still uncovered
        // (e.g. 24k cells with only OrthophotoQuads or "Unregistered" scans) using coarser sheets
        // placed BEFORE primary sheets so all valid primary quads paint on top.
        let mut fallback_cands: Vec<Cand<'_>> = Vec::new();
        let mut fallback_selected: Vec<usize> = Vec::new();
        let fb_scales = band.effective_fallback_scales();
        if !fb_scales.is_empty() && winner.iter().any(|w| w.is_none()) {
            let mut fb_seen = HashSet::new();
            for s in candidates {
                if !fb_seen.insert(s.scan_id) || !fb_scales.contains(&s.scale) {
                    continue;
                }
                if !band.fallback_grid_matches(&s.grid_size) {
                    continue;
                }
                if !intersects_aoi(aoi, s) || overrides.is_blacklisted(s.scan_id) || s.has_variation(&band.exclude_variations) || !has_valid_url(&s.geotiff_url) {
                    continue;
                }
                if s.date_on_map.is_none() && !forced_set.contains(&s.scan_id) {
                    continue;
                }
                let points: Vec<usize> = pts
                    .iter()
                    .enumerate()
                    .filter(|&(i, (x, y))| winner[i].is_none() && s.bounds.contains_point(*x, *y))
                    .map(|(i, _)| i)
                    .collect();
                if points.is_empty() {
                    continue;
                }
                let c = Cand { sheet: s, band: band.name.clone(), cell: s.cell_key(), points };
                if forced_set.contains(&s.scan_id) || in_epoch(epoch, &c) {
                    fallback_cands.push(c);
                }
            }
            let mut fb_winner: HashMap<usize, usize> = HashMap::new();
            for (k, c) in fallback_cands.iter().enumerate() {
                for &i in &c.points {
                    match fb_winner.get(&i).copied() {
                        Some(w) if rule_cmp(fallback_cands[w].sheet, c.sheet) != Ordering::Less => {}
                        _ => {
                            fb_winner.insert(i, k);
                        }
                    }
                }
            }
            let mut fb_vec: Vec<usize> = fb_winner.values().copied().collect::<BTreeSet<_>>().into_iter().collect();
            fb_vec.sort_by(|&a, &b| rule_cmp(fallback_cands[a].sheet, fallback_cands[b].sheet));
            fallback_selected = fb_vec;
        }
        let missing: Vec<String> = band_c
            .iter()
            .filter(|c| c.points.iter().any(|&i| winner[i].is_none() && !fallback_selected.iter().any(|&k| fallback_cands[k].points.contains(&i))))
            .map(|c| c.cell.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut avail = vec![false; pts.len()];
        for c in band_c.iter().chain(forced.iter()) {
            for &i in &c.points {
                avail[i] = true;
            }
        }
        for &k in &fallback_selected {
            for &i in &fallback_cands[k].points {
                avail[i] = true;
            }
        }
        let mut sel = vec![false; pts.len()];
        for &k in &fallback_selected {
            for &i in &fallback_cands[k].points {
                sel[i] = true;
            }
        }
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

        let combined_sheets: Vec<&Sheet> = fallback_selected
            .iter()
            .map(|&k| fallback_cands[k].sheet)
            .chain(selected.iter().map(|c| c.sheet))
            .collect();
        let (publish, reason) = if combined_sheets.is_empty() {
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

        let ids: Vec<u64> = combined_sheets.iter().map(|s| s.scan_id).collect();
        (
            (
                PlannedLayer {
                    epoch: epoch.name.clone(),
                    band: band.name.clone(),
                    publish,
                    coverage,
                    aoi_coverage: aoi_cov,
                    sheets: ids.clone(),
                    missing_cells: missing.clone(),
                },
                combined_sheets,
            ),
            LayerCoverage {
                epoch: epoch.name.clone(),
                band: band.name.clone(),
                coverage,
                aoi_coverage: aoi_cov,
                available_coverage: avail_cov,
                published: publish,
                reason,
                sheets: ids,
                missing_cells: missing,
            },
        )
    };
    let results: Vec<_> = if pairs.len() <= 1 {
        pairs.iter().map(compute_layer).collect()
    } else {
        pairs.par_iter().map(compute_layer).collect()
    };
    let mut layers = Vec::with_capacity(results.len());
    let mut cov_layers = Vec::with_capacity(results.len());
    for (layer_pair, cov) in results {
        layers.push(layer_pair);
        cov_layers.push(cov);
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

/// Whether a candidate is eligible for this epoch (decade and edition rules filter by year/imprint).
fn in_epoch(epoch: &EpochConfig, c: &Cand) -> bool {
    match epoch.rule {
        EpochRule::Latest | EpochRule::Earliest | EpochRule::Series => true,
        EpochRule::Nearest => {
            epoch.from.is_none_or(|y0| c.sheet.date_on_map.is_some_and(|y| y >= y0) || c.sheet.imprint_year.is_some_and(|y| y >= y0))
                && epoch.to.is_none_or(|y1| c.sheet.date_on_map.is_some_and(|y| y <= y1) || c.sheet.imprint_year.is_some_and(|y| y <= y1))
        }
        EpochRule::Decade => epoch.decade.is_some_and(|d| c.sheet.date_on_map.is_some_and(|y| y >= d && y <= d + 9)),
        EpochRule::Edition => {
            epoch.year.is_none_or(|y| c.sheet.date_on_map == Some(y))
                && epoch.imprint.is_none_or(|imp| c.sheet.imprint_year == Some(imp))
                && epoch.from.is_none_or(|y0| c.sheet.date_on_map.is_some_and(|y| y >= y0))
                && epoch.to.is_none_or(|y1| c.sheet.date_on_map.is_some_and(|y| y <= y1))
        }
    }
}

#[cfg(test)]
mod tests;

//! histopo-select: AOI loading + epoch/band selection -> `Plan` + coverage report.

use anyhow::Result;
use geo::{Area, BooleanOps, BoundingRect, Contains, Coord, LineString, MultiPolygon, Point, Polygon, Rect};
use histopo_core::config::{EpochConfig, EpochRule};
use histopo_core::{Config, DecadePolicy, Overrides, Plan, PlannedLayer, Sheet, TrueFootprint, TrueFootprints};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub mod aoi;
pub mod fillshape;

use fillshape::FillShape;

/// Bump when the selection algorithm changes; part of the `plan` input hash so `--resume` re-plans.
/// 2: same-scale gap-fill tier (`same_scale_fill`).
/// 3: gap-fill sheets carry a `Plan::fill_regions` entry (won lattice cells + margin).
/// 4: lattice tests use TRUE (NAD83) footprints of each sheet's map datum; geometric sliver fill
///    (uncovered strips between quads of different datums) with fine-grid `Plan::fill_regions`.
/// 8: sliver fill reaches across block borders (`Aoi::fill_domain` halo, neighbouring blocks' best
///    sheets as context); a Hawaii sheet labelled NAD/NAD27/Unstated is Old Hawaiian (`catalog_datum`).
pub const SELECT_VERSION: u32 = 8;

/// Dilation of a filler's won lattice cells, in lattice steps: it underlaps the primary sheets
/// (painted on top) so no hairline gap opens along the border.
pub const FILL_MARGIN_CELLS: i64 = 2;

/// Uncovered strips narrower than this (degrees, ~15 m) are noise (edition-to-edition neatline
/// jitter), not datum-shift slivers, and are not filled.
pub const MIN_SLIVER_WIDTH_DEG: f64 = 1.5e-4;
/// Sliver filler margin around the strip: twice its width, clamped to this range (degrees).
pub const SLIVER_MARGIN_MIN_DEG: f64 = 1.0e-3;
pub const SLIVER_MARGIN_MAX_DEG: f64 = 3.0e-3;
/// Passes over one tier of sliver-fill candidates (see `fill_slivers`).
pub const SLIVER_TIER_PASSES: usize = 3;
/// Fine cells (~10 m) a filler may reach under a neighbouring block's primary sheet (`context`).
pub const CONTEXT_UNDERLAP_CELLS: i64 = 3;
/// A sliver pixel is kept only if selected primaries lie on both opposite sides within
/// `max(SLIVER_ENCLOSE_WIDTHS x local sliver width, SLIVER_ENCLOSE_MIN_DEG)` (~600 m). Strips along the
/// AOI's outer edge (block AOIs are built from untransformed per-datum footprints) fail this.
pub const SLIVER_ENCLOSE_WIDTHS: f64 = 3.0;
pub const SLIVER_ENCLOSE_MIN_DEG: f64 = 5.4e-3;

/// Lattice-cell index `(i, j)` of a point (cell = square of side `LATTICE_STEP_DEG`).
type Cell = (i64, i64);

/// Per-layer outcome used to derive `Plan::fill_regions`.
#[derive(Default)]
struct LayerFill {
    /// scan_id -> used area of that filler sheet in this layer, in TRUE (NAD83) space.
    filler: HashMap<u64, FillShape>,
    /// Primary (non-gap-fill) sheets of this layer.
    primary: Vec<u64>,
}

fn cell_of(aoi: &aoi::Aoi, (x, y): (f64, f64)) -> Cell {
    let b = &aoi.bbox;
    (((x - b.west) / LATTICE_STEP_DEG).floor() as i64, ((y - b.south) / LATTICE_STEP_DEG).floor() as i64)
}

/// Region (in the sheet's MAP datum) for a filler's used `shape` (true space): rectangles shifted
/// back by the footprint's datum shift, clamped to the map-datum neatline. None when empty or when
/// it covers the whole footprint (nothing to restrict).
pub fn fill_region_from_shape(shape: &FillShape, aoi_bbox: &histopo_core::Bounds, bounds: &histopo_core::Bounds, shift: [f64; 2]) -> Option<histopo_core::FillRegion> {
    let mut rects: Vec<[f64; 4]> = shape
        .to_rects((aoi_bbox.west, aoi_bbox.south))
        .into_iter()
        .filter_map(|r| {
            let r = [
                (r[0] - shift[0]).max(bounds.west),
                (r[1] - shift[1]).max(bounds.south),
                (r[2] - shift[0]).min(bounds.east),
                (r[3] - shift[1]).min(bounds.north),
            ];
            (r[2] - r[0] > 1e-9 && r[3] - r[1] > 1e-9).then_some(r)
        })
        .collect();
    if rects.is_empty() {
        return None;
    }
    rects.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let region = histopo_core::FillRegion { rects };
    let full = (bounds.east - bounds.west) * (bounds.north - bounds.south);
    (region.area_deg2() < full * (1.0 - 1e-9)).then_some(region)
}

/// Compact region for a filler that won lattice `cells` (no datum shift): `cells` dilated by
/// `margin` cells, merged into DISJOINT rectangles and clamped to the footprint.
pub fn fill_region_from_cells(cells: &BTreeSet<Cell>, margin: i64, aoi_bbox: &histopo_core::Bounds, bounds: &histopo_core::Bounds) -> Option<histopo_core::FillRegion> {
    if cells.is_empty() {
        return None;
    }
    fill_region_from_shape(&FillShape::from_cells(cells, margin), aoi_bbox, bounds, [0.0, 0.0])
}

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
    /// Selected scans without a published GeoTIFF ("Unregistered"): rasterised from their GeoPDF and
    /// georeferenced by `clip` (`Sheet::is_geopdf`).
    #[serde(default)]
    pub self_georeferenced: Vec<u64>,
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

/// A sheet's true (NAD83) footprint with its polygon.
struct Fp {
    fp: TrueFootprint,
    poly: Polygon<f64>,
}

impl Fp {
    fn new(fp: TrueFootprint) -> Self {
        let poly = Polygon::new(LineString::from(fp.ring.iter().map(|p| Coord { x: p[0], y: p[1] }).collect::<Vec<_>>()), vec![]);
        Self { fp, poly }
    }
}

/// Whether the footprint overlaps `region` (the AOI, or its sliver-fill domain: AOI + halo).
fn intersects_region(region: &MultiPolygon<f64>, f: &Fp) -> bool {
    let Some(r) = mp_bbox(region) else { return false };
    let b = &f.fp.bbox;
    if !(b.west < r[2] && b.east > r[0] && b.south < r[3] && b.north > r[1]) {
        return false;
    }
    region.intersection(&f.poly).unsigned_area() > MIN_INTERSECT_AREA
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

/// Tie-break placed right after the edition date in every epoch rule: a registered GeoTIFF beats a
/// GeoPDF-only ("Unregistered") scan of equal rank, which needs self-georeferencing in `clip`.
fn registered_first(a: &Sheet, b: &Sheet) -> Ordering {
    (!a.is_geopdf()).cmp(&!b.is_geopdf())
}

/// A scan counts as having the woodland tint at or above this share of sampled pixels.
pub const WOODLAND_MIN_SHARE: f64 = 0.01;

/// Ordering where Greater means "preferred" under the `latest` rule (scans of one edition:
/// the one with the woodland tint wins, see `build_plan_with`).
fn latest_cmp(a: &Sheet, b: &Sheet, wood: &dyn Fn(&Sheet) -> bool) -> Ordering {
    a.date_on_map
        .cmp(&b.date_on_map)
        .then_with(|| registered_first(a, b))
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
        .then_with(|| registered_first(a, b))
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
        .then_with(|| registered_first(a, b))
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
            .filter(|c| c.map_name == s.map_name && c.state == s.state && c.date_on_map == s.date_on_map && c.scale == s.scale && c.grid_size == s.grid_size && has_valid_url(&c.geotiff_url) && !c.is_geopdf())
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
    build_plan_fp(cfg, aoi, candidates, overrides, woodland, &TrueFootprints::identity())
}

/// Polygon width estimate `2 * area / perimeter` (exact for a thin strip), degrees.
fn poly_width(p: &Polygon<f64>) -> f64 {
    let per: f64 = std::iter::once(p.exterior()).chain(p.interiors().iter()).map(|r| r.0.windows(2).map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y)).sum::<f64>()).sum();
    if per <= 0.0 {
        0.0
    } else {
        2.0 * p.unsigned_area() / per
    }
}

fn mp_bbox(m: &MultiPolygon<f64>) -> Option<[f64; 4]> {
    let mut b: Option<[f64; 4]> = None;
    for p in &m.0 {
        for c in &p.exterior().0 {
            let e = b.get_or_insert([c.x, c.y, c.x, c.y]);
            e[0] = e[0].min(c.x);
            e[1] = e[1].min(c.y);
            e[2] = e[2].max(c.x);
            e[3] = e[3].max(c.y);
        }
    }
    b
}

fn bb_overlap(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

/// As `build_plan_with`, with the TRUE footprints of the sheets (map datum -> NAD83, see
/// `TrueFootprints::compute`): lattice containment, gap tiers and fill regions use them, and the
/// geometric sliver fill closes strips that no selected sheet covers because neighbouring quads sit on
/// different datum graticules.
pub fn build_plan_fp(
    cfg: &Config,
    aoi: &aoi::Aoi,
    candidates: &[Sheet],
    overrides: &Overrides,
    woodland: &HashMap<u64, f64>,
    footprints: &TrueFootprints,
) -> Result<(Plan, CoverageReport)> {
    let fps: HashMap<u64, Fp> = candidates.iter().map(|s| (s.scan_id, Fp::new(footprints.get(s)))).collect();
    // Measured woodland share wins; scans that could not be probed (e.g. GeoPDF-only scans,
    // which /vsicurl/ cannot read) fall back to the catalog's "Woodland" variation flag.
    let wood = |s: &Sheet| match woodland.get(&s.scan_id) {
        Some(&v) => v >= WOODLAND_MIN_SHARE,
        None => s.has_variation(&["Woodland".to_string()]),
    };
    let pts = lattice(aoi);
    // AOI + halo (block AOIs): sheets that only touch the halo are candidates for sliver fill, never
    // for lattice selection (they have no lattice point).
    let domain = aoi.fill_domain();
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
        if !intersects_region(&domain, &fps[&s.scan_id]) {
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
        if let Some(why) = overrides.datum_excluded(s.scan_id, &s.datum) {
            excluded.push(Excluded { scan_id: s.scan_id, reason: why });
            continue;
        }
        if !has_valid_url(&s.geotiff_url) {
            excluded.push(Excluded { scan_id: s.scan_id, reason: format!("invalid geotiff_url ({})", s.geotiff_url.trim()) });
            continue;
        }
        if s.is_geopdf() && !band.use_unregistered {
            excluded.push(Excluded { scan_id: s.scan_id, reason: "Unregistered (GeoPDF only; use_unregistered = false)".into() });
            continue;
        }
        let points: Vec<usize> = pts
            .iter()
            .enumerate()
            .filter(|(_, (x, y))| fps[&s.scan_id].fp.contains(*x, *y))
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

        // Gap tiers (painted bottom -> top: coarser fallback, same-scale fill, primary).
        // Tier "same-scale": sheets whose scale belongs to this band but whose grid_size is not in
        // `grid_sizes` (7.5x15' or "NA" 1:24k island sheets); fills points no primary sheet covers.
        // Tier "fallback": coarser `fallback_scales` sheets for points still uncovered after that.
        let usable = |s: &Sheet| -> bool {
            intersects_region(&domain, &fps[&s.scan_id])
                && !overrides.is_blacklisted(s.scan_id)
                && !s.has_variation(&band.exclude_variations)
                && has_valid_url(&s.geotiff_url)
                && (band.use_unregistered || !s.is_geopdf())
                && overrides.datum_excluded(s.scan_id, &s.datum).is_none()
                && (s.date_on_map.is_some() || forced_set.contains(&s.scan_id))
        };
        // Pick per-point winners among `cands` (points already restricted to uncovered ones).
        let pick = |cands: &[Cand<'_>]| -> (Vec<usize>, HashMap<usize, usize>) {
            let mut w: HashMap<usize, usize> = HashMap::new();
            for (k, c) in cands.iter().enumerate() {
                for &i in &c.points {
                    match w.get(&i).copied() {
                        Some(j) if rule_cmp(cands[j].sheet, c.sheet) != Ordering::Less => {}
                        _ => {
                            w.insert(i, k);
                        }
                    }
                }
            }
            let mut v: Vec<usize> = w.values().copied().collect::<BTreeSet<_>>().into_iter().collect();
            v.sort_by(|&a, &b| rule_cmp(cands[a].sheet, cands[b].sheet));
            (v, w)
        };
        let tier_cands = |scale_ok: &dyn Fn(&Sheet) -> bool, covered: &dyn Fn(usize) -> bool| -> Vec<Cand<'_>> {
            let mut out: Vec<Cand<'_>> = Vec::new();
            let mut t_seen = HashSet::new();
            for s in candidates {
                if !t_seen.insert(s.scan_id) || !scale_ok(s) || !usable(s) {
                    continue;
                }
                let points: Vec<usize> = pts
                    .iter()
                    .enumerate()
                    .filter(|&(i, (x, y))| !covered(i) && fps[&s.scan_id].fp.contains(*x, *y))
                    .map(|(i, _)| i)
                    .collect();
                if points.is_empty() {
                    continue;
                }
                let c = Cand { sheet: s, band: band.name.clone(), cell: s.cell_key(), points };
                if forced_set.contains(&s.scan_id) || in_epoch(epoch, &c) {
                    out.push(c);
                }
            }
            out
        };

        let mut same_cands: Vec<Cand<'_>> = Vec::new();
        let mut same_selected: Vec<usize> = Vec::new();
        let mut same_won: HashMap<usize, usize> = HashMap::new();
        if band.same_scale_fill && !band.grid_sizes.is_empty() && winner.iter().any(|w| w.is_none()) {
            same_cands = tier_cands(&|s| band.same_scale_fill_matches(s.scale, &s.grid_size), &|i| winner[i].is_some());
            (same_selected, same_won) = pick(&same_cands);
        }
        let mut same_cov = vec![false; pts.len()];
        for &k in &same_selected {
            for &i in &same_cands[k].points {
                same_cov[i] = true;
            }
        }

        let mut fallback_cands: Vec<Cand<'_>> = Vec::new();
        let mut fallback_selected: Vec<usize> = Vec::new();
        let mut fallback_won: HashMap<usize, usize> = HashMap::new();
        let fb_scales = band.effective_fallback_scales();
        if !fb_scales.is_empty() && winner.iter().enumerate().any(|(i, w)| w.is_none() && !same_cov[i]) {
            fallback_cands = tier_cands(&|s| fb_scales.contains(&s.scale) && band.fallback_grid_matches(&s.grid_size), &|i| winner[i].is_some() || same_cov[i]);
            (fallback_selected, fallback_won) = pick(&fallback_cands);
        }
        let mut gap_cov = same_cov.clone();
        for &k in &fallback_selected {
            for &i in &fallback_cands[k].points {
                gap_cov[i] = true;
            }
        }
        let missing: Vec<String> = band_c
            .iter()
            .filter(|c| c.points.iter().any(|&i| winner[i].is_none() && !gap_cov[i]))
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
        for &k in &same_selected {
            for &i in &same_cands[k].points {
                avail[i] = true;
            }
        }
        let mut sel = vec![false; pts.len()];
        for &k in &fallback_selected {
            for &i in &fallback_cands[k].points {
                sel[i] = true;
            }
        }
        for &k in &same_selected {
            for &i in &same_cands[k].points {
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

        // Used area (true space) of every gap-fill sheet: won lattice cells + margin.
        let mut lf = LayerFill { primary: selected.iter().map(|c| c.sheet.scan_id).collect(), ..Default::default() };
        {
            let mut cells: HashMap<u64, BTreeSet<Cell>> = HashMap::new();
            for (cands, won) in [(&same_cands, &same_won), (&fallback_cands, &fallback_won)] {
                for (&i, &k) in won {
                    cells.entry(cands[k].sheet.scan_id).or_default().insert(cell_of(aoi, pts[i]));
                }
            }
            for (id, c) in cells {
                lf.filler.insert(id, FillShape::from_cells(&c, FILL_MARGIN_CELLS));
            }
        }

        // Sliver fill: strips that no selected sheet covers because neighbouring quads sit on different
        // datum graticules (or the lattice is too coarse to see them). Geometric, not lattice-based.
        let mut sliver_sheets: Vec<&Sheet> = Vec::new();
        if !selected.is_empty() || !lf.filler.is_empty() {
            let tier_sheets = |scale_ok: &dyn Fn(&Sheet) -> bool| -> Vec<&Sheet> {
                let mut seen = HashSet::new();
                let mut v: Vec<&Sheet> = Vec::new();
                for s in candidates {
                    if !seen.insert(s.scan_id) || !scale_ok(s) || !usable(s) {
                        continue;
                    }
                    let c = Cand { sheet: s, band: band.name.clone(), cell: String::new(), points: Vec::new() };
                    if forced_set.contains(&s.scan_id) || in_epoch(epoch, &c) {
                        v.push(s);
                    }
                }
                v.sort_by(|a, b| rule_cmp(b, a));
                v
            };
            let mut primary_ids: HashSet<u64> = selected.iter().map(|c| c.sheet.scan_id).collect();
            // Block AOIs: the best-preference sheet of every catalog cell that lies wholly OUTSIDE the
            // AOI (a neighbouring block's primary) is painted by that neighbour. It counts as covered
            // and as solid ground for the enclosure test, and is never a filler here.
            let mut context: Vec<&Cand> = Vec::new();
            if aoi.fill_halo > 0.0 {
                let mut by_cell: BTreeMap<&str, Vec<&Cand>> = BTreeMap::new();
                for c in &pool {
                    by_cell.entry(c.cell.as_str()).or_default().push(c);
                }
                for g in by_cell.values() {
                    if g.iter().all(|c| c.points.is_empty() && !primary_ids.contains(&c.sheet.scan_id)) {
                        if let Some(best) = g.iter().copied().max_by(|a, b| pref(a, b)) {
                            context.push(best);
                        }
                    }
                }
                primary_ids.extend(context.iter().map(|c| c.sheet.scan_id));
            }
            let mut tiers: Vec<Vec<&Sheet>> = Vec::new();
            let mut pool_sorted: Vec<&Cand> = pool.iter().copied().filter(|c| !primary_ids.contains(&c.sheet.scan_id)).collect();
            pool_sorted.sort_by(|a, b| pref(b, a));
            tiers.push(pool_sorted.iter().map(|c| c.sheet).collect());
            if band.same_scale_fill && !band.grid_sizes.is_empty() {
                tiers.push(tier_sheets(&|s| band.same_scale_fill_matches(s.scale, &s.grid_size) && !primary_ids.contains(&s.scan_id)));
            }
            if !fb_scales.is_empty() {
                tiers.push(tier_sheets(&|s| fb_scales.contains(&s.scale) && band.fallback_grid_matches(&s.grid_size) && !primary_ids.contains(&s.scan_id)));
            }
            let origin = (aoi.bbox.west, aoi.bbox.south);
            let mut covered: Vec<MultiPolygon<f64>> = selected.iter().map(|c| MultiPolygon(vec![fps[&c.sheet.scan_id].poly.clone()])).collect();
            let mut filled_regions: Vec<MultiPolygon<f64>> = Vec::new();
            for (id, shape) in &lf.filler {
                for r in shape.to_rects(origin) {
                    filled_regions.push(Rect::new((r[0], r[1]), (r[2], r[3])).to_polygon().intersection(&fps[id].poly));
                }
            }
            covered.extend(filled_regions.iter().cloned());
            covered.extend(context.iter().map(|c| MultiPolygon(vec![fps[&c.sheet.scan_id].poly.clone()])));
            let primary_polys: Vec<&Polygon<f64>> = selected.iter().map(|c| &fps[&c.sheet.scan_id].poly).collect();
            let context_polys: Vec<&Polygon<f64>> = context.iter().map(|c| &fps[&c.sheet.scan_id].poly).collect();
            let filled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fill_slivers(aoi, &domain, &fps, &primary_polys, &context_polys, &filled_regions, covered, &tiers)));
            match filled {
                Ok(f) => {
                    for (s, shape) in f.into_iter().rev() {
                        match lf.filler.get_mut(&s.scan_id) {
                            Some(existing) => existing.union(&shape),
                            None => {
                                lf.filler.insert(s.scan_id, shape);
                            }
                        }
                        if !fallback_selected.iter().any(|&k| fallback_cands[k].sheet.scan_id == s.scan_id) && !same_selected.iter().any(|&k| same_cands[k].sheet.scan_id == s.scan_id) {
                            sliver_sheets.push(s);
                        }
                    }
                }
                Err(_) => tracing::warn!("sliver fill skipped for layer {}/{}: geometry error", epoch.name, band.name),
            }
        }

        let combined_sheets: Vec<&Sheet> = fallback_selected
            .iter()
            .map(|&k| fallback_cands[k].sheet)
            .chain(same_selected.iter().map(|&k| same_cands[k].sheet))
            .chain(sliver_sheets.iter().copied())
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
            lf,
        )
    };
    let results: Vec<_> = if pairs.len() <= 1 {
        pairs.iter().map(compute_layer).collect()
    } else {
        pairs.par_iter().map(compute_layer).collect()
    };
    let mut layers = Vec::with_capacity(results.len());
    let mut cov_layers = Vec::with_capacity(results.len());
    let mut filler_shapes: BTreeMap<u64, FillShape> = BTreeMap::new();
    let mut primary_ids: HashSet<u64> = HashSet::new();
    for (layer_pair, cov, lf) in results {
        if layer_pair.0.publish {
            primary_ids.extend(lf.primary);
            for (id, shape) in lf.filler {
                filler_shapes.entry(id).or_default().union(&shape);
            }
        }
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
    // Region per filler: only sheets that are filler in EVERY published layer using them (a sheet
    // primary in any layer is clipped whole; clipped outputs are keyed per band/scan, not per layer).
    let fill_regions: BTreeMap<u64, histopo_core::FillRegion> = filler_shapes
        .iter()
        .filter(|(id, _)| !primary_ids.contains(id))
        .filter_map(|(id, shape)| {
            let sheet = sheets.get(id)?;
            fill_region_from_shape(shape, &aoi.bbox, &sheet.bounds, fps.get(id)?.fp.shift).map(|r| (*id, r))
        })
        .collect();
    let self_georeferenced: Vec<u64> = sheets.values().filter(|s| s.is_geopdf()).map(|s| s.scan_id).collect();
    let plan = Plan {
        fill_regions,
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
        self_georeferenced,
    };
    Ok((plan, report))
}

/// Geometric sliver fill. `covered` = true-space polygons already painted (primary footprints and
/// gap-filler regions); `tiers` = candidate sheets per tier, each in DESCENDING preference. Every
/// candidate in turn takes the part of its footprint inside `domain` (the AOI, plus the halo of a block
/// AOI) that is still uncovered, if
/// that part is wider than `MIN_SLIVER_WIDTH_DEG`. Returns (sheet, used area + margin) in
/// assignment order (best preference first).
#[allow(clippy::too_many_arguments)]
fn fill_slivers<'a>(
    aoi: &aoi::Aoi,
    domain: &MultiPolygon<f64>,
    fps: &HashMap<u64, Fp>,
    primaries: &[&Polygon<f64>],
    context: &[&Polygon<f64>],
    filled_regions: &[MultiPolygon<f64>],
    covered: Vec<MultiPolygon<f64>>,
    tiers: &[Vec<&'a Sheet>],
) -> Vec<(&'a Sheet, FillShape)> {
    let mut cover: Vec<([f64; 4], MultiPolygon<f64>)> = covered.into_iter().filter_map(|m| mp_bbox(&m).map(|b| (b, m))).collect();
    let origin = (aoi.bbox.west, aoi.bbox.south);
    let aoi_bb = mp_bbox(domain).unwrap_or([aoi.bbox.west, aoi.bbox.south, aoi.bbox.east, aoi.bbox.north]);
    // Selected primary true footprints near the AOI, rasterised once for the enclosure test.
    let mut solid = FillShape::default();
    let pad = SLIVER_ENCLOSE_MIN_DEG * 4.0;
    // Context sheets (a neighbouring block's primaries) are solid ground for the enclosure test, but
    // that block paints them: a filler must not underlap them deeper than `CONTEXT_UNDERLAP_CELLS`.
    let mut ctx_shape = FillShape::default();
    let near = |p: &Polygon<f64>| {
        let r = p.bounding_rect().map(|r| [r.min().x, r.min().y, r.max().x, r.max().y]);
        r.is_some_and(|b| bb_overlap(&b, &[aoi_bb[0] - pad, aoi_bb[1] - pad, aoi_bb[2] + pad, aoi_bb[3] + pad]))
    };
    for p in primaries.iter().filter(|p| near(p)) {
        solid.union(&FillShape::from_polygon(p, origin));
    }
    for p in context.iter().filter(|p| near(p)) {
        let fs = FillShape::from_polygon(p, origin);
        ctx_shape.union(&fs);
        solid.union(&fs);
    }
    // Gap-filler regions painted by the lattice tiers are real map too.
    for m in filled_regions {
        for p in m.0.iter().filter(|p| near(p)) {
            solid.union(&FillShape::from_polygon(p, origin));
        }
    }
    let mut out: Vec<(&Sheet, FillShape)> = Vec::new();
    let mut done: HashSet<u64> = HashSet::new();
    for tier in tiers {
        // A strip accepted by one candidate can enclose another strip that an earlier (better) candidate
        // of the same tier had to skip: repeat the tier while it still accepts something, so the result
        // does not depend on the order within the tier.
        for _pass in 0..SLIVER_TIER_PASSES {
            let accepted_before = out.len();
            for &s in tier {
                if done.contains(&s.scan_id) {
                    continue;
                }
                let f = &fps[&s.scan_id];
                let bb = [f.fp.bbox.west, f.fp.bbox.south, f.fp.bbox.east, f.fp.bbox.north];
                if !bb_overlap(&bb, &aoi_bb) {
                    continue;
                }
                let mut left = MultiPolygon(vec![f.poly.clone()]);
                for (cb, cm) in &cover {
                    if left.0.is_empty() {
                        break;
                    }
                    if bb_overlap(&bb, cb) {
                        left = left.difference(cm);
                    }
                }
                if left.unsigned_area() < 1e-9 {
                    continue;
                }
                let kept: Vec<Polygon<f64>> = domain.intersection(&left).0.into_iter().filter(|p| poly_width(p) >= MIN_SLIVER_WIDTH_DEG).collect();
                if kept.is_empty() {
                    continue;
                }
                let mut shape = FillShape::default();
                let mut accepted = FillShape::default();
                for p in &kept {
                    let margin = (2.0 * poly_width(p)).clamp(SLIVER_MARGIN_MIN_DEG, SLIVER_MARGIN_MAX_DEG);
                    let cells = (margin / fillshape::FINE_STEP_DEG).ceil() as i64;
                    let reach = ((SLIVER_ENCLOSE_WIDTHS * poly_width(p)).max(SLIVER_ENCLOSE_MIN_DEG) / fillshape::FINE_STEP_DEG).ceil() as i64;
                    let enclosed = FillShape::from_polygon(p, origin).enclosed_by(&solid, reach);
                    if !enclosed.is_empty() {
                        accepted.union(&enclosed);
                        if ctx_shape.is_empty() {
                            shape.union(&enclosed.dilate(cells));
                        } else {
                            shape.union(&enclosed.dilate(CONTEXT_UNDERLAP_CELLS.min(cells)));
                            shape.union(&enclosed.dilate(cells).retain(|i, j| !ctx_shape.contains(i, j)));
                        }
                    }
                }
                if shape.is_empty() {
                    continue;
                }
                // Strips already filled are real map for the enclosure test of the next candidates.
                solid.union(&accepted);
                let m = MultiPolygon(kept);
                if let Some(b) = mp_bbox(&m) {
                    cover.push((b, m));
                }
                done.insert(s.scan_id);
                out.push((s, shape));
            }
            if out.len() == accepted_before {
                break;
            }
        }
    }
    out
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

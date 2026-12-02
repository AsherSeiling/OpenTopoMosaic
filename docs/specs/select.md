# Spec: histopo-select

AOI loading + epoch/band selection → `Plan` (core::model) + coverage report.
Pure logic except AOI download; takes candidate sheets as input (does not depend on catalog).

## Public API
```rust
pub mod aoi {
    pub struct Aoi {
        pub name: String,
        pub geoid: String,
        pub polygon: geo::MultiPolygon<f64>,   // lon/lat, NAD83 (EPSG:4269)
        pub bbox: Bounds,
    }
    /// Use cached `layout.aoi_geojson()` if present; else GET
    /// `{tigerweb_url}?where=GEOID%3D%27{geoid}%27&outFields=GEOID,NAME&outSR=4269&f=geojson`
    /// (reqwest::blocking, UA "histopo/0.1"), validate exactly 1 feature, save, return.
    pub fn load_or_fetch(cfg: &Config, layout: &Layout) -> Result<Aoi>;
    /// Parse a GeoJSON FeatureCollection/Feature with Polygon or MultiPolygon geometry.
    pub fn from_geojson_str(s: &str, name: &str, geoid: &str) -> Result<Aoi>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    pub aoi: String,
    pub policy: String,                  // "strict" | "partial"
    pub lattice_step_deg: f64,
    pub aoi_points: usize,
    pub layers: Vec<LayerCoverage>,
    pub excluded: Vec<Excluded>,         // sheets not eligible, with reason
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerCoverage {
    pub epoch: String, pub band: String,
    pub coverage: f64,             // selected / available (within AOI)
    pub aoi_coverage: f64,         // selected / whole AOI
    pub available_coverage: f64,   // any eligible edition in band / whole AOI
    pub published: bool,
    pub reason: String,            // e.g. "strict: coverage 0.73 < 1.0", "ok", "no sheets"
    pub sheets: Vec<u64>,
    pub missing_cells: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Excluded { pub scan_id: u64, pub reason: String }

/// Build the plan. `candidates` = catalog rows intersecting the AOI bbox (any scale).
pub fn build_plan(cfg: &Config, aoi: &aoi::Aoi, candidates: &[Sheet], overrides: &Overrides)
    -> Result<(Plan, CoverageReport)>;
/// Variant accepting cached `woodland` pixel-share map for duplicate-edition tie-breaking;
/// computes multiple `(epoch, band)` layers concurrently via `rayon`.
pub fn build_plan_with(cfg: &Config, aoi: &aoi::Aoi, candidates: &[Sheet], overrides: &Overrides, woodland: &std::collections::HashMap<u64, f64>)
    -> Result<(Plan, CoverageReport)>;
```

## Rules
1. Eligibility per sheet: `cfg.band_for_scale(scale)` is Some; not `overrides.is_blacklisted`;
   `date_on_map` is Some (else Excluded "no date_on_map"); `geotiff_url` non-empty; bounds
   intersect the AOI polygon with positive area (use geo BooleanOps intersection area >
   1e-9 deg², or an equivalent — touching only = not eligible; silently drop non-intersecting).
   Datum difference NAD27 vs NAD83 (~10 m) is ignored for selection/coverage.
2. Cells: within a band, group by `sheet.cell_key()`. Cells of different sizes may overlap
   (e.g. 100k band has 30'x30' and 30'x60' cells) — that's fine, they are independent cells.
   Sheets whose catalog `variations` include one of the band's `exclude_variations` (default
   OrthophotoQuad, OrthophotoMap, Planimetric) are excluded ("map type ..."): only line-drawn
   topos are used.
3. Per epoch and cell pick at most one sheet:
   - `latest`: max date_on_map; ties → print_release "Standard" over others → imprint_year desc
     (None last) → scan_id desc.
   - `earliest`: min date_on_map; ties → "Standard" first → imprint_year asc (None treated as
     date_on_map) → scan_id asc.
   - `decade` (d): date_on_map in [d, d+9]; pick like `latest` within that range.
   - `edition`: optional `year` (`date_on_map == year`), optional `imprint` (`imprint_year == imprint`), and optional `from`/`to` inclusive bounds on `date_on_map`; pick like `latest` among matching editions.
   - `nearest` (aliases `target`, `distribution`): required `year` (`date_on_map` target) plus optional `bias` in `-1.0..=1.0` (`< 0` favors older maps at/before `year`, `0.0` balanced, `> 0` favors newer maps at/after `year`; `-1.0`/`+1.0` strictly prefer one side and fall back across `year` only to fill gaps) and optional `from`/`to` bounds. Evaluates both `date_on_map` (base year) and `imprint_year` (photorevised/reprint year); picks minimum weighted distance, breaking equal distances in favor of base year over photorevised/imprint, then directional tie-break (`< 0` older, `>= 0` newer), woodland tint, and Standard release.
   - Override: `overrides.forced_for_epoch(epoch)` — if a forced scan_id is eligible-except-date
     and in this band/cell, it wins regardless of rule.
4. Layer order (`PlannedLayer.sheets`, bottom→top): `earliest` → date desc (oldest on top);
   others → date asc (newest on top). Tie → scan_id asc.
5. Coverage via a lattice of points over the AOI bbox, step 0.0025° (centre-of-cell points),
   keeping points inside the AOI polygon. available = points inside any eligible sheet of the
   band (all epochs); selected = points inside any selected sheet. coverage = selected/available
   (1.0 if available == 0 → but then layer is empty); aoi_coverage = selected/aoi_points.
6. publish: layer with no sheets → false ("no sheets"). latest/earliest → true. decade:
   strict → coverage >= 0.9999; partial → true.
7. `missing_cells`: band cells (eligible, any epoch) intersecting AOI with no selection this epoch.
8. Plan: one PlannedLayer for every (epoch, band) combination, in config order (epochs outer,
   bands inner, coarse→fine). `sheets` map = union of sheets of layers with publish=true only;
   `sheet_band` likewise. `created` = chrono::Utc::now() RFC3339. aoi_name = cfg.aoi.name.

## Tests
- `from_geojson_str` on `tests/fixtures/aoi_putnam.geojson`: bbox ≈ (-85.8093,35.9785,-85.1002,36.3051).
- Synthetic sheets (build in test): 4 cells of a 2x2 band grid fully covering a square AOI, with
  editions 1946/1955/1982 on various cells → latest picks max per cell; earliest min; 1950s
  only cells with a 1950s edition; strict decade with a missing cell → publish=false,
  coverage < 1, missing_cells lists it; partial → publish=true.
- Tie-breaks: Standard beats Advance at equal date; imprint ordering.
- Blacklist removes a sheet (next best chosen); force_edition picks a non-latest sheet.
- Sheet with no date → in `excluded`. Sheet whose scale is in no band → ignored.
- Edge-touching sheet not eligible. Layer ordering rules for earliest vs latest.
- `#[ignore]` network test for load_or_fetch.

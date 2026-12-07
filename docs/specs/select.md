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

## Same-scale gap fill (`SELECT_VERSION = 3`)
When a band sets `grid_sizes`, sheets of the band's own `scales` on another grid (7.5 X 15 Minute,
"NA", ...) are not primary candidates. For lattice points no primary sheet covers they form a tier
chosen per point with the epoch rule (same filters as fallback: AOI, blacklist, `exclude_variations`,
URL, datum, dated unless forced, `in_epoch`); only points still uncovered go to the coarser
`fallback_scales` tier. Paint order bottom -> top: coarser fallback, same-scale fill, primary.
`[[bands]] same_scale_fill = false` disables it. `SELECT_VERSION` is part of the plan input hash
(`reports/plan_input.json`), so `run --resume` re-plans after algorithm changes. Coverage, `avail`
and `missing_cells` include the tier.

### Fill regions (`Plan::fill_regions`, `SELECT_VERSION = 3`)
A gap-fill sheet (either tier) is chosen for the lattice points it wins, but its whole footprint
used to be clipped and painted, so strips of ocean / collar / title block showed next to the
primary sheets. Now every filler gets `Plan::fill_regions[scan_id]` (`core::model::FillRegion`):
the square lattice cells (side `LATTICE_STEP_DEG`) of the points it WON (not every point it
covers), dilated by `FILL_MARGIN_CELLS = 2` steps so it underlaps the primary sheets, merged into
DISJOINT rectangles (row runs, identical runs of consecutive rows stacked) and clamped to the
sheet footprint (`fill_region_from_cells`). A region covering the whole footprint is dropped.
Per-layer cell sets of a sheet are unioned; a sheet that is primary in ANY published layer gets no
region (clipped outputs are keyed per band/scan, not per layer, so it is clipped whole). Serde:
`#[serde(default)]`, absent in old plans. `clip` cuts to it, `qa`/`mosaic` skip neatline checks
and seams for such sheets (see clip.md).

### True footprints and sliver fill (`SELECT_VERSION = 5`)
Catalog bounds are on each sheet's own map-datum graticule, so a NAD83 1990s quad and its NAD27 /
Old Hawaiian neighbours do not tile on the ground (up to ~100 m CONUS, ~300 m x 340 m Hawaii).
`core::footprint::TrueFootprints::compute(gdal, sheets)` converts each sheet's neatline (4 segments
per edge, 17-vertex ring) to NAD83 with one batched `gdaltransform` per map datum over the unique
(datum, bounds) cells (same PROJ path as clip's cutline, NADCON5/Hawaii grids; cached per process;
NAD83 sheets and datums without a transform keep their bounds). `build_plan_fp(.., &TrueFootprints)`
(`build_plan_with` = identity footprints) then uses the true footprint for AOI intersection, lattice
containment, gap tiers and fill regions; the AOI stays NAD83/WGS 84.

Sliver fill (geometric, after primary selection and the two gap tiers): covered = true footprints of
the primary sheets + gap-filler regions; candidates in tier order (epoch pool incl. other editions,
then same-scale tier, then fallback scales; each by `rule_cmp`) each take `footprint - covered`
clipped to the AOI, keeping polygons wider than `MIN_SLIVER_WIDTH_DEG` (1.5e-4 deg ~ 15 m,
width = 2 area / perimeter). Only ENCLOSED sliver pixels count (v5): on the 1e-4 deg grid a pixel is
kept only if selected primary true footprints are hit on BOTH opposite sides (left and right, or up and
down) within max(`SLIVER_ENCLOSE_WIDTHS` = 3 x the strip's width, `SLIVER_ENCLOSE_MIN_DEG` = 5.4e-3
deg ~ 600 m) (`FillShape::enclosed_by`); the rest is dropped before filler/region choice. This keeps
genuine inter-quad datum gaps and AOI-interior holes and ignores the fake strips along the AOI's outer
edge (block AOIs are built from catalog footprints in each map's own datum, so an Old Hawaiian quad
leaves a ~300 m strip beyond its true footprint on outer coasts). Each kept strip becomes a filler (painted under the primaries, above
the gap tiers) whose `FillRegion` is the strip dilated by clamp(2 x width, 1e-3, 3e-3) deg,
rasterised on a 1e-4 deg grid anchored at the AOI SW corner (`fillshape::FillShape` row runs ->
disjoint rects), shifted back into the sheet's map datum by the footprint's mean datum shift and
clamped to its neatline. Lattice-won fill cells use the same representation (now 1e-4 deg exact
instead of 0.0025 steps). Planning cost: one `gdaltransform` spawn per datum per plan (~0.1-0.3 s,
a few thousand points) plus polygon differences per layer.

### Block borders: fill halo and context sheets (`SELECT_VERSION = 8`)
A block AOI (`scripts/blocks.py`; `properties.block` in its `aoi.geojson`, or an explicit
`properties.fill_halo` in degrees) is a union of 7.5' cells cut from UNTRANSFORMED catalog bounds and inset by 0.002 deg per
side, so the strip between two neighbouring blocks (2 x 0.002 plus a datum shift of up to ~0.003 deg; e.g. Makahalau 1956 Old
Hawaiian vs Kukuihaele 1995 NAD83 at lat 20.0) is in NO block AOI and no block could fill it. `Aoi::fill_domain` = AOI + a
`BLOCK_FILL_HALO_DEG` = 0.0075 halo around every axis-aligned rectangular component (free-form county outlines are not grown;
plain AOIs have halo 0 and behave exactly as before). Sheets that only touch the halo are candidates (no lattice points, so they
never win a lattice point and are never primary); sliver fill takes uncovered pieces inside the domain. The best-preference sheet
of every catalog cell lying wholly outside the AOI is the neighbouring block's primary ("context"): it counts as covered and as
solid ground for the enclosure test, is never a filler here, and a filler may underlap it by at most `CONTEXT_UNDERLAP_CELLS`
(3 fine cells ~30 m; the neighbour block paints it, so a deeper underlap would flip editions across the block border).
Both blocks derive the same filler for a shared strip (same preference rule), so their COGs agree there.
Enclosure ground (all AOIs, v8) now also counts the regions of lattice gap fillers and strips already accepted by earlier
candidates, and each tier of candidates is repeated (up to `SLIVER_TIER_PASSES` = 3) while it still accepts a strip, so a
four-way datum corner (e.g. the 0.0028 deg notch between Makahalau, Umikoa, Kukuihaele and Honokaa) is filled by the
preferred same-datum edition instead of a coarse fallback map, independent of candidate order.
Also in v8: `Sheet::catalog_datum` maps the generic labels NAD / NAD27 / Unstated of a Hawaii sheet to Old Hawaiian
(`Datum::regional_for_state`; the catalog has no real NAD27 Hawaii sheet, and NAD27 -> NAD83 has no grid in Hawaii, i.e.
identity, which placed e.g. Waipio 1916 / Makuu 1924 about 0.003 deg = 300 m off). `clip` then re-labels the scan CRS exactly like
the other Old Hawaiian sheets; the clip hash gets the map datum only for such re-mapped sheets.

## GeoPDF-only ("Unregistered") scans (`SELECT_VERSION = 6`)
- `BandConfig.use_unregistered` (default `true`): sheets with `Sheet::is_geopdf()` are eligible; `false` excludes
  them (`Excluded` reason "Unregistered (GeoPDF only; use_unregistered = false)", also from the gap tiers).
- Tie-break `registered_first` sits right after the edition date in `latest`/`earliest`/`series` (via `latest_cmp`)
  and `nearest` (after the distance/side/base-vs-imprint keys): a registered GeoTIFF beats a GeoPDF-only scan of
  equal rank; a newer GeoPDF edition still outranks an older GeoTIFF.
- GeoPDF scans are not woodland-probe twins (`edition_twins`): the remote probe cannot read a PDF.
- `CoverageReport.self_georeferenced` lists the selected GeoPDF-only scan ids; plan.json keeps the `.pdf` URL
  in `Sheet.geotiff_url` (the marker `fetch`/`clip` act on).

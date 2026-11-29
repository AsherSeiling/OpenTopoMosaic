# Graph Report - TΝ Μosaic  (2026-11-29)

## Corpus Check
- 67 files · ~73,358 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 12 file(s) not represented in the graph (top: .tif 4, (none) 2, .toml 2)

## Summary
- 1077 nodes · 2698 edges · 43 communities (38 shown, 5 thin omitted)
- Extraction: 94% EXTRACTED · 6% INFERRED · 0% AMBIGUOUS · INFERRED: 163 edges (avg confidence: 0.83)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `71fda4ad`
- Run `git rev-parse HEAD` and compare to check if the graph is stale.
- Run `graphify update .` after code changes (no API cost).

## Community Hubs (Navigation)
- Gdal
- fetch/src/lib.rs
- seams.rs
- main.rs
- catalog/src/lib.rs
- report/src/lib.rs
- grid.rs
- align_check.py
- distortion.rs
- clip/src/lib.rs
- publish/src/lib.rs
- qa/src/lib.rs
- color.rs
- Sheet
- content.rs
- tests.rs
- OpenTopoMosaic
- Config
- clip.rs
- gdal.rs
- Spec: histopo-mosaic
- check_sheet
- Backlog
- histopo-cli
- Website handoff: histopo Tennessee mosaic
- qa.rs
- Spec: histopo-qa
- Spec: histopo-clip
- histopo
- Spec: histopo-catalog
- Spec: histopo-fetch
- Spec: histopo-publish
- report
- Spec: histopo-select
- path
- Gdal
- make_fixtures.sh
- run_qa
- Datum
- geom.rs
- Overrides

## God Nodes (most connected - your core abstractions)
1. `Layout` - 102 edges
2. `Gdal` - 79 edges
3. `Config` - 70 edges
4. `Sheet` - 61 edges
5. `Plan` - 43 edges
6. `Bounds` - 33 edges
7. `ClippedSheet` - 29 edges
8. `write_pdf()` - 25 edges
9. `Overrides` - 24 edges
10. `Datum` - 23 edges

## Surprising Connections (you probably didn't know these)
- `stage_plan()` --calls--> `write_json()`  [INFERRED]
  crates/cli/src/main.rs → crates/core/src/report.rs
- `probe_fixture()` --calls--> `probe_native_res()`  [INFERRED]
  crates/clip/tests/clip.rs → crates/clip/src/lib.rs
- `input_hash()` --calls--> `hash_json()`  [INFERRED]
  crates/clip/src/lib.rs → crates/core/src/hash.rs
- `hash_changes_with_shift()` --calls--> `input_hash()`  [INFERRED]
  crates/clip/tests/clip.rs → crates/clip/src/lib.rs
- `needs_source()` --calls--> `read_json()`  [INFERRED]
  crates/clip/src/lib.rs → crates/core/src/report.rs

## Import Cycles
- 1-file cycle: `crates/clip/src/lib.rs -> crates/clip/src/lib.rs`
- 1-file cycle: `crates/mosaic/src/combine.rs -> crates/mosaic/src/combine.rs`

## Communities (43 total, 5 thin omitted)

### Community 0 - "Gdal"
Cohesion: 0.06
Nodes (53): f(), load(), render(), u(), ClippedSheet, Plan, PlannedLayer, Layout (+45 more)

### Community 1 - "fetch/src/lib.rs"
Cohesion: 0.08
Nodes (49): FetchConfig, attempt(), AttemptErr, Backlog, check_existing(), failed_outcome(), fetch_all(), fetch_all_notify() (+41 more)

### Community 2 - "seams.rs"
Cohesion: 0.15
Nodes (23): CHUNK, cleanup(), find(), finds_shared_edges(), HALF, highpass(), jog(), JOG_MAX (+15 more)

### Community 3 - "main.rs"
Cohesion: 0.06
Nodes (46): ALL_STAGES, available_sheets(), CatalogCmd, Sync, Cli, clip_note(), Cmd, Catalog (+38 more)

### Community 4 - "catalog/src/lib.rs"
Cohesion: 0.07
Nodes (30): Catalog, Download, download_bulk(), Done, NotModified, ensure_fresh(), http_client(), insert_sheet() (+22 more)

### Community 5 - "report/src/lib.rs"
Cohesion: 0.08
Nodes (28): aoi_rings(), ascii(), centre(), decade_color(), Doc, f(), hms(), Input (+20 more)

### Community 6 - "grid.rs"
Cohesion: 0.09
Nodes (41): carries_oblique_contour_through(), cleanup(), contrast(), DARK, detect(), detects_and_removes_black_line(), EDGE, expected_lines() (+33 more)

### Community 7 - "align_check.py"
Cohesion: 0.07
Nodes (21): blur(), http(), merc(), read_envi(), xcorr(), area_bytes(), du(), free_bytes() (+13 more)

### Community 8 - "distortion.rs"
Cohesion: 0.13
Nodes (25): aligned_sheet_has_no_deviation(), ALONG, COLLAR_MIN, correct(), Correction, detect(), DISTORTION_VERSION, EdgeSamples (+17 more)

### Community 9 - "clip/src/lib.rs"
Cohesion: 0.12
Nodes (33): Arrivals, band_res_from(), BandRes, clip_one(), CLIP_VERSION, ClipReport, Ctx, datum_name() (+25 more)

### Community 10 - "publish/src/lib.rs"
Cohesion: 0.11
Nodes (31): cfg(), collect_coords(), esc(), escapes_attrs(), extent_of_aoi(), extent_of_footprints(), FOOTPRINT_LAYER, footprints_maplayer_xml() (+23 more)

### Community 11 - "qa/src/lib.rs"
Cohesion: 0.24
Nodes (12): analyze_pixels(), build(), clean_neatline_at_zero(), DARK, EDGE_NAMES, edge_residue(), empty_alpha(), MAX_DEPTH (+4 more)

### Community 12 - "color.rs"
Cohesion: 0.09
Nodes (54): Anchors, apply(), chroma(), COLOR_VERSION, Correction, Curve, curve_keeps_light_tints_and_blackens_ink(), cyan() (+46 more)

### Community 13 - "Sheet"
Cohesion: 0.07
Nodes (34): EpochConfig, EpochRule, Decade, Earliest, Latest, Series, Sheet, area_km2() (+26 more)

### Community 14 - "content.rs"
Cohesion: 0.09
Nodes (30): compact(), ContentStore, decode(), DUP_THRESHOLD, encode(), Fingerprint, fingerprint(), fingerprint_of() (+22 more)

### Community 15 - "tests.rs"
Cohesion: 0.21
Nodes (24): Aoi, from_geojson_str(), load_or_fetch(), build_plan(), lattice(), aoi(), band_grid_size_filter(), bands_are_independent() (+16 more)

### Community 16 - "OpenTopoMosaic"
Cohesion: 0.06
Nodes (34): 1. Catalog, 1. Measure the raw scan, 2. Correct, in this order, 2. Plan / select, 3. Fetch, 3. Where the standard should not apply, it isn't forced, 4. Clip, 4. Implementation (+26 more)

### Community 17 - "Config"
Cohesion: 0.07
Nodes (19): woodland_target(), AoiConfig, BandConfig, CatalogConfig, ClipConfig, ColorConfig, Config, DecadePolicy (+11 more)

### Community 18 - "clip.rs"
Cohesion: 0.24
Nodes (14): needs_source(), run_clip(), cfg(), clip_resume_and_collar(), crs_mismatch_quarantined(), FIX, hash_changes_with_shift(), pixel() (+6 more)

### Community 19 - "gdal.rs"
Cohesion: 0.17
Nodes (9): bin_candidates(), detect_preflight(), gdal_proj_dirs(), grid_dir_candidates(), NADCON_GRID, parse_xy(), TOOL_STATS, which() (+1 more)

### Community 20 - "Spec: histopo-mosaic"
Cohesion: 0.15
Nodes (12): Added: colour matching (`[mosaic.color]`), Added: combine (`combine.rs`, `histopo combine --blocks <configs>`), Added: combined-VRT overviews (`combine.rs`, `OVR_VERSION` 1), Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on), Added: seam feature jog (MOSAIC_VERSION 7), Added: seams (`seams.rs`, MOSAIC_VERSION 6), Behaviour, Colour (v8) (+4 more)

### Community 21 - "check_sheet"
Cohesion: 0.26
Nodes (10): check_dir(), check_sheet(), envi_dims(), read_alpha(), s(), sanitize(), Scratch, seam_one() (+2 more)

### Community 22 - "Backlog"
Cohesion: 0.20
Nodes (9): Backlog, DEM alignment (logged 2026-11-28), Feature-based alignment at seams (logged 2026-11-28), Grid lines (logged 2026-11-28), Outputs, Process, Report (PDF), Seams (high priority) (+1 more)

### Community 23 - "histopo-cli"
Cohesion: 0.38
Nodes (10): histopo-catalog, histopo-cli, histopo-clip, histopo-core, histopo-fetch, histopo-mosaic, histopo-publish, histopo-qa (+2 more)

### Community 24 - "Website handoff: histopo Tennessee mosaic"
Cohesion: 0.22
Nodes (8): Constraints from the user, Footprint attributes (`footprints.gpkg`), Frame attributes (`frames.shp.zip`, the richer option), Known open items in the mosaic, Suggested approach for the website (not decided; the user chooses), Website handoff: histopo Tennessee mosaic, What exists, Where the data is (never in the repo)

### Community 25 - "qa.rs"
Cohesion: 0.36
Nodes (8): cfg(), clip(), crs_mismatch_flagged(), FIX, good_sheets_and_seam_pass(), plan(), sheet(), shifted_sheet_fails_collar_then_accepted()

### Community 26 - "Spec: histopo-qa"
Cohesion: 0.20
Nodes (9): analyze_pixels — collar residue (per edge), Content checks (2026-11-28), Footprint offset / valid fraction, Public API, Quarantine & thumbnails, Reading pixels, Seams, Spec: histopo-qa (+1 more)

### Community 27 - "Spec: histopo-clip"
Cohesion: 0.20
Nodes (9): Algorithm (run_clip), Colour and distortion (v2), Colour v19 (measurement tiers), Public API, Reuse hash, Spec: histopo-clip, Streaming + pruning (added), Tests (fixtures: tests/fixtures/sheet_*.tif — 60 m/px synthetic NAD27 polyconic, white (+1 more)

### Community 28 - "histopo"
Cohesion: 0.29
Nodes (6): Architecture (cargo workspace, `crates/*`), Commands, Conventions, histopo, Machine notes, Where things live

### Community 29 - "Spec: histopo-catalog"
Cohesion: 0.29
Nodes (6): Public API (`src/lib.rs`), Row mapping / edge cases, Source facts (verified 2026-11-27), Spec: histopo-catalog, SQLite schema, Tests (fixtures in tests/fixtures/)

### Community 30 - "Spec: histopo-fetch"
Cohesion: 0.33
Nodes (5): Behaviour, Pipelining (added), Public API, Spec: histopo-fetch, Tests (`tests/fetch.rs`, local server only — no internet)

### Community 31 - "Spec: histopo-publish"
Cohesion: 0.33
Nodes (5): Added: shapefiles (`shapes.rs`), Public API, QGIS project requirements, Spec: histopo-publish, Tests

### Community 32 - "report"
Cohesion: 0.40
Nodes (4): Added (2026-11-28), API, Pages (A4, builtin Helvetica, ASCII-sanitised text), report

### Community 33 - "Spec: histopo-select"
Cohesion: 0.40
Nodes (4): Public API, Rules, Spec: histopo-select, Tests

### Community 34 - "path"
Cohesion: 0.12
Nodes (5): hash_json(), stable(), ForceEdition, TEMPLATE, names()

### Community 37 - "run_qa"
Cohesion: 0.27
Nodes (9): check_seams(), LayerCov, load_sidecar(), pool(), QaReport, run_qa(), SeamQa, SheetQa (+1 more)

### Community 40 - "Datum"
Cohesion: 0.31
Nodes (5): probe_native_res(), Datum, Nad27, Nad83, Other

### Community 41 - "geom.rs"
Cohesion: 0.50
Nodes (7): cutline_geojson(), densified_ring(), ground_to_3857(), pick_zoom(), ring(), zoom_res(), zooms()

## Knowledge Gaps
- **35 isolated node(s):** `NotModified`, `Done`, `Catalog`, `Plan`, `Run` (+30 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 335 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **5 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Layout` connect `Gdal` to `path`, `main.rs`, `catalog/src/lib.rs`, `run_qa`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `qa/src/lib.rs`, `Sheet`, `content.rs`, `tests.rs`, `Config`, `clip.rs`, `check_sheet`, `qa.rs`?**
  _High betweenness centrality (0.111) - this node is a cross-community bridge._
- **What connects `NotModified`, `Done`, `Catalog` to the rest of the system?**
  _35 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `Gdal` be split into smaller, more focused modules?**
  _Cohesion score 0.05516596540439458 - nodes in this community are weakly interconnected._
- **Why does `Gdal` connect `Gdal` to `Gdal`, `seams.rs`, `main.rs`, `run_qa`, `grid.rs`, `Datum`, `clip/src/lib.rs`, `distortion.rs`, `publish/src/lib.rs`, `color.rs`, `Sheet`, `content.rs`, `qa/src/lib.rs`, `Config`, `clip.rs`, `gdal.rs`, `check_sheet`, `qa.rs`?**
  _High betweenness centrality (0.099) - this node is a cross-community bridge._
- **Should `fetch/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07645875251509054 - nodes in this community are weakly interconnected._
- **Why does `Config` connect `Config` to `Gdal`, `fetch/src/lib.rs`, `main.rs`, `catalog/src/lib.rs`, `run_qa`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `qa/src/lib.rs`, `Sheet`, `tests.rs`, `clip.rs`, `check_sheet`, `qa.rs`?**
  _High betweenness centrality (0.082) - this node is a cross-community bridge._
- **Should `seams.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.14814814814814814 - nodes in this community are weakly interconnected._
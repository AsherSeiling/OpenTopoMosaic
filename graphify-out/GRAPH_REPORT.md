# Graph Report - TΝ Μosaic  (2026-11-28)

## Corpus Check
- 65 files · ~68,602 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 11 file(s) not represented in the graph (top: .tif 4, (none) 2, .csv 2)

## Summary
- 1018 nodes · 2572 edges · 39 communities (32 shown, 7 thin omitted)
- Extraction: 94% EXTRACTED · 6% INFERRED · 0% AMBIGUOUS · INFERRED: 154 edges (avg confidence: 0.83)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `007943de`
- Run `git rev-parse HEAD` and compare to check if the graph is stale.
- Run `graphify update .` after code changes (no API cost).

## Community Hubs (Navigation)
- mosaic/src/lib.rs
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
- tests.rs
- Layout
- OpenTopoMosaic
- Config
- summary.rs
- gdal.rs
- Spec: histopo-mosaic
- result
- Backlog
- histopo-cli
- Website handoff: histopo Tennessee mosaic
- mosaic.rs
- Spec: histopo-qa
- Spec: histopo-clip
- histopo
- Spec: histopo-catalog
- Spec: histopo-fetch
- Spec: histopo-publish
- report
- Spec: histopo-select
- path
- pathbuf
- make_fixtures.sh

## God Nodes (most connected - your core abstractions)
1. `Layout` - 97 edges
2. `Gdal` - 75 edges
3. `Config` - 70 edges
4. `Sheet` - 59 edges
5. `Plan` - 43 edges
6. `Bounds` - 32 edges
7. `ClippedSheet` - 29 edges
8. `write_pdf()` - 25 edges
9. `Overrides` - 24 edges
10. `Datum` - 23 edges

## Surprising Connections (you probably didn't know these)
- `run_stages()` --calls--> `read_json()`  [INFERRED]
  crates/cli/src/main.rs → crates/core/src/report.rs
- `stage_plan()` --calls--> `read_json()`  [INFERRED]
  crates/cli/src/main.rs → crates/core/src/report.rs
- `stage_plan()` --calls--> `write_json()`  [INFERRED]
  crates/cli/src/main.rs → crates/core/src/report.rs
- `input_hash()` --calls--> `hash_json()`  [INFERRED]
  crates/clip/src/lib.rs → crates/core/src/hash.rs
- `clip_resume_and_collar()` --calls--> `needs_source()`  [INFERRED]
  crates/clip/tests/clip.rs → crates/clip/src/lib.rs

## Import Cycles
- 1-file cycle: `crates/clip/src/lib.rs -> crates/clip/src/lib.rs`

## Communities (39 total, 7 thin omitted)

### Community 0 - "mosaic/src/lib.rs"
Cohesion: 0.15
Nodes (28): ClippedSheet, write_json(), build_layer(), build_layer_with(), cog_sidecar_path(), CogSidecar, color_dir(), color_inputs() (+20 more)

### Community 1 - "fetch/src/lib.rs"
Cohesion: 0.08
Nodes (49): FetchConfig, attempt(), AttemptErr, Backlog, check_existing(), failed_outcome(), fetch_all(), fetch_all_notify() (+41 more)

### Community 2 - "seams.rs"
Cohesion: 0.15
Nodes (23): CHUNK, cleanup(), find(), finds_shared_edges(), HALF, highpass(), jog(), JOG_MAX (+15 more)

### Community 3 - "main.rs"
Cohesion: 0.07
Nodes (40): ALL_STAGES, available_sheets(), CatalogCmd, Sync, Cli, clip_note(), Cmd, Catalog (+32 more)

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
Cohesion: 0.09
Nodes (20): blur(), http(), merc(), read_envi(), xcorr(), area_bytes(), du(), free_bytes() (+12 more)

### Community 8 - "distortion.rs"
Cohesion: 0.13
Nodes (25): aligned_sheet_has_no_deviation(), ALONG, COLLAR_MIN, correct(), Correction, detect(), DISTORTION_VERSION, EdgeSamples (+17 more)

### Community 9 - "clip/src/lib.rs"
Cohesion: 0.06
Nodes (61): Arrivals, band_res_from(), BandRes, clip_one(), CLIP_VERSION, ClipReport, Ctx, datum_name() (+53 more)

### Community 10 - "publish/src/lib.rs"
Cohesion: 0.11
Nodes (31): cfg(), collect_coords(), esc(), escapes_attrs(), extent_of_aoi(), extent_of_footprints(), FOOTPRINT_LAYER, footprints_maplayer_xml() (+23 more)

### Community 11 - "qa/src/lib.rs"
Cohesion: 0.06
Nodes (49): needs_source(), sample_window(), Gdal, Plan, read_json(), buildvrt(), combine_layer(), CombinedLayer (+41 more)

### Community 12 - "color.rs"
Cohesion: 0.09
Nodes (54): Anchors, apply(), chroma(), COLOR_VERSION, Correction, Curve, curve_keeps_light_tints_and_blackens_ink(), cyan() (+46 more)

### Community 13 - "Sheet"
Cohesion: 0.06
Nodes (28): DecadePolicy, Partial, Strict, EpochConfig, EpochRule, Decade, Earliest, Latest (+20 more)

### Community 14 - "tests.rs"
Cohesion: 0.30
Nodes (21): from_geojson_str(), load_or_fetch(), build_plan(), aoi(), band_grid_size_filter(), bands_are_independent(), blacklist_and_force(), cell() (+13 more)

### Community 16 - "OpenTopoMosaic"
Cohesion: 0.06
Nodes (34): 1. Catalog, 1. Measure the raw scan, 2. Correct, in this order, 2. Plan / select, 3. Fetch, 3. Where the standard should not apply, it isn't forced, 4. Clip, 4. Implementation (+26 more)

### Community 17 - "Config"
Cohesion: 0.09
Nodes (14): AoiConfig, BandConfig, CatalogConfig, ClipConfig, ColorConfig, Config, default_max_pending(), default_seam_fix_px() (+6 more)

### Community 18 - "summary.rs"
Cohesion: 0.62
Nodes (4): f(), load(), render(), u()

### Community 19 - "gdal.rs"
Cohesion: 0.14
Nodes (9): bin_candidates(), detect_preflight(), gdal_proj_dirs(), grid_dir_candidates(), NADCON_GRID, parse_xy(), TOOL_STATS, which() (+1 more)

### Community 20 - "Spec: histopo-mosaic"
Cohesion: 0.17
Nodes (11): Added: colour matching (`[mosaic.color]`), Added: combine (`combine.rs`, `histopo combine --blocks <configs>`), Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on), Added: seam feature jog (MOSAIC_VERSION 7), Added: seams (`seams.rs`, MOSAIC_VERSION 6), Behaviour, Colour (v8), Pruning (added) (+3 more)

### Community 22 - "Backlog"
Cohesion: 0.20
Nodes (9): Backlog, DEM alignment (logged 2026-11-28), Feature-based alignment at seams (logged 2026-11-28), Grid lines (logged 2026-11-28), Outputs, Process, Report (PDF), Seams (high priority) (+1 more)

### Community 23 - "histopo-cli"
Cohesion: 0.38
Nodes (10): histopo-catalog, histopo-cli, histopo-clip, histopo-core, histopo-fetch, histopo-mosaic, histopo-publish, histopo-qa (+2 more)

### Community 24 - "Website handoff: histopo Tennessee mosaic"
Cohesion: 0.22
Nodes (8): Constraints from the user, Footprint attributes (`footprints.gpkg`), Frame attributes (`frames.shp.zip`, the richer option), Known open items in the mosaic, Suggested approach for the website (not decided; the user chooses), Website handoff: histopo Tennessee mosaic, What exists, Where the data is (never in the repo)

### Community 25 - "mosaic.rs"
Cohesion: 0.16
Nodes (20): PlannedLayer, build_layer_makes_cog(), cfg(), FIX, mixed_zoom_errors(), pl(), plan(), plan_empty() (+12 more)

### Community 26 - "Spec: histopo-qa"
Cohesion: 0.22
Nodes (8): analyze_pixels — collar residue (per edge), Footprint offset / valid fraction, Public API, Quarantine & thumbnails, Reading pixels, Seams, Spec: histopo-qa, Tests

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

## Knowledge Gaps
- **31 isolated node(s):** `NotModified`, `Done`, `Catalog`, `Plan`, `Run` (+26 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 316 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **7 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Layout` connect `Layout` to `mosaic/src/lib.rs`, `main.rs`, `catalog/src/lib.rs`, `pathbuf`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `qa/src/lib.rs`, `Sheet`, `tests.rs`, `summary.rs`, `gdal.rs`, `result`, `mosaic.rs`?**
  _High betweenness centrality (0.112) - this node is a cross-community bridge._
- **What connects `NotModified`, `Done`, `Catalog` to the rest of the system?**
  _31 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `fetch/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07645875251509054 - nodes in this community are weakly interconnected._
- **Why does `Config` connect `Config` to `mosaic/src/lib.rs`, `fetch/src/lib.rs`, `main.rs`, `catalog/src/lib.rs`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `qa/src/lib.rs`, `Sheet`, `tests.rs`, `summary.rs`, `gdal.rs`, `mosaic.rs`?**
  _High betweenness centrality (0.103) - this node is a cross-community bridge._
- **Should `seams.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.14814814814814814 - nodes in this community are weakly interconnected._
- **Why does `Gdal` connect `qa/src/lib.rs` to `mosaic/src/lib.rs`, `seams.rs`, `main.rs`, `grid.rs`, `distortion.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `color.rs`, `Sheet`, `gdal.rs`, `mosaic.rs`?**
  _High betweenness centrality (0.074) - this node is a cross-community bridge._
- **Should `main.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07337662337662337 - nodes in this community are weakly interconnected._
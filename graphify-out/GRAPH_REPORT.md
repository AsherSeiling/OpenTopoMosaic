# Graph Report - TΝ Μosaic  (2026-11-28)

## Corpus Check
- 63 files · ~62,389 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 10 file(s) not represented in the graph (top: .tif 4, .csv 2, (none) 1)

## Summary
- 965 nodes · 2500 edges · 31 communities (28 shown, 3 thin omitted)
- Extraction: 94% EXTRACTED · 6% INFERRED · 0% AMBIGUOUS · INFERRED: 153 edges (avg confidence: 0.83)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `f141441b`
- Run `git rev-parse HEAD` and compare to check if the graph is stale.
- Run `graphify update .` after code changes (no API cost).

## Community Hubs (Navigation)
- Layout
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
- select/src/lib.rs
- Gdal
- Config
- Spec: histopo-mosaic
- Backlog
- histopo-cli
- tests/report.rs
- Spec: histopo-qa
- Spec: histopo-clip
- histopo
- Spec: histopo-catalog
- Spec: histopo-fetch
- Spec: histopo-publish
- report
- Spec: histopo-select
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
- `needs_source()` --calls--> `read_json()`  [INFERRED]
  crates/clip/src/lib.rs → crates/core/src/report.rs

## Import Cycles
- 1-file cycle: `crates/clip/src/lib.rs -> crates/clip/src/lib.rs`

## Communities (31 total, 3 thin omitted)

### Community 0 - "Layout"
Cohesion: 0.06
Nodes (45): ClippedSheet, Plan, PlannedLayer, Layout, write_json(), buildvrt(), combine_layer(), CombinedLayer (+37 more)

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
Cohesion: 0.06
Nodes (30): Catalog, Download, download_bulk(), Done, NotModified, ensure_fresh(), http_client(), insert_sheet() (+22 more)

### Community 5 - "report/src/lib.rs"
Cohesion: 0.10
Nodes (23): aoi_rings(), ascii(), centre(), decade_color(), Doc, f(), hms(), Input (+15 more)

### Community 6 - "grid.rs"
Cohesion: 0.09
Nodes (41): carries_oblique_contour_through(), cleanup(), contrast(), DARK, detect(), detects_and_removes_black_line(), EDGE, expected_lines() (+33 more)

### Community 7 - "align_check.py"
Cohesion: 0.09
Nodes (20): blur(), http(), merc(), read_envi(), xcorr(), area_bytes(), du(), free_bytes() (+12 more)

### Community 8 - "distortion.rs"
Cohesion: 0.06
Nodes (32): aligned_sheet_has_no_deviation(), ALONG, COLLAR_MIN, correct(), Correction, detect(), DISTORTION_VERSION, EdgeSamples (+24 more)

### Community 9 - "clip/src/lib.rs"
Cohesion: 0.05
Nodes (70): Arrivals, band_res_from(), BandRes, clip_one(), CLIP_VERSION, ClipReport, Ctx, datum_name() (+62 more)

### Community 10 - "publish/src/lib.rs"
Cohesion: 0.11
Nodes (31): cfg(), collect_coords(), esc(), escapes_attrs(), extent_of_aoi(), extent_of_footprints(), FOOTPRINT_LAYER, footprints_maplayer_xml() (+23 more)

### Community 11 - "qa/src/lib.rs"
Cohesion: 0.11
Nodes (32): read_json(), analyze_pixels(), build(), check_dir(), check_seams(), check_sheet(), clean_neatline_at_zero(), DARK (+24 more)

### Community 12 - "color.rs"
Cohesion: 0.10
Nodes (46): Anchors, apply(), chroma(), COLOR_VERSION, Correction, Curve, curve_keeps_light_tints_and_blackens_ink(), cyan() (+38 more)

### Community 13 - "select/src/lib.rs"
Cohesion: 0.10
Nodes (38): Aoi, from_geojson_str(), load_or_fetch(), build_plan(), build_plan_with(), Cand, CoverageReport, earliest_cmp() (+30 more)

### Community 15 - "Gdal"
Cohesion: 0.07
Nodes (21): bin_candidates(), detect_preflight(), Gdal, gdal_proj_dirs(), grid_dir_candidates(), NADCON_GRID, parse_xy(), TOOL_STATS (+13 more)

### Community 17 - "Config"
Cohesion: 0.07
Nodes (27): f(), load(), render(), u(), woodland_target(), AoiConfig, BandConfig, CatalogConfig (+19 more)

### Community 20 - "Spec: histopo-mosaic"
Cohesion: 0.17
Nodes (11): Added: colour matching (`[mosaic.color]`), Added: combine (`combine.rs`, `histopo combine --blocks <configs>`), Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on), Added: seam feature jog (MOSAIC_VERSION 7), Added: seams (`seams.rs`, MOSAIC_VERSION 6), Behaviour, Colour (v8), Pruning (added) (+3 more)

### Community 22 - "Backlog"
Cohesion: 0.20
Nodes (9): Backlog, DEM alignment (logged 2026-11-28), Feature-based alignment at seams (logged 2026-11-28), Grid lines (logged 2026-11-28), Outputs, Process, Report (PDF), Seams (high priority) (+1 more)

### Community 23 - "histopo-cli"
Cohesion: 0.38
Nodes (10): histopo-catalog, histopo-cli, histopo-clip, histopo-core, histopo-fetch, histopo-mosaic, histopo-publish, histopo-qa (+2 more)

### Community 25 - "tests/report.rs"
Cohesion: 0.39
Nodes (5): available(), plan(), sheet(), writes_pdf_and_history_copy(), year_statistics()

### Community 26 - "Spec: histopo-qa"
Cohesion: 0.22
Nodes (8): analyze_pixels — collar residue (per edge), Footprint offset / valid fraction, Public API, Quarantine & thumbnails, Reading pixels, Seams, Spec: histopo-qa, Tests

### Community 27 - "Spec: histopo-clip"
Cohesion: 0.22
Nodes (8): Algorithm (run_clip), Colour and distortion (v2), Public API, Reuse hash, Spec: histopo-clip, Streaming + pruning (added), Tests (fixtures: tests/fixtures/sheet_*.tif — 60 m/px synthetic NAD27 polyconic, white, Verified facts (Putnam samples, 2026-11-27)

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
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 275 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **3 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Config` connect `Config` to `Layout`, `fetch/src/lib.rs`, `main.rs`, `catalog/src/lib.rs`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `qa/src/lib.rs`, `select/src/lib.rs`, `Gdal`?**
  _High betweenness centrality (0.117) - this node is a cross-community bridge._
- **What connects `NotModified`, `Done`, `Catalog` to the rest of the system?**
  _31 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `Layout` be split into smaller, more focused modules?**
  _Cohesion score 0.06413730803974707 - nodes in this community are weakly interconnected._
- **Why does `Layout` connect `Layout` to `main.rs`, `catalog/src/lib.rs`, `report/src/lib.rs`, `distortion.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `qa/src/lib.rs`, `select/src/lib.rs`, `Gdal`, `Config`, `tests/report.rs`?**
  _High betweenness centrality (0.107) - this node is a cross-community bridge._
- **Should `fetch/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07645875251509054 - nodes in this community are weakly interconnected._
- **Why does `Gdal` connect `Gdal` to `Layout`, `seams.rs`, `main.rs`, `grid.rs`, `distortion.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `qa/src/lib.rs`, `color.rs`, `Config`?**
  _High betweenness centrality (0.105) - this node is a cross-community bridge._
- **Should `seams.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.14814814814814814 - nodes in this community are weakly interconnected._
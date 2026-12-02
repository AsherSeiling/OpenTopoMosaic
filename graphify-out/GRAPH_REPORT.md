# Graph Report - TΝ Μosaic  (2026-12-02)

## Corpus Check
- 83 files · ~125,964 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 17 file(s) not represented in the graph (top: .toml 5, (none) 4, .tif 4)

## Summary
- 1465 nodes · 3775 edges · 65 communities (58 shown, 7 thin omitted)
- Extraction: 94% EXTRACTED · 6% INFERRED · 0% AMBIGUOUS · INFERRED: 245 edges (avg confidence: 0.84)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `f6b512e7`
- Run `git rev-parse HEAD` and compare to check if the graph is stale.
- Run `graphify update .` after code changes (no API cost).

## Community Hubs (Navigation)
- mosaic/src/lib.rs
- fetch/src/lib.rs
- seams.rs
- run_stages
- catalog/src/lib.rs
- report/src/lib.rs
- grid.rs
- align_check.py
- raster.rs
- clip/src/lib.rs
- publish/src/lib.rs
- Layout
- color.rs
- Sheet
- content.rs
- tests.rs
- OpenTopoMosaic
- Config
- mosaic.rs
- Gdal
- Spec: histopo-mosaic
- gdal.rs
- Backlog
- histopo-cli
- Website handoff: histopo Tennessee mosaic
- gui.py
- Spec: histopo-qa
- Spec: histopo-clip
- OpenTopoMosaic — In-Depth How-To-Use Guide
- Spec: histopo-catalog
- Spec: histopo-fetch
- Spec: histopo-publish
- PdfReport
- Spec: histopo-select
- Gdal
- qa.rs
- make_fixtures.sh
- deserialize
- Quarantine
- path
- summary.rs
- pathbuf
- test_gui.py
- Cmd
- geom.rs
- json
- AsyncLogBuf
- pmtiles.rs
- build.sh
- main.rs
- blocks.py
- years.py
- clean.rs
- progress.py
- web.rs
- Stage
- footprints.rs
- analyze_pixels
- write_plan_outputs
- EpochRule
- ColorConfig
- doctor.sh
- gui.sh script

## God Nodes (most connected - your core abstractions)
1. `Layout` - 136 edges
2. `Gdal` - 95 edges
3. `Config` - 86 edges
4. `Sheet` - 69 edges
5. `Plan` - 53 edges
6. `Bounds` - 34 edges
7. `ClippedSheet` - 33 edges
8. `Rgb` - 28 edges
9. `Overrides` - 27 edges
10. `Datum` - 26 edges

## Surprising Connections (you probably didn't know these)
- `6. Inspecting Outputs, Fixing Edge Cases & Benchmarking` --references--> `clip()`  [INFERRED]
  docs/how-to-use.md → scripts/pdf_report.py
- `6. Troubleshooting` --references--> `clip()`  [INFERRED]
  docs/install-and-build.md → scripts/pdf_report.py
- `Colour v22, single-pass in-memory post-warp, direct ZSTD & YCbCr reads` --references--> `clip()`  [INFERRED]
  docs/specs/clip.md → scripts/pdf_report.py
- `Architecture (cargo workspace, `crates/*`)` --references--> `clip()`  [INFERRED]
  CLAUDE.md → scripts/pdf_report.py
- `Self-contained per-quad processing` --references--> `clip()`  [INFERRED]
  docs/specs/conus_multiyear.md → scripts/pdf_report.py

## Import Cycles
- 1-file cycle: `crates/clip/src/lib.rs -> crates/clip/src/lib.rs`
- 1-file cycle: `crates/mosaic/src/combine.rs -> crates/mosaic/src/combine.rs`

## Communities (65 total, 7 thin omitted)

### Community 0 - "mosaic/src/lib.rs"
Cohesion: 0.16
Nodes (29): ClippedSheet, Plan, write_json(), build_layer(), build_layer_with(), cog_sidecar_path(), CogSidecar, color_dir() (+21 more)

### Community 1 - "fetch/src/lib.rs"
Cohesion: 0.07
Nodes (53): FetchConfig, attempt(), AttemptErr, Backlog, check_existing(), failed_outcome(), fetch_all(), fetch_all_notify() (+45 more)

### Community 2 - "seams.rs"
Cohesion: 0.11
Nodes (37): analyze_and_repair(), CHUNK, cleanup(), FEATHER_W, find(), finds_shared_edges(), HALF, highpass() (+29 more)

### Community 3 - "run_stages"
Cohesion: 0.32
Nodes (14): available_sheets(), clip_note(), combine(), Ctx, duplicate_check(), real_main(), report_json(), run_stage() (+6 more)

### Community 4 - "catalog/src/lib.rs"
Cohesion: 0.07
Nodes (30): Catalog, Download, download_bulk(), Done, NotModified, ensure_fresh(), http_client(), insert_sheet() (+22 more)

### Community 5 - "report/src/lib.rs"
Cohesion: 0.09
Nodes (42): aoi_rings(), ascii(), centre(), decade_color(), Doc, f(), hms(), Input (+34 more)

### Community 6 - "grid.rs"
Cohesion: 0.08
Nodes (52): carries_oblique_contour_through(), cleanup(), contrast(), DARK, detect(), detects_and_removes_black_line(), detects_and_removes_red_plss_line_and_keeps_contours(), EDGE (+44 more)

### Community 7 - "align_check.py"
Cohesion: 0.23
Nodes (6): blur(), http(), merc(), _process_sheet(), read_envi(), xcorr()

### Community 8 - "raster.rs"
Cohesion: 0.06
Nodes (55): aligned_sheet_has_no_deviation(), ALONG, COLLAR_MIN, correct(), Correction, detect(), DISTORTION_VERSION, edge_boxes() (+47 more)

### Community 9 - "clip/src/lib.rs"
Cohesion: 0.06
Nodes (54): Arrivals, band_res_from(), BandRes, clip_one(), CLIP_VERSION, ClipReport, Ctx, datum_name() (+46 more)

### Community 10 - "publish/src/lib.rs"
Cohesion: 0.14
Nodes (26): cfg(), collect_coords(), esc(), escapes_attrs(), extent_of_aoi(), extent_of_footprints(), FOOTPRINT_LAYER, footprints_maplayer_xml() (+18 more)

### Community 12 - "color.rs"
Cohesion: 0.07
Nodes (65): Anchors, apply(), build_scan_sample(), chroma(), COLOR_VERSION, Correction, Curve, curve_keeps_light_tints_and_blackens_ink() (+57 more)

### Community 13 - "Sheet"
Cohesion: 0.08
Nodes (34): Sheet, area_km2(), chrono_now(), civil(), edition_stats(), EditionStats, ring(), shapefile_dir() (+26 more)

### Community 14 - "content.rs"
Cohesion: 0.08
Nodes (34): compact(), ContentStore, decode(), DUP_THRESHOLD, edit_distance(), encode(), Fingerprint, fingerprint() (+26 more)

### Community 15 - "tests.rs"
Cohesion: 0.24
Nodes (25): from_geojson_str(), load_or_fetch(), build_plan(), aoi(), band_grid_size_filter(), bands_are_independent(), blacklist_and_force(), cell() (+17 more)

### Community 16 - "OpenTopoMosaic"
Cohesion: 0.04
Nodes (52): Architecture (cargo workspace, `crates/*`), Commands, Conventions, histopo, Machine notes, Where things live, 2. Canonical Per-Scan Quad Store, Self-contained per-quad processing (+44 more)

### Community 17 - "Config"
Cohesion: 0.08
Nodes (20): input_hash(), needs_source(), sidecar_reusable(), AoiConfig, BandConfig, CatalogConfig, ClipConfig, Config (+12 more)

### Community 18 - "mosaic.rs"
Cohesion: 0.27
Nodes (14): PlannedLayer, build_layer_makes_cog(), cfg(), clip_fixture(), combine_uses_virtual_overviews_without_vrt_ovr(), FIX, mixed_zoom_errors(), pl() (+6 more)

### Community 19 - "Gdal"
Cohesion: 0.16
Nodes (22): check_dir(), check_seams(), check_seams_cached(), check_sheet(), check_sheet_with(), EDGE_NAMES, envi_dims(), LayerCov (+14 more)

### Community 20 - "Spec: histopo-mosaic"
Cohesion: 0.13
Nodes (14): Added: colour matching (`[mosaic.color]`), Added: combine (`combine.rs`, `histopo combine --blocks <configs>`), Added: combined-VRT overviews (`combine.rs`, `OVR_VERSION` 2), Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on), Added: native seam patches, 24-px surface feathering & grid-in-clip reuse (`MOSAIC_VERSION` 12), Added: seam bridging, slant-aware blend, paper feathering & batched transforms (`MOSAIC_VERSION` 9), Added: seam feature jog (MOSAIC_VERSION 7), Added: seams (`seams.rs`, MOSAIC_VERSION 6) (+6 more)

### Community 21 - "gdal.rs"
Cohesion: 0.13
Nodes (9): bin_candidates(), detect_preflight(), gdal_proj_dirs(), grid_dir_candidates(), NADCON_GRID, parse_xy(), TOOL_STATS, which() (+1 more)

### Community 22 - "Backlog"
Cohesion: 0.20
Nodes (9): Backlog, DEM alignment (logged 2026-11-28), Feature-based alignment at seams (logged 2026-11-28), Grid lines (logged 2026-11-28), Outputs, Process, Report (PDF), Seams (high priority) (+1 more)

### Community 23 - "histopo-cli"
Cohesion: 0.38
Nodes (10): histopo-catalog, histopo-cli, histopo-clip, histopo-core, histopo-fetch, histopo-mosaic, histopo-publish, histopo-qa (+2 more)

### Community 24 - "Website handoff: histopo Tennessee mosaic"
Cohesion: 0.22
Nodes (8): Constraints from the user, Footprint attributes (`footprints.gpkg`), Frame attributes (`frames.shp.zip`, the richer option), Known open items in the mosaic, Suggested approach for the website (not decided; the user chooses), Website handoff: histopo Tennessee mosaic, What exists, Where the data is (never in the repo)

### Community 25 - "gui.py"
Cohesion: 0.09
Nodes (23): build_aoi_geojson(), build_editions_dataset(), build_toml(), _cell_key(), _disk_stats(), edition_epoch_name(), _edition_layer_meta(), _format_duration() (+15 more)

### Community 26 - "Spec: histopo-qa"
Cohesion: 0.18
Nodes (10): analyze_pixels — collar residue (per edge), Content checks (2026-11-28), Footprint offset / valid fraction, Precomputed `qa_stats`, pure-Rust padded reads, & batched rings (added), Public API, Quarantine & thumbnails, Reading pixels, Seams (+2 more)

### Community 27 - "Spec: histopo-clip"
Cohesion: 0.18
Nodes (10): Algorithm (run_clip), Colour and distortion (v2), Colour v19 (measurement tiers), Colour v22, single-pass in-memory post-warp, direct ZSTD & YCbCr reads, Public API, Reuse hash, Spec: histopo-clip, Streaming + pruning (added) (+2 more)

### Community 28 - "OpenTopoMosaic — In-Depth How-To-Use Guide"
Cohesion: 0.07
Nodes (28): 1. Prerequisites & Setup, 2. Launching the Localhost Planner GUI, 3. Selecting Your Area of Interest (AOI), 4. Narrowing Editions & Inspecting Single Quads, 5. Choosing an Output Directory, Estimating Time & Running Builds, 6. Inspecting Outputs, Fixing Edge Cases & Benchmarking, Edition Rules, Filters & Per-Quad Overrides (+20 more)

### Community 29 - "Spec: histopo-catalog"
Cohesion: 0.29
Nodes (6): Public API (`src/lib.rs`), Row mapping / edge cases, Source facts (verified 2026-11-27), Spec: histopo-catalog, SQLite schema, Tests (fixtures in tests/fixtures/)

### Community 30 - "Spec: histopo-fetch"
Cohesion: 0.33
Nodes (5): Behaviour, Pipelining (added), Public API, Spec: histopo-fetch, Tests (`tests/fetch.rs`, local server only — no internet)

### Community 31 - "Spec: histopo-publish"
Cohesion: 0.29
Nodes (6): Added: shapefiles (`shapes.rs`), Added: web explorer & spatial index (`web.rs`, `histopo export --format web`), Public API, QGIS project requirements, Spec: histopo-publish, Tests

### Community 32 - "PdfReport"
Cohesion: 0.18
Nodes (6): build_editions_dataset_pdf_bytes(), _ascii(), _pdf_str(), PdfReport, draw_hdr(), main()

### Community 33 - "Spec: histopo-select"
Cohesion: 0.40
Nodes (4): Public API, Rules, Spec: histopo-select, Tests

### Community 34 - "Gdal"
Cohesion: 0.17
Nodes (11): Gdal, build_overviews(), buildvrt(), combine_layer(), combine_layer_with(), CombinedLayer, ensure_vrt_overview_list(), levels_stop_at_256() (+3 more)

### Community 35 - "qa.rs"
Cohesion: 0.32
Nodes (8): cfg(), clip(), crs_mismatch_flagged(), FIX, good_sheets_and_seam_pass(), plan(), sheet(), shifted_sheet_fails_collar_then_accepted()

### Community 37 - "deserialize"
Cohesion: 0.32
Nodes (5): analyze_rgba_bsq(), QA_DARK, qa_edge_residue(), QA_MAX_DEPTH, QaPixelStats

### Community 40 - "Quarantine"
Cohesion: 0.19
Nodes (5): JSON_TMP_SEQ, Quarantine, QuarantineEntry, read_json(), roundtrip()

### Community 41 - "path"
Cohesion: 0.18
Nodes (3): hash_json(), stable(), TEMPLATE

### Community 42 - "summary.rs"
Cohesion: 0.80
Nodes (4): f(), load(), render(), u()

### Community 44 - "test_gui.py"
Cohesion: 0.09
Nodes (7): create_server(), main(), _parse_stage_progress(), ReusableThreadingServer, RunnerState, GuiTests, make_catalog()

### Community 45 - "Cmd"
Cohesion: 0.10
Nodes (20): CatalogCmd, Sync, Cli, Cmd, Catalog, Clean, Combine, Export (+12 more)

### Community 46 - "geom.rs"
Cohesion: 0.50
Nodes (7): cutline_geojson(), densified_ring(), ground_to_3857(), pick_zoom(), ring(), zoom_res(), zooms()

### Community 47 - "json"
Cohesion: 0.20
Nodes (7): load_json(), main(), summarize_qa(), summarize_run(), summarize_seams(), build_overrides_toml(), picks()

### Community 48 - "AsyncLogBuf"
Cohesion: 0.14
Nodes (7): AsyncLogBuf, AsyncLogSink, LogMsg, Bytes, Flush, main(), spawn_async_log_writer()

### Community 49 - "pmtiles.rs"
Cohesion: 0.22
Nodes (12): DirEntry, encode_directory(), export_raster(), ExportSummary, hilbert_tile_id_matches_pmtiles_v3(), mbtiles_converts_to_valid_pmtiles_header_and_dedupes(), mbtiles_to_pmtiles(), put_varint() (+4 more)

### Community 51 - "main.rs"
Cohesion: 0.14
Nodes (9): DupPair, DupReport, fetch_jobs(), fetch_note(), log_path(), LOG_PATH, PlanSummary, RunReport (+1 more)

### Community 52 - "blocks.py"
Cohesion: 0.25
Nodes (12): area_bytes(), du(), free_bytes(), inside(), _load_sizes(), log(), make_config(), overlaps() (+4 more)

### Community 53 - "years.py"
Cohesion: 0.24
Nodes (9): cells_for_geojson(), in_poly(), in_ring(), md_table(), rect_hits_poly(), rings(), run_region(), seg_cross() (+1 more)

### Community 54 - "clean.rs"
Cohesion: 0.28
Nodes (9): CleanItem, CleanReport, collect_legacy_download_dirs(), count_prunable_clipped(), dedupe_download_dir(), dir_or_file_size(), move_file(), run() (+1 more)

### Community 55 - "progress.py"
Cohesion: 0.28
Nodes (6): alive(), bar(), block_detail(), draw(), fmt(), parse()

### Community 56 - "web.rs"
Cohesion: 0.36
Nodes (7): export_web(), export_web_from_layout(), exports_web_bundle_geojson_fgb_and_html(), rel_asset_path(), VIEWER_HTML, WebExportReport, WebLayerInfo

### Community 57 - "Stage"
Cohesion: 0.22
Nodes (8): ALL_STAGES, Stage, Clip, Fetch, Mosaic, Plan, Publish, Qa

### Community 58 - "footprints.rs"
Cohesion: 0.39
Nodes (5): footprints_gpkg(), plan(), qgis_loads_project(), run_publish_end_to_end(), sheet()

### Community 59 - "analyze_pixels"
Cohesion: 0.36
Nodes (7): analyze_pixels(), build(), clean_neatline_at_zero(), empty_alpha(), solid_white_without_neatline(), white_interior_with_neatline(), white_strip_before_dark_line()

### Community 60 - "write_plan_outputs"
Cohesion: 0.33
Nodes (4): has_backup_candidate(), plan_blocks(), union_bounds(), write_plan_outputs()

### Community 61 - "EpochRule"
Cohesion: 0.29
Nodes (7): EpochRule, Decade, Earliest, Edition, Latest, Nearest, Series

### Community 62 - "ColorConfig"
Cohesion: 0.40
Nodes (3): ColorConfig, default_seam_fix_px(), MosaicConfig

### Community 63 - "doctor.sh"
Cohesion: 0.70
Nodes (4): fail(), ok(), doctor.sh script, warn()

## Knowledge Gaps
- **46 isolated node(s):** `NotModified`, `Done`, `Catalog`, `Plan`, `PlanBlocks` (+41 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 415 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **7 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `clip()` connect `OpenTopoMosaic` to `PdfReport`, `Spec: histopo-clip`, `OpenTopoMosaic — In-Depth How-To-Use Guide`?**
  _High betweenness centrality (0.127) - this node is a cross-community bridge._
- **What connects `NotModified`, `Done`, `Catalog` to the rest of the system?**
  _46 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `fetch/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07367641614216956 - nodes in this community are weakly interconnected._
- **Why does `Layout` connect `Layout` to `mosaic/src/lib.rs`, `run_stages`, `catalog/src/lib.rs`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `Sheet`, `content.rs`, `tests.rs`, `Config`, `mosaic.rs`, `Gdal`, `gdal.rs`, `Gdal`, `qa.rs`, `Quarantine`, `summary.rs`, `pathbuf`, `main.rs`, `clean.rs`, `web.rs`, `footprints.rs`, `write_plan_outputs`?**
  _High betweenness centrality (0.112) - this node is a cross-community bridge._
- **Should `seams.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.11265969802555169 - nodes in this community are weakly interconnected._
- **Why does `Gdal` connect `Gdal` to `mosaic/src/lib.rs`, `seams.rs`, `run_stages`, `grid.rs`, `raster.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `color.rs`, `Sheet`, `content.rs`, `Config`, `mosaic.rs`, `Gdal`, `gdal.rs`, `qa.rs`, `pmtiles.rs`, `main.rs`, `web.rs`, `footprints.rs`?**
  _High betweenness centrality (0.103) - this node is a cross-community bridge._
- **Should `catalog/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.06836055656382335 - nodes in this community are weakly interconnected._
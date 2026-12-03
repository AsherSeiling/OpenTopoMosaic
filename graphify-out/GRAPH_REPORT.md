# Graph Report - TΝ Μosaic  (2026-12-02)

## Corpus Check
- 97 files · ~177,443 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 17 file(s) not represented in the graph (top: .toml 5, (none) 4, .tif 4)

## Summary
- 1864 nodes · 4849 edges · 84 communities (77 shown, 7 thin omitted)
- Extraction: 94% EXTRACTED · 6% INFERRED · 0% AMBIGUOUS · INFERRED: 309 edges (avg confidence: 0.83)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `ec1df68f`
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
- tests/rustwarp.rs
- OpenTopoMosaic
- config.rs
- mosaic.rs
- Gdal
- Spec: histopo-mosaic
- src/rustwarp.rs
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
- distortion.rs
- Config
- make_fixtures.sh
- Colour correction in depth
- Quarantine
- src/cogwrite.rs
- cog.rs
- Install & Build Guide
- test_gui.py
- Cmd
- How the pipeline works, stage by stage
- json
- AsyncLogBuf
- pmtiles.rs
- build.sh
- main.rs
- blocks.py
- years.py
- clean.rs
- progress.py
- ovrwrite.rs
- Stage
- .build_parent
- Spec: CONUS Multi-Year Stackable Quad Blocks
- sys.rs
- write_cog
- web.rs
- doctor.sh
- gui.sh script
- gdal.rs
- combine_cross_seams.rs
- auto_clip
- footprints.rs
- Gdal
- jpeg_segments
- parse_ifds
- EpochRule
- .push
- qa.rs
- DecadePolicy
- combine_ovr.rs
- write_json
- AlphaClass
- clip
- RunnerState
- histopo
- report
- pack_bits

## God Nodes (most connected - your core abstractions)
1. `Layout` - 141 edges
2. `Gdal` - 127 edges
3. `Config` - 90 edges
4. `Sheet` - 73 edges
5. `Plan` - 58 edges
6. `Bounds` - 44 edges
7. `ClippedSheet` - 34 edges
8. `Datum` - 31 edges
9. `Rgb` - 28 edges
10. `Overrides` - 28 edges

## Surprising Connections (you probably didn't know these)
- `Architecture (cargo workspace, `crates/*`)` --references--> `clip()`  [INFERRED]
  CLAUDE.md → scripts/pdf_report.py
- `6. Inspecting Outputs, Fixing Edge Cases & Benchmarking` --references--> `clip()`  [INFERRED]
  docs/how-to-use.md → scripts/pdf_report.py
- `6. Troubleshooting` --references--> `clip()`  [INFERRED]
  docs/install-and-build.md → scripts/pdf_report.py
- `Colour v22, single-pass in-memory post-warp, direct ZSTD & YCbCr reads` --references--> `clip()`  [INFERRED]
  docs/specs/clip.md → scripts/pdf_report.py
- `Added (2026-11-30) — Per-tool PDF reports` --references--> `clip()`  [INFERRED]
  docs/specs/report.md → scripts/pdf_report.py

## Import Cycles
- 1-file cycle: `crates/clip/src/lib.rs -> crates/clip/src/lib.rs`
- 1-file cycle: `crates/mosaic/src/combine.rs -> crates/mosaic/src/combine.rs`

## Communities (84 total, 7 thin omitted)

### Community 0 - "mosaic/src/lib.rs"
Cohesion: 0.15
Nodes (28): process(), ClippedSheet, build_layer_with(), cog_sidecar_path(), CogSidecar, color_dir(), color_inputs(), color_report_path() (+20 more)

### Community 1 - "fetch/src/lib.rs"
Cohesion: 0.07
Nodes (53): FetchConfig, attempt(), AttemptErr, Backlog, check_existing(), failed_outcome(), fetch_all(), fetch_all_notify() (+45 more)

### Community 2 - "seams.rs"
Cohesion: 0.12
Nodes (36): analyze_and_repair(), CHUNK, cleanup(), FEATHER_W, find(), finds_shared_edges(), HALF, highpass() (+28 more)

### Community 3 - "run_stages"
Cohesion: 0.32
Nodes (14): available_sheets(), combine(), Ctx, duplicate_check(), fetch_jobs(), real_main(), report_json(), run_stage() (+6 more)

### Community 4 - "catalog/src/lib.rs"
Cohesion: 0.07
Nodes (30): Catalog, Download, download_bulk(), Done, NotModified, ensure_fresh(), http_client(), insert_sheet() (+22 more)

### Community 5 - "report/src/lib.rs"
Cohesion: 0.09
Nodes (42): aoi_rings(), ascii(), centre(), decade_color(), Doc, f(), hms(), Input (+34 more)

### Community 6 - "grid.rs"
Cohesion: 0.08
Nodes (51): carries_oblique_contour_through(), cleanup(), contrast(), DARK, detect(), detects_and_removes_black_line(), detects_and_removes_red_plss_line_and_keeps_contours(), EDGE (+43 more)

### Community 7 - "align_check.py"
Cohesion: 0.23
Nodes (6): blur(), http(), merc(), _process_sheet(), read_envi(), xcorr()

### Community 8 - "raster.rs"
Cohesion: 0.07
Nodes (41): axis_footprint(), bounds_from_dec(), check_chunky(), CLIP_TILE_ZSTD_LEVEL, decode_rgba_bsq_from_dec(), downsample_masked(), full_grid_sample_and_inplace_rgba_transform(), geotiff_bounds_matches_tags() (+33 more)

### Community 9 - "clip/src/lib.rs"
Cohesion: 0.06
Nodes (59): Arrivals, band_res_from(), BandRes, clip_one(), CLIP_VERSION, ClipReport, Ctx, datum_name() (+51 more)

### Community 10 - "publish/src/lib.rs"
Cohesion: 0.13
Nodes (26): cfg(), collect_coords(), collect_geom_coords(), esc(), escapes_attrs(), extent_of_footprints(), FOOTPRINT_LAYER, footprints_maplayer_xml() (+18 more)

### Community 12 - "color.rs"
Cohesion: 0.07
Nodes (66): Anchors, apply(), build_scan_sample(), chroma(), COLOR_VERSION, Correction, Curve, curve_keeps_light_tints_and_blackens_ink() (+58 more)

### Community 13 - "Sheet"
Cohesion: 0.07
Nodes (59): Sheet, area_km2(), chrono_now(), civil(), edition_stats(), EditionStats, ring(), shapefile_dir() (+51 more)

### Community 14 - "content.rs"
Cohesion: 0.08
Nodes (34): compact(), ContentStore, decode(), DUP_THRESHOLD, edit_distance(), encode(), Fingerprint, fingerprint() (+26 more)

### Community 15 - "tests/rustwarp.rs"
Cohesion: 0.14
Nodes (25): Canvas, Case, cfg(), compare(), DENSIFY, e2e(), edge_dist(), end_to_end_clip_parity() (+17 more)

### Community 16 - "OpenTopoMosaic"
Cohesion: 0.11
Nodes (18): Building a whole state or entire country (blocks + combine), Configuration reference, Data sources and licence, Development, Distortion correction in depth, Exit codes, logs and idempotency, Helper scripts, Known limitations (+10 more)

### Community 17 - "config.rs"
Cohesion: 0.09
Nodes (12): AoiConfig, CatalogConfig, DEFAULT_24K_FALLBACK_GRIDS, DEFAULT_24K_FALLBACK_SCALES, default_max_pending(), default_seam_fix_px(), default_writer(), expand_tilde() (+4 more)

### Community 18 - "mosaic.rs"
Cohesion: 0.25
Nodes (16): PlannedLayer, build_layer(), build_layer_makes_cog(), build_layer_rust_writer_matches_gdal_writer(), cfg(), clip_fixture(), combine_uses_virtual_overviews_without_vrt_ovr(), FIX (+8 more)

### Community 19 - "Gdal"
Cohesion: 0.13
Nodes (30): Plan, analyze_pixels(), build(), check_dir(), check_seams(), check_seams_cached(), check_sheet(), check_sheet_with() (+22 more)

### Community 20 - "Spec: histopo-mosaic"
Cohesion: 0.11
Nodes (18): Added: colour matching (`[mosaic.color]`), Added: combine (`combine.rs`, `histopo combine --blocks <configs>`), Added: combined-VRT overviews (`combine.rs`, `OVR_VERSION` 2), Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on), Added: native seam patches, 24-px surface feathering & grid-in-clip reuse (`MOSAIC_VERSION` 12), Added: seam bridging, slant-aware blend, paper feathering & batched transforms (`MOSAIC_VERSION` 9), Added: seam feature jog (MOSAIC_VERSION 7), Added: seams (`seams.rs`, MOSAIC_VERSION 6) (+10 more)

### Community 21 - "src/rustwarp.rs"
Cohesion: 0.11
Nodes (23): build_mapper(), Built, Kernel, Average, Bilinear, kernels_on_ramp(), Mapper, MAX_ERR_PX (+15 more)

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
Cohesion: 0.08
Nodes (27): Chunk Planning (`crates/core/src/content.rs`, `crates/cli/src/main.rs`, `scripts/blocks.py`, `scripts/gui.py`), build_aoi_geojson(), build_editions_dataset(), build_overrides_toml(), _cell_key(), create_server(), _disk_stats(), edition_epoch_name() (+19 more)

### Community 26 - "Spec: histopo-qa"
Cohesion: 0.18
Nodes (10): analyze_pixels — collar residue (per edge), Content checks (2026-11-28), Footprint offset / valid fraction, Precomputed `qa_stats`, pure-Rust padded reads, & batched rings (added), Public API, Quarantine & thumbnails, Reading pixels, Seams (+2 more)

### Community 27 - "Spec: histopo-clip"
Cohesion: 0.15
Nodes (12): Algorithm (run_clip), Colour and distortion (v2), Colour v19 (measurement tiers), Colour v22, single-pass in-memory post-warp, direct ZSTD & YCbCr reads, Optional Rust warp (`clip.warper = "rust"`, default `"gdal"`), Parallelism and scratch (config `[clip]`), Public API, Reuse hash (+4 more)

### Community 28 - "OpenTopoMosaic — In-Depth How-To-Use Guide"
Cohesion: 0.17
Nodes (12): 1. Prerequisites & Setup, 2. Launching the Localhost Planner GUI, 3. Selecting Your Area of Interest (AOI), 4. Narrowing Editions & Inspecting Single Quads, 5. Choosing an Output Directory, Estimating Time & Running Builds, 6. Inspecting Outputs, Fixing Edge Cases & Benchmarking, Edition Rules, Filters & Per-Quad Overrides (+4 more)

### Community 29 - "Spec: histopo-catalog"
Cohesion: 0.29
Nodes (6): Public API (`src/lib.rs`), Row mapping / edge cases, Source facts (verified 2026-11-27), Spec: histopo-catalog, SQLite schema, Tests (fixtures in tests/fixtures/)

### Community 30 - "Spec: histopo-fetch"
Cohesion: 0.33
Nodes (5): Behaviour, Pipelining (added), Public API, Spec: histopo-fetch, Tests (`tests/fetch.rs`, local server only — no internet)

### Community 31 - "Spec: histopo-publish"
Cohesion: 0.25
Nodes (7): Added: shapefiles (`shapes.rs`), Added: web explorer & spatial index (`web.rs`, `histopo export --format web`), Batched reprojection (fewer GDAL spawns), Public API, QGIS project requirements, Spec: histopo-publish, Tests

### Community 32 - "PdfReport"
Cohesion: 0.18
Nodes (6): build_editions_dataset_pdf_bytes(), _ascii(), _pdf_str(), PdfReport, draw_hdr(), main()

### Community 33 - "Spec: histopo-select"
Cohesion: 0.40
Nodes (4): Public API, Rules, Spec: histopo-select, Tests

### Community 34 - "distortion.rs"
Cohesion: 0.13
Nodes (26): aligned_sheet_has_no_deviation(), ALONG, COLLAR_MIN, correct(), Correction, detect(), DISTORTION_VERSION, edge_boxes() (+18 more)

### Community 35 - "Config"
Cohesion: 0.19
Nodes (8): f(), load(), render(), u(), BandConfig, Config, EpochConfig, parses_and_defaults()

### Community 37 - "Colour correction in depth"
Cohesion: 0.40
Nodes (5): 1. Measure the raw scan, 2. Correct, in this order, 3. Where the standard should not apply, it isn't forced, 4. Implementation, Colour correction in depth

### Community 40 - "Quarantine"
Cohesion: 0.19
Nodes (5): JSON_TMP_SEQ, Quarantine, QuarantineEntry, read_json(), roundtrip()

### Community 41 - "src/cogwrite.rs"
Cohesion: 0.18
Nodes (20): build_ifd(), digest(), e_arr(), e_ascii(), e_doubles(), e_long(), e_short(), e_uint() (+12 more)

### Community 42 - "cog.rs"
Cohesion: 0.11
Nodes (20): Cog, cog_extent(), decode_stats(), decoder_parity_report(), Entry, ifd_parser_reads_hand_built_classic_tiff(), le16(), le32() (+12 more)

### Community 43 - "Install & Build Guide"
Cohesion: 0.17
Nodes (12): 1. Install System Dependencies, 2. Clone & Build from Source, 3. Configure Storage (`~/histopo-work`), 4. Verify Environment & Sync the Catalog, 5. Launch the Planner GUI or Run via CLI, 6. Troubleshooting, Install & Build Guide, macOS (Apple Silicon / Intel — Recommended) (+4 more)

### Community 44 - "test_gui.py"
Cohesion: 0.16
Nodes (3): build_toml(), GuiTests, make_catalog()

### Community 45 - "Cmd"
Cohesion: 0.10
Nodes (20): CatalogCmd, Sync, Cli, Cmd, Catalog, Clean, Combine, Export (+12 more)

### Community 46 - "How the pipeline works, stage by stage"
Cohesion: 0.20
Nodes (10): 1. Catalog, 2. Plan / select, 3. Fetch, 4. Clip, 5. QA, 6. Mosaic, 7. Publish & Export, 8. Report (+2 more)

### Community 47 - "json"
Cohesion: 0.44
Nodes (5): load_json(), main(), summarize_qa(), summarize_run(), summarize_seams()

### Community 48 - "AsyncLogBuf"
Cohesion: 0.15
Nodes (7): AsyncLogBuf, AsyncLogSink, LogMsg, Bytes, Flush, main(), spawn_async_log_writer()

### Community 49 - "pmtiles.rs"
Cohesion: 0.17
Nodes (23): decode_jpeg_rgb(), build_directories(), direct_cog_to_pmtiles_matches_gdal_path(), DirEntry, encode_directory(), export_cog_direct(), export_raster(), export_via_gdal() (+15 more)

### Community 51 - "main.rs"
Cohesion: 0.16
Nodes (8): clip_note(), DupPair, DupReport, fetch_note(), log_path(), PlanSummary, RunReport, StageRun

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
Cohesion: 0.17
Nodes (7): picks(), alive(), bar(), block_detail(), draw(), fmt(), parse()

### Community 56 - "ovrwrite.rs"
Cohesion: 0.10
Nodes (20): Ifd, downsample(), set_next_ifd(), Builder, CHUNK, compose(), GDAL_META, level_dims() (+12 more)

### Community 57 - "Stage"
Cohesion: 0.22
Nodes (8): ALL_STAGES, Stage, Clip, Fetch, Mosaic, Plan, Publish, Qa

### Community 58 - ".build_parent"
Cohesion: 0.18
Nodes (13): classify_bits(), Alpha, Bits, CogMask, Opaque, Cog, DecodedTile, encode_jpeg() (+5 more)

### Community 59 - "Spec: CONUS Multi-Year Stackable Quad Blocks"
Cohesion: 0.32
Nodes (4): 1. Catalog Scale & Why Per-Year Mosaics Do Not Scale, 3. National Index (`quads_index.parquet`), 4. Arbitrary-Order Stacking Semantics, Spec: CONUS Multi-Year Stackable Quad Blocks

### Community 60 - "sys.rs"
Cohesion: 0.16
Nodes (12): LOG_PATH, device_of(), free_bytes(), GIB, probes_work_here(), purge_stale(), raw_scratch_dir(), scratch_decision() (+4 more)

### Community 61 - "write_cog"
Cohesion: 0.17
Nodes (10): CogWriteStats, deflate(), Enc, Geo, Sink, SpoolGuard, Strip, tiles_sidecar_path() (+2 more)

### Community 62 - "web.rs"
Cohesion: 0.18
Nodes (12): analyze_rgba_bsq(), QA_DARK, qa_edge_residue(), QA_MAX_DEPTH, QaPixelStats, export_web(), export_web_from_layout(), exports_web_bundle_geojson_fgb_and_html() (+4 more)

### Community 63 - "doctor.sh"
Cohesion: 0.70
Nodes (4): fail(), ok(), doctor.sh script, warn()

### Community 65 - "gdal.rs"
Cohesion: 0.10
Nodes (12): bin_candidates(), detect_preflight(), gdal_proj_dirs(), grid_dir_candidates(), NADCON_GRID, parse_xy(), TOOL_STATS, which() (+4 more)

### Community 66 - "combine_cross_seams.rs"
Cohesion: 0.11
Nodes (21): tool_stats(), tool_stats_delta(), cross_block_seams_direct_matches_gdal_fallback_and_spawns_nothing(), dump(), gdal_cog(), merc(), px(), res() (+13 more)

### Community 67 - "auto_clip"
Cohesion: 0.22
Nodes (9): ClipConfig, default_warper(), auto_big_and_small(), auto_clip(), auto_m3_16gb(), AutoClip, Hardware, hardware() (+1 more)

### Community 68 - "footprints.rs"
Cohesion: 0.33
Nodes (9): extent_of_aoi(), run_publish(), write_footprints(), write_footprints_with_extent(), footprints_gpkg(), plan(), qgis_loads_project(), run_publish_end_to_end() (+1 more)

### Community 69 - "Gdal"
Cohesion: 0.16
Nodes (14): Gdal, build_overviews(), buildvrt(), combine_layer(), combine_layer_with(), CombinedLayer, ensure_vrt_overview_list(), gdaladdo_overviews() (+6 more)

### Community 70 - "jpeg_segments"
Cohesion: 0.27
Nodes (6): Jpeg, jpeg_segments(), raw_jpeg(), ycc_420(), Jpeg4, luma_table()

### Community 71 - "parse_ifds"
Cohesion: 0.31
Nodes (4): Endian, parse_ifds(), read_full(), type_size()

### Community 72 - "EpochRule"
Cohesion: 0.29
Nodes (7): EpochRule, Decade, Earliest, Edition, Latest, Nearest, Series

### Community 73 - ".push"
Cohesion: 0.42
Nodes (5): gunzip(), large_archives_use_leaf_directories(), parse_dir(), PmReader, read_pm()

### Community 74 - "qa.rs"
Cohesion: 0.32
Nodes (8): cfg(), clip(), crs_mismatch_flagged(), FIX, good_sheets_and_seam_pass(), plan(), sheet(), shifted_sheet_fails_collar_then_accepted()

### Community 75 - "DecadePolicy"
Cohesion: 0.67
Nodes (3): DecadePolicy, Partial, Strict

### Community 76 - "combine_ovr.rs"
Cohesion: 0.09
Nodes (44): cutline_geojson(), densified_ring(), ground_to_3857(), pick_zoom(), ring(), transform_points(), zoom_res(), zooms() (+36 more)

### Community 78 - "write_json"
Cohesion: 0.28
Nodes (5): has_backup_candidate(), plan_blocks(), union_bounds(), write_plan_outputs(), write_json()

### Community 80 - "AlphaClass"
Cohesion: 0.50
Nodes (4): AlphaClass, Opaque, Partial, Transparent

### Community 81 - "clip"
Cohesion: 0.14
Nodes (15): 1. Chronological Change Log (`OpenTopoMosaic.git`, `main`), 2. Architecture & Behaviour Details Changed, 3. Verification Status & Open Notes, Claude Code Handoff — Recent Changes & Optimizations (2026-11-30 – 2026-12-02), Clip (`crates/clip/src/lib.rs`, `crates/core/src/raster.rs`), QA, Mosaic, Combine, Publish & Export, Web Edition Explorer (`crates/publish/src/web.rs` & Companion `OpenTopoMosaicWeb`), 2. Canonical Per-Scan Quad Store (+7 more)

### Community 84 - "histopo"
Cohesion: 0.29
Nodes (6): Architecture (cargo workspace, `crates/*`), Commands, Conventions, histopo, Machine notes, Where things live

### Community 85 - "report"
Cohesion: 0.33
Nodes (5): Added (2026-11-28), Added (2026-11-30) — Per-tool PDF reports, API, Pages (A4, builtin Helvetica, ASCII-sanitised text), report

### Community 87 - "pack_bits"
Cohesion: 0.50
Nodes (4): pack_bits(), ChildTile, downsample_is_alpha_aware(), downsample_quad()

## Knowledge Gaps
- **58 isolated node(s):** `NotModified`, `Done`, `Catalog`, `Plan`, `PlanBlocks` (+53 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 471 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **7 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Gdal` connect `Gdal` to `mosaic/src/lib.rs`, `seams.rs`, `run_stages`, `grid.rs`, `raster.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `color.rs`, `Sheet`, `content.rs`, `tests/rustwarp.rs`, `mosaic.rs`, `Gdal`, `src/rustwarp.rs`, `distortion.rs`, `Config`, `cog.rs`, `pmtiles.rs`, `main.rs`, `web.rs`, `gdal.rs`, `combine_cross_seams.rs`, `footprints.rs`, `qa.rs`, `combine_ovr.rs`?**
  _High betweenness centrality (0.154) - this node is a cross-community bridge._
- **What connects `NotModified`, `Done`, `Catalog` to the rest of the system?**
  _58 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `mosaic/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.14623655913978495 - nodes in this community are weakly interconnected._
- **Why does `Layout` connect `Layout` to `mosaic/src/lib.rs`, `run_stages`, `catalog/src/lib.rs`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `Sheet`, `content.rs`, `tests/rustwarp.rs`, `mosaic.rs`, `Gdal`, `Config`, `Quarantine`, `main.rs`, `clean.rs`, `web.rs`, `gdal.rs`, `combine_cross_seams.rs`, `footprints.rs`, `Gdal`, `qa.rs`, `write_json`?**
  _High betweenness centrality (0.080) - this node is a cross-community bridge._
- **Should `fetch/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07243243243243243 - nodes in this community are weakly interconnected._
- **Why does `clip()` connect `clip` to `PdfReport`, `Colour correction in depth`, `Install & Build Guide`, `How the pipeline works, stage by stage`, `histopo`, `report`, `Spec: histopo-clip`, `OpenTopoMosaic — In-Depth How-To-Use Guide`?**
  _High betweenness centrality (0.077) - this node is a cross-community bridge._
- **Should `seams.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.11829268292682926 - nodes in this community are weakly interconnected._
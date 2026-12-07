# Graph Report - TΝ Μosaic  (2026-12-07)

## Corpus Check
- 116 files · ~226,839 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 19 file(s) not represented in the graph (top: .toml 7, (none) 4, .tif 4)

## Summary
- 2454 nodes · 6462 edges · 112 communities (102 shown, 10 thin omitted)
- Extraction: 93% EXTRACTED · 7% INFERRED · 0% AMBIGUOUS · INFERRED: 429 edges (avg confidence: 0.83)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `d2945e9e`
- Run `git rev-parse HEAD` and compare to check if the graph is stale.
- Run `graphify update .` after code changes (no API cost).

## Community Hubs (Navigation)
- mosaic/src/lib.rs
- fetch/src/lib.rs
- seams.rs
- Bounds
- catalog/src/lib.rs
- report/src/lib.rs
- grid.rs
- align_check.py
- raster.rs
- clip/src/lib.rs
- publish/src/lib.rs
- Layout
- color.rs
- tests.rs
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
- .build_parent
- make_fixtures.sh
- Colour correction in depth
- Quarantine
- ProgressTracker
- cog.rs
- Install & Build Guide
- src/harmonize.rs
- Cmd
- How the pipeline works, stage by stage
- src/cogwrite.rs
- AsyncLogBuf
- pmtiles.rs
- build.sh
- Ctx
- blocks.py
- years.py
- clean.rs
- progress.py
- tests/blockharm.rs
- tests/cogwrite.rs
- combine_cross_seams.rs
- Spec: CONUS Multi-Year Stackable Quad Blocks
- sys.rs
- Sheet
- src/blockharm.rs
- doctor.sh
- gui.sh script
- gdal.rs
- combine_ovr.rs
- write_cog
- Overrides
- btreemap
- clip.rs
- main.rs
- Field
- block_packing.py
- qa.rs
- test_gui.py
- shapes.rs
- turbojpeg.rs
- selfgeoref.rs
- write_json
- tests/harmonize.rs
- 2. Architecture & Behaviour Details Changed
- Datum
- .load
- histopo
- report
- Stage
- read_pm
- check_chunky
- jpeg_segments
- EpochRule
- warp_sheet
- fill_slivers
- reproject.rs
- ProgressModelTests
- web.rs
- model.rs
- Plan
- ovrwrite.rs
- latest_cmp
- harmonize_real.rs
- serialize
- BandConfig
- aoi.rs
- fill_region_from_cells
- CogSource
- geopdf_gate
- read_alpha_window_padded
- summary.rs
- Gdal
- AlphaClass

## God Nodes (most connected - your core abstractions)
1. `Layout` - 164 edges
2. `Gdal` - 152 edges
3. `Config` - 109 edges
4. `Sheet` - 83 edges
5. `Plan` - 67 edges
6. `Datum` - 63 edges
7. `Bounds` - 56 edges
8. `ClippedSheet` - 56 edges
9. `Field` - 34 edges
10. `Overrides` - 32 edges

## Surprising Connections (you probably didn't know these)
- `Architecture (cargo workspace, `crates/*`)` --references--> `grid()`  [INFERRED]
  CLAUDE.md → scripts/test_block_packing.py
- `1. Chronological Change Log (`OpenTopoMosaic.git`, `main`)` --references--> `grid()`  [INFERRED]
  docs/claude_code_handoff.md → scripts/test_block_packing.py
- `Space budget (CONUS, all 137,741 7.5′ scans)` --references--> `grid()`  [INFERRED]
  docs/specs/conus_multiyear.md → scripts/test_block_packing.py
- `Frame attributes (`frames.shp.zip`, the richer option)` --references--> `grid()`  [INFERRED]
  docs/website_handoff.md → scripts/test_block_packing.py
- `4. Clip` --references--> `grid()`  [INFERRED]
  README.md → scripts/test_block_packing.py

## Import Cycles
- 1-file cycle: `crates/clip/src/lib.rs -> crates/clip/src/lib.rs`
- 1-file cycle: `crates/mosaic/src/combine.rs -> crates/mosaic/src/combine.rs`

## Communities (112 total, 10 thin omitted)

### Community 0 - "mosaic/src/lib.rs"
Cohesion: 0.15
Nodes (34): Config, ClippedSheet, build_layer(), build_layer_with(), cog_sidecar_path(), CogSidecar, color_dir(), color_inputs() (+26 more)

### Community 1 - "fetch/src/lib.rs"
Cohesion: 0.06
Nodes (67): FetchConfig, attempt(), AttemptErr, Backlog, check_existing(), failed_outcome(), fetch_all(), fetch_all_notify() (+59 more)

### Community 2 - "seams.rs"
Cohesion: 0.08
Nodes (51): cog_extent(), build_overviews(), buildvrt(), combine_layer(), combine_layer_with(), CombinedLayer, ensure_vrt_overview_list(), gdaladdo_overviews() (+43 more)

### Community 3 - "Bounds"
Cohesion: 0.11
Nodes (18): FOOTPRINT_CRS, FOOTPRINT_EDGE_SEGMENTS, ring_cache(), RingCache, translated_footprint_shift_and_contains(), TrueFootprint, TrueFootprints, cutline_geojson() (+10 more)

### Community 4 - "catalog/src/lib.rs"
Cohesion: 0.07
Nodes (33): Catalog, Download, download_bulk(), Done, NotModified, ensure_fresh(), http_client(), insert_sheet() (+25 more)

### Community 5 - "report/src/lib.rs"
Cohesion: 0.08
Nodes (44): aoi_rings(), ascii(), centre(), decade_color(), Doc, f(), georef_of(), hms() (+36 more)

### Community 6 - "grid.rs"
Cohesion: 0.08
Nodes (52): carries_oblique_contour_through(), cleanup(), contrast(), DARK, detect(), detects_and_removes_black_line(), detects_and_removes_red_plss_line_and_keeps_contours(), EDGE (+44 more)

### Community 7 - "align_check.py"
Cohesion: 0.20
Nodes (6): blur(), http(), merc(), _process_sheet(), read_envi(), xcorr()

### Community 8 - "raster.rs"
Cohesion: 0.11
Nodes (24): axis_footprint(), CLIP_TILE_ZSTD_LEVEL, downsample_masked(), full_grid_sample_and_inplace_rgba_transform(), geotiff_bounds_matches_tags(), MaskedLevel, read_band_boxes_u8(), read_geotiff_bounds() (+16 more)

### Community 9 - "clip/src/lib.rs"
Cohesion: 0.12
Nodes (29): Arrivals, band_res_from(), BandRes, clip_one(), CLIP_VERSION, ClipReport, datum_name(), GEOPDF_MAX_DEV_PX (+21 more)

### Community 10 - "publish/src/lib.rs"
Cohesion: 0.10
Nodes (37): cfg(), collect_coords(), collect_geom_coords(), esc(), escapes_attrs(), extent_of_aoi(), extent_of_footprints(), FOOTPRINT_LAYER (+29 more)

### Community 12 - "color.rs"
Cohesion: 0.05
Nodes (90): Anchors, apply(), build_scan_sample(), CAP_SLACK, chroma(), CHROMA_GAIN, COLOR_VERSION, Correction (+82 more)

### Community 13 - "tests.rs"
Cohesion: 0.16
Nodes (46): build_plan(), aoi(), aoi_edge_strip_from_datum_shift_is_not_filled(), band_grid_size_filter(), bands_are_independent(), blacklist_and_force(), cell(), cfg() (+38 more)

### Community 14 - "content.rs"
Cohesion: 0.08
Nodes (35): compact(), ContentStore, decode(), DUP_THRESHOLD, edit_distance(), encode(), Fingerprint, fingerprint() (+27 more)

### Community 15 - "tests/rustwarp.rs"
Cohesion: 0.14
Nodes (25): Canvas, Case, cfg(), compare(), DENSIFY, e2e(), edge_dist(), end_to_end_clip_parity() (+17 more)

### Community 16 - "OpenTopoMosaic"
Cohesion: 0.10
Nodes (21): Building a whole state or entire country (blocks + combine), Configuration reference, Data sources and licence, Development, Distortion correction in depth, Exit codes, logs and idempotency, Helper scripts, Known limitations (+13 more)

### Community 17 - "config.rs"
Cohesion: 0.06
Nodes (21): AoiConfig, CatalogConfig, ColorConfig, DecadePolicy, Partial, Strict, DEFAULT_24K_FALLBACK_GRIDS, DEFAULT_24K_FALLBACK_SCALES (+13 more)

### Community 18 - "mosaic.rs"
Cohesion: 0.22
Nodes (15): PlannedLayer, build_layer_makes_cog(), build_layer_rust_writer_matches_gdal_writer(), cfg(), clip_fixture(), combine_uses_virtual_overviews_without_vrt_ovr(), FIX, mixed_zoom_errors() (+7 more)

### Community 19 - "Gdal"
Cohesion: 0.11
Nodes (34): analyze_pixels(), build(), check_dir(), check_seams(), check_seams_cached(), check_seams_with(), check_sheet(), check_sheet_with() (+26 more)

### Community 20 - "Spec: histopo-mosaic"
Cohesion: 0.10
Nodes (19): Added: colour matching (`[mosaic.color]`), Added: combine (`combine.rs`, `histopo combine --blocks <configs>`), Added: combined-VRT overviews (`combine.rs`, `OVR_VERSION` 2), Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on), Added: native seam patches, 24-px surface feathering & grid-in-clip reuse (`MOSAIC_VERSION` 12), Added: seam bridging, slant-aware blend, paper feathering & batched transforms (`MOSAIC_VERSION` 9), Added: seam feature jog (MOSAIC_VERSION 7), Added: seams (`seams.rs`, MOSAIC_VERSION 6) (+11 more)

### Community 21 - "src/rustwarp.rs"
Cohesion: 0.06
Nodes (41): build_mapper(), Built, Kernel, Average, Bilinear, kernels_on_ramp(), Mapper, MAX_ERR_PX (+33 more)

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
Nodes (28): Chunk Planning (`crates/core/src/content.rs`, `crates/cli/src/main.rs`, `scripts/blocks.py`, `scripts/gui.py`), build_aoi_geojson(), build_editions_dataset(), build_overrides_toml(), build_toml(), _cell_key(), create_server(), _disk_stats() (+20 more)

### Community 26 - "Spec: histopo-qa"
Cohesion: 0.18
Nodes (10): analyze_pixels — collar residue (per edge), Content checks (2026-11-28), Footprint offset / valid fraction, Precomputed `qa_stats`, pure-Rust padded reads, & batched rings (added), Public API, Quarantine & thumbnails, Reading pixels, Seams (+2 more)

### Community 27 - "Spec: histopo-clip"
Cohesion: 0.11
Nodes (17): Algorithm (run_clip), Colour and distortion (v2), Colour v19 (measurement tiers), Colour v22, single-pass in-memory post-warp, direct ZSTD & YCbCr reads, Colour v24 (bounded woodland / consistent water), Colour v25 (lime / yellow-green woodland plates on yellowed 1950s sheets), Datums beyond NAD27/NAD83, pinned zoom, Gap-fill regions (`CLIP_VERSION = 4`) (+9 more)

### Community 28 - "OpenTopoMosaic — In-Depth How-To-Use Guide"
Cohesion: 0.17
Nodes (12): 1. Prerequisites & Setup, 2. Launching the Localhost Planner GUI, 3. Selecting Your Area of Interest (AOI), 4. Narrowing Editions & Inspecting Single Quads, 5. Choosing an Output Directory, Estimating Time & Running Builds, 6. Inspecting Outputs, Fixing Edge Cases & Benchmarking, Edition Rules, Filters & Per-Quad Overrides (+4 more)

### Community 29 - "Spec: histopo-catalog"
Cohesion: 0.25
Nodes (7): GeoPDF link of "Unregistered" scans (`SCHEMA_VERSION = 3`), Public API (`src/lib.rs`), Row mapping / edge cases, Source facts (verified 2026-11-27), Spec: histopo-catalog, SQLite schema, Tests (fixtures in tests/fixtures/)

### Community 30 - "Spec: histopo-fetch"
Cohesion: 0.29
Nodes (6): Behaviour, GeoPDF jobs (`FetchJob.geopdf = Some(GeoPdf { gdal, dpi, bounds })`), Pipelining (added), Public API, Spec: histopo-fetch, Tests (`tests/fetch.rs`, local server only — no internet)

### Community 31 - "Spec: histopo-publish"
Cohesion: 0.25
Nodes (7): Added: shapefiles (`shapes.rs`), Added: web explorer & spatial index (`web.rs`, `histopo export --format web`), Batched reprojection (fewer GDAL spawns), Public API, QGIS project requirements, Spec: histopo-publish, Tests

### Community 32 - "PdfReport"
Cohesion: 0.14
Nodes (12): load_json(), main(), summarize_qa(), summarize_run(), summarize_seams(), build_editions_dataset_pdf_bytes(), _ascii(), _pdf_str() (+4 more)

### Community 33 - "Spec: histopo-select"
Cohesion: 0.22
Nodes (8): Fill regions (`Plan::fill_regions`, `SELECT_VERSION = 3`), GeoPDF-only ("Unregistered") scans (`SELECT_VERSION = 6`), Public API, Rules, Same-scale gap fill (`SELECT_VERSION = 3`), Spec: histopo-select, Tests, True footprints and sliver fill (`SELECT_VERSION = 5`)

### Community 34 - "distortion.rs"
Cohesion: 0.13
Nodes (26): aligned_sheet_has_no_deviation(), ALONG, COLLAR_MIN, correct(), Correction, detect(), DISTORTION_VERSION, edge_boxes() (+18 more)

### Community 35 - ".build_parent"
Cohesion: 0.14
Nodes (16): classify_bits(), pack_bits(), Alpha, Bits, CogMask, Opaque, ChildTile, Cog (+8 more)

### Community 37 - "Colour correction in depth"
Cohesion: 0.40
Nodes (5): 1. Measure the raw scan, 2. Correct, in this order, 3. Where the standard should not apply, it isn't forced, 4. Implementation, Colour correction in depth

### Community 40 - "Quarantine"
Cohesion: 0.22
Nodes (4): JSON_TMP_SEQ, Quarantine, QuarantineEntry, roundtrip()

### Community 41 - "ProgressTracker"
Cohesion: 0.10
Nodes (4): AoiProbe, _LogTail, ProgressTracker, stages_from_marker()

### Community 42 - "cog.rs"
Cohesion: 0.10
Nodes (16): Endian, Entry, ifd_parser_reads_hand_built_classic_tiff(), le16(), le32(), make_test_cog(), MASK_BYTES, parse_ifds() (+8 more)

### Community 43 - "Install & Build Guide"
Cohesion: 0.17
Nodes (12): 1. Install System Dependencies, 2. Clone & Build from Source, 3. Configure Storage (`~/histopo-work`), 4. Verify Environment & Sync the Catalog, 5. Launch the Planner GUI or Run via CLI, 6. Troubleshooting, Install & Build Guide, macOS (Apple Silicon / Intel — Recommended) (+4 more)

### Community 44 - "src/harmonize.rs"
Cohesion: 0.08
Nodes (29): Acc, accumulate(), BAND_CELLS, bil(), CELL, cholesky_solve(), cholesky_solves(), class_of() (+21 more)

### Community 45 - "Cmd"
Cohesion: 0.10
Nodes (21): CatalogCmd, Sync, Cli, Cmd, Catalog, Clean, Combine, Export (+13 more)

### Community 46 - "How the pipeline works, stage by stage"
Cohesion: 0.20
Nodes (10): 1. Catalog, 2. Plan / select, 3. Fetch, 4. Clip, 5. QA, 6. Mosaic, 7. Publish & Export, 8. Report (+2 more)

### Community 47 - "src/cogwrite.rs"
Cohesion: 0.17
Nodes (21): build_ifd(), CogWriteStats, digest(), e_arr(), e_ascii(), e_doubles(), e_long(), e_short() (+13 more)

### Community 48 - "AsyncLogBuf"
Cohesion: 0.14
Nodes (7): AsyncLogBuf, AsyncLogSink, LogMsg, Bytes, Flush, main(), spawn_async_log_writer()

### Community 49 - "pmtiles.rs"
Cohesion: 0.19
Nodes (23): build_directories(), direct_cog_to_pmtiles_matches_gdal_path(), DirEntry, encode_directory(), export_cog_direct(), export_raster(), export_via_gdal(), ExportSummary (+15 more)

### Community 51 - "Ctx"
Cohesion: 0.24
Nodes (12): available_sheets(), clip_note(), Ctx, duplicate_check(), fetch_jobs(), fetch_note(), report_json(), run_stage() (+4 more)

### Community 52 - "blocks.py"
Cohesion: 0.14
Nodes (21): block_weight(), area_bytes(), block_aoi_name(), block_is_empty(), du(), free_bytes(), inside(), _load_sizes() (+13 more)

### Community 53 - "years.py"
Cohesion: 0.24
Nodes (9): cells_for_geojson(), in_poly(), in_ring(), md_table(), rect_hits_poly(), rings(), run_region(), seg_cross() (+1 more)

### Community 54 - "clean.rs"
Cohesion: 0.28
Nodes (9): CleanItem, CleanReport, collect_legacy_download_dirs(), count_prunable_clipped(), dedupe_download_dir(), dir_or_file_size(), move_file(), run() (+1 more)

### Community 55 - "progress.py"
Cohesion: 0.14
Nodes (9): picks(), alive(), bar(), block_detail(), draw(), fmt(), parse_blocks_log(), _ts() (+1 more)

### Community 56 - "tests/blockharm.rs"
Cohesion: 0.14
Nodes (20): block_spec(), BlockSpec, own_fields(), boundary_step_shrinks_deterministically_and_is_cheap_on_rerun(), cfg(), cog_px(), cross_stats(), Fx (+12 more)

### Community 57 - "tests/cogwrite.rs"
Cohesion: 0.23
Nodes (15): WriteParams, bench_8k(), gdal(), gdal_cog(), H, incremental_rebuild_reuses_clean_tiles_and_matches_scratch(), Layer, make_layer() (+7 more)

### Community 58 - "combine_cross_seams.rs"
Cohesion: 0.13
Nodes (18): diff(), dump(), old_patch(), os(), rgb_mask_overview_writer_matches_gdal(), synth(), cross_block_seams_direct_matches_gdal_fallback_and_spawns_nothing(), dump() (+10 more)

### Community 59 - "Spec: CONUS Multi-Year Stackable Quad Blocks"
Cohesion: 0.25
Nodes (8): 1. Catalog Scale & Why Per-Year Mosaics Do Not Scale, 2. Canonical Per-Scan Quad Store, 3. National Index (`quads_index.parquet`), 4. Arbitrary-Order Stacking Semantics, Self-contained per-quad processing, Space budget (CONUS, all 137,741 7.5′ scans), Spec: CONUS Multi-Year Stackable Quad Blocks, Storage layout under `work_dir`

### Community 60 - "sys.rs"
Cohesion: 0.12
Nodes (20): LOG_PATH, ClipConfig, auto_big_and_small(), auto_clip(), auto_m3_16gb(), AutoClip, device_of(), free_bytes() (+12 more)

### Community 61 - "Sheet"
Cohesion: 0.09
Nodes (14): best_nearest_match(), edition_twins(), FILL_MARGIN_CELLS, has_valid_url(), LATTICE_STEP_DEG, MIN_INTERSECT_AREA, MIN_SLIVER_WIDTH_DEG, nearest_year_score() (+6 more)

### Community 62 - "src/blockharm.rs"
Cohesion: 0.15
Nodes (22): BLOCK_CAP_FRAC, block_field_path(), BLOCK_HARMONIZE_VERSION, BlockField, BlockOutcome, blocks_enabled(), blocks_report_path(), BlocksReport (+14 more)

### Community 63 - "doctor.sh"
Cohesion: 0.70
Nodes (4): fail(), ok(), doctor.sh script, warn()

### Community 65 - "gdal.rs"
Cohesion: 0.13
Nodes (17): bin_candidates(), datum_support_rules(), detect_preflight(), fingerprint(), gdal_proj_dirs(), grid_dir_candidates(), NADCON_GRID, parse_xy() (+9 more)

### Community 66 - "combine_ovr.rs"
Cohesion: 0.27
Nodes (17): Case, Diff, diff(), dims(), ext_of(), H, ideal_down(), keep_dir() (+9 more)

### Community 67 - "write_cog"
Cohesion: 0.17
Nodes (10): deflate(), downsample(), Enc, Hash, hex(), OldCog, Strip, TilesSidecar (+2 more)

### Community 68 - "Overrides"
Cohesion: 0.13
Nodes (8): input_hash(), input_hash_fill(), datum_filter_excludes_unsupported_unless_forced(), ForceDatum, ForceEdition, Overrides, Shift, TEMPLATE

### Community 69 - "btreemap"
Cohesion: 0.16
Nodes (6): FillShape, FINE_PER_CELL, FINE_STEP_DEG, normalize(), Runs, LayerFill

### Community 70 - "clip.rs"
Cohesion: 0.22
Nodes (21): needs_source(), run_clip(), cfg(), clip_resume_and_collar(), crs_mismatch_quarantined(), fill_region_trims_alpha_in_both_warpers(), FIX, force_datum_overrides_mismatch() (+13 more)

### Community 71 - "main.rs"
Cohesion: 0.13
Nodes (12): DupPair, DupReport, log_path(), PLAN_HASH_VERSION, PlanInput, PlanSummary, probes_read_the_verified_local_copy_only(), remote_pool() (+4 more)

### Community 72 - "Field"
Cohesion: 0.21
Nodes (15): extents_close(), Field, fields_from(), harmonize(), HSheet, measure(), measure_pair(), omega_f() (+7 more)

### Community 73 - "block_packing.py"
Cohesion: 0.07
Nodes (26): block_bbox(), block_name(), _box(), cell_weight(), dedupe_footprints(), fill_ratio(), fp_area(), fp_round() (+18 more)

### Community 74 - "qa.rs"
Cohesion: 0.33
Nodes (15): zoom_res(), cfg(), clip(), clip_region(), cross_datum_gap_covered_by_third_primary_passes(), cross_datum_seam_is_judged_against_expected_offset(), crs_mismatch_flagged(), FIX (+7 more)

### Community 75 - "test_gui.py"
Cohesion: 0.12
Nodes (5): est_cell_sizes(), _parse_stage_progress(), GuiTests, make_catalog(), SizeEstimateTests

### Community 76 - "shapes.rs"
Cohesion: 0.17
Nodes (11): names(), area_km2(), chrono_now(), civil(), edition_stats(), EditionStats, ring(), shapefile_dir() (+3 more)

### Community 77 - "turbojpeg.rs"
Cohesion: 0.31
Nodes (9): decode(), Decoded, tjDecompress2(), tjDecompressHeader3(), tjDestroy(), tjGetErrorStr2(), tjInitDecompress(), TJPF_GRAY (+1 more)

### Community 78 - "selfgeoref.rs"
Cohesion: 0.16
Nodes (17): ASPECT_TOL, DARK, finds_the_neatline_within_a_pixel_and_prefers_the_aspect_match(), ground_aspect(), locate_neatline(), MARGIN, MAX_THICK, NeatlineRect (+9 more)

### Community 79 - "write_json"
Cohesion: 0.30
Nodes (12): combine(), geopdf_unfetched(), harmonize_blocks(), has_backup_candidate(), plan_blocks(), probe_source(), real_main(), stage_plan_with() (+4 more)

### Community 80 - "tests/harmonize.rs"
Cohesion: 0.23
Nodes (13): after_stats(), cfg_h(), cog_is_harmonised_end_to_end(), corrections_are_capped(), followers_adapt_primaries_do_not(), identity_when_sheets_already_match(), paper_offset_shrinks_and_white_ink_are_protected(), px() (+5 more)

### Community 81 - "2. Architecture & Behaviour Details Changed"
Cohesion: 0.25
Nodes (7): 1. Chronological Change Log (`OpenTopoMosaic.git`, `main`), 2. Architecture & Behaviour Details Changed, 3. Verification Status & Open Notes, Claude Code Handoff — Recent Changes & Optimizations (2026-11-30 – 2026-12-02), Clip (`crates/clip/src/lib.rs`, `crates/core/src/raster.rs`), QA, Mosaic, Combine, Publish & Export, Web Edition Explorer (`crates/publish/src/web.rs` & Companion `OpenTopoMosaicWeb`)

### Community 82 - "Datum"
Cohesion: 0.11
Nodes (10): Datum, AmericanSamoa1962, Guam1963, Nad27, Nad83, OldHawaiian, Other, PuertoRico (+2 more)

### Community 83 - ".load"
Cohesion: 0.22
Nodes (8): decode_jpeg_rgb(), decode_stats(), decoder_parity_report(), make_ink_cog(), read_window_of(), splice_jpeg(), unpack_bits(), DecodedTile

### Community 84 - "histopo"
Cohesion: 0.29
Nodes (6): Architecture (cargo workspace, `crates/*`), Commands, Conventions, histopo, Machine notes, Where things live

### Community 85 - "report"
Cohesion: 0.33
Nodes (5): Added (2026-11-28), Added (2026-11-30) — Per-tool PDF reports, API, Pages (A4, builtin Helvetica, ASCII-sanitised text), report

### Community 86 - "Stage"
Cohesion: 0.25
Nodes (8): ALL_STAGES, Stage, Clip, Fetch, Mosaic, Plan, Publish, Qa

### Community 87 - "read_pm"
Cohesion: 0.50
Nodes (4): gunzip(), parse_dir(), PmReader, read_pm()

### Community 89 - "check_chunky"
Cohesion: 0.26
Nodes (11): bounds_from_dec(), check_chunky(), decode_rgba_bsq_from_dec(), JpegChunks, read_band_u8(), read_chunk_u8(), read_rgb_u8_interleaved(), read_rgba_bsq_and_bounds() (+3 more)

### Community 90 - "jpeg_segments"
Cohesion: 0.27
Nodes (6): Jpeg, jpeg_segments(), raw_jpeg(), ycc_420(), Jpeg4, luma_table()

### Community 91 - "EpochRule"
Cohesion: 0.20
Nodes (10): EpochConfig, EpochRule, Decade, Earliest, Edition, Latest, Nearest, Series (+2 more)

### Community 92 - "warp_sheet"
Cohesion: 0.26
Nodes (12): Ctx, finish_src(), is_paletted(), os(), resampling_for(), rust_warp(), warp_sheet(), WarpError (+4 more)

### Community 93 - "fill_slivers"
Cohesion: 0.36
Nodes (5): bb_overlap(), fill_slivers(), Fp, mp_bbox(), poly_width()

### Community 94 - "reproject.rs"
Cohesion: 0.28
Nodes (8): tool_stats(), all_snapshots(), close(), outputs_match_old_implementation_and_spawn_counts_drop(), plan(), sheet(), snapshot(), spawns()

### Community 96 - "web.rs"
Cohesion: 0.26
Nodes (9): has_lib(), main(), export_web(), export_web_from_layout(), exports_web_bundle_geojson_fgb_and_html(), rel_asset_path(), VIEWER_HTML, WebExportReport (+1 more)

### Community 97 - "model.rs"
Cohesion: 0.18
Nodes (8): cutline_geojson_region(), region_rings(), analyze_rgba_bsq(), FillRegion, QA_DARK, qa_edge_residue(), QA_MAX_DEPTH, QaPixelStats

### Community 98 - "Plan"
Cohesion: 0.38
Nodes (9): cfg(), empty_plan(), plan_hash_tracks_config_overrides_excludes_and_datum_filter(), plan_input_hash(), plan_is_current(), run_resume_skips_a_current_plan_and_replans_after_any_input_change(), unsupported_datums(), write_plan_input() (+1 more)

### Community 99 - "ovrwrite.rs"
Cohesion: 0.11
Nodes (20): Cog, Ifd, set_next_ifd(), Builder, CHUNK, compose(), GDAL_META, level_dims() (+12 more)

### Community 100 - "latest_cmp"
Cohesion: 0.23
Nodes (13): build_plan_fp(), build_plan_with(), CoverageReport, earliest_cmp(), Excluded, latest_cmp(), LayerCoverage, nearest_cmp() (+5 more)

### Community 101 - "harmonize_real.rs"
Cohesion: 0.36
Nodes (4): crc32(), harmonize_real_block(), render(), write_png()

### Community 104 - "aoi.rs"
Cohesion: 0.29
Nodes (6): Aoi, from_geojson_str(), load_or_fetch(), intersects_aoi(), lattice(), geojson_fixture_bbox()

### Community 105 - "fill_region_from_cells"
Cohesion: 0.38
Nodes (5): Cell, cell_of(), fill_region_from_cells(), fill_region_from_shape(), region_merge_is_compact()

### Community 106 - "CogSource"
Cohesion: 0.40
Nodes (4): CogSource, SourceKind, JpegCog, RgbaTiff

### Community 107 - "geopdf_gate"
Cohesion: 0.40
Nodes (3): geopdf_gate(), corr(), geopdf_gate_needs_a_confident_neatline_fit()

### Community 108 - "read_alpha_window_padded"
Cohesion: 0.50
Nodes (4): padded_alpha_and_bsq_with_bounds_roundtrip(), read_alpha_window_padded(), write_rgba_bsq_tiled_zstd_geotiff(), write_tiled_zstd_roundtrips_with_gdal_and_tiff()

### Community 109 - "summary.rs"
Cohesion: 0.80
Nodes (4): f(), load(), render(), u()

### Community 111 - "Gdal"
Cohesion: 0.15
Nodes (7): Gdal, regional_datums_use_their_grids(), transform(), compare(), gdal_bsq(), real_scans_match_gdal_exactly(), synthetic_jpeg_ycbcr_tiff_matches_gdal_exactly()

### Community 112 - "AlphaClass"
Cohesion: 0.50
Nodes (4): AlphaClass, Opaque, Partial, Transparent

## Knowledge Gaps
- **64 isolated node(s):** `NotModified`, `Done`, `Catalog`, `Plan`, `PlanBlocks` (+59 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 642 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **10 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Gdal` connect `Gdal` to `mosaic/src/lib.rs`, `fetch/src/lib.rs`, `seams.rs`, `Bounds`, `grid.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `color.rs`, `content.rs`, `tests/rustwarp.rs`, `mosaic.rs`, `Gdal`, `src/rustwarp.rs`, `distortion.rs`, `cog.rs`, `pmtiles.rs`, `Ctx`, `tests/blockharm.rs`, `tests/cogwrite.rs`, `combine_cross_seams.rs`, `gdal.rs`, `combine_ovr.rs`, `clip.rs`, `main.rs`, `qa.rs`, `shapes.rs`, `selfgeoref.rs`, `Datum`, `.load`, `warp_sheet`, `reproject.rs`, `web.rs`?**
  _High betweenness centrality (0.159) - this node is a cross-community bridge._
- **What connects `NotModified`, `Done`, `Catalog` to the rest of the system?**
  _64 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `fetch/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.05713058419243986 - nodes in this community are weakly interconnected._
- **Why does `Config` connect `mosaic/src/lib.rs` to `fetch/src/lib.rs`, `Bounds`, `catalog/src/lib.rs`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `Layout`, `tests.rs`, `tests/rustwarp.rs`, `config.rs`, `mosaic.rs`, `Gdal`, `Ctx`, `clean.rs`, `tests/blockharm.rs`, `sys.rs`, `Sheet`, `src/blockharm.rs`, `Overrides`, `clip.rs`, `main.rs`, `qa.rs`, `shapes.rs`, `write_json`, `EpochRule`, `warp_sheet`, `reproject.rs`, `web.rs`, `Plan`, `latest_cmp`, `BandConfig`, `aoi.rs`, `summary.rs`?**
  _High betweenness centrality (0.062) - this node is a cross-community bridge._
- **Should `seams.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.07948568088836938 - nodes in this community are weakly interconnected._
- **Why does `Layout` connect `Layout` to `mosaic/src/lib.rs`, `seams.rs`, `Bounds`, `catalog/src/lib.rs`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `content.rs`, `tests/rustwarp.rs`, `mosaic.rs`, `Gdal`, `Quarantine`, `Ctx`, `clean.rs`, `tests/blockharm.rs`, `combine_cross_seams.rs`, `src/blockharm.rs`, `clip.rs`, `main.rs`, `qa.rs`, `shapes.rs`, `write_json`, `warp_sheet`, `reproject.rs`, `web.rs`, `Plan`, `aoi.rs`, `summary.rs`?**
  _High betweenness centrality (0.056) - this node is a cross-community bridge._
- **Should `Bounds` be split into smaller, more focused modules?**
  _Cohesion score 0.10810810810810811 - nodes in this community are weakly interconnected._
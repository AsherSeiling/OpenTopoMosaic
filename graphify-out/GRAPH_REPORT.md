# Graph Report - TΝ Μosaic  (2026-12-07)

## Corpus Check
- 116 files · ~236,245 words
- Verdict: corpus is large enough that graph structure adds value.
- Unclassified: 21 file(s) not represented in the graph (top: .toml 8, (none) 4, .tif 4)

## Summary
- 2525 nodes · 6655 edges · 105 communities (96 shown, 9 thin omitted)
- Extraction: 93% EXTRACTED · 7% INFERRED · 0% AMBIGUOUS · INFERRED: 437 edges (avg confidence: 0.83)
- Token cost: 0 input · 0 output

## Graph Freshness
- Built from commit: `dd91247e`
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
- tests/blockharm.rs
- make_fixtures.sh
- Colour correction in depth
- Quarantine
- ProgressTracker
- cog.rs
- Install & Build Guide
- src/harmonize.rs
- Cmd
- How the pipeline works, stage by stage
- write_cog
- AsyncLogBuf
- pmtiles.rs
- build.sh
- Ctx
- blocks.py
- years.py
- clean.rs
- progress.py
- Gdal
- tests/cogwrite.rs
- combine_cross_seams.rs
- Spec: CONUS Multi-Year Stackable Quad Blocks
- sys.rs
- select/src/lib.rs
- src/blockharm.rs
- doctor.sh
- gui.sh script
- gdal.rs
- combine_ovr.rs
- Field
- edge.rs
- btreemap
- clip.rs
- main.rs
- FillRegion
- block_packing.py
- catalog.rs
- process_inner
- shapes.rs
- check_chunky
- selfgeoref.rs
- src/cogwrite.rs
- ovrwrite.rs
- _PreparedRing
- Datum
- Overrides
- histopo
- report
- Stage
- Gdal
- RunnerState
- jpeg_segments
- EpochRule
- rgb_mask_writer.rs
- turbojpeg.rs
- reproject.rs
- ProgressModelTests
- super
- tests/harmonize.rs
- btreemap
- pathbuf
- geopdf_gate
- fill_region_from_cells
- read_alpha_window_padded
- aoi.rs
- summary.rs

## God Nodes (most connected - your core abstractions)
1. `Layout` - 164 edges
2. `Gdal` - 153 edges
3. `Config` - 109 edges
4. `Sheet` - 89 edges
5. `Plan` - 67 edges
6. `Datum` - 64 edges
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

## Communities (105 total, 9 thin omitted)

### Community 0 - "mosaic/src/lib.rs"
Cohesion: 0.13
Nodes (34): read_sidecar(), sidecar_reusable(), ClippedSheet, build_layer_with(), cog_sidecar_path(), CogSidecar, color_dir(), color_inputs() (+26 more)

### Community 1 - "fetch/src/lib.rs"
Cohesion: 0.06
Nodes (67): FetchConfig, attempt(), AttemptErr, Backlog, check_existing(), failed_outcome(), fetch_all(), fetch_all_notify() (+59 more)

### Community 2 - "seams.rs"
Cohesion: 0.15
Nodes (25): analyze_and_repair(), CHUNK, FEATHER_W, HALF, highpass(), jog(), JOG_MAX, JOG_SEG (+17 more)

### Community 3 - "Bounds"
Cohesion: 0.13
Nodes (13): FOOTPRINT_CRS, FOOTPRINT_EDGE_SEGMENTS, ring_cache(), RingCache, translated_footprint_shift_and_contains(), TrueFootprint, TrueFootprints, densified_ring() (+5 more)

### Community 4 - "catalog/src/lib.rs"
Cohesion: 0.10
Nodes (23): Catalog, Download, download_bulk(), Done, NotModified, ensure_fresh(), http_client(), insert_sheet() (+15 more)

### Community 5 - "report/src/lib.rs"
Cohesion: 0.08
Nodes (44): aoi_rings(), ascii(), centre(), decade_color(), Doc, f(), georef_of(), hms() (+36 more)

### Community 6 - "grid.rs"
Cohesion: 0.08
Nodes (52): carries_oblique_contour_through(), cleanup(), contrast(), DARK, detect(), detects_and_removes_black_line(), detects_and_removes_red_plss_line_and_keeps_contours(), EDGE (+44 more)

### Community 7 - "align_check.py"
Cohesion: 0.15
Nodes (8): blur(), http(), merc(), _process_sheet(), read_envi(), xcorr(), est_cell_sizes(), SizeEstimateTests

### Community 8 - "raster.rs"
Cohesion: 0.11
Nodes (24): axis_footprint(), CLIP_TILE_ZSTD_LEVEL, downsample_masked(), full_grid_sample_and_inplace_rgba_transform(), geotiff_bounds_matches_tags(), MaskedLevel, read_band_boxes_u8(), read_geotiff_bounds() (+16 more)

### Community 9 - "clip/src/lib.rs"
Cohesion: 0.13
Nodes (27): Arrivals, band_res_from(), BandRes, clip_one(), CLIP_VERSION, ClipReport, datum_name(), finish_src() (+19 more)

### Community 10 - "publish/src/lib.rs"
Cohesion: 0.10
Nodes (37): cfg(), collect_coords(), collect_geom_coords(), esc(), escapes_attrs(), extent_of_aoi(), extent_of_footprints(), FOOTPRINT_LAYER (+29 more)

### Community 12 - "color.rs"
Cohesion: 0.05
Nodes (91): Anchors, apply(), build_scan_sample(), CAP_SLACK, chroma(), CHROMA_GAIN, COLOR_VERSION, Correction (+83 more)

### Community 13 - "tests.rs"
Cohesion: 0.13
Nodes (55): from_geojson_str(), load_or_fetch(), build_plan(), aoi(), aoi_edge_strip_from_datum_shift_is_not_filled(), band_grid_size_filter(), bands_are_independent(), blacklist_and_force() (+47 more)

### Community 14 - "content.rs"
Cohesion: 0.08
Nodes (37): compact(), ContentStore, decode(), DUP_THRESHOLD, edit_distance(), encode(), Fingerprint, fingerprint() (+29 more)

### Community 15 - "tests/rustwarp.rs"
Cohesion: 0.14
Nodes (25): Canvas, Case, cfg(), compare(), DENSIFY, e2e(), edge_dist(), end_to_end_clip_parity() (+17 more)

### Community 16 - "OpenTopoMosaic"
Cohesion: 0.10
Nodes (21): Building a whole state or entire country (blocks + combine), Configuration reference, Data sources and licence, Development, Distortion correction in depth, Exit codes, logs and idempotency, Helper scripts, Known limitations (+13 more)

### Community 17 - "config.rs"
Cohesion: 0.06
Nodes (21): AoiConfig, BandConfig, CatalogConfig, Config, DecadePolicy, Partial, Strict, DEFAULT_24K_FALLBACK_GRIDS (+13 more)

### Community 18 - "mosaic.rs"
Cohesion: 0.22
Nodes (16): PlannedLayer, build_layer(), build_layer_makes_cog(), build_layer_rust_writer_matches_gdal_writer(), cfg(), clip_fixture(), combine_uses_virtual_overviews_without_vrt_ovr(), FIX (+8 more)

### Community 19 - "Gdal"
Cohesion: 0.11
Nodes (36): Plan, analyze_pixels(), build(), check_dir(), check_seams(), check_seams_cached(), check_seams_with(), check_sheet() (+28 more)

### Community 20 - "Spec: histopo-mosaic"
Cohesion: 0.10
Nodes (19): Added: colour matching (`[mosaic.color]`), Added: combine (`combine.rs`, `histopo combine --blocks <configs>`), Added: combined-VRT overviews (`combine.rs`, `OVR_VERSION` 2), Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on), Added: native seam patches, 24-px surface feathering & grid-in-clip reuse (`MOSAIC_VERSION` 12), Added: seam bridging, slant-aware blend, paper feathering & batched transforms (`MOSAIC_VERSION` 9), Added: seam feature jog (MOSAIC_VERSION 7), Added: seams (`seams.rs`, MOSAIC_VERSION 6) (+11 more)

### Community 21 - "src/rustwarp.rs"
Cohesion: 0.07
Nodes (47): build_mapper(), Built, Kernel, Average, Bilinear, kernels_on_ramp(), Mapper, MAX_ERR_PX (+39 more)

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
Cohesion: 0.05
Nodes (46): build_aoi_geojson(), build_editions_dataset(), build_overrides_toml(), build_toml(), _cache_region(), _catalog_db(), _CatalogIndex, _CatRow (+38 more)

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
Cohesion: 0.20
Nodes (9): Block borders: fill halo and context sheets (`SELECT_VERSION = 8`), Fill regions (`Plan::fill_regions`, `SELECT_VERSION = 3`), GeoPDF-only ("Unregistered") scans (`SELECT_VERSION = 6`), Public API, Rules, Same-scale gap fill (`SELECT_VERSION = 3`), Spec: histopo-select, Tests (+1 more)

### Community 34 - "distortion.rs"
Cohesion: 0.13
Nodes (26): aligned_sheet_has_no_deviation(), ALONG, COLLAR_MIN, correct(), Correction, detect(), DISTORTION_VERSION, edge_boxes() (+18 more)

### Community 35 - "tests/blockharm.rs"
Cohesion: 0.13
Nodes (20): block_spec(), BlockSpec, own_fields(), boundary_step_shrinks_deterministically_and_is_cheap_on_rerun(), cfg(), cog_px(), cross_stats(), Fx (+12 more)

### Community 37 - "Colour correction in depth"
Cohesion: 0.40
Nodes (5): 1. Measure the raw scan, 2. Correct, in this order, 3. Where the standard should not apply, it isn't forced, 4. Implementation, Colour correction in depth

### Community 40 - "Quarantine"
Cohesion: 0.20
Nodes (4): JSON_TMP_SEQ, Quarantine, QuarantineEntry, roundtrip()

### Community 41 - "ProgressTracker"
Cohesion: 0.10
Nodes (4): AoiProbe, _LogTail, ProgressTracker, stages_from_marker()

### Community 42 - "cog.rs"
Cohesion: 0.08
Nodes (23): Cog, decode_stats(), decoder_parity_report(), Endian, Entry, ifd_parser_reads_hand_built_classic_tiff(), le16(), le32() (+15 more)

### Community 43 - "Install & Build Guide"
Cohesion: 0.17
Nodes (12): 1. Install System Dependencies, 2. Clone & Build from Source, 3. Configure Storage (`~/histopo-work`), 4. Verify Environment & Sync the Catalog, 5. Launch the Planner GUI or Run via CLI, 6. Troubleshooting, Install & Build Guide, macOS (Apple Silicon / Intel — Recommended) (+4 more)

### Community 44 - "src/harmonize.rs"
Cohesion: 0.08
Nodes (30): Acc, accumulate(), BAND_CELLS, bil(), CELL, cholesky_solve(), cholesky_solves(), class_of() (+22 more)

### Community 45 - "Cmd"
Cohesion: 0.10
Nodes (21): CatalogCmd, Sync, Cli, Cmd, Catalog, Clean, Combine, Export (+13 more)

### Community 46 - "How the pipeline works, stage by stage"
Cohesion: 0.20
Nodes (10): 1. Catalog, 2. Plan / select, 3. Fetch, 4. Clip, 5. QA, 6. Mosaic, 7. Publish & Export, 8. Report (+2 more)

### Community 47 - "write_cog"
Cohesion: 0.16
Nodes (10): CogWriteStats, deflate(), Enc, Sink, SpoolGuard, Strip, tiles_sidecar_path(), write_cog() (+2 more)

### Community 48 - "AsyncLogBuf"
Cohesion: 0.15
Nodes (7): AsyncLogBuf, AsyncLogSink, LogMsg, Bytes, Flush, main(), spawn_async_log_writer()

### Community 49 - "pmtiles.rs"
Cohesion: 0.07
Nodes (49): AlphaClass, Opaque, Partial, Transparent, classify_bits(), decode_jpeg_rgb(), pack_bits(), Alpha (+41 more)

### Community 51 - "Ctx"
Cohesion: 0.22
Nodes (16): available_sheets(), clip_note(), combine(), Ctx, duplicate_check(), fetch_jobs(), fetch_note(), harmonize_blocks() (+8 more)

### Community 52 - "blocks.py"
Cohesion: 0.11
Nodes (23): block_weight(), pick_zooms(), pin_zoom_in_config(), area_bytes(), block_aoi_name(), block_is_empty(), du(), free_bytes() (+15 more)

### Community 53 - "years.py"
Cohesion: 0.18
Nodes (10): make_catalog(), cells_for_geojson(), in_poly(), in_ring(), md_table(), rect_hits_poly(), rings(), run_region() (+2 more)

### Community 54 - "clean.rs"
Cohesion: 0.28
Nodes (9): CleanItem, CleanReport, collect_legacy_download_dirs(), count_prunable_clipped(), dedupe_download_dir(), dir_or_file_size(), move_file(), run() (+1 more)

### Community 55 - "progress.py"
Cohesion: 0.11
Nodes (10): _list_built_aois(), picks(), alive(), bar(), block_detail(), draw(), fmt(), parse_blocks_log() (+2 more)

### Community 56 - "Gdal"
Cohesion: 0.24
Nodes (12): cog_extent(), build_overviews(), buildvrt(), combine_layer(), combine_layer_with(), CombinedLayer, ensure_vrt_overview_list(), gdaladdo_overviews() (+4 more)

### Community 57 - "tests/cogwrite.rs"
Cohesion: 0.18
Nodes (18): CogSource, SourceKind, JpegCog, RgbaTiff, bench_8k(), gdal(), gdal_cog(), H (+10 more)

### Community 58 - "combine_cross_seams.rs"
Cohesion: 0.16
Nodes (13): tool_stats_delta(), cross_block_seams_direct_matches_gdal_fallback_and_spawns_nothing(), dump(), gdal_cog(), merc(), px(), res(), run() (+5 more)

### Community 59 - "Spec: CONUS Multi-Year Stackable Quad Blocks"
Cohesion: 0.25
Nodes (8): 1. Catalog Scale & Why Per-Year Mosaics Do Not Scale, 2. Canonical Per-Scan Quad Store, 3. National Index (`quads_index.parquet`), 4. Arbitrary-Order Stacking Semantics, Self-contained per-quad processing, Space budget (CONUS, all 137,741 7.5′ scans), Spec: CONUS Multi-Year Stackable Quad Blocks, Storage layout under `work_dir`

### Community 60 - "sys.rs"
Cohesion: 0.11
Nodes (21): LOG_PATH, ClipConfig, default_warper(), auto_big_and_small(), auto_clip(), auto_m3_16gb(), AutoClip, device_of() (+13 more)

### Community 61 - "select/src/lib.rs"
Cohesion: 0.08
Nodes (41): EpochConfig, Sheet, bb_overlap(), best_nearest_match(), build_plan_fp(), build_plan_with(), Cand, Cell (+33 more)

### Community 62 - "src/blockharm.rs"
Cohesion: 0.15
Nodes (21): BLOCK_CAP_FRAC, block_field_path(), BLOCK_HARMONIZE_VERSION, BlockField, BlockOutcome, blocks_enabled(), blocks_report_path(), BlocksReport (+13 more)

### Community 63 - "doctor.sh"
Cohesion: 0.70
Nodes (4): fail(), ok(), doctor.sh script, warn()

### Community 65 - "gdal.rs"
Cohesion: 0.12
Nodes (19): has_lib(), main(), bin_candidates(), datum_support_rules(), detect_preflight(), fingerprint(), gdal_proj_dirs(), grid_dir_candidates() (+11 more)

### Community 66 - "combine_ovr.rs"
Cohesion: 0.23
Nodes (17): Case, Diff, diff(), dims(), ext_of(), H, ideal_down(), keep_dir() (+9 more)

### Community 67 - "Field"
Cohesion: 0.21
Nodes (15): extents_close(), Field, fields_from(), harmonize(), HSheet, measure(), measure_pair(), omega_f() (+7 more)

### Community 68 - "edge.rs"
Cohesion: 0.13
Nodes (18): EDGE_VERSION, EdgeScrubReport, Fix, H, K, lum(), MAX_LUM, MIN_DROP (+10 more)

### Community 69 - "btreemap"
Cohesion: 0.18
Nodes (6): FillShape, FINE_PER_CELL, FINE_STEP_DEG, normalize(), Runs, LayerFill

### Community 70 - "clip.rs"
Cohesion: 0.21
Nodes (22): input_hash(), needs_source(), run_clip(), cfg(), clip_resume_and_collar(), crs_mismatch_quarantined(), fill_region_trims_alpha_in_both_warpers(), FIX (+14 more)

### Community 71 - "main.rs"
Cohesion: 0.12
Nodes (26): cfg(), DupPair, DupReport, empty_plan(), geopdf_unfetched(), has_backup_candidate(), log_path(), plan_blocks() (+18 more)

### Community 72 - "FillRegion"
Cohesion: 0.18
Nodes (14): Ctx, is_paletted(), os(), resampling_for(), rust_warp(), warp_sheet(), WarpError, Georef (+6 more)

### Community 73 - "block_packing.py"
Cohesion: 0.08
Nodes (25): block_bbox(), block_name(), _box(), cell_weight(), dedupe_footprints(), fill_ratio(), fp_area(), fp_round() (+17 more)

### Community 74 - "catalog.rs"
Cohesion: 0.22
Nodes (10): bad_schema_names_column(), bbox_queries(), bulk_zip(), csv_ingest_and_roundtrip(), fresh(), FX, last_sync_roundtrip(), tnm_json() (+2 more)

### Community 75 - "process_inner"
Cohesion: 0.22
Nodes (17): cleanup(), filler_seams_follow_the_coincident_neatline_stretch(), find(), find_with_fillers(), finds_shared_edges(), locate(), locate_with_fillers(), process() (+9 more)

### Community 76 - "shapes.rs"
Cohesion: 0.24
Nodes (10): area_km2(), chrono_now(), civil(), edition_stats(), EditionStats, ring(), shapefile_dir(), ShapesReport (+2 more)

### Community 77 - "check_chunky"
Cohesion: 0.26
Nodes (11): bounds_from_dec(), check_chunky(), decode_rgba_bsq_from_dec(), JpegChunks, read_band_u8(), read_chunk_u8(), read_rgb_u8_interleaved(), read_rgba_bsq_and_bounds() (+3 more)

### Community 78 - "selfgeoref.rs"
Cohesion: 0.16
Nodes (17): ASPECT_TOL, DARK, finds_the_neatline_within_a_pixel_and_prefers_the_aspect_match(), ground_aspect(), locate_neatline(), MARGIN, MAX_THICK, NeatlineRect (+9 more)

### Community 79 - "src/cogwrite.rs"
Cohesion: 0.16
Nodes (22): Ifd, build_ifd(), digest(), e_arr(), e_ascii(), e_doubles(), e_long(), e_short() (+14 more)

### Community 80 - "ovrwrite.rs"
Cohesion: 0.10
Nodes (19): downsample(), set_next_ifd(), Builder, CHUNK, compose(), GDAL_META, level_dims(), locate_sources() (+11 more)

### Community 81 - "_PreparedRing"
Cohesion: 0.12
Nodes (11): 1. Chronological Change Log (`OpenTopoMosaic.git`, `main`), 2. Architecture & Behaviour Details Changed, 3. Verification Status & Open Notes, Chunk Planning (`crates/core/src/content.rs`, `crates/cli/src/main.rs`, `scripts/blocks.py`, `scripts/gui.py`), Claude Code Handoff — Recent Changes & Optimizations (2026-11-30 – 2026-12-02), Clip (`crates/clip/src/lib.rs`, `crates/core/src/raster.rs`), QA, Mosaic, Combine, Publish & Export, Web Edition Explorer (`crates/publish/src/web.rs` & Companion `OpenTopoMosaicWeb`) (+3 more)

### Community 82 - "Datum"
Cohesion: 0.11
Nodes (9): Datum, AmericanSamoa1962, Guam1963, Nad27, Nad83, OldHawaiian, Other, PuertoRico (+1 more)

### Community 83 - "Overrides"
Cohesion: 0.16
Nodes (6): datum_filter_excludes_unsupported_unless_forced(), ForceDatum, ForceEdition, Overrides, Shift, TEMPLATE

### Community 84 - "histopo"
Cohesion: 0.29
Nodes (6): Architecture (cargo workspace, `crates/*`), Commands, Conventions, histopo, Machine notes, Where things live

### Community 85 - "report"
Cohesion: 0.33
Nodes (5): Added (2026-11-28), Added (2026-11-30) — Per-tool PDF reports, API, Pages (A4, builtin Helvetica, ASCII-sanitised text), report

### Community 86 - "Stage"
Cohesion: 0.20
Nodes (10): ALL_STAGES, RunReport, Stage, Clip, Fetch, Mosaic, Plan, Publish (+2 more)

### Community 87 - "Gdal"
Cohesion: 0.22
Nodes (3): Gdal, regional_datums_use_their_grids(), transform()

### Community 90 - "jpeg_segments"
Cohesion: 0.27
Nodes (6): Jpeg, jpeg_segments(), raw_jpeg(), ycc_420(), Jpeg4, luma_table()

### Community 91 - "EpochRule"
Cohesion: 0.29
Nodes (7): EpochRule, Decade, Earliest, Edition, Latest, Nearest, Series

### Community 92 - "rgb_mask_writer.rs"
Cohesion: 0.20
Nodes (10): compare(), gdal_bsq(), real_scans_match_gdal_exactly(), synthetic_jpeg_ycbcr_tiff_matches_gdal_exactly(), diff(), dump(), old_patch(), os() (+2 more)

### Community 93 - "turbojpeg.rs"
Cohesion: 0.31
Nodes (9): decode(), Decoded, tjDecompress2(), tjDecompressHeader3(), tjDestroy(), tjGetErrorStr2(), tjInitDecompress(), TJPF_GRAY (+1 more)

### Community 94 - "reproject.rs"
Cohesion: 0.32
Nodes (8): tool_stats(), all_snapshots(), close(), outputs_match_old_implementation_and_spawn_counts_drop(), plan(), sheet(), snapshot(), spawns()

### Community 96 - "super"
Cohesion: 0.16
Nodes (10): input_hash_fill(), hash_json(), stable(), export_web(), export_web_from_layout(), exports_web_bundle_geojson_fgb_and_html(), rel_asset_path(), VIEWER_HTML (+2 more)

### Community 97 - "tests/harmonize.rs"
Cohesion: 0.25
Nodes (13): after_stats(), cfg_h(), cog_is_harmonised_end_to_end(), corrections_are_capped(), followers_adapt_primaries_do_not(), identity_when_sheets_already_match(), paper_offset_shrinks_and_white_ink_are_protected(), px() (+5 more)

### Community 98 - "btreemap"
Cohesion: 0.24
Nodes (8): analyze_rgba_bsq(), generic_nad27_labels_in_hawaii_mean_old_hawaiian(), QA_DARK, qa_edge_residue(), QA_MAX_DEPTH, QaPixelStats, relabel_replaces_only_the_base_geographic_crs(), sheet_in()

### Community 99 - "pathbuf"
Cohesion: 0.36
Nodes (4): crc32(), harmonize_real_block(), render(), write_png()

### Community 100 - "geopdf_gate"
Cohesion: 0.40
Nodes (3): geopdf_gate(), corr(), geopdf_gate_needs_a_confident_neatline_fit()

### Community 101 - "fill_region_from_cells"
Cohesion: 0.60
Nodes (3): fill_region_from_cells(), fill_region_from_shape(), region_merge_is_compact()

### Community 102 - "read_alpha_window_padded"
Cohesion: 0.50
Nodes (4): padded_alpha_and_bsq_with_bounds_roundtrip(), read_alpha_window_padded(), write_rgba_bsq_tiled_zstd_geotiff(), write_tiled_zstd_roundtrips_with_gdal_and_tiff()

### Community 104 - "aoi.rs"
Cohesion: 0.16
Nodes (4): Aoi, BLOCK_FILL_HALO_DEG, halo_of(), lattice()

### Community 109 - "summary.rs"
Cohesion: 0.80
Nodes (4): f(), load(), render(), u()

## Knowledge Gaps
- **65 isolated node(s):** `NotModified`, `Done`, `Catalog`, `Plan`, `PlanBlocks` (+60 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 662 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **9 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `Gdal` connect `Gdal` to `mosaic/src/lib.rs`, `fetch/src/lib.rs`, `seams.rs`, `Bounds`, `grid.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `color.rs`, `content.rs`, `tests/rustwarp.rs`, `mosaic.rs`, `Gdal`, `src/rustwarp.rs`, `distortion.rs`, `tests/blockharm.rs`, `cog.rs`, `pmtiles.rs`, `Ctx`, `Gdal`, `tests/cogwrite.rs`, `combine_cross_seams.rs`, `gdal.rs`, `combine_ovr.rs`, `clip.rs`, `main.rs`, `FillRegion`, `process_inner`, `shapes.rs`, `selfgeoref.rs`, `Datum`, `rgb_mask_writer.rs`, `reproject.rs`, `super`?**
  _High betweenness centrality (0.149) - this node is a cross-community bridge._
- **Are the 2 inferred relationships involving `Sheet` (e.g. with `filler_edge_stretch()` and `quad()`) actually correct?**
  _`Sheet` has 2 INFERRED edges - model-reasoned connections that need verification._
- **What connects `NotModified`, `Done`, `Catalog` to the rest of the system?**
  _65 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `mosaic/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.13333333333333333 - nodes in this community are weakly interconnected._
- **Why does `grid()` connect `block_packing.py` to `How the pipeline works, stage by stage`, `OpenTopoMosaic`, `_PreparedRing`, `histopo`, `Website handoff: histopo Tennessee mosaic`, `Spec: CONUS Multi-Year Stackable Quad Blocks`?**
  _High betweenness centrality (0.087) - this node is a cross-community bridge._
- **Should `fetch/src/lib.rs` be split into smaller, more focused modules?**
  _Cohesion score 0.05890257558790594 - nodes in this community are weakly interconnected._
- **Why does `Layout` connect `Layout` to `mosaic/src/lib.rs`, `Bounds`, `catalog/src/lib.rs`, `report/src/lib.rs`, `clip/src/lib.rs`, `publish/src/lib.rs`, `tests.rs`, `content.rs`, `tests/rustwarp.rs`, `config.rs`, `mosaic.rs`, `Gdal`, `src/rustwarp.rs`, `tests/blockharm.rs`, `Quarantine`, `Ctx`, `clean.rs`, `Gdal`, `combine_cross_seams.rs`, `src/blockharm.rs`, `clip.rs`, `main.rs`, `FillRegion`, `shapes.rs`, `reproject.rs`, `super`, `aoi.rs`, `summary.rs`?**
  _High betweenness centrality (0.079) - this node is a cross-community bridge._
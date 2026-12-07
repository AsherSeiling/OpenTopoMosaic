# histopo

Rust pipeline: USGS Historical Topographic Map Collection (HTMC) GeoTIFFs -> seamless COG
mosaics + a QGIS project. First AOI: Putnam County, TN.

Current goal: 7.5' x 7.5' quads only (band `24k`, filtered by `grid_sizes`), latest edition per
cell, viewable at any scale (COG overviews). Separate-year layers were evaluated with
`queries/years.sql` via `scripts/years.py` (Putnam, Upper Cumberland, TN, CONUS): no exact year or
decade covers any region, so only `latest` is built. The engine still supports more epochs/bands.

## Architecture (cargo workspace, `crates/*`)
| crate | role |
|---|---|
| core | shared contract: `Config` (TOML), model (`Sheet`, `Plan`, `ClippedSheet` incl. `qa_stats` & `grid`), `Layout` (paths), `Gdal` runner + PROJ preflight, pure-Rust GeoTIFF read/write (`raster.rs` via `tiff` + ZSTD; raw JPEG-in-TIFF scans and COG tiles decode through libjpeg-turbo via `turbojpeg.rs` FFI, bit-exact with GDAL; libturbojpeg is required, `core/build.rs` links it), `color`, `distortion`, `grid`, reports/quarantine, overrides, geom (zoom res, cutlines) |
| catalog | bulk HTMC CSV -> SQLite + R*Tree; schema check on every sync; TNM Access API fallback |
| select | AOI (TIGER county) + epoch/band selection -> `Plan`, coverage.json; same-scale gap fill (other grid, same `scales`; `same_scale_fill`) before coarser `fallback_scales`; gap fillers carry a `FillRegion` (clip cuts them to it); datum-true footprints (`core::footprint`, batched gdaltransform) + geometric sliver fill where mixed-datum quads (e.g. NAD83 next to Old Hawaiian/NAD27) don't tile; block AOIs (`properties.block`) let sliver fill reach 0.0075 deg past their border with the neighbour's best sheets as context; Hawaii NAD/NAD27/Unstated labels = Old Hawaiian (`SELECT_VERSION = 8`) |
| fetch | tokio+reqwest parallel resumable downloads, size-checked against Content-Length; "Unregistered" scans (no GeoTIFF) use their georeferenced GeoPDF (`product_url`, catalog schema v3), rasterised at `fetch.pdf_dpi` (600) into the same cache path (`use_unregistered`, clip forces the neatline fit and quarantines `georef` failures) |
| clip | in-process Rust warp by default (`clip.warper = "rust"`; `"gdal"` = one gdalwarp per sheet, also the per-sheet fallback): neatline cutline (map datum, densified; NAD27/NAD83 + Old Hawaiian/Puerto Rico/Guam 1963/American Samoa 1962 via NADCON5 grids) -> EPSG:3857 ZSTD+alpha at band zoom res (`[[bands]] zoom = N` pins it, no probes), followed by in-memory `33^3` 3D LUT colour calibration, 2D flat-field, `core::edge` neatline-fringe scrub (`EDGE_VERSION`, alpha untouched), optional `grid` removal, and `QaPixelStats` precomputation |
| qa | collar residue, footprint offset, CRS mismatch, seams (±500 m window, gaps bridged by fillers reported separately; filler seams checked along their coincident neatline stretch; `QA_VERSION = 5`), coverage -> qa.json, quarantine |
| mosaic | seam colour harmonisation (`mosaic.harmonize`, per-sheet 3x3 smooth offset field solved over flat background at seams, anchored to the fixed colour standard, paper/ink protected, applied in the Rust COG writer + seam patches; `harmonize_max_offset` 24; gdal writer fallback rebuilds unharmonised) + seam repair (native RGBA GeoTIFF patches, local surface feathering) + gdalbuildvrt per (epoch, band) -> COG (GoogleMapsCompatible, JPEG q85, internal mask) via the pure-Rust `cogwrite` writer by default (`mosaic.writer = "rust"`: parallel tiles, incremental tile reuse via `<cog>.tiles.json`; `"gdal"` = gdal_translate, also the automatic fallback on writer errors) |
| publish | footprints.gpkg + QGIS .qgs (groups per epoch, scale-based band visibility, OSM) |
| report | PDF statistics report (printpdf): run/stage stats, edition years used vs available, quad map by decade, sheet table |
| cli | `histopo` binary; stage orchestration, auto-replan on clip/duplicate exclusions, RUN_SUMMARY.md, report PDF after every run, exit codes |

Stages: `plan -> fetch -> clip -> qa -> mosaic -> publish`. Data flows via files in the work dir
(plan.json, clipped/<band>/<id>.json sidecars, reports/*.json) — crates don't call each other.
The CLI runs fetch+clip pipelined (std mpsc channel + `fetch.max_pending` backlog); band zoom is
fixed up front (local probes/sidecars, else /vsicurl/ header probes). If `clip` quarantines a scan
(e.g. CRS mismatch) during a full `run`, the CLI automatically excludes it for that run and re-plans
once to fall back to an earlier edition. With
`mosaic.prune_clipped`, clipped tifs are deleted after a clean mosaic (sidecars keep
`pruned: true`); a layer that must rebuild reports `needs_restore` and the CLI runs one restore
pass (re-fetch those sheets -> clip -> qa -> mosaic). QA caches passing/accepted sheet results
keyed by `ClippedSheet.hash` and `QaConfig` and carries pruned sheets' results forward.

Map types: only line-drawn topos are selected. Catalog `variations` is stored; each band's
`exclude_variations` (default OrthophotoQuad, OrthophotoMap, Planimetric) drops aerial-photo
and contour-less editions, so `latest` falls back to the newest real topo.

Colour correction (`[mosaic.color]`, on by default; `core::color`, `COLOR_VERSION = 25`) runs in `clip`
to a FIXED standard (USGS symbol sheet: paper 255, ink 35/31/32, woodland 236/245/233 deepened by
`tint_strength` 1.5, plus USGS water cyan-blue), never relative to other sheets. Each raw scan is
sampled (1600 px long side: interior 70% window plus margin collar strips to catch paper even on
heavily forested sheets), paper, ink, woodland, and water are measured, an optional low-order 2D
spatial paper flat-field removes illumination gradients, and a smooth `33x33x33` tetrahedral 3D
LUT calibrates white balance + curve, woodland hue-cone/chroma, and water hue-cone/chroma in
memory on the clipped BSQ buffer before ZSTD output. Sidecar `color` + `reports/color_<epoch>_<band>.json`;
bump `COLOR_VERSION` when the recipe changes.

Distortion (`clip.distortion`, default on; `core::distortion`): the printed neatline is
detected on the full-res scan (24 samples/edge) and a GCP polynomial (order 2, or 1 with 3
edges) maps it onto the true neatline before the warp; skipped under 0.75 px deviation or with a
`shift` override. Sidecar `distortion` (mean/max px, edges found).

Seams: shared neatline edges are measured (`HALF = 32`), residual neatline lines are interpolated
away with slant-aware blending and `24`-px per-segment local surface feathering, and non-combine
patches are written directly via `raster::write_rgba_bsq_geotiff` (on top in the VRT);
`reports/seams_<epoch>_<band>.json`. Duplicate scans of one edition: the one with the woodland
green plate wins (probe cached in `catalog/woodland.json`). Every run writes a debug log
`<aoi>/reports/logs/<stamp>_<cmd>.log` (every GDAL call with timing), zipped shapefiles
`<aoi>/shapefiles/{frames,quads_all,seams}.shp.zip`, and the report as PDF + MD + JSON (history
in `reports/history/`).

Content checks (`core::content`): plan OCRs each pick's title block (tesseract, else macOS Vision
helper in `catalog/bin/`) and excludes scans titled as another quad (e.g. TN_Clifton_148996 =
Clinton); after QA, fingerprints (48x60 high-pass) are compared across everything built and
duplicates whose title isn't confirmed are excluded + one re-plan pass (gap fillers and <90% opaque rasters are not fingerprinted; `FP_VERSION`). Store:
`catalog/content_check.json`, `catalog/fingerprints.json`; report `reports/content.json`.

Grid lines: printed 1000 m UTM / PLSS grids (`core::grid`, `GRID_VERSION = 3`, `mosaic.remove_grid`)
are detected and repaired in-memory during `clip` (`grid::process_bsq_in_place`) on the hot BSQ
buffer and recorded in `ClippedSheet.grid` so `mosaic` reuses the clean raster directly without
re-decoding ZSTD or writing grid patch TIFFs (`MOSAIC_VERSION = 14`: seams with gap fillers repaired where both neatlines coincide). Seams also report the feature
jog across each edge (`jog_px`).

Large areas: `scripts/blocks.py` cuts a state into 1x0.5 deg blocks of 7.5' cells (one AOI each,
pruning on, fixed colour targets, `--jobs N` concurrent block runner with thread-safe disk budget via cached `<name>_sizes.json` and PID/seq-unique atomic JSON writes in `core::report::write_json`, plus `--plan-only` batching all blocks into a single `histopo plan-blocks --fast` pass without loading `fingerprints.json` or running remote `/vsicurl/` probes; pass `--full-plan` to include remote OCR), then `histopo combine --blocks <cfgs>` makes one
VRT over the block COGs with the seams between blocks repaired (with internal overviews on each
patch and `<OverviewList>` delegating to block COGs; set `mosaic.combine_external_overviews = true` to
materialize `<vrt>.ovr`), merged shapefiles and one QGIS project. Alignment vs 3DEP contours / NHD flowlines (measurement only):
`scripts/align_check.py --config <cfg> [--jobs N]` (`cv2.GaussianBlur` + `cv2.matchTemplate` accelerated, NumPy fallback) -> `reports/alignment.{json,csv}`. Benchmark & quality diff between two runs:
`scripts/bench_compare.py <baseline_aoi> <candidate_aoi>`. CONUS multi-year stackable quad design: `docs/specs/conus_multiyear.md`.

## Commands
```bash
source ~/.cargo/env
cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
cargo build --release
./target/release/histopo catalog sync --config configs/putnam.toml
./target/release/histopo plan --config configs/putnam.toml [--fast]
./target/release/histopo plan-blocks --blocks-file <manifest> [--fast] [--pdf]
./target/release/histopo run --config configs/putnam.toml [--resume] [--stage clip]
./target/release/histopo qa --config configs/putnam.toml
./target/release/histopo publish --config configs/putnam.toml --target qgis
./target/release/histopo export --config configs/putnam.toml --format pmtiles [--all]
./target/release/histopo export --config configs/putnam.toml --format web
./target/release/histopo merge --config configs/region.toml --states configs/tn.toml configs/ky.toml
./target/release/histopo harmonize-blocks --config <combined> --blocks <cfgs>   # cross-block tone field (blocks.py runs it before combine)
./target/release/histopo clean --config configs/putnam.toml [--all-aois] [--prune-clipped] [--drop-ovr] [--dry-run]
scripts/build.sh --state Tennessee --name tn50s --template configs/tn_1950s.toml   # whole state + progress bar
scripts/gui.sh [--port 8765]                                                # localhost Area & Edition Planner GUI
./scripts/doctor.sh                                                        # verify Rust, GDAL, PROJ NADCON5, catalog
./scripts/make_fixtures.sh      # regenerate synthetic GeoTIFF fixtures
scripts/years.py --region putnam=~/histopo-work/regions/putnam.geojson --region conus=conus --out years.md
scripts/align_check.py --config configs/putnam.toml [--write-overrides]
```
Exit codes: 0 clean, 1 finished with quarantined sheets / QA failures, 2 hard failure.

## Where things live
- Data: `work_dir` (default `~/histopo-work`), NEVER in the repo.
  - `catalog/htmc.sqlite` (+ `reports/catalog_report.pdf`), `cache/downloads/<scan_id>.tif` (shared raw cache with `.verified/` markers), `cache/regions/`, `blocks/<area>/aois/<block>/`
  - `<aoi>/plan.json`, `clipped/`, `histopo_*.tif`
  - Reports: `<aoi>/reports/<stage>.json`, `reports/pdf/<tool>_report.pdf` (dedicated PDF for every CLI & Python tool), `coverage.json`, `qa.json`, `quarantine.json`, `quarantine/*.png`, `RUN_SUMMARY.md`
  - PDF report: `<aoi>/histopo_<aoi>_report.pdf` (+ `reports/history/report_<UTC stamp>.pdf`)
  - Manual fixes: `<aoi>/overrides.toml` (blacklist, qa_accept, force_edition, shift, force_datum)
  - QGIS project: `<aoi>/histopo_<aoi>.qgs`
- Specs per crate: `docs/specs/<crate>.md` (and `docs/specs/conus_multiyear.md`). Recent changes & architecture handoff: `docs/claude_code_handoff.md`. Guides: `docs/how-to-use.md`, `docs/install-and-build.md`. Config: `configs/putnam.toml`.
- Test fixtures (<1 MB, synthetic or trimmed real): `tests/fixtures/`.

## Conventions
- Shell out to GDAL CLI via `histopo_core::Gdal` (sets PROJ_DATA incl. NADCON5 grids,
  PROJ_ONLY_BEST_DEFAULT=YES). Never call gdal tools without that env. Parallelize with rayon.
- Preflight (`Gdal::detect`, cached by `Gdal::detect_cached` in `<work>/cache/preflight.json`) refuses to run unless NAD27->NAD83 uses the NADCON5 grid and records which regional datums (Old Hawaiian, Puerto Rico, Guam 1963, American Samoa 1962) have a verified grid (`Gdal::supports`); select skips scans on unsupported datums and clip quarantines them.
- Read each file's CRS; never assume. Catalog datum NAD27/NAD/Unstated == NAD27 (verified on
  samples); mismatch with the file CRS => quarantine.
- Catalog `product_filesize` is the GeoPDF size, NOT the GeoTIFF: size-check downloads against
  Content-Length.
- Standard epochs (`latest`, `earliest`, `decade`) filter by `date_on_map`; `EpochRule::Edition` (`rule = "edition"`) matches optional `year` (`date_on_map`) and `imprint` (`imprint_year`), plus optional `from`/`to` bounds; `EpochRule::Nearest` (`rule = "nearest"`, aliases `"target"`, `"distribution"`) picks the edition closest to `year` across either `date_on_map` (base) or `imprint_year` (photorevised/reprint), prioritizing base years on ties, with optional directional `bias` in `-1.0..=1.0` (`< 0` favors older maps, `> 0` favors newer).
- Resolution: band zoom level = finest Web-Mercator zoom not finer than the measured native
  pixel size / (1 + `clip.upsample_tolerance`, default 0.10 -> 24k z16). Resampling "auto":
  bilinear near 1:1, average when downsampling >1.2x.
- Selection is per AOI lattice point (bands mix grids, e.g. 30'x30' and 30'x60' 100k); layer
  sheet order = preference order, so the chosen edition is always on top.
- Stages are idempotent: outputs carry an input hash; `--resume` skips matching outputs.
- Tests never hit the network (network tests are `#[ignore]`). Tests needing GDAL may assume it.
- Commit after each crate passes `cargo test -p` + clippy `-D warnings`.

## Machine notes
`clip.jobs`/`threads_per_job` default to auto (0: perf cores x CPUs/jobs, RAM-capped); `clip.scratch_dir` / env `HISTOPO_SCRATCH` sets where clip's transient raw warp tmp goes (auto: local temp if work dir is on another disk).
`~/histopo-work` is a symlink to an external APFS drive (moved 2026-11-28; ~1.8 TB free): mount
it before running. With that space, `blocks.py` keeps clipped sheets by default (`--prune` to drop them).
`Gdal::detect` prefers a release-build GDAL (Homebrew `/opt/homebrew/bin`, 3.12) over the
MacPorts debug build (`/opt/local`, ~5-13x slower on LUT/COG); override with
`HISTOPO_GDAL_BIN`. PROJ grids from Homebrew (`/opt/homebrew/share/proj`). QGIS 4.2 is at /Applications/QGIS-final-4_2_3.app.

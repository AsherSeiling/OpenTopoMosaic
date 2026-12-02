# Claude Code Handoff — Recent Changes & Optimizations (2026-11-30 – 2026-12-02)

Concise engineering summary for Claude Code sessions resuming work in **`/Users/Asher/Desktop/TΝ Μosaic`** (`OpenTopoMosaic.git`) and companion web repo **`/Users/Asher/Desktop/OpenTopoMosaicWeb`**.

> [!IMPORTANT]
> The repo path `/Users/Asher/Desktop/TΝ Μosaic` contains Greek uppercase `Ν`/`Μ` — **always quote paths in shell commands**. Leave untracked `configs/pennsylvania.toml` untouched.

---

## 1. Chronological Change Log (`OpenTopoMosaic.git`, `main`)

| Commit | Summary | Key Files |
|---|---|---|
| `eaa8e2f` / `a239aa5` | In-memory `grid` removal in `clip` (`GRID_VERSION = 3`, `mosaic` reuses `ClippedSheet.grid` in `~0 ms`), precomputed `QaPixelStats` (`qa_stats`) on sidecars (`-52%` cold `qa`), native Rust RGBA TIFF seam patches (`!internal_mask`), 24-px local surface feathering (`MOSAIC_VERSION = 12`). | `crates/core/src/{grid,model,raster}.rs`, `crates/clip/src/lib.rs`, `crates/qa/src/lib.rs`, `crates/mosaic/src/{lib,seams}.rs` |
| `3b23601` | Added target-year distribution epoch rule `EpochRule::Nearest` (`rule = "nearest"`, aliases `"target"`, `"distribution"`) matching across either `date_on_map` (base) or `imprint_year` (photorevised/reprint), with base-year tie priority and directional `bias` in `-1.0..=1.0`, plus Planner GUI controls. | `crates/core/src/config.rs`, `crates/select/src/{lib,tests}.rs`, `scripts/{gui.py,gui.html,test_gui.py}` |
| `c3e94cc` | Added `histopo export --format web` and `--all` for PMTiles/MBTiles: exports EPSG:4326 `editions.geojson`, spatially indexed `editions.fgb`, `manifest.json`, and standalone MapLibre GL + PMTiles viewer `index.html`, plus GUI buttons & CLI help hints. | `crates/publish/src/{lib.rs,web.rs,web_viewer.html}`, `crates/cli/src/main.rs`, `scripts/{gui.py,gui.html,test_gui.py}` |
| `fbb469c` | Single-pass in-memory `clip` post-warp (`read_rgba_bsq_and_bounds`); pure-Rust `read_alpha_window_padded` fixing `qa` edge overhangs that previously fell back to `gdal_translate -projwin`; batched `densified_ring` `to_3857` per EPSG in `run_qa`; PID/atomic-seq `write_json`; `scripts/blocks.py --jobs` concurrent block execution with thread-safe disk-budget reservations. | `crates/core/src/{raster,report}.rs`, `crates/clip/src/lib.rs`, `crates/qa/src/lib.rs`, `scripts/blocks.py` |
| `c4b6cef` | Fast batched `histopo plan-blocks [--fast] [--pdf]` & `histopo plan --fast`; `ContentStore::load_titles` / `save_titles` skipping `fingerprints.json` during planning (atomic temp renames); per-ring bbox pruning & `poly_hit` cell memoization in `blocks.py`/`gui.py`; `cv2.GaussianBlur` + `cv2.matchTemplate` (`--jobs`, NumPy fallback) in `scripts/align_check.py`. | `crates/core/src/content.rs`, `crates/cli/src/main.rs`, `scripts/{blocks.py,gui.py,align_check.py}` |
| `f6b512e` | Pure-Rust 256×256 tiled ZSTD (`PREDICTOR=2`) GeoTIFF encoder (`write_rgba_bsq_tiled_zstd_geotiff`); `ColorType::YCbCr(8)` raw JPEG-in-TIFF chunk decode (`ycbcr_to_rgb`) for `distortion`/`color`; removed redundant `_rgb.vrt`/`_shift.vrt` `gdalinfo` spawns; `vrt_size_and_gt` XML parsing (`quick-xml`) replacing VRT `gdalinfo`; streaming PMTiles blob spooling; parallel `(epoch, band)` `run_mosaic`, `combine`, `export --all`, and `select::build_plan_with`; `idx_sheets_state_scale` SQLite index + `prepare_cached` CSV ingest; `rayon`-parallel `duplicate_check`. | `Cargo.{toml,lock}`, `crates/core/src/raster.rs`, `crates/clip/src/lib.rs`, `crates/mosaic/src/{lib,combine,pmtiles}.rs`, `crates/catalog/src/lib.rs`, `crates/select/src/lib.rs`, `crates/cli/src/main.rs` |
| `15f41e1` | Synced `README.md`, `docs/how-to-use.md`, `docs/install-and-build.md`, `docs/specs/{catalog,select}.md`, and rebuilt `graphify-out/` (`1,465` nodes, `3,775` edges, `65` communities across `83` files). | `README.md`, `docs/*.md`, `docs/specs/*.md`, `graphify-out/` |

---

## 2. Architecture & Behaviour Details Changed

### Clip (`crates/clip/src/lib.rs`, `crates/core/src/raster.rs`)
* **Raw YCbCr JPEG decoding:** `raster::samples_and_ycbcr` now handles `ColorType::YCbCr(8)` using ITU-R BT.601 integer conversion (`ycbcr_to_rgb`) in `read_band_u8`, `read_band_boxes_u8`, `sample_rgb_window_u8`, and `sample_rgb_full_grid_u8`. USGS raw HTMC scans no longer fall back to `gdal_translate -of ENVI` during neatline distortion detection or colour sampling.
* **Metadata reuse:** `_rgb.vrt` / `_shift.vrt` wrappers reuse `info` rather than re-spawning `gdal.info_json`.
* **In-memory post-warp & direct ZSTD write:** For `use_raw` warps (`COLOR_VERSION = 22` or `mosaic.remove_grid`), `clip` reads `.raw.tmp.tif` once via `read_rgba_bsq_and_bounds`, applies the 2D paper flat-field + `33³` tetrahedral LUT (skipping `alpha == 0`), computes `QaPixelStats`, runs `grid::process_bsq_in_place`, and writes the final 256×256 tiled `COMPRESS=ZSTD` (`PREDICTOR=2`) EPSG:3857 RGBA GeoTIFF straight from RAM in parallel via `raster::write_rgba_bsq_tiled_zstd_geotiff` (bypassing both the uncompressed rewrite and `gdal_translate -co COMPRESS=ZSTD` + disk bounds readback).

### Chunk Planning (`crates/core/src/content.rs`, `crates/cli/src/main.rs`, `scripts/blocks.py`, `scripts/gui.py`)
* **Separate title cache from fingerprint store:** `ContentStore::load_titles` / `save_titles` read and write only `<work>/catalog/content_check.json` (via atomic PID/seq temp files), skipping `<work>/catalog/fingerprints.json` completely during `plan` and `plan-blocks`.
* **Batched planning:** `histopo plan-blocks --blocks-file <manifest> [--fast] [--pdf]` opens SQLite and caches once, runs a single union-bbox R\*Tree query (`ensure_fresh` + `query_bbox`), and selects all blocks in parallel with `rayon` (zero GDAL preflight, zero `/vsicurl/` HTTP reads, and zero per-block PDFs under `--fast`). `scripts/blocks.py --plan-only` uses this by default (pass `--full-plan` for remote OCR during planning; normal `histopo run --resume` still runs cached `title_check` and `woodland_share` automatically).
* **GUI & border polygon filtering:** Both `scripts/blocks.py` (`ring_boxes`) and `scripts/gui.py` (`_poly_bbox`, `poly_hit[ck]`) prune rings by bounding box and memoize cell intersection once per unique 7.5′ cell key.
* **Catalog schema index & fast bulk ingest:** `crates/catalog/src/lib.rs` adds `CREATE INDEX IF NOT EXISTS idx_sheets_state_scale ON sheets(state, scale)` and binds CSV slices directly into `tx.prepare_cached` inside `ingest_csv`.

### QA, Mosaic, Combine, Publish & Export
* **QA (`crates/qa/src/lib.rs`):** `read_alpha` uses `raster::read_alpha_window_padded` for signed seam windows overhanging sheet edges (no `gdal_translate -projwin` fallback); `run_qa` batches all pending sheets' 25-point `densified_ring` transforms once per EPSG (`check_sheet_with`).
* **Mosaic & Combine (`crates/mosaic/src/{lib,combine,pmtiles}.rs`, `crates/cli/src/main.rs`):**
  * `vrt_size_and_gt` parses `rasterXSize`/`rasterYSize`/`<GeoTransform>` directly from `.vrt` XML using `quick-xml` instead of spawning `gdal.info_json`.
  * `run_mosaic`, `combine`, `export --all`, `select::build_plan_with`, and `duplicate_check` all run across layers / pairs concurrently via `rayon` with deterministic ordering.
  * `pmtiles::mbtiles_to_pmtiles` spools deduplicated tile blobs to a `NamedTempFile` on disk with PID/seq temp paths instead of accumulating `Vec<Vec<u8>>` in RAM.
* **Concurrent atomic JSON & block runs:** `core::report::write_json` writes `{path}.tmp.{pid}.{seq}`; `scripts/blocks.py --jobs N` runs up to `N` concurrent block builds with `_state_lock`-protected disk-budget accounting under `<work>/blocks/<name>/`.
* **Alignment tool (`scripts/align_check.py`):** Uses `cv2.GaussianBlur` + `cv2.matchTemplate(TM_CCOEFF_NORMED)` when OpenCV `cv2` is importable (NumPy Gaussian + FFT fallback) and supports `--jobs` concurrent per-sheet workers.

### Web Edition Explorer (`crates/publish/src/web.rs` & Companion `OpenTopoMosaicWeb`)
* **`histopo export --format web`** emits EPSG:4326 `editions.geojson`, `editions.fgb`, `manifest.json`, and standalone `index.html`.
* **Companion `/Users/Asher/Desktop/OpenTopoMosaicWeb`** (`6997f77`, `8ac6247`, local `main`, no git remote): added viewport-synced `EditionExplorer`, stacked raster edition layers in `MapView.tsx`, year slider (`all`/`<=`/`==`/`nearest` + bias) in `editions.ts`, per-revision breakdown (`base`/`rev`), and dual-series real-time base+revision bar graph (`YearHistogram.tsx`, `year-histogram.ts`).

---

## 3. Verification Status & Open Notes

* **Verified on latest code commit `f6b512e`:**
  * `cargo test --workspace`: **117 passed, 0 failed, 3 ignored** (including new `raster::tests::write_tiled_zstd_roundtrips_with_gdal_and_tiff`, `raster::tests::ycbcr_jpeg_tiff_direct_decode_matches_rgb`, `content::tests::load_titles_ignores_fingerprints_and_preserves_them_on_save`).
  * `cargo clippy --workspace --all-targets -- -D warnings`: **0 warnings**.
  * `cargo build --release`: **passed**.
* **Verified on `15f41e1`:** `python3 scripts/test_gui.py -v` (**2 passed**), `python3 -m py_compile scripts/{blocks,gui,align_check}.py`, `graphify update . --force`.
* **Companion web repo (`8ac6247`):** `make web-test` (**14 files / 109 tests passed**) and `make web-build` **passed**.
* **Not yet measured live:** `/Volumes/Asher 2TB/histopo-work` was unmounted during rounds `fbb469c`–`f6b512e`. Once mounted, re-benchmark `maine_w07100_4500` (`--resume` vs pre-optimization baseline `208.9s` from commit `eaa8e2f`) and run `scripts/blocks.py --plan-only` timing against a real state.
* **Optional remaining follow-ups (not yet implemented):**
  1. Direct cross-block COG reads & internal-mask Rust TIFF seam patches (with native overviews or selective `gdaladdo`) in `crates/mosaic/src/{combine,seams}.rs` (`internal_mask = true`).
  2. Direct Rust GeoJSON emission / batched GPKG writes in `crates/publish/src/{lib,shapes,web}.rs` to trim remaining `ogr2ogr` process startups.
  3. Direct `GoogleMapsCompatible` COG → PMTiles remuxing in `crates/mosaic/src/pmtiles.rs` (currently still uses `gdal_translate -of MBTiles` + `gdaladdo` per layer for transparent-edge/world-zoom parity).

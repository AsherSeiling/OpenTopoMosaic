# OpenTopoMosaic

**OpenTopoMosaic** (crate and binary name: `histopo`) is a Rust pipeline. It turns the
scanned paper maps of the **USGS Historical Topographic Map Collection (HTMC)** into
**one seamless, colour-consistent, georeferenced mosaic**:

- Output is Cloud Optimized GeoTIFFs, viewable at any scale from street level to whole state.
- Every run also produces a ready-to-open QGIS project, footprint shapefiles and a PDF/Markdown/JSON
  statistics report.

The first full build covers **all of Tennessee: 703 USGS 7.5′ × 7.5′ (1:24,000) quadrangles**.
Each is the latest real topographic edition for its cell, cropped at the map neatline,
reprojected from NAD27 to Web Mercator through the NADCON5 grid, corrected for paper distortion,
colour-corrected to the official USGS symbol standard and stitched with repaired seams.

```
 HTMC catalog ─► plan ─► fetch ─► clip ─► qa ─► mosaic ─► publish ─► (combine)
   (SQLite)     (AOI +   (async   (crop, (seams, (COG +   (QGIS,     (many blocks
                select)  resum.)  warp,  collar, colour   shapes,    -> one state
                                  colour,offset) LUT)     report)    mosaic)
                                  distortion)
```

---

## Table of contents

1. [Why this exists](#why-this-exists)
2. [What you get](#what-you-get)
3. [Requirements & Installation](docs/install-and-build.md)
4. [Localhost Planner GUI (area & edition picker)](#localhost-planner-gui-area--edition-picker)
5. [Quick start (one county)](#quick-start-one-county)
6. [Building a whole state or entire country (blocks + combine)](#building-a-whole-state-or-entire-country-blocks--combine)
7. [How the pipeline works, stage by stage](#how-the-pipeline-works-stage-by-stage)
   - [Catalog](#1-catalog)
   - [Plan / select](#2-plan--select)
   - [Fetch](#3-fetch)
   - [Clip](#4-clip): neatline crop, datum, distortion, colour
   - [QA](#5-qa)
   - [Mosaic](#6-mosaic): seams, grid removal, COG
   - [Publish](#7-publish)
   - [Report](#8-report)
   - [Combine](#9-combine-multi-block-areas)
7. [Colour correction in depth](#colour-correction-in-depth)
8. [Distortion correction in depth](#distortion-correction-in-depth)
9. [Seams in depth](#seams-in-depth)
10. [Configuration reference](#configuration-reference)
11. [Output layout](#output-layout)
12. [Manual overrides](#manual-overrides)
13. [Exit codes, logs and idempotency](#exit-codes-logs-and-idempotency)
14. [Performance](#performance)
15. [Helper scripts](#helper-scripts)
16. [Repository layout](#repository-layout)
17. [Development](#development)
18. [Known limitations](#known-limitations)
19. [Data sources and licence](#data-sources-and-licence)

---

## Why this exists

The USGS has scanned nearly every topographic map it printed from 1884 to 2006, more than
190,000 sheets, and publishes them free as GeoTIFFs. Putting them side by side is not enough
for a mosaic:

- **Collars:** every scan includes the white map border (collar) with legends, stamps and
  "FILE COPY" marks.
- **Datums:** most sheets are on **NAD27** (Hawaii, Puerto Rico, Guam and American Samoa use their
  own datums), and a naive reprojection is off by up to hundreds of metres.
- **Paper:** paper shrinks, stretches and skews, so the printed neatline is not where the
  georeferencing says it is.
- **Colour:** scans of different ages and scanners range from bleached white to deep yellow.
  Woodland green may have faded to yellow or become saturated lime.
- **Seams:** the neatline itself, a thin black line, appears on both sides of every seam.
- **Duplicates:** there are many editions and reprints per cell, plus orthophoto and
  planimetric variants that don't belong in a topo mosaic.

OpenTopoMosaic automates all of this, and measures and reports every step, so a state-sized
mosaic can be rebuilt unattended and checked afterwards.

---

## What you get

For an area of interest (AOI) named `<aoi>`, under the work directory (default `~/histopo-work`):

| Output | Description |
|---|---|
| `histopo_latest_24k_<aoi>.tif` | The mosaic: Cloud Optimized GeoTIFF, EPSG:3857, GoogleMapsCompatible tiling, JPEG q85 with an internal mask, overviews down to whole-AOI scale. 24k band at **zoom 16 (2.39 m/px)**. |
| `histopo_<aoi>.qgs` | QGIS project: the mosaic grouped per epoch with scale-based band visibility, footprints and an OSM basemap. |
| `footprints.gpkg` | One polygon per quad used, with map name, edition and imprint year, scan id and the original USGS GeoTIFF URL. |
| `shapefiles/frames.shp.zip` | Per-frame attributes: year, imprint, edition range available, datum (catalog and file), publisher, native and output resolution, QA result, measured paper colour, woodland share, colour adjustment, source URL and more. |
| `shapefiles/quads_all.shp.zip` | Every candidate edition per cell (for "what else exists here" questions). |
| `shapefiles/seams.shp.zip` | Each shared edge with its measured residue, gap, colour step and feature jog. |
| `histopo_<aoi>_report.pdf` (+ `.md`, `.json`) | Statistics report: stage timings, edition years used vs available (pie by decade), quad map by decade, sheet table. The Markdown/JSON twins are machine-readable; history is kept in `reports/history/`. |
| `reports/*.json` | Per-stage reports: coverage, QA, quarantine, colour per sheet, seams. |
| `reports/RUN_SUMMARY.md` | Human summary of the last run, with per-quad performance. |
| `reports/logs/<stamp>_<cmd>.log` | Full debug log, including every GDAL command line with timing. |

A combined state build adds `<state>/histopo_latest_24k_<state>.vrt`, a single VRT over all the
block COGs with the cross-block seams repaired, plus merged shapefiles and one QGIS project.

---

## Requirements

For full macOS/Linux setup instructions, troubleshooting, and storage guidance, see **[docs/install-and-build.md](docs/install-and-build.md)** or run `./scripts/doctor.sh` after cloning.

| Tool | Notes |
|---|---|
| **Rust** (stable, 2021 edition) | `cargo build --release` |
| **libjpeg-turbo** (`libturbojpeg`, `brew install jpeg-turbo`) | Required. Raw JPEG-in-TIFF scans and COG tiles are decoded through it, bit-exact with GDAL. |
| **GDAL ≥ 3.6** (CLI tools) | `gdalinfo`, `gdal_translate`, `gdalwarp`, `gdalbuildvrt`, `gdaladdo`, `ogr2ogr`. A **release build** is strongly recommended: on macOS Homebrew GDAL (`/opt/homebrew/bin`) is 5–13× faster than a MacPorts debug build for LUT/COG work. |
| **PROJ with the NADCON5 grids** | `us_noaa_nadcon5_nad27_nad83_1986_conus.tif`. Get it with `projsync --all` (or download that one file into a PROJ data dir). The pipeline **refuses to run** if NAD27→NAD83 would not use this grid. The regional grids (`us_noaa_nadcon5_ohd_nad83_1986_hawaii.tif`, `us_noaa_prvi.tif`, `us_noaa_nadcon5_gu63_nad83_1993_guamcnmi.tif`, `us_noaa_nadcon5_as62_nad83_1993_as.tif`) enable Old Hawaiian, Puerto Rico, Guam 1963 and American Samoa 1962 sheets; a datum whose grid is missing is unsupported (not planned, never a ballpark shift). The preflight result is cached in `<work>/cache/preflight.json`. |
| **Python 3 + numpy (+ optional OpenCV)** | `numpy` (and optional `opencv-python` `cv2` for ~18× faster Gaussian blur + `matchTemplate` correlation, plus `--jobs`) is only needed for `scripts/align_check.py`. The Planner GUI (`scripts/gui.sh`), `blocks.py`, `years.py`, and `bench_compare.py` use the Python 3 standard library only. |
| **QGIS** (optional) | To open the generated `.qgs` projects. |
| Disk | About 13 MB per raw 24k scan (kept for rebuilds), about 80 MB per clipped sheet while a block is building (deleted after the mosaic if `prune_clipped`), and about 17 MB of final COG per quad. Tennessee: about 9 GB of downloads plus 12 GB of COGs. |

GDAL discovery: `HISTOPO_GDAL_BIN` if set; otherwise every `gdalinfo` on `PATH` plus the usual
Homebrew/MacPorts locations. The first one whose PROJ setup resolves NADCON5 wins, release
builds first. Every GDAL call goes through one runner that sets `PROJ_DATA` and
`PROJ_ONLY_BEST_DEFAULT=YES`, so no transformation silently falls back to a less accurate one.

---

## Localhost Planner GUI (area & edition picker)

For an interactive workflow before running builds—selecting an area on a map (draw BBox, pick quads, load a **State** polygon via Census TIGERweb, load a **County**, preview the **Entire Country / CONUS**, or upload/load a `.geojson`), narrowing editions (including **Exact Edition** by `date_on_map` + `imprint_year` and **Every Edition Dataset** across all edition/imprint combinations), generating per-year-type layers, and running single-AOI or block-based **State / CONUS** builds live with a **Stop** button—launch the localhost GUI:

```bash
./scripts/gui.sh
```

See **[How-To-Use Guide](docs/how-to-use.md)** and **[Install & Building Guide](docs/install-and-build.md)** for full walkthroughs.

| View | What You Can Do |
|---|---|
| ![Planner GUI with Quad inspector](docs/images/gui_main_inspector.png) | **Pick areas & inspect quads:** Drag a BBox, pick individual 7.5′ cells, load a **State** boundary (cached from TIGERweb), query a Census **County**, or upload/load any `.geojson`. Click any quad to inspect all historical editions and **Pin** (`[[force_edition]]`) or **Ban** (`blacklist`) scans. |
| ![Planner GUI with Series Window filter](docs/images/gui_series_filter.png) | **Narrow editions & build edition datasets:** Switch scale bands (`24k`, `62.5k`, `100k`, `250k`) and rules (`Latest`, `Earliest`, `Nearest Year (distribution + bias)`, `Series window`, `Strict decade`, `Exact Edition (year + imprint)`, `Every Edition Dataset`, or `Custom year priority`), download `editions_dataset.{csv,json}`, and launch single-AOI or State/CONUS block builds from the browser. |
| ![Planner GUI Entire Country CONUS view](docs/images/gui_conus.png) | **Entire Country (CONUS):** Preview all ~53,423 contiguous-US cells aggregated as 1°×0.5° blocks with exact nationwide coverage/size estimates, zoom into any block, and export a `scripts/blocks.py --state CONUS` config. |
| ![Planner GUI Quick Help modal](docs/images/gui_help.png) | **In-app Quick Help:** Built-in **Help** modal (press `?`) documenting every control, filter, override, and export path. |

---

## Quick start (one county)

```bash
git clone https://github.com/AsherSeiling/OpenTopoMosaic.git
cd OpenTopoMosaic
cargo build --release
```

```bash
# 1. Download the HTMC catalog (about 190k rows) into SQLite (refreshed when older than max_age_days)
./target/release/histopo catalog sync --config configs/putnam.toml
```

```bash
# 2. See what would be built: AOI polygon, chosen edition per cell, coverage
./target/release/histopo plan --config configs/putnam.toml
```

```bash
# 3. Build everything: fetch -> clip -> qa -> mosaic -> publish (+ report)
./target/release/histopo run --config configs/putnam.toml
```

```bash
# Re-run after a change, skipping every output whose inputs did not change
./target/release/histopo run --config configs/putnam.toml --resume
```

```bash
# Only one stage
./target/release/histopo run --config configs/putnam.toml --resume --stage mosaic
```

Then open `~/histopo-work/putnam/histopo_putnam.qgs` in QGIS.

The example config builds **Putnam County, Tennessee** (Census GEOID `47141`, 16 quads, a few
minutes). For another county, copy the config and change `[aoi] name` and `geoid`; the
county polygon is fetched from Census TIGERweb and cached as `<aoi>/aoi.geojson`. Any
polygon works: write your own `aoi.geojson` into the AOI directory before `plan`.

---

## Building a whole state or entire country (blocks + combine)

A state or country is too big for one AOI on a laptop disk: every sheet's full-resolution clip has to exist
until its mosaic is written. `scripts/blocks.py` splits a state (or the entire contiguous US via `--state CONUS`)
into **1° × 0.5° blocks** of 7.5′ cells (up to 32 quads each) and builds them one at a time. With `prune_clipped` on,
each block's intermediates are deleted after its COG is written. Finally it runs `histopo combine`:

```bash
# Whole state
python3 scripts/blocks.py --state Tennessee --name tn --template configs/putnam.toml

# Entire contiguous US (CONUS) — use --prune to keep disk usage bounded
python3 scripts/blocks.py --state CONUS --name conus --template configs/conus.toml --prune
```

- Configs and AOIs for each block live cleanly under `<work>/blocks/<name>/{configs,aois,bin,logs,sizes.json}`.
- Clipped sheets are **kept** by default (about 80 MB per quad, about 56 GB for Tennessee), so a
  later colour or seam change only re-runs the mosaic. Add `--prune` to delete them after each
  block's mosaic when they won't fit (CONUS would need about 4.2 TB).
- `--jobs N` (default `1`) runs up to `N` block builds concurrently with thread-safe disk-budget tracking (`sizes.json`). `--min-free-gb` (default 50) stops before a block would leave less free space on the work volume; `--budget-gb` optionally caps the area's total size (default 0 = no cap).
- `--plan-only` prepares all blocks and runs one fast batched `histopo plan-blocks --fast` pass (single catalog query, skipping `fingerprints.json`, per-block PDFs, and remote `/vsicurl/` probes; pass `--full-plan` if you want remote title OCR during planning). `scripts/merge_plans.py` then
  merges the block plans into one catalog (`<work>/<name>/catalog_<epoch>.{csv,json,md}`), e.g.
  `--name tn50s --epoch 1950s --from 1950 --to 1959 --compare tn` for the 1950s series
  (template `configs/tn_1950s.toml`).
- **One command:** `scripts/build.sh --state Tennessee --name tn50s --template configs/tn_1950s.toml`
  builds the release binary, runs `blocks.py` in the background, shows the progress bar and opens
  `<work>/<name>` in Finder when done. Other options go to `blocks.py`; Ctrl-C stops the build.
- `scripts/progress.py --name <name> [--pid N] [--open]` shows a live progress bar for a block
  build (percent, time left, current block and stage, blocks completed).
- The work directory can live on another drive: make `~/histopo-work` a symlink to it (or pass
  `--work`). `blocks.py` stops with a clear message if the drive is not mounted.
- `--start lon,lat` builds outward from a point, so you see results near it first.
- `--dry-run` prints the block plan.
- The binary is frozen into `<work>/blocks/<name>/bin/` so you can keep developing while a build runs.
- Progress goes to `<work>/blocks/<name>/logs/blocks.log`. Re-running resumes: finished blocks whose inputs
  are unchanged take seconds.

`histopo combine --config <state.toml> --blocks <cfg>...` (called automatically) writes:
- one VRT per layer over the block COGs;
- repaired **cross-block seams** (the same neatline repair as inside a block, as patches layered
  on top);
- merged `frames`/`quads_all`/`seams` shapefiles and `footprints.gpkg`;
- one QGIS project.

Tennessee: 32 blocks, 703 quads, 238 cross-block seams, about 12.2 GB of COGs.

---

## How the pipeline works, stage by stage

![Flowchart of the pipeline: plan, fetch, clip, quality check, mosaic and publish, with retry loops, outputs, and the block workflow for whole states](docs/figures/pipeline_flowchart.svg)

Stages communicate **only through files** in the work directory (`plan.json`, per-sheet JSON
sidecars, `reports/*.json`). Crates never call each other, so any stage can be re-run, inspected
or replaced on its own. The CLI pipelines **fetch and clip** (a bounded channel; at most
`fetch.max_pending` raw files waiting), so downloading and warping overlap.

### 1. Catalog

`crates/catalog`

- **Ingest:** downloads the USGS bulk metadata (`topomaps_all.zip`, a CSV of every HTMC scan)
  into `catalog/htmc.sqlite` with an **R\*Tree** spatial index.
- **Schema check:** the CSV schema is checked on every sync. A changed column set is a hard
  error, not silent garbage.
- **Fallback:** if the bulk file is unavailable, the TNM Access API is used.
- **Stored fields:** map name, scale, grid size, date on map, imprint year, datum, map type
  variations, GeoTIFF URL, bounds, etc.
- **Gotcha:** the catalog's `product_filesize` is the GeoPDF size, not the GeoTIFF size, so
  downloads are checked against HTTP `Content-Length` instead.

### 2. Plan / select

`crates/select`

- **AOI:** a county from TIGERweb (cached) or any polygon in `aoi.geojson`.
- **Lattice:** each band defines a grid. For `24k` that is every 7.5′ cell whose centre falls in
  the AOI. Selection is **per lattice point**, so bands that mix grid sizes (e.g. 30′×30′ and
  30′×60′ for 100k) still work.
- **Filtering:** bands filter by `scales`, `grid_sizes` and `exclude_variations` (by default
  `OrthophotoQuad`, `OrthophotoMap` and `Planimetric` are dropped), so "latest" means the newest
  **real line-drawn topo**, not a 2000s photo-image map.
- **Epochs:** `latest` (currently the only one built), `earliest`, `decade`, `series` (latest
  edition within a `from`/`to` year window, nearest edition where a cell has none; see
  `configs/tn_1950s.toml`), `edition` (exact `year` / `imprint`), or `nearest` (target `year`
  distribution picking the map closest to `year` across either `date_on_map` base year or
  photorevised `imprint_year`, prioritizing base years at equal distance, with optional `bias` in
  `-1.0..=1.0` to favor older vs newer maps). Standard rules use **`date_on_map`** with
  `imprint_year` for reprint tie-breaks.
- **Duplicate scans** of one edition: the scan with the **woodland green plate** wins (a cheap
  probe of the overview, cached in `catalog/woodland.json`). This avoids black-and-white or
  faded duplicates.
- **Outputs:** `plan.json` (sheets plus a layer order, with the preferred edition on top) and
  `coverage.json` (coverage per epoch/band, and whether it meets the publish policy).

`queries/years.sql` + `scripts/years.py` measure **which years or decades would be complete** for
a region. For Putnam, the Upper Cumberland, Tennessee and CONUS, no single year or decade covers
any region, so only `latest` is built. The engine still supports more epochs and bands.

### 3. Fetch

`crates/fetch`

- **tokio + reqwest** parallel downloads (`concurrency`, default 16) with retries, timeouts and
  resumable `.part` files.
- **Size check:** each file is checked against `Content-Length`; a mismatch means re-download.
- **Kept downloads:** raw scans are kept by default (`keep_downloads`), since colour and
  distortion are measured from the raw scan and rebuilds then skip the network entirely.
- **Zoom probe:** the band zoom is fixed before clipping, from local probes, sidecars, or
  `/vsicurl/` header reads when nothing is local yet.
- **User agent:** `histopo/0.1`. No personal data is sent anywhere.

### 4. Clip

`crates/clip`, one GDAL chain per sheet, `jobs` in parallel.

1. **Read the file's CRS; never assume.** The catalog datum (NAD27 / "NAD" / unstated is
   treated as NAD27, verified on samples) must match the file. A mismatch is quarantined. Old
   Hawaiian, Puerto Rico, Guam 1963 and American Samoa 1962 sheets are accepted when their NADCON5
   grid is installed (USGS tags those scans with a NAD27 CRS; the base datum is re-labelled to the
   map datum before warping); other datums are quarantined, and planning skips them.
2. **Distortion correction** ([details](#distortion-correction-in-depth)): the printed neatline
   is detected on the full-resolution scan, and a GCP polynomial maps it onto the true neatline.
3. **Colour calibration** ([details](#colour-correction-in-depth)): raw scan anchors + collar prior + 2D
   paper flat-field are applied in memory via a `33×33×33` tetrahedral 3D LUT over the warped BSQ
   raster (`COLOR_VERSION = 23`).
4. **Neatline cutline:** the quad's exact bounds in the **map's own datum**, densified (default
   100 points per edge) so the curved edge in Web Mercator is right. The collar is gone.
5. **Warp** to EPSG:3857 at the band's zoom resolution, ZSTD + alpha. The in-process Rust warp is the
   default (`clip.warper = "rust"`: same grid and cutline as gdalwarp, exact coordinate transform, a
   little faster); `warper = "gdal"` runs one `gdalwarp` per sheet, which is also the per-sheet
   fallback:
   - **Zoom choice:** the finest Web-Mercator zoom not finer than native pixel size / (1 +
     `upsample_tolerance`). That is 24k → **z16** (2.39 m vs about 2.52 m native; or z15 when scans
     are ~3 m/px). `[[bands]] zoom = 16` pins it and skips the probes (`scripts/blocks.py` writes it
     for every block with `--pin-zoom`, now the default).
   - **Resampling `auto`:** bilinear near 1:1 (sharp, about cubic quality, 9× faster); average
     when downsampling by more than 1.2×.
6. **Grid removal & QA stats (`qa_stats`):** while the uncompressed clipped BSQ buffer is hot in
   memory, printed 1000 m UTM / PLSS grid lines (`remove_grid`) and QA edge/valid-pixel metrics are
   computed directly and recorded in the sidecar before ZSTD compression.
7. **Sidecar** `clipped/<band>/<id>.json`: input hash, extent, resolution, datum, colour anchors
   and correction, distortion statistics, precomputed `qa_stats` and `grid` summary, and timing.

### 5. QA

`crates/qa`

| Check | What it catches |
|---|---|
| Collar residue | Bright white collar pixels left inside the frame (`white_threshold`, `collar_max_px`). |
| Footprint offset | Data extent vs expected neatline (`offset_max_px`). |
| CRS mismatch | File datum disagrees with the catalog. |
| Seams | Gap/overlap in px along every shared edge (`seam_max_px`). |
| Coverage | Share of the AOI covered per layer vs the publish policy. |
| **Title block** (plan stage) | The scan is titled as a different quad. The title block and corner label are read by OCR (tesseract if installed, else macOS Vision via a Swift helper compiled on first use). Excluded only when a different "<NAME> QUADRANGLE" is read twice; unreadable titles never exclude. Selection then falls back to the next edition. |
| **Duplicate content** (after QA) | The sheet's image matches another quad's sheet anywhere ever built (48×60 high-pass fingerprint, shared store, threshold 0.5; different quads score ≤ 0.15, a copied map ≥ 0.8). The scan whose title does not confirm its name is excluded and the AOI is re-planned once; ambiguous pairs are reported for review. |

Failing sheets go to `reports/quarantine.json` with PNG thumbnails in `reports/quarantine/`.
They are left out of the mosaic unless accepted in `overrides.toml`. When `clip` quarantines a
sheet during a full `histopo run` (e.g. a catalog-vs-GeoTIFF datum mismatch), the CLI
automatically excludes it for that run and triggers one fallback re-plan pass to pick an earlier
valid edition. Passing/accepted QA results and pruned sheets carry forward keyed by
`ClippedSheet.hash` and `QaConfig`, so resumed runs skip redundant raster checks.

### 6. Mosaic

`crates/mosaic`

- **Seam repair:** shared neatline edges are measured (`HALF = 32`), the residual neatline line
  is **interpolated away** with slant-aware blending and local surface feathering, and non-combine
  patches are written directly in Rust as RGBA GeoTIFFs placed on top in the VRT
  ([details](#seams-in-depth)).
- **Grid removal:** later reprints carry a printed **1000 m UTM grid**. When `remove_grid` is
  enabled, `clip` detects and fills the lines edge-directed in memory on the hot clipped buffer and
  records `ClippedSheet.grid`, so `mosaic` (`MOSAIC_VERSION = 12`) reuses the clean rasters in
  ~0 ms without re-decoding ZSTD or writing grid patch TIFFs.
- **Build:** `gdalbuildvrt` per (epoch, band) in preference order, then a **COG** (JPEG q85,
  internal mask, GoogleMapsCompatible, overviews) written by the pure-Rust writer by default
  (`mosaic.writer = "rust"`, about 3x faster than `gdal_translate`, ~60.9 dB PSNR vs the gdal COG,
  incremental tile reuse; `"gdal"` stays selectable and is the automatic fallback). Layers built
  by gdal before the default changed rebuild once.
- **Pruning:** with `prune_clipped`, the clipped tifs are deleted after a clean mosaic (sidecars
  keep `pruned: true`). If a layer later needs rebuilding it reports `needs_restore`, and the
  CLI runs one restore pass (re-fetch → clip → qa → mosaic for just those sheets).

### 7. Publish & Export

`crates/publish` (+ `crates/mosaic::pmtiles` for tile archives)

- `footprints.gpkg`;
- a QGIS project with one group per epoch, scale-based band visibility, footprints and OSM;
- zipped shapefiles `frames`, `quads_all` and `seams`;
- `histopo export --format pmtiles [--all]` (streaming PMTiles v3 / MBTiles per layer, parallel across layers with `--all`) and `--format web` (EPSG:4326 `editions.geojson`, spatially indexed `editions.fgb`, `manifest.json`, and an interactive MapLibre + PMTiles `index.html` viewer).

### 8. Report

`crates/report`, written after every run, even partial ones.

- PDF (printpdf): run and stage statistics with a time breakdown, edition years used vs
  available (pie by decade), a quad map coloured by decade, and a sheet table.
- Markdown + JSON twins of the same content.
- A timestamped copy of each in `reports/history/`.

### 9. Combine (multi-block areas)

See [Building a whole state](#building-a-whole-state-blocks--combine).

---

## Colour correction in depth

**Goal:** every sheet looks as if printed to the **official USGS standard**, independently of
its neighbours. There is no relative matching, so the result doesn't depend on build order or
block boundaries, and a sheet looks the same whichever area it is built in.

**The standard** (from the USGS topographic map symbol sheet):

| Anchor | Value (RGB) |
|---|---|
| Paper | 255, 255, 255 |
| Ink (black line work) | 35, 31, 32 |
| Woodland | 236, 245, 233, deepened by `tint_strength` (default 1.5) to about 226, 240, 222 |

### 1. Measure the raw scan

- **Sample:** the centre 70% window (up to 1600 px on the long side, nearest-neighbour) plus margin
  collar strips when clearings inside the map are scarce.
- **Paper:**
  - First choice: the brightest near-neutral histogram peak with at least 2% of the sample,
    cross-checked against neutral collar paper so dark forest/woodland sheets stay accurate.
    Yellowed paper is allowed; pale woodland green and lake cyan are excluded.
  - Fallback 1: crisp neutral-clearing clusters or bright paper percentiles.
  - Fallback 2, for heavily forested sheets: brightest cluster of paper-like pixels refined over
    those pixels only so it cannot drift into green.
- **Ink:** the mean of the darkest 1%.
- **Woodland:** the largest green-to-yellow-green peak, or modal colour of pixels clearly greener
  than the sheet's own paper when woodland is scattered.
- **Water:** the modal colour of light cyan/blue pixels.

### 2. Correct, in this order

1. **Optional 2D flat-field:** removes smooth low-order spatial illumination / scanner shading
   gradients across the sheet using measured paper samples.
2. **33×33×33 tetrahedral 3D LUT (`COLOR_VERSION = 23`):** simultaneously calibrates:
   - **White balance & curve:** paper → neutral standard white (`255`), dark neutral ink →
     standard black (`35, 31, 32`) with slope 1 at paper and fade protection on light scans;
   - **Woodland hue-cone & chroma:** maps the sheet's woodland tint smoothly to the standard
     woodland green without spilling into paper, ink, or water;
   - **Water hue-cone & chroma:** pulls faded/shifted cyan-blue water towards the USGS water
     standard while leaving brown contours and red roads untouched.

### 3. Where the standard should not apply, it isn't forced

Sheets with no usable paper, woodland, or water skip only that anchor or fall back cleanly;
every reason and anchor value is recorded in the sidecar and `reports/color_<epoch>_<band>.json`.

### 4. Implementation

- After `gdalwarp` writes the warped clipped buffer, `clip` transforms the BSQ pixels in memory
  through the 2D flat-field and `33×33×33` tetrahedral LUT (`raster.rs` + `color.rs`) in parallel
  and writes the calibrated GeoTIFF (`ZSTD`, Predictor=2) once — eliminating intermediate colour
  VRTs.
- Each sheet's anchors, flat-field parameters, and LUT version go to its sidecar `color` field
  and to `reports/color_<epoch>_<band>.json`.
- `COLOR_VERSION` is part of every clip's input hash, so changing the recipe re-clips
  everything.

---

## Distortion correction in depth

Paper shrinks unevenly, so the printed neatline wanders a few pixels from where the file's
geotransform puts it. The result is jogs at seams and collar slivers.

- **Detect:** on the full-resolution raw scan, the dark neatline is found at **24 samples per
  edge** (a profile search across the expected position).
- **Fit:** a **GCP polynomial** maps the detected neatline onto the true neatline position.
  - Order 2 when all 4 edges are found.
  - Order 1 with 3 edges.
  - Skipped when the mean deviation is under 0.75 px, or when a manual `shift` override exists.
- **Record:** `distortion` in the sidecar has the edges found, number of GCPs, order, and
  mean/max deviation in px.

On Putnam every sheet found all 4 edges (order 2, mean deviation about 1 px), and the mean seam
feature jog dropped from 5.67 to 4.86 px.

---

## Seams in depth

For every pair of adjacent frames the shared edge is measured (`reports/seams_<epoch>_<band>.json`
and `seams.shp`):

| Measure | Meaning |
|---|---|
| `residue_before` / `residue_after` | Darkness of the neatline line along the edge, before and after repair. |
| `max_gap_px` / `max_overlap_px` | Geometric gap or overlap between the two frames. |
| `color_step` | Colour difference across the edge. |
| `jog_px`, `jog_segments`, `jog_corr` | Sideways offset of features (roads, contours) crossing the edge. |
| `fixed_px`, `patch` | Width of the repaired band and the patch file. |

The residual neatline is removed by interpolating across it from both sides (`CHUNK = 128`,
slant-aware blend, bridge up to `8` px across collar gaps, plus `24`-px per-segment local
surface feathering). In per-block builds (`!internal_mask`), patches are written directly via pure
Rust `tiff::encoder` (`write_rgba_bsq_geotiff`) without spawning `gdal_translate` subprocesses,
while source clips remain untouched.

To measure absolute horizontal alignment, `scripts/align_check.py` cross-correlates each
sheet's brown contours against 3DEP-derived contours and its blue line work against NHD
flowlines, and reports the offset in metres. It is measurement only; nothing is changed.

---

## Configuration reference

Configs are TOML. See [`configs/putnam.toml`](configs/putnam.toml) for a commented example.

```toml
work_dir = "~/histopo-work"          # all data lives here, never in the repo

[aoi]
name = "putnam"                      # AOI directory name and output suffix
geoid = "47141"                      # Census county GEOID (state + county FIPS)

[catalog]
bulk_url = "https://thor-f5.er.usgs.gov/ngtoc/metadata/misc/topomaps_all.zip"
tnm_api_url = "https://tnmaccess.nationalmap.gov/api/v1/products"
max_age_days = 30                    # re-sync the catalog when older

[[bands]]                            # one per map scale family
name = "24k"
scales = [20000, 21120, 24000, 25000, 30000, 31680]
grid_sizes = ["7.5 X 7.5 Minute"]
# exclude_variations = ["OrthophotoQuad", "OrthophotoMap", "Planimetric"]   # default

[[epochs]]
name = "latest"
rule = "latest"                      # latest | earliest | decade | series | edition | nearest
# rule = "edition"                   # exact edition: date_on_map and/or imprint_year
# year = 1954                        # map/survey year (date_on_map) or nearest target year
# imprint = 1983                     # print/revision year (imprint_year)
# bias = -0.3                        # nearest only (-1.0..=1.0): <0 older, >0 newer

[fetch]
concurrency = 16
keep_downloads = true                # keep raw scans for rebuilds
retries = 4
timeout_secs = 600
max_pending = 32                     # fetch+clip backlog

[clip]
jobs = 4                             # parallel clip jobs
threads_per_job = 2
resampling = "auto"                  # bilinear near 1:1, average when downsampling
densify = 100                        # cutline points per edge
upsample_tolerance = 0.10            # 24k -> z16
# distortion = true                  # neatline GCP correction (default on)
# warper = "rust"                    # "rust" (default, in-process) or "gdal" (one gdalwarp per sheet)

[mosaic]
jpeg_quality = 85
prune_clipped = false                # true for big areas: delete clips after a clean mosaic
# remove_grid = true                 # fill printed UTM grid lines

[mosaic.color]
enabled = true
# paper = [255, 255, 255]            # standard paper white
# ink = [35, 31, 32]                 # standard black
# tint = [236, 245, 233]             # woodland target (default: USGS standard, deepened by tint_strength)
# tint_strength = 1.5                # woodland depth; 0 disables the woodland step

[qa]
white_threshold = 235
collar_max_px = 1
offset_max_px = 2.0
seam_max_px = 1
# title_check = true                 # OCR the title block, exclude scans titled as another quad
# duplicate_check = true             # exclude scans whose image duplicates another quad's
```

---

## Output layout

```
~/histopo-work/
├── catalog/
│   ├── htmc.sqlite                     # shared catalog + R*Tree
│   ├── woodland.json                   # cached woodland-plate probes
│   ├── content_check.json              # cached OCR title checks
│   ├── fingerprints.json               # cached duplicate-content fingerprints
│   └── reports/catalog_report.pdf      # catalog sync PDF report
├── cache/
│   ├── downloads/<scan_id>.tif         # shared raw scan cache (deduped across all AOIs/blocks)
│   └── regions/<name>.geojson          # cached state & custom boundaries
├── blocks/<area>/                      # block-mode builds (blocks.py): bin/, configs/, logs/, sizes.json
│   └── aois/<block>/                   # nested 1°×0.5° block workspaces (zero root clutter)
└── <aoi>/                              # standalone AOI & combined state/CONUS outputs
    ├── aoi.geojson                     # AOI polygon (cached)
    ├── plan.json                       # selected sheets + layer order
    ├── clipped/<band>/<id>.tif         # clipped sheets (deleted when prune_clipped = true)
    ├── clipped/<band>/<id>.json        # sidecars + hashes (always kept)
    ├── vrt/                            # layer VRTs, seam/grid patches
    ├── histopo_<epoch>_<band>_<aoi>.tif|.vrt   # COG / combined VRT mosaics
    ├── histopo_<aoi>.qgs
    ├── footprints.gpkg
    ├── shapefiles/{frames,quads_all,seams}.shp.zip
    ├── histopo_<aoi>_report.{pdf,md,json}
    ├── overrides.toml                  # optional manual fixes
    └── reports/
        ├── pdf/<tool>_report.pdf       # dedicated PDF report per tool (plan, fetch, clip, qa, mosaic, publish, combine, clean, ...)
        ├── coverage.json  qa.json  quarantine.json  quarantine/*.png
        ├── color_<epoch>_<band>.json  seams_<epoch>_<band>.json
        ├── <stage>.json  RUN_SUMMARY.md
        ├── history/                    # every run report, timestamped
        └── logs/<stamp>_<cmd>.log      # debug log incl. every GDAL call
```

### Space & download optimization
- **Shared raw cache (`<work>/cache/downloads/`):** Scans are downloaded once across all AOIs, overlapping state borders, and multi-edition layers (a `.verified/` length marker skips redundant HTTP `HEAD` checks on cache hits).
- **Zero-waste streaming (`keep_downloads = false`, `prune_clipped = true`):** `fetch` streams through `fetch.max_pending` directly into `clip` and deletes raw scans (~13 MB/quad) after warping, while `prune_clipped` deletes intermediate EPSG:3857 ZSTD clips (~80 MB/quad) after each COG (~17 MB/quad) builds cleanly.
- **Virtual combine VRTs (`combine_external_overviews = false`):** Combined states delegate zoom overviews directly to each block COG instead of writing a 20+ GB external `.vrt.ovr` pyramid.
- **One-command cleanup (`histopo clean`):** Run `./target/release/histopo clean --config <cfg> [--all-aois] [--prune-clipped] [--drop-ovr] [--dry-run]` to deduplicate legacy `<aoi>/downloads/` into `cache/downloads/`, prune intermediates, drop redundant `.vrt.ovr` pyramids, and emit `reports/pdf/clean_report.pdf`.

---

## Manual overrides

`<aoi>/overrides.toml` holds human decisions, applied on the next run:

```toml
blacklist = [123456]                       # never use this scan
qa_accept = [234567]                       # accept despite a QA failure

[[force_edition]]                          # pin a cell (in one epoch) to a specific scan
epoch = "latest"
scan_id = 345678

[[shift]]                                  # translate source georeferencing, in source CRS units
scan_id = 456789                           # (disables the distortion fit for this sheet)
dx = 3.5
dy = -2.0

[[force_datum]]                            # override catalog-vs-file CRS mismatch quarantine in clip
scan_id = 313661
datum = "NAD27"
```

---

## Exit codes, logs and idempotency

| Code | Meaning |
|---|---|
| 0 | Clean. |
| 1 | Finished, but some sheets were quarantined or some QA checks (e.g. seam gap > `seam_max_px`) failed. The outputs are still written. |
| 2 | Hard failure (missing GDAL/NADCON5, network or catalog errors, etc.). |

- **Idempotent stages:** every output carries a hash of its inputs (config subset, source file,
  algorithm versions such as `COLOR_VERSION`). With `--resume`, matching outputs are skipped,
  so a re-run after a crash or a small change only redoes what changed.
- **Logs:** every run writes a debug log with each GDAL command and its duration, so slow steps
  and odd outputs can be traced exactly.

---

## Performance

Measured on an Apple Silicon laptop (Homebrew GDAL 3.13, `clip.jobs = 4`), downloads cached:

| Work | Time |
|---|---|
| Clip + colour + grid removal on one 24k quad | about 3 s (`~100s` for 31 quads at z15) |
| One 31-quad block at z15 (`maine_w07100_4500`, end-to-end) | about 3m 29s (`208.9s`: clip `99.9s`, QA `12.3s`, mosaic `90.6s`, publish `0.3s`) |
| All of Tennessee (32 blocks, 703 quads) + combine | about 1 h 40 min |
| Combine (VRT + 238 cross-block seams + merged outputs) | about 9 min |

Downloads come on top (about 13 MB per quad from USGS S3; fetch overlaps with clip).

Speed comes from:
- direct in-process GeoTIFF decoding and encoding (`tiff` + `zstd` + `rayon`): `YCbCr(8)` JPEG-in-TIFF chunks decode directly in Rust (`distortion`, `color`), intermediate VRTs reuse source metadata without extra `gdalinfo` spawns, `clip` computes the 2D flat-field, `33³` 3D LUT, UTM/PLSS `grid` removal (`GRID_VERSION=3`), and `QaPixelStats` (`qa_stats`) in a single in-memory pass on the warped BSQ buffer before writing 256×256 tiled ZSTD (`PREDICTOR=2`) EPSG:3857 GeoTIFFs directly in parallel (`write_rgba_bsq_tiled_zstd_geotiff`), and `qa` reads padded seam alpha strips in Rust (`read_alpha_window_padded`);
- `vrt_size_and_gt` (`quick-xml`) avoiding `gdalinfo` on layer/combined `.vrt` files, batched `gdaltransform` reprojection in both `qa` (`run_qa`) and `mosaic` seams (`MOSAIC_VERSION=12`), plus parallel `(epoch, band)` builds across `run_mosaic`, `combine`, `select` (`build_plan_with`), `duplicate_check`, and `export --all` (with streaming PMTiles blob spooling in `mbtiles_to_pmtiles`);
- fast batched chunk planning (`histopo plan-blocks --fast` + `ContentStore::load_titles` skipping `fingerprints.json`, and `idx_sheets_state_scale` SQLite indexing + prepared CSV bulk ingest);
- buffered off-thread debug file logging so `rayon`/`tokio` workers never stall on mutex-guarded disk writes;
- a fixed-standard colour recipe, so no cross-sheet solve;
- cached raw downloads in `<work>/cache/downloads/` with `.verified/` length markers (zero redundant HTTP `HEAD` requests on cache hits);
- single-pass `combine` mask patching + native block-COG `<OverviewList>` delegation (avoiding 20+ GB `.vrt.ovr` pyramids);
- pipelined fetch/clip, PID/sequence-unique atomic `write_json`, `blocks.py --jobs`, and `--resume` hashing.

---

## Helper scripts

| Script | Purpose |
|---|---|
| `scripts/gui.sh` / `scripts/gui.py` | Launch the localhost Area & Edition Planner GUI (`http://127.0.0.1:8765`) for BBox/State/County/CONUS selection, `.geojson` upload, exact edition / every-edition / multiscale pyramid dataset export, **Output / Work Directory** selection with free disk space readout, cache-aware **Est. Build Time**, live progress bar, built COG map overlay, 1-click quarantine triage, PDF report links, and PMTiles/Align/Years/Bench tools. |
| `scripts/doctor.sh` | Environment preflight check: Rust/Cargo, release binary, GDAL release vs debug, PROJ NADCON5 grid, Python 3, Tesseract, and work dir / catalog SQLite. |
| `scripts/blocks.py` | Build a whole state or `--state CONUS` as 1°×0.5° blocks (with `--jobs`, `--plan-only` / `plan-blocks --fast`, `--full-plan`, and thread-safe disk-budget tracking), then combine. |
| `scripts/bench_compare.py` | Compare wall time, GDAL subprocess counts, QA metrics, and seam metrics between two runs. |
| `scripts/years.py` + `queries/years.sql` | Which edition years/decades are available or complete for one or more regions, written to a Markdown table. |
| `scripts/align_check.py --config <cfg> [--jobs N]` | Horizontal alignment of each sheet vs USGS 3DEP contours and NHD flowlines (`reports/alignment.{json,csv}`), accelerated by OpenCV `cv2.GaussianBlur` + `matchTemplate` when installed (NumPy fallback), with optional `--write-overrides` to emit `[[shift]]` fixes into `overrides.toml`. |
| `Dockerfile` | Multi-stage Ubuntu 24.04 container with Rust release binary, GDAL, PROJ NADCON5, Tesseract, and `gui.py` on port `8765`. |
| `scripts/make_fixtures.sh` | Regenerate the small synthetic GeoTIFF test fixtures. |

---

## Repository layout

| Crate | Role |
|---|---|
| `crates/core` | Shared contract: `Config`, model (`Sheet`, `Plan`, `ClippedSheet`), `Layout` (paths), the `Gdal` runner + PROJ/NADCON5 preflight, pure-Rust TIFF I/O (`raster.rs`), reports/quarantine, overrides, geometry (zoom resolution, cutlines), **colour** (`color.rs`), **distortion** (`distortion.rs`), and **grid removal** (`grid.rs`). |
| `crates/catalog` | HTMC CSV → SQLite + R\*Tree, schema check, TNM API fallback. |
| `crates/select` | AOI loading and edition selection → `plan.json`, `coverage.json`. |
| `crates/fetch` | Async parallel resumable downloads. |
| `crates/clip` | Per-sheet crop/warp with distortion, `33³` 3D LUT colour calibration, in-memory grid removal, and `qa_stats`. |
| `crates/qa` | Collar, offset, CRS, seams, coverage checks; quarantine. |
| `crates/mosaic` | Seam repair (native TIFF patches), grid reuse/reporting, VRT → COG, pruning/restore. |
| `crates/publish` | GeoPackage footprints, QGIS project, shapefiles. |
| `crates/report` | PDF/Markdown/JSON statistics report. |
| `crates/cli` | The `histopo` binary: stage orchestration, pipelining, `combine`, RUN_SUMMARY, exit codes. |

Also: `configs/` (example config), `docs/specs/<crate>.md` (design spec and change notes per
stage), `docs/BACKLOG.md`, `scripts/`, `queries/`, `tests/fixtures/` (each under 1 MB,
synthetic or trimmed real).

---

## Development

```bash
source ~/.cargo/env
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release
```

- Tests never touch the network; network tests are `#[ignore]`. Tests that need GDAL assume
  it is installed.
- Always shell out to GDAL through `histopo_core::Gdal` (it sets `PROJ_DATA` and
  `PROJ_ONLY_BEST_DEFAULT`); never call GDAL tools without that environment.
- Bump `COLOR_VERSION` (`crates/core/src/color.rs`) whenever the colour recipe changes, so
  clips are rebuilt.
- Data never goes in the repo; it lives in `work_dir`.

---

## Known limitations

- **Seam bands:** the seam repair leaves a faint blurred band about 3–4 px (about 10 m) wide
  where lines cross the old neatline. It is visible only at full zoom.
- **Seam gaps:** a few dozen seams per state exceed the strict 1 px gap/overlap QA limit (up to
  about 5 px), which gives exit code 1. Nothing is missing in the image.
- **Real content stays:** sheets look darker green in dense forest, pink in urban areas and
  brown on dense contours. That is map content, not a colour error.
- **Edition dates:** "latest" means latest *available line-drawn topo*, so neighbouring quads
  can be decades apart. Each quad's edition year is in the footprints/frames attributes.
- **Scope:** only the 24k band and the `latest` epoch have been built at scale. The engine
  supports other bands and epochs (see `years.py` for why they're not complete yet).
- **USGS source errors:** the HTMC occasionally files a scan under the wrong quad. In Tennessee,
  `TN_Clifton_148996_1968` actually contains the Clinton quadrangle. The title-block and
  duplicate-content QA checks now catch this automatically: exclusions are kept in
  `<work>/catalog/content_check.json` (shared by every AOI) and the next edition is used. A scan
  whose title cannot be read and whose map lies outside every area built can still slip through.
- **Block edges at small scales:** fixed. `combine` adds internal overviews (`2..32`) to each
  cross-block seam patch and writes `<OverviewList resampling="average">...</OverviewList>` on the
  combined VRT so GDAL/MapServer read the block COGs' and patches' internal overviews directly
  (avoiding multi-GB `.vrt.ovr` pyramids; set `mosaic.combine_external_overviews = true` to
  materialize an external `<vrt>.ovr` file instead).
- **Platform:** developed and tested on macOS. Linux should work with GDAL + PROJ grids
  installed.

See also: [How-To-Use Guide](docs/how-to-use.md) · [CONUS Multi-Year Stackable Spec](docs/specs/conus_multiyear.md).

---

## Data sources and licence

- **USGS Historical Topographic Map Collection**: scans and metadata, public domain (U.S.
  Government work). <https://www.usgs.gov/programs/national-geospatial-program/historical-topographic-maps-preserving-past>
- **USGS 3DEP** and **NHD** (alignment checks only), **Census TIGERweb** (county polygons),
  **NOAA NADCON5** (via PROJ).
- **OpenStreetMap** basemap in the generated QGIS project, © OpenStreetMap contributors.

Code: MIT licence (see [`LICENSE`](LICENSE)).

# OpenTopoMosaic — In-Depth How-To-Use Guide

This guide walks through the complete workflow for building custom USGS Historical Topographic Map Collection (HTMC) mosaics—from visually selecting an area and narrowing edition years in the **Localhost Planner GUI**, to building single-county, statewide, or **CONUS-wide** mosaics and verifying quality.

---

## 1. Prerequisites & Setup

For full macOS/Linux dependency installation and troubleshooting instructions, see the **[Install & Building Guide](install-and-build.md)**.

1. **Build the release binary & run preflight checks:**
   ```bash
   source ~/.cargo/env
   cargo build --release
   ./scripts/doctor.sh
   ```
2. **Verify GDAL + PROJ NADCON5 grids:**
   `histopo` checks automatically on launch that NAD27 → NAD83 uses the NOAA NADCON5 grid (`us_noaa_nadcon5_nad27_nad83_1986_conus.tif`). On macOS, Homebrew GDAL (`/opt/homebrew/bin`) is preferred automatically over debug builds.
3. **Sync the HTMC catalog (one-time / monthly):**
   ```bash
   ./target/release/histopo catalog sync --config configs/putnam.toml
   ```
   This builds `~/histopo-work/catalog/htmc.sqlite` (~186,000+ HTMC rows with an R\*Tree spatial index). If you store `~/histopo-work` on an external drive (recommended for multi-state or CONUS builds), make `~/histopo-work` a symlink to that volume and ensure it is mounted.

---

## 2. Launching the Localhost Planner GUI

Start the local web GUI with one command:

```bash
./scripts/gui.sh
```

Options:
- `--port 8765` — change the listening port (default `8765`)
- `--work ~/histopo-work` — point to a custom work directory (defaults to `$HISTOPO_WORK` or `~/histopo-work`)
- `--no-open` — start the server without automatically opening a browser tab

The GUI runs purely on Python's standard library (`scripts/gui.py` + `scripts/gui.html`) and queries `htmc.sqlite` read-only in milliseconds.

![OpenTopoMosaic Planner GUI main view and Quad inspector](images/gui_main_inspector.png)

The sidebar is organised as four steps — **Area → Editions → Output → Review** — that you can switch between at any time (a green check marks each finished step). The action bar pinned to the bottom of the sidebar always shows the live estimate (quads, coverage, size, time) and the **Save config**, **Preview plan** and **Build mosaic** buttons. The drawer under the map holds the edition-year histogram and the **Quad inspector**; the **Edition year** legend toggles in the map's bottom-left corner.

Click **Help** in the sidebar header (or press `?`) at any time for an in-app quick reference:

![OpenTopoMosaic Planner Quick Help modal](images/gui_help.png)

---

## 3. Selecting Your Area of Interest (AOI)

In **1. Area of Interest**, choose any of six selection methods:

| Mode | Best For | How It Works |
|---|---|---|
| **Draw BBox** | Custom corridors, watersheds, metro regions | Click **Drag rectangle on map** and drag a box, or enter exact West/South/East/North coordinates and click **Apply coordinates**. |
| **Pick Quads** | Hand-picked clusters of 7.5′ quads | Query a BBox first, then click individual 7.5′ rectangles on the map to toggle them in or out. |
| **State** | Entire states | Pick any state in the catalog; fetches and caches its Census TIGERweb polygon under `<work>/regions/<state>.geojson` (with catalog-extent fallback) and lets you build the whole state as 1°×0.5° blocks directly from the GUI. |
| **County** | Single US counties | Enter a 5-digit Census FIPS GEOID (e.g. `47141` for Putnam County, TN) or a county name to fetch its boundary from Census TIGERweb. |
| **Entire Country** | Nationwide CONUS builds & year coverage audits | Selects all ~53,423 contiguous-US 7.5′ cells (48 states + DC). |
| **Saved GeoJSON** | Custom boundaries | Load any `.geojson` stored under `<work>/regions/`, or upload a `.geojson` file directly from your computer via **Choose File**. |

### Previewing the Entire Country (CONUS)

When you click **Country → Load entire country (CONUS)**, the backend computes exact nationwide cell counts, coverage percentages, disk estimates, and edition-year histograms across all ~135,587 eligible 7.5′ scans, while aggregating the map overlay into **1° × 0.5° blocks** (~1,800 rectangles) so the browser stays fast:

![Entire Country (CONUS) 1°×0.5° block preview in OpenTopoMosaic Planner](images/gui_conus.png)

- **Click any block** on the CONUS map to zoom directly into that 1° × 0.5° block's individual 7.5′ quads.
- Selecting CONUS automatically checks **Prune clips after mosaic** (`prune_clipped = true`) so intermediate warped GeoTIFFs are cleaned up after each block's COG is written.

---

## 4. Narrowing Editions & Inspecting Single Quads

On the **Editions** step, refine which historical edition wins each cell:

![Narrowing editions with Series window (1950–1959) and inspecting Cookeville West](images/gui_series_filter.png)

### Scale Band
- `24k`: 7.5′ × 7.5′ quadrangles (1:20,000–1:31,680; builds at Web-Mercator **z16**, `2.39 m/px`)
- `62k`: 15′ × 15′ quadrangles (1:48,000–1:63,360)
- `100k`: 30′ × 60′ / 30′ × 30′ sheets
- `250k`: 1° × 2° sheets

### Edition Rules
- **Latest edition:** Newest `date_on_map` per cell (ties break toward Woodland green plate → `Standard` print release → newest `imprint_year` → highest `scan_id`).
- **Earliest edition:** Oldest `date_on_map` per cell.
- **Nearest Year (`year` + `bias`):** Picks the edition closest to a target year across either `date_on_map` (base) or `imprint_year` (photorevised/reprint), breaking equal-distance ties in favor of the base year, with an optional directional bias (`-1.0..=1.0`) to favor older vs. newer editions (`rule = "nearest"`).
- **Series window (`from–to`):** Picks the latest edition dated within `[from, to]`; cells with no edition inside the window fall back to the edition closest in age (ties break toward the newer edition).
- **Strict decade:** Only accepts editions dated inside `[decade, decade + 9]`.
- **Exact Edition (map year + imprint):** Matches specific `date_on_map` and/or `imprint_year` values—for example, selecting all `1983` revised/imprinted printings of a `1954` topographic map (`Map year = 1954`, `Imprint year = 1983`). Generates `rule = "edition"` in TOML.
- **Every Edition Dataset (per year type):** Enumerates *every* edition and revision combination present in your AOI (`editions_dataset.{json,csv}`), grouped by:
  - `Map Year + Imprint` (e.g. `ed_1954_imp1983` — keeps `1954` map / `1983` revision separate from `1954` map / `1956` printing)
  - `Map Year` (groups by `date_on_map`)
  - `Imprint / Revision Year` (groups by `imprint_year`)
  Toggle individual layers in the checklist (or **All** / **None**), click **Download CSV** / **Download JSON** to export the full dataset inventory for your area, or click **Save TOML + AOI** to emit a multi-epoch `histopo` config + `editions_dataset.{json,csv}` where each year type builds its own COG mosaic and QGIS layer while sharing downloaded raw scans and clipped tiles.
- **Custom year priority:** Enter a comma-separated list of years (or click bars in the bottom **Edition Years in AOI** histogram) to define an exact priority stack where earlier years in your list win first. Clicking **Save TOML + AOI** pins those exact winners in `overrides.toml`.

### Filters & Per-Quad Overrides
- **Exclude Orthophoto / Planimetric** (recommended default): Drops aerial-photo (`OrthophotoQuad`, `OrthophotoMap`) and contour-less (`Planimetric`) sheets so only line-drawn topographic maps are selected.
- **Standard release only:** Excludes `Advance` editions.
- **Woodland-tagged editions only:** Restricts selection to scans tagged with the green woodland plate.
- **Min / Max Year Filter:** Hard year clamp before ranking.
- **Quad inspector (drawer under the map, right):** Click any 7.5′ quad on the map to see every available edition (`date_on_map`, `imprint_year`, `datum`, `variations`). Click **Pin** to force a specific `scan_id` (`[[force_edition]]`), or **Ban** to exclude it (`blacklist`).

---

## 5. Choosing an Output Directory, Estimating Time & Running Builds

On the **Output** step (the run buttons live in the action bar at the bottom of the sidebar):

1. **(Optional) Output / Work Directory:** Enter any output path and click **Apply** (or click **Browse…** on macOS). Shared downloads remain linked to `<catalog_work>/catalog/htmc.sqlite`, and the action bar's **Est. time** updates dynamically based on how many selected scans are already cached in `<work>/cache/downloads/`.
2. Set **AOI Name** (e.g. `putnam_50s` or `conus`) and **GEOID** (`00000` for custom polygons/BBoxes, 5-digit FIPS for counties, `CONUS` for countrywide).
3. Click **Save config**. This writes:
   - `configs/<aoi_name>.toml` — validated `histopo` config
   - `<work>/<aoi_name>/aoi.geojson` — exact polygon / BBox / selected-cells MultiPolygon
   - `<work>/<aoi_name>/overrides.toml` — your pinned `[[force_edition]]` and `blacklist` choices
   - `<work>/<aoi_name>/editions_dataset.{json,csv}` and `reports/pdf/editions_dataset_report.pdf`

### Running Small, State, or Countrywide (CONUS) Builds
- **Single AOIs (BBox, Quads, County, GeoJSON):** Click **Preview plan** to inspect selected quads without downloading GeoTIFFs, or **Build mosaic** to run fetch, clip, QA, seam matching, COG export, and PDF reports live in the browser (use **Clean & dedupe storage** on the Output step to consolidate legacy downloads and drop scratch clips, or **Stop running job** to cancel). Use **Copy CLI** (Output step → Command line) to paste commands into a terminal.
- **States & Entire Country (CONUS):** Check **Use block runner** on the Output step to switch the buttons to **Plan blocks** and **Build in blocks**, or run from the CLI:

```bash
# Single state (example: Tennessee 1950s series)
python3 scripts/blocks.py --state Tennessee --name tn50s --template configs/tn_1950s.toml --prune

# Entire contiguous United States (CONUS)
python3 scripts/blocks.py --state CONUS --name conus --template configs/conus.toml --prune
```

`blocks.py` freezes a copy of `target/release/histopo` under `<work>/blocks/<name>/bin/`, supports concurrent `--jobs N` execution and fast batched `--plan-only` selection (`histopo plan-blocks --fast`; pass `--full-plan` for remote OCR), tracks block disk usage incrementally in `<work>/blocks/<name>/sizes.json`, enforces `--min-free-gb` (default `50 GB`) and `--budget-gb`, and automatically runs `histopo combine` at the end. You can also export ready-to-host tile archives or a deployable web viewer via `./target/release/histopo export --config <cfg> --format pmtiles [--all]` or `--format web`.

---

## 6. Inspecting Outputs, Fixing Edge Cases & Benchmarking

- **Open in QGIS:** Open `<work>/<aoi>/histopo_<aoi>.qgs` in QGIS (`histopo` generates scale-visible mosaic layers, footprints, and an OSM basemap).
- **Review Per-Tool PDF Reports:** Check `<work>/<aoi>/histopo_<aoi>_report.pdf` (master run report), `<work>/catalog/reports/catalog_report.pdf`, and `<work>/<aoi>/reports/pdf/<tool>_report.pdf` (generated automatically for `catalog`, `plan`, `fetch`, `clip`, `qa`, `mosaic`, `publish`, `combine`, `clean`, `blocks.py`, `years.py`, `align_check.py`, `bench_compare.py`, `merge_plans.py`, and GUI `editions_dataset_report.pdf`).
- **Reclaim Disk Space / Deduplicate Downloads:** Run `./target/release/histopo clean --config configs/<aoi>.toml --all-aois --prune-clipped --drop-ovr --dry-run` (omit `--dry-run` to execute) to consolidate legacy per-AOI `downloads/` into shared `<work>/cache/downloads/`, prune clipped tiles, and drop redundant `.vrt.ovr` pyramids.
- **Handle Catalog Datum Typos:** If a scan fails `clip` for a CRS mismatch (e.g. catalog says `NAD83` but GeoTIFF header says `NAD27`), `histopo run` automatically excludes it for that pass and falls back to the next edition. To keep that specific scan instead, add a `[[force_datum]]` entry to `<work>/<aoi>/overrides.toml`:
  ```toml
  [[force_datum]]
  scan_id = 313661
  datum = "NAD27"
  ```
- **Compare Before/After Optimization Runs:**
  ```bash
  python3 scripts/bench_compare.py ~/histopo-work/baseline_block ~/histopo-work/candidate_block
  ```
  This compares wall time, GDAL subprocess count, QA collar/offset pass rates, and seam residue/color steps so optimizations never degrade output quality.
- **Export Static PMTiles / MBTiles, Merge Multiple States & Auto-Apply Alignment:**
  ```bash
  ./target/release/histopo export --config configs/maine.toml --format pmtiles
  ./target/release/histopo merge --config configs/new_england.toml --states configs/maine.toml configs/vermont.toml
  python3 scripts/align_check.py --config configs/putnam.toml --write-overrides
  ```
- **Inspect Built Outputs & Triage Quarantine in the GUI:** The **Review** step lets you overlay built COGs directly onto the Leaflet map, open every PDF report in a click, resolve quarantined scans (`qa_accept`, `Force NAD27`, `Ban`), export PMTiles v3, run 3DEP/NHD alignment checks/overrides, and compare benchmarks.
- **Serve on the Web:** Point `OpenTopoMosaicWeb` (`make data && make dev`) at `~/histopo-work` to serve WMS 1.3.0, WMTS 1.0.0, XYZ tiles, custom PDF/GeoTIFF exports, and the browser explorer. For the CONUS multi-year arbitrary-stacking architecture, see [docs/specs/conus_multiyear.md](specs/conus_multiyear.md).

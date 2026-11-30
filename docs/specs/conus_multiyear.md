# Spec: CONUS Multi-Year Stackable Quad Blocks

Goal: Produce self-contained 7.5′ quad blocks across the entire United States for **every available map year**, such that any subset or priority ordering of years can be stacked on demand to create a seamless WMS/WMTS/XYZ layer or custom mosaic without re-clipping or rebuilding full-country overview pyramids.

## 1. Catalog Scale & Why Per-Year Mosaics Do Not Scale

Measured from `catalog/htmc.sqlite` (2026-11-30):

- **137,741** dated 7.5′ scans (`186,059` total HTMC scans across all scales)
- **53,856** distinct 7.5′ cells (~2.56 editions/cell on average)
- **103** distinct `date_on_map` years (`1900–2006`; `126` across all scales)
- Even the peak single year (`1967`, `5,075` scans) covers only **~9.4%** of CONUS cells.

Running `blocks.py` + `combine` separately per year would:
1. Re-download/re-clip shared scans across overlapping epoch/year queries.
2. Build redundant `.vrt.ovr` external pyramids (`combine` on Arizona's 1,958 sheets took `4,400 s` and wrote `26.3 GB` for `.vrt.ovr` vs `29.6 GB` for the block COGs).
3. Break neighbor-coupled seam patches (`seams.rs`), because in a custom stack a 1955 quad can border a 1954 quad in one map and a 1982 quad in another.

## 2. Canonical Per-Scan Quad Store

Decouple **quad production** (once per `scan_id`) from **layer/stack composition** (instant, per query or saved map).

### Storage layout under `work_dir`

```text
<work>/
  catalog/
    htmc.sqlite
    content_check.json
    woodland.json
  quads/
    <block_id>/              # 1° x 0.5° grid cell, e.g. w08600_3600 (~1,800 blocks CONUS)
      <year>/
        <scan_id>.tif        # z16 GoogleMapsCompatible JPEG q85 COG + internal mask + overviews
        <scan_id>.json       # CanonicalQuad sidecar (hashes, extent, QA, color, grid metadata)
  quad_overviews/
    <block_id>/
      <scan_id>.webp         # Pre-downsampled z11-equivalent (~320x380 px, ~35-50 KB) for z0-z10
  quads_index.parquet        # National spatial + year + quality index (~137,741 rows, ~20 MB)
```

### Space budget (CONUS, all 137,741 7.5′ scans)
- Observed AZ average: `~13.6 MB/quad` (`436.7 MB` for 32 JPEG q85 COGs with internal overviews).
- **Full-resolution COGs (`z12–z16`):** `137,741 × 13.6 MB` ≈ **1.87 TB** (fits on a 4 TB local SSD/HDD or cloud object store).
- **Low-zoom overview cache (`z0–z11`):** `137,741 × ~45 KB` ≈ **6.2 GB** (fits on internal NVMe SSD or in tile-server memory).
- Raw GeoTIFF downloads (`~1.06 TB` total) are pruned immediately after each quad passes `clip` + `qa` + `grid`.

### Self-contained per-quad processing
Every canonical quad is processed **once** through:
1. `fetch` → `title_check` (on the local file before clip) → `clip` (distortion GCPs + fixed USGS color targets + NADCON5 → EPSG:3857 at band zoom).
2. `qa` (collar, footprint offset, CRS) — if quarantined, auto-record in `content_check` / quarantine and fall back cleanly when selecting stacks.
3. Per-sheet UTM grid removal (`grid.rs`) baked directly into the quad's COG before encoding.
4. **Per-quad neatline edge cleanup (neighbor-independent):** instead of pairwise neighbor seam patches, clean/feather the outer `1–2 px` printed neatline inward along each quad's own alpha boundary so any two years adjoin cleanly regardless of stack order.

## 3. National Index (`quads_index.parquet`)

Columns per canonical quad:
- Identity & geometry: `scan_id` (uint64), `cell_id` (str, `"{lon_w:.3f},{lat_s:.3f}"`), `block_id` (str), `geometry` (WKB neatline polygon in EPSG:4326), `extent_3857` (`[minx, miny, maxx, maxy]`)
- Edition metadata: `map_name`, `state`, `year` (`date_on_map`), `imprint_year`, `scale`, `print_release`, `variations`, `has_woodland` (bool), `datum_cat`, `datum_file`, `geotiff_url`
- Serving & quality: `cog_relpath`, `overview_relpath`, `zoom` (uint8), `qa_passed` (bool), `offset_px` (float), `grid_removed` (bool), `color_version`, `clip_version`

## 4. Arbitrary-Order Stacking Semantics

Because every 7.5′ quad is opaque inside its neatline, **never render 103 stacked raster layers bottom-to-top**. Instead:

1. **Resolve one winning `scan_id` per 7.5′ cell first** given a stack specification:
   - Explicit ordered year list: e.g. `[1955, 1954, 1956, ...]` (first matching valid edition wins)
   - Window / series rule: e.g. `[from..to]` newest inside window, else nearest in age
   - As-of rule: newest edition `<= Y`
   - Optional filters: `woodland_only`, `exclude_variations`, `qa_passed = true`
2. **Materialize or render only the ~53,856 (or viewport) winners:**
   - **Static named WMS / export:** emit a GDAL VRT or MapServer `TILEINDEX` GeoPackage/FlatGeobuf pointing directly at the winning COGs (takes `< 5 s`, zero pixel re-encoding).
   - **Dynamic "any order" web/WMS:** use `quad_overviews/` for `z0–z10` and direct internal-overview reads from the winning `quads/` COGs for `z11–z16`. See `OpenTopoMosaicWeb/docs/multiyear-stacking.md`.

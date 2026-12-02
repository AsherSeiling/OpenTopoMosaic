# Spec: histopo-mosaic

Per published (epoch, band): gdalbuildvrt over clipped sheets (plan order, bottom→top), then a
Cloud Optimized GeoTIFF.

## Public API
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerMosaic {
    pub epoch: String, pub band: String,
    pub status: String,         // "built" | "reused" | "skipped_policy" | "empty"
    pub sheets_used: Vec<u64>,
    pub sheets_dropped: Vec<u64>,   // quarantined or no sidecar
    pub vrt: Option<String>, pub cog: Option<String>,
    pub zoom: Option<u8>, pub bytes: u64, pub seconds: f64, pub hash: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MosaicReport { pub layers: Vec<LayerMosaic>, pub built: usize, pub reused: usize, pub seconds: f64 }

pub fn run_mosaic(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, resume: bool) -> Result<MosaicReport>;
/// Build one layer from an explicit ordered list of clipped sheets (exposed for tests).
pub fn build_layer(gdal: &Gdal, cfg: &Config, layout: &Layout, epoch: &str, band: &str,
                   sheets: &[ClippedSheet]) -> Result<(PathBuf /*vrt*/, PathBuf /*cog*/)>;
```

## Behaviour
- For each plan layer in order: publish=false → "skipped_policy" and DELETE any stale
  `layout.cog_path(epoch, band)` from an earlier run. Sources: `layer.sheets` in order, dropping
  ids in `Quarantine::load(layout)` and ids without a sidecar (`layout.clipped_meta`) or file.
  No sources → "empty" (delete stale COG).
- All sources must share one zoom (same band) — else Err.
- hash = core::hash::hash_json of (MOSAIC_VERSION=1, epoch, band, [(id, sidecar.hash, zoom)],
  jpeg_quality). Stored in `<cog>.json` sidecar ({hash}). resume && sidecar hash matches && COG
  exists → "reused".
- VRT: write source paths (one per line, order = bottom→top; gdalbuildvrt draws later files on
  top) to `<vrt_dir>/<epoch>_<band>.txt`; `gdalbuildvrt -q -overwrite -input_file_list LIST
  -tr R R -tap -r nearest VRT` (R = zoom_res(zoom)). Alpha band is carried through.
- COG: `gdal_translate -q -of COG -co TILING_SCHEME=GoogleMapsCompatible -co ZOOM_LEVEL=<zoom>
  -co COMPRESS=JPEG -co QUALITY=<jpeg_quality> -co RESAMPLING=NEAREST
  -co OVERVIEW_RESAMPLING=AVERAGE -co NUM_THREADS=ALL_CPUS -co BIGTIFF=IF_SAFER VRT <cog>.tmp.tif`
  then rename to `layout.cog_path`. core::Gdal already sets GDAL_TIFF_INTERNAL_MASK=YES.
  Required result (verify in tests with gdalinfo -json and fix options if GDAL differs):
  3 bands RGB, `COMPRESSION=YCbCr JPEG` in IMAGE_STRUCTURE metadata (if the COG driver doesn't
  pick YCbCr by itself, pass the option your GDAL version supports — check
  `gdalinfo --format COG`), per-dataset internal mask (mask flags PER_DATASET, from the alpha
  band — COG+JPEG converts alpha to mask), overviews present, LAYOUT=COG, EPSG:3857.
- Report bytes = COG size, seconds per layer.

## Tests
- Make two clipped fixture sheets inside the test (gdalwarp through core::Gdal, same command as
  clip spec with zoom 11 on tests/fixtures/sheet_a_nad27.tif and sheet_b_nad27.tif, write
  ClippedSheet sidecars by hand), build_layer → COG exists; gdalinfo -json shows 3 bands,
  YCbCr JPEG, mask PER_DATASET, ≥1 overview, CRS 3857, pixel size zoom_res(11), and the COG
  spans both sheets' extents.
- run_mosaic with a Plan where one layer is publish=false → "skipped_policy", stale COG file
  deleted; quarantined sheet dropped; resume → "reused".


## Pruning (added)
Sources may be pruned sidecars (tif deleted); they count toward the layer hash, so an unchanged
layer is "reused". A layer that must be rebuilt with pruned sources gets status "needs_restore"
(old COG kept) and its ids go to `MosaicReport.needs_restore`. `prune_clipped(layout, report)`
deletes tifs of sheets used by built/reused layers, sets `pruned`, removes their VRTs.
Test: prune_then_reuse_or_restore.

## Added: colour matching (`[mosaic.color]`)
- Config: `enabled` (default true), optional fixed `paper` / `ink` RGB targets.
- `color::sample`: gdal_translate the clipped sheet to ENVI (BSQ forced), nearest, long side
  1536 px; keep fully opaque pixels.
- `color::measure`: 16-level 3-D histogram, peaks >= 2% of pixels. Paper = brightest
  paper-like peak (chroma < 70 and not pale green: g-r > 10 && g-b > 40), mean-shift refined
  (r=20). If no peak qualifies (grainy scans with no 2% bin, strongly yellowed paper): median
  of the brightest 5% of pixels, refined, accepted at chroma < 90 if not pale green. No
  anchors (sheet unchanged) if neither works or luminance < 140. Ink = mean of darkest 1%. Tint =
  largest woodland peak (g-b > 40, g >= r-15, away from paper), refined (r=16).
- `color::target`: channel-wise median of all sheets' anchors (fixed overrides win).
- Water = modal (5-bit bins) colour of pixels with b-r > 20, g-r > 20, lum > 170 (light fill only), if >= 0.1%.
- `color::matrix` (COLOR_VERSION 10): (1) base = per-channel gain/offset mapping paper and
  ink exactly (gain clamped 0.6..1.8, paper-ink spread >= 30); (2) full affine 3x3 + offset,
  weighted ridge least squares (ridge 0.02 on 0..1 colour, prior = the base) over paper 8,
  tint 3 (target blended by `tint_strength`), water 2, ink 1; tint/water anchors within 35 RGB
  of the sheet's paper are dropped (near-paper "water" forced 2x gains and pink/purple casts
  in v7); target shifts capped at 70; (3) if the fit moves any of 10 typical map colours
  (browns, reds, pink, purple, greys, orange, tan, blue, magenta) more than 80 levels beyond
  the base, it is blended back towards the base until it does not. Cross-channel terms fix
  hue casts (yellowed 1950 "file copy" scans). None when near identity.
- Applied as a per-sheet VRT (`vrt/color_<epoch>_<band>/<id>.vrt`): bands 1-3 become
  `VRTDerivedRasterBand`s, PixelFunctionType `sum` over three `ComplexSource`s with
  ScaleRatio (and ScaleOffset on the first), SourceTransferType Float32, Byte output; alpha
  untouched. For the COG the VRTs are rendered to ZSTD tifs in parallel (deleted after).
- Layer hash includes `COLOR_VERSION` and the colour config; MOSAIC_VERSION = 2.
- Report: `reports/color_<epoch>_<band>.json` (anchors, matrix, target per sheet); the PDF
  report shows sheets adjusted and the targets.

## Added: seams (`seams.rs`, MOSAIC_VERSION 6)
- `seams::find`: shared neatline edges of adjacent frames (EPSG:3857, vertical/horizontal).
- Per seam, read a +-24 px strip of the layer VRT; per 256-px segment find the dark line
  (darkest column within +-4 px, core = dark columns, max +-4); interpolate the core from
  2 px beyond each side (`mosaic.seam_fix_px`); write a GTiff patch with alpha and put it on
  top in the gdalbuildvrt list.
- Measured per seam: residue before/after (mean, worst segment), gap rows, colour step, line
  offset -> `reports/seams_<epoch>_<band>.json` and the seams shapefile.
- Timing per layer: `reports/timing_<epoch>_<band>.json` {color_s, seams_s, cog_s}.
- `pruned_needed()` runs before fetch, so pruned sheets of stale layers are fetched in the
  same pass (no separate restore pass).

## Added: grid-line removal (`grid.rs`, GRID_VERSION 3, `mosaic.remove_grid`, default on)
- Expected 1000 m UTM lines per sheet (map datum, zone of sheet centre: NAD27 -> 267zz,
  NAD83 -> 269zz), one gdaltransform call per sheet, as pixel polylines.
- Per line: read only a strip along it; per 256-px segment pick the offset (+-14 px) with the
  most contrast (track pixel vs 4..8 px each side); hit if >= 10; line found if >= 60% of
  segments hit at a steady offset (median +-2); sheet treated only if >= 50% of its lines are
  found (Putnam: 2 of 16 sheets, 0 false positives).
- Repair: line pixels = darker copy of the background colour (black ink over woodland reads
  dark green; tolerance 45/channel), core <= +-2 px plus one fringe px; filled from 2 px beyond
  each side, edge-directed (slanted pairs whose ends are matching feature pixels win), so
  oblique contours/roads cross intact; other colours on the line are never touched.
- Patches (alpha where replaced) sit on top of their sheet in the layer VRT, before seams.
  Report `reports/grid_<epoch>_<band>.json` (lines expected/found, contrast before/after).

## Added: seam feature jog (MOSAIC_VERSION 7)
Per seam, the high-passed luminance profiles 5-7 px each side of the line are correlated per
512-px segment over shifts +-16 px; confident segments (r >= 0.5, interior peak, real
features on both sides) give `jog_px` (median), `jog_segments`, `jog_corr`; in the seams
shapefile as jog_px / jog_segs / jog_corr. Measurement only.

## Added: combine (`combine.rs`, `histopo combine --blocks <configs>`)
VRT (-addalpha) over the block COGs; seams between sheets of different blocks are processed
on it and their patches (3 bands + internal mask, with internal overviews `2..32`) are listed on top. Reports
`reports/seams_<e>_<b>.json`, `reports/combine.json`; publish merges frames/quads_all/seams
shapefiles and footprints and writes one .qgs.

## Colour (v8)
Mosaic no longer colour-matches: sheets arrive corrected from clip. `color_inputs` only writes
`reports/color_<epoch>_<band>.json` from the sidecars.

## Added: combined-VRT overviews (`combine.rs`, `OVR_VERSION` 2)
By default (`mosaic.combine_external_overviews = false`), `combine` builds internal overviews on each
cross-block seam patch, removes any stale `<vrt>.ovr`, and writes `<OverviewList resampling="average">2 4 ... N</OverviewList>`
into the combined VRT so GDAL/MapServer read each block COG's and patch's internal overviews directly
(avoiding multi-GB `<vrt>.ovr` pyramids). When `mosaic.combine_external_overviews = true`, `combine`
runs `gdaladdo -ro -r average` with JPEG (`mosaic.jpeg_quality`) for factors `2..N` into `<vrt>.ovr`.

## Added: seam bridging, slant-aware blend, paper feathering & batched transforms (`MOSAIC_VERSION` 9)
- `seams.rs`: uses `CHUNK = 128` for curved/slanted neatlines, bridges transparent collar gaps up to `MAX_BRIDGE = 8 px` outward to the nearest opaque anchors instead of skipping gap rows, uses slant-aware linear blending (`k in -2..=2`) to keep diagonal crossing contours/roads sharp, and applies a luminance-weighted local paper-step feather (`FEATHER_W = 16 px`, delta clamped `±14` RGB) only when both sides are near-paper (`lum > 175`, chroma `< 55`, step `3..=45`) so black ink and woodland edges remain untouched.
- `seams::locate` batches all seam endpoints per unique geographic EPSG (1–2 `gdaltransform` calls instead of 2 per seam); `process_with(..., internal_mask=true)` writes masked seam patches directly in one `gdal_translate` pass for `combine`.

## Added: native seam patches, 24-px surface feathering & grid-in-clip reuse (`MOSAIC_VERSION` 12)
- `seams.rs`: expanded seam read strip to `HALF = 32` and local surface-step feathering to `FEATHER_W = 24` px (matching surface class per segment across paper, woodland, and water); non-combine patches (`!internal_mask`) are encoded directly as georeferenced RGBA GeoTIFFs via `histopo_core::raster::write_rgba_bsq_geotiff` instead of ENVI + `gdal_translate`.
- `grid.rs` moved to `crates/core/src/grid.rs` (`GRID_VERSION = 3`): when `ClippedSheet.grid` already matches (`version == GRID_VERSION` and `allow_red == cfg.mosaic.remove_red_grid`), `mosaic` reuses the precomputed report directly (~`0 ms` `grid_s`, no `FullRgba` ZSTD decode and no grid patch TIFFs) while preserving seam `direct_sources`.
- `run_mosaic`, `combine`, and `export --all` process independent `(epoch, band)` layers concurrently with `rayon`; `vrt_size_and_gt` reads `.vrt` XML directly (`quick-xml`) instead of spawning `gdalinfo`; and `pmtiles::mbtiles_to_pmtiles` streams deduplicated tile blobs through a temp spool file instead of buffering all tiles in RAM.

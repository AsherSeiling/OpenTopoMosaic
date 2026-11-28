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
- `color::measure`: 16-level 3-D histogram, peaks >= 2% of pixels. Paper = brightest peak,
  mean-shift refined (r=20); rejected if luminance < 140. Ink = mean of darkest 1%. Tint =
  largest woodland peak (g-b > 40, g >= r-15, away from paper), refined (r=16).
- `color::target`: channel-wise median of all sheets' anchors (fixed overrides win).
- `color::curves`: per channel piecewise linear (0,0)-(ink)-(tint)-(paper)-(255, ..);
  shifts capped at 70; tint point only if strictly between ink and paper; monotonic.
- Applied as a per-sheet VRT (`vrt/color_<epoch>_<band>/<id>.vrt`, `<ComplexSource><LUT>`
  on bands 1-3, alpha untouched). For the COG the VRTs are rendered to ZSTD tifs in parallel
  (deleted after); the kept layer VRT references the LUT VRTs.
- Layer hash includes `COLOR_VERSION` and the colour config; MOSAIC_VERSION = 2.
- Report: `reports/color_<epoch>_<band>.json` (anchors, curves, target per sheet); the PDF
  report shows sheets adjusted and the targets.

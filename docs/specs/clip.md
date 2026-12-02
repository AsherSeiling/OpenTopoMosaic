# Spec: histopo-clip

One gdalwarp per sheet: neatline cutline (from catalog corners, in the map's own datum,
densified) → EPSG:3857 at the band's web zoom resolution, lossless ZSTD GeoTIFF with alpha.

## Verified facts (Putnam samples, 2026-11-27)
- HTMC GeoTIFFs: 3-band RGB Byte, YCbCr JPEG, 512x512 tiles, no nodata, full sheet scan WITH
  collar. CRS = custom NAD27 polyconic ("unnamed" PROJCRS, BASEGEOGCRS NAD27) centred on the
  quad. 300 dpi: pixel = scale*0.0254/300 → 24k 2.032 m, 62.5k 5.29, 100k 8.47, 125k 10.58,
  250k 21.17 m (ground). Catalog datum "NAD"/"Unstated" files are NAD27 too.
- Neatline = catalog westbc/eastbc/southbc/northbc (graticule lines, so a densified lon/lat
  rectangle in the map datum is exact). Test warp of Baxter (143684) with this cutline at
  z15 res (4.777 m) → clean edge, no collar.
- `PROJ_ONLY_BEST_DEFAULT=YES` (set by core::Gdal) makes a missing NADCON grid a hard error.

## Public API
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandRes { pub zoom: u8, pub res: f64, pub native_median: f64, pub samples: usize }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetClipRecord {
    pub scan_id: u64, pub band: String,
    pub status: String,          // "done" | "reused" | "quarantined" | "missing_source" | "error"
    pub check: Option<String>,   // for quarantined: "crs" | "no_crs" | "warp"
    pub error: Option<String>,
    pub seconds: f64, pub raw_mb: f64, pub out_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipReport {
    pub band_res: BTreeMap<String, BandRes>,
    pub sheets: Vec<SheetClipRecord>,
    pub done: usize, pub reused: usize, pub quarantined: usize, pub missing: usize, pub errors: usize,
    pub seconds: f64,
}

/// Native pixel size of a source GeoTIFF converted to EPSG:3857 metres at the sheet centre
/// latitude (geom::ground_to_3857). Projected CRS: |geoTransform[1]| metres (check linear unit
/// is metre; for US survey feet multiply by 1200/3937). Geographic CRS: deg * 111320 * cos(lat).
pub fn probe_native_res(gdal: &Gdal, src: &Path, sheet: &Sheet) -> Result<(f64, Datum)>;

/// Hash of everything that determines the output except the zoom (see "Reuse").
pub fn input_hash(sheet: &Sheet, band: &str, cfg: &ClipConfig, shift: Option<Shift>) -> String;

/// Sheets in the plan that need their raw GeoTIFF (no reusable clipped output).
/// With resume=false every non-quarantined plan sheet needs its source.
pub fn needs_source(cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides, resume: bool) -> Vec<u64>;

/// Clip all plan sheets (skipping ones already quarantined by an earlier stage other than
/// "clip"). Updates Quarantine (clear_stage("clip") then add), writes sidecars, deletes raw
/// downloads after successful clip unless cfg.fetch.keep_downloads. Does NOT write reports/clip.json
/// (the CLI does).
pub fn run_clip(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides, resume: bool) -> Result<ClipReport>;
```

## Algorithm (run_clip)
1. For each plan sheet (band from `plan.sheet_band`): src = `layout.download_path(id)`.
2. Probe phase (rayon): for every sheet whose src exists → `probe_native_res` + file datum.
   Band zoom: median of native values for that band, merged with `native_res_3857` from existing
   sidecars of that band; `geom::pick_zoom(median, cfg.clip.upsample_tolerance)`. If a band has
   no sample at all, fall back to the zoom stored in `layout.report("band_res")` if any; else all
   its sheets are "missing_source". Persist band_res to `layout.report("band_res")`
   (core::report::write_json) every run.
3. Per sheet (rayon pool with `cfg.clip.jobs` threads):
   - Reuse: if resume && sidecar exists && sidecar.hash == input_hash && sidecar.zoom == band zoom
     && output file exists → "reused" (src not needed). If resume=false, always redo when src exists.
   - Missing src and not reusable → "missing_source" (not a quarantine).
   - CRS check: file datum (from probe; `Datum::from_wkt` on gdalinfo -json
     `coordinateSystem.wkt`) must equal `sheet.catalog_datum()`. No CRS → quarantine check
     "no_crs"; mismatch → quarantine check "crs" with reason "file NAD83, catalog NAD27 (datum
     string 'X')". Catalog Datum::Other → quarantine "crs".
   - Paletted source (band 1 has a color table) → first `gdal_translate -of VRT -expand rgb`.
   - Shift override (`overrides.shift_for(id)`): `gdal_translate -of VRT -a_ullr` with the source
     corners + (dx, dy) in source CRS units; warp that VRT instead.
   - Cutline: `geom::cutline_geojson(&sheet.bounds, &datum, cfg.clip.densify)` written to
     `layout.scratch_dir()/<id>_cut.geojson`.
   - Warp (single call), output to `<final>.tmp.tif`, then rename to `layout.clipped_path`:
     `gdalwarp -overwrite -q -of GTiff -cutline CUT -crop_to_cutline -t_srs EPSG:3857 -tr R R -tap
      -r <cfg.clip.resampling> -dstalpha -multi -wo NUM_THREADS=<threads_per_job>
      -co COMPRESS=ZSTD -co PREDICTOR=2 -co TILED=YES -co BIGTIFF=IF_SAFER SRC TMP`
     (R = geom::zoom_res(zoom)). Warp failure → quarantine check "warp" with stderr tail.
   - Read back with gdalinfo -json: size, geoTransform → extent [minx,miny,maxx,maxy].
   - Write sidecar `ClippedSheet` (core::model) JSON via core::report::write_json.
   - Delete src if !keep_downloads (also for quarantined sheets, after writing a 512 px wide
     thumbnail PNG of the raw sheet to `layout.quarantine_dir()/<id>.png`).
   - Remove scratch files for the sheet.
4. Counters + per-sheet seconds/raw_mb/out_mb in the report.

## Parallelism and scratch (config `[clip]`)
- `jobs` / `threads_per_job`: 0 or unset = auto (`core::sys::auto_clip`): jobs = performance cores
  (`hw.perflevel0.physicalcpu`, else logical CPUs), min 2, capped at RAM/4 GiB; threads_per_job =
  logical CPUs / jobs (min 1). Auto also sets `-wm` and `--config GDAL_CACHEMAX` to a quarter of
  a job's share of 50% RAM each (wm 64..1024 MiB, cache 512..2048 MiB). M3 / 16 GB: 4 jobs x 2
  threads, wm 512, cache 512. Explicit `jobs` keeps GDAL defaults unless `warp_memory_mb` /
  `cache_mb` are set; explicit values are never altered.
- `scratch_dir` (env `HISTOPO_SCRATCH` wins): where the uncompressed `<pid>-<seq>-<id>.raw.tmp.tif`
  goes. Unset: system temp dir if the work dir is on another device and temp free space exceeds
  `jobs x 2 GB + 4 GB`, else beside the clipped output. Always removed after the sheet; stale
  files >24 h are purged on first use. Chosen location is logged once per run.
- Intermediate clipped tiles use ZSTD level `raster::CLIP_TILE_ZSTD_LEVEL` (1; lossless).

## Reuse hash
`input_hash` = core::hash::hash_json of (CLIP_VERSION const = 1, scan_id, band, bounds, catalog
datum string, densify, resampling, shift).

## Tests (fixtures: tests/fixtures/sheet_*.tif — 60 m/px synthetic NAD27 polyconic, white
collar, green interior, black neatline exactly on cell -85.75..-85.625 x 36.125..36.25 for "a",
-85.625..-85.5 for "b")
- probe_native_res(sheet_a) ≈ 60/cos(36.1875°) ≈ 74.3 m, datum Nad27.
- run_clip on a tempdir Layout with a hand-built Plan (sheets a and b in band "24k", copy
  fixtures to download paths; keep_downloads=false): both "done", zoom = pick_zoom(74.3)=11,
  sidecars written, raw deleted, outputs are EPSG:3857 4-band (RGBA), pixel size = zoom_res(11),
  origin aligned to the tile grid (|minx / res - round(minx/res)| < 1e-6).
- Collar removed: in the output, no row/col fully inside alpha>0 at the edges is pure white
  (sample outer valid pixels: mostly green or black, not 255,255,255).
- sheet_a_nad83.tif with a catalog datum "NAD27" → quarantined check "crs", thumbnail written.
- resume=true second run → "reused", no gdalwarp call (outputs' mtime unchanged).
- input_hash changes with shift; needs_source respects reuse.


## Streaming + pruning (added)
`run_clip_streaming(.., arrivals: Option<Arrivals { expected, rx, release }>)`: sheets not in
`expected` are clipped immediately; expected ones when `(id, true)` arrives (`(id, false)` = failed
download: no record, caller quarantines). Band zoom is decided before any clip: local probes +
sidecars, else `probe_url` (gdalinfo on /vsicurl/<url>, ≤5 evenly spread sheets), else previous
band_res.json, else the band waits for all its downloads. band_res.json reports the zoom used and
the median of all natives (warns if they disagree). `resampling = "auto"`: bilinear when
target/native ≤ 1.2, else average. A sidecar with `pruned: true` and a matching hash is reusable
(no source needed). Tests: streaming_arrivals, pruned_sidecar_is_reused.

## Colour and distortion (v2)
Before the warp: distortion correction (neatline GCPs -> `-order N` polynomial) and colour
correction to the fixed USGS standard (white balance -> woodland hue -> brightness curve) as
VRTs over the source. See `crates/core/src/{color,distortion}.rs`; both recorded in the sidecar
and in the clip input hash (versions + standard).

### Colour v19 (measurement tiers)
- Paper: peaks must have lum >= 140 (a dark near-neutral ink/contour peak no longer blocks the
  fallbacks). After the 2% peak and the bright-5% fallback, a sparse tier takes the brightest
  16-level cluster of paper-like pixels (lum > 150) with >= 0.3% of the sample, refined over those
  pixels only. Fixes heavily forested sheets (Flag Pond, Mount Guyot, Ketchen) and faded-yellow
  woodland plates (White City 1950) that were left uncorrected.
- Tint: if no woodland bin reaches 2%, the modal colour of woodland pixels with g-b >= paper's
  g-b + 25 (>= 0.5% of the sample) is used. Fixes vivid scattered woodland (Greeneville, Mosheim).

### Colour v22, single-pass in-memory post-warp, direct ZSTD & YCbCr reads
- `COLOR_VERSION = 22`: raw scan sampling (1600 px interior window + margin collar strips for dark/forested sheets), USGS water anchor calibration, optional low-order 2D spatial paper flat-field, and a `33x33x33` tetrahedral 3D LUT.
- Raw YCbCr JPEG TIFF chunks (`ColorType::YCbCr(8)`) are decoded and converted in Rust inside `raster::{read_band_boxes_u8, sample_rgb_full_grid_u8, sample_rgb_window_u8}`, avoiding `gdal_translate -of ENVI` full-sheet decompressions for distortion and colour sampling.
- Intermediate `_rgb.vrt` / `_shift.vrt` steps reuse source `info` metadata instead of spawning extra `gdalinfo` subprocesses.
- For standard warps (`use_raw`), `clip` decodes `.raw.tmp.tif` once (`raster::read_rgba_bsq_and_bounds`), applies the 2D flat-field + `33x33x33` LUT, runs `grid::process_bsq_in_place` (`mosaic.remove_grid`, `GRID_VERSION = 3`), computes `QaPixelStats` (`core::model::analyze_rgba_bsq`), and writes the final 256×256 tiled ZSTD (`PREDICTOR=2`) EPSG:3857 RGBA GeoTIFF directly in parallel from RAM (`raster::write_rgba_bsq_tiled_zstd_geotiff`), bypassing both the intermediate uncompressed TIFF write and final `gdal_translate -co COMPRESS=ZSTD`.

## Optional Rust warp (`clip.warper = "rust"`, default `"gdal"`)
Experimental, off by default: replaces the one `gdalwarp` per sheet with an in-process warp
(`crates/clip/src/rustwarp.rs`), feeding the RGBA BSQ buffer straight into the existing post-warp
steps (flat-field, 3D LUT, QA stats, grid removal, tiled ZSTD) without writing/reading
`.raw.tmp.tif`. Switching the engine changes the reuse hash (`input_hash` wraps the usual hash with
`"rust"` + `RUST_WARP_VERSION`; the default `gdal` hash is unchanged). Each `SheetClipRecord`
gets `warper`: `"gdal"`, `"rust"` or `"gdal (rust fallback)"`.

How it reproduces the gdalwarp call:
- **Output window**: cutline ring (`densified_ring`, coordinates rounded to the 9 decimals written
  to the GeoJSON) -> EPSG:3857 with `geom::transform_points` (PROJ, NADCON5), envelope snapped
  as `-tap` does (`floor(min/R + 1e-10)`, `ceil(max/R - 1e-10)`, size `(int)((max-min+R/2)/R)`).
  Size and geotransform were identical to gdalwarp on every tested case.
- **Coordinates**: ONE `gdaltransform -i -t_srs EPSG:3857 [-order n] <dataset>` per sheet (dataset =
  source, `_shift.vrt` or `_gcp.vrt`; the same one gdalwarp would read). Input: a node grid every
  16 target px (+ edges), 3 check points in each of <= 400 cells, and the cutline vertices. Output
  = source pixel/line. Pixels are mapped by bilinear interpolation between nodes; if any check point
  is off by more than `MAX_ERR_PX` (0.05 px, tighter than gdalwarp's own `-et 0.125`) the grid is
  refined to 8 then 4 px (one more call), else the sheet falls back. All datum shifts and GCP
  polynomials stay in PROJ/GDAL.
- **Kernels** (pixel-centre conventions as GDAL): bilinear = `GWKBilinearResample4Sample`
  (4 taps, weights renormalised over valid taps; GDAL keeps this formula across the whole `auto`
  range, target/native <= 1.2, verified); stronger downsampling with an explicit `bilinear` falls back;
  `average` = area-weighted over the bounding box of the target pixel's UL/LR corners in source
  space. Output = `(v + 0.5)` clamped to u8. Source pixels are decoded in Rust
  (`raster::read_rgb_u8_interleaved`, tile rows in parallel, YCbCr -> RGB).
- **Cutline**: gdalwarp rasterises the cutline in SOURCE pixel space (centre rule, left-open /
  right-closed, scanline `lo <= y < hi`), uses it as a per-source-pixel density, writes a target
  pixel only when the source pixel containing its sample point is inside, and leaves outside
  pixels out of all kernel weights (no collar bleed). `rustwarp::SrcMask` does the same with the
  cutline vertices mapped to source pixels by the same `gdaltransform` call. Target pixels outside
  get RGB 0 / alpha 0.
- **Fallback to gdalwarp (warning logged)**: resampling other than `bilinear`/`average`; paletted
  or non-3-band / non-Byte / NoData / masked sources; pixel decode error (planar, 16-bit, ...);
  `gdaltransform` failure; interpolation error > 0.05 px at 4 px spacing; cutline reaching outside
  the scan (gdalwarp would intersect the crop window with the source footprint); decoded size
  different from the georeferenced dataset.

Parity (synthetic 3000-4000 px JPEG-YCbCr NAD27/NAD83 UTM scans, tests in
`crates/clip/tests/rustwarp.rs`, run with `--nocapture`; `HISTOPO_TEST_ET0=1` adds the exact
`gdalwarp -et 0` reference): against `gdalwarp -et 0` the Rust output has the same grid,
<= 1 alpha pixel different, interior RGB mean |d| = 0.0000 (max 1). Default gdalwarp itself is off
the exact transform by 0.4-0.8 mean |d| (its approximate transformer: one-signed chord error
<= 0.125 px along each row), so default-vs-rust shows that floor; ZERO alpha mismatches occur away
from the cutline edge. Remaining source-level difference: libjpeg vs `tiff`/zune YCbCr chroma
upsampling (mean 0.12 per sample on the raw decode, max 5). Not adopted as default until compared on
real HTMC scans.

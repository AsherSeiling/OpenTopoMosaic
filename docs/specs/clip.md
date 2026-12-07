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
     `georef: "self"` marks a GeoPDF scan georeferenced from the PDF's own registration (`Sheet::is_geopdf()`; also in clip.json's `SheetClipRecord`); the field is optional (`serde(default)`, omitted when absent), informational and not part of `input_hash`, so old sidecars load and no sheet is re-clipped. The report crate prefers the sidecar marker and falls back to the source URL for old sidecars.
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
- `COLOR_VERSION = 25`: raw scan sampling (1600 px interior window + margin collar strips for dark/forested sheets), USGS water anchor calibration, optional low-order 2D spatial paper flat-field, and a `33x33x33` tetrahedral 3D LUT.
- Raw YCbCr JPEG TIFF chunks (`ColorType::YCbCr(8)`) are decoded and converted in Rust inside `raster::{read_band_boxes_u8, sample_rgb_full_grid_u8, sample_rgb_window_u8}`, avoiding `gdal_translate -of ENVI` full-sheet decompressions for distortion and colour sampling.
- Intermediate `_rgb.vrt` / `_shift.vrt` steps reuse source `info` metadata instead of spawning extra `gdalinfo` subprocesses.
- For standard warps (`use_raw`), `clip` decodes `.raw.tmp.tif` once (`raster::read_rgba_bsq_and_bounds`), applies the 2D flat-field + `33x33x33` LUT, runs `grid::process_bsq_in_place` (`mosaic.remove_grid`, `GRID_VERSION = 3`), computes `QaPixelStats` (`core::model::analyze_rgba_bsq`), and writes the final 256×256 tiled ZSTD (`PREDICTOR=2`) EPSG:3857 RGBA GeoTIFF directly in parallel from RAM (`raster::write_rgba_bsq_tiled_zstd_geotiff`), bypassing both the intermediate uncompressed TIFF write and final `gdal_translate -co COMPRESS=ZSTD`.

## Rust warp (`clip.warper = "rust"`, the default; `"gdal"` selects per-sheet gdalwarp)
The default engine replaces the one `gdalwarp` per sheet with an in-process warp
(`crates/clip/src/rustwarp.rs`), feeding the RGBA BSQ buffer straight into the existing post-warp
steps (flat-field, 3D LUT, QA stats, grid removal, tiled ZSTD) without writing/reading
`.raw.tmp.tif`. Switching the engine changes the reuse hash (`input_hash` wraps the usual hash with
`"rust"` + `RUST_WARP_VERSION`; the `gdal` hash is the unwrapped one, so flipping the default re-clips
once). Each `SheetClipRecord`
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
from the cutline edge. Raw scans are decoded with libjpeg-turbo (`core::turbojpeg`, FFI; abbreviated tile streams
spliced with `JPEGTables`), bit-identical to GDAL's decode (max diff 0 on real scans, ignored test
`crates/core/tests/jpeg_parity.rs`), so decoder differences no longer feed the colour LUT.
Real data (31-quad Maine block, clipped sheets, `-et 0` gdalwarp vs Rust warp): mean 0.000,
PSNR 75.8 dB, 11 alpha mismatches, 96 px > 40 (before the libjpeg-turbo decode: mean 0.52,
42.7 dB, 127763 px > 40). Versus default gdalwarp the remaining gap (mean 0.38, 43.6 dB) is
gdalwarp's own 0.125 px approximate transformer: the Rust warp is the more accurate one, and the
31-quad clip drops from 41.1 s to 32.9 s, so it is the default (`clip.warper = "gdal"` still
selects gdalwarp; any sheet the Rust warp cannot reproduce falls back to gdalwarp per sheet).
`COLOR_VERSION` 25, `DISTORTION_VERSION` 2, `RUST_WARP_VERSION` 2 (the sampling/neatline-detection
inputs changed slightly): all clips re-run once.

## Datums beyond NAD27/NAD83, pinned zoom
- `core::Datum` also knows Old Hawaiian (EPSG:4135), Puerto Rico (4139), Guam 1963 (4675) and
  American Samoa 1962 (4169), mapped from the catalog strings "Old Hawaiian", "Puerto Rico",
  "Guam 1963", "American Samoa 1962" (WKT names too). PROJ transforms them through
  `us_noaa_nadcon5_ohd_nad83_1986_hawaii.tif`, `us_noaa_prvi.tif` (PR/VI),
  `us_noaa_nadcon5_gu63_nad83_1993_guamcnmi.tif` and `us_noaa_nadcon5_as62_nad83_1993_as.tif`
  (reference values checked against `cs2cs`; Guam/American Samoa have no direct EPSG operation to
  NAD83 (4269), so they are verified to EPSG:4326, which is what the EPSG:3857 warp uses).
- `Gdal::preflight` stays NAD27-mandatory; `Gdal::probe_regional` additionally checks every regional
  datum with a reference point (shifted, within 2e-5 deg of the grid result). `Gdal::supports(d)` is
  true for NAD27/NAD83 and for regional datums that passed; a datum whose grid is missing is
  unsupported (never a ballpark shift; `PROJ_ONLY_BEST_DEFAULT=YES`). `Datum::Other` (e.g.
  "Astronomical", "Regional") is always unsupported.
- Clip: an unsupported catalog datum is quarantined (`crs`, "is not supported"). USGS tags the
  regional-datum scans with a generic NAD27 CRS (checked on Hawaii scans: polyconic on "North
  American Datum 1927") although the printed neatline coordinates are on the map datum. When the
  catalog datum is regional and the file says NAD27, `warp_sheet` writes a `<id>_datum.vrt`
  (`gdal_translate -of VRT -a_srs`) whose WKT has the base geographic CRS replaced by the map datum
  (`Datum::relabel_projected_wkt`); the distortion fit, `gdaltransform` and gdalwarp then all read it.
  The sidecar `file_datum` is the map datum, so QA's catalog-vs-file check passes; other
  disagreements (file NAD83 vs catalog OHD...) are still quarantined. WGS 84 files keep the
  cutline-in-map-datum path.
- Select skips candidates whose datum is unsupported (`Overrides::set_datum_filter`, runtime-only
  fields), so fallback editions are chosen at plan time; a `[[force_datum]]` override rescues a
  scan. When clip quarantines a scan for `crs` during a `run`, the auto re-plan also drops every
  candidate of that scan's datum class if it is not NAD27/NAD83.
- `[[bands]] zoom = N` pins the band zoom: the local and `/vsicurl/` probes are skipped, reuse is
  judged against N (`needs_source`, `sidecar_reusable` compare `sidecar.zoom`), the report keeps
  N. It does not change the plan (selection ignores it). Remote probes of a sheet already in
  `cache/downloads` with a valid `.verified` marker read the local file instead.
- Neatline fringe scrub (`core::edge::scrub_neatline_fringe`, `EDGE_VERSION = 1`, `CLIP_VERSION = 3`):
  half of the printed black neatline survives in the first 1-2 opaque rows/cols along the cutline.
  In the in-memory BSQ pass (after LUT/flat-field, before QA stats and grid removal; clip now always
  uses the raw/in-memory path for both warpers) each side of the alpha footprint is checked: if >= 50%
  of its boundary positions have a pixel within 4 px of the boundary that is >60 luminance darker
  than (and <160, vs.) a reference 6-8 px inside, the dark pixels are replaced by that reference
  colour (one-sided extrapolation). Alpha is never changed, so interior seams stay gap-free; real
  content touching an edge in a few places leaves the side untouched. Both versions feed the clip
  input hash, so `--resume` re-clips and mosaic (hashed on sheet hashes) rebuilds.

### Colour v24 (bounded woodland / consistent water)
- Hue-anchor shifts were pure translations (`target - anchor`), so pixels more saturated than the
  measured anchor kept their excess chroma (lime woodland on Kamuela/Maui/Oahu sheets) and faded water
  below the cone/B-R floors stayed near-white. Now: per-anchor chroma gain `clamp(target/anchor chroma,
  0.5..2.5)` on the deviation from the anchor; calibrated opponent chroma saturates (tanh) at
  `target * 1.3 + 2` (woodland) / `target * 1.2 + 2` (water); pixel hue is also gated against the
  TARGET hue (yellow/tan never dragged); a woodland anchor with hue cosine < 0.65 to the target is
  rejected; water detection floors lowered (paper-normalized B-R > 10, G-R > 5.5, anchor chroma >= 6)
  with weight ramping from opponent chroma 4 so paper stays neutral 255.

### Colour v25 (lime / yellow-green woodland plates on yellowed 1950s sheets)
- Root cause: the woodland step only acted on pixels inside a hue cone around the measured anchor
  (and the v24 anchor-hue rejection / target-hue gate left everything else untouched). On several 1950s
  Oahu sheets (Kaneohe 349371, Hauula 349263, Waianae 349773, Kahana 349324) the dominant woodland plate
  is yellow-green (B depressed even after the paper white balance) while the anchor is a minority pale
  mode (Kaneohe) or the yellow plate itself (Hauula, hue cos 0.69 to target): ~30-45 % of woodland pixels
  sat outside the cone and kept their lime colour (Lab chroma ~40 vs target 10.5). Anchor, gates and
  curve were already evaluated in stage-1 (white-balanced) space; the flat-field, curve and anchor
  caps did not add chroma.
- Fix: a "lime branch" for the tint anchor: woodland-family pixels (target-hue cosine ramp 0.4..0.65,
  G >= R with a yellow-olive R-G tolerance only for G-B > 70, G-B ramp 8..18 so cyan water/blue-green is
  excluded) that are outside the anchor cone get the fixed target colour, with the line-work darkness kept via
  the (R+G)/2 plateau (236) so contours/hachures over the plate are not washed out. An anchor whose
  stage-1 hue cosine to the target is < 0.8 (a yellow/lime plate, not target-like woodland) is replaced
  by the target colour itself as the anchor (identity cone, `gain_k = 1`); anchors outside the woodland
  family (khaki/tan: G < R - 8 or cos < 0.4) are still rejected. Water, paper, brown/red are unaffected.
- Real Hawaii raw scans (1600 px sample, interior woodland pixels; target Lab chroma 10.5): lime
  fraction (hue 70-110 deg, chroma > 1.3 x target) 29 % / 4.5 % / 44.6 % / 11 % -> ~0 for Kaneohe /
  Waianae 1954 / Hauula / Kahana; mean woodland Lab chroma 41.4 / 23.8 / 31.0 / 24.6 -> 10.5 / 10.6 /
  11.7 / 10.3. Good modern sheets (Waianae 1998) stay at chroma ~10.5-13.7. The diagnostic is the
  ignored test `real_scan_woodland_report` (env `HISTOPO_COLOR_SCANS`).

## Gap-fill regions (`CLIP_VERSION = 4`)
`Plan::fill_regions[scan_id]` (disjoint lon/lat rectangles in the map datum, from select) turns the
neatline cutline into a MultiPolygon of those rectangles (`geom::cutline_geojson_region` for
`gdalwarp`; `geom::region_rings` -> `rustwarp::Params::fill`, one `SrcMask` span set per ring), so
the output window shrinks to the region envelope and alpha is 0 elsewhere, with both warpers
(rect edges on the footprint are exactly the neatline edges). `input_hash_fill` adds the rectangles to
the hash (primary hashes are unchanged apart from the version bump), so `--resume` re-clips when the
region changes; the sidecar stores `ClippedSheet.fill_region`. Downstream, from the sidecar: `qa`
skips collar / footprint-offset / valid-fraction failures (valid fraction is informational against
the region's area; valid pixels and CRS are still required). A region edge is not a neatline, so
seams to or from such a sheet (`qa` seam jobs, `mosaic::process_seams`, `combine` cross seams) exist only along
the stretch of a shared edge where both real neatline edges coincide (same catalog datum, equal catalog bounds) and the filler's
region reaches the edge (`core::geom::filler_edge_stretch`, longest stretch >= `MIN_FILLER_SEAM_DEG` = 5e-4 deg;
`seams::find_with_fillers`, `MOSAIC_VERSION` 14, `QA_VERSION` 5): the normal repair then closes the few-px gap between the two
neatline cutlines (the primary-filler hairline). Different datums or a region boundary inside the sheet: no seam. The neatline-fringe scrub still runs on the (cropped) buffer; it only touches
confirmed dark edge fringes and the area is hidden under primaries anyway.

## Self-georeferenced GeoPDF scans ("Unregistered"; `GEOPDF_VERSION = 1`)
`fetch` hands `clip` a normal georeferenced GeoTIFF rendered from the GeoPDF (see fetch.md), so everything
downstream is unchanged except:
- **Gate**: for `Sheet::is_geopdf()` the neatline fit (`distortion::correct`) is run even when `clip.distortion`
  is off, and `geopdf_gate` requires >= 3 edges (both axes) and max deviation <= `GEOPDF_MAX_DEV_PX` (20 source
  px ~ 20 m) from the PDF's registration; otherwise the sheet is quarantined with check `georef` (the CLI then
  re-plans to an earlier edition like for any clip quarantine). Skipped when a `[[shift]]` override exists.
  Measured on Mahukona 349533: 4/4 edges, mean 0.9 px, max 2.8 px (GeoTIFF Kawaihae 349413: 1.3 / 2.6 px).
- No remote probe for GeoPDF scans (`probe_url` bails); a pinned band `zoom` avoids needing one.
- Hash: GeoPDF sheets add `("geopdf", GEOPDF_VERSION, fetch.pdf_dpi, DISTORTION_VERSION)`; registered sheets keep
  their hashes. `CLIP_VERSION` unchanged.
- `SheetClipRecord.georef = "self"` (clip.json, every status), shown in RUN_SUMMARY.md ("Self-georeferenced
  sheets") and in the report (PDF quads table "(self-georef)", MD section, `summary.self_georeferenced` with the
  fit numbers read from the sidecar `distortion`). The sidecar itself has no `georef` field.
- `core::selfgeoref`: fallback for a PDF with no registration (none seen yet): neatline rectangle from row/column
  dark-line projections, aspect-matched to the catalog bounds (1 %), `-a_ullr` in the map datum's geographic CRS.

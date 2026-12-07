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
builds `<vrt>.ovr` (factors `2..N` until <= 256 px) with the in-process `ovrwrite` builder (below), JPEG at `mosaic.jpeg_quality`;
`gdaladdo -ro -r average` (COMPRESS_OVERVIEW=JPEG ...) remains the fallback on any builder error (`tracing::warn!`) and is forced by `HISTOPO_OVR_GDAL=1`.
`OVR_VERSION` is 3 (the hash guard also includes the `HISTOPO_OVR_GDAL` switch).

### Rust external overviews (`ovrwrite.rs`)
Structure measured on `gdaladdo` output for the 4-band `-addalpha` VRT and reproduced: one IFD per level, all `NewSubfileType = 1`
(GDAL treats the first IFD as overview 0), sizes `ceil(w/2^k)`, no GeoTIFF tags, **4 samples R,G,B,A** (alpha stored in the JPEG, not
as a mask: the VRT has a 4th band, so a 3-band `.ovr` would leave band 4 without overviews), PHOTOMETRIC=RGB, ExtraSamples=unassociated
alpha, JPEG with shared `JPEGTables`, 4 components without colour transform or subsampling (libtiff's RGBA JPEG), tag 42112
`RESAMPLING=AVERAGE`. Tiles are 256 px (gdaladdo: 128), classic TIFF or BigTIFF chosen from the real size, fully transparent tiles sparse.
`gdalinfo -json` of the VRT lists identical overview sizes for all four bands and the per-dataset mask.
- Pixels: level 1 is composited from the VRT sources in VRT order (block COGs via `cog::Cog::read_window`, cross-block seam patches
  `.m.tif` via an in-module ZSTD+predictor/mask reader; later source on top where alpha > 0), so repaired seams show in every
  overview. Higher levels cascade strip pairs from the previous level's unquantised pixels with `cogwrite::downsample` (mean of opaque
  pixels, alpha 255 if any opaque). Any source that is not a mosaic COG / seam patch on the VRT's pixel grid -> error -> gdaladdo fallback.
- Quality: RGB uses the libjpeg quality table (`jpeg_quality`) in all three RGB components, as GDAL. The alpha component uses a unit
  quantisation table, so alpha is 0/255 (+-1) instead of GDAL's ringing (~40-60k non-binary alpha samples per level in the test);
  partial edge tiles replicate the last row/column instead of padding black.
- Known difference: GDAL cascades its alpha from the lossy JPEG level below and erodes 1-px fringes at levels >= 2 (opaque in rust,
  transparent in gdaladdo, never the reverse); the rust rule is the same as the COG/PMTiles overviews and is closer to the exact
  cascade at every level (test: PSNR vs the exact cascade L2 34.1 dB rust vs 32.3 dB gdaladdo).
- Memory: bands of 512 full-res rows composited in 4096 px column chunks (rayon), reduced to one 256-row level-1 strip
  (`W/2*256*4` B, ~200 MB at 400k px), then strip pairs cascade (one pending strip per level, geometric sum ~2x the level-1 strip);
  encoded tiles go to per-level spool files; no full level is held. Source readers are opened lazily and released per band.

## Added: seam bridging, slant-aware blend, paper feathering & batched transforms (`MOSAIC_VERSION` 9)
- `seams.rs`: uses `CHUNK = 128` for curved/slanted neatlines, bridges transparent collar gaps up to `MAX_BRIDGE = 8 px` outward to the nearest opaque anchors instead of skipping gap rows, uses slant-aware linear blending (`k in -2..=2`) to keep diagonal crossing contours/roads sharp, and applies a luminance-weighted local paper-step feather (`FEATHER_W = 16 px`, delta clamped `±14` RGB) only when both sides are near-paper (`lum > 175`, chroma `< 55`, step `3..=45`) so black ink and woodland edges remain untouched.
- `seams::locate` batches all seam endpoints per unique geographic EPSG (1–2 `gdaltransform` calls instead of 2 per seam); `process_with(..., internal_mask=true)` writes masked seam patches (see "Zero-spawn cross-block seams" below).

## Added: native seam patches, 24-px surface feathering & grid-in-clip reuse (`MOSAIC_VERSION` 12)
- `seams.rs`: expanded seam read strip to `HALF = 32` and local surface-step feathering to `FEATHER_W = 24` px (matching surface class per segment across paper, woodland, and water); non-combine patches (`!internal_mask`) are encoded directly as georeferenced RGBA GeoTIFFs via `histopo_core::raster::write_rgba_bsq_geotiff` instead of ENVI + `gdal_translate`.
- `grid.rs` moved to `crates/core/src/grid.rs` (`GRID_VERSION = 3`): when `ClippedSheet.grid` already matches (`version == GRID_VERSION` and `allow_red == cfg.mosaic.remove_red_grid`), `mosaic` reuses the precomputed report directly (~`0 ms` `grid_s`, no `FullRgba` ZSTD decode and no grid patch TIFFs) while preserving seam `direct_sources`.
- `run_mosaic`, `combine`, and `export --all` process independent `(epoch, band)` layers concurrently with `rayon`; `vrt_size_and_gt` reads `.vrt` XML directly (`quick-xml`) instead of spawning `gdalinfo`; and `pmtiles::mbtiles_to_pmtiles` streams deduplicated tile blobs through a temp spool file instead of buffering all tiles in RAM.

## Direct COG -> PMTiles (`pmtiles::export_raster`)
For PMTiles output from a mosaic-built `.tif` COG (GoogleMapsCompatible, 256 px JPEG YCbCr tiles + Deflate mask, classic or BigTIFF) `export_raster` skips GDAL: a small IFD parser (`cog.rs`, also used for windowed COG reads) reads the full-res level, which is tile-aligned to the XYZ grid, and remuxes each non-transparent tile byte-for-byte (JPEGTables spliced onto the tile stream; no re-encode, no generation loss; fully transparent tiles omitted). Lower zooms are built in Rust from the level below (alpha-aware 2x2 mean over opaque pixels, parent alpha = any child pixel opaque, JPEG q = `mosaic.jpeg_quality`, 4:2:0, missing/masked fill black like GDAL) down to the first zoom where the data fits one tile; COG overviews are not tile-aligned and are not reused. Memory is a tile index plus partial-tile alpha masks of two adjacent levels plus encoded tiles in per-level temp spool files. Combined `.vrt` sources, MBTiles output, non-matching TIFFs or any parse/decode error log a `tracing::warn!` and fall back to `gdal_translate -of MBTiles` + `gdaladdo` + `mbtiles_to_pmtiles`. Both routes share one `PmtilesSink` writer (sha256 dedupe, run-length directory, header, atomic rename). Directories are split into gzip-compressed leaf directories whenever the root directory + header would exceed 16 KiB, so the root and header always fit in the first 16 KiB range request.

## Zero-spawn cross-block seams (`combine.rs`, `seams::process_with_cog_sources`, `raster::write_rgb_mask_overviews_geotiff`)
A cross-block seam used to cost three GDAL processes (`gdal_translate` window read from the combined VRT, `gdal_translate -mask` patch write, `gdaladdo` patch overviews). `combine` now passes the block COGs as in-process sources (`cog::cog_extent` reads each COG's size/extent from its IFDs; they must share the VRT's pixel size, otherwise the whole layer falls back to `gdal_translate`; `HISTOPO_COMBINE_NO_DIRECT=1` forces the fallback). Windows are decoded with `cog::read_rgba_window` and composited in `gdalbuildvrt` order (later on top where alpha > 0); decoded RGB matches GDAL within JPEG decode differences (identical alpha; chroma upsampling differs only on 1-px high-contrast edges, mean < 0.5). The patch is written in-process by `write_rgb_mask_overviews_geotiff`: 3-band pixel-interleaved ZSTD (predictor 2) 256 px tiles, EPSG:3857 GeoKeys, a 1-bit Deflate internal mask, and internal overviews 2/4/8/16/32 (sizes `ceil(w/f)`, 128 px tiles) each with a mask overview; IFD order is GDAL's (image, mask, image overviews, mask overviews). Overviews replicate `gdaladdo -r average` on a masked dataset: each level is computed from the previous one with fractional-footprint weights over valid pixels only, rounded half up; a pixel is valid in the mask overview when any valid source pixel contributes (measured against gdaladdo: mask overviews identical, RGB identical except rare +-1 rounding). `ensure_vrt_overview_list` reads the VRT size via `vrt_size_and_gt`. Per layer `combine` still spawns `gdaltransform` (seam geometry) and 2x `gdalbuildvrt`; per seam it spawns nothing. `OVR_VERSION` is unchanged: external-overview inputs (VRT text + input stamps) already change whenever patches are rewritten.

## Pure-Rust COG writer (`cogwrite.rs`, `mosaic.writer = "rust"`, the default; `"gdal"` stays selectable)
Default writer (real-data parity vs the gdal writer on identical clipped inputs: mean abs diff 0.023, PSNR 60.9 dB,
max 18, 0 alpha mismatches; mosaic stage ~85 s -> ~30 s). Replaces the final `gdal_translate -of COG` over the layer VRT (the VRT is still built for seam
measurement/QGIS). Ordered RGBA sources (clipped sheets + seam/grid patches; `SourceKind::JpegCog`
also supported) are composited per XYZ tile (later source on top where alpha > 0, exactly the VRT's
ComplexSource/UseMaskBand semantics, verified), output extent = union snapped outward to tiles
(identical size/geotransform to GDAL). Tiles: JPEG YCbCr 4:2:0 at `jpeg_quality` as abbreviated
streams + shared `JPEGTables` (libjpeg quant tables; chroma converted/box-downsampled libjpeg-style
because jpeg-encoder point-samples chroma; optimised Huffman per tile), 1-bit zlib mask tile,
fully transparent tiles stored sparse (offset/bytecount 0; GDAL, `cog::read_rgba_window` and
pmtiles read them as masked). Overviews: plain /2 levels (`ceil`), until both sides <= 256 (same
count as GDAL), cascaded from the previous level's unquantised pixels, mean of opaque pixels,
alpha = any opaque (mask identical to GDAL; RGB ~58 dB vs GDAL). Layout = GDAL's: ghost
`GDAL_STRUCTURAL_METADATA` (IFDS_BEFORE_DATA, ROW_MAJOR, leader/trailer, mask interleaved), IFDs
`full, mask, ov1..N, mask ov1..N`, data smallest overview first; passes
`validate_cloud_optimized_geotiff.py`. BigTIFF only if the real size reaches ~4 GB (GDAL decides
from the uncompressed size). Memory: groups of full-res tile rows (<= ~1.5 GB of strips).
Incremental: every tile of every level has a sha256-derived hash (source ids + positions + zoom +
quality + versions; overviews hash their 4 children) stored in `<cog>.tiles.json`; unchanged tiles
are copied byte-for-byte from the old COG, only dirty tiles (and the siblings needed for dirty
overviews) are composed/encoded; output is byte-identical to a scratch build. `timing_*.json`
gains `cog_writer`, `cog_tiles_total`, `cog_tiles_reused`. The layer hash includes the writer only
when it is `rust`, so layers built by gdal before the default flipped to `rust` are stale once and are
rebuilt by the next mosaic stage (mosaic only; clipped sheets, QA and colour caches are untouched, ~30 s
per layer-size block); set `mosaic.writer = "gdal"` to keep them as they are. On any writer error the stage falls back to `gdal_translate` with a warning.
Tests: `crates/mosaic/tests/cogwrite.rs` (GDAL parity, validator, incremental, ignored 12k x 8k bench).

## Seam colour harmonisation (`harmonize.rs`, `HARMONIZE_VERSION` 1, `MOSAIC_VERSION` 13; cross-block `blockharm.rs`)
Problem: after the per-sheet fixed-standard calibration in `clip` the quads still differ by a few to a few tens of levels in paper
tone and tint intensity (yellowed scans, different woodland green plates), which reads as a patchwork at overview zoom. The fixed
standard stays the anchor; a smooth per-sheet correction removes only what is left between neighbours. Config (`[mosaic]`):
`harmonize = true`, `harmonize_strength = 1.0` (prior weight divisor, larger = freer fields, 0 = off), `harmonize_max_offset = 24`
(levels). It needs `writer = "rust"` (the gdal writer composites the uncorrected VRT, so harmonisation is off there).
- **Measure** (`measure`): every pair of sheets whose extents come within `REACH = 96` px. In 256-px global cells (bands of 4 cell rows
  bound memory) only flat background pixels count: opaque, not covered by the other sheet, the four +-3 px neighbours within `FLAT = 8`
  luminance levels (no ink/lines/text), classified paper (lum >= 225, chroma <= 60, not green), woodland (g-r >= 5, g-b >= 8, lum
  185..248) or water (b-r >= 15, g-r >= 8, lum 170..240). Per (cell, class) with >= `MIN_PX = 150` pixels on each side: trimmed mean (central 50%)
  per channel per side and the centroid of the used pixels. This needs no seam geometry or gdaltransform, so it also covers gap-fill
  (`fill_region`) contacts with irregular borders.
- **Solve** (`solve`): per channel, dense Cholesky least squares for the 3x3 node offsets of every sheet (bilinear in the sheet's own
  extent, 9 unknowns per channel): minimise sum (B + omega_B f_B(p_B) - A - omega_A f_A(p_A))^2 + 0.35/s * |f|^2 + 0.6/s * |neighbouring
  node differences|^2, then clamp to +-`harmonize_max_offset` and round to 0.01. Primaries are solved first; gap-fill sheets are followers solved
  afterwards against the fixed primaries (primaries never adapt to fillers). Identical sheets give an exactly identity field.
- **Apply** (`Field::apply_bsq`): `v' = v + f(x, y) * omega(v)` with `omega` = smoothstep of luminance over 120..200 times a linear fade to 0 over
  the last 6 levels below 255. Pure white paper stays 255 exactly, ink/contours (lum < 120) are untouched, alpha untouched, map detail is
  not filtered (an offset, no blur).
- **Where it is applied**: the clipped files are not rewritten. `CogSource.harm` applies the field to every window the Rust COG writer
  reads, and the field digest is appended to the source id, so the per-tile hashes in `<cog>.tiles.json` change exactly for the tiles
  of changed fields (`salt` also carries `HARMONIZE_VERSION`; the layer hash carries version, strength and cap). Seams are measured
  and repaired on the corrected pixels (`seams::process_with_sources_harm` -> `read_window_direct` applies the fields), so seam
  patches match the corrected sheets they sit on. If a rust-writer error would fall back to gdal on a harmonised layer, the build
  errors instead (the fallback would composite the uncorrected sheets under corrected patches). Harmonisation is skipped with a warning when
  grid patch overlays or pruned sheets are present. The kept layer VRT / QGIS project and QA still read the uncorrected clipped files.
- **Report** `reports/harmonize_<epoch>_<band>.json`: per sheet node offsets, max/mean offset, follower flag; seam statistics before (measured)
  and predicted after (CIE76 dE of the two sides' background colour and per-channel |diff|); `timing_*.json` gains `harmonize_s`.
- **Cross-block (`harmonize-blocks`, `blockharm.rs`, `BLOCK_HARMONIZE_VERSION` 1)**: block COGs are baked JPEG, so a step between blocks cannot be
  fixed in `combine`; it is fixed *before* it, by feeding one extra smooth field per block back into that block's own mosaic (option (a); an
  edit of the JPEG COGs or of `combine` patches would add generation loss, global per-sheet solves would also change block interiors and need a
  dense system of 9 x all sheets). Config `[mosaic] harmonize_blocks = true` (needs `harmonize`, rust writer; strength and cap are reused,
  the block field is capped at `BLOCK_CAP_FRAC = 0.5` of `harmonize_max_offset`). `scripts/blocks.py` runs
  `histopo harmonize-blocks --config <combined> --blocks <cfgs...>` after all blocks of a combine group are built and before `combine`
  (skipped with one block, `--no-harmonize-blocks` or `--prune`; failure is logged and the blocks are combined as built).
  1. Read each block's *own* (pass-1) per-sheet fields from `reports/harmonize_<epoch>_<band>.json` (`sheets[].offsets`; a block without a
     current report is a fixed **anchor**: measured, never adjusted; a block whose clipped sheets are pruned/missing is **excluded** with a warning).
  2. `measure_pair` on every pair of sheets of *different* blocks within `REACH = 96` px, reading the lossless clipped GeoTIFFs with the own
     fields applied (same flat-background trimmed-mean samples as pass 1).
  3. One joint dense solve (`harmonize::solve_free`, same prior/smoothness/weights as pass 1, free = non-anchor blocks) of a 3x3 node field per
     block over the union of its sheet extents, anchored to identity (interior nodes far from any boundary stay near 0), clamped to the cap,
     rounded to 0.01. Blocks are processed in canonical name order and the system is one linear solve, so the result is independent of build
     order, `--jobs` and the order of `--blocks`; measuring with own fields only (never a previous block field) makes reruns idempotent.
  4. Output per block `reports/block_field_<epoch>_<band>.json` (version, `sheets_hash`, strength, rect, field, digest; deleted when the field is
     identity, e.g. an isolated block or a block of pure white paper). The next `run_mosaic` of the block (`harmonize_layer`) adds the field,
     sampled at each sheet's 3x3 nodes, to the sheet's own field (`BlockField::compose`) and applies the sum in the COG writer and the seam patches;
     the validated digest enters the layer hash (only when a field exists, so unaffected layers keep their hash and are not rebuilt) and, via
     the per-sheet field digest, the per-tile hashes: tiles are re-composed from the lossless clipped sources (never decoded from JPEG) and a tile
     whose sheets' effective fields did not change is copied byte-for-byte. A smooth field normally changes every tile of the block it touches, so
     the cost is one extra mosaic stage of each *affected* block (~35 s per 20-sheet block incl. the pass-1 re-measure) and ~1 extra JPEG encode of
     those tiles, no accumulated loss. A field whose sheets/settings no longer match is ignored with a warning.
  5. Report `<combined>/reports/harmonize_blocks_<epoch>_<band>.json` (per-block status/offsets/digest, boundary count, seam dE76 before and
     predicted after) with an input hash (versions, strength, cap, per-block sheets hash, status and own-field digests); an unchanged rerun
     (`--resume`) only reads the reports/fields and hash-checks the block COGs, no pixel is read. `harmonize_layer` also writes `block_field` and
     `applied_offsets` (own offsets stay in `offsets`) into the block's own report.
  Limits: the correction is a smooth 3x3 field per block, so a step that varies faster than ~1/2 block along a boundary is only partly removed;
  a block that already has pass-1 residual steps to its other neighbours is traded off by the solve; blocks must keep their clipped sheets.
- Validation: `crates/mosaic/tests/blockharm.rs` (two synthetic blocks: boundary step 37 -> 10 summed |dRGB|, seam dE76 4.9 -> 1.5, determinism over block order, white 255 / ink kept, isolated block untouched, up-to-date rerun, stale and anchor cases), `crates/mosaic/tests/harmonize.rs` (synthetic offset shrinks, white/ink protected, caps, identity, followers, end-to-end COG)
  and the `#[ignore]`d real-data check `tests/harmonize_real.rs` (`HARM_BLOCK`, `HARM_OUT`, `HARM_CAP`, `HARM_STRENGTH`).
- Real-data result (Oahu block `hawaii_v2_w15800_2100`, 20 sheets, 655 cell samples, cap 24): seam background dE76 mean 4.06 -> 1.99, p95 10.5 ->
  5.6 (re-measured on the corrected pixels); seams-report `color_step` (Euclidean RGB paper step) mean 9.9 -> 6.5, p95 32.5 -> 14.2. Cost: ~4 s
  measure (warm cache; ~19 s cold on the external drive), solve < 10 ms, apply cost inside the COG writer lost in noise (layer build 34 s vs 38 s).

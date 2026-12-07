# Spec: histopo-qa

Checks on clipped sheets and seams; quarantine failures and continue. Runs after clip, before
mosaic. Writes `reports/qa.json`, thumbnails to `reports/quarantine/`, updates Quarantine.

## Public API
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetQa {
    pub scan_id: u64, pub band: String, pub map_name: String,
    pub collar_px: [u32; 4],        // residue width per edge [north, east, south, west]
    pub neatline_found: [bool; 4],
    pub offset_px: f64,             // max |valid bbox edge - expected bbox edge| / res
    pub valid_fraction: f64,        // valid px / expected footprint px
    pub crs_ok: bool,
    pub passed: bool,
    pub accepted_override: bool,    // failed but listed in overrides.qa_accept
    pub failures: Vec<String>,      // e.g. "collar W 4px", "offset 7.2px", "valid 0.91"
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeamQa {
    pub epoch: String, pub band: String, pub a: u64, pub b: u64,
    pub edge: String,               // "EW" (a west of b) | "NS" (a south of b)
    pub max_gap_px: u32, pub max_overlap_px: u32, pub samples: usize, pub passed: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaReport {
    pub sheets: Vec<SheetQa>,
    pub seams: Vec<SeamQa>,
    pub coverage: Vec<LayerCov>,    // copied from plan layers
    pub sheets_checked: usize, pub sheets_failed: usize, pub sheets_quarantined: usize,
    pub seams_checked: usize, pub seams_failed: usize,
    pub seconds: f64,
    pub sheets_pruned: usize, pub carried_forward: usize,
    pub qa_hash: String,
    pub sheet_hashes: BTreeMap<u64, String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerCov { pub epoch: String, pub band: String, pub coverage: f64, pub aoi_coverage: f64, pub publish: bool }

/// Pure analysis of one sheet's RGBA pixels (band-sequential, width*height per band).
pub fn analyze_pixels(rgba: &[u8], width: usize, height: usize, white: u8) -> PixelStats;
#[derive(Debug, Clone, PartialEq)]
pub struct PixelStats { pub collar_px: [u32; 4], pub neatline_found: [bool; 4],
                        pub valid_bbox: Option<[usize; 4]> /* col0,row0,col1,row1 inclusive */,
                        pub valid_count: usize }

pub fn check_sheet(gdal: &Gdal, cfg: &Config, layout: &Layout, sheet: &Sheet, clipped: &ClippedSheet) -> Result<SheetQa>;
pub fn check_seams(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan) -> Result<Vec<SeamQa>>;
/// Everything: sheet checks (rayon) for every plan sheet with a sidecar and not quarantined by
/// another stage, seams, coverage copy; Quarantine clear_stage("qa") + add failures (unless
/// accepted); thumbnails; writes reports/qa.json.
pub fn run_qa(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, overrides: &Overrides) -> Result<QaReport>;
```

## Reading pixels
`gdal_translate -q -of ENVI -ot Byte <clipped.tif> <scratch>/<id>.bin` → raw band-sequential
bytes (4 bands: R,G,B,alpha), width/height from the sidecar. Delete the scratch files after.
Sheets at z15 are ~3000x3600 (~43 MB raw) — fine; process at most `cfg.clip.jobs` at once.

## analyze_pixels — collar residue (per edge)
For edge W: for every row with any valid pixel (alpha>0), walk from the first valid pixel
inward depths d = 0..D (D = 8). Per depth compute over rows: frac_white[d] (all RGB >= white)
and frac_dark[d] (all RGB < 110). Neatline depth k = first d with frac_dark[d] >= 0.5.
- neatline found at k: residue = k if frac_white[0..k] are all >= 0.6, else count of leading
  depths with frac_white >= 0.6.
- not found: residue = count of leading depths with frac_white >= 0.9 (a solid white strip);
  neatline_found=false.
Same for E (walk leftwards from last valid), N (columns, downward from first valid), S.
Fail if any residue > cfg.qa.collar_max_px.

## Footprint offset / valid fraction
Expected footprint: transform the densified neatline ring (core::geom::densified_ring, n=25)
from the map datum's geographic CRS to EPSG:3857 with `gdaltransform -s_srs EPSG:4267|4269
-t_srs EPSG:3857 -output_xy` (stdin, one "x y" per line) → bbox. Valid bbox from PixelStats →
georeferenced via sidecar extent/res. offset_px = max abs edge difference / res. Expected px =
bbox area / res². valid_fraction = valid_count / expected px. Fail if offset_px >
cfg.qa.offset_max_px or valid_fraction < 0.98. crs_ok = sidecar.file_datum == sheet.catalog_datum().

## Seams
For each published plan layer, for each pair (a, b) of its sheets whose cells share an edge
exactly (a.east == b.west within 1e-7 and lat ranges overlap → "EW"; a.north == b.south and lon
ranges overlap → "NS"), skip pairs where either is quarantined or lacks a sidecar:
- Boundary position in 3857: transform the shared edge's endpoints (map datum → 3857).
- Window (`QA_VERSION = 4`): `SEAM_SEARCH_M = 500` m (>= 4 px) either side of the boundary along the full shared length minus 3 px at each end.
  Extract the alpha band of a and b on that same window: `gdal_translate -q -of ENVI -b 4
  -projwin ulx uly lrx lry <clipped> out.bin` (both sheets are on the same -tap grid so windows
  align; partially-outside windows are filled with 0 — that's expected).
- Per scanline across the boundary: gap = count of positions where a==0 && b==0 strictly
  between a's last valid and b's first valid; overlap = positions where a>0 && b>0.
  max over scanlines. passed = both <= cfg.qa.seam_max_px. The old +-4 px window capped every
  gap/overlap at 8 px; quads of different datums (NAD83 vs NAD27 / Old Hawaiian) are 100-300 m
  (50-130 px) apart or overlapping, which is now measured at its true size. Gap-filler sheets
  of the layer (sidecars with `fill_region`) that reach the window close gaps: those pixels are not
  counted in `max_gap_px` but reported in `max_bridged_px`. Seams against a filler are measured since `QA_VERSION` 5, along the stretch where both real neatline edges coincide
  and the filler's region reaches the edge (`core::geom::filler_edge_stretch`, same map datum only).
  `QA_VERSION` is part of `qa_hash` (cached results are re-checked).
- Cross-datum seams (`QA_VERSION = 4`): `TrueFootprints::compute` gives each sheet's mean datum shift;
  `expected_seam_offset_m` = (shift_b - shift_a) normal to the edge (EW: lon x 111319.49 m/deg; NS: lat
  stretched by 1/cos(lat)); `expected_offset_px` is stored in `SeamQa` (gap +, overlap -). If
  |expected| >= `CROSS_DATUM_MIN_PX` (1.5) the seam is cross-datum: lines reached by only one sheet (the
  datum-shifted ends of the edge) are skipped; `max_overlap_px` is the EXCESS of overlap over the expected
  overlap (overlap smaller than expected is not a failure; the leftover strip is judged as gap); gaps are
  the pixels no other sheet of the layer (third primaries as well as fillers; a_/b excluded) covers; tolerance is `seam_max_px + CROSS_DATUM_TOL_PX` (8 px ~ 20 m:
  mean-shift error along an edge, sub-noise strips). Same-datum seams (expected ~ 0) keep the plain
  rule, so a real 130 px gap/overlap there still fails. `check_seams_with(.., &TrueFootprints)` injects footprints (tests).
  The Hawaii block `w15700_2050` had 21 failures: gap 210/211 px = half window on lines where only the
  datum-shifted neighbour reaches, and overlap 131-162 px (~310-390 m) = the Old Hawaiian vs NAD83 shift.
Seam failures are reported, NOT quarantined.

## Quarantine & thumbnails
Failed sheet (not in qa_accept) → Quarantine.add(id, "qa", <first failing check: "collar" |
"offset" | "valid" | "crs">, failures joined). Thumbnail: `gdal_translate -q -of PNG -outsize
512 0 -b 1 -b 2 -b 3 <clipped> reports/quarantine/<id>.png`.

## Tests
- analyze_pixels on hand-built arrays: clean (neatline at depth 0) → [0,0,0,0]; 3 px white
  strip before a dark line on W → collar W = 3; all-white interior map with neatline at 0 → 0.
- Integration with fixtures: clip them first by calling gdalwarp directly through core::Gdal
  (same command as the clip spec, zoom 11 res) inside the test — do not depend on the clip
  crate. sheet_a_nad27 + sheet_b_nad27 → both pass, seam a|b "EW" passes (gap 0, overlap ≤1).
  sheet_a_shifted (georef +300 m in x, i.e. ~4 px at z11) → collar on W > 1 → fails "collar",
  run_qa quarantines it, thumbnail exists, qa.json written. With qa_accept → accepted_override,
  not quarantined.

### Content checks (2026-11-28)
- Title block (plan stage, `qa.title_check`): OCR of the top-right title (x 45-100%, y 0-5.5%)
  and bottom-right corner label (x 55-100%, y 91.5-100%) of the raw scan (local download, else
  windowed /vsicurl/ read). Match = catalog name (MOUNT/MT, SAINT/ST, FORT/FT, MOUNTAIN/MTN
  variants) in the text; Mismatch = a different "<NAME> QUADRANGLE" read at least twice;
  else Uncertain (kept). Mismatches go to `catalog/content_check.json` `excluded` and the plan is
  rebuilt (up to 5 rounds). Verdicts cached per scan (`TITLE_VERSION`).
- Duplicate content (after QA, `qa.duplicate_check`): 48x60 grey, minus 7x7 box blur, 4 px
  margin dropped, i8; Pearson >= 0.5 against any stored fingerprint of another cell is a pair.
  Tennessee: copied map 0.865, best different-quad pair 0.152. The scan whose title is not
  `Match` is excluded (if exactly one is confirmed), then one Plan/Fetch/Clip/QA pass; otherwise
  counted for review (exit 1). Pruned sheets are fingerprinted from the layer COG window.

## Precomputed `qa_stats`, pure-Rust padded reads, & batched rings (added)
`check_sheet` reuses `ClippedSheet.qa_stats` when `qa_stats.white_threshold == cfg.qa.white_threshold`, skipping clipped raster decompression completely. Otherwise (e.g., threshold override or legacy sidecar), `raster::read_rgba_bsq` decodes in Rust. For seam alpha checks—including `±4 px` strips whose window overhangs a sheet edge—`raster::read_alpha_window_padded` reads overlapping TIFF chunks and zero-pads out-of-bounds pixels in Rust without falling back to `gdal_translate -projwin` subprocesses, and `run_qa` batches all pending sheets' 25-point densified neatline `to_3857` transforms once per EPSG instead of spawning `gdaltransform` per sheet.

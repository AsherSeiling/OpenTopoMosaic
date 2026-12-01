use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Neatline bounds in degrees, in the map's own datum (NAD27 or NAD83).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Bounds {
    pub fn intersects(&self, o: &Bounds) -> bool {
        self.west < o.east && self.east > o.west && self.south < o.north && self.north > o.south
    }
    pub fn contains_point(&self, lon: f64, lat: f64) -> bool {
        lon >= self.west && lon <= self.east && lat >= self.south && lat <= self.north
    }
    pub fn center(&self) -> (f64, f64) {
        ((self.west + self.east) / 2.0, (self.south + self.north) / 2.0)
    }
    /// Stable cell identity: bounds rounded to 1e-5 deg (~1 m).
    pub fn cell_key(&self) -> String {
        format!("{:.5}_{:.5}_{:.5}_{:.5}", self.west, self.south, self.east, self.north)
    }
}

/// Geodetic datum class. Catalog values "NAD27", "NAD" (pre-1927 North American
/// Datum, georeferenced by USGS on NAD27) and "Unstated" all map to Nad27 —
/// verified on Putnam-area samples: every such GeoTIFF carries a NAD27 CRS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Datum {
    Nad27,
    Nad83,
    Other(String),
}

impl Datum {
    pub fn from_catalog(s: &str) -> Datum {
        match s.trim().to_ascii_uppercase().as_str() {
            "NAD27" | "NAD" | "UNSTATED" | "" => Datum::Nad27,
            "NAD83" => Datum::Nad83,
            other => Datum::Other(other.to_string()),
        }
    }
    /// Classify a GDAL WKT / datum name string, e.g. "North American Datum 1927".
    pub fn from_wkt(wkt: &str) -> Datum {
        let u = wkt.to_ascii_uppercase();
        if u.contains("NORTH AMERICAN DATUM 1927") || u.contains("NAD27") || u.contains("NAD_1927") {
            Datum::Nad27
        } else if u.contains("NORTH AMERICAN DATUM 1983") || u.contains("NAD83") || u.contains("NAD_1983") {
            Datum::Nad83
        } else {
            Datum::Other(wkt.chars().take(80).collect())
        }
    }
    /// Geographic CRS used to express the neatline cutline.
    pub fn geographic_epsg(&self) -> Option<u32> {
        match self {
            Datum::Nad27 => Some(4267),
            Datum::Nad83 => Some(4269),
            Datum::Other(_) => None,
        }
    }
}

/// One scanned HTMC sheet (one row of the catalog).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
    pub scan_id: u64,
    pub map_name: String,
    pub state: String,
    pub scale: u32,
    pub bounds: Bounds,
    /// "Date on map" — the edition date used for epoch selection.
    pub date_on_map: Option<i32>,
    pub imprint_year: Option<i32>,
    /// Raw catalog datum string ("NAD27", "NAD", "Unstated", "NAD83").
    pub datum: String,
    pub projection: String,
    /// "Standard" or "Advance".
    pub print_release: String,
    pub publishers: String,
    pub grid_size: String,
    pub geotiff_url: String,
    /// Catalog `variations`: map type(s), comma-separated ("Woodland", "OrthophotoQuad",
    /// "ShadedRelief,OrthophotoQuad", "Planimetric", "None"). Empty when unknown.
    #[serde(default)]
    pub variations: String,
}

impl Sheet {
    pub fn cell_key(&self) -> String {
        self.bounds.cell_key()
    }
    /// True if any of the sheet's catalog variations is in `names` (case-insensitive).
    pub fn has_variation(&self, names: &[String]) -> bool {
        self.variations.split(',').map(str::trim).any(|v| names.iter().any(|n| n.eq_ignore_ascii_case(v)))
    }
    pub fn catalog_datum(&self) -> Datum {
        Datum::from_catalog(&self.datum)
    }
}

/// Output of `plan`: what to fetch, clip and mosaic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub aoi_name: String,
    pub created: String,
    /// Every sheet used by at least one layer, keyed by scan_id.
    pub sheets: BTreeMap<u64, Sheet>,
    /// scan_id -> band name.
    pub sheet_band: BTreeMap<u64, String>,
    pub layers: Vec<PlannedLayer>,
}

/// One (epoch, band) mosaic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedLayer {
    pub epoch: String,
    pub band: String,
    /// False when the decade policy suppresses this layer (still reported).
    pub publish: bool,
    /// Fraction of the band's available AOI area covered by the selection (0..1).
    pub coverage: f64,
    /// Fraction of the whole AOI covered by the selection (0..1).
    pub aoi_coverage: f64,
    /// VRT source order: first = bottom, last = drawn on top.
    pub sheets: Vec<u64>,
    /// Cell keys intersecting the AOI that have no edition for this epoch.
    pub missing_cells: Vec<String>,
}

impl Plan {
    pub fn layer(&self, epoch: &str, band: &str) -> Option<&PlannedLayer> {
        self.layers.iter().find(|l| l.epoch == epoch && l.band == band)
    }
}

/// Sidecar written by `clip` next to each clipped sheet (`<scan_id>.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClippedSheet {
    pub scan_id: u64,
    pub band: String,
    /// Absolute path of the EPSG:3857 ZSTD GeoTIFF (RGB + alpha).
    pub path: String,
    /// Hash key of all inputs; a matching key means the output is reusable.
    pub hash: String,
    /// Web-mercator zoom level whose resolution was used.
    pub zoom: u8,
    /// Output pixel size in EPSG:3857 metres.
    pub res: f64,
    /// Measured native pixel size, converted to EPSG:3857 metres at the sheet centre.
    pub native_res_3857: f64,
    /// Datum read from the source file's CRS.
    pub file_datum: Datum,
    /// Output extent in EPSG:3857: [minx, miny, maxx, maxy].
    pub extent: [f64; 4],
    pub width: u32,
    pub height: u32,
    pub seconds: f64,
    pub raw_bytes: u64,
    /// The GeoTIFF at `path` was deleted after mosaicking (mosaic.prune_clipped).
    #[serde(default)]
    pub pruned: bool,
    /// Colour correction applied in the clip warp (anchors measured on the raw scan).
    #[serde(default)]
    pub color: Option<crate::color::SheetColor>,
    /// Distortion correction applied in the clip warp (neatline-fitted GCP polynomial).
    #[serde(default)]
    pub distortion: Option<crate::distortion::Correction>,
    /// Precomputed QA border/footprint metrics from clip's uncompressed buffer so QA skips ZSTD decoding.
    #[serde(default)]
    pub qa_stats: Option<QaPixelStats>,
    /// Precomputed UTM/PLSS grid-removal result baked into the clipped raster during clip.
    #[serde(default)]
    pub grid: Option<ClippedGridRecord>,
}

/// Grid removal metadata baked into a clipped sheet when `remove_grid` runs in `clip`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClippedGridRecord {
    pub version: u32,
    pub allow_red: bool,
    pub report: crate::grid::SheetGrid,
}

/// Edge collar residue and valid-pixel bounding metrics computed on a sheet's clipped RGBA buffer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QaPixelStats {
    pub white_threshold: u8,
    pub collar_px: [u32; 4],
    pub neatline_found: [bool; 4],
    pub valid_bbox: Option<[usize; 4]>,
    pub valid_count: usize,
}

const QA_MAX_DEPTH: usize = 8;
const QA_DARK: u8 = 110;

fn qa_edge_residue(
    rgba: &[u8],
    wh: usize,
    lines: usize,
    len: usize,
    white: u8,
    idx: impl Fn(usize, usize) -> usize,
) -> (u32, bool) {
    let alpha = &rgba[3 * wh..4 * wh];
    let (r, g, b) = (&rgba[..wh], &rgba[wh..2 * wh], &rgba[2 * wh..3 * wh]);
    let mut n = [0usize; QA_MAX_DEPTH + 1];
    let mut nwhite = [0usize; QA_MAX_DEPTH + 1];
    let mut ndark = [0usize; QA_MAX_DEPTH + 1];
    for line in 0..lines {
        let Some(first) = (0..len).find(|&i| alpha[idx(line, i)] > 0) else { continue };
        for d in 0..=QA_MAX_DEPTH {
            let i = first + d;
            if i >= len {
                break;
            }
            let p = idx(line, i);
            if alpha[p] == 0 {
                continue;
            }
            n[d] += 1;
            if r[p] >= white && g[p] >= white && b[p] >= white {
                nwhite[d] += 1;
            }
            if r[p] < QA_DARK && g[p] < QA_DARK && b[p] < QA_DARK {
                ndark[d] += 1;
            }
        }
    }
    let frac = |c: &[usize], d: usize| if n[d] == 0 { 0.0 } else { c[d] as f64 / n[d] as f64 };
    let leading = |thr: f64, upto: usize| (0..upto).take_while(|&d| frac(&nwhite, d) >= thr).count() as u32;
    match (0..=QA_MAX_DEPTH).find(|&d| frac(&ndark, d) >= 0.5) {
        Some(k) => {
            let all = (0..k).all(|d| frac(&nwhite, d) >= 0.6);
            (if all { k as u32 } else { leading(0.6, k) }, true)
        }
        None => (leading(0.9, QA_MAX_DEPTH + 1), false),
    }
}

/// Analyze band-sequential RGBA (`[R|G|B|A]`, `4 * width * height`) for collar residue and valid bbox.
pub fn analyze_rgba_bsq(rgba: &[u8], width: usize, height: usize, white: u8) -> QaPixelStats {
    let wh = width * height;
    assert!(rgba.len() >= 4 * wh, "rgba buffer too small");
    let alpha = &rgba[3 * wh..4 * wh];
    let (mut c0, mut r0, mut c1, mut r1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    let mut count = 0usize;
    for row in 0..height {
        for col in 0..width {
            if alpha[row * width + col] > 0 {
                count += 1;
                c0 = c0.min(col);
                c1 = c1.max(col);
                r0 = r0.min(row);
                r1 = r1.max(row);
            }
        }
    }
    let valid_bbox = if count > 0 { Some([c0, r0, c1, r1]) } else { None };
    let w = width;
    let h = height;
    let n = qa_edge_residue(rgba, wh, w, h, white, |l, i| i * w + l);
    let e = qa_edge_residue(rgba, wh, h, w, white, |l, i| l * w + (w - 1 - i));
    let s = qa_edge_residue(rgba, wh, w, h, white, |l, i| (h - 1 - i) * w + l);
    let west = qa_edge_residue(rgba, wh, h, w, white, |l, i| l * w + i);
    QaPixelStats {
        white_threshold: white,
        collar_px: [n.0, e.0, s.0, west.0],
        neatline_found: [n.1, e.1, s.1, west.1],
        valid_bbox,
        valid_count: count,
    }
}

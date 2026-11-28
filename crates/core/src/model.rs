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
}

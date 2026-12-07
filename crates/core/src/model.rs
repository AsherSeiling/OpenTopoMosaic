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
///
/// The regional datums (Old Hawaiian, Puerto Rico, Guam 1963, American Samoa 1962) are
/// transformed to NAD83 through NADCON5 grids exactly like NAD27; a datum whose grid is
/// missing on this machine is unsupported (see `Gdal::supports`), never a ballpark shift.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Datum {
    Nad27,
    Nad83,
    OldHawaiian,
    PuertoRico,
    Guam1963,
    AmericanSamoa1962,
    Other(String),
}

impl Datum {
    /// Datums handled through a regional NADCON5 grid (everything but NAD27/NAD83/Other).
    pub const REGIONAL: [Datum; 4] = [Datum::OldHawaiian, Datum::PuertoRico, Datum::Guam1963, Datum::AmericanSamoa1962];

    /// Regional datum that a generic NAD27 catalog label stands for in `state` (None elsewhere).
    pub fn regional_for_state(state: &str) -> Option<Datum> {
        match state.trim().to_ascii_uppercase().as_str() {
            "HAWAII" | "HI" => Some(Datum::OldHawaiian),
            _ => None,
        }
    }

    pub fn from_catalog(s: &str) -> Datum {
        match s.trim().to_ascii_uppercase().as_str() {
            "NAD27" | "NAD" | "UNSTATED" | "" => Datum::Nad27,
            "NAD83" => Datum::Nad83,
            "OLD HAWAIIAN" => Datum::OldHawaiian,
            "PUERTO RICO" => Datum::PuertoRico,
            "GUAM 1963" => Datum::Guam1963,
            "AMERICAN SAMOA 1962" => Datum::AmericanSamoa1962,
            other => Datum::Other(other.to_string()),
        }
    }
    /// Classify a GDAL WKT / datum name string, e.g. "North American Datum 1927".
    pub fn from_wkt(wkt: &str) -> Datum {
        let u = wkt.to_ascii_uppercase().replace('_', " ");
        if u.contains("NORTH AMERICAN DATUM 1927") || u.contains("NAD27") || u.contains("NAD 1927") {
            Datum::Nad27
        } else if u.contains("NORTH AMERICAN DATUM 1983") || u.contains("NAD83") || u.contains("NAD 1983") {
            Datum::Nad83
        } else if u.contains("OLD HAWAIIAN") {
            Datum::OldHawaiian
        } else if u.contains("PUERTO RICO") {
            Datum::PuertoRico
        } else if u.contains("GUAM 1963") {
            Datum::Guam1963
        } else if u.contains("AMERICAN SAMOA 1962") {
            Datum::AmericanSamoa1962
        } else {
            Datum::Other(wkt.chars().take(80).collect())
        }
    }
    /// Geographic CRS used to express the neatline cutline.
    pub fn geographic_epsg(&self) -> Option<u32> {
        match self {
            Datum::Nad27 => Some(4267),
            Datum::Nad83 => Some(4269),
            Datum::OldHawaiian => Some(4135),
            Datum::PuertoRico => Some(4139),
            Datum::Guam1963 => Some(4675),
            Datum::AmericanSamoa1962 => Some(4169),
            Datum::Other(_) => None,
        }
    }
    /// True for the datums transformed through a regional NADCON5 grid.
    pub fn is_regional(&self) -> bool {
        matches!(self, Datum::OldHawaiian | Datum::PuertoRico | Datum::Guam1963 | Datum::AmericanSamoa1962)
    }
    /// Short display / report name ("NAD27", "Old Hawaiian", ...).
    pub fn name(&self) -> String {
        match self {
            Datum::Nad27 => "NAD27".into(),
            Datum::Nad83 => "NAD83".into(),
            Datum::OldHawaiian => "Old Hawaiian".into(),
            Datum::PuertoRico => "Puerto Rico".into(),
            Datum::Guam1963 => "Guam 1963".into(),
            Datum::AmericanSamoa1962 => "American Samoa 1962".into(),
            Datum::Other(s) => s.clone(),
        }
    }
    /// WKT2 `BASEGEOGCRS[...]` for a regional datum (Clarke 1866 based, with its EPSG id), used to
    /// re-label a USGS scan whose CRS says "NAD27" although its coordinates are on the map datum.
    pub fn base_geogcrs_wkt(&self) -> Option<String> {
        let (name, id) = match self {
            Datum::OldHawaiian => ("Old Hawaiian", 4135),
            Datum::PuertoRico => ("Puerto Rico", 4139),
            Datum::Guam1963 => ("Guam 1963", 4675),
            Datum::AmericanSamoa1962 => ("American Samoa 1962", 4169),
            _ => return None,
        };
        Some(format!(
            "BASEGEOGCRS[\"{name}\",DATUM[\"{name}\",ELLIPSOID[\"Clarke 1866\",6378206.4,294.978698213898,LENGTHUNIT[\"metre\",1]]],PRIMEM[\"Greenwich\",0,ANGLEUNIT[\"degree\",0.0174532925199433]],ID[\"EPSG\",{id}]]"
        ))
    }
    /// Return `wkt` (a projected CRS in WKT2) with its base geographic CRS replaced by this
    /// datum's. None when the datum is not regional or the WKT has no `BASEGEOGCRS` block.
    pub fn relabel_projected_wkt(&self, wkt: &str) -> Option<String> {
        let repl = self.base_geogcrs_wkt()?;
        let start = wkt.find("BASEGEOGCRS[")?;
        let mut depth = 0i32;
        let mut in_str = false;
        for (i, c) in wkt[start..].char_indices() {
            match c {
                '"' => in_str = !in_str,
                '[' if !in_str => depth += 1,
                ']' if !in_str => {
                    depth -= 1;
                    if depth == 0 {
                        let end = start + i + 1;
                        return Some(format!("{}{}{}", &wkt[..start], repl, &wkt[end..]));
                    }
                }
                _ => {}
            }
        }
        None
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
    /// Map datum of the sheet. The generic labels ("NAD", "NAD27", "Unstated") of a Hawaii sheet
    /// mean Old Hawaiian (every USGS Hawaii map before NAD83 sits on it; the catalog has no real
    /// NAD27 Hawaii sheet), see `Datum::regional_for_state`. Without that, such a sheet would be
    /// transformed NAD27 -> NAD83, which has no grid in Hawaii (identity), and land ~0.003 deg
    /// (~300 m) off its Old Hawaiian neighbours.
    pub fn catalog_datum(&self) -> Datum {
        let d = Datum::from_catalog(&self.datum);
        match d {
            Datum::Nad27 => Datum::regional_for_state(&self.state).unwrap_or(d),
            _ => d,
        }
    }
    /// True when `geotiff_url` is a GeoPDF (`.pdf`): the catalog row has no published GeoTIFF
    /// ("Unregistered") and `catalog` substituted the GeoPDF `product_url`. `fetch` rasterises
    /// such a scan to a GeoTIFF; `clip` georeferences it from the PDF's own registration,
    /// refined by the neatline fit, and quarantines it unless that fit is confident.
    pub fn is_geopdf(&self) -> bool {
        is_geopdf_url(&self.geotiff_url)
    }
}

/// See `Sheet::is_geopdf`: the URL path (query ignored) ends in `.pdf`.
pub fn is_geopdf_url(url: &str) -> bool {
    let u = url.trim();
    u.split(['?', '#']).next().unwrap_or(u).to_ascii_lowercase().ends_with(".pdf")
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
    /// Gap-fill sheets (same-scale / coarser fallback tiers) that are filler in every layer using
    /// them: the part of the footprint they were selected for. Clip cuts them to this region.
    /// Primary sheets (and sheets primary in any layer) have no entry.
    #[serde(default)]
    pub fill_regions: BTreeMap<u64, FillRegion>,
}

/// Region of a gap-fill sheet that is actually used: DISJOINT axis-aligned rectangles
/// `[west, south, east, north]` in geographic degrees (the sheet's map datum; the margin that
/// dilates the region is far larger than any datum shift), already clamped to the sheet footprint.
/// Disjointness matters: the cutline is a MultiPolygon rasterised even-odd.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FillRegion {
    pub rects: Vec<[f64; 4]>,
}

impl FillRegion {
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }
    /// Total area in square degrees.
    pub fn area_deg2(&self) -> f64 {
        self.rects.iter().map(|r| (r[2] - r[0]) * (r[3] - r[1])).sum()
    }
    /// Envelope `[west, south, east, north]`; None when empty.
    pub fn envelope(&self) -> Option<[f64; 4]> {
        let mut it = self.rects.iter();
        let first = *it.next()?;
        Some(it.fold(first, |e, r| [e[0].min(r[0]), e[1].min(r[1]), e[2].max(r[2]), e[3].max(r[3])]))
    }
    /// True when (lon, lat) lies inside one of the rectangles.
    pub fn contains(&self, lon: f64, lat: f64) -> bool {
        self.rects.iter().any(|r| lon >= r[0] && lon <= r[2] && lat >= r[1] && lat <= r[3])
    }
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
    /// Gap-fill region the sheet was clipped to (alpha = 0 outside); None for primary sheets.
    #[serde(default)]
    pub fill_region: Option<FillRegion>,
    /// `Some("self")` for a GeoPDF scan georeferenced by clip from the PDF's own registration (confirmed by the
    /// neatline fit); None for ordinary registered GeoTIFFs. Informational only: not part of the clip input hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub georef: Option<String>,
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

#[cfg(test)]
mod datum_tests {
    use super::*;

    fn sheet_in(state: &str, datum: &str) -> Sheet {
        Sheet {
            scan_id: 1,
            map_name: "x".into(),
            state: state.into(),
            scale: 62500,
            bounds: Bounds { west: -155.75, south: 20.0, east: -155.5, north: 20.25 },
            date_on_map: Some(1916),
            imprint_year: None,
            datum: datum.into(),
            projection: String::new(),
            print_release: String::new(),
            publishers: String::new(),
            grid_size: String::new(),
            geotiff_url: String::new(),
            variations: String::new(),
        }
    }

    #[test]
    fn generic_nad27_labels_in_hawaii_mean_old_hawaiian() {
        for label in ["NAD", "NAD27", "Unstated", ""] {
            assert_eq!(sheet_in("Hawaii", label).catalog_datum(), Datum::OldHawaiian, "{label}");
            assert_eq!(sheet_in("Tennessee", label).catalog_datum(), Datum::Nad27, "{label}");
        }
        assert_eq!(sheet_in("Hawaii", "NAD83").catalog_datum(), Datum::Nad83);
        assert_eq!(sheet_in("Hawaii", "Old Hawaiian").catalog_datum(), Datum::OldHawaiian);
        assert_eq!(sheet_in("Hawaii", "Regional").catalog_datum(), Datum::Other("REGIONAL".into()));
    }

    #[test]
    fn catalog_and_wkt_strings_map_to_regional_datums() {
        assert_eq!(Datum::from_catalog("Old Hawaiian"), Datum::OldHawaiian);
        assert_eq!(Datum::from_catalog("Puerto Rico"), Datum::PuertoRico);
        assert_eq!(Datum::from_catalog("Guam 1963"), Datum::Guam1963);
        assert_eq!(Datum::from_catalog("American Samoa 1962"), Datum::AmericanSamoa1962);
        assert_eq!(Datum::from_catalog("Astronomical"), Datum::Other("ASTRONOMICAL".into()));
        assert_eq!(Datum::from_catalog("Unstated"), Datum::Nad27);
        assert_eq!(Datum::from_wkt("GEOGCRS[\"Old_Hawaiian\"]"), Datum::OldHawaiian);
        assert_eq!(Datum::from_wkt("DATUM[\"American Samoa 1962\"]"), Datum::AmericanSamoa1962);
        assert_eq!(Datum::OldHawaiian.geographic_epsg(), Some(4135));
        assert_eq!(Datum::PuertoRico.geographic_epsg(), Some(4139));
        assert_eq!(Datum::Guam1963.geographic_epsg(), Some(4675));
        assert_eq!(Datum::AmericanSamoa1962.geographic_epsg(), Some(4169));
        assert!(Datum::Other("x".into()).geographic_epsg().is_none());
        assert!(Datum::REGIONAL.iter().all(|d| d.is_regional()));
    }

    #[test]
    fn relabel_replaces_only_the_base_geographic_crs() {
        let wkt = "PROJCRS[\"p\",BASEGEOGCRS[\"NAD27\",DATUM[\"North American Datum 1927\",ELLIPSOID[\"Clarke 1866\",6378206.4,294.9,LENGTHUNIT[\"metre\",1]]],PRIMEM[\"Greenwich\",0]],CONVERSION[\"poly\",METHOD[\"Polyconic\"],PARAMETER[\"x[0]\",1]],CS[Cartesian,2]]";
        let out = Datum::OldHawaiian.relabel_projected_wkt(wkt).unwrap();
        assert!(out.contains("BASEGEOGCRS[\"Old Hawaiian\""));
        assert!(!out.contains("NAD27"));
        assert!(out.contains("CONVERSION[\"poly\",METHOD[\"Polyconic\"],PARAMETER[\"x[0]\",1]],CS[Cartesian,2]]"));
        assert_eq!(Datum::from_wkt(&out), Datum::OldHawaiian);
        assert!(Datum::Nad27.relabel_projected_wkt(wkt).is_none());
        assert!(Datum::OldHawaiian.relabel_projected_wkt("GEOGCRS[\"x\"]").is_none());
    }
}

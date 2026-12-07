# Spec: histopo-catalog

Ingest the USGS bulk HTMC metadata into SQLite with an R*Tree on bounds; schema-check on every
sync; fall back to the TNM Access API when the bulk file can't be fetched/parsed.

## Source facts (verified 2026-11-27)
- Bulk URL `https://thor-f5.er.usgs.gov/ngtoc/metadata/misc/topomaps_all.zip` (~96 MB) is a zip
  that CONTAINS `historicaltopo.zip`, which contains `historicaltopo.csv` (~185 MB, ~186k rows,
  UTF-8, header row, RFC4180 quoting — `geom_wkt` contains commas inside quotes).
- Header (43 columns, order may change — always look up by name):
  `scan_id,product_inventory_uuid,series,edition,map_name,primary_state,westbc,eastbc,northbc,southbc,geom_wkt,date_on_map,imprint_year,survey_year,field_check_year,edit_year,aerial_photo_year,photo_inspection_year,photo_revision_year,metadata_date,print_releases,variations,datum,projection,publishers,languages,map_scale,gnis_cell_id,gnis_cell_name,gnis_primary_state,grid_size,cell_type,state_list,county_list,page_width_inches,page_height_inches,product_filename,product_filesize,product_url,thumbnail_url,geotiff_url,metadata_url,sciencebase_url`
- `product_filesize` is the GeoPDF size — do not use it for GeoTIFF checks.
- TNM API: `GET {tnm_api_url}?datasets=Historical%20Topographic%20Maps&bbox=W,S,E,N&max=N&offset=K&outputFormat=JSON`
  → `{"total": n, "items": [...]}`; item fields used: `title`, `publicationDate` ("1943-01-01"),
  `boundingBox{minX,maxX,minY,maxY}`, `urls.GeoTIFF`, `vendorMetaUrl`. The GeoTIFF filename encodes
  `{ST}_{Map%20Name}_{scan_id}_{year}_{scale}_geo.tif` (e.g. `TN_Cookeville_149610_1943_100000_geo.tif`).
  See `tests/fixtures/tnm_sample.json`.

## Public API (`src/lib.rs`)
```rust
pub const REQUIRED_COLUMNS: &[&str] = &["scan_id","map_name","primary_state","westbc","eastbc",
  "northbc","southbc","date_on_map","imprint_year","datum","projection","print_releases",
  "publishers","map_scale","grid_size","geotiff_url"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub source: String,            // "bulk" | "tnm" | "cached"
    pub url: String,
    pub rows_read: u64,
    pub rows_inserted: u64,
    pub rows_skipped: u64,
    pub skipped_examples: Vec<String>,   // up to 10 "scan_id: reason"
    pub columns: Vec<String>,            // header as found
    pub schema_ok: bool,
    pub warnings: Vec<String>,           // e.g. bulk failure reason when falling back
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub seconds: f64,
    pub synced_at: String,               // RFC3339
}

pub struct Catalog { /* rusqlite::Connection */ }
impl Catalog {
    pub fn open(db: &Path) -> Result<Catalog>;          // creates dirs + schema if missing
    /// Schema-check the header (all REQUIRED_COLUMNS present, else Err listing missing ones),
    /// then replace ALL rows in one transaction.
    pub fn ingest_csv<R: std::io::Read>(&mut self, reader: R, source_url: &str) -> Result<SyncReport>;
    /// Open the outer zip, find `historicaltopo.zip` (or any inner zip / csv whose name contains
    /// "historicaltopo"), stream the CSV into ingest_csv. Nested zip may be read into memory.
    pub fn ingest_bulk_zip(&mut self, zip_path: &Path, source_url: &str) -> Result<SyncReport>;
    /// Fallback: upsert rows parsed from one TNM API JSON page. Returns rows inserted.
    pub fn ingest_tnm_json(&mut self, json: &str) -> Result<u64>;
    /// Sheets whose bounds strictly intersect `b` (edge-touching excluded). Uses the R*Tree
    /// then re-checks with the exact f64 bounds (rtree stores f32, rounded outward).
    pub fn query_bbox(&self, b: &Bounds) -> Result<Vec<Sheet>>;
    pub fn get(&self, scan_id: u64) -> Result<Option<Sheet>>;
    pub fn count(&self) -> Result<u64>;
    pub fn last_sync(&self) -> Result<Option<SyncReport>>; // stored as JSON in a meta table
    pub fn record_sync(&self, r: &SyncReport) -> Result<()>;
}

/// Download (conditional GET with If-None-Match / If-Modified-Since from the last sync unless
/// `force`) to `layout.catalog_raw_dir()/topomaps_all.zip` (write to .part then rename), ingest,
/// record. HTTP 304 => source "cached", no re-ingest. On any bulk failure (HTTP, zip, schema) and
/// `fallback_bbox` is Some: page through the TNM API for that bbox (max=500 per page) and ingest
/// those (source "tnm", warnings include the bulk error). Writes nothing to reports/ (CLI does).
pub fn sync(cfg: &Config, layout: &Layout, force: bool, fallback_bbox: Option<Bounds>) -> Result<SyncReport>;

/// Sync only if the db is missing, empty, or last sync older than cfg.catalog.max_age_days.
pub fn ensure_fresh(cfg: &Config, layout: &Layout, fallback_bbox: Option<Bounds>) -> Result<Option<SyncReport>>;
```
Use `reqwest::blocking` with a generic User-Agent `histopo/0.1` (no personal info), timeout 600 s.

## SQLite schema
- `sheets(scan_id INTEGER PRIMARY KEY, map_name, state, scale INTEGER, west REAL, south REAL,
  east REAL, north REAL, date_on_map INTEGER NULL, imprint_year INTEGER NULL, datum, projection,
  print_release, publishers, grid_size, geotiff_url, source TEXT, variations TEXT)`.
  `variations` (map type, optional CSV column) was added in schema 2: older databases get the
  column via ALTER TABLE and are re-ingested from the cached bulk zip on the next sync
  (`meta.schema_version`).
- `CREATE VIRTUAL TABLE sheets_rtree USING rtree(id, minx, maxx, miny, maxy)` (id = scan_id).
  rusqlite `bundled` includes RTREE.
- `CREATE INDEX IF NOT EXISTS idx_sheets_state_scale ON sheets(state, scale)` speeds up state/scale startup filtering; `ingest_csv` uses `tx.prepare_cached` directly on CSV slices without per-row heap `Sheet`/`String` allocations.
- `meta(key TEXT PRIMARY KEY, value TEXT)` — `last_sync` = SyncReport JSON.

## Row mapping / edge cases
- CSV → Sheet: `primary_state`→state, `map_scale`→scale, `print_releases`→print_release,
  bounds from westbc/southbc/eastbc/northbc. Trim strings.
- Skip (count + example) rows with: unparsable scan_id/scale/bounds, west>=east or south>=north,
  empty geotiff_url. Blank/unparsable `date_on_map` or `imprint_year` → NULL (keep the row).
- Years may be like "1955" or "1955.0" — parse leading integer; accept 1800..=2100 only.
- TNM item → Sheet: parse filename from `urls.GeoTIFF` (percent-decode `%20`): state, map_name,
  scan_id, year (→ date_on_map), scale. datum "Unstated", projection "", print_release
  "Standard", publishers "", grid_size from `extent`, imprint None. Skip items without GeoTIFF.

## Tests (fixtures in tests/fixtures/)
- `htmc_sample.csv`: 18 rows incl. scan_id 999001 (blank date → kept, NULL) and 999002 (bad
  bounds → skipped). Assert inserted=17, skipped=1, row 143684 round-trips (Baxter, 24000,
  date 1955, imprint 1956, NAD27, bounds -85.75,36.125,-85.625,36.25).
- `htmc_bad_schema.csv`: `date_on_map` renamed → ingest_csv errors and names the column.
- `topomaps_sample.zip`: nested zip → ingest_bulk_zip works.
- query_bbox: Putnam bbox (-85.809349,35.978492,-85.100213,36.305146) returns Baxter; a bbox that
  only touches a sheet edge does not return it.
- `tnm_sample.json`: 3 items parsed (scan_id 149610 Cookeville 1943 100000 present).
- Re-ingest replaces rows (count stable). last_sync round-trip.
- `#[ignore]` network test for `sync` against the real URL is fine.

## GeoPDF link of "Unregistered" scans (`SCHEMA_VERSION = 3`)
115 CONUS+ rows of the bulk CSV (2026-12: 46 x 1:100k 30x60', 29 x 1:24k 7.5', 13 x 1:25k 7.5', 4 x 1:62.5k, ...)
have `geotiff_url = "Unregistered"`: no GeoTIFF is published, but `product_url` is a TerraGo **GeoPDF**
(`prd-tnm.s3.amazonaws.com/.../PDF/<ST>/<scale>/<ST>_<Name>_<id>_<year>_<scale>_geo.pdf`, ~6-33 MB) whose
embedded scan tiles are ~616-660 ppi and which carries its own georeferencing (sampled: Mahukona, Keawanui
Bay, Puu Hou, Centerville Landing TN, Eau Claire 1:250k all registered; datum labelled in the PDF's CRS).
- New nullable column `product_url`; `Catalog::open` adds it to v2 databases (`ALTER TABLE`), `schema_version`
  stays 2 until a re-ingest, `ensure_fresh` re-ingests the cached bulk zip offline when the version is below 3.
- `geotiff_url` keeps its meaning in the DB. `row_to_sheet` hands out `Sheet.geotiff_url = product_url`
  **only** when the stored `geotiff_url` is not http and `product_url` is an http `.pdf`; such a sheet reports
  `Sheet::is_geopdf()` (URL path ends in `.pdf`). Rows without a PDF link keep `"Unregistered"` (unusable).
- Tests: `unregistered_rows_expose_the_geopdf_as_their_raster`, `v2_database_gains_product_url_and_needs_reingest`.

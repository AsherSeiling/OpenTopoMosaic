//! histopo-catalog: USGS HTMC bulk metadata -> SQLite (+R*Tree), with TNM API fallback.

use anyhow::{anyhow, bail, Context, Result};
use histopo_core::{is_geopdf_url, Bounds, Config, Layout, Sheet};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

pub const REQUIRED_COLUMNS: &[&str] = &[
    "scan_id", "map_name", "primary_state", "westbc", "eastbc", "northbc", "southbc", "date_on_map",
    "imprint_year", "datum", "projection", "print_releases", "publishers", "map_scale", "grid_size",
    "geotiff_url",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub source: String,
    pub url: String,
    pub rows_read: u64,
    pub rows_inserted: u64,
    pub rows_skipped: u64,
    pub skipped_examples: Vec<String>,
    pub columns: Vec<String>,
    pub schema_ok: bool,
    pub warnings: Vec<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub seconds: f64,
    pub synced_at: String,
}

pub struct Catalog {
    conn: Connection,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sheets(
  scan_id INTEGER PRIMARY KEY, map_name TEXT, state TEXT, scale INTEGER,
  west REAL, south REAL, east REAL, north REAL,
  date_on_map INTEGER NULL, imprint_year INTEGER NULL,
  datum TEXT, projection TEXT, print_release TEXT, publishers TEXT, grid_size TEXT,
  geotiff_url TEXT, source TEXT, variations TEXT NOT NULL DEFAULT '', product_url TEXT NULL);
CREATE VIRTUAL TABLE IF NOT EXISTS sheets_rtree USING rtree(id, minx, maxx, miny, maxy);
CREATE INDEX IF NOT EXISTS idx_sheets_state_scale ON sheets(state, scale);
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
";

const SELECT_COLS: &str = "scan_id, map_name, state, scale, west, south, east, north, date_on_map, \
imprint_year, datum, projection, print_release, publishers, grid_size, geotiff_url, variations, product_url";

/// Catalog schema version; a database below it is re-ingested from the cached bulk zip.
const SCHEMA_VERSION: i64 = 3;

fn row_to_sheet(r: &rusqlite::Row) -> rusqlite::Result<Sheet> {
    let mut sheet = Sheet {
        scan_id: r.get::<_, i64>(0)? as u64,
        map_name: r.get(1)?,
        state: r.get(2)?,
        scale: r.get::<_, i64>(3)? as u32,
        bounds: Bounds { west: r.get(4)?, south: r.get(5)?, east: r.get(6)?, north: r.get(7)? },
        date_on_map: r.get::<_, Option<i64>>(8)?.map(|v| v as i32),
        imprint_year: r.get::<_, Option<i64>>(9)?.map(|v| v as i32),
        datum: r.get(10)?,
        projection: r.get(11)?,
        print_release: r.get(12)?,
        publishers: r.get(13)?,
        grid_size: r.get(14)?,
        geotiff_url: r.get(15)?,
        variations: r.get::<_, Option<String>>(16)?.unwrap_or_default(),
    };
    // No published GeoTIFF ("Unregistered"): the GeoPDF is the only raster, so it takes the place of
    // `geotiff_url` (`Sheet::is_geopdf`); `select`/`fetch`/`clip` handle it from there.
    let product_url: Option<String> = r.get(17)?;
    if !is_http(&sheet.geotiff_url) {
        if let Some(p) = product_url.filter(|p| is_http(p) && is_geopdf_url(p)) {
            sheet.geotiff_url = p;
        }
    }
    Ok(sheet)
}

fn is_http(u: &str) -> bool {
    let u = u.trim();
    u.starts_with("http://") || u.starts_with("https://")
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn parse_year(s: &str) -> Option<i32> {
    let t = s.trim();
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    let y: i32 = digits.parse().ok()?;
    (1800..=2100).contains(&y).then_some(y)
}

fn insert_sheet(conn: &Connection, s: &Sheet, source: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO sheets(scan_id,map_name,state,scale,west,south,east,north,date_on_map,\
         imprint_year,datum,projection,print_release,publishers,grid_size,geotiff_url,source,variations) \
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            s.scan_id as i64, s.map_name, s.state, s.scale as i64, s.bounds.west, s.bounds.south,
            s.bounds.east, s.bounds.north, s.date_on_map, s.imprint_year, s.datum, s.projection,
            s.print_release, s.publishers, s.grid_size, s.geotiff_url, source, s.variations
        ],
    )?;
    // R*Tree stores f32; pad outward so the stored box always contains the exact one.
    const PAD: f64 = 1e-5;
    conn.execute(
        "INSERT OR REPLACE INTO sheets_rtree(id,minx,maxx,miny,maxy) VALUES(?,?,?,?,?)",
        params![
            s.scan_id as i64,
            s.bounds.west - PAD,
            s.bounds.east + PAD,
            s.bounds.south - PAD,
            s.bounds.north + PAD
        ],
    )?;
    Ok(())
}

fn valid_bounds(b: &Bounds) -> bool {
    [b.west, b.south, b.east, b.north].iter().all(|v| v.is_finite()) && b.west < b.east && b.south < b.north
}

impl Catalog {
    pub fn open(db: &Path) -> Result<Catalog> {
        if let Some(p) = db.parent() {
            std::fs::create_dir_all(p).with_context(|| format!("creating {}", p.display()))?;
        }
        let conn = Connection::open(db).with_context(|| format!("opening {}", db.display()))?;
        conn.execute_batch(SCHEMA)?;
        // v1 databases lack `variations`: add it (filled by the next ingest).
        let has_var = conn.prepare("SELECT 1 FROM pragma_table_info('sheets') WHERE name='variations'")?.exists([])?;
        if !has_var {
            conn.execute_batch("ALTER TABLE sheets ADD COLUMN variations TEXT NOT NULL DEFAULT ''")?;
        }
        // v2 databases lack `product_url` (GeoPDF link of Unregistered scans): add it (filled by the next ingest).
        let has_pu = conn.prepare("SELECT 1 FROM pragma_table_info('sheets') WHERE name='product_url'")?.exists([])?;
        if !has_pu {
            conn.execute_batch("ALTER TABLE sheets ADD COLUMN product_url TEXT NULL")?;
        }
        Ok(Catalog { conn })
    }

    /// Schema version the stored rows were ingested with (1 = before `variations`, 2 = before `product_url`).
    pub fn schema_version(&self) -> Result<i64> {
        let v: Option<String> = self.conn.query_row("SELECT value FROM meta WHERE key='schema_version'", [], |r| r.get(0)).optional()?;
        Ok(v.and_then(|v| v.parse().ok()).unwrap_or(1))
    }

    fn set_schema_version(&self) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO meta(key,value) VALUES('schema_version',?)", [SCHEMA_VERSION.to_string()])?;
        Ok(())
    }

    pub fn ingest_csv<R: Read>(&mut self, reader: R, source_url: &str) -> Result<SyncReport> {
        let t0 = Instant::now();
        let mut rdr = csv::ReaderBuilder::new().flexible(true).from_reader(reader);
        let headers: Vec<String> = rdr.headers()?.iter().map(|h| h.trim().trim_start_matches('\u{feff}').to_string()).collect();
        let missing: Vec<&str> =
            REQUIRED_COLUMNS.iter().copied().filter(|c| !headers.iter().any(|h| h == c)).collect();
        if !missing.is_empty() {
            bail!("catalog CSV schema check failed; missing required column(s): {}", missing.join(", "));
        }
        let idx = |n: &str| headers.iter().position(|h| h == n).unwrap();
        let (i_id, i_name, i_state, i_w, i_e, i_n, i_s) = (
            idx("scan_id"), idx("map_name"), idx("primary_state"), idx("westbc"), idx("eastbc"),
            idx("northbc"), idx("southbc"),
        );
        let (i_date, i_imp, i_datum, i_proj, i_pr, i_pub, i_scale, i_grid, i_url) = (
            idx("date_on_map"), idx("imprint_year"), idx("datum"), idx("projection"),
            idx("print_releases"), idx("publishers"), idx("map_scale"), idx("grid_size"), idx("geotiff_url"),
        );
        // Optional: map type (Woodland, OrthophotoQuad, Planimetric, ...).
        let i_var = headers.iter().position(|h| h == "variations");
        // Optional: GeoPDF link; the only raster of "Unregistered" scans.
        let i_prod = headers.iter().position(|h| h == "product_url");

        let tx = self.conn.transaction()?;
        tx.execute_batch("DELETE FROM sheets; DELETE FROM sheets_rtree;")?;
        let (mut read, mut inserted, mut skipped) = (0u64, 0u64, 0u64);
        let mut examples = Vec::new();
        let mut rec = csv::StringRecord::new();
        {
            const PAD: f64 = 1e-5;
            let mut stmt_sheet = tx.prepare_cached(
                "INSERT OR REPLACE INTO sheets(scan_id,map_name,state,scale,west,south,east,north,date_on_map,\
                 imprint_year,datum,projection,print_release,publishers,grid_size,geotiff_url,source,variations,product_url) \
                 VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?;
            let mut stmt_rtree = tx.prepare_cached(
                "INSERT OR REPLACE INTO sheets_rtree(id,minx,maxx,miny,maxy) VALUES(?,?,?,?,?)",
            )?;
            while rdr.read_record(&mut rec)? {
                read += 1;
                let g = |i: usize| rec.get(i).unwrap_or("").trim();
                let id_s = g(i_id);
                let mut push_skip = |why: &str| {
                    skipped += 1;
                    if examples.len() < 10 {
                        examples.push(format!("{id_s}: {why}"));
                    }
                };
                let Ok(scan_id) = id_s.parse::<u64>() else { push_skip("unparsable scan_id"); continue };
                let Some(scale) = g(i_scale).parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0) else {
                    push_skip("unparsable scale");
                    continue;
                };
                let pf = |i: usize| g(i).parse::<f64>().ok();
                let (Some(w), Some(s), Some(e), Some(n)) = (pf(i_w), pf(i_s), pf(i_e), pf(i_n)) else {
                    push_skip("unparsable bounds");
                    continue;
                };
                let bounds = Bounds { west: w, south: s, east: e, north: n };
                if !valid_bounds(&bounds) {
                    push_skip("degenerate bounds");
                    continue;
                }
                let url = g(i_url);
                if url.is_empty() {
                    push_skip("empty geotiff_url");
                    continue;
                }
                let date_on_map = parse_year(g(i_date));
                let imprint_year = parse_year(g(i_imp));
                let variations = i_var.map(g).unwrap_or("");
                let product_url = i_prod.map(g).filter(|p| !p.is_empty());
                stmt_sheet.execute(params![
                    scan_id as i64,
                    g(i_name),
                    g(i_state),
                    scale.round() as i64,
                    w,
                    s,
                    e,
                    n,
                    date_on_map,
                    imprint_year,
                    g(i_datum),
                    g(i_proj),
                    g(i_pr),
                    g(i_pub),
                    g(i_grid),
                    url,
                    "bulk",
                    variations,
                    product_url,
                ])?;
                stmt_rtree.execute(params![scan_id as i64, w - PAD, e + PAD, s - PAD, n + PAD])?;
                inserted += 1;
            }
        }
        tx.commit()?;
        self.set_schema_version()?;
        Ok(SyncReport {
            source: "bulk".into(),
            url: source_url.into(),
            rows_read: read,
            rows_inserted: inserted,
            rows_skipped: skipped,
            skipped_examples: examples,
            columns: headers,
            schema_ok: true,
            warnings: vec![],
            etag: None,
            last_modified: None,
            seconds: t0.elapsed().as_secs_f64(),
            synced_at: now_rfc3339(),
        })
    }

    pub fn ingest_bulk_zip(&mut self, zip_path: &Path, source_url: &str) -> Result<SyncReport> {
        let f = std::fs::File::open(zip_path).with_context(|| format!("opening {}", zip_path.display()))?;
        let mut outer = zip::ZipArchive::new(f).context("reading outer zip")?;
        let mut target = None;
        for i in 0..outer.len() {
            let name = outer.by_index(i)?.name().to_ascii_lowercase();
            if name.contains("historicaltopo") {
                target = Some((i, name));
                if name_is_zip(&target.as_ref().unwrap().1) {
                    break;
                }
            }
        }
        let (i, name) = target.ok_or_else(|| anyhow!("no historicaltopo entry in {}", zip_path.display()))?;
        if name_is_zip(&name) {
            let mut buf = Vec::new();
            outer.by_index(i)?.read_to_end(&mut buf)?;
            let mut inner = zip::ZipArchive::new(std::io::Cursor::new(buf)).context("reading inner zip")?;
            let mut csv_idx = None;
            for j in 0..inner.len() {
                let n = inner.by_index(j)?.name().to_ascii_lowercase();
                if n.ends_with(".csv") && n.contains("historicaltopo") {
                    csv_idx = Some(j);
                    break;
                }
            }
            let j = csv_idx.ok_or_else(|| anyhow!("no historicaltopo csv in inner zip"))?;
            let entry = inner.by_index(j)?;
            self.ingest_csv(entry, source_url)
        } else if name.ends_with(".csv") {
            let entry = outer.by_index(i)?;
            self.ingest_csv(entry, source_url)
        } else {
            bail!("unrecognised historicaltopo entry: {name}")
        }
    }

    pub fn ingest_tnm_json(&mut self, json: &str) -> Result<u64> {
        let v: serde_json::Value = serde_json::from_str(json).context("parsing TNM JSON")?;
        let items = v.get("items").and_then(|i| i.as_array()).ok_or_else(|| anyhow!("TNM JSON has no items array"))?;
        let tx = self.conn.transaction()?;
        let mut n = 0;
        for it in items {
            if let Some(s) = tnm_item_to_sheet(it) {
                insert_sheet(&tx, &s, "tnm")?;
                n += 1;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn query_bbox(&self, b: &Bounds) -> Result<Vec<Sheet>> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM sheets WHERE scan_id IN \
             (SELECT id FROM sheets_rtree WHERE minx < ?1 AND maxx > ?2 AND miny < ?3 AND maxy > ?4) \
             ORDER BY scan_id"
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params![b.east, b.west, b.north, b.south], row_to_sheet)?;
        let mut out = Vec::new();
        for r in rows {
            let s = r?;
            if s.bounds.intersects(b) {
                out.push(s);
            }
        }
        Ok(out)
    }

    pub fn get(&self, scan_id: u64) -> Result<Option<Sheet>> {
        let sql = format!("SELECT {SELECT_COLS} FROM sheets WHERE scan_id = ?");
        Ok(self.conn.query_row(&sql, [scan_id as i64], row_to_sheet).optional()?)
    }

    pub fn count(&self) -> Result<u64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM sheets", [], |r| r.get::<_, i64>(0))? as u64)
    }

    pub fn last_sync(&self) -> Result<Option<SyncReport>> {
        let v: Option<String> =
            self.conn.query_row("SELECT value FROM meta WHERE key='last_sync'", [], |r| r.get(0)).optional()?;
        match v {
            Some(s) => Ok(Some(serde_json::from_str(&s).context("parsing stored last_sync")?)),
            None => Ok(None),
        }
    }

    pub fn record_sync(&self, r: &SyncReport) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES('last_sync',?)",
            [serde_json::to_string(r)?],
        )?;
        Ok(())
    }
}

fn name_is_zip(n: &str) -> bool {
    n.ends_with(".zip")
}

fn tnm_item_to_sheet(it: &serde_json::Value) -> Option<Sheet> {
    let url = it.get("urls")?.get("GeoTIFF")?.as_str()?.trim();
    if url.is_empty() {
        return None;
    }
    let file = url.rsplit('/').next()?;
    let file = file.replace("%20", " ");
    let stem = file.strip_suffix("_geo.tif").or_else(|| file.strip_suffix(".tif"))?;
    // {ST}_{Map Name}_{scan_id}_{year}_{scale}
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() < 5 {
        return None;
    }
    let n = parts.len();
    let state = parts[0].to_string();
    let scale: u32 = parts[n - 1].parse().ok()?;
    let year = parse_year(parts[n - 2]);
    let scan_id: u64 = parts[n - 3].parse().ok()?;
    let map_name = parts[1..n - 3].join(" ");
    let bb = it.get("boundingBox")?;
    let f = |k: &str| bb.get(k).and_then(|x| x.as_f64());
    let bounds = Bounds { west: f("minX")?, south: f("minY")?, east: f("maxX")?, north: f("maxY")? };
    if !valid_bounds(&bounds) {
        return None;
    }
    Some(Sheet {
        scan_id,
        map_name,
        state,
        scale,
        bounds,
        date_on_map: year,
        imprint_year: None,
        datum: "Unstated".into(),
        projection: String::new(),
        print_release: "Standard".into(),
        publishers: String::new(),
        grid_size: it.get("extent").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        geotiff_url: url.to_string(),
        variations: String::new(),
    })
}

fn http_client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent("histopo/0.1")
        .timeout(Duration::from_secs(600))
        .build()?)
}

enum Download {
    NotModified,
    Done { etag: Option<String>, last_modified: Option<String> },
}

fn download_bulk(url: &str, dest: &Path, prev: Option<&SyncReport>, force: bool) -> Result<Download> {
    let client = http_client()?;
    let mut req = client.get(url);
    if !force && dest.exists() {
        if let Some(p) = prev {
            if let Some(e) = &p.etag {
                req = req.header("If-None-Match", e);
            }
            if let Some(m) = &p.last_modified {
                req = req.header("If-Modified-Since", m);
            }
        }
    }
    let mut resp = req.send().with_context(|| format!("GET {url}"))?;
    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(Download::NotModified);
    }
    if !resp.status().is_success() {
        bail!("GET {url} returned HTTP {}", resp.status());
    }
    let hdr = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(String::from);
    let (etag, last_modified) = (hdr("etag"), hdr("last-modified"));
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    let part = dest.with_extension("zip.part");
    {
        let mut f = std::fs::File::create(&part)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = resp.read(&mut buf)?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n])?;
        }
        f.flush()?;
    }
    std::fs::rename(&part, dest)?;
    Ok(Download::Done { etag, last_modified })
}

pub fn sync(cfg: &Config, layout: &Layout, force: bool, fallback_bbox: Option<Bounds>) -> Result<SyncReport> {
    let t0 = Instant::now();
    let mut cat = Catalog::open(&layout.catalog_db())?;
    let prev = cat.last_sync()?;
    let url = cfg.catalog.bulk_url.clone();
    let dest = layout.catalog_raw_dir().join("topomaps_all.zip");

    let bulk: Result<SyncReport> = (|| {
        let prev_bulk = prev.as_ref().filter(|p| p.source != "tnm");
        match download_bulk(&url, &dest, prev_bulk, force)? {
            Download::NotModified if cat.schema_version()? < SCHEMA_VERSION && dest.exists() => {
                tracing::info!("catalog schema upgraded; re-ingesting cached bulk zip");
                let mut r = cat.ingest_bulk_zip(&dest, &url)?;
                if let Some(p) = prev_bulk {
                    r.etag = p.etag.clone();
                    r.last_modified = p.last_modified.clone();
                }
                Ok(r)
            }
            Download::NotModified => {
                let mut r = prev_bulk
                    .cloned()
                    .ok_or_else(|| anyhow!("HTTP 304 but no previous bulk sync recorded"))?;
                r.source = "cached".into();
                r.warnings.clear();
                Ok(r)
            }
            Download::Done { etag, last_modified } => {
                let mut r = cat.ingest_bulk_zip(&dest, &url)?;
                r.etag = etag;
                r.last_modified = last_modified;
                Ok(r)
            }
        }
    })();

    let mut report = match bulk {
        Ok(r) => r,
        Err(e) => {
            let Some(bb) = fallback_bbox else { return Err(e.context("bulk catalog sync failed")) };
            tracing::warn!("bulk catalog failed ({e:#}); falling back to TNM API");
            tnm_fallback(&mut cat, cfg, &bb, format!("bulk failed: {e:#}"))?
        }
    };
    report.seconds = t0.elapsed().as_secs_f64();
    report.synced_at = now_rfc3339();
    cat.record_sync(&report)?;
    Ok(report)
}

fn tnm_fallback(cat: &mut Catalog, cfg: &Config, bb: &Bounds, reason: String) -> Result<SyncReport> {
    let client = http_client()?;
    let (mut offset, mut total_read, mut inserted) = (0u64, 0u64, 0u64);
    const PAGE: u64 = 500;
    loop {
        let resp = client
            .get(&cfg.catalog.tnm_api_url)
            .query(&[
                ("datasets", "Historical Topographic Maps".to_string()),
                ("bbox", format!("{},{},{},{}", bb.west, bb.south, bb.east, bb.north)),
                ("max", PAGE.to_string()),
                ("offset", offset.to_string()),
                ("outputFormat", "JSON".to_string()),
            ])
            .send()
            .context("TNM API request")?;
        if !resp.status().is_success() {
            bail!("TNM API returned HTTP {} (after {reason})", resp.status());
        }
        let text = resp.text()?;
        let v: serde_json::Value = serde_json::from_str(&text).context("parsing TNM page")?;
        let total = v.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
        let page_items = v.get("items").and_then(|i| i.as_array()).map(|a| a.len() as u64).unwrap_or(0);
        inserted += cat.ingest_tnm_json(&text)?;
        total_read += page_items;
        offset += PAGE;
        if page_items == 0 || offset >= total {
            break;
        }
    }
    Ok(SyncReport {
        source: "tnm".into(),
        url: cfg.catalog.tnm_api_url.clone(),
        rows_read: total_read,
        rows_inserted: inserted,
        rows_skipped: total_read.saturating_sub(inserted),
        skipped_examples: vec![],
        columns: vec![],
        schema_ok: true,
        warnings: vec![reason],
        etag: None,
        last_modified: None,
        seconds: 0.0,
        synced_at: now_rfc3339(),
    })
}

/// Re-sync when the catalog is missing, empty, below the current schema or older than `max_age_days`.
pub fn ensure_fresh(cfg: &Config, layout: &Layout, fallback_bbox: Option<Bounds>) -> Result<Option<SyncReport>> {
    let db = layout.catalog_db();
    let stale = if !db.exists() {
        true
    } else {
        let cat = Catalog::open(&db)?;
        if cat.count()? == 0 || cat.schema_version()? < SCHEMA_VERSION {
            true
        } else {
            match cat.last_sync()? {
                None => true,
                Some(r) => match chrono::DateTime::parse_from_rfc3339(&r.synced_at) {
                    Ok(t) => {
                        chrono::Utc::now().signed_duration_since(t).num_days() >= cfg.catalog.max_age_days as i64
                    }
                    Err(_) => true,
                },
            }
        }
    };
    if stale && db.exists() {
        // Schema upgrade only (e.g. v2 -> v3 `product_url`): re-ingest the cached bulk zip, no network.
        let zip = layout.catalog_raw_dir().join("topomaps_all.zip");
        let mut cat = Catalog::open(&db)?;
        if cat.count()? > 0 && cat.schema_version()? < SCHEMA_VERSION && zip.exists() {
            let prev = cat.last_sync()?;
            if let Ok(mut r) = cat.ingest_bulk_zip(&zip, &cfg.catalog.bulk_url) {
                tracing::info!("catalog schema upgraded; re-ingested cached bulk zip");
                if let Some(p) = prev.filter(|p| p.source != "tnm") {
                    r.etag = p.etag;
                    r.last_modified = p.last_modified;
                    r.synced_at = p.synced_at; // data age unchanged
                }
                cat.record_sync(&r)?;
                return ensure_fresh(cfg, layout, fallback_bbox);
            }
        }
    }
    if stale {
        Ok(Some(sync(cfg, layout, false, fallback_bbox)?))
    } else {
        Ok(None)
    }
}

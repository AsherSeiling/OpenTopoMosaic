//! histopo-fetch: parallel, resumable, size-checked downloads (see docs/specs/fetch.md).

use futures::StreamExt;
use histopo_core::config::FetchConfig;
use reqwest::{header, Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;

#[derive(Debug, Clone)]
pub struct FetchJob {
    pub scan_id: u64,
    pub url: String,
    pub dest: PathBuf,
    /// Set for scans without a published GeoTIFF: `url` is their GeoPDF, downloaded next to
    /// `dest` (`<id>.pdf`, size-checked like any download) and rasterised to the GeoTIFF `dest`.
    pub geopdf: Option<GeoPdf>,
}

/// How a GeoPDF job becomes a GeoTIFF.
#[derive(Debug, Clone)]
pub struct GeoPdf {
    pub gdal: histopo_core::Gdal,
    /// Rasterisation DPI (`fetch.pdf_dpi`).
    pub dpi: u32,
    /// Catalog neatline bounds and map datum: only used to georeference a PDF that carries no
    /// registration of its own (`histopo_core::selfgeoref`). None = such a PDF fails.
    pub bounds: Option<(histopo_core::Bounds, histopo_core::Datum)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchOutcome {
    pub scan_id: u64,
    pub url: String,
    pub ok: bool,
    /// Already complete on disk.
    pub skipped: bool,
    /// A .part existed and Range continued it.
    pub resumed: bool,
    /// Final file size.
    pub bytes: u64,
    pub seconds: f64,
    pub attempts: u32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchReport {
    pub jobs: usize,
    pub ok: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total_bytes: u64,
    pub seconds: f64,
    /// Sorted by scan_id.
    pub outcomes: Vec<FetchOutcome>,
}

/// Bounds how many finished downloads may wait for a consumer (e.g. clip). Each job takes a
/// slot before it starts; the consumer calls `release` once per notification it handled.
#[derive(Clone)]
pub struct Backlog(Arc<Semaphore>);
impl Backlog {
    pub fn new(slots: usize) -> Self {
        Self(Arc::new(Semaphore::new(slots.max(1))))
    }
    pub fn release(&self) {
        self.0.add_permits(1);
    }
}

/// Per-job completion notifications for pipelining: `(scan_id, ok)` is sent as soon as a job
/// finishes (skipped-on-disk jobs count as ok).
pub struct Notify {
    pub tx: std::sync::mpsc::Sender<(u64, bool)>,
    pub backlog: Option<Backlog>,
}

pub fn fetch_all(jobs: Vec<FetchJob>, cfg: &FetchConfig) -> FetchReport {
    fetch_all_with_backoff(jobs, cfg, Duration::from_secs(1))
}

/// Like `fetch_all`, notifying `notify.tx` as each job finishes. Jobs start in the given order.
pub fn fetch_all_notify(jobs: Vec<FetchJob>, cfg: &FetchConfig, notify: Notify) -> FetchReport {
    fetch_inner(jobs, cfg, Duration::from_secs(1), Some(notify))
}

pub fn fetch_all_with_backoff(jobs: Vec<FetchJob>, cfg: &FetchConfig, base: Duration) -> FetchReport {
    fetch_inner(jobs, cfg, base, None)
}

fn fetch_inner(jobs: Vec<FetchJob>, cfg: &FetchConfig, base: Duration, notify: Option<Notify>) -> FetchReport {
    let start = Instant::now();
    let njobs = jobs.len();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let mut outcomes = rt.block_on(run_all(jobs, cfg, base, notify));
    outcomes.sort_by_key(|o| o.scan_id);
    let ok = outcomes.iter().filter(|o| o.ok).count();
    FetchReport {
        jobs: njobs,
        ok,
        failed: outcomes.len() - ok,
        skipped: outcomes.iter().filter(|o| o.skipped).count(),
        total_bytes: outcomes.iter().filter(|o| o.ok).map(|o| o.bytes).sum(),
        seconds: start.elapsed().as_secs_f64(),
        outcomes,
    }
}

async fn run_all(jobs: Vec<FetchJob>, cfg: &FetchConfig, base: Duration, notify: Option<Notify>) -> Vec<FetchOutcome> {
    let client = match Client::builder()
        .user_agent("histopo/0.1")
        .timeout(Duration::from_secs(cfg.timeout_secs.max(1)))
        .connect_timeout(Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return jobs
                .iter()
                .map(|j| failed_outcome(j, format!("client build failed: {e}")))
                .collect()
        }
    };
    let sem = Arc::new(Semaphore::new(cfg.concurrency.clamp(1, 32)));
    let retries = cfg.retries;
    let mut handles = Vec::with_capacity(jobs.len());
    let tx = notify.as_ref().map(|n| n.tx.clone());
    let backlog = notify.as_ref().and_then(|n| n.backlog.clone());
    drop(notify);
    for job in &jobs {
        let (client, sem, j) = (client.clone(), sem.clone(), job.clone());
        let (tx, backlog) = (tx.clone(), backlog.clone());
        handles.push(tokio::spawn(async move {
            // The backlog slot is handed to the consumer with the notification (it releases it).
            if let Some(b) = &backlog {
                b.0.acquire().await.expect("backlog closed").forget();
            }
            let o = {
                let _permit = sem.acquire_owned().await.expect("semaphore closed");
                run_job(&client, &j, retries, base).await
            };
            if let Some(tx) = &tx {
                if tx.send((o.scan_id, o.ok)).is_err() {
                    if let Some(b) = &backlog {
                        b.release(); // consumer gone: don't block later jobs
                    }
                }
            }
            o
        }));
    }
    drop(tx);
    let mut out = Vec::with_capacity(jobs.len());
    for (h, job) in handles.into_iter().zip(&jobs) {
        out.push(match h.await {
            Ok(o) => o,
            Err(e) => failed_outcome(job, format!("task failed: {e}")),
        });
    }
    out
}

fn failed_outcome(job: &FetchJob, error: String) -> FetchOutcome {
    FetchOutcome {
        scan_id: job.scan_id,
        url: job.url.clone(),
        ok: false,
        skipped: false,
        resumed: false,
        bytes: 0,
        seconds: 0.0,
        attempts: 0,
        error: Some(error),
    }
}

struct AttemptErr {
    retryable: bool,
    msg: String,
}
impl AttemptErr {
    fn retry(msg: impl Into<String>) -> Self {
        Self { retryable: true, msg: msg.into() }
    }
    fn fatal(msg: impl Into<String>) -> Self {
        Self { retryable: false, msg: msg.into() }
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn is_tiff_magic(b: &[u8]) -> bool {
    matches!(b, b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+")
}

fn is_pdf_path(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// TIFF magic, or `%PDF` for a `.pdf` path.
async fn has_tiff_magic(path: &Path) -> bool {
    has_magic(path, is_pdf_path(path)).await
}

async fn has_magic(path: &Path, pdf: bool) -> bool {
    let Ok(mut f) = tokio::fs::File::open(path).await else { return false };
    let mut buf = [0u8; 4];
    f.read_exact(&mut buf).await.is_ok() && if pdf { &buf == b"%PDF" } else { is_tiff_magic(&buf) }
}

async fn head_len(client: &Client, url: &str) -> Option<u64> {
    let resp = client.head(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.headers()
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

fn verified_path(dest: &Path) -> Option<PathBuf> {
    let parent = dest.parent()?;
    let name = dest.file_name()?.to_str()?;
    Some(parent.join(".verified").join(format!("{name}.len")))
}

async fn has_verified_len(dest: &Path, size: u64) -> bool {
    let Some(vp) = verified_path(dest) else { return false };
    tokio::fs::read_to_string(vp)
        .await
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        == Some(size)
}

async fn write_verified_len(dest: &Path, size: u64) {
    let Some(vp) = verified_path(dest) else { return };
    if let Some(dir) = vp.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    let _ = tokio::fs::write(vp, size.to_string()).await;
}

pub fn remove_verified_marker(dest: &Path) {
    if let Some(vp) = verified_path(dest) {
        let _ = std::fs::remove_file(vp);
    }
}

/// Returns Some(size) if dest is already a complete download (local `.verified/<file>.len`
/// avoids a redundant network HEAD round-trip when present; legacy files check HEAD once).
async fn check_existing(client: &Client, job: &FetchJob) -> Option<u64> {
    let meta = tokio::fs::metadata(&job.dest).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    let magic = has_tiff_magic(&job.dest).await;
    if magic && has_verified_len(&job.dest, size).await {
        return Some(size);
    }
    let complete = match head_len(client, &job.url).await {
        Some(len) => len == size && magic,
        None => magic,
    };
    if complete {
        write_verified_len(&job.dest, size).await;
        Some(size)
    } else {
        remove_verified_marker(&job.dest);
        let _ = tokio::fs::remove_file(&job.dest).await;
        None
    }
}

/// GeoPDF-only scan: download the PDF (resumable, size-checked, `.verified` marker), then rasterise
/// it to the GeoTIFF `job.dest`. The raster carries the PDF's own georeferencing; `clip` refines it
/// with the neatline fit. A raster made at another DPI is rebuilt from the cached PDF.
async fn run_geopdf_job(client: &Client, job: &FetchJob, g: &GeoPdf, retries: u32, base: Duration) -> FetchOutcome {
    let start = Instant::now();
    let src_tag = format!("geopdf@{}", g.dpi);
    if let Some(size) = verified_tif(&job.dest, &src_tag).await {
        return FetchOutcome { scan_id: job.scan_id, url: job.url.clone(), ok: true, skipped: true, resumed: false, bytes: size, seconds: start.elapsed().as_secs_f64(), attempts: 0, error: None };
    }
    let pdf_job = FetchJob { scan_id: job.scan_id, url: job.url.clone(), dest: job.dest.with_extension("pdf"), geopdf: None };
    let mut out = run_job_plain(client, &pdf_job, retries, base).await;
    if !out.ok {
        return out;
    }
    let (pdf, tif, gdal, dpi, bounds) = (pdf_job.dest.clone(), job.dest.clone(), g.gdal.clone(), g.dpi, g.bounds.clone());
    let conv = tokio::task::spawn_blocking(move || rasterize_geopdf(&gdal, &pdf, &tif, dpi, bounds.as_ref().map(|(b, d)| (b, d)))).await;
    match conv {
        Ok(Ok(size)) => {
            out.skipped = false; // rasterised now, even when the PDF itself was cached
            write_verified_len(&job.dest, size).await;
            if let Some(vp) = verified_path(&job.dest) {
                let _ = tokio::fs::write(vp.with_extension("src"), &src_tag).await;
            }
        }
        Ok(Err(e)) => {
            out.ok = false;
            out.error = Some(format!("GeoPDF rasterisation failed: {e:#}"));
        }
        Err(e) => {
            out.ok = false;
            out.error = Some(format!("GeoPDF rasterisation task failed: {e}"));
        }
    }
    out.seconds = start.elapsed().as_secs_f64();
    if !out.ok {
        remove_verified_marker(&job.dest);
        let _ = tokio::fs::remove_file(&job.dest).await;
    }
    out
}

/// Size of `dest` when it is a complete raster made from `src_tag` (marker `<name>.src`).
async fn verified_tif(dest: &Path, src_tag: &str) -> Option<u64> {
    let size = tokio::fs::metadata(dest).await.ok().filter(|m| m.is_file())?.len();
    let vp = verified_path(dest)?;
    let tag = tokio::fs::read_to_string(vp.with_extension("src")).await.ok()?;
    (tag.trim() == src_tag && has_tiff_magic(dest).await && has_verified_len(dest, size).await).then_some(size)
}

/// Rasterise a GeoPDF at `dpi` into a tiled lossless ZSTD GeoTIFF (georeferencing preserved);
/// returns the size. Written to a `.part` file and renamed.
pub fn rasterize_geopdf(gdal: &histopo_core::Gdal, pdf: &Path, dest: &Path, dpi: u32, fallback: Option<(&histopo_core::Bounds, &histopo_core::Datum)>) -> anyhow::Result<u64> {
    let part = {
        let mut s = dest.as_os_str().to_owned();
        s.push(".part");
        PathBuf::from(s)
    };
    let args: Vec<std::ffi::OsString> = [
        "-q", "-of", "GTiff", "-oo", &format!("DPI={dpi}"), "-co", "TILED=YES", "-co", "BLOCKXSIZE=512", "-co", "BLOCKYSIZE=512", "-co", "COMPRESS=ZSTD",
        "-co", "ZSTD_LEVEL=3", "-co", "PREDICTOR=2", "-co", "BIGTIFF=IF_SAFER",
    ]
    .iter()
    .map(Into::into)
    .chain([pdf.as_os_str().to_owned(), part.as_os_str().to_owned()])
    .collect();
    let res = gdal.run("gdal_translate", &args);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    // A PDF without registration: locate the printed neatline and georeference from the catalog
    // bounds (clip's neatline fit then verifies it, quarantining the sheet when not confident).
    let registered = gdal.info_json(&part).map(|i| i.pointer("/coordinateSystem/wkt").and_then(|w| w.as_str()).is_some_and(|w| !w.trim().is_empty())).unwrap_or(false);
    if !registered {
        let Some((b, d)) = fallback else {
            let _ = std::fs::remove_file(&part);
            anyhow::bail!("the GeoPDF carries no georeferencing");
        };
        let geo = {
            let mut s = dest.as_os_str().to_owned();
            s.push(".geo.part");
            PathBuf::from(s)
        };
        let res = histopo_core::selfgeoref::self_georeference(gdal, &part, b, d, &geo);
        let _ = std::fs::remove_file(&part);
        if let Err(e) = res {
            let _ = std::fs::remove_file(&geo);
            return Err(e.context("the GeoPDF carries no georeferencing and the neatline could not be located"));
        }
        tracing::info!("GeoPDF without registration: georeferenced from the printed neatline");
        let size = std::fs::metadata(&geo)?.len();
        std::fs::rename(&geo, dest)?;
        return Ok(size);
    }
    let size = std::fs::metadata(&part)?.len();
    std::fs::rename(&part, dest)?;
    Ok(size)
}

async fn run_job(client: &Client, job: &FetchJob, retries: u32, base: Duration) -> FetchOutcome {
    match &job.geopdf {
        Some(g) => run_geopdf_job(client, job, g, retries, base).await,
        None => run_job_plain(client, job, retries, base).await,
    }
}

async fn run_job_plain(client: &Client, job: &FetchJob, retries: u32, base: Duration) -> FetchOutcome {
    let start = Instant::now();
    let mut out = FetchOutcome {
        scan_id: job.scan_id,
        url: job.url.clone(),
        ok: false,
        skipped: false,
        resumed: false,
        bytes: 0,
        seconds: 0.0,
        attempts: 0,
        error: None,
    };
    if let Some(size) = check_existing(client, job).await {
        out.ok = true;
        out.skipped = true;
        out.bytes = size;
        out.seconds = start.elapsed().as_secs_f64();
        return out;
    }
    let max_attempts = retries.saturating_add(1);
    loop {
        out.attempts += 1;
        let mut resumed = false;
        match attempt(client, job, &mut resumed).await {
            Ok(size) => {
                out.resumed |= resumed;
                out.ok = true;
                out.bytes = size;
                out.error = None;
                break;
            }
            Err(e) => {
                out.resumed |= resumed;
                out.error = Some(e.msg);
                if !e.retryable || out.attempts >= max_attempts {
                    break;
                }
                let delay = base
                    .saturating_mul(1u32 << (out.attempts - 1).min(16))
                    .min(Duration::from_secs(30));
                tokio::time::sleep(delay).await;
            }
        }
    }
    out.seconds = start.elapsed().as_secs_f64();
    if out.ok {
        tracing::info!(
            scan_id = job.scan_id,
            mb = out.bytes as f64 / 1e6,
            seconds = out.seconds,
            "fetched"
        );
    } else {
        tracing::warn!(scan_id = job.scan_id, error = ?out.error, "fetch failed");
    }
    out
}

fn io_err(what: &str, e: std::io::Error) -> AttemptErr {
    AttemptErr::retry(format!("{what}: {e}"))
}

fn req_err(e: reqwest::Error) -> AttemptErr {
    AttemptErr::retry(format!("request error: {e}"))
}

/// Parse total from `bytes a-b/total`; returns (start, total).
fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim();
    let (range, total) = rest.split_once('/')?;
    let (a, _b) = range.split_once('-')?;
    Some((a.trim().parse().ok()?, total.trim().parse().ok()))
}

async fn finalize(part: &Path, dest: &Path) -> Result<u64, AttemptErr> {
    if !has_magic(part, is_pdf_path(dest)).await {
        let _ = tokio::fs::remove_file(part).await;
        let _ = tokio::fs::remove_file(dest).await;
        return Err(AttemptErr::fatal(if is_pdf_path(dest) { "not a PDF" } else { "not a TIFF" }));
    }
    let size = tokio::fs::metadata(part).await.map_err(|e| io_err("stat", e))?.len();
    tokio::fs::rename(part, dest).await.map_err(|e| io_err("rename", e))?;
    write_verified_len(dest, size).await;
    Ok(size)
}

async fn attempt(client: &Client, job: &FetchJob, resumed: &mut bool) -> Result<u64, AttemptErr> {
    if let Some(parent) = job.dest.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| io_err("mkdir", e))?;
        }
    }
    let part = part_path(&job.dest);
    let mut n = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    let mut restarted_after_416 = false;

    let resp = loop {
        let mut req = client.get(&job.url);
        if n > 0 {
            req = req.header(header::RANGE, format!("bytes={n}-"));
        }
        let resp = req.send().await.map_err(req_err)?;
        if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE && n > 0 && !restarted_after_416 {
            restarted_after_416 = true;
            if head_len(client, &job.url).await == Some(n) {
                return finalize(&part, &job.dest).await;
            }
            let _ = tokio::fs::remove_file(&part).await;
            n = 0;
            continue;
        }
        break resp;
    };

    let status = resp.status();
    if status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
    {
        return Err(AttemptErr::retry(format!("HTTP {status}")));
    }
    if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
        return Err(AttemptErr::fatal(format!("HTTP {status}")));
    }

    let mut file;
    let expected: Option<u64>;
    if status == StatusCode::PARTIAL_CONTENT && n > 0 {
        let cr = resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        match cr {
            Some((a, total)) if a == n => {
                expected = total.or_else(|| resp.content_length().map(|l| l + n));
            }
            _ => {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(AttemptErr::retry("bad Content-Range on 206"));
            }
        }
        file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&part)
            .await
            .map_err(|e| io_err("open part", e))?;
        *resumed = true;
    } else {
        // 200 (or unexpected 206 without a Range request): restart from scratch.
        expected = resp.content_length();
        file = tokio::fs::File::create(&part).await.map_err(|e| io_err("create part", e))?;
    }

    let mut stream = resp.bytes_stream();
    let mut stream_err: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(b) => file.write_all(&b).await.map_err(|e| io_err("write", e))?,
            Err(e) => {
                stream_err = Some(e.to_string());
                break;
            }
        }
    }
    file.flush().await.map_err(|e| io_err("flush", e))?;
    drop(file);

    let got = tokio::fs::metadata(&part).await.map_err(|e| io_err("stat", e))?.len();
    if let Some(exp) = expected {
        if got != exp {
            let extra = stream_err.map(|e| format!(" ({e})")).unwrap_or_default();
            return Err(AttemptErr::retry(format!("size mismatch: got {got} expected {exp}{extra}")));
        }
    }
    if let Some(e) = stream_err {
        return Err(AttemptErr::retry(format!("body error: {e}")));
    }
    finalize(&part, &job.dest).await
}

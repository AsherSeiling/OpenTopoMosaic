use histopo_core::config::FetchConfig;
use histopo_fetch::{fetch_all_with_backoff, FetchJob};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    Normal,
    DropFirstAt100k,
    WrongLength,
    NoMagic,
    NotFound,
    Slow,
}

#[derive(Default)]
struct Stats {
    gets: AtomicUsize,
    heads: AtomicUsize,
    inflight: AtomicUsize,
    max_inflight: AtomicUsize,
    per_path_gets: Mutex<HashMap<String, usize>>,
    ranges: Mutex<Vec<String>>,
}

const SIZE: usize = 300_000;

fn payload(magic: bool) -> Vec<u8> {
    let mut v: Vec<u8> = (0..SIZE).map(|i| (i * 31 % 251) as u8).collect();
    v[..4].copy_from_slice(if magic { b"II*\0" } else { b"XXXX" });
    v
}

struct Server {
    base: String,
    stats: Arc<Stats>,
}

async fn start(faults: Vec<(&'static str, Fault)>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stats = Arc::new(Stats::default());
    let faults: Arc<HashMap<String, Fault>> =
        Arc::new(faults.into_iter().map(|(p, f)| (p.to_string(), f)).collect());
    let st = stats.clone();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let (st, faults) = (st.clone(), faults.clone());
            tokio::spawn(async move {
                let _ = handle(sock, st, faults).await;
            });
        }
    });
    Server { base, stats }
}

async fn handle(
    mut sock: TcpStream,
    st: Arc<Stats>,
    faults: Arc<HashMap<String, Fault>>,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = sock.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("").to_string();
    let path = first.next().unwrap_or("").to_string();
    let range = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("range"))
        .map(|(_, v)| v.trim().to_string());
    let fault = faults.get(&path).copied().unwrap_or(Fault::Normal);

    if fault == Fault::NotFound {
        sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }
    let data = payload(fault != Fault::NoMagic);

    if method == "HEAD" {
        st.heads.fetch_add(1, Ordering::SeqCst);
        let h = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        );
        sock.write_all(h.as_bytes()).await?;
        return Ok(());
    }

    st.gets.fetch_add(1, Ordering::SeqCst);
    let nth = {
        let mut m = st.per_path_gets.lock().unwrap();
        let c = m.entry(path.clone()).or_insert(0);
        *c += 1;
        *c
    };
    let cur = st.inflight.fetch_add(1, Ordering::SeqCst) + 1;
    st.max_inflight.fetch_max(cur, Ordering::SeqCst);
    let res = respond(&mut sock, &st, fault, nth, range, &data).await;
    st.inflight.fetch_sub(1, Ordering::SeqCst);
    res
}

async fn respond(
    sock: &mut TcpStream,
    st: &Stats,
    fault: Fault,
    nth: usize,
    range: Option<String>,
    data: &[u8],
) -> std::io::Result<()> {
    if fault == Fault::Slow {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    if fault == Fault::WrongLength {
        let h = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len() + 1000
        );
        sock.write_all(h.as_bytes()).await?;
        sock.write_all(data).await?;
        return sock.shutdown().await;
    }
    let start = match &range {
        Some(r) => {
            st.ranges.lock().unwrap().push(r.clone());
            r.trim_start_matches("bytes=").trim_end_matches('-').parse::<usize>().unwrap_or(0)
        }
        None => 0,
    };
    let body = &data[start..];
    if range.is_some() {
        let h = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
            body.len(),
            start,
            data.len() - 1,
            data.len()
        );
        sock.write_all(h.as_bytes()).await?;
    } else {
        let h = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(h.as_bytes()).await?;
    }
    if fault == Fault::DropFirstAt100k && nth == 1 {
        sock.write_all(&body[..100_000]).await?;
        sock.flush().await?;
        return Ok(()); // drop connection mid-body
    }
    sock.write_all(body).await?;
    sock.shutdown().await
}

fn cfg(concurrency: usize, retries: u32) -> FetchConfig {
    FetchConfig { concurrency, keep_downloads: false, retries, timeout_secs: 30, max_pending: 32, pdf_dpi: 600 }
}

fn job(id: u64, srv: &Server, path: &str, dir: &std::path::Path) -> FetchJob {
    FetchJob { scan_id: id, url: format!("{}{}", srv.base, path), dest: dir.join(format!("{id}.tif")), geopdf: None }
}

const FAST: Duration = Duration::from_millis(10);

#[test]
fn normal_download() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![]));
    let dir = tempfile::tempdir().unwrap();
    let j = job(1, &srv, "/a.tif", &dir.path().join("sub/dir"));
    let dest = j.dest.clone();
    let rep = fetch_all_with_backoff(vec![j], &cfg(2, 2), FAST);
    assert_eq!((rep.jobs, rep.ok, rep.failed, rep.skipped), (1, 1, 0, 0));
    let o = &rep.outcomes[0];
    assert!(o.ok && !o.skipped && !o.resumed);
    assert_eq!(o.bytes, SIZE as u64);
    assert_eq!(o.attempts, 1);
    assert_eq!(std::fs::read(&dest).unwrap(), payload(true));
    assert!(!dest.with_extension("tif.part").exists());
}

#[test]
fn resumes_after_dropped_connection() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![("/drop.tif", Fault::DropFirstAt100k)]));
    let dir = tempfile::tempdir().unwrap();
    let j = job(2, &srv, "/drop.tif", dir.path());
    let dest = j.dest.clone();
    let rep = fetch_all_with_backoff(vec![j], &cfg(2, 3), FAST);
    let o = &rep.outcomes[0];
    assert!(o.ok, "{:?}", o.error);
    assert!(o.resumed);
    assert_eq!(o.attempts, 2);
    assert_eq!(std::fs::read(&dest).unwrap(), payload(true));
    assert_eq!(srv.stats.ranges.lock().unwrap().as_slice(), ["bytes=100000-"]);
}

#[test]
fn wrong_content_length_fails_and_keeps_part() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![("/wrong.tif", Fault::WrongLength)]));
    let dir = tempfile::tempdir().unwrap();
    let j = job(3, &srv, "/wrong.tif", dir.path());
    let dest = j.dest.clone();
    let rep = fetch_all_with_backoff(vec![j], &cfg(1, 2), FAST);
    let o = &rep.outcomes[0];
    assert!(!o.ok);
    assert_eq!(o.attempts, 3);
    assert!(o.error.as_ref().unwrap().contains("size mismatch"), "{:?}", o.error);
    assert!(!dest.exists());
    assert!(dest.with_extension("tif.part").exists());
    assert_eq!(rep.failed, 1);
}

#[test]
fn not_a_tiff() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![("/bad.tif", Fault::NoMagic)]));
    let dir = tempfile::tempdir().unwrap();
    let j = job(4, &srv, "/bad.tif", dir.path());
    let dest = j.dest.clone();
    let rep = fetch_all_with_backoff(vec![j], &cfg(1, 3), FAST);
    let o = &rep.outcomes[0];
    assert!(!o.ok);
    assert_eq!(o.attempts, 1);
    assert!(o.error.as_ref().unwrap().contains("not a TIFF"));
    assert!(!dest.exists());
    assert!(!dest.with_extension("tif.part").exists());
}

#[test]
fn not_found_fails_after_one_attempt() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![("/nope.tif", Fault::NotFound)]));
    let dir = tempfile::tempdir().unwrap();
    let rep = fetch_all_with_backoff(vec![job(5, &srv, "/nope.tif", dir.path())], &cfg(1, 4), FAST);
    let o = &rep.outcomes[0];
    assert!(!o.ok);
    assert_eq!(o.attempts, 1);
    assert!(o.error.as_ref().unwrap().contains("404"));
}

#[test]
fn already_complete_is_skipped_without_get() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![]));
    let dir = tempfile::tempdir().unwrap();
    let j = job(6, &srv, "/done.tif", dir.path());
    std::fs::write(&j.dest, payload(true)).unwrap();
    let rep = fetch_all_with_backoff(vec![j], &cfg(1, 1), FAST);
    let o = &rep.outcomes[0];
    assert!(o.ok && o.skipped);
    assert_eq!(o.bytes, SIZE as u64);
    assert_eq!(rep.skipped, 1);
    assert_eq!(srv.stats.gets.load(Ordering::SeqCst), 0);
    assert_eq!(srv.stats.heads.load(Ordering::SeqCst), 1);
}

#[test]
fn incomplete_existing_is_redownloaded() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![]));
    let dir = tempfile::tempdir().unwrap();
    let j = job(7, &srv, "/x.tif", dir.path());
    std::fs::write(&j.dest, &payload(true)[..1000]).unwrap();
    let dest = j.dest.clone();
    let rep = fetch_all_with_backoff(vec![j], &cfg(1, 1), FAST);
    assert!(rep.outcomes[0].ok && !rep.outcomes[0].skipped);
    assert_eq!(std::fs::read(&dest).unwrap(), payload(true));
}

#[test]
fn concurrency_is_bounded() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![("/slow.tif", Fault::Slow)]));
    let dir = tempfile::tempdir().unwrap();
    let jobs: Vec<_> = (0..10).rev().map(|i| job(i, &srv, "/slow.tif", dir.path())).collect();
    let rep = fetch_all_with_backoff(jobs, &cfg(3, 1), FAST);
    assert_eq!(rep.ok, 10, "{:?}", rep.outcomes.iter().map(|o| &o.error).collect::<Vec<_>>());
    assert!(rep.outcomes.windows(2).all(|w| w[0].scan_id < w[1].scan_id));
    let max = srv.stats.max_inflight.load(Ordering::SeqCst);
    assert!((2..=3).contains(&max), "max inflight {max}");
}

#[test]
fn notify_and_backlog_bound_pending_files() {
    use histopo_fetch::{fetch_all_notify, Backlog, Notify};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(start(vec![("/missing.tif", Fault::NotFound)]));
    let dir = tempfile::tempdir().unwrap();
    let mut jobs: Vec<FetchJob> = (1..=6).map(|i| job(i, &srv, &format!("/n{i}.tif"), dir.path())).collect();
    jobs.push(job(99, &srv, "/missing.tif", dir.path()));
    let (tx, rx) = std::sync::mpsc::channel();
    let backlog = Backlog::new(2);
    let consumer_backlog = backlog.clone();
    let d = dir.path().to_path_buf();
    let consumer = std::thread::spawn(move || {
        let mut got = Vec::new();
        let mut max_pending = 0;
        for (id, ok) in rx {
            let pending = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "tif")).count();
            max_pending = max_pending.max(pending);
            std::thread::sleep(Duration::from_millis(30));
            let _ = std::fs::remove_file(d.join(format!("{id}.tif")));
            got.push((id, ok));
            consumer_backlog.release();
        }
        (got, max_pending)
    });
    let cfg = FetchConfig { max_pending: 2, ..cfg(4, 1) };
    let rep = fetch_all_notify(jobs, &cfg, Notify { tx, backlog: Some(backlog) });
    let (mut got, max_pending) = consumer.join().unwrap();
    got.sort();
    assert_eq!(got.len(), 7);
    assert_eq!(got.iter().filter(|(_, ok)| *ok).count(), 6);
    assert_eq!(got.last(), Some(&(99, false)));
    assert!(max_pending <= 2, "pending downloads {max_pending} > backlog 2");
    assert_eq!((rep.ok, rep.failed), (6, 1));
}

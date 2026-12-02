//! Machine probes and the pure decision rules built on them: automatic clip parallelism
//! and the transient-scratch location for clip's raw warp output.

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// What the machine offers (all values best-effort; fallbacks keep the rules usable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hardware {
    /// Logical CPUs.
    pub cpus: usize,
    /// Performance cores (Apple Silicon `hw.perflevel0.physicalcpu`); `cpus` elsewhere.
    pub perf_cores: usize,
    /// Physical RAM in MiB.
    pub ram_mb: u64,
}

/// Auto-derived clip parallelism. See [`auto_clip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoClip {
    pub jobs: usize,
    pub threads_per_job: usize,
    /// gdalwarp `-wm` in MiB.
    pub warp_mem_mb: u64,
    /// `GDAL_CACHEMAX` in MiB, per gdalwarp.
    pub cache_mb: u64,
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &str) -> Option<u64> {
    let c = CString::new(name).ok()?;
    let mut buf = [0u8; 8];
    let mut len: libc::size_t = 8;
    // SAFETY: `buf`/`len` describe a valid 8-byte output buffer; name is NUL-terminated.
    let rc = unsafe { libc::sysctlbyname(c.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return None;
    }
    match len {
        4 => Some(u32::from_ne_bytes(buf[..4].try_into().ok()?) as u64),
        8 => Some(u64::from_ne_bytes(buf)),
        _ => None,
    }
}
#[cfg(not(target_os = "macos"))]
fn sysctl_u64(_name: &str) -> Option<u64> {
    None
}

/// Probe once per process.
pub fn hardware() -> Hardware {
    static HW: OnceLock<Hardware> = OnceLock::new();
    *HW.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let perf_cores = sysctl_u64("hw.perflevel0.physicalcpu").map(|n| n as usize).filter(|n| *n > 0).unwrap_or(cpus);
        let ram_mb = sysctl_u64("hw.memsize").map(|b| b / (1 << 20)).or_else(linux_ram_mb).unwrap_or(8192);
        Hardware { cpus, perf_cores, ram_mb }
    })
}

fn linux_ram_mb() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb: u64 = s.lines().find(|l| l.starts_with("MemTotal:"))?.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

/// Auto rule for clip parallelism (documented in docs/specs/clip.md):
/// * `jobs` = performance cores (at least 2), capped so each job gets >= 4 GiB of RAM;
/// * `threads_per_job` = logical CPUs / jobs (at least 1), so jobs x threads ~ cores;
/// * GDAL gets at most 50% of RAM in total, split per job: `-wm` and `GDAL_CACHEMAX` are each
///   a quarter of a job's share (wm clamped 64..1024 MiB, cache 512..2048 MiB).
pub fn auto_clip(hw: Hardware) -> AutoClip {
    let ram_cap = (hw.ram_mb / 4096).max(2) as usize;
    let jobs = hw.perf_cores.max(2).min(ram_cap).max(2);
    let threads_per_job = (hw.cpus / jobs).max(1);
    let per_job = hw.ram_mb / 2 / jobs as u64;
    AutoClip { jobs, threads_per_job, warp_mem_mb: (per_job / 4).clamp(64, 1024), cache_mb: (per_job / 4).clamp(512, 2048) }
}

#[allow(clippy::unnecessary_cast)] // statvfs field widths differ per platform
/// Free bytes available to unprivileged users on the filesystem holding `p`.
pub fn free_bytes(p: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: valid NUL-terminated path and a properly sized out-struct.
    let rc = unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: statvfs succeeded, so the struct is initialised.
    let st = unsafe { st.assume_init() };
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// Device id of the filesystem holding `p`.
pub fn device_of(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| m.dev())
}

const GIB: u64 = 1 << 30;

/// Pure decision: use the local temp dir for the raw warp output?
/// Only when it is on a different device than the work dir and has room for
/// `jobs x 2 GiB + 4 GiB`.
pub fn scratch_is_local(work_dev: Option<u64>, temp_dev: Option<u64>, temp_free: Option<u64>, jobs: usize) -> bool {
    match (work_dev, temp_dev, temp_free) {
        (Some(w), Some(t), Some(free)) => w != t && free > jobs as u64 * 2 * GIB + 4 * GIB,
        _ => false,
    }
}

/// Where clip writes its transient raw warp output: `None` = next to the clipped tif (default).
/// Precedence: `HISTOPO_SCRATCH` env, `clip.scratch_dir`, then the automatic rule.
/// Logged once per process.
pub fn raw_scratch_dir(configured: Option<&Path>, work_dir: &Path, jobs: usize) -> Option<PathBuf> {
    static CHOICE: OnceLock<Option<PathBuf>> = OnceLock::new();
    CHOICE
        .get_or_init(|| {
            let explicit = std::env::var_os("HISTOPO_SCRATCH").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| configured.map(Path::to_path_buf));
            let choice = if let Some(d) = explicit {
                tracing::info!(dir = %d.display(), "clip raw scratch: explicit");
                Some(d)
            } else {
                let tmp = std::env::temp_dir().join("histopo-scratch");
                let tmp_probe = std::env::temp_dir();
                if scratch_is_local(device_of(work_dir).or_else(|| work_dir.ancestors().find_map(device_of)), device_of(&tmp_probe), free_bytes(&tmp_probe), jobs) {
                    tracing::info!(dir = %tmp.display(), "clip raw scratch: local temp (work dir on another device)");
                    Some(tmp)
                } else {
                    tracing::info!("clip raw scratch: next to clipped output");
                    None
                }
            };
            if let Some(d) = &choice {
                if std::fs::create_dir_all(d).is_ok() {
                    purge_stale(d);
                }
            }
            choice
        })
        .clone()
}

/// Drop leftovers (>24 h old) of crashed runs.
fn purge_stale(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d.as_secs() > 86_400);
        if old && e.file_name().to_string_lossy().ends_with(".raw.tmp.tif") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Process-unique scratch file name (pid + sequence) so concurrent runs never collide.
pub fn unique_scratch_name(id: u64) -> String {
    format!("{}-{}-{id}.raw.tmp.tif", std::process::id(), SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_m3_16gb() {
        let a = auto_clip(Hardware { cpus: 8, perf_cores: 4, ram_mb: 16384 });
        assert_eq!((a.jobs, a.threads_per_job), (4, 2));
        assert_eq!((a.warp_mem_mb, a.cache_mb), (512, 512));
        assert!(a.jobs as u64 * (a.warp_mem_mb + a.cache_mb) <= 16384 / 2);
    }

    #[test]
    fn auto_big_and_small() {
        let big = auto_clip(Hardware { cpus: 24, perf_cores: 16, ram_mb: 65536 });
        assert_eq!((big.jobs, big.threads_per_job), (16, 1));
        let tiny = auto_clip(Hardware { cpus: 2, perf_cores: 2, ram_mb: 4096 });
        assert_eq!((tiny.jobs, tiny.threads_per_job), (2, 1));
        // RAM-limited: 8 perf cores but 16 GiB -> 4 jobs.
        let lowram = auto_clip(Hardware { cpus: 12, perf_cores: 8, ram_mb: 16384 });
        assert_eq!((lowram.jobs, lowram.threads_per_job), (4, 3));
        // Fallback hardware (no perf-level info): perf_cores == cpus.
        let flat = auto_clip(Hardware { cpus: 4, perf_cores: 4, ram_mb: 32768 });
        assert_eq!((flat.jobs, flat.threads_per_job), (4, 1));
    }

    #[test]
    fn scratch_decision() {
        let g = GIB;
        assert!(scratch_is_local(Some(1), Some(2), Some(44 * g), 4)); // needs > 12 GiB
        assert!(!scratch_is_local(Some(1), Some(1), Some(44 * g), 4)); // same device
        assert!(!scratch_is_local(Some(1), Some(2), Some(12 * g), 4)); // not strictly more
        assert!(!scratch_is_local(Some(1), Some(2), Some(10 * g), 4));
        assert!(!scratch_is_local(None, Some(2), Some(44 * g), 4)); // unknown work dev
        assert!(!scratch_is_local(Some(1), Some(2), None, 4));
        assert!(scratch_is_local(Some(1), Some(2), Some(13 * g), 4));
        assert!(!scratch_is_local(Some(1), Some(2), Some(13 * g), 8)); // 8 jobs need > 20 GiB
    }

    #[test]
    fn unique_names_differ() {
        assert_ne!(unique_scratch_name(7), unique_scratch_name(7));
    }

    #[test]
    fn probes_work_here() {
        let hw = hardware();
        assert!(hw.cpus >= 1 && hw.perf_cores >= 1 && hw.ram_mb > 0);
        assert!(free_bytes(&std::env::temp_dir()).is_some());
    }
}

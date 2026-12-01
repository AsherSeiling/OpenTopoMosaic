use crate::paths::Layout;
use anyhow::Result;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Write `v` as pretty JSON to `<reports>/<stage>.json` (atomic rename).
pub fn write_report<T: Serialize>(layout: &Layout, stage: &str, v: &T) -> Result<()> {
    write_json(&layout.report(stage), v)
}

static JSON_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let seq = JSON_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = PathBuf::from(format!("{}.tmp.{}.{}", path.display(), std::process::id(), seq));
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Sheets set aside by any stage. Persisted at `<reports>/quarantine.json`;
/// later stages skip quarantined sheets. Each stage clears its own entries
/// before re-evaluating (`clear_stage`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Quarantine {
    pub entries: Vec<QuarantineEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuarantineEntry {
    pub scan_id: u64,
    pub stage: String,
    pub check: String,
    pub reason: String,
}

impl Quarantine {
    pub fn load(layout: &Layout) -> Quarantine {
        read_json(&layout.report("quarantine")).unwrap_or_default()
    }
    pub fn save(&self, layout: &Layout) -> Result<()> {
        write_report(layout, "quarantine", self)
    }
    pub fn clear_stage(&mut self, stage: &str) {
        self.entries.retain(|e| e.stage != stage);
    }
    pub fn add(&mut self, scan_id: u64, stage: &str, check: &str, reason: impl Into<String>) {
        self.entries.push(QuarantineEntry {
            scan_id,
            stage: stage.into(),
            check: check.into(),
            reason: reason.into(),
        });
    }
    pub fn contains(&self, scan_id: u64) -> bool {
        self.entries.iter().any(|e| e.scan_id == scan_id)
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let l = Layout::new(d.path(), "t");
        let mut q = Quarantine::default();
        q.add(5, "clip", "crs", "NAD83 file, NAD27 catalog");
        q.add(6, "qa", "collar", "3px");
        q.save(&l).unwrap();
        let mut q2 = Quarantine::load(&l);
        assert!(q2.contains(5));
        q2.clear_stage("qa");
        assert!(!q2.contains(6));
    }
}

//! Manual corrections, read from `<work>/<aoi>/overrides.toml`.
//!
//! ```toml
//! blacklist = [148897]                 # never select these scan_ids
//! qa_accept = [143684]                 # reviewed: ignore QA failures for these
//! [[force_edition]]                    # use this sheet for its cell in an epoch
//! epoch = "latest"
//! scan_id = 143683
//! [[shift]]                            # translate source georeferencing (source CRS units)
//! scan_id = 143684
//! dx = 3.0
//! dy = -2.0
//! ```

use crate::Datum;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Overrides {
    #[serde(default)]
    pub blacklist: Vec<u64>,
    #[serde(default)]
    pub qa_accept: Vec<u64>,
    #[serde(default)]
    pub force_edition: Vec<ForceEdition>,
    #[serde(default)]
    pub shift: Vec<Shift>,
    #[serde(default)]
    pub force_datum: Vec<ForceDatum>,
    /// Runtime only (never read from or written to overrides.toml): datum classes `select` must
    /// not pick, because this machine has no grid transform for them (`Gdal::unsupported_datums`
    /// plus every catalog datum that `Datum::from_catalog` cannot classify) or because `clip`
    /// quarantined a scan of that class for its CRS in this run.
    #[serde(skip)]
    pub unsupported_datums: Vec<Datum>,
    /// Runtime only: `true` also excludes every `Datum::Other` (catalog values this build does
    /// not know, e.g. "Astronomical", "Regional"). Set whenever a datum filter is installed.
    #[serde(skip)]
    pub exclude_other_datums: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForceEdition {
    pub epoch: String,
    pub scan_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Shift {
    pub scan_id: u64,
    pub dx: f64,
    pub dy: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForceDatum {
    pub scan_id: u64,
    /// Datum name ("NAD27" or "NAD83") overriding catalog-vs-file mismatch quarantine in `clip`.
    pub datum: String,
}

pub const TEMPLATE: &str = "# histopo overrides — see crates/core/src/overrides.rs for the format.\n\
blacklist = []\nqa_accept = []\n# [[force_edition]]\n# epoch = \"latest\"\n# scan_id = 0\n\
# [[shift]]\n# scan_id = 0\n# dx = 0.0\n# dy = 0.0\n\
# [[force_datum]]\n# scan_id = 0\n# datum = \"NAD27\"\n";

impl Overrides {
    /// Load overrides; a missing file yields defaults and writes a template.
    pub fn load_or_init(path: &Path) -> Result<Overrides> {
        if !path.exists() {
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(path, TEMPLATE)?;
            return Ok(Overrides::default());
        }
        let text = std::fs::read_to_string(path)?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
    pub fn is_blacklisted(&self, id: u64) -> bool {
        self.blacklist.contains(&id)
    }
    pub fn is_accepted(&self, id: u64) -> bool {
        self.qa_accept.contains(&id)
    }
    pub fn shift_for(&self, id: u64) -> Option<Shift> {
        self.shift.iter().copied().find(|s| s.scan_id == id)
    }
    pub fn datum_for(&self, id: u64) -> Option<Datum> {
        self.force_datum.iter().find(|d| d.scan_id == id).map(|d| Datum::from_catalog(&d.datum))
    }
    /// Install the runtime datum filter from a GDAL preflight: datums without a verified grid
    /// transform, and unknown (`Other`) catalog datums, are never selected.
    pub fn set_datum_filter(&mut self, unsupported: Vec<Datum>) {
        for d in unsupported {
            if !self.unsupported_datums.contains(&d) {
                self.unsupported_datums.push(d);
            }
        }
        self.exclude_other_datums = true;
    }
    /// Why a sheet with catalog datum string `datum` cannot be planned, if it cannot.
    /// A forced datum override rescues the sheet.
    pub fn datum_excluded(&self, scan_id: u64, datum: &str) -> Option<String> {
        if self.datum_for(scan_id).is_some() {
            return None;
        }
        let d = Datum::from_catalog(datum);
        let bad = match &d {
            Datum::Other(_) => self.exclude_other_datums || self.unsupported_datums.contains(&d),
            _ => self.unsupported_datums.contains(&d),
        };
        bad.then(|| format!("unsupported datum '{}'", datum.trim()))
    }
    pub fn forced_for_epoch(&self, epoch: &str) -> Vec<u64> {
        self.force_edition.iter().filter(|f| f.epoch == epoch).map(|f| f.scan_id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn template_parses_and_full_example() {
        let o: Overrides = toml::from_str(TEMPLATE).unwrap();
        assert_eq!(o, Overrides::default());
        let o: Overrides = toml::from_str(
            "blacklist=[1]\n[[force_edition]]\nepoch=\"latest\"\nscan_id=2\n[[shift]]\nscan_id=3\ndx=1.5\ndy=-2\n[[force_datum]]\nscan_id=4\ndatum=\"NAD27\"\n",
        )
        .unwrap();
        assert!(o.is_blacklisted(1));
        assert_eq!(o.forced_for_epoch("latest"), vec![2]);
        assert_eq!(o.shift_for(3).unwrap().dy, -2.0);
        assert_eq!(o.datum_for(4), Some(Datum::Nad27));
    }
    #[test]
    fn datum_filter_excludes_unsupported_unless_forced() {
        let mut o = Overrides::default();
        assert!(o.datum_excluded(1, "Old Hawaiian").is_none());
        o.set_datum_filter(vec![Datum::OldHawaiian]);
        assert!(o.datum_excluded(1, "Old Hawaiian").is_some());
        assert!(o.datum_excluded(1, "NAD27").is_none() && o.datum_excluded(1, "Unstated").is_none());
        assert!(o.datum_excluded(1, "Astronomical").is_some());
        assert!(o.datum_excluded(1, "Puerto Rico").is_none());
        o.force_datum.push(ForceDatum { scan_id: 1, datum: "NAD27".into() });
        assert!(o.datum_excluded(1, "Old Hawaiian").is_none());
    }
    #[test]
    fn init_writes_template() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("o.toml");
        assert_eq!(Overrides::load_or_init(&p).unwrap(), Overrides::default());
        assert!(p.exists());
    }
}

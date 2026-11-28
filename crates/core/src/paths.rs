use std::path::PathBuf;

/// Directory layout under `work_dir`. All data lives here, never in the repo.
///
/// ```text
/// <work>/catalog/htmc.sqlite, raw/            shared catalog
/// <work>/<aoi>/aoi.geojson, plan.json, overrides.toml
/// <work>/<aoi>/downloads/<scan_id>.tif        raw (deleted after clip)
/// <work>/<aoi>/clipped/<band>/<scan_id>.tif   + <scan_id>.json sidecar
/// <work>/<aoi>/vrt/<epoch>_<band>.vrt
/// <work>/<aoi>/histopo_<epoch>_<band>_<aoi>.tif   COGs
/// <work>/<aoi>/footprints.gpkg, histopo_<aoi>.qgs
/// <work>/<aoi>/reports/<stage>.json, quarantine/, RUN_SUMMARY.md
/// ```
#[derive(Debug, Clone)]
pub struct Layout {
    pub work: PathBuf,
    pub aoi_name: String,
}

impl Layout {
    pub fn new(work: impl Into<PathBuf>, aoi_name: &str) -> Self {
        Self { work: work.into(), aoi_name: aoi_name.to_string() }
    }
    pub fn catalog_dir(&self) -> PathBuf {
        self.work.join("catalog")
    }
    pub fn catalog_db(&self) -> PathBuf {
        self.catalog_dir().join("htmc.sqlite")
    }
    pub fn catalog_raw_dir(&self) -> PathBuf {
        self.catalog_dir().join("raw")
    }
    pub fn aoi_dir(&self) -> PathBuf {
        self.work.join(&self.aoi_name)
    }
    pub fn aoi_geojson(&self) -> PathBuf {
        self.aoi_dir().join("aoi.geojson")
    }
    pub fn plan_json(&self) -> PathBuf {
        self.aoi_dir().join("plan.json")
    }
    pub fn overrides(&self) -> PathBuf {
        self.aoi_dir().join("overrides.toml")
    }
    pub fn downloads_dir(&self) -> PathBuf {
        self.aoi_dir().join("downloads")
    }
    pub fn download_path(&self, scan_id: u64) -> PathBuf {
        self.downloads_dir().join(format!("{scan_id}.tif"))
    }
    pub fn clipped_dir(&self, band: &str) -> PathBuf {
        self.aoi_dir().join("clipped").join(band)
    }
    pub fn clipped_path(&self, band: &str, scan_id: u64) -> PathBuf {
        self.clipped_dir(band).join(format!("{scan_id}.tif"))
    }
    pub fn clipped_meta(&self, band: &str, scan_id: u64) -> PathBuf {
        self.clipped_dir(band).join(format!("{scan_id}.json"))
    }
    pub fn vrt_dir(&self) -> PathBuf {
        self.aoi_dir().join("vrt")
    }
    pub fn vrt_path(&self, epoch: &str, band: &str) -> PathBuf {
        self.vrt_dir().join(format!("{epoch}_{band}.vrt"))
    }
    pub fn cog_path(&self, epoch: &str, band: &str) -> PathBuf {
        self.aoi_dir().join(format!("histopo_{epoch}_{band}_{}.tif", self.aoi_name))
    }
    pub fn footprints_gpkg(&self) -> PathBuf {
        self.aoi_dir().join("footprints.gpkg")
    }
    pub fn qgs_path(&self) -> PathBuf {
        self.aoi_dir().join(format!("histopo_{}.qgs", self.aoi_name))
    }
    pub fn reports_dir(&self) -> PathBuf {
        self.aoi_dir().join("reports")
    }
    pub fn report(&self, stage: &str) -> PathBuf {
        self.reports_dir().join(format!("{stage}.json"))
    }
    pub fn quarantine_dir(&self) -> PathBuf {
        self.reports_dir().join("quarantine")
    }
    pub fn summary_md(&self) -> PathBuf {
        self.reports_dir().join("RUN_SUMMARY.md")
    }
    /// Statistics report regenerated after every run.
    pub fn report_pdf(&self) -> PathBuf {
        self.aoi_dir().join(format!("histopo_{}_report.pdf", self.aoi_name))
    }
    /// Timestamped copies of every run's PDF report.
    pub fn report_history_dir(&self) -> PathBuf {
        self.reports_dir().join("history")
    }
    pub fn scratch_dir(&self) -> PathBuf {
        self.aoi_dir().join("tmp")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        let l = Layout::new("/w", "putnam");
        assert_eq!(l.cog_path("latest", "24k"), PathBuf::from("/w/putnam/histopo_latest_24k_putnam.tif"));
        assert_eq!(l.qgs_path(), PathBuf::from("/w/putnam/histopo_putnam.qgs"));
        assert_eq!(l.clipped_meta("62k", 7), PathBuf::from("/w/putnam/clipped/62k/7.json"));
    }
}

use std::path::{Path, PathBuf};

/// Directory layout under `work_dir`. All data lives here, never in the repo.
///
/// ```text
/// <work>/catalog/                          shared HTMC sqlite, raw/, bin/, QA stores
/// <work>/catalog/reports/                  catalog_report.pdf
/// <work>/cache/downloads/<scan_id>.tif     shared raw scan cache (deduped across AOIs/blocks)
/// <work>/cache/regions/<name>.geojson      cached state/region boundaries
/// <work>/blocks/<area>/                    multi-block workspaces (configs, bin, logs, aois/)
/// <work>/<aoi>/aoi.geojson, plan.json, overrides.toml
/// <work>/<aoi>/clipped/<band>/<scan_id>.{tif,json}
/// <work>/<aoi>/vrt/<epoch>_<band>.vrt
/// <work>/<aoi>/histopo_<epoch>_<band>_<aoi>.tif   COGs
/// <work>/<aoi>/footprints.gpkg, histopo_<aoi>.qgs
/// <work>/<aoi>/histopo_<aoi>_report.{pdf,md,json}
/// <work>/<aoi>/reports/<stage>.json, pdf/<tool>_report.pdf, quarantine/, logs/, history/
/// ```
#[derive(Debug, Clone)]
pub struct Layout {
    pub work: PathBuf,
    pub aoi_name: String,
    /// Optional explicit AOI directory (used for nested block workspaces like `blocks/<area>/aois/<block>`).
    pub aoi_dir_path: Option<PathBuf>,
}

impl Layout {
    pub fn new(work: impl Into<PathBuf>, aoi_name: &str) -> Self {
        Self { work: work.into(), aoi_name: aoi_name.to_string(), aoi_dir_path: None }
    }
    pub fn with_aoi_dir(work: impl Into<PathBuf>, aoi_name: &str, aoi_dir: impl Into<PathBuf>) -> Self {
        Self { work: work.into(), aoi_name: aoi_name.to_string(), aoi_dir_path: Some(aoi_dir.into()) }
    }
    pub fn from_config(cfg: &crate::Config) -> Self {
        let work = cfg.work_dir();
        let dir = cfg.aoi.dir.as_deref().map(|d| {
            let p = Path::new(d);
            if p.is_absolute() { p.to_path_buf() } else { work.join(p) }
        });
        Self { work, aoi_name: cfg.aoi.name.clone(), aoi_dir_path: dir }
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
    pub fn catalog_reports_dir(&self) -> PathBuf {
        self.catalog_dir().join("reports")
    }
    pub fn catalog_report_pdf(&self) -> PathBuf {
        self.catalog_reports_dir().join("catalog_report.pdf")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.work.join("cache")
    }
    pub fn regions_dir(&self) -> PathBuf {
        self.cache_dir().join("regions")
    }
    pub fn blocks_dir(&self, area: &str) -> PathBuf {
        self.work.join("blocks").join(area)
    }
    pub fn aoi_dir(&self) -> PathBuf {
        self.aoi_dir_path.clone().unwrap_or_else(|| self.work.join(&self.aoi_name))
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
    /// Shared raw-scan download cache across all AOIs and blocks (`<work>/cache/downloads`).
    pub fn downloads_dir(&self) -> PathBuf {
        self.cache_dir().join("downloads")
    }
    pub fn legacy_downloads_dir(&self) -> PathBuf {
        self.aoi_dir().join("downloads")
    }
    pub fn download_path(&self, scan_id: u64) -> PathBuf {
        self.downloads_dir().join(format!("{scan_id}.tif"))
    }
    /// Returns `<work>/cache/downloads/<id>.tif` if present, else legacy `<aoi>/downloads/<id>.tif`.
    pub fn existing_download_path(&self, scan_id: u64) -> PathBuf {
        let shared = self.download_path(scan_id);
        if shared.exists() {
            return shared;
        }
        let legacy = self.legacy_downloads_dir().join(format!("{scan_id}.tif"));
        if legacy.exists() { legacy } else { shared }
    }
    /// The cached raw scan when it is a complete, verified download (its `.verified/<id>.tif.len`
    /// marker, written by `fetch`, matches the file size). Probes read these locally instead of
    /// over /vsicurl/.
    pub fn verified_download_path(&self, scan_id: u64) -> Option<PathBuf> {
        let p = self.existing_download_path(scan_id);
        let len = std::fs::metadata(&p).ok().filter(|m| m.is_file())?.len();
        let marker = p.parent()?.join(".verified").join(format!("{}.len", p.file_name()?.to_str()?));
        let v: u64 = std::fs::read_to_string(marker).ok()?.trim().parse().ok()?;
        (v == len).then_some(p)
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
    pub fn report_pdf_dir(&self) -> PathBuf {
        self.reports_dir().join("pdf")
    }
    pub fn tool_report_pdf(&self, tool: &str) -> PathBuf {
        self.report_pdf_dir().join(format!("{tool}_report.pdf"))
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
        assert_eq!(l.download_path(42), PathBuf::from("/w/cache/downloads/42.tif"));
        assert_eq!(l.tool_report_pdf("fetch"), PathBuf::from("/w/putnam/reports/pdf/fetch_report.pdf"));
        let nested = Layout::with_aoi_dir("/w", "az_b1", "/w/blocks/az/aois/az_b1");
        assert_eq!(nested.aoi_dir(), PathBuf::from("/w/blocks/az/aois/az_b1"));
        assert_eq!(nested.downloads_dir(), PathBuf::from("/w/cache/downloads"));
    }
}

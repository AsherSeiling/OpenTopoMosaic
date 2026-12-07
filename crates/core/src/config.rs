use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Root for all data; "~" is expanded. Never inside the repo.
    pub work_dir: String,
    pub aoi: AoiConfig,
    #[serde(default)]
    pub catalog: CatalogConfig,
    /// Ordered coarse -> fine. Draw order follows this order.
    pub bands: Vec<BandConfig>,
    pub epochs: Vec<EpochConfig>,
    #[serde(default)]
    pub decade_policy: DecadePolicy,
    #[serde(default)]
    pub fetch: FetchConfig,
    #[serde(default)]
    pub clip: ClipConfig,
    #[serde(default)]
    pub mosaic: MosaicConfig,
    #[serde(default)]
    pub qa: QaConfig,
    #[serde(default)]
    pub publish: PublishConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AoiConfig {
    /// Short name used in file names, e.g. "putnam".
    pub name: String,
    /// Optional AOI directory path (relative to `work_dir` or absolute); defaults to `<work>/<name>`.
    #[serde(default)]
    pub dir: Option<String>,
    /// Census county GEOID (state+county FIPS), e.g. "47141".
    pub geoid: String,
    #[serde(default = "default_tigerweb")]
    pub tigerweb_url: String,
}

fn default_tigerweb() -> String {
    "https://tigerweb.geo.census.gov/arcgis/rest/services/TIGERweb/State_County/MapServer/1/query"
        .into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogConfig {
    pub bulk_url: String,
    pub tnm_api_url: String,
    /// Re-sync the bulk CSV when the local copy is older than this.
    pub max_age_days: u32,
}

impl Default for CatalogConfig {
    fn default() -> Self {
        Self {
            bulk_url: "https://thor-f5.er.usgs.gov/ngtoc/metadata/misc/topomaps_all.zip".into(),
            tnm_api_url: "https://tnmaccess.nationalmap.gov/api/v1/products".into(),
            max_age_days: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandConfig {
    /// "250k", "100k", "62k", "24k"
    pub name: String,
    /// Catalog `map_scale` values that belong to this band.
    pub scales: Vec<u32>,
    /// Layer visible only when the map scale denominator is below this value
    /// (zoom-out cutoff). None = always visible.
    #[serde(default)]
    pub visible_below: Option<u32>,
    /// Catalog `grid_size` values accepted (e.g. "7.5 X 7.5 Minute"); empty = any.
    #[serde(default)]
    pub grid_sizes: Vec<String>,
    /// Catalog `variations` never selected. Default: the photo-image editions (orthophotoquads
    /// and orthophotomaps are aerial photographs, not line-drawn topos) and planimetric maps
    /// (no contours).
    #[serde(default = "default_exclude_variations")]
    pub exclude_variations: Vec<String>,
    /// Optional coarser fallback scales (e.g. [48000, 50000, 62500, 63360]) used only to fill
    /// uncovered gaps where this band has no eligible line-drawn sheet.
    /// When omitted on the `"24k"` band, defaults to 15' 1:62,500 sheets (`"15 X 15 Minute"`);
    /// set `fallback_scales = []` to disable fallback.
    #[serde(default)]
    pub fallback_scales: Option<Vec<u32>>,
    /// Grid sizes accepted for `fallback_scales`; empty = any grid size.
    #[serde(default)]
    pub fallback_grid_sizes: Vec<String>,
    /// Fill AOI gaps with sheets of this band's own `scales` whose `grid_size` is NOT in
    /// `grid_sizes` (e.g. 7.5 X 15 Minute or "NA" 1:24,000 island sheets) before falling back to
    /// the coarser `fallback_scales`. Default on; only has an effect when `grid_sizes` is set.
    #[serde(default = "default_true")]
    pub same_scale_fill: bool,
    /// Pin the band's Web-Mercator zoom level (e.g. `zoom = 16`). When set, `clip` uses it as is
    /// and skips the native-resolution probes (local gdalinfo / `/vsicurl/` header reads).
    #[serde(default)]
    pub zoom: Option<u8>,
    /// Use scans whose catalog `geotiff_url` is "Unregistered" (no GeoTIFF published): `fetch`
    /// downloads their GeoPDF and rasterises it (`fetch.pdf_dpi`), `clip` georeferences it from the
    /// PDF registration plus the neatline fit. Ranks below a registered edition of the same date.
    #[serde(default = "default_true")]
    pub use_unregistered: bool,
}

const DEFAULT_24K_FALLBACK_SCALES: &[u32] = &[48000, 50000, 62500, 63360];
const DEFAULT_24K_FALLBACK_GRIDS: &[&str] = &["15 X 15 Minute"];

impl BandConfig {
    /// Scales accepted as coarser gap-fillers when no sheet in `self.scales` covers a cell.
    pub fn effective_fallback_scales(&self) -> &[u32] {
        match &self.fallback_scales {
            Some(v) => v.as_slice(),
            None if self.name == "24k" => DEFAULT_24K_FALLBACK_SCALES,
            None => &[],
        }
    }

    /// True when a sheet of `scale`/`grid_size` is a same-scale gap filler: its scale belongs to
    /// this band but its grid is outside `grid_sizes`.
    pub fn same_scale_fill_matches(&self, scale: u32, grid_size: &str) -> bool {
        self.same_scale_fill
            && !self.grid_sizes.is_empty()
            && self.scales.contains(&scale)
            && !self.grid_sizes.iter().any(|g| g.eq_ignore_ascii_case(grid_size.trim()))
    }

    /// Grid sizes required for `effective_fallback_scales` (`["15 X 15 Minute"]` by default for 24k).
    pub fn fallback_grid_matches(&self, grid_size: &str) -> bool {
        let g = grid_size.trim();
        if !self.fallback_grid_sizes.is_empty() {
            return self.fallback_grid_sizes.iter().any(|x| x.eq_ignore_ascii_case(g));
        }
        if self.fallback_scales.is_none() && self.name == "24k" {
            return DEFAULT_24K_FALLBACK_GRIDS.iter().any(|x| x.eq_ignore_ascii_case(g));
        }
        true
    }
}

fn default_exclude_variations() -> Vec<String> {
    vec!["OrthophotoQuad".into(), "OrthophotoMap".into(), "Planimetric".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpochConfig {
    pub name: String,
    pub rule: EpochRule,
    /// Start year of the decade, required when rule = "decade".
    #[serde(default)]
    pub decade: Option<i32>,
    /// Year window of the map series, required when rule = "series": each cell gets its latest
    /// edition dated within [from, to]; cells without one get the edition nearest the window.
    #[serde(default)]
    pub from: Option<i32>,
    #[serde(default)]
    pub to: Option<i32>,
    /// Exact `date_on_map` year filter (used when rule = "edition"), or target center year
    /// (used when rule = "nearest").
    #[serde(default)]
    pub year: Option<i32>,
    /// Exact `imprint_year` filter (used when rule = "edition", e.g. 1983 reprint of 1954 map).
    #[serde(default)]
    pub imprint: Option<i32>,
    /// Directional age bias for rule = "nearest" in `-1.0..=1.0` (`< 0` favors older maps at/before
    /// `year`, `0.0` balanced symmetric distance, `> 0` favors newer maps at/after `year`; `-1.0` /
    /// `+1.0` strictly prefer one side and only fall back across `year` to fill gaps).
    #[serde(default)]
    pub bias: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EpochRule {
    Latest,
    Earliest,
    Decade,
    Series,
    Edition,
    #[serde(alias = "target", alias = "distribution")]
    Nearest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecadePolicy {
    /// Publish a decade layer only when it covers 100% of the band's available area.
    #[default]
    Strict,
    /// Publish whatever is available.
    Partial,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchConfig {
    pub concurrency: usize,
    pub keep_downloads: bool,
    pub retries: u32,
    pub timeout_secs: u64,
    /// When fetch and clip run together: max raw downloads waiting to be clipped
    /// (bounds disk use; fetch pauses until clip catches up).
    #[serde(default = "default_max_pending")]
    pub max_pending: usize,
    /// Rasterisation DPI for GeoPDF-only ("Unregistered") scans. The embedded scan tiles are
    /// ~616-660 ppi (1.0 m/px at 1:24,000), so 600 keeps their detail; the clip warp then
    /// area-averages down to the band zoom.
    #[serde(default = "default_pdf_dpi")]
    pub pdf_dpi: u32,
}
fn default_max_pending() -> usize {
    32
}
fn default_pdf_dpi() -> u32 {
    600
}
impl Default for FetchConfig {
    fn default() -> Self {
        Self { concurrency: 12, keep_downloads: false, retries: 4, timeout_secs: 600, max_pending: default_max_pending(), pdf_dpi: default_pdf_dpi() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipConfig {
    /// Parallel gdalwarp processes. 0 (default) = auto: performance cores, RAM-capped
    /// (see `sys::auto_clip`). Explicit values are used as written.
    #[serde(default)]
    pub jobs: usize,
    /// -wo NUM_THREADS per gdalwarp. 0 (default) = auto: logical CPUs / jobs.
    #[serde(default)]
    pub threads_per_job: usize,
    /// gdalwarp `-wm` in MiB. Unset: derived when `jobs` is auto, else GDAL's default.
    #[serde(default)]
    pub warp_memory_mb: Option<u64>,
    /// `GDAL_CACHEMAX` (MiB) per gdalwarp. Unset: derived when `jobs` is auto, else the
    /// runner default (512).
    #[serde(default)]
    pub cache_mb: Option<u64>,
    /// Directory for clip's transient raw warp output (`<id>.raw.tmp.tif`, uncompressed).
    /// Overridden by env `HISTOPO_SCRATCH`. Unset: the system temp dir when the work dir is
    /// on another device and has room (`jobs x 2 GB + 4 GB`), else next to the clipped output.
    #[serde(default)]
    pub scratch_dir: Option<PathBuf>,
    pub resampling: String,
    /// Vertices per neatline edge.
    pub densify: usize,
    /// Allowed upsampling past native resolution when choosing the web zoom level
    /// (0.0 = never upsample; 0.10 = allow target pixel up to 10% finer than native).
    pub upsample_tolerance: f64,
    /// Correct scan distortion from the printed neatline (GCP polynomial in the warp).
    #[serde(default = "default_true")]
    pub distortion: bool,
    /// Warp engine: "rust" (default: in-process bilinear/average warp driven by one
    /// `gdaltransform` call; falls back to gdalwarp per sheet when it cannot reproduce the
    /// gdalwarp call) or "gdal" (one `gdalwarp` per sheet). See docs/specs/clip.md.
    #[serde(default = "default_warper")]
    pub warper: String,
}
fn default_warper() -> String {
    "rust".into()
}
impl ClipConfig {
    /// Effective concurrent clip jobs (explicit value, else auto).
    pub fn effective_jobs(&self) -> usize {
        if self.jobs > 0 { self.jobs } else { crate::sys::auto_clip(crate::sys::hardware()).jobs }
    }
    /// Effective gdalwarp threads per job (explicit value, else auto for the effective jobs).
    pub fn effective_threads(&self) -> usize {
        if self.threads_per_job > 0 {
            self.threads_per_job
        } else {
            match crate::sys::hardware().cpus.checked_div(self.jobs) {
                Some(t) => t.max(1),
                None => crate::sys::auto_clip(crate::sys::hardware()).threads_per_job,
            }
        }
    }
    /// `-wm` in MiB to pass to gdalwarp, if any.
    pub fn effective_warp_mem_mb(&self) -> Option<u64> {
        self.warp_memory_mb.or_else(|| (self.jobs == 0).then(|| crate::sys::auto_clip(crate::sys::hardware()).warp_mem_mb))
    }
    /// `GDAL_CACHEMAX` in MiB to pass to gdalwarp, if overriding the runner default.
    pub fn effective_cache_mb(&self) -> Option<u64> {
        self.cache_mb.or_else(|| (self.jobs == 0).then(|| crate::sys::auto_clip(crate::sys::hardware()).cache_mb))
    }
}
impl Default for ClipConfig {
    fn default() -> Self {
        Self {
            jobs: 0,
            threads_per_job: 0,
            warp_memory_mb: None,
            cache_mb: None,
            scratch_dir: None,
            resampling: "auto".into(),
            densify: 100,
            upsample_tolerance: 0.10,
            distortion: true,
            warper: default_warper(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MosaicConfig {
    pub jpeg_quality: u8,
    /// Delete clipped intermediates (and VRTs) once every layer is built. Sidecars stay, so
    /// `--resume` still reuses them; a layer that must be rebuilt re-fetches its pruned sheets.
    #[serde(default)]
    pub prune_clipped: bool,
    /// Colour matching between scans (paper, ink and woodland tint matched per layer).
    #[serde(default)]
    pub color: ColorConfig,
    /// Half-width (px) of the core repaired around each printed neatline at sheet seams;
    /// 0 = measure seams only.
    #[serde(default = "default_seam_fix_px")]
    pub seam_fix_px: i64,
    /// Find and remove printed 1000 m UTM grid lines (later reprints) before mosaicking.
    #[serde(default = "default_true")]
    pub remove_grid: bool,
    /// Also remove red PLSS / land-survey grid lines along expected grid windows.
    #[serde(default)]
    pub remove_red_grid: bool,
    /// Build an external `<vrt>.ovr` pyramid over the combined VRT in `combine`. Off by default
    /// so `combine` delegates zooms to the block COGs' internal overviews + overviewed seam patches.
    #[serde(default)]
    pub combine_external_overviews: bool,
    /// COG writer: "rust" (default; in-process pure-Rust GoogleMapsCompatible writer with
    /// incremental tile reuse, falls back to gdal on error) or "gdal" (gdal_translate -of COG
    /// over the layer VRT).
    #[serde(default = "default_writer")]
    pub writer: String,
    /// Remove the remaining low-frequency paper-tone / tint differences between neighbouring
    /// sheets with smooth per-sheet offset fields solved from the seams (needs the rust COG
    /// writer; the fixed colour standard stays the anchor).
    #[serde(default = "default_true")]
    pub harmonize: bool,
    /// Prior weight of the harmonisation solve: 1.0 default, larger = freer fields (capped at
    /// +-6 levels), 0 = off.
    #[serde(default = "default_harmonize_strength")]
    pub harmonize_strength: f32,
    /// Largest per-channel correction (levels) before the tone weight.
    #[serde(default = "default_harmonize_max_offset")]
    pub harmonize_max_offset: f32,
    /// When blocks of a large area are combined (`histopo harmonize-blocks`, run by scripts/blocks.py before
    /// `combine`), also remove the tone step across block boundaries with one smooth correction field per
    /// block (re-composed from the lossless clipped sheets). Needs `harmonize`.
    #[serde(default = "default_true")]
    pub harmonize_blocks: bool,
}
fn default_harmonize_max_offset() -> f32 {
    24.0
}
fn default_harmonize_strength() -> f32 {
    1.0
}
fn default_writer() -> String {
    "rust".into()
}
fn default_seam_fix_px() -> i64 {
    2
}
fn default_true() -> bool {
    true
}
impl Default for MosaicConfig {
    fn default() -> Self {
        Self {
            jpeg_quality: 85,
            prune_clipped: false,
            color: ColorConfig::default(),
            seam_fix_px: default_seam_fix_px(),
            remove_grid: true,
            remove_red_grid: false,
            combine_external_overviews: false,
            writer: default_writer(),
            harmonize: true,
            harmonize_strength: default_harmonize_strength(),
            harmonize_max_offset: default_harmonize_max_offset(),
            harmonize_blocks: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ColorConfig {
    /// Correct every sheet to the fixed standard (applied in the clip stage, first step after
    /// cropping): white balance from paper, then black/white levels from ink and paper.
    pub enabled: bool,
    /// Standard paper colour; default = USGS symbol sheet white (255,255,255).
    pub paper: Option<[u8; 3]>,
    /// Standard line-work black; default = USGS symbol sheet black (35,31,32).
    pub ink: Option<[u8; 3]>,
    /// Woodland target; default = the symbol sheet's woodland deepened by `tint_strength`.
    pub tint: Option<[u8; 3]>,
    /// Standard water fill colour; default = USGS light cyan-blue (208,240,248).
    pub water: Option<[u8; 3]>,
    /// Depth of the woodland target relative to the symbol sheet's pale tint (which is lighter
    /// than the printed 1950s-90s woodland); 0 turns the woodland step off.
    pub tint_strength: f64,
}
impl Default for ColorConfig {
    fn default() -> Self {
        Self { enabled: true, paper: None, ink: None, tint: None, water: None, tint_strength: 1.5 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QaConfig {
    /// RGB >= this on all channels counts as near-white.
    pub white_threshold: u8,
    /// Fail if a near-white strip wider than this many px remains at a sheet edge.
    pub collar_max_px: u32,
    /// Fail if the valid-data footprint differs from the expected cell by more px.
    pub offset_max_px: f64,
    /// Fail if gaps or overlaps between neighbouring sheets exceed this many px.
    pub seam_max_px: u32,
    /// Read each selected scan's title block (OCR) and exclude scans titled as another quad.
    #[serde(default = "default_true")]
    pub title_check: bool,
    /// Compare every clipped sheet with every other one built (shared fingerprint store) and
    /// exclude scans that duplicate another quad's map.
    #[serde(default = "default_true")]
    pub duplicate_check: bool,
}
impl Default for QaConfig {
    fn default() -> Self {
        Self { white_threshold: 235, collar_max_px: 1, offset_max_px: 2.0, seam_max_px: 1, title_check: true, duplicate_check: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishConfig {
    pub osm_xyz_url: String,
}
impl Default for PublishConfig {
    fn default() -> Self {
        Self { osm_xyz_url: "https://tile.openstreetmap.org/{z}/{x}/{y}.png".into() }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.bands.is_empty() {
            bail!("config: at least one band required");
        }
        let mut seen = std::collections::HashSet::new();
        for b in &self.bands {
            for s in &b.scales {
                if !seen.insert(*s) {
                    bail!("config: scale {s} appears in more than one band");
                }
            }
        }
        if !matches!(self.clip.warper.as_str(), "gdal" | "rust") {
            bail!("config: clip.warper must be \"gdal\" or \"rust\" (got {:?})", self.clip.warper);
        }
        for e in &self.epochs {
            if e.rule == EpochRule::Decade && e.decade.is_none() {
                bail!("config: epoch {} has rule=decade but no `decade` year", e.name);
            }
            if e.rule == EpochRule::Series && !matches!((e.from, e.to), (Some(a), Some(b)) if a <= b) {
                bail!("config: epoch {} has rule=series but no valid `from`/`to` years", e.name);
            }
            if e.rule == EpochRule::Edition
                && e.year.is_none()
                && e.imprint.is_none()
                && !matches!((e.from, e.to), (Some(a), Some(b)) if a <= b)
            {
                bail!("config: epoch {} has rule=edition but no `year`, `imprint`, or `from`/`to` filter", e.name);
            }
            if e.rule == EpochRule::Nearest {
                if e.year.is_none() {
                    bail!("config: epoch {} has rule=nearest but no `year` target", e.name);
                }
                if let Some(bias) = e.bias {
                    if !bias.is_finite() || !(-1.0..=1.0).contains(&bias) {
                        bail!("config: epoch {} `bias` must be finite and in -1.0..=1.0 (got {bias})", e.name);
                    }
                }
            }
        }
        if !matches!(self.mosaic.writer.as_str(), "gdal" | "rust") {
            bail!("config: mosaic.writer must be \"gdal\" or \"rust\"");
        }
        if !(1..=100).contains(&self.mosaic.jpeg_quality) {
            bail!("config: jpeg_quality must be 1..=100");
        }
        Ok(())
    }

    pub fn work_dir(&self) -> PathBuf {
        expand_tilde(&self.work_dir)
    }

    pub fn band_for_scale(&self, scale: u32) -> Option<&BandConfig> {
        self.bands.iter().find(|b| b.scales.contains(&scale))
    }

    /// Band for a catalog sheet: scale match plus the band's grid_size filter (if any).
    pub fn band_for_sheet(&self, scale: u32, grid_size: &str) -> Option<&BandConfig> {
        self.bands
            .iter()
            .find(|b| b.scales.contains(&scale) && (b.grid_sizes.is_empty() || b.grid_sizes.iter().any(|g| g.eq_ignore_ascii_case(grid_size.trim()))))
    }

    pub fn band(&self, name: &str) -> Option<&BandConfig> {
        self.bands.iter().find(|b| b.name == name)
    }
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_zoom_pin_parses_in_the_format_blocks_py_writes() {
        // scripts/block_packing.py::pin_zoom_in_config puts `zoom = N` right after the band name.
        let b: BandConfig = toml::from_str("name = \"24k\"\nzoom = 16\nscales = [24000]\ngrid_sizes = [\"7.5 X 7.5 Minute\"]").unwrap();
        assert_eq!(b.zoom, Some(16));
        let b: BandConfig = toml::from_str("name = \"24k\"\nscales = [24000]").unwrap();
        assert_eq!(b.zoom, None);
    }

    #[test]
    fn warp_engine_defaults_to_rust() {
        let c: ClipConfig = toml::from_str("resampling = \"auto\"\ndensify = 100\nupsample_tolerance = 0.1").unwrap();
        assert_eq!(c.warper, "rust");
        let g: ClipConfig = toml::from_str("resampling = \"auto\"\ndensify = 100\nupsample_tolerance = 0.1\nwarper = \"gdal\"").unwrap();
        assert_eq!(g.warper, "gdal");
    }

    #[test]
    fn clip_explicit_values_are_untouched_and_unset_is_auto() {
        let explicit: ClipConfig = toml::from_str("jobs = 4\nthreads_per_job = 2\nresampling = \"auto\"\ndensify = 100\nupsample_tolerance = 0.1").unwrap();
        assert_eq!((explicit.effective_jobs(), explicit.effective_threads()), (4, 2));
        assert_eq!((explicit.effective_warp_mem_mb(), explicit.effective_cache_mb()), (None, None));
        let auto: ClipConfig = toml::from_str("resampling = \"auto\"\ndensify = 100\nupsample_tolerance = 0.1").unwrap();
        assert!(auto.effective_jobs() >= 2 && auto.effective_threads() >= 1);
        assert!(auto.effective_warp_mem_mb().is_some() && auto.effective_cache_mb().is_some());
    }

    pub const SAMPLE: &str = r#"
work_dir = "~/histopo-work"
[aoi]
name = "putnam"
geoid = "47141"
[[bands]]
name = "250k"
scales = [250000]
[[bands]]
name = "24k"
scales = [24000]
visible_below = 75000
[[epochs]]
name = "latest"
rule = "latest"
[[epochs]]
name = "1950s"
rule = "decade"
decade = 1950
"#;

    #[test]
    fn parses_and_defaults() {
        let c: Config = toml::from_str(SAMPLE).unwrap();
        c.validate().unwrap();
        assert_eq!(c.fetch.concurrency, 12);
        assert_eq!(c.decade_policy, DecadePolicy::Strict);
        assert_eq!(c.band_for_scale(24000).unwrap().name, "24k");
        assert!(c.band_for_scale(62500).is_none());
        assert_eq!(c.band_for_sheet(24000, "7.5 X 7.5 Minute").unwrap().name, "24k");
        assert!(c.work_dir().is_absolute());
    }

    #[test]
    fn rejects_duplicate_scale() {
        let bad = SAMPLE.replace("scales = [24000]", "scales = [250000]");
        let c: Config = toml::from_str(&bad).unwrap();
        assert!(c.validate().is_err());
    }
}

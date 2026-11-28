//! `histopo` — HTMC GeoTIFFs -> multi-scale, multi-epoch COG mosaics + QGIS project.
//!
//! Exit codes: 0 clean, 1 finished with quarantined sheets / QA failures, 2 hard failure.

mod summary;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use histopo_core::report::{read_json, write_json, write_report};
use histopo_core::{Config, Gdal, Layout, Overrides, Plan, Quarantine};
use serde::Serialize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

#[derive(Parser)]
#[command(name = "histopo", version, about = "USGS HTMC -> seamless multi-scale, multi-epoch mosaics")]
struct Cli {
    /// Pipeline config (TOML).
    #[arg(long, global = true, default_value = "configs/putnam.toml")]
    config: PathBuf,
    /// More logging (-v info, -vv debug).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Catalog management.
    Catalog {
        #[command(subcommand)]
        cmd: CatalogCmd,
    },
    /// Load the AOI, refresh the catalog if stale, select editions, write plan.json + coverage.json.
    Plan,
    /// Run the pipeline (all stages, or one with --stage).
    Run {
        /// Reuse outputs whose input hash matches (skip finished work).
        #[arg(long)]
        resume: bool,
        /// Run only this stage.
        #[arg(long, value_enum)]
        stage: Option<Stage>,
    },
    /// Run QA on the clipped sheets of the current plan.
    Qa,
    /// Publish outputs.
    Publish {
        #[arg(long, value_enum, default_value = "qgis")]
        target: Target,
    },
}

#[derive(Subcommand)]
enum CatalogCmd {
    /// Download/ingest the bulk HTMC CSV (falls back to the TNM Access API).
    Sync {
        /// Ignore ETag/Last-Modified and re-download.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Plan,
    Fetch,
    Clip,
    Qa,
    Mosaic,
    Publish,
}

const ALL_STAGES: [Stage; 6] = [Stage::Plan, Stage::Fetch, Stage::Clip, Stage::Qa, Stage::Mosaic, Stage::Publish];

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    Qgis,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Plan => "plan",
            Stage::Fetch => "fetch",
            Stage::Clip => "clip",
            Stage::Qa => "qa",
            Stage::Mosaic => "mosaic",
            Stage::Publish => "publish",
        }
    }
}

struct Ctx {
    cfg: Config,
    layout: Layout,
    gdal: Option<Gdal>,
}

impl Ctx {
    fn gdal(&mut self) -> Result<&Gdal> {
        if self.gdal.is_none() {
            let g = Gdal::detect()?;
            tracing::info!("preflight ok: NAD27->NAD83 via NADCON5 grid");
            self.gdal = Some(g);
        }
        Ok(self.gdal.as_ref().unwrap())
    }
    fn plan(&self) -> Result<Plan> {
        read_json(&self.layout.plan_json())
            .with_context(|| format!("reading {} (run `histopo plan` first)", self.layout.plan_json().display()))
    }
    fn overrides(&self) -> Result<Overrides> {
        Overrides::load_or_init(&self.layout.overrides())
    }
}

/// Per-stage outcome recorded in reports/run.json.
#[derive(Debug, Clone, Serialize)]
struct StageRun {
    stage: Stage,
    seconds: f64,
    ok: bool,
    /// Soft failures (quarantined sheets, failed downloads, QA failures).
    issues: usize,
    note: String,
}

#[derive(Debug, Serialize)]
struct RunReport {
    started: String,
    finished: String,
    config: String,
    resume: bool,
    stages: Vec<StageRun>,
    exit_code: u8,
    error: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let level = match cli.verbose {
        0 => "histopo=info,warn",
        1 => "info",
        _ => "debug",
    };
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| level.into()))
        .with_target(false)
        .init();
    match real_main(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("histopo: hard failure: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn real_main(cli: Cli) -> Result<u8> {
    let cfg = Config::load(&cli.config)?;
    let layout = Layout::new(cfg.work_dir(), &cfg.aoi.name);
    std::fs::create_dir_all(layout.reports_dir())?;
    let mut ctx = Ctx { cfg, layout, gdal: None };
    match cli.cmd {
        Cmd::Catalog { cmd: CatalogCmd::Sync { force } } => {
            let bbox = histopo_select::aoi::load_or_fetch(&ctx.cfg, &ctx.layout).ok().map(|a| a.bbox);
            let r = histopo_catalog::sync(&ctx.cfg, &ctx.layout, force, bbox)?;
            write_report(&ctx.layout, "catalog", &r)?;
            println!(
                "catalog: source={} rows={} skipped={} schema_ok={} ({:.1}s)",
                r.source, r.rows_inserted, r.rows_skipped, r.schema_ok, r.seconds
            );
            for w in &r.warnings {
                println!("  warning: {w}");
            }
            Ok(0)
        }
        Cmd::Plan => run_stages(&mut ctx, &[Stage::Plan], false, &cli.config),
        Cmd::Run { resume, stage } => {
            let stages: Vec<Stage> = match stage {
                Some(s) => vec![s],
                None => ALL_STAGES.to_vec(),
            };
            run_stages(&mut ctx, &stages, resume, &cli.config)
        }
        Cmd::Qa => run_stages(&mut ctx, &[Stage::Qa], false, &cli.config),
        Cmd::Publish { target: Target::Qgis } => run_stages(&mut ctx, &[Stage::Publish], false, &cli.config),
    }
}

fn run_stages(ctx: &mut Ctx, stages: &[Stage], resume: bool, config_path: &std::path::Path) -> Result<u8> {
    let started = chrono::Utc::now();
    let t0 = Instant::now();
    let mut runs = Vec::new();
    let mut error = None;
    // Preflight before anything that touches GDAL (everything except a pure plan).
    if stages.iter().any(|s| *s != Stage::Plan) {
        if let Err(e) = ctx.gdal() {
            error = Some(format!("{e:#}"));
        }
    }
    // Each stage re-evaluates its own quarantine entries (so fixes in overrides.toml take effect).
    let mut q = Quarantine::load(&ctx.layout);
    for s in stages {
        q.clear_stage(s.name());
    }
    q.save(&ctx.layout)?;
    if error.is_none() {
        let mut queue: Vec<Stage> = stages.to_vec();
        let mut resume = resume;
        let mut restored = false;
        let mut i = 0;
        while i < queue.len() {
            let stage = queue[i];
            // fetch + clip together: each sheet is clipped as soon as its download lands.
            if stage == Stage::Fetch && queue.get(i + 1) == Some(&Stage::Clip) {
                let ts = Instant::now();
                tracing::info!("== stage fetch+clip (pipelined) ==");
                match stage_fetch_clip(ctx, resume) {
                    Ok(((fi, fnote, fsecs), (ci, cnote))) => {
                        let secs = ts.elapsed().as_secs_f64();
                        println!("[{:>7}] ok   {:>7.1}s  {}", "fetch", fsecs, fnote);
                        println!("[{:>7}] ok   {:>7.1}s  {} (pipelined with fetch; fetch+clip wall)", "clip", secs, cnote);
                        runs.push(StageRun { stage: Stage::Fetch, seconds: fsecs, ok: true, issues: fi, note: fnote });
                        runs.push(StageRun { stage: Stage::Clip, seconds: secs, ok: true, issues: ci, note: format!("{cnote} (pipelined with fetch)") });
                    }
                    Err(e) => {
                        let secs = ts.elapsed().as_secs_f64();
                        println!("[fetch+clip] FAIL {secs:>7.1}s  {e:#}");
                        runs.push(StageRun { stage: Stage::Clip, seconds: secs, ok: false, issues: 0, note: format!("{e:#}") });
                        error = Some(format!("stage fetch+clip: {e:#}"));
                        break;
                    }
                }
                i += 2;
                continue;
            }
            let ts = Instant::now();
            tracing::info!("== stage {} ==", stage.name());
            match run_stage(ctx, stage, resume) {
                Ok((issues, mut note)) => {
                    if stage == Stage::Mosaic {
                        let rep: histopo_mosaic::MosaicReport = read_json(&ctx.layout.report("mosaic"))?;
                        if !rep.needs_restore.is_empty() {
                            if restored {
                                error = Some(format!("mosaic: sheets {:?} still pruned after a restore pass", rep.needs_restore));
                            } else {
                                // A changed layer needs sheets whose intermediates were pruned:
                                // drop their sidecars and run fetch -> mosaic once more.
                                restored = true;
                                resume = true;
                                let plan = ctx.plan()?;
                                for id in &rep.needs_restore {
                                    if let Some(band) = plan.sheet_band.get(id) {
                                        let _ = std::fs::remove_file(ctx.layout.clipped_meta(band, *id));
                                    }
                                }
                                note.push_str(&format!("; restoring {} pruned sheets", rep.needs_restore.len()));
                                queue.splice(i + 1..i + 1, [Stage::Fetch, Stage::Clip, Stage::Qa, Stage::Mosaic]);
                            }
                        } else if ctx.cfg.mosaic.prune_clipped {
                            let mut pr = histopo_mosaic::prune_clipped(&ctx.layout, &rep)?;
                            let bands: Vec<String> = ctx.cfg.bands.iter().map(|b| b.name.clone()).collect();
                            let orphans = histopo_mosaic::remove_orphans(&ctx.layout, &ctx.plan()?, &bands)?;
                            pr.bytes += orphans.bytes;
                            if orphans.sheets > 0 {
                                note.push_str(&format!("; removed {} orphaned intermediates", orphans.sheets));
                            }
                            write_report(&ctx.layout, "prune", &pr)?;
                            if pr.sheets > 0 {
                                note.push_str(&format!("; pruned {} intermediates", pr.sheets));
                            }
                            if pr.bytes > 0 {
                                note.push_str(&format!(" ({:.0} MB freed)", pr.bytes as f64 / 1e6));
                            }
                        }
                    }
                    let secs = ts.elapsed().as_secs_f64();
                    println!("[{:>7}] ok   {:>7.1}s  {}", stage.name(), secs, note);
                    runs.push(StageRun { stage, seconds: secs, ok: true, issues, note });
                    if error.is_some() {
                        break;
                    }
                }
                Err(e) => {
                    let secs = ts.elapsed().as_secs_f64();
                    println!("[{:>7}] FAIL {:>7.1}s  {e:#}", stage.name(), secs);
                    runs.push(StageRun { stage, seconds: secs, ok: false, issues: 0, note: format!("{e:#}") });
                    error = Some(format!("stage {}: {e:#}", stage.name()));
                    break;
                }
            }
            i += 1;
        }
    }
    let quarantine = Quarantine::load(&ctx.layout);
    let soft = runs.iter().map(|r| r.issues).sum::<usize>() + quarantine.entries.len();
    let code: u8 = if error.is_some() {
        2
    } else if soft > 0 {
        1
    } else {
        0
    };
    let report = RunReport {
        started: started.to_rfc3339(),
        finished: chrono::Utc::now().to_rfc3339(),
        config: config_path.display().to_string(),
        resume,
        stages: runs,
        exit_code: code,
        error: error.clone(),
    };
    write_report(&ctx.layout, "run", &report)?;
    let md = summary::render(&ctx.cfg, &ctx.layout, &report_json(&report), t0.elapsed().as_secs_f64());
    std::fs::write(ctx.layout.summary_md(), md)?;
    println!("summary: {}", ctx.layout.summary_md().display());
    match write_report_pdf(ctx, &report_json(&report)) {
        Ok(p) => println!("report:  {}", p.display()),
        Err(e) => tracing::warn!("PDF report not written: {e:#}"),
    }
    if let Some(e) = error {
        eprintln!("histopo: {e}");
    }
    Ok(code)
}

/// Statistics PDF for this invocation (years used vs. available, stage stats, map, sheet table).
fn write_report_pdf(ctx: &Ctx, run: &serde_json::Value) -> Result<PathBuf> {
    let plan = ctx.plan().ok();
    let mut available = Vec::new();
    if let Some(p) = plan.as_ref().filter(|p| !p.sheets.is_empty()) {
        let mut b = histopo_core::Bounds { west: f64::MAX, south: f64::MAX, east: f64::MIN, north: f64::MIN };
        for s in p.sheets.values() {
            b.west = b.west.min(s.bounds.west);
            b.south = b.south.min(s.bounds.south);
            b.east = b.east.max(s.bounds.east);
            b.north = b.north.max(s.bounds.north);
        }
        match histopo_catalog::Catalog::open(&ctx.layout.catalog_db()).and_then(|c| c.query_bbox(&b)) {
            Ok(v) => available = v.into_iter().filter(|s| ctx.cfg.band_for_sheet(s.scale, &s.grid_size).is_some()).collect(),
            Err(e) => tracing::warn!("catalog not readable for the report: {e:#}"),
        }
    }
    histopo_report::write_pdf(&histopo_report::Input { cfg: &ctx.cfg, layout: &ctx.layout, plan: plan.as_ref(), run, available: &available })
}

fn report_json<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

/// Returns (soft issue count, one-line note).
fn run_stage(ctx: &mut Ctx, stage: Stage, resume: bool) -> Result<(usize, String)> {
    match stage {
        Stage::Plan => stage_plan(ctx),
        Stage::Fetch => stage_fetch(ctx, resume),
        Stage::Clip => {
            let plan = ctx.plan()?;
            let ov = ctx.overrides()?;
            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
            let r = histopo_clip::run_clip(ctx.gdal()?, &cfg, &layout, &plan, &ov, resume)?;
            write_report(&layout, "clip", &r)?;
            Ok((r.errors + r.missing, clip_note(&r)))
        }
        Stage::Qa => {
            let plan = ctx.plan()?;
            let ov = ctx.overrides()?;
            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
            let r = histopo_qa::run_qa(ctx.gdal()?, &cfg, &layout, &plan, &ov)?;
            Ok((
                r.seams_failed,
                format!(
                    "sheets={} failed={} quarantined={} seams={} seam_failures={}",
                    r.sheets_checked, r.sheets_failed, r.sheets_quarantined, r.seams_checked, r.seams_failed
                ),
            ))
        }
        Stage::Mosaic => {
            let plan = ctx.plan()?;
            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
            let r = histopo_mosaic::run_mosaic(ctx.gdal()?, &cfg, &layout, &plan, resume)?;
            write_report(&layout, "mosaic", &r)?;
            let n_pub = r.layers.iter().filter(|l| l.status == "built" || l.status == "reused").count();
            Ok((0, format!("layers={} built={} reused={}", n_pub, r.built, r.reused)))
        }
        Stage::Publish => {
            let plan = ctx.plan()?;
            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
            let r = histopo_publish::run_publish(ctx.gdal()?, &cfg, &layout, &plan)?;
            write_report(&layout, "publish", &r)?;
            if r.layers.is_empty() {
                bail!("publish: no COGs found — run the mosaic stage first");
            }
            Ok((r.missing.len(), format!("{} layers, {} footprints -> {}", r.layers.len(), r.footprint_features, r.qgs)))
        }
    }
}

fn stage_plan(ctx: &mut Ctx) -> Result<(usize, String)> {
    let (cfg, layout) = (&ctx.cfg, &ctx.layout);
    let aoi = histopo_select::aoi::load_or_fetch(cfg, layout).context("loading AOI")?;
    if let Some(r) = histopo_catalog::ensure_fresh(cfg, layout, Some(aoi.bbox))? {
        write_report(layout, "catalog", &r)?;
        tracing::info!("catalog synced: {} rows from {}", r.rows_inserted, r.source);
    }
    let cat = histopo_catalog::Catalog::open(&layout.catalog_db())?;
    let candidates = cat.query_bbox(&aoi.bbox)?;
    let ov = Overrides::load_or_init(&layout.overrides())?;
    let (plan, cov) = histopo_select::build_plan(cfg, &aoi, &candidates, &ov)?;
    write_json(&layout.plan_json(), &plan)?;
    write_report(layout, "coverage", &cov)?;
    let published: Vec<String> = plan.layers.iter().filter(|l| l.publish).map(|l| format!("{}/{}", l.epoch, l.band)).collect();
    #[derive(Serialize)]
    struct PlanSummary<'a> {
        candidates: usize,
        sheets: usize,
        layers_total: usize,
        layers_published: &'a [String],
    }
    write_report(
        layout,
        "plan",
        &PlanSummary { candidates: candidates.len(), sheets: plan.sheets.len(), layers_total: plan.layers.len(), layers_published: &published },
    )?;
    Ok((
        0,
        format!(
            "{} candidates -> {} sheets, {}/{} layers published",
            candidates.len(),
            plan.sheets.len(),
            published.len(),
            plan.layers.len()
        ),
    ))
}

fn fetch_jobs(layout: &Layout, plan: &Plan, need: &[u64]) -> Vec<histopo_fetch::FetchJob> {
    need.iter()
        .filter_map(|id| plan.sheets.get(id))
        .map(|s| histopo_fetch::FetchJob { scan_id: s.scan_id, url: s.geotiff_url.clone(), dest: layout.download_path(s.scan_id) })
        .collect()
}

fn fetch_note(r: &histopo_fetch::FetchReport) -> String {
    format!("jobs={} ok={} skipped={} failed={} {:.1} MB", r.jobs, r.ok, r.skipped, r.failed, r.total_bytes as f64 / 1e6)
}

fn clip_note(r: &histopo_clip::ClipReport) -> String {
    let zooms: Vec<String> = r.band_res.iter().map(|(b, z)| format!("{b}=z{}", z.zoom)).collect();
    format!("done={} reused={} quarantined={} missing={} errors={} [{}]", r.done, r.reused, r.quarantined, r.missing, r.errors, zooms.join(" "))
}

/// Fetch on a background thread while clip consumes finished downloads. Fetch is throttled so at
/// most `fetch.max_pending` raw files wait for clip. Returns ((issues, note, fetch secs), (issues, note)).
#[allow(clippy::type_complexity)]
fn stage_fetch_clip(ctx: &mut Ctx, resume: bool) -> Result<((usize, String, f64), (usize, String))> {
    let plan = ctx.plan()?;
    let ov = ctx.overrides()?;
    let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
    let gdal = ctx.gdal()?;
    let need = histopo_clip::needs_source(&cfg, &layout, &plan, &ov, resume);
    let jobs = fetch_jobs(&layout, &plan, &need);
    std::fs::create_dir_all(layout.downloads_dir())?;

    let (tx, rx) = std::sync::mpsc::channel();
    let backlog = histopo_fetch::Backlog::new(cfg.fetch.max_pending.max(cfg.clip.jobs));
    let fetch_cfg = cfg.fetch.clone();
    let fb = backlog.clone();
    let fetcher = std::thread::spawn(move || {
        let t = Instant::now();
        let r = histopo_fetch::fetch_all_notify(jobs, &fetch_cfg, histopo_fetch::Notify { tx, backlog: Some(fb) });
        (r, t.elapsed().as_secs_f64())
    });
    let arrivals = histopo_clip::Arrivals { expected: need.iter().copied().collect(), rx, release: Box::new(move || backlog.release()) };
    let clip = histopo_clip::run_clip_streaming(gdal, &cfg, &layout, &plan, &ov, resume, Some(arrivals));
    let (fr, fsecs) = fetcher.join().map_err(|_| anyhow::anyhow!("fetch thread panicked"))?;
    write_report(&layout, "fetch", &fr)?;
    // Clip saved the quarantine; add download failures afterwards.
    let mut q = Quarantine::load(&layout);
    q.clear_stage("fetch");
    for o in fr.outcomes.iter().filter(|o| !o.ok) {
        q.add(o.scan_id, "fetch", "download", o.error.clone().unwrap_or_default());
    }
    q.save(&layout)?;
    let clip = clip?;
    write_report(&layout, "clip", &clip)?;
    Ok(((0, fetch_note(&fr), fsecs), (clip.errors + clip.missing, clip_note(&clip))))
}

fn stage_fetch(ctx: &mut Ctx, resume: bool) -> Result<(usize, String)> {
    let plan = ctx.plan()?;
    let ov = ctx.overrides()?;
    let (cfg, layout) = (&ctx.cfg, &ctx.layout);
    let mut q = Quarantine::load(layout);
    q.clear_stage("fetch");
    let need = histopo_clip::needs_source(cfg, layout, &plan, &ov, resume);
    let jobs = fetch_jobs(layout, &plan, &need);
    std::fs::create_dir_all(layout.downloads_dir())?;
    let r = histopo_fetch::fetch_all(jobs, &cfg.fetch);
    for o in r.outcomes.iter().filter(|o| !o.ok) {
        q.add(o.scan_id, "fetch", "download", o.error.clone().unwrap_or_default());
    }
    q.save(layout)?;
    write_report(layout, "fetch", &r)?;
    Ok((0, fetch_note(&r))) // failures are counted via quarantine
}

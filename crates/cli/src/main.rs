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
        for &stage in stages {
            let ts = Instant::now();
            tracing::info!("== stage {} ==", stage.name());
            match run_stage(ctx, stage, resume) {
                Ok((issues, note)) => {
                    let secs = ts.elapsed().as_secs_f64();
                    println!("[{:>7}] ok   {:>7.1}s  {}", stage.name(), secs, note);
                    runs.push(StageRun { stage, seconds: secs, ok: true, issues, note });
                }
                Err(e) => {
                    let secs = ts.elapsed().as_secs_f64();
                    println!("[{:>7}] FAIL {:>7.1}s  {e:#}", stage.name(), secs);
                    runs.push(StageRun { stage, seconds: secs, ok: false, issues: 0, note: format!("{e:#}") });
                    error = Some(format!("stage {}: {e:#}", stage.name()));
                    break;
                }
            }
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
    if let Some(e) = error {
        eprintln!("histopo: {e}");
    }
    Ok(code)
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
            let zooms: Vec<String> = r.band_res.iter().map(|(b, z)| format!("{b}=z{}", z.zoom)).collect();
            Ok((
                r.errors + r.missing,
                format!(
                    "done={} reused={} quarantined={} missing={} errors={} [{}]",
                    r.done, r.reused, r.quarantined, r.missing, r.errors, zooms.join(" ")
                ),
            ))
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

fn stage_fetch(ctx: &mut Ctx, resume: bool) -> Result<(usize, String)> {
    let plan = ctx.plan()?;
    let ov = ctx.overrides()?;
    let (cfg, layout) = (&ctx.cfg, &ctx.layout);
    let mut q = Quarantine::load(layout);
    q.clear_stage("fetch");
    let need = histopo_clip::needs_source(cfg, layout, &plan, &ov, resume);
    let jobs: Vec<histopo_fetch::FetchJob> = need
        .iter()
        .filter_map(|id| plan.sheets.get(id))
        .map(|s| histopo_fetch::FetchJob { scan_id: s.scan_id, url: s.geotiff_url.clone(), dest: layout.download_path(s.scan_id) })
        .collect();
    std::fs::create_dir_all(layout.downloads_dir())?;
    let r = histopo_fetch::fetch_all(jobs, &cfg.fetch);
    for o in r.outcomes.iter().filter(|o| !o.ok) {
        q.add(o.scan_id, "fetch", "download", o.error.clone().unwrap_or_default());
    }
    q.save(layout)?;
    write_report(layout, "fetch", &r)?;
    Ok((
        0, // failures are counted via quarantine
        format!(
            "jobs={} ok={} skipped={} failed={} {:.1} MB",
            r.jobs,
            r.ok,
            r.skipped,
            r.failed,
            r.total_bytes as f64 / 1e6
        ),
    ))
}

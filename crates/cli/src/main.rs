//! `histopo` — HTMC GeoTIFFs -> multi-scale, multi-epoch COG mosaics + QGIS project.
//!
//! Exit codes: 0 clean, 1 finished with quarantined sheets / QA failures, 2 hard failure.

mod clean;
mod summary;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use histopo_core::report::{read_json, write_json, write_report};
use histopo_core::{Config, Datum, Gdal, Layout, Overrides, Plan, Quarantine};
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
    Plan {
        /// Skip remote title OCR / woodland probes and plan PDF generation for fast local chunk planning.
        #[arg(long)]
        fast: bool,
    },
    /// Batch-plan many block configs in one process (single catalog query + shared caches + parallel selection).
    PlanBlocks {
        /// Block config files.
        #[arg(long, num_args = 0..)]
        blocks: Vec<std::path::PathBuf>,
        /// File containing one block config path per line.
        #[arg(long)]
        blocks_file: Option<std::path::PathBuf>,
        /// Skip remote title OCR / woodland probes (defer them to `histopo run`).
        #[arg(long)]
        fast: bool,
        /// Also generate per-block plan PDF reports (skipped by default).
        #[arg(long)]
        pdf: bool,
    },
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
    /// Combine block builds (one config each) into this config's area: one VRT per layer over
    /// the block COGs, cross-block seams repaired, merged shapefiles, one QGIS project.
    Combine {
        /// Block config files (each already run).
        #[arg(long, num_args = 1.., required = true)]
        blocks: Vec<std::path::PathBuf>,
    },
    /// Remove the tone step across block boundaries before `combine`: measures the sheets that touch across
    /// blocks, solves one smooth correction field per block (`mosaic.harmonize_blocks`) and re-composes the
    /// affected block COGs from their lossless clipped sheets. Cheap when nothing changed.
    HarmonizeBlocks {
        /// Block config files (each already run, clipped sheets kept).
        #[arg(long, num_args = 1.., required = true)]
        blocks: Vec<std::path::PathBuf>,
    },
    /// Stitch two or more separately built states or regions seamlessly across their shared borders.
    Merge {
        /// State or region config files (already built standalone or via scripts/blocks.py).
        #[arg(long, num_args = 2.., required = true)]
        states: Vec<std::path::PathBuf>,
    },
    /// Export a built COG / combined VRT layer into PMTiles v3, MBTiles, or a deployable web
    /// edition explorer + EPSG:4326 GeoJSON/FlatGeobuf index (`--format web`).
    Export {
        #[arg(long, value_enum, default_value = "pmtiles")]
        format: ExportFormat,
        /// Epoch name (defaults to the first configured epoch; ignored when `--all` or `--format web`).
        #[arg(long)]
        epoch: Option<String>,
        /// Band name (defaults to the first configured band, or 24k).
        #[arg(long)]
        band: Option<String>,
        /// Export all published `(epoch, band)` layers when writing PMTiles/MBTiles.
        #[arg(long)]
        all: bool,
        /// Output archive file (for pmtiles/mbtiles) or directory (for web; defaults to `<aoi>/web`).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Publish outputs.
    Publish {
        #[arg(long, value_enum, default_value = "qgis")]
        target: Target,
    },
    /// Reclaim wasted disk space and tidy legacy layouts in work_dir.
    Clean {
        /// Deduplicate legacy <aoi>/downloads/ into shared <work>/cache/downloads/.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        dedupe_downloads: bool,
        /// Also scan every AOI directory under work_dir for legacy downloads/.
        #[arg(long)]
        all_aois: bool,
        /// Delete clipped TIFF intermediates of already-built layers (preserves sidecar hashes).
        #[arg(long)]
        prune_clipped: bool,
        /// Remove large external `.vrt.ovr` (+ `.hash`) pyramids when a `.vrt` exists.
        #[arg(long)]
        drop_ovr: bool,
        /// Show what would be cleaned without deleting or moving files.
        #[arg(long)]
        dry_run: bool,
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

#[derive(Clone, Copy, ValueEnum)]
enum ExportFormat {
    Pmtiles,
    Mbtiles,
    #[value(alias = "web-index")]
    Web,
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
    /// Scans quarantined by `clip` in this invocation, excluded during fallback re-plan.
    clip_excluded: Vec<u64>,
    /// Non-mainstream datum classes (not NAD27/NAD83) of scans `clip` quarantined for their CRS
    /// in this invocation: the re-plan skips every candidate of these classes.
    clip_datum_excluded: Vec<Datum>,
}

impl Ctx {
    fn gdal(&mut self) -> Result<&Gdal> {
        if self.gdal.is_none() {
            let g = Gdal::detect_cached(&self.cfg.work_dir())?;
            let ds: Vec<String> = g.datum_report().iter().filter(|(_, ok)| *ok).map(|(d, _)| d.name()).collect();
            tracing::info!("preflight ok: NAD27->NAD83 via NADCON5 grid; regional datums with grid: [{}]", ds.join(", "));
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
    /// GDAL tool -> (calls, seconds summed over parallel calls) during this stage.
    gdal: std::collections::BTreeMap<String, (u64, f64)>,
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
    /// Detailed log of this run.
    log: Option<String>,
}

static LOG_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// This run's detailed log file (debug level, every GDAL command with timing).
fn log_path() -> Option<&'static PathBuf> {
    LOG_PATH.get()
}

enum LogMsg {
    Bytes(Vec<u8>),
    Flush(std::sync::mpsc::SyncSender<()>),
}

#[derive(Clone)]
struct AsyncLogSink {
    tx: std::sync::mpsc::Sender<LogMsg>,
}

struct AsyncLogBuf {
    tx: std::sync::mpsc::Sender<LogMsg>,
    buf: Vec<u8>,
}

impl std::io::Write for AsyncLogBuf {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let _ = self.tx.send(LogMsg::Bytes(std::mem::take(&mut self.buf)));
        }
        Ok(())
    }
}

impl Drop for AsyncLogBuf {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            let _ = self.tx.send(LogMsg::Bytes(std::mem::take(&mut self.buf)));
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for AsyncLogSink {
    type Writer = AsyncLogBuf;

    fn make_writer(&'a self) -> Self::Writer {
        AsyncLogBuf { tx: self.tx.clone(), buf: Vec::with_capacity(256) }
    }
}

fn spawn_async_log_writer(f: std::fs::File) -> AsyncLogSink {
    use std::io::Write;
    let (tx, rx) = std::sync::mpsc::channel::<LogMsg>();
    std::thread::spawn(move || {
        let mut w = std::io::BufWriter::with_capacity(64 * 1024, f);
        while let Ok(msg) = rx.recv() {
            match msg {
                LogMsg::Bytes(chunk) => {
                    let _ = w.write_all(&chunk);
                    while let Ok(LogMsg::Bytes(more)) = rx.try_recv() {
                        let _ = w.write_all(&more);
                    }
                    let _ = w.flush();
                }
                LogMsg::Flush(ack) => {
                    let _ = w.flush();
                    let _ = ack.send(());
                }
            }
        }
        let _ = w.flush();
    });
    AsyncLogSink { tx }
}

fn main() -> ExitCode {
    use tracing_subscriber::prelude::*;
    let cli = Cli::parse();
    let level = match cli.verbose {
        0 => "histopo=info,warn",
        1 => "info",
        _ => "debug",
    };
    let console = tracing_subscriber::fmt::layer()
        .with_target(false)
        .with_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| level.into()));
    // Detailed per-run log under <aoi>/reports/logs/ (buffered off-thread writer).
    let mut log_tx = None;
    let file = Config::load(&cli.config).ok().and_then(|cfg| {
        let dir = Layout::from_config(&cfg).reports_dir().join("logs");
        std::fs::create_dir_all(&dir).ok()?;
        let cmd = std::env::args().nth(1).unwrap_or_default();
        let p = dir.join(format!("{}_{}.log", chrono::Utc::now().format("%Y%m%dT%H%M%SZ"), cmd.trim_start_matches('-')));
        let f = std::fs::File::create(&p).ok()?;
        let _ = LOG_PATH.set(p);
        let sink = spawn_async_log_writer(f);
        log_tx = Some(sink.tx.clone());
        Some(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_thread_names(true)
                .with_writer(sink)
                .with_filter(tracing_subscriber::EnvFilter::new("warn,histopo=debug,histopo_core=debug,histopo_select=debug,histopo_fetch=debug,histopo_clip=debug,histopo_qa=debug,histopo_mosaic=debug,histopo_publish=debug,histopo_report=debug,histopo_catalog=debug")),
        )
    });
    tracing_subscriber::registry().with(console).with(file).init();
    let code = match real_main(cli) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("histopo: hard failure: {e:#}");
            ExitCode::from(2)
        }
    };
    if let Some(tx) = log_tx {
        let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(1);
        if tx.send(LogMsg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }
    code
}

fn real_main(cli: Cli) -> Result<u8> {
    if let Cmd::PlanBlocks { blocks, blocks_file, fast, pdf } = cli.cmd {
        return plan_blocks(&blocks, blocks_file.as_deref(), fast, pdf);
    }
    let cfg = Config::load(&cli.config)?;
    let layout = Layout::from_config(&cfg);
    std::fs::create_dir_all(layout.reports_dir())?;
    let mut ctx = Ctx { cfg, layout, gdal: None, clip_excluded: Vec::new(), clip_datum_excluded: Vec::new() };
    match cli.cmd {
        Cmd::Catalog { cmd: CatalogCmd::Sync { force } } => {
            let bbox = histopo_select::aoi::load_or_fetch(&ctx.cfg, &ctx.layout).ok().map(|a| a.bbox);
            let r = histopo_catalog::sync(&ctx.cfg, &ctx.layout, force, bbox)?;
            write_report(&ctx.layout, "catalog", &r)?;
            match histopo_report::tools::write_catalog_pdf(&ctx.layout, &report_json(&r)) {
                Ok(ps) => {
                    if let Some(p) = ps.first() {
                        println!("report:  {}", p.display());
                    }
                }
                Err(e) => tracing::warn!("catalog PDF report not written: {e:#}"),
            }
            println!(
                "catalog: source={} rows={} skipped={} schema_ok={} ({:.1}s)",
                r.source, r.rows_inserted, r.rows_skipped, r.schema_ok, r.seconds
            );
            for w in &r.warnings {
                println!("  warning: {w}");
            }
            Ok(0)
        }
        Cmd::Plan { fast } => {
            if fast {
                let (_, note) = stage_plan_with(&mut ctx, true, false)?;
                println!("[   plan] ok           {note}");
                Ok(0)
            } else {
                run_stages(&mut ctx, &[Stage::Plan], false, &cli.config)
            }
        }
        Cmd::PlanBlocks { .. } => unreachable!(),
        Cmd::Run { resume, stage } => {
            let stages: Vec<Stage> = match stage {
                Some(s) => vec![s],
                None => ALL_STAGES.to_vec(),
            };
            run_stages(&mut ctx, &stages, resume, &cli.config)
        }
        Cmd::Qa => run_stages(&mut ctx, &[Stage::Qa], false, &cli.config),
        Cmd::Publish { target: Target::Qgis } => run_stages(&mut ctx, &[Stage::Publish], false, &cli.config),
        Cmd::Combine { blocks } => combine(&mut ctx, &blocks),
        Cmd::HarmonizeBlocks { blocks } => harmonize_blocks(&mut ctx, &blocks),
        Cmd::Merge { states } => {
            let mut expanded = Vec::new();
            for st in &states {
                let st_cfg = Config::load(st)?;
                let st_layout = Layout::from_config(&st_cfg);
                let blk_cfgs_dir = st_layout.work.join("blocks").join(&st_cfg.aoi.name).join("configs");
                let mut found_blocks: Vec<PathBuf> = if blk_cfgs_dir.is_dir() {
                    std::fs::read_dir(&blk_cfgs_dir)?
                        .filter_map(|e| e.ok().map(|x| x.path()))
                        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
                        .collect()
                } else {
                    Vec::new()
                };
                found_blocks.sort();
                if found_blocks.is_empty() {
                    expanded.push(st.clone());
                } else {
                    expanded.extend(found_blocks);
                }
            }
            combine(&mut ctx, &expanded)
        }
        Cmd::Export { format, epoch, band, all, out } => {
            let gdal = ctx.gdal()?.clone();
            if matches!(format, ExportFormat::Web) {
                let out_dir = out.unwrap_or_else(|| ctx.layout.aoi_dir().join("web"));
                let rep = histopo_publish::web::export_web_from_layout(&gdal, &ctx.cfg, &ctx.layout, &out_dir)?;
                write_report(&ctx.layout, "export_web", &rep)?;
                println!(
                    "[export] web viewer ({} layers, {} outlines) -> {}",
                    rep.layers.len(),
                    rep.features,
                    rep.index_html
                );
                println!("  geojson:    {}", rep.geojson);
                println!("  flatgeobuf: {}", rep.flatgeobuf);
                println!("  manifest:   {}", rep.manifest);
                return Ok(0);
            }
            let (fmt, ext) = match format {
                ExportFormat::Pmtiles => (histopo_mosaic::pmtiles::TileFormat::Pmtiles, "pmtiles"),
                ExportFormat::Mbtiles => (histopo_mosaic::pmtiles::TileFormat::Mbtiles, "mbtiles"),
                ExportFormat::Web => unreachable!(),
            };
            let targets: Vec<(String, String)> = if all {
                let mut pairs: Vec<(String, String)> = if let Ok(plan) = ctx.plan() {
                    plan.layers.iter().filter(|l| l.publish).map(|l| (l.epoch.clone(), l.band.clone())).collect()
                } else {
                    Vec::new()
                };
                if pairs.is_empty() {
                    for e in &ctx.cfg.epochs {
                        for b in &ctx.cfg.bands {
                            pairs.push((e.name.clone(), b.name.clone()));
                        }
                    }
                }
                pairs
            } else {
                let ep = epoch.or_else(|| ctx.cfg.epochs.first().map(|e| e.name.clone())).unwrap_or_else(|| "latest".into());
                let bd = band.or_else(|| ctx.cfg.bands.last().map(|b| b.name.clone())).unwrap_or_else(|| "24k".into());
                vec![(ep, bd)]
            };
            let jobs: Vec<(String, String, PathBuf, PathBuf)> = targets
                .into_iter()
                .filter_map(|(ep, bd)| {
                    let cog = ctx.layout.cog_path(&ep, &bd);
                    let vrt = ctx.layout.aoi_dir().join(format!("histopo_{ep}_{bd}_{}.vrt", ctx.layout.aoi_name));
                    let src = if cog.exists() { cog } else { vrt };
                    if all && !src.exists() {
                        return None;
                    }
                    let dst = if !all {
                        out.clone().unwrap_or_else(|| ctx.layout.aoi_dir().join(format!("histopo_{ep}_{bd}_{}.{ext}", ctx.layout.aoi_name)))
                    } else {
                        ctx.layout.aoi_dir().join(format!("histopo_{ep}_{bd}_{}.{ext}", ctx.layout.aoi_name))
                    };
                    Some((ep, bd, src, dst))
                })
                .collect();
            use rayon::prelude::*;
            let summaries: Vec<(String, String, histopo_mosaic::pmtiles::ExportSummary)> = if jobs.len() <= 1 {
                jobs.into_iter()
                    .map(|(ep, bd, src, dst)| {
                        let sum = histopo_mosaic::pmtiles::export_raster(&gdal, &src, &dst, fmt, &format!("{}_{ep}_{bd}", ctx.layout.aoi_name), ctx.cfg.mosaic.jpeg_quality)?;
                        Ok((ep, bd, sum))
                    })
                    .collect::<Result<_>>()?
            } else {
                jobs.into_par_iter()
                    .map(|(ep, bd, src, dst)| {
                        let sum = histopo_mosaic::pmtiles::export_raster(&gdal, &src, &dst, fmt, &format!("{}_{ep}_{bd}", ctx.layout.aoi_name), ctx.cfg.mosaic.jpeg_quality)?;
                        Ok((ep, bd, sum))
                    })
                    .collect::<Result<_>>()?
            };
            for (ep, bd, sum) in summaries {
                write_report(&ctx.layout, &format!("export_{ep}_{bd}"), &sum)?;
                println!("[export] {} ({} tiles, {} unique blobs, zooms {}..{}, {:.1} MB) -> {}", sum.source, sum.tiles, sum.unique_blobs, sum.min_zoom, sum.max_zoom, sum.bytes as f64 / 1e6, sum.output);
            }
            Ok(0)
        }
        Cmd::Clean { dedupe_downloads, all_aois, prune_clipped, drop_ovr, dry_run } => {
            let rep = clean::run(&ctx.cfg, &ctx.layout, dedupe_downloads, all_aois, prune_clipped, drop_ovr, dry_run)?;
            println!(
                "[clean{}] downloads_moved={} duplicates_removed={} clipped_pruned={} ovr_removed={} tmp_removed={} reclaimed={:.1} MB",
                if rep.dry_run { " (dry-run)" } else { "" },
                rep.downloads_moved, rep.duplicates_removed, rep.clipped_removed, rep.ovr_removed, rep.tmp_removed,
                rep.reclaimed_bytes as f64 / 1e6,
            );
            match histopo_report::tools::write_clean_pdf(&ctx.layout, &report_json(&rep)) {
                Ok(p) => println!("report:  {}", p.display()),
                Err(e) => tracing::warn!("clean PDF report not written: {e:#}"),
            }
            Ok(0)
        }
    }
}

fn harmonize_blocks(ctx: &mut Ctx, block_cfgs: &[std::path::PathBuf]) -> Result<u8> {
    use histopo_mosaic::blockharm;
    let t0 = Instant::now();
    if !blockharm::blocks_enabled(&ctx.cfg) {
        println!("[harmonize-blocks] off (mosaic.harmonize / harmonize_blocks disabled or writer != rust)");
        return Ok(0);
    }
    let mut blocks: Vec<(Config, Layout, Plan)> = Vec::new();
    for c in block_cfgs {
        let cfg = Config::load(c)?;
        let layout = Layout::from_config(&cfg);
        match histopo_core::report::read_json::<Plan>(&layout.plan_json()) {
            Ok(plan) => blocks.push((cfg, layout, plan)),
            Err(e) => tracing::warn!(config = %c.display(), "block skipped (no plan): {e:#}"),
        }
    }
    if blocks.len() < 2 {
        println!("[harmonize-blocks] fewer than 2 blocks: nothing to do");
        return Ok(0);
    }
    let mut keys: Vec<(String, String)> = blocks.iter().flat_map(|(_, _, p)| p.layers.iter().filter(|l| l.publish).map(|l| (l.epoch.clone(), l.band.clone()))).collect();
    keys.sort();
    keys.dedup();
    let mut touched = vec![false; blocks.len()];
    let mut rebuilt = 0usize;
    for (epoch, band) in &keys {
        let specs: Vec<blockharm::BlockSpec> = blocks.iter().filter_map(|(_, l, p)| blockharm::block_spec(l, p, epoch, band)).collect();
        let r = blockharm::harmonize_blocks_layer(&ctx.cfg, &ctx.layout, epoch, band, &specs)?;
        println!(
            "[harmonize-blocks] {epoch}/{band}: {} ({} blocks, {} boundaries, {} samples; dE76 mean {:.2} -> {:.2}, p95 {:.2} -> {:.2}; measure {:.1}s)",
            r.status, r.blocks.len(), r.boundaries, r.samples, r.before.de_mean, r.predicted_after.de_mean, r.before.de_p95, r.predicted_after.de_p95, r.measure_s
        );
        for o in r.blocks.iter().filter(|o| o.status == "free") {
            if let Some(i) = blocks.iter().position(|(_, l, _)| l.aoi_name == o.name) {
                touched[i] = true;
            }
        }
    }
    // Re-compose the blocks whose layer hash now differs (a valid block field appeared, changed or went away);
    // up-to-date blocks are only hash-checked. Clipped sheets are the source, never the JPEG COG.
    let gdal = ctx.gdal()?.clone();
    for (i, (cfg, layout, plan)) in blocks.iter().enumerate() {
        if !touched[i] {
            continue;
        }
        let r = histopo_mosaic::run_mosaic(&gdal, cfg, layout, plan, true)?;
        write_report(layout, "mosaic", &r)?;
        for l in &r.needs_restore {
            tracing::warn!(block = %layout.aoi_name, sheet = l, "block needs pruned sheets restored before its colour field can apply");
        }
        rebuilt += r.built;
        println!("[harmonize-blocks] block {}: {} layer(s) rebuilt, {} reused ({:.1}s)", layout.aoi_name, r.built, r.reused, r.seconds);
    }
    println!("[harmonize-blocks] done: {} layer(s) re-composed ({:.1}s)", rebuilt, t0.elapsed().as_secs_f64());
    Ok(0)
}

fn combine(ctx: &mut Ctx, block_cfgs: &[std::path::PathBuf]) -> Result<u8> {
    let t0 = Instant::now();
    let mut blocks: Vec<(Layout, Plan)> = Vec::new();
    for c in block_cfgs {
        let cfg = Config::load(c)?;
        let layout = Layout::from_config(&cfg);
        match histopo_core::report::read_json::<Plan>(&layout.plan_json()) {
            Ok(plan) => blocks.push((layout, plan)),
            Err(e) => tracing::warn!(config = %c.display(), "block skipped (no plan): {e:#}"),
        }
    }
    anyhow::ensure!(!blocks.is_empty(), "no block plans found");
    let fix_px = ctx.cfg.mosaic.seam_fix_px;
    let gdal = ctx.gdal()?.clone();
    let mut keys: Vec<(String, String)> = blocks.iter().flat_map(|(_, p)| p.layers.iter().filter(|l| l.publish).map(|l| (l.epoch.clone(), l.band.clone()))).collect();
    keys.sort();
    keys.dedup();
    use rayon::prelude::*;
    let built: Vec<(String, String, histopo_mosaic::combine::CombinedLayer)> = if keys.len() <= 1 {
        keys.iter()
            .map(|(epoch, band)| {
                let r = histopo_mosaic::combine::combine_layer_with(&gdal, fix_px, ctx.cfg.mosaic.jpeg_quality, ctx.cfg.mosaic.combine_external_overviews, &ctx.layout, epoch, band, &blocks)?;
                Ok((epoch.clone(), band.clone(), r))
            })
            .collect::<Result<_>>()?
    } else {
        keys.par_iter()
            .map(|(epoch, band)| {
                let r = histopo_mosaic::combine::combine_layer_with(&gdal, fix_px, ctx.cfg.mosaic.jpeg_quality, ctx.cfg.mosaic.combine_external_overviews, &ctx.layout, epoch, band, &blocks)?;
                Ok((epoch.clone(), band.clone(), r))
            })
            .collect::<Result<_>>()?
    };
    let mut layers = Vec::with_capacity(built.len());
    let mut done = Vec::with_capacity(built.len());
    for (epoch, band, r) in built {
        println!("[combine] {epoch}/{band}: {} blocks, {} sheets, {} cross-block seams repaired, {:.1} GB of COGs -> {}", r.blocks, r.sheets, r.cross_seams, r.bytes as f64 / 1e9, r.vrt);
        layers.push(histopo_publish::PublishedLayer { epoch: epoch.clone(), band: band.clone(), path: r.vrt.clone(), visible_below: ctx.cfg.band(&band).and_then(|b| b.visible_below) });
        done.push(r);
    }
    let block_layouts: Vec<Layout> = blocks.iter().map(|(l, _)| l.clone()).collect();
    let pr = histopo_publish::publish_combined(&gdal, &ctx.cfg, &ctx.layout, &layers, &block_layouts)?;
    let comb_rep = serde_json::json!({"blocks": blocks.len(), "layers": done, "qgs": pr.qgs, "seconds": t0.elapsed().as_secs_f64()});
    write_report(&ctx.layout, "combine", &comb_rep)?;
    if let Err(e) = histopo_report::tools::write_combine_pdf(&ctx.cfg, &ctx.layout, &comb_rep) {
        tracing::warn!("combine PDF report not written: {e:#}");
    }
    println!("[combine] footprints from {} blocks, QGIS project {} ({:.1}s)", pr.footprint_features, pr.qgs, t0.elapsed().as_secs_f64());
    Ok(0)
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
        let mut replanned = false;
        let mut clip_replanned = false;
        let mut i = 0;
        while i < queue.len() {
            let stage = queue[i];
            // Pruned sheets a stale layer will need: drop their sidecars now so this pass
            // fetches them (instead of a second restore pass after mosaic).
            if stage == Stage::Fetch && queue.contains(&Stage::Mosaic) && !restored {
                if let Ok(plan) = ctx.plan() {
                    let need = histopo_mosaic::pruned_needed(&ctx.cfg, &ctx.layout, &plan);
                    if !need.is_empty() {
                        tracing::info!(sheets = need.len(), "layer will rebuild: restoring pruned sheets in this pass");
                        for id in &need {
                            if let Some(band) = plan.sheet_band.get(id) {
                                let _ = std::fs::remove_file(ctx.layout.clipped_meta(band, *id));
                            }
                        }
                        resume = true;
                    }
                }
            }
            // `run --resume`: keep plan.json when nothing it depends on changed (plan-blocks just wrote it).
            if stage == Stage::Plan && resume && plan_is_current(ctx) {
                println!("[{:>7}] ok   {:>7.1}s  skipped: plan.json is current (input hash matches)", "plan", 0.0);
                runs.push(StageRun { stage, seconds: 0.0, ok: true, issues: 0, note: "skipped: plan.json current (input hash matches)".into(), gdal: Default::default() });
                i += 1;
                continue;
            }
            // fetch + clip together: each sheet is clipped as soon as its download lands.
            if stage == Stage::Fetch && queue.get(i + 1) == Some(&Stage::Clip) {
                let ts = Instant::now();
            let g0 = histopo_core::gdal::tool_stats();
                tracing::info!("== stage fetch+clip (pipelined) ==");
                match stage_fetch_clip(ctx, resume) {
                    Ok(((fi, fnote, fsecs), (ci, mut cnote))) => {
                        let secs = ts.elapsed().as_secs_f64();
                        // If fetch or clip quarantined any scan (e.g. 404/network error or CRS mismatch)
                        // during a full pipeline run, exclude those scan IDs for this run and re-plan
                        // once to fall back to an earlier edition or coarser 62.5k sheet instead of
                        // leaving a hole in the mosaic.
                        if !clip_replanned && queue.contains(&Stage::Mosaic) {
                            let q_now = Quarantine::load(&ctx.layout);
                            let bad: Vec<u64> = q_now
                                .entries
                                .iter()
                                .filter(|e| (e.stage == "clip" || e.stage == "fetch") && !ctx.clip_excluded.contains(&e.scan_id))
                                .map(|e| e.scan_id)
                                .collect();
                            if !bad.is_empty() {
                                // CRS quarantines of a non-mainstream datum: skip that whole class
                                // (the fallback edition would be on the same unusable datum).
                                if let Ok(plan_now) = ctx.plan() {
                                    for e in q_now.entries.iter().filter(|e| e.stage == "clip" && e.check == "crs" && bad.contains(&e.scan_id)) {
                                        if let Some(sh) = plan_now.sheets.get(&e.scan_id) {
                                            let d = sh.catalog_datum();
                                            if !matches!(d, Datum::Nad27 | Datum::Nad83) && !ctx.clip_datum_excluded.contains(&d) {
                                                tracing::info!(datum = %d.name(), "re-plan excludes the whole datum class");
                                                ctx.clip_datum_excluded.push(d);
                                            }
                                        }
                                    }
                                }
                                clip_replanned = true;
                                resume = true;
                                ctx.clip_excluded.extend(&bad);
                                cnote.push_str(&format!("; re-planning to replace {} quarantined scan(s)", bad.len()));
                                queue.splice(i + 2..i + 2, [Stage::Plan, Stage::Fetch, Stage::Clip]);
                            }
                        }
                        println!("[{:>7}] ok   {:>7.1}s  {}", "fetch", fsecs, fnote);
                        println!("[{:>7}] ok   {:>7.1}s  {} (pipelined with fetch; fetch+clip wall)", "clip", secs, cnote);
                        runs.push(StageRun { stage: Stage::Fetch, seconds: fsecs, ok: true, issues: fi, note: fnote, gdal: Default::default() });
                        runs.push(StageRun { stage: Stage::Clip, seconds: secs, ok: true, issues: ci, note: format!("{cnote} (pipelined with fetch)"), gdal: histopo_core::gdal::tool_stats_delta(&g0, &histopo_core::gdal::tool_stats()) });
                    }
                    Err(e) => {
                        let secs = ts.elapsed().as_secs_f64();
                        println!("[fetch+clip] FAIL {secs:>7.1}s  {e:#}");
                        runs.push(StageRun { stage: Stage::Clip, seconds: secs, ok: false, issues: 0, note: format!("{e:#}"), gdal: histopo_core::gdal::tool_stats_delta(&g0, &histopo_core::gdal::tool_stats()) });
                        error = Some(format!("stage fetch+clip: {e:#}"));
                        break;
                    }
                }
                i += 2;
                continue;
            }
            let ts = Instant::now();
            let g0 = histopo_core::gdal::tool_stats();
            tracing::info!("== stage {} ==", stage.name());
            match run_stage(ctx, stage, resume) {
                Ok((mut issues, mut note)) => {
                    if stage == Stage::Qa && ctx.cfg.qa.duplicate_check {
                        match duplicate_check(ctx) {
                            Ok(d) => {
                                note.push_str(&format!("; duplicates: {} fingerprinted, {} pairs, {} excluded, {} for review", d.fingerprinted, d.pairs.len(), d.excluded.len(), d.review));
                                issues += d.review;
                                if d.replan && !replanned {
                                    replanned = true;
                                    resume = true;
                                    note.push_str("; re-planning without the excluded scans");
                                    queue.splice(i + 1..i + 1, [Stage::Plan, Stage::Fetch, Stage::Clip, Stage::Qa]);
                                }
                            }
                            Err(e) => tracing::warn!("duplicate check failed: {e:#}"),
                        }
                    }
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
                        } else {
                            // Frame / all-quads / seam shapefiles on every mosaic build.
                            let plan = ctx.plan()?;
                            let available = available_sheets(ctx, Some(&plan));
                            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
                            match histopo_publish::shapes::write_shapes(ctx.gdal()?, &cfg, &layout, &plan, &available) {
                                Ok(r) => {
                                    note.push_str(&format!("; shapefiles: {} frames, {} quads, {} seams", r.frames_features, r.quads_all_features, r.seams_features));
                                    write_report(&layout, "shapes", &r)?;
                                }
                                Err(e) => tracing::warn!("shapefiles not written: {e:#}"),
                            }
                        }
                        if rep.needs_restore.is_empty() && ctx.cfg.mosaic.prune_clipped {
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
                    runs.push(StageRun { stage, seconds: secs, ok: true, issues, note, gdal: histopo_core::gdal::tool_stats_delta(&g0, &histopo_core::gdal::tool_stats()) });
                    if error.is_some() {
                        break;
                    }
                }
                Err(e) => {
                    let secs = ts.elapsed().as_secs_f64();
                    println!("[{:>7}] FAIL {:>7.1}s  {e:#}", stage.name(), secs);
                    runs.push(StageRun { stage, seconds: secs, ok: false, issues: 0, note: format!("{e:#}"), gdal: histopo_core::gdal::tool_stats_delta(&g0, &histopo_core::gdal::tool_stats()) });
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
        log: log_path().map(|p| p.display().to_string()),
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
/// Catalog sheets in the configured bands within the plan's bbox (for statistics).
fn available_sheets(ctx: &Ctx, plan: Option<&Plan>) -> Vec<histopo_core::Sheet> {
    let Some(p) = plan.filter(|p| !p.sheets.is_empty()) else { return Vec::new() };
    let mut b = histopo_core::Bounds { west: f64::MAX, south: f64::MAX, east: f64::MIN, north: f64::MIN };
    for s in p.sheets.values() {
        b.west = b.west.min(s.bounds.west);
        b.south = b.south.min(s.bounds.south);
        b.east = b.east.max(s.bounds.east);
        b.north = b.north.max(s.bounds.north);
    }
    match histopo_catalog::Catalog::open(&ctx.layout.catalog_db()).and_then(|c| c.query_bbox(&b)) {
        Ok(v) => v.into_iter().filter(|s| ctx.cfg.band_for_sheet(s.scale, &s.grid_size).is_some()).collect(),
        Err(e) => {
            tracing::warn!("catalog not readable: {e:#}");
            Vec::new()
        }
    }
}

fn write_report_pdf(ctx: &Ctx, run: &serde_json::Value) -> Result<PathBuf> {
    let plan = ctx.plan().ok();
    let available = available_sheets(ctx, plan.as_ref());
    histopo_report::write_pdf(&histopo_report::Input { cfg: &ctx.cfg, layout: &ctx.layout, plan: plan.as_ref(), run, available: &available })
}

fn report_json<T: Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

/// Returns (soft issue count, one-line note).
fn run_stage(ctx: &mut Ctx, stage: Stage, resume: bool) -> Result<(usize, String)> {
    match stage {
        Stage::Plan => stage_plan_with(ctx, false, true),
        Stage::Fetch => stage_fetch(ctx, resume),
        Stage::Clip => {
            let plan = ctx.plan()?;
            let ov = ctx.overrides()?;
            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
            let r = histopo_clip::run_clip(ctx.gdal()?, &cfg, &layout, &plan, &ov, resume)?;
            write_report(&layout, "clip", &r)?;
            if let Err(e) = histopo_report::tools::write_clip_pdf(&layout, &report_json(&r)) {
                tracing::warn!("clip PDF report not written: {e:#}");
            }
            Ok((r.errors + r.missing, clip_note(&r)))
        }
        Stage::Qa => {
            let plan = ctx.plan()?;
            let ov = ctx.overrides()?;
            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
            let r = histopo_qa::run_qa(ctx.gdal()?, &cfg, &layout, &plan, &ov)?;
            let q = Quarantine::load(&layout);
            if let Err(e) = histopo_report::tools::write_qa_pdf(&layout, &report_json(&r), &q) {
                tracing::warn!("qa PDF report not written: {e:#}");
            }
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
            if let Err(e) = histopo_report::tools::write_mosaic_pdf(&cfg, &layout, &report_json(&r)) {
                tracing::warn!("mosaic PDF report not written: {e:#}");
            }
            let n_pub = r.layers.iter().filter(|l| l.status == "built" || l.status == "reused").count();
            if n_pub == 0 && r.layers.iter().all(|l| l.status == "empty" || l.status == "skipped_policy") {
                // Every sheet was quarantined (unsupported datum, CRS, QA ...): nothing to mosaic.
                return Ok((1, "no sheets built: every planned sheet was quarantined or unavailable (see quarantine.json)".into()));
            }
            Ok((0, format!("layers={} built={} reused={}", n_pub, r.built, r.reused)))
        }
        Stage::Publish => {
            let plan = ctx.plan()?;
            let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
            let r = histopo_publish::run_publish(ctx.gdal()?, &cfg, &layout, &plan)?;
            write_report(&layout, "publish", &r)?;
            if let Err(e) = histopo_report::tools::write_publish_pdf(&cfg, &layout, &report_json(&r)) {
                tracing::warn!("publish PDF report not written: {e:#}");
            }
            if r.layers.is_empty() {
                let mosaic: Option<histopo_mosaic::MosaicReport> = read_json(&layout.report("mosaic")).ok();
                let none_built = mosaic.is_some_and(|m| m.layers.iter().all(|l| l.status == "empty" || l.status == "skipped_policy"));
                if !none_built {
                    bail!("publish: no COGs found — run the mosaic stage first");
                }
                // Nothing was built (all sheets quarantined): footprints (empty, with schema) and
                // the QGIS project are written; soft failure only.
                return Ok((1, format!("no sheets built: 0 layers, {} footprints -> {}", r.footprint_features, r.qgs)));
            }
            Ok((r.missing.len(), format!("{} layers, {} footprints -> {}", r.layers.len(), r.footprint_features, r.qgs)))
        }
    }
}

fn has_backup_candidate(
    id: u64,
    plan: &Plan,
    cfg: &Config,
    ov: &Overrides,
    candidates: &[histopo_core::Sheet],
) -> bool {
    plan.sheets.get(&id).is_some_and(|sh| {
        let (cx, cy) = sh.bounds.center();
        let bname = plan.sheet_band.get(&id).map(String::as_str).unwrap_or("");
        candidates.iter().any(|c| {
            c.scan_id != id
                && !ov.is_blacklisted(c.scan_id)
                && ov.datum_excluded(c.scan_id, &c.datum).is_none()
                && c.bounds.contains_point(cx, cy)
                && (c.geotiff_url.starts_with("http://") || c.geotiff_url.starts_with("https://"))
                && cfg.band(bname).is_some_and(|bc| {
                    !c.has_variation(&bc.exclude_variations)
                        && (bc.scales.contains(&c.scale) || bc.effective_fallback_scales().contains(&c.scale))
                })
        })
    })
}

/// Dedicated pool for network-bound probes (woodland twins, title OCR): bounded, independent of
/// the CPU count (`HISTOPO_REMOTE_THREADS`, default 16).
fn remote_pool() -> Result<rayon::ThreadPool> {
    let n = std::env::var("HISTOPO_REMOTE_THREADS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|&n| n > 0).unwrap_or(16);
    rayon::ThreadPoolBuilder::new().num_threads(n).thread_name(|i| format!("remote-{i}")).build().context("building remote I/O pool")
}

/// Datums `select` must not pick on this machine: the regional ones without a verified grid.
/// Without a usable GDAL install (plan only) every regional datum is conservatively excluded.
fn unsupported_datums(ctx: &mut Ctx) -> Vec<Datum> {
    match ctx.gdal() {
        Ok(g) => g.unsupported_datums(),
        Err(e) => {
            tracing::warn!("GDAL preflight unavailable for the datum filter, regional datums excluded: {e:#}");
            Datum::REGIONAL.to_vec()
        }
    }
}

/// A GeoPDF-only scan whose rendered raster is not cached yet: remote probes (title OCR, header
/// reads) cannot read it, so they wait until `fetch` has made it (the post-QA content check covers it).
fn geopdf_unfetched(layout: &Layout, s: &histopo_core::Sheet) -> bool {
    s.is_geopdf() && layout.verified_download_path(s.scan_id).is_none()
}

/// A source for a probe: the verified local download when cached, else the URL.
fn probe_source(layout: &Layout, s: &histopo_core::Sheet) -> String {
    match layout.verified_download_path(s.scan_id) {
        Some(p) => p.display().to_string(),
        None => s.geotiff_url.clone(),
    }
}

const PLAN_HASH_VERSION: u32 = 1;


#[derive(Debug, Serialize, serde::Deserialize)]
struct PlanInput {
    hash: String,
}

/// Hash of everything `plan` (full mode) derives plan.json from: config bands/epochs/policy/AOI,
/// AOI geometry, overrides.toml, catalog db identity, content-check exclusions, the datum filter,
/// and the woodland / title measurements of the picked sheets. `histopo plan` and `plan-blocks`
/// (full) store it next to plan.json; `run --resume` re-plans only when it changes.
fn plan_input_hash(cfg: &Config, layout: &Layout, plan: &Plan, clip_excluded: &[u64], unsupported: &[Datum]) -> String {
    let file_sig = |p: &std::path::Path| -> (u64, u128) {
        std::fs::metadata(p)
            .ok()
            .map(|m| (m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0)))
            .unwrap_or((0, 0))
    };
    let store = histopo_core::content::ContentStore::load_titles(layout);
    let woodland: std::collections::HashMap<u64, f64> = read_json(&layout.catalog_dir().join("woodland.json")).unwrap_or_default();
    let ids: Vec<u64> = plan.sheets.keys().copied().collect();
    let picks: Vec<(u64, Option<String>, bool)> = ids
        .iter()
        .map(|id| (*id, woodland.get(id).map(|v| format!("{v:.6}")), store.title(*id).is_some()))
        .collect();
    let mut excluded: Vec<u64> = store.excluded.keys().copied().chain(clip_excluded.iter().copied()).collect();
    excluded.sort_unstable();
    excluded.dedup();
    // The pinned band zoom does not influence which sheets are selected.
    let bands: Vec<histopo_core::config::BandConfig> = cfg.bands.iter().cloned().map(|mut b| {
        b.zoom = None;
        b
    }).collect();
    let mut un: Vec<String> = unsupported.iter().map(Datum::name).collect();
    un.sort();
    histopo_core::hash::hash_json(&(
        PLAN_HASH_VERSION,
        histopo_select::SELECT_VERSION,
        &bands,
        &cfg.epochs,
        &cfg.decade_policy,
        &cfg.aoi,
        cfg.qa.title_check,
        histopo_core::hash::hash_file(&layout.aoi_geojson()).ok(),
        std::fs::read_to_string(layout.overrides()).unwrap_or_default(),
        file_sig(&layout.catalog_db()),
        excluded,
        un,
        picks,
    ))
}

fn write_plan_input(cfg: &Config, layout: &Layout, plan: &Plan, clip_excluded: &[u64], unsupported: &[Datum]) -> Result<()> {
    write_json(&layout.report("plan_input"), &PlanInput { hash: plan_input_hash(cfg, layout, plan, clip_excluded, unsupported) })
}

/// True when plan.json exists and its stored input hash equals the current one (nothing the
/// plan depends on changed), so `run --resume` can skip the Plan stage.
fn plan_is_current(ctx: &mut Ctx) -> bool {
    let Ok(plan) = read_json::<Plan>(&ctx.layout.plan_json()) else { return false };
    let Ok(stored) = read_json::<PlanInput>(&ctx.layout.report("plan_input")) else { return false };
    let mut unsupported = unsupported_datums(ctx);
    unsupported.extend(ctx.clip_datum_excluded.iter().cloned());
    plan_input_hash(&ctx.cfg, &ctx.layout, &plan, &ctx.clip_excluded, &unsupported) == stored.hash
}

fn stage_plan_with(ctx: &mut Ctx, fast: bool, write_pdf: bool) -> Result<(usize, String)> {
    let mut unsupported = unsupported_datums(ctx);
    unsupported.extend(ctx.clip_datum_excluded.iter().cloned());
    let (cfg, layout) = (ctx.cfg.clone(), ctx.layout.clone());
    let (cfg, layout) = (&cfg, &layout);
    let aoi = histopo_select::aoi::load_or_fetch(cfg, layout).context("loading AOI")?;
    if let Some(r) = histopo_catalog::ensure_fresh(cfg, layout, Some(aoi.bbox))? {
        write_report(layout, "catalog", &r)?;
        tracing::info!("catalog synced: {} rows from {}", r.rows_inserted, r.source);
    }
    let cat = histopo_catalog::Catalog::open(&layout.catalog_db())?;
    let candidates = cat.query_bbox(&aoi.bbox)?;
    let mut ov = Overrides::load_or_init(&layout.overrides())?;
    ov.blacklist.extend(&ctx.clip_excluded);
    ov.set_datum_filter(unsupported.clone());
    // Scans found to be another quad (title / duplicate checks, shared by every AOI).
    let mut store = histopo_core::content::ContentStore::load_titles(layout);
    for (id, why) in &store.excluded {
        if candidates.iter().any(|c| c.scan_id == *id) {
            tracing::info!(scan_id = id, "excluded by content check: {why}");
        }
        ov.blacklist.push(*id);
    }
    // Scans of one edition: always prefer the one with the woodland tint. Shares are measured
    // once per scan (windowed remote read) and cached for every AOI.
    let cache_path = layout.catalog_dir().join("woodland.json");
    let mut woodland: std::collections::HashMap<u64, f64> = read_json(&cache_path).unwrap_or_default();
    // Catalog bounds are on each sheet's own map datum: convert to NAD83 once (batched, cached) so
    // quads of different datums are tested against the true ground footprints.
    let fps = histopo_core::TrueFootprints::compute(ctx.gdal()?, &candidates);
    let (mut plan, mut cov) = histopo_select::build_plan_fp(cfg, &aoi, &candidates, &ov, &woodland, &fps)?;
    let twins = histopo_select::edition_twins(&plan, &candidates);
    let todo: Vec<histopo_core::Sheet> = if fast {
        Vec::new()
    } else {
        let mut v: Vec<histopo_core::Sheet> = twins.values().flatten().filter(|s| !woodland.contains_key(&s.scan_id)).cloned().collect();
        v.sort_by_key(|s| s.scan_id);
        v.dedup_by_key(|s| s.scan_id);
        v
    };
    if !todo.is_empty() {
        use rayon::prelude::*;
        let gdal = ctx.gdal()?.clone();
        let tmp = layout.reports_dir().join("tmp");
        let measured: Vec<(u64, Result<f64>)> = remote_pool()?.install(|| {
            todo.par_iter()
                .map(|s| (s.scan_id, histopo_clip::woodland_share(&gdal, &probe_source(layout, s), &tmp)))
                .collect()
        });
        for (id, r) in measured {
            match r {
                Ok(v) => {
                    tracing::debug!(scan_id = id, share = v, "woodland probe");
                    woodland.insert(id, v);
                }
                Err(e) => tracing::warn!(scan_id = id, "woodland probe failed: {e:#}"),
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
        write_json(&cache_path, &woodland)?;
        (plan, cov) = histopo_select::build_plan_fp(cfg, &aoi, &candidates, &ov, &woodland, &fps)?;
    }
    for (sel, group) in &twins {
        let pick = group.iter().find(|s| plan.sheets.contains_key(&s.scan_id)).map(|s| s.scan_id).unwrap_or(*sel);
        let shares: Vec<String> = group.iter().map(|s| format!("{}={:.3}", s.scan_id, woodland.get(&s.scan_id).copied().unwrap_or(f64::NAN))).collect();
        tracing::info!(map = %group[0].map_name, year = ?group[0].date_on_map, picked = pick, "edition twins: woodland shares {}", shares.join(" "));
    }
    let mut title_note = String::new();
    if !fast && cfg.qa.title_check {
        match histopo_core::content::ocr_backend(layout) {
            Some(ocr) => {
                use rayon::prelude::*;
                let gdal = ctx.gdal()?.clone();
                let tmp = layout.reports_dir().join("tmp_title");
                let mut tried = std::collections::HashSet::new();
                let (mut read, mut mismatched) = (0usize, 0usize);
                for _round in 0..5 {
                    let todo: Vec<histopo_core::Sheet> = plan.sheets.values().filter(|s| store.title(s.scan_id).is_none() && !tried.contains(&s.scan_id) && !geopdf_unfetched(layout, s)).cloned().collect();
                    if todo.is_empty() {
                        break;
                    }
                    let res: Vec<(u64, String, Result<histopo_core::content::TitleCheck>)> = remote_pool()?.install(|| {
                        todo.par_iter()
                            .map(|s| (s.scan_id, s.map_name.clone(), histopo_core::content::title_check(&gdal, &ocr, &probe_source(layout, s), &s.map_name, &tmp)))
                            .collect()
                    });
                    let mut new_excl = 0;
                    for (id, name, r) in res {
                        tried.insert(id);
                        match r {
                            Ok(t) => {
                                read += 1;
                                if t.verdict == histopo_core::content::Verdict::Mismatch {
                                    if has_backup_candidate(id, &plan, cfg, &ov, &candidates) {
                                        let why = format!("title reads \"{} QUADRANGLE\", catalog says {name}", t.read);
                                        tracing::warn!(scan_id = id, "{why}: excluded, next edition used");
                                        store.excluded.insert(id, why);
                                        ov.blacklist.push(id);
                                        new_excl += 1;
                                    } else {
                                        tracing::warn!(scan_id = id, "title reads \"{} QUADRANGLE\" vs catalog {name}, kept (no backup candidate for cell)", t.read);
                                    }
                                }
                                store.titles.insert(id, t);
                            }
                            Err(e) => tracing::warn!(scan_id = id, "title check failed: {e:#}"),
                        }
                    }
                    store.save_titles(layout)?;
                    mismatched += new_excl;
                    if new_excl == 0 {
                        break;
                    }
                    (plan, cov) = histopo_select::build_plan_fp(cfg, &aoi, &candidates, &ov, &woodland, &fps)?;
                }
                let _ = std::fs::remove_dir_all(&tmp);
                title_note = format!("; titles: {read} read ({}), {mismatched} mismatched", ocr.name());
            }
            None => tracing::warn!("title check skipped: no OCR backend (install tesseract)"),
        }
    }
    let published_count = write_plan_outputs(cfg, layout, &plan, &cov, &candidates, write_pdf)?;
    if fast {
        // A fast plan skipped the woodland / title probes: `run --resume` must plan again.
        let _ = std::fs::remove_file(layout.report("plan_input"));
    } else {
        write_plan_input(cfg, layout, &plan, &ctx.clip_excluded, &unsupported)?;
    }
    Ok((
        0,
        format!(
            "{} candidates -> {} sheets, {}/{} layers published{title_note}",
            candidates.len(),
            plan.sheets.len(),
            published_count,
            plan.layers.len()
        ),
    ))
}

#[derive(Serialize)]
struct PlanSummary<'a> {
    candidates: usize,
    sheets: usize,
    layers_total: usize,
    layers_published: &'a [String],
}

fn write_plan_outputs(
    cfg: &Config,
    layout: &Layout,
    plan: &Plan,
    cov: &histopo_select::CoverageReport,
    candidates: &[histopo_core::Sheet],
    write_pdf: bool,
) -> Result<usize> {
    write_json(&layout.plan_json(), plan)?;
    write_report(layout, "coverage", cov)?;
    let published: Vec<String> = plan.layers.iter().filter(|l| l.publish).map(|l| format!("{}/{}", l.epoch, l.band)).collect();
    write_report(
        layout,
        "plan",
        &PlanSummary { candidates: candidates.len(), sheets: plan.sheets.len(), layers_total: plan.layers.len(), layers_published: &published },
    )?;
    if write_pdf {
        if let Err(e) = histopo_report::tools::write_plan_pdf(cfg, layout, plan, &report_json(cov), candidates) {
            tracing::warn!("plan PDF report not written: {e:#}");
        }
    }
    Ok(published.len())
}

fn union_bounds(a: histopo_core::Bounds, b: histopo_core::Bounds) -> histopo_core::Bounds {
    histopo_core::Bounds {
        west: a.west.min(b.west),
        south: a.south.min(b.south),
        east: a.east.max(b.east),
        north: a.north.max(b.north),
    }
}

fn plan_blocks(blocks: &[PathBuf], blocks_file: Option<&std::path::Path>, fast: bool, pdf: bool) -> Result<u8> {
    use rayon::prelude::*;
    use std::collections::{BTreeMap, HashMap, HashSet};

    let t0 = Instant::now();
    let mut cfg_paths = blocks.to_vec();
    if let Some(mf) = blocks_file {
        let text = std::fs::read_to_string(mf).with_context(|| format!("reading blocks manifest {}", mf.display()))?;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            cfg_paths.push(PathBuf::from(line));
        }
    }
    anyhow::ensure!(!cfg_paths.is_empty(), "plan-blocks: pass --blocks or --blocks-file");

    struct BlockInput {
        idx: usize,
        cfg: Config,
        layout: Layout,
        aoi: histopo_select::aoi::Aoi,
        ov: Overrides,
    }
    let loaded: Vec<BlockInput> = cfg_paths
        .par_iter()
        .enumerate()
        .map(|(idx, p)| {
            let cfg = Config::load(p).with_context(|| format!("loading config {}", p.display()))?;
            let layout = Layout::from_config(&cfg);
            let aoi = histopo_select::aoi::load_or_fetch(&cfg, &layout).with_context(|| format!("loading AOI for {}", cfg.aoi.name))?;
            let ov = Overrides::load_or_init(&layout.overrides())?;
            Ok(BlockInput { idx, cfg, layout, aoi, ov })
        })
        .collect::<Result<_>>()?;

    let mut by_db: BTreeMap<PathBuf, Vec<BlockInput>> = BTreeMap::new();
    for item in loaded {
        by_db.entry(item.layout.catalog_db()).or_default().push(item);
    }

    let mut summaries: Vec<(usize, String)> = Vec::with_capacity(cfg_paths.len());
    // Cached preflight (no spawns on a hit); also tells which datums have a grid transform.
    let work = by_db.values().next().map(|v| v[0].cfg.work_dir()).unwrap_or_default();
    let gdal_res = Gdal::detect_cached(&work);
    let unsupported: Vec<Datum> = match &gdal_res {
        Ok(g) => g.unsupported_datums(),
        Err(e) => {
            tracing::warn!("GDAL preflight unavailable for the datum filter, regional datums excluded: {e:#}");
            Datum::REGIONAL.to_vec()
        }
    };
    let fp_gdal: Option<Gdal> = gdal_res.as_ref().ok().cloned();
    let gdal = if fast { None } else { Some(gdal_res?) };
    let pool = remote_pool()?;

    for (_db_path, mut items) in by_db {
        let mut ub = items[0].aoi.bbox;
        for it in &items[1..] {
            ub = union_bounds(ub, it.aoi.bbox);
        }
        let ref_cfg = items[0].cfg.clone();
        let ref_layout = items[0].layout.clone();
        if let Some(r) = histopo_catalog::ensure_fresh(&ref_cfg, &ref_layout, Some(ub))? {
            write_report(&ref_layout, "catalog", &r)?;
            tracing::info!("catalog synced: {} rows from {}", r.rows_inserted, r.source);
        }
        let cat = histopo_catalog::Catalog::open(&ref_layout.catalog_db())?;
        let union_candidates = cat.query_bbox(&ub)?;
        // True (NAD83) footprints of every candidate: one batched transform per map datum.
        let fps = fp_gdal.as_ref().map(|g| histopo_core::TrueFootprints::compute(g, &union_candidates)).unwrap_or_default();
        let mut store = histopo_core::content::ContentStore::load_titles(&ref_layout);
        let cache_path = ref_layout.catalog_dir().join("woodland.json");
        let mut woodland: HashMap<u64, f64> = read_json(&cache_path).unwrap_or_default();

        // Filter candidates per block once in parallel.
        let per_block_cands: Vec<Vec<histopo_core::Sheet>> = items
            .par_iter()
            .map(|it| union_candidates.iter().filter(|s| s.bounds.intersects(&it.aoi.bbox)).cloned().collect())
            .collect();

        for (it, cands) in items.iter_mut().zip(per_block_cands.iter()) {
            it.ov.set_datum_filter(unsupported.clone());
            for id in store.excluded.keys() {
                if cands.iter().any(|c| c.scan_id == *id) {
                    it.ov.blacklist.push(*id);
                }
            }
        }

        let mut built: Vec<(Plan, histopo_select::CoverageReport)> = items
            .par_iter()
            .zip(per_block_cands.par_iter())
            .map(|(it, cands)| histopo_select::build_plan_fp(&it.cfg, &it.aoi, cands, &it.ov, &woodland, &fps))
            .collect::<Result<_>>()?;

        if let Some(gdal) = &gdal {
            let mut todo_map: BTreeMap<u64, histopo_core::Sheet> = BTreeMap::new();
            for ((plan, _), cands) in built.iter().zip(per_block_cands.iter()) {
                for group in histopo_select::edition_twins(plan, cands).into_values() {
                    for s in group {
                        if !woodland.contains_key(&s.scan_id) {
                            todo_map.entry(s.scan_id).or_insert(s);
                        }
                    }
                }
            }
            if !todo_map.is_empty() {
                let todo: Vec<histopo_core::Sheet> = todo_map.into_values().collect();
                let tmp = ref_layout.reports_dir().join("tmp_batch_woodland");
                let measured: Vec<(u64, Result<f64>)> = pool.install(|| {
                    todo.par_iter().map(|s| (s.scan_id, histopo_clip::woodland_share(gdal, &probe_source(&ref_layout, s), &tmp))).collect()
                });
                for (id, r) in measured {
                    if let Ok(v) = r {
                        woodland.insert(id, v);
                    }
                }
                let _ = std::fs::remove_dir_all(&tmp);
                write_json(&cache_path, &woodland)?;
                built = items
                    .par_iter()
                    .zip(per_block_cands.par_iter())
                    .map(|(it, cands)| histopo_select::build_plan_fp(&it.cfg, &it.aoi, cands, &it.ov, &woodland, &fps))
                    .collect::<Result<_>>()?;
            }

            if ref_cfg.qa.title_check {
                if let Some(ocr) = histopo_core::content::ocr_backend(&ref_layout) {
                    let tmp = ref_layout.reports_dir().join("tmp_batch_title");
                    let mut tried = HashSet::new();
                    for _round in 0..5 {
                        let mut todo_titles: BTreeMap<u64, histopo_core::Sheet> = BTreeMap::new();
                        for (plan, _) in &built {
                            for s in plan.sheets.values() {
                                if store.title(s.scan_id).is_none() && !tried.contains(&s.scan_id) && !geopdf_unfetched(&ref_layout, s) {
                                    todo_titles.entry(s.scan_id).or_insert_with(|| s.clone());
                                }
                            }
                        }
                        if todo_titles.is_empty() {
                            break;
                        }
                        let todo: Vec<histopo_core::Sheet> = todo_titles.into_values().collect();
                        let res: Vec<(u64, String, Result<histopo_core::content::TitleCheck>)> = pool.install(|| {
                            todo.par_iter()
                                .map(|s| (s.scan_id, s.map_name.clone(), histopo_core::content::title_check(gdal, &ocr, &probe_source(&ref_layout, s), &s.map_name, &tmp)))
                                .collect()
                        });
                        let mut excluded_now: HashSet<u64> = HashSet::new();
                        for (id, name, r) in res {
                            tried.insert(id);
                            if let Ok(t) = r {
                                if t.verdict == histopo_core::content::Verdict::Mismatch {
                                    let has_backup = items.iter().zip(per_block_cands.iter()).zip(built.iter()).any(|((it, cands), (plan, _))| {
                                        has_backup_candidate(id, plan, &it.cfg, &it.ov, cands)
                                    });
                                    if has_backup {
                                        let why = format!("title reads \"{} QUADRANGLE\", catalog says {name}", t.read);
                                        store.excluded.insert(id, why);
                                        excluded_now.insert(id);
                                    }
                                }
                                store.titles.insert(id, t);
                            }
                        }
                        store.save_titles(&ref_layout)?;
                        if excluded_now.is_empty() {
                            break;
                        }
                        for it in &mut items {
                            it.ov.blacklist.extend(&excluded_now);
                        }
                        built = items
                            .par_iter()
                            .zip(per_block_cands.par_iter())
                            .map(|(it, cands)| histopo_select::build_plan_fp(&it.cfg, &it.aoi, cands, &it.ov, &woodland, &fps))
                            .collect::<Result<_>>()?;
                    }
                    let _ = std::fs::remove_dir_all(&tmp);
                }
            }
        }

        let block_lines: Vec<(usize, String)> = items
            .par_iter()
            .zip(per_block_cands.par_iter())
            .zip(built.par_iter())
            .map(|((it, cands), (plan, cov))| {
                let pub_n = write_plan_outputs(&it.cfg, &it.layout, plan, cov, cands, pdf)?;
                if fast {
                    let _ = std::fs::remove_file(it.layout.report("plan_input"));
                } else {
                    write_plan_input(&it.cfg, &it.layout, plan, &[], &unsupported)?;
                }
                Ok((
                    it.idx,
                    format!(
                        "[plan-block] {}: {} candidates -> {} sheets, {}/{} layers",
                        it.cfg.aoi.name,
                        cands.len(),
                        plan.sheets.len(),
                        pub_n,
                        plan.layers.len()
                    ),
                ))
            })
            .collect::<Result<_>>()?;
        summaries.extend(block_lines);
    }

    summaries.sort_by_key(|(idx, _)| *idx);
    for (_, line) in &summaries {
        println!("{line}");
    }
    println!("[plan-blocks] {} blocks planned in {:.2}s (mode={})", summaries.len(), t0.elapsed().as_secs_f64(), if fast { "fast" } else { "full" });
    Ok(0)
}

#[derive(Serialize, Default)]
struct DupPair {
    a: u64,
    a_name: String,
    b: u64,
    b_name: String,
    similarity: f64,
    action: String,
}

#[derive(Serialize, Default)]
struct DupReport {
    fingerprinted: usize,
    pairs: Vec<DupPair>,
    excluded: Vec<u64>,
    review: usize,
    #[serde(skip)]
    replan: bool,
}

/// Fingerprint this plan's sheets (clip, or the layer COG window once pruned), compare them with
/// every fingerprint in the shared store, and exclude the scan of a duplicate pair whose title
/// does not confirm its own name. Writes reports/content.json.
fn duplicate_check(ctx: &mut Ctx) -> Result<DupReport> {
    use histopo_core::content::{self, Verdict};
    use rayon::prelude::*;
    let plan = ctx.plan()?;
    let layout = ctx.layout.clone();
    let gdal = ctx.gdal()?.clone();
    let mut store = content::ContentStore::load(&layout);
    let tmp = layout.reports_dir().join("tmp_fp");
    // Gap fillers are cut to a fill region: their clip is not the whole map, so they are neither
    // fingerprinted nor compared. Fingerprints of an older `FP_VERSION` are remade / ignored.
    let current = |id: &u64| store.fingerprints.get(id).is_some_and(|f| f.version == content::FP_VERSION);
    let todo: Vec<&histopo_core::Sheet> = plan.sheets.values().filter(|s| !plan.fill_regions.contains_key(&s.scan_id) && !current(&s.scan_id)).collect();
    let layers: Vec<(String, String)> = plan.layers.iter().filter(|l| l.publish).map(|l| (l.epoch.clone(), l.band.clone())).collect();
    let made: Vec<(u64, Result<Vec<i8>>)> = todo
        .par_iter()
        .map(|s| {
            let band = plan.sheet_band.get(&s.scan_id).cloned().unwrap_or_default();
            let clip = layout.clipped_path(&band, s.scan_id);
            let r = if clip.is_file() {
                content::fingerprint(&gdal, &clip, None, &tmp)
            } else {
                // pruned: the sheet's window of a layer mosaic that contains it
                let cog = layers.iter().filter(|(_, b)| *b == band).map(|(e, b)| layout.cog_path(e, b)).find(|p| p.is_file());
                match cog {
                    Some(c) => content::fingerprint(&gdal, &c, Some(&s.bounds), &tmp),
                    None => Err(anyhow::anyhow!("no clip or mosaic to fingerprint")),
                }
            };
            (s.scan_id, r)
        })
        .collect();
    let _ = std::fs::remove_dir_all(&tmp);
    let mut rep = DupReport::default();
    for (id, r) in made {
        match r {
            Ok(v) => {
                let s = &plan.sheets[&id];
                store.fingerprints.insert(id, content::Fingerprint { version: content::FP_VERSION, cell: s.cell_key(), name: s.map_name.clone(), v: content::encode(&v) });
                rep.fingerprinted += 1;
            }
            Err(e) => tracing::warn!(scan_id = id, "fingerprint failed: {e:#}"),
        }
    }
    let all: Vec<(u64, String, String, Vec<i8>)> = store.fingerprints.iter().filter(|(_, f)| f.version == content::FP_VERSION).map(|(id, f)| (*id, f.cell.clone(), f.name.clone(), content::decode(&f.v))).collect();
    let idx_by_id: std::collections::HashMap<u64, usize> = all.iter().enumerate().map(|(i, x)| (x.0, i)).collect();
    let plan_vals: Vec<&histopo_core::Sheet> = plan.sheets.values().collect();
    struct DupMatch {
        pair: DupPair,
        excl: Option<(u64, String)>,
        is_review: bool,
    }
    let matches: Vec<DupMatch> = plan_vals
        .par_iter()
        .flat_map_iter(|s| {
            if plan.fill_regions.contains_key(&s.scan_id) {
                return Vec::new().into_iter();
            }
            let Some(&mi) = idx_by_id.get(&s.scan_id) else { return Vec::new().into_iter() };
            let me = &all[mi];
            let confirmed_me = store.title(me.0).is_some_and(|t| t.verdict == Verdict::Match);
            let mut found = Vec::new();
            for other in all.iter().filter(|x| x.0 != me.0 && x.1 != me.1) {
                if other.0 < me.0 && plan.sheets.contains_key(&other.0) && !plan.fill_regions.contains_key(&other.0) {
                    continue; // pair already seen from the other side
                }
                let sim = content::similarity(&me.3, &other.3);
                if sim < content::DUP_THRESHOLD {
                    continue;
                }
                let confirmed_other = store.title(other.0).is_some_and(|t| t.verdict == Verdict::Match);
                let victim = match (confirmed_me, confirmed_other) {
                    (true, false) => Some(other),
                    (false, true) => Some(me),
                    _ => None,
                };
                let (excl, is_review, action) = match victim {
                    Some(v) => {
                        let keep = if v.0 == me.0 { other } else { me };
                        let why = format!("duplicate of {} ({}), similarity {sim:.2}; title not confirmed", keep.2, keep.0);
                        (Some((v.0, why)), false, format!("excluded {}", v.0))
                    }
                    None => (None, true, "review: titles do not tell which scan is wrong".into()),
                };
                tracing::warn!(a = me.0, b = other.0, sim, "duplicate content: {} vs {}: {action}", me.2, other.2);
                found.push(DupMatch {
                    pair: DupPair { a: me.0, a_name: me.2.clone(), b: other.0, b_name: other.2.clone(), similarity: sim, action },
                    excl,
                    is_review,
                });
            }
            found.into_iter()
        })
        .collect();
    let mut new_excl: Vec<(u64, String)> = Vec::new();
    for m in matches {
        if m.is_review {
            rep.review += 1;
        }
        if let Some(e) = m.excl {
            new_excl.push(e);
        }
        rep.pairs.push(m.pair);
    }
    rep.pairs.sort_by_key(|p| (p.a, p.b));
    new_excl.sort_by_key(|e| e.0);
    for (id, why) in new_excl {
        if store.excluded.insert(id, why).is_none() {
            rep.excluded.push(id);
            if plan.sheets.contains_key(&id) {
                rep.replan = true;
            } else {
                tracing::warn!(scan_id = id, "excluded scan belongs to another AOI: re-run that AOI to replace it");
            }
        }
    }
    store.save(&layout)?;
    write_report(&layout, "content", &rep)?;
    Ok(rep)
}

/// Download jobs for `need`. GeoPDF-only scans ("Unregistered") carry the GDAL handle and DPI that
/// turn the PDF into the GeoTIFF clip reads.
fn fetch_jobs(layout: &Layout, plan: &Plan, need: &[u64], pdf: Option<(&Gdal, u32)>) -> Vec<histopo_fetch::FetchJob> {
    need.iter()
        .filter_map(|id| plan.sheets.get(id))
        .map(|s| histopo_fetch::FetchJob {
            scan_id: s.scan_id,
            url: s.geotiff_url.clone(),
            dest: layout.download_path(s.scan_id),
            geopdf: s.is_geopdf().then(|| pdf.map(|(g, dpi)| histopo_fetch::GeoPdf { gdal: g.clone(), dpi, bounds: Some((s.bounds, s.catalog_datum())) })).flatten(),
        })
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
    let jobs = fetch_jobs(&layout, &plan, &need, Some((gdal, cfg.fetch.pdf_dpi)));
    std::fs::create_dir_all(layout.downloads_dir())?;

    let (tx, rx) = std::sync::mpsc::channel();
    let backlog = histopo_fetch::Backlog::new(cfg.fetch.max_pending.max(cfg.clip.effective_jobs()));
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
    if let Err(e) = histopo_report::tools::write_fetch_pdf(&layout, &report_json(&fr)) {
        tracing::warn!("fetch PDF report not written: {e:#}");
    }
    // Clip saved the quarantine; add download failures afterwards.
    let mut q = Quarantine::load(&layout);
    q.clear_stage("fetch");
    for o in fr.outcomes.iter().filter(|o| !o.ok) {
        q.add(o.scan_id, "fetch", "download", o.error.clone().unwrap_or_default());
    }
    q.save(&layout)?;
    let clip = clip?;
    write_report(&layout, "clip", &clip)?;
    if let Err(e) = histopo_report::tools::write_clip_pdf(&layout, &report_json(&clip)) {
        tracing::warn!("clip PDF report not written: {e:#}");
    }
    Ok(((0, fetch_note(&fr), fsecs), (clip.errors + clip.missing, clip_note(&clip))))
}

fn stage_fetch(ctx: &mut Ctx, resume: bool) -> Result<(usize, String)> {
    let plan = ctx.plan()?;
    let ov = ctx.overrides()?;
    let need_pdf = histopo_clip::needs_source(&ctx.cfg, &ctx.layout, &plan, &ov, resume).iter().any(|id| plan.sheets.get(id).is_some_and(|s| s.is_geopdf()));
    let gdal = if need_pdf { Some(ctx.gdal()?.clone()) } else { None };
    let (cfg, layout) = (&ctx.cfg, &ctx.layout);
    let mut q = Quarantine::load(layout);
    q.clear_stage("fetch");
    let need = histopo_clip::needs_source(cfg, layout, &plan, &ov, resume);
    let jobs = fetch_jobs(layout, &plan, &need, gdal.as_ref().map(|g| (g, cfg.fetch.pdf_dpi)));
    std::fs::create_dir_all(layout.downloads_dir())?;
    let r = histopo_fetch::fetch_all(jobs, &cfg.fetch);
    for o in r.outcomes.iter().filter(|o| !o.ok) {
        q.add(o.scan_id, "fetch", "download", o.error.clone().unwrap_or_default());
    }
    q.save(layout)?;
    write_report(layout, "fetch", &r)?;
    if let Err(e) = histopo_report::tools::write_fetch_pdf(layout, &report_json(&r)) {
        tracing::warn!("fetch PDF report not written: {e:#}");
    }
    Ok((0, fetch_note(&r))) // failures are counted via quarantine
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn cfg(work: &std::path::Path, zoom: Option<u8>) -> Config {
        let mut band = serde_json::json!({"name": "24k", "scales": [24000]});
        if let Some(z) = zoom {
            band["zoom"] = z.into();
        }
        serde_json::from_value(serde_json::json!({
            "work_dir": work.to_str().unwrap(),
            "aoi": {"name": "t", "geoid": "1"},
            "bands": [band],
            "epochs": [{"name": "latest", "rule": "latest"}]
        }))
        .unwrap()
    }

    fn empty_plan() -> Plan {
        Plan { fill_regions: Default::default(), aoi_name: "t".into(), created: String::new(), sheets: BTreeMap::new(), sheet_band: BTreeMap::new(), layers: vec![] }
    }

    #[test]
    fn plan_hash_tracks_config_overrides_excludes_and_datum_filter() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path(), None);
        let l = Layout::from_config(&c);
        std::fs::create_dir_all(l.aoi_dir()).unwrap();
        let p = empty_plan();
        let base = plan_input_hash(&c, &l, &p, &[], &[]);
        assert_eq!(base, plan_input_hash(&c, &l, &p, &[], &[]));
        assert_eq!(base, plan_input_hash(&cfg(d.path(), Some(16)), &l, &p, &[], &[]), "a pinned zoom does not change the selection");
        assert_ne!(base, plan_input_hash(&c, &l, &p, &[7], &[]), "clip exclusions");
        assert_ne!(base, plan_input_hash(&c, &l, &p, &[], &[Datum::OldHawaiian]), "datum filter");
        std::fs::write(l.overrides(), "blacklist = [5]\n").unwrap();
        assert_ne!(base, plan_input_hash(&c, &l, &p, &[], &[]), "overrides.toml");
    }

    #[test]
    fn run_resume_skips_a_current_plan_and_replans_after_any_input_change() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path(), None);
        let layout = Layout::from_config(&c);
        std::fs::create_dir_all(layout.reports_dir()).unwrap();
        let mut ctx = Ctx { cfg: c.clone(), layout: layout.clone(), gdal: Some(Gdal::with_proj_data(None)), clip_excluded: vec![], clip_datum_excluded: vec![] };
        assert!(!plan_is_current(&mut ctx), "no plan yet");
        let plan = empty_plan();
        write_json(&layout.plan_json(), &plan).unwrap();
        assert!(!plan_is_current(&mut ctx), "plan without a stored input hash (e.g. a fast plan)");
        write_plan_input(&c, &layout, &plan, &[], &unsupported_datums(&mut ctx)).unwrap();
        assert!(plan_is_current(&mut ctx));
        ctx.clip_excluded.push(9);
        assert!(!plan_is_current(&mut ctx), "a clip exclusion forces a re-plan");
        ctx.clip_excluded.clear();
        ctx.clip_datum_excluded.push(Datum::PuertoRico);
        assert!(!plan_is_current(&mut ctx));
        ctx.clip_datum_excluded.clear();
        std::fs::write(layout.overrides(), "blacklist = [1]\n").unwrap();
        assert!(!plan_is_current(&mut ctx), "overrides changed");
    }

    #[test]
    fn probes_read_the_verified_local_copy_only() {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(d.path(), "t");
        std::fs::create_dir_all(layout.downloads_dir().join(".verified")).unwrap();
        let sheet = histopo_core::Sheet {
            scan_id: 5,
            map_name: "m".into(),
            state: "HI".into(),
            scale: 24000,
            bounds: histopo_core::Bounds { west: 0.0, south: 0.0, east: 1.0, north: 1.0 },
            date_on_map: Some(1950),
            imprint_year: None,
            datum: "NAD27".into(),
            projection: String::new(),
            print_release: String::new(),
            publishers: String::new(),
            grid_size: String::new(),
            geotiff_url: "https://example.invalid/5.tif".into(),
            variations: String::new(),
        };
        assert_eq!(probe_source(&layout, &sheet), sheet.geotiff_url, "not cached: remote");
        std::fs::write(layout.download_path(5), b"II*\0abcd").unwrap();
        assert_eq!(probe_source(&layout, &sheet), sheet.geotiff_url, "file without verified marker: still remote");
        std::fs::write(layout.downloads_dir().join(".verified/5.tif.len"), "8").unwrap();
        assert_eq!(probe_source(&layout, &sheet), layout.download_path(5).display().to_string());
        std::fs::write(layout.downloads_dir().join(".verified/5.tif.len"), "9").unwrap();
        assert_eq!(probe_source(&layout, &sheet), sheet.geotiff_url, "size mismatch: remote");
    }

    #[test]
    fn remote_pool_is_bounded_independent_of_cpu_count() {
        let p = remote_pool().unwrap();
        assert_eq!(p.current_num_threads(), 16);
    }
}

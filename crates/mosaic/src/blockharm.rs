//! Cross-block colour harmonisation (`mosaic.harmonize_blocks`).
//!
//! `harmonize` equalises sheets inside one AOI/block. Blocks of a large area (scripts/blocks.py) are
//! solved independently, so sheets on either side of a block boundary keep whatever tone step the two
//! solves leave. This pass removes it without ever re-encoding JPEG tiles:
//!
//! 1. every block's *own* (pass-1) fields are read from its `reports/harmonize_<epoch>_<band>.json`;
//! 2. the sheets of different blocks that touch (extents within `REACH`) are measured on the pixels
//!    corrected by those own fields (`harmonize::measure_pair`, reading the lossless clipped GeoTIFFs);
//! 3. one correction `Field` (3x3 nodes over the block's extent, anchored to identity, smooth, capped at
//!    `BLOCK_CAP_FRAC * harmonize_max_offset`) per block is solved jointly for all blocks;
//! 4. the field is stored next to the block (`reports/block_field_<epoch>_<band>.json`). The block's next
//!    mosaic adds it, sampled at each sheet's nodes, to the sheet's own field and applies the sum in the
//!    COG writer; the layer hash and the per-tile hashes carry the digest, so the block is re-composed from
//!    the lossless clipped sources (never from JPEG) and only tiles whose field changed are re-encoded.
//!
//! Determinism: blocks are ordered by name, sample order follows that order, the solve is one linear
//! system, and the measurement uses own fields only (never a previous block field), so the result does not
//! depend on the order blocks were built or listed, nor on whether a previous pass ran.

use crate::harmonize::{self, Field, HSheet, Sample, SeamStats, HARMONIZE_VERSION, NODES};
use anyhow::Result;
use histopo_core::hash::hash_json;
use histopo_core::report::{read_json, write_json};
use histopo_core::{ClippedSheet, Config, Layout, Plan, Quarantine};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bump when the cross-block measurement, solve or composition changes.
pub const BLOCK_HARMONIZE_VERSION: u32 = 1;
/// The block field is capped at this fraction of `harmonize_max_offset` (it adds to the sheet's own field).
pub const BLOCK_CAP_FRAC: f32 = 0.5;
/// Sheets of different blocks are compared where their extents come within this many px (as `harmonize`).
const REACH: i64 = 96;

/// Cross-block correction of one block: `NODES x NODES` offsets over `rect` (global zoom-grid px).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlockField {
    pub version: u32,
    pub epoch: String,
    pub band: String,
    /// Hash of the layer's sheets (`sheets_hash`): a changed sheet set invalidates the field.
    pub sheets_hash: String,
    pub strength_bits: u32,
    /// `[gx, gy, w, h]` of the union of the sheets' extents.
    pub rect: [i64; 4],
    pub field: Field,
    pub digest: String,
}

pub fn block_field_path(layout: &Layout, epoch: &str, band: &str) -> PathBuf {
    layout.report(&format!("block_field_{epoch}_{band}"))
}

/// Report of the cross-block pass, in the combined area's reports dir.
pub fn blocks_report_path(out: &Layout, epoch: &str, band: &str) -> PathBuf {
    out.report(&format!("harmonize_blocks_{epoch}_{band}"))
}

pub fn blocks_enabled(cfg: &Config) -> bool {
    crate::harmonize_enabled(cfg) && cfg.mosaic.harmonize_blocks
}

/// Identity of a layer's sheet set (ids, clip hashes, zoom, in layer order).
pub fn sheets_hash(sheets: &[ClippedSheet]) -> String {
    let items: Vec<(u64, &str, u8)> = sheets.iter().map(|s| (s.scan_id, s.hash.as_str(), s.zoom)).collect();
    hash_json(&items)
}

/// Bounding rectangle `[gx, gy, w, h]` of the sheets on the global zoom grid.
pub fn rect_of(hs: &[HSheet]) -> [i64; 4] {
    let x0 = hs.iter().map(|s| s.gx).min().unwrap_or(0);
    let y0 = hs.iter().map(|s| s.gy).min().unwrap_or(0);
    let x1 = hs.iter().map(|s| s.gx + s.w as i64).max().unwrap_or(1);
    let y1 = hs.iter().map(|s| s.gy + s.h as i64).max().unwrap_or(1);
    [x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)]
}

fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

impl BlockField {
    /// The sheet's own field plus this block field sampled at the sheet's nodes.
    pub fn compose(&self, own: &Field, s: &HSheet) -> Field {
        let mut out = own.clone();
        let r = self.rect;
        for i in 0..NODES {
            for j in 0..NODES {
                let gxp = s.gx as f64 + j as f64 / (NODES - 1) as f64 * s.w as f64;
                let gyp = s.gy as f64 + i as f64 / (NODES - 1) as f64 * s.h as f64;
                let e = self.field.eval(((gxp - r[0] as f64) / r[2] as f64) as f32, ((gyp - r[1] as f64) / r[3] as f64) as f32);
                for (c, v) in e.iter().enumerate() {
                    out.offsets[i * NODES + j][c] = round2(out.offsets[i * NODES + j][c] + v);
                }
            }
        }
        out
    }
}

/// The valid cross-block field of a layer, if any: harmonisation and `harmonize_blocks` on, file written
/// for exactly these sheets and this strength.
pub fn load_block_field(cfg: &Config, layout: &Layout, epoch: &str, band: &str, sheets: &[ClippedSheet]) -> Option<BlockField> {
    if !blocks_enabled(cfg) || sheets.is_empty() {
        return None;
    }
    let f: BlockField = read_json(&block_field_path(layout, epoch, band)).ok()?;
    let hs: Vec<HSheet> = sheets.iter().map(HSheet::from_clipped).collect();
    let ok = f.version == BLOCK_HARMONIZE_VERSION
        && f.epoch == epoch
        && f.band == band
        && f.strength_bits == cfg.mosaic.harmonize_strength.to_bits()
        && f.sheets_hash == sheets_hash(sheets)
        && f.rect == rect_of(&hs)
        && f.field.offsets.len() == NODES * NODES
        && !f.field.is_identity();
    if !ok {
        if f.version == BLOCK_HARMONIZE_VERSION {
            tracing::warn!(epoch, band, "stale cross-block colour field ignored (sheets or settings changed); run `histopo harmonize-blocks`");
        }
        return None;
    }
    Some(f)
}

/// One block of a layer as seen by the cross-block pass.
pub struct BlockSpec {
    pub name: String,
    pub layout: Layout,
    pub sheets: Vec<ClippedSheet>,
}

/// The block's sheets for `(epoch, band)` exactly as `run_mosaic` picks them (not quarantined, sidecar present).
pub fn block_spec(layout: &Layout, plan: &Plan, epoch: &str, band: &str) -> Option<BlockSpec> {
    let pl = plan.layer(epoch, band).filter(|l| l.publish)?;
    let q = Quarantine::load(layout);
    let sheets: Vec<ClippedSheet> = pl
        .sheets
        .iter()
        .filter(|id| !q.contains(**id))
        .filter_map(|id| read_json::<ClippedSheet>(&layout.clipped_meta(band, *id)).ok())
        .filter(|s| s.pruned || Path::new(&s.path).exists())
        .collect();
    (!sheets.is_empty()).then(|| BlockSpec { name: layout.aoi_name.clone(), layout: layout.clone(), sheets })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlockOutcome {
    pub name: String,
    /// "free" (field solved), "anchor" (no pass-1 report: measured, not adjusted), "excluded" (sheets pruned/missing).
    pub status: String,
    pub sheets: usize,
    pub max_offset: f32,
    pub mean_offset: [f32; 3],
    pub digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlocksReport {
    pub version: u32,
    pub epoch: String,
    pub band: String,
    /// "solved" | "up_to_date" | "no_samples" | "disabled" | "single_block"
    pub status: String,
    pub input_hash: String,
    pub strength: f32,
    pub cap: f32,
    pub samples: usize,
    /// Block pairs with at least one cross-boundary sample.
    pub boundaries: usize,
    pub before: SeamStats,
    pub predicted_after: SeamStats,
    pub measure_s: f64,
    pub solve_s: f64,
    pub blocks: Vec<BlockOutcome>,
}

fn empty_report(epoch: &str, band: &str, status: &str) -> BlocksReport {
    BlocksReport {
        version: BLOCK_HARMONIZE_VERSION,
        epoch: epoch.into(),
        band: band.into(),
        status: status.into(),
        input_hash: String::new(),
        strength: 0.0,
        cap: 0.0,
        samples: 0,
        boundaries: 0,
        before: SeamStats::default(),
        predicted_after: SeamStats::default(),
        measure_s: 0.0,
        solve_s: 0.0,
        blocks: vec![],
    }
}

enum Kind {
    Free(Vec<Field>),
    Anchor,
    Excluded,
}

/// Pass-1 fields of a block, parallel to its sheets, if its harmonize report is current.
fn own_fields(cfg: &Config, b: &BlockSpec, epoch: &str, band: &str) -> Option<Vec<Field>> {
    let rep: harmonize::HarmonizeReport = read_json(&crate::harmonize_report_path(&b.layout, epoch, band)).ok()?;
    if rep.version != HARMONIZE_VERSION || rep.strength != cfg.mosaic.harmonize_strength || rep.sheets.len() != b.sheets.len() {
        return None;
    }
    b.sheets
        .iter()
        .map(|s| {
            let r = rep.sheets.iter().find(|r| r.scan_id == s.scan_id)?;
            (r.offsets.len() == NODES * NODES).then(|| Field { offsets: r.offsets.clone() })
        })
        .collect()
}

fn extents_close(a: &HSheet, b: &HSheet) -> bool {
    a.gx - REACH < b.gx + b.w as i64 && b.gx - REACH < a.gx + a.w as i64 && a.gy - REACH < b.gy + b.h as i64 && b.gy - REACH < a.gy + a.h as i64
}

/// Measure the cross-block seams of one `(epoch, band)` layer, solve one correction field per block, write the
/// block fields and the report. Blocks are `blocks`; the result does not depend on their order.
pub fn harmonize_blocks_layer(cfg: &Config, out: &Layout, epoch: &str, band: &str, blocks: &[BlockSpec]) -> Result<BlocksReport> {
    let rep_path = blocks_report_path(out, epoch, band);
    if !blocks_enabled(cfg) {
        return Ok(empty_report(epoch, band, "disabled"));
    }
    if blocks.len() < 2 {
        let _ = std::fs::remove_file(&rep_path);
        return Ok(empty_report(epoch, band, "single_block"));
    }
    let (strength, cap) = (cfg.mosaic.harmonize_strength, cfg.mosaic.harmonize_max_offset * BLOCK_CAP_FRAC);
    // canonical block order
    let mut order: Vec<usize> = (0..blocks.len()).collect();
    order.sort_by(|&a, &b| (&blocks[a].name, blocks[a].layout.aoi_dir()).cmp(&(&blocks[b].name, blocks[b].layout.aoi_dir())));
    let kinds: Vec<Kind> = order
        .iter()
        .map(|&i| {
            let b = &blocks[i];
            if b.sheets.iter().any(|s| s.pruned || !Path::new(&s.path).is_file()) {
                tracing::warn!(block = %b.name, "cross-block harmonisation: sheets pruned or missing; block left out (use --prune off for blocks)");
                Kind::Excluded
            } else {
                match own_fields(cfg, b, epoch, band) {
                    Some(f) => Kind::Free(f),
                    None => {
                        tracing::warn!(block = %b.name, "cross-block harmonisation: no current per-block harmonize report; block is a fixed anchor");
                        Kind::Anchor
                    }
                }
            }
        })
        .collect();
    let specs: Vec<&BlockSpec> = order.iter().map(|&i| &blocks[i]).collect();
    let status_of = |k: &Kind| match k {
        Kind::Free(_) => "free",
        Kind::Anchor => "anchor",
        Kind::Excluded => "excluded",
    };
    let input_hash = hash_json(&(
        BLOCK_HARMONIZE_VERSION,
        HARMONIZE_VERSION,
        strength.to_bits(),
        cap.to_bits(),
        specs
            .iter()
            .zip(&kinds)
            .map(|(b, k)| {
                (&b.name, sheets_hash(&b.sheets), status_of(k), match k {
                    Kind::Free(f) => f.iter().map(Field::digest).collect::<Vec<_>>(),
                    _ => vec![],
                })
            })
            .collect::<Vec<_>>(),
    ));
    // Up to date: same inputs and every free block's field file matches the recorded digest.
    if let Ok(prev) = read_json::<BlocksReport>(&rep_path) {
        let files_ok = specs.iter().zip(&kinds).all(|(b, k)| {
            let rec = prev.blocks.iter().find(|o| o.name == b.name);
            match (k, rec) {
                (Kind::Free(_), Some(r)) => {
                    let have = load_block_field(cfg, &b.layout, epoch, band, &b.sheets).map_or("id".to_string(), |f| f.digest);
                    have == r.digest
                }
                (_, Some(_)) => !block_field_path(&b.layout, epoch, band).exists(),
                _ => false,
            }
        });
        if prev.version == BLOCK_HARMONIZE_VERSION && prev.input_hash == input_hash && files_ok {
            return Ok(BlocksReport { status: "up_to_date".into(), ..prev });
        }
    }

    // global sheet list in canonical order
    struct Item {
        block: usize,
        hs: HSheet,
        own: Field,
    }
    let mut items: Vec<Item> = Vec::new();
    let mut hs_by_block: Vec<Vec<HSheet>> = Vec::new();
    for (p, (b, k)) in specs.iter().zip(&kinds).enumerate() {
        let hs: Vec<HSheet> = b.sheets.iter().map(HSheet::from_clipped).collect();
        if !matches!(k, Kind::Excluded) {
            for (n, h) in hs.iter().enumerate() {
                let own = match k {
                    Kind::Free(f) => f[n].clone(),
                    _ => Field::identity(),
                };
                items.push(Item { block: p, hs: h.clone(), own });
            }
        }
        hs_by_block.push(hs);
    }
    let rects: Vec<[i64; 4]> = hs_by_block.iter().map(|h| rect_of(h)).collect();
    let free: Vec<bool> = kinds.iter().map(|k| matches!(k, Kind::Free(_))).collect();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for i in 0..items.len() {
        for j in i + 1..items.len() {
            let (bi, bj) = (items[i].block, items[j].block);
            if bi != bj && (free[bi] || free[bj]) && extents_close(&items[i].hs, &items[j].hs) {
                pairs.push((i, j));
            }
        }
    }
    let t0 = std::time::Instant::now();
    let per: Vec<Vec<Sample>> = pairs
        .par_iter()
        .map(|&(i, j)| harmonize::measure_pair(&items[i].hs, &items[j].hs, Some(&items[i].own), Some(&items[j].own)))
        .collect::<Result<_>>()?;
    let measure_s = t0.elapsed().as_secs_f64();
    // translate sheet-level samples to block-level (ids = canonical block position, positions normalised to the block rect)
    let to_block = |p: [f32; 2], s: &HSheet, r: &[i64; 4]| -> [f32; 2] {
        [((s.gx as f64 + p[0] as f64 * s.w as f64 - r[0] as f64) / r[2] as f64) as f32, ((s.gy as f64 + p[1] as f64 * s.h as f64 - r[1] as f64) / r[3] as f64) as f32]
    };
    let mut samples: Vec<Sample> = Vec::new();
    for (&(i, j), v) in pairs.iter().zip(&per) {
        let (ia, ib) = (&items[i], &items[j]);
        for s in v {
            let mut t = Sample {
                a: ia.block as u64,
                b: ib.block as u64,
                class: s.class,
                n: s.n,
                ma: s.ma,
                mb: s.mb,
                pa: to_block(s.pa, &ia.hs, &rects[ia.block]),
                pb: to_block(s.pb, &ib.hs, &rects[ib.block]),
            };
            if t.a > t.b {
                std::mem::swap(&mut t.a, &mut t.b);
                std::mem::swap(&mut t.ma, &mut t.mb);
                std::mem::swap(&mut t.pa, &mut t.pb);
            }
            samples.push(t);
        }
    }
    let units: Vec<HSheet> = rects
        .iter()
        .enumerate()
        .map(|(p, r)| HSheet { id: p as u64, path: PathBuf::new(), gx: r[0], gy: r[1], w: r[2] as usize, h: r[3] as usize, follower: false })
        .collect();
    let t1 = std::time::Instant::now();
    let fields = harmonize::solve_free(&units, &free, &samples, strength, cap);
    let solve_s = t1.elapsed().as_secs_f64();
    let predicted = harmonize::predict(&units, &samples, &fields);
    let mut boundaries: Vec<(u64, u64)> = samples.iter().map(|s| (s.a, s.b)).collect();
    boundaries.dedup();
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut outcomes = Vec::new();
    for (p, (b, k)) in specs.iter().zip(&kinds).enumerate() {
        let path = block_field_path(&b.layout, epoch, band);
        let f = &fields[p];
        let mut digest = "id".to_string();
        if matches!(k, Kind::Free(_)) && !f.is_identity() {
            let bf = BlockField {
                version: BLOCK_HARMONIZE_VERSION,
                epoch: epoch.into(),
                band: band.into(),
                sheets_hash: sheets_hash(&b.sheets),
                strength_bits: strength.to_bits(),
                rect: rects[p],
                field: f.clone(),
                digest: f.digest(),
            };
            digest = bf.digest.clone();
            write_json(&path, &bf)?;
        } else {
            let _ = std::fs::remove_file(&path);
        }
        let mut mean = [0f32; 3];
        for o in &f.offsets {
            for c in 0..3 {
                mean[c] += o[c] / f.offsets.len() as f32;
            }
        }
        outcomes.push(BlockOutcome { name: b.name.clone(), status: status_of(k).into(), sheets: b.sheets.len(), max_offset: f.max_abs(), mean_offset: mean, digest });
    }
    let report = BlocksReport {
        version: BLOCK_HARMONIZE_VERSION,
        epoch: epoch.into(),
        band: band.into(),
        status: if samples.is_empty() { "no_samples" } else { "solved" }.into(),
        input_hash,
        strength,
        cap,
        samples: samples.len(),
        boundaries: boundaries.len(),
        before: harmonize::stats(&samples),
        predicted_after: harmonize::stats(&predicted),
        measure_s,
        solve_s,
        blocks: outcomes,
    };
    write_json(&rep_path, &report)?;
    Ok(report)
}

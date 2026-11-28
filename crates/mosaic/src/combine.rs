//! Combine several block builds (one AOI each, e.g. a state cut into blocks to bound disk use)
//! into one seamless layer without re-encoding: a VRT over the block COGs plus repair patches
//! for the seams *between* blocks (seams inside a block were already repaired in its COG).
//! Colour targets must be fixed in the config so the blocks match.

use crate::seams;
use anyhow::{Context, Result};
use histopo_core::{report::write_json, Gdal, Layout, Plan, Sheet};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CombinedLayer {
    pub epoch: String,
    pub band: String,
    pub blocks: usize,
    pub sheets: usize,
    pub cross_seams: usize,
    pub vrt: String,
    pub bytes: u64,
}

fn buildvrt(gdal: &Gdal, list: &Path, inputs: &[PathBuf], out: &Path) -> Result<()> {
    let text: String = inputs.iter().map(|p| format!("{}\n", p.display())).collect();
    std::fs::write(list, text)?;
    gdal.run("gdalbuildvrt", &["-q".as_ref(), "-overwrite".as_ref(), "-addalpha".as_ref(), "-input_file_list".as_ref(), list.as_os_str(), out.as_os_str()])
        .with_context(|| format!("gdalbuildvrt {}", out.display()))?;
    Ok(())
}

/// Combine the (epoch, band) layer of every block. `blocks` = (layout, plan) per block.
pub fn combine_layer(gdal: &Gdal, fix_px: i64, out: &Layout, epoch: &str, band: &str, blocks: &[(Layout, Plan)]) -> Result<CombinedLayer> {
    use rayon::prelude::*;
    let mut cogs = Vec::new();
    let mut block_of: BTreeMap<u64, usize> = BTreeMap::new();
    let mut meta: BTreeMap<u64, Sheet> = BTreeMap::new();
    let mut bytes = 0;
    for (i, (layout, plan)) in blocks.iter().enumerate() {
        let cog = layout.cog_path(epoch, band);
        let Some(layer) = plan.layer(epoch, band) else { continue };
        if !cog.exists() {
            tracing::warn!(block = %layout.aoi_dir().display(), "no COG for {epoch}/{band}; block skipped");
            continue;
        }
        bytes += std::fs::metadata(&cog).map(|m| m.len()).unwrap_or(0);
        cogs.push(cog);
        for id in &layer.sheets {
            block_of.insert(*id, i);
            if let Some(s) = plan.sheets.get(id) {
                meta.insert(*id, s.clone());
            }
        }
    }
    anyhow::ensure!(!cogs.is_empty(), "no block COGs for {epoch}/{band}");
    let vrt_dir = out.vrt_dir();
    std::fs::create_dir_all(&vrt_dir)?;
    std::fs::create_dir_all(out.aoi_dir())?;
    let list = vrt_dir.join(format!("combined_{epoch}_{band}.txt"));
    let vrt = out.aoi_dir().join(format!("histopo_{epoch}_{band}_{}.vrt", out.aoi_dir().file_name().and_then(|s| s.to_str()).unwrap_or("combined")));
    buildvrt(gdal, &list, &cogs, &vrt)?;

    // seams between sheets of different blocks
    let ids: Vec<u64> = block_of.keys().copied().collect();
    let cross: Vec<seams::SeamGeom> = seams::locate(gdal, &meta, &ids)?.into_iter().filter(|s| block_of.get(&s.0) != block_of.get(&s.1)).collect();
    let info = gdal.info_json(&vrt)?;
    let size = (info["size"][0].as_i64().unwrap_or(0), info["size"][1].as_i64().unwrap_or(0));
    let g: Vec<f64> = info["geoTransform"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).collect()).unwrap_or_default();
    anyhow::ensure!(g.len() == 6, "no geotransform for {}", vrt.display());
    let gt = [g[0], g[1], g[2], g[3], g[4], g[5]];
    let dir = vrt_dir.join(format!("cross_seams_{epoch}_{band}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let results: Vec<seams::Seam> = cross
        .par_iter()
        .filter_map(|s| match seams::process(gdal, &vrt, size, gt, *s, fix_px, &dir) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!(a = s.0, b = s.1, "cross-block seam not processed: {e:#}");
                None
            }
        })
        .collect();
    // patches as 3 bands + internal mask, like the COGs, so one VRT takes both
    let patches: Vec<PathBuf> = results
        .par_iter()
        .filter_map(|r| r.patch.as_ref())
        .map(|p| -> Result<PathBuf> {
            let src = PathBuf::from(p);
            let dst = src.with_extension("m.tif");
            let args: Vec<std::ffi::OsString> =
                ["-q", "-of", "GTiff", "-co", "COMPRESS=ZSTD", "-b", "1", "-b", "2", "-b", "3", "-mask", "4"].iter().map(Into::into).chain([src.clone().into_os_string(), dst.clone().into_os_string()]).collect();
            gdal.run("gdal_translate", &args)?;
            let _ = std::fs::remove_file(&src);
            Ok(dst)
        })
        .collect::<Result<_>>()?;
    if !patches.is_empty() {
        let mut all = cogs.clone();
        all.extend(patches.iter().cloned());
        buildvrt(gdal, &list, &all, &vrt)?;
    }
    write_json(&out.report(&format!("seams_{epoch}_{band}")), &results)?;
    tracing::info!(epoch, band, blocks = cogs.len(), cross_seams = results.len(), "blocks combined");
    Ok(CombinedLayer { epoch: epoch.into(), band: band.into(), blocks: cogs.len(), sheets: ids.len(), cross_seams: results.len(), vrt: vrt.display().to_string(), bytes })
}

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
/// Delegates to `combine_layer_with` without building a full external `.vrt.ovr` pyramid.
pub fn combine_layer(gdal: &Gdal, fix_px: i64, jpeg_quality: u8, out: &Layout, epoch: &str, band: &str, blocks: &[(Layout, Plan)]) -> Result<CombinedLayer> {
    combine_layer_with(gdal, fix_px, jpeg_quality, false, out, epoch, band, blocks)
}

/// Combine the (epoch, band) layer of every block, optionally building an external `<vrt>.ovr`.
#[allow(clippy::too_many_arguments)]
pub fn combine_layer_with(
    gdal: &Gdal,
    fix_px: i64,
    jpeg_quality: u8,
    external_overviews: bool,
    out: &Layout,
    epoch: &str,
    band: &str,
    blocks: &[(Layout, Plan)],
) -> Result<CombinedLayer> {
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
            if !external_overviews {
                let ovr_args: Vec<std::ffi::OsString> = ["-q", "-r", "average"].iter().map(Into::into).chain([dst.as_os_str().to_owned()]).chain(["2", "4", "8", "16", "32"].iter().map(Into::into)).collect();
                let _ = gdal.run("gdaladdo", &ovr_args);
            }
            Ok(dst)
        })
        .collect::<Result<_>>()?;
    if !patches.is_empty() {
        let mut all = cogs.clone();
        all.extend(patches.iter().cloned());
        buildvrt(gdal, &list, &all, &vrt)?;
    }
    write_json(&out.report(&format!("seams_{epoch}_{band}")), &results)?;
    let mut inputs = cogs.clone();
    inputs.extend(patches.iter().cloned());
    if external_overviews {
        build_overviews(gdal, &vrt, &inputs, jpeg_quality)?;
    } else {
        ensure_vrt_overview_list(gdal, &vrt)?;
    }
    tracing::info!(epoch, band, blocks = cogs.len(), cross_seams = results.len(), "blocks combined");
    Ok(CombinedLayer { epoch: epoch.into(), band: band.into(), blocks: cogs.len(), sheets: ids.len(), cross_seams: results.len(), vrt: vrt.display().to_string(), bytes })
}

/// Bump when the overview recipe changes so `combine` rebuilds the external overviews.
pub const OVR_VERSION: u32 = 2;

/// Overview levels (factors of 2) until the longer side is at most 256 px.
pub fn overview_levels(w: i64, h: i64) -> Vec<i64> {
    let mut v = Vec::new();
    let mut f = 2;
    while w.max(h) / (f / 2) > 256 {
        v.push(f);
        f *= 2;
    }
    v
}

/// Rewrite or insert `<OverviewList>` in the combined VRT so GDAL/MapServer use the underlying
/// block COGs' and seam patches' internal overviews directly, removing any stale `.vrt.ovr`.
pub fn set_vrt_overview_list(vrt_xml: &str, levels: &[i64]) -> String {
    let list: String = levels.iter().map(i64::to_string).collect::<Vec<_>>().join(" ");
    let tag = format!("<OverviewList resampling=\"average\">{list}</OverviewList>");
    if let Some(start) = vrt_xml.find("<OverviewList") {
        if let Some(rel_end) = vrt_xml[start..].find("</OverviewList>") {
            let end = start + rel_end + "</OverviewList>".len();
            let mut out = String::with_capacity(vrt_xml.len() + tag.len());
            out.push_str(&vrt_xml[..start]);
            out.push_str(&tag);
            out.push_str(&vrt_xml[end..]);
            return out;
        }
    }
    if let Some(close) = vrt_xml.rfind("</VRTDataset>") {
        let mut out = String::with_capacity(vrt_xml.len() + tag.len() + 4);
        out.push_str(&vrt_xml[..close]);
        out.push_str("  ");
        out.push_str(&tag);
        out.push('\n');
        out.push_str(&vrt_xml[close..]);
        return out;
    }
    vrt_xml.to_string()
}

fn ensure_vrt_overview_list(gdal: &Gdal, vrt: &Path) -> Result<()> {
    let ovr = PathBuf::from(format!("{}.ovr", vrt.display()));
    let hash_path = PathBuf::from(format!("{}.ovr.hash", vrt.display()));
    let _ = std::fs::remove_file(&ovr);
    let _ = std::fs::remove_file(&hash_path);
    let info = gdal.info_json(vrt)?;
    let (w, h) = (info["size"][0].as_i64().unwrap_or(0), info["size"][1].as_i64().unwrap_or(0));
    let levels = overview_levels(w, h);
    if levels.is_empty() {
        return Ok(());
    }
    let text = std::fs::read_to_string(vrt)?;
    let updated = set_vrt_overview_list(&text, &levels);
    std::fs::write(vrt, updated)?;
    Ok(())
}

/// External overviews (`<vrt>.ovr`) built from the final combined VRT, i.e. after the
/// cross-block seam patches are layered on top, so zoomed-out views show the repaired seams
/// instead of each block COG's own (pre-repair) internal overviews. Average resampling, JPEG at
/// the COG quality. Skipped when the VRT text and every input's size/mtime are unchanged.
fn build_overviews(gdal: &Gdal, vrt: &Path, inputs: &[PathBuf], jpeg_quality: u8) -> Result<()> {
    let stamp_of = |p: &Path| -> (String, u64, u64) {
        let m = std::fs::metadata(p).ok();
        let len = m.as_ref().map_or(0, |m| m.len());
        let t = m
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        (p.display().to_string(), len, t)
    };
    let text = std::fs::read_to_string(vrt)?;
    let stamps: Vec<_> = inputs.iter().map(|p| stamp_of(p)).collect();
    let hash = histopo_core::hash::hash_json(&(OVR_VERSION, jpeg_quality, &text, &stamps));
    let ovr = PathBuf::from(format!("{}.ovr", vrt.display()));
    let hash_path = PathBuf::from(format!("{}.ovr.hash", vrt.display()));
    if ovr.exists() && std::fs::read_to_string(&hash_path).is_ok_and(|h| h.trim() == hash) {
        tracing::info!(vrt = %vrt.display(), "overviews up to date");
        return Ok(());
    }
    let _ = std::fs::remove_file(&ovr);
    let _ = std::fs::remove_file(&hash_path);
    let info = gdal.info_json(vrt)?;
    let (w, h) = (
        info["size"][0].as_i64().unwrap_or(0),
        info["size"][1].as_i64().unwrap_or(0),
    );
    let levels = overview_levels(w, h);
    if levels.is_empty() {
        return Ok(());
    }
    let q = jpeg_quality.to_string();
    let mut args: Vec<std::ffi::OsString> = [
        "-q",
        "-ro",
        "-r",
        "average",
        "--config",
        "COMPRESS_OVERVIEW",
        "JPEG",
        "--config",
        "JPEG_QUALITY_OVERVIEW",
        &q,
        "--config",
        "INTERLEAVE_OVERVIEW",
        "PIXEL",
        "--config",
        "BIGTIFF_OVERVIEW",
        "IF_SAFER",
        "--config",
        "GDAL_NUM_THREADS",
        "ALL_CPUS",
        "--config",
        "GDAL_CACHEMAX",
        "2048",
    ]
    .iter()
    .map(Into::into)
    .collect();
    args.push(vrt.as_os_str().to_owned());
    args.extend(levels.iter().map(|l| l.to_string().into()));
    if let Err(e) = gdal.run("gdaladdo", &args) {
        let _ = std::fs::remove_file(&ovr);
        return Err(e).with_context(|| format!("gdaladdo {}", vrt.display()));
    }
    std::fs::write(&hash_path, hash)?;
    Ok(())
}

#[cfg(test)]
mod ovr_tests {
    use super::overview_levels;

    #[test]
    fn levels_stop_at_256() {
        assert_eq!(overview_levels(256, 100), Vec::<i64>::new());
        assert_eq!(overview_levels(1024, 512), vec![2, 4]);
        // Tennessee: 402176 px wide -> down to 196 px (factor 2048)
        assert_eq!(*overview_levels(402176, 108032).last().unwrap(), 2048);
    }

    #[test]
    fn sets_or_replaces_vrt_overview_list() {
        let bare = "<VRTDataset rasterXSize=\"1024\" rasterYSize=\"512\">\n</VRTDataset>";
        let with = super::set_vrt_overview_list(bare, &[2, 4, 8]);
        assert!(with.contains("<OverviewList resampling=\"average\">2 4 8</OverviewList>\n</VRTDataset>"));
        let replaced = super::set_vrt_overview_list(&with.replace("2 4 8", "64 128"), &[2, 4, 8, 16]);
        assert!(replaced.contains("<OverviewList resampling=\"average\">2 4 8 16</OverviewList>"));
        assert!(!replaced.contains("64 128"));
    }
}

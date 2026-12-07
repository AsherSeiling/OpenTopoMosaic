//! Cross-block seams of `combine`: in-process COG window read + in-process patch writer vs the
//! `gdal_translate` window-read fallback. Own test binary (one test) so the process-wide GDAL
//! spawn counters are not disturbed by parallel tests.
//!
//! Set `E2E_DUMP=<dir>` to additionally write the seam report + patch pixels there (used to
//! capture the pre-optimization behaviour from a checkout of the old code).
use histopo_core::gdal::{tool_stats, tool_stats_delta};
use histopo_core::raster::{read_band_u8, write_rgba_geotiff};
use histopo_core::{Bounds, Gdal, Layout, Plan, PlannedLayer, Sheet};
use histopo_mosaic::combine::combine_layer_with;
use histopo_mosaic::seams::Seam;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Instant;

const Z: u32 = 13;
const WEB_HALF: f64 = 20037508.342789244;

fn res() -> f64 {
    2.0 * WEB_HALF / 256.0 / (1u64 << Z) as f64
}
fn merc(lon: f64, lat: f64) -> (f64, f64) {
    let r = 6378137.0;
    (r * lon.to_radians(), r * (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln())
}

fn sheet(id: u64, b: Bounds) -> Sheet {
    Sheet {
        scan_id: id,
        map_name: format!("Sheet {id}"),
        state: "TN".into(),
        scale: 24000,
        bounds: b,
        date_on_map: Some(1950),
        imprint_year: Some(1983),
        datum: "NAD83".into(),
        projection: "Polyconic".into(),
        print_release: "Standard".into(),
        publishers: "USGS".into(),
        grid_size: "7.5 x 7.5 minute".into(),
        geotiff_url: String::new(),
        variations: String::new(),
    }
}

/// Pixel of the synthetic map at global pixel (gx, gy); side 0 = left block, 1 = right block.
fn px(side: usize, gx: i64, gy: i64, edge: i64) -> [u8; 4] {
    let paper = if side == 0 { [238u8, 232, 214] } else { [231, 236, 211] };
    let mut c = paper;
    // contour-like stripes, the right block shifted down 2 px (feature jog)
    let yy = gy - if side == 1 { 2 } else { 0 };
    if yy.rem_euclid(37) < 2 {
        c = [140, 90, 40];
    }
    if (gx / 9 + gy / 9) % 5 == 0 {
        c = [(c[0] as i64 - 60) as u8, (c[1] as i64 - 20) as u8, c[2]];
    }
    // printed neatline: last column of the left block + first of the right block
    if gx == edge - 1 || gx == edge {
        c = [30, 30, 30];
    }
    // irregular transparency: a gap near the seam and a cut corner
    let a = if (side == 0 && gx >= edge - 4 && (gy % 211) < 6) || (side == 1 && gx - edge + (gy % 400) / 8 < 3 && gy % 400 < 40) { 0 } else { 255 };
    [c[0], c[1], c[2], a]
}

fn gdal_cog(gdal: &Gdal, src: &Path, cog: &Path) {
    let args: Vec<OsString> = [
        "-q", "-of", "COG", "-co", "TILING_SCHEME=GoogleMapsCompatible", "-co", &format!("ZOOM_LEVEL={Z}"), "-co", "COMPRESS=JPEG", "-co", "QUALITY=85", "-co", "RESAMPLING=NEAREST",
        "-co", "OVERVIEW_RESAMPLING=AVERAGE", "-co", "BIGTIFF=IF_SAFER",
    ]
    .iter()
    .map(Into::into)
    .chain([src.as_os_str().to_owned(), cog.as_os_str().to_owned()])
    .collect();
    gdal.run("gdal_translate", &args).unwrap();
}

struct Setup {
    blocks: Vec<(Layout, Plan)>,
}

fn setup(gdal: &Gdal, root: &Path) -> Setup {
    let (lon_e, lat_s, lat_n) = (-85.625, 36.125, 36.25);
    let (west, east) = (-85.75, -85.5);
    let r = res();
    let (xe, yn) = merc(lon_e, lat_n);
    let (_, ys) = merc(lon_e, lat_s);
    let edge = ((xe + WEB_HALF) / r).round() as i64; // global px column of the seam
    let top = ((WEB_HALF - yn) / r).round() as i64;
    let bottom = ((WEB_HALF - ys) / r).round() as i64;
    let h = (bottom - top) as usize;
    let wa = ((merc(lon_e, 0.0).0 - merc(west, 0.0).0) / r).round() as usize;
    let wb = ((merc(east, 0.0).0 - merc(lon_e, 0.0).0) / r).round() as usize;
    let mut blocks = Vec::new();
    for (i, (w, x0)) in [(wa, edge - wa as i64), (wb, edge)].into_iter().enumerate() {
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let p = px(i, x0 + x as i64, top + y as i64, edge);
                rgba[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&p);
            }
        }
        let ulx = x0 as f64 * r - WEB_HALF;
        let uly = WEB_HALF - top as f64 * r;
        let src = root.join(format!("src{i}.tif"));
        write_rgba_geotiff(&src, w, h, &rgba, [ulx, uly - h as f64 * r, ulx + w as f64 * r, uly]).unwrap();
        let name = format!("b{i}");
        let layout = Layout::new(root.join("blocks").join(&name), &name);
        std::fs::create_dir_all(layout.aoi_dir()).unwrap();
        gdal_cog(gdal, &src, &layout.cog_path("latest", "24k"));
        let b = if i == 0 { Bounds { west, south: lat_s, east: lon_e, north: lat_n } } else { Bounds { west: lon_e, south: lat_s, east, north: lat_n } };
        let mut sheets = BTreeMap::new();
        sheets.insert(i as u64 + 1, sheet(i as u64 + 1, b));
        let plan = Plan { fill_regions: Default::default(),
            aoi_name: name,
            created: "now".into(),
            sheets,
            sheet_band: BTreeMap::new(),
            layers: vec![PlannedLayer { epoch: "latest".into(), band: "24k".into(), publish: true, coverage: 1.0, aoi_coverage: 1.0, sheets: vec![i as u64 + 1], missing_cells: vec![] }],
        };
        blocks.push((layout, plan));
    }
    Setup { blocks }
}

/// (layer vrt, seams, spawn deltas, seconds)
#[allow(clippy::type_complexity)]
fn run(gdal: &Gdal, root: &Path, name: &str, s: &Setup, direct: bool) -> (PathBuf, Vec<Seam>, BTreeMap<String, (u64, f64)>, f64) {
    if direct {
        std::env::remove_var("HISTOPO_COMBINE_NO_DIRECT");
    } else {
        std::env::set_var("HISTOPO_COMBINE_NO_DIRECT", "1");
    }
    let out = Layout::new(root.join("out").join(name), name);
    let before = tool_stats();
    let t0 = Instant::now();
    let r = combine_layer_with(gdal, 2, 85, false, &out, "latest", "24k", &s.blocks).unwrap();
    let secs = t0.elapsed().as_secs_f64();
    let d = tool_stats_delta(&before, &tool_stats());
    let seams: Vec<Seam> = serde_json::from_str(&std::fs::read_to_string(out.report("seams_latest_24k")).unwrap()).unwrap();
    (PathBuf::from(r.vrt), seams, d, secs)
}

/// Plain 4-band (RGB + mask/alpha) GTiff window of `src`.
fn dump(gdal: &Gdal, src: &Path, dst: &Path, win: Option<[i64; 4]>, band4: &str) -> Vec<Vec<u8>> {
    let mut a: Vec<OsString> = ["-q", "-of", "GTiff", "-b", "1", "-b", "2", "-b", "3", "-b", band4].iter().map(Into::into).collect();
    if let Some(w) = win {
        a.push("-srcwin".into());
        a.extend(w.iter().map(|v| OsString::from(v.to_string())));
    }
    a.extend([src.as_os_str().to_owned(), dst.as_os_str().to_owned()]);
    gdal.run("gdal_translate", &a).unwrap();
    (1..=4).map(|b| read_band_u8(dst, b).unwrap().2).collect()
}

#[test]
fn cross_block_seams_direct_matches_gdal_fallback_and_spawns_nothing() {
    let Ok(gdal) = Gdal::detect() else { return };
    let dir = tempfile::tempdir().unwrap();
    let s = setup(&gdal, dir.path());

    // fallback first (also warms the OS cache for both), then direct, then direct again for timing
    let (vrt_old, seams_old, spawn_old, t_old) = run(&gdal, dir.path(), "old", &s, false);
    let (vrt_new, seams_new, spawn_new, t_new) = run(&gdal, dir.path(), "new", &s, true);
    let (_, _, _, t_old2) = run(&gdal, dir.path(), "old2", &s, false);
    let (_, _, _, t_new2) = run(&gdal, dir.path(), "new2", &s, true);
    eprintln!("spawns fallback: {spawn_old:?}");
    eprintln!("spawns direct:   {spawn_new:?}");
    eprintln!("combine seconds: fallback {t_old:.3} / {t_old2:.3}, direct {t_new:.3} / {t_new2:.3}");

    assert_eq!(seams_old.len(), 1, "one cross-block seam expected");
    assert_eq!(seams_new.len(), 1);
    let (so, sn) = (&seams_old[0], &seams_new[0]);
    eprintln!("fallback seam: {}", serde_json::to_string(so).unwrap());
    eprintln!("direct seam:   {}", serde_json::to_string(sn).unwrap());
    assert!(so.patch.is_some() && sn.patch.is_some(), "seam should have been repaired");
    assert_eq!((so.a, so.b, &so.orient, so.fixed_px, so.gap_rows), (sn.a, sn.b, &sn.orient, sn.fixed_px, sn.gap_rows));
    let close = |a: f64, b: f64, tol: f64| (a.is_nan() && b.is_nan()) || (a - b).abs() <= tol;
    assert!(close(so.line_offset_px, sn.line_offset_px, 0.5), "{} vs {}", so.line_offset_px, sn.line_offset_px);
    assert!(close(so.residue_before, sn.residue_before, 4.0) && close(so.residue_after, sn.residue_after, 4.0));
    assert!(close(so.color_step, sn.color_step, 4.0) && close(so.jog_px, sn.jog_px, 1.0));

    // zero GDAL spawns per seam on the direct path: only the per-layer locate/buildvrt calls
    for tool in ["gdal_translate", "gdaladdo", "gdalinfo"] {
        assert!(!spawn_new.contains_key(tool), "direct path spawned {tool}: {spawn_new:?}");
    }
    assert_eq!(spawn_new.get("gdalbuildvrt").map(|v| v.0), Some(2));
    assert!(spawn_old.get("gdal_translate").map_or(0, |v| v.0) >= 1);

    // patches: same georeferencing, identical mask, RGB within JPEG decode tolerance
    let (po, pn) = (PathBuf::from(so.patch.as_ref().unwrap()), PathBuf::from(sn.patch.as_ref().unwrap()));
    let (io, i_n) = (gdal.info_json(&po).unwrap(), gdal.info_json(&pn).unwrap());
    assert_eq!(io["size"], i_n["size"]);
    for k in 0..6 {
        assert!((io["geoTransform"][k].as_f64().unwrap() - i_n["geoTransform"][k].as_f64().unwrap()).abs() < 1e-6);
    }
    assert_eq!(i_n["bands"][0]["overviews"].as_array().unwrap().len(), 5);
    assert_eq!(i_n["bands"][0]["mask"]["overviews"].as_array().unwrap().len(), 5);
    let (a, b) = (dump(&gdal, &po, &dir.path().join("po.tif"), None, "mask"), dump(&gdal, &pn, &dir.path().join("pn.tif"), None, "mask"));
    assert_eq!(a[3], b[3], "patch masks differ");
    let mut maxd = 0i32;
    let mut sum = 0f64;
    let mut cnt = 0usize;
    let mut over4 = 0usize;
    for k in 0..3 {
        for i in 0..a[k].len() {
            if a[3][i] != 0 {
                let d = (a[k][i] as i32 - b[k][i] as i32).abs();
                maxd = maxd.max(d);
                sum += d as f64;
                over4 += (d > 4) as usize;
                cnt += 1;
            }
        }
    }
    eprintln!("patch RGB diff (fallback vs direct): mean {:.4} max {maxd}, {over4} of {cnt} samples differ by more than 4", sum / cnt as f64);
    // Residual JPEG re-encode differences between the patch writers only show on 1-px high-contrast edges.
    assert!(sum / (cnt as f64) < 1.0 && (over4 as f64) < 0.005 * cnt as f64, "patch pixels differ: mean {} over4 {over4}", sum / cnt as f64);

    // the final addalpha VRT over [COGs, patch] reproduces the patch wherever its mask is set
    let vi = gdal.info_json(&vrt_new).unwrap();
    assert_eq!(vi["bands"].as_array().unwrap().len(), 4);
    let (w, h) = (i_n["size"][0].as_i64().unwrap(), i_n["size"][1].as_i64().unwrap());
    let rx = vi["geoTransform"][1].as_f64().unwrap();
    let xoff = ((i_n["geoTransform"][0].as_f64().unwrap() - vi["geoTransform"][0].as_f64().unwrap()) / rx).round() as i64;
    let yoff = ((vi["geoTransform"][3].as_f64().unwrap() - i_n["geoTransform"][3].as_f64().unwrap()) / rx).round() as i64;
    let v = dump(&gdal, &vrt_new, &dir.path().join("v.tif"), Some([xoff, yoff, w, h]), "4");
    let mut bad = 0usize;
    for i in 0..(w * h) as usize {
        if b[3][i] != 0 {
            assert_eq!(v[3][i], 255);
            if (0..3).any(|k| v[k][i] != b[k][i]) {
                bad += 1;
            }
        }
    }
    assert_eq!(bad, 0, "VRT differs from patch where the patch mask is set");
    let _ = vrt_old;

    if let Some(d) = std::env::var_os("E2E_DUMP") {
        let d = PathBuf::from(d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("seams_direct.json"), serde_json::to_vec_pretty(&seams_new).unwrap()).unwrap();
    }
}

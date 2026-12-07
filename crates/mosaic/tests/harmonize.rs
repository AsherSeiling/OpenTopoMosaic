use histopo_core::geom::zoom_res;
use histopo_core::{ClippedSheet, Datum, FillRegion};
use histopo_mosaic::harmonize::{self, Field, HSheet};
use std::path::Path;

const WEB_HALF: f64 = 20037508.342789244;
const Z: u8 = 11;
const W: usize = 700;

/// A synthetic clipped sheet at global pixel (gx, gy): `paper` background, 3-px black ink lines
/// every 50 px, and a woodland-tinted block.
fn synth(dir: &Path, id: u64, gx: i64, gy: i64, paper: [u8; 3], wood: [u8; 3], fill: bool) -> ClippedSheet {
    let res = zoom_res(Z);
    let n = W * W;
    let mut bsq = vec![0u8; 4 * n];
    for y in 0..W {
        for x in 0..W {
            let i = y * W + x;
            let ink = x % 50 < 3 || y % 50 < 3;
            let in_wood = (150..450).contains(&x) && (150..450).contains(&y) && !ink;
            let c = if ink { [20, 20, 20] } else if in_wood { wood } else { paper };
            for ch in 0..3 {
                bsq[ch * n + i] = c[ch];
            }
            bsq[3 * n + i] = 255;
        }
    }
    let extent = [gx as f64 * res - WEB_HALF, WEB_HALF - (gy + W as i64) as f64 * res, (gx + W as i64) as f64 * res - WEB_HALF, WEB_HALF - gy as f64 * res];
    let path = dir.join(format!("{id}.tif"));
    histopo_core::raster::write_rgba_bsq_geotiff(&path, W, W, &bsq, extent).unwrap();
    ClippedSheet {
        scan_id: id,
        band: "24k".into(),
        path: path.display().to_string(),
        hash: format!("h{id}"),
        zoom: Z,
        res,
        native_res_3857: 74.3,
        file_datum: Datum::Nad27,
        extent,
        width: W as u32,
        height: W as u32,
        seconds: 0.0,
        raw_bytes: 0,
        pruned: false,
        color: None,
        distortion: None,
        qa_stats: None,
        grid: None,
        fill_region: fill.then(|| FillRegion { rects: vec![] }),
        georef: None,
    }
}

fn run(sheets: &[ClippedSheet], cap: f32) -> harmonize::Harmonized {
    harmonize::harmonize("e", "24k", sheets, 1.0, cap).unwrap()
}

fn after_stats(sheets: &[ClippedSheet], fields: &[Field]) -> harmonize::SeamStats {
    let hs: Vec<HSheet> = sheets.iter().map(HSheet::from_clipped).collect();
    harmonize::stats(&harmonize::measure(&hs, Some(fields)).unwrap())
}

fn px(cs: &ClippedSheet, f: &Field, x: usize, y: usize) -> [u8; 3] {
    let mut buf = histopo_core::raster::read_rgba_window_bsq(Path::new(&cs.path), x, y, 1, 1).unwrap();
    f.apply_bsq(&mut buf, x, y, 1, 1, W, W);
    [buf[0], buf[1], buf[2]]
}

#[test]
fn paper_offset_shrinks_and_white_ink_are_protected() {
    let d = tempfile::tempdir().unwrap();
    let a = synth(d.path(), 1, 1000, 1000, [255, 255, 255], [236, 245, 233], false);
    let b = synth(d.path(), 2, 1000 + W as i64, 1000, [246, 244, 238], [230, 240, 226], false);
    let sheets = [a, b];
    let hs: Vec<HSheet> = sheets.iter().map(HSheet::from_clipped).collect();
    let before = harmonize::stats(&harmonize::measure(&hs, None).unwrap());
    assert!(before.samples >= 2 && before.de_mean > 3.0, "{before:?}");
    let h = run(&sheets, 12.0);
    let after = after_stats(&sheets, &h.fields);
    assert!(after.de_mean < before.de_mean * 0.35, "before {before:?} after {after:?}");
    assert!(h.report.predicted_after.de_mean < before.de_mean * 0.35);
    // sheet a is white paper: unchanged exactly; ink stays; sheet b paper moves towards 255
    assert_eq!(px(&sheets[0], &h.fields[0], 125, 125), [255, 255, 255]);
    assert_eq!(px(&sheets[0], &h.fields[0], 100, 100), [20, 20, 20]); // ink (x % 50 = 0)
    assert_eq!(px(&sheets[1], &h.fields[1], 100, 100), [20, 20, 20]);
    let pb = px(&sheets[1], &h.fields[1], 125, 125);
    assert!(pb[0] > 246 && pb[2] > 238, "{pb:?}");
    assert_eq!(h.report.sheets.len(), 2);
}

#[test]
fn identity_when_sheets_already_match() {
    let d = tempfile::tempdir().unwrap();
    let a = synth(d.path(), 1, 1000, 1000, [255, 255, 255], [236, 245, 233], false);
    let b = synth(d.path(), 2, 1000 + W as i64, 1000, [255, 255, 255], [236, 245, 233], false);
    let h = run(&[a, b], 12.0);
    assert!(h.report.samples >= 2);
    assert!(h.fields.iter().all(Field::is_identity), "{:?}", h.fields);
    assert_eq!(h.report.sheets_adjusted, 0);
}

#[test]
fn corrections_are_capped() {
    let d = tempfile::tempdir().unwrap();
    let a = synth(d.path(), 1, 1000, 1000, [255, 255, 255], [236, 245, 233], false);
    let b = synth(d.path(), 2, 1000 + W as i64, 1000, [240, 238, 232], [200, 215, 185], false);
    let h = run(&[a, b], 8.0);
    assert!(h.fields.iter().all(|f| f.max_abs() <= 8.0 + 1e-3));
    assert!(h.fields[1].max_abs() > 4.0, "should still move towards the neighbour: {:?}", h.fields[1]);
}

#[test]
fn followers_adapt_primaries_do_not() {
    let d = tempfile::tempdir().unwrap();
    // two matching primaries (tinted paper) and a gap-fill sheet with a different tone
    let a = synth(d.path(), 1, 1000, 1000, [250, 250, 246], [230, 240, 226], false);
    let b = synth(d.path(), 2, 1000 + W as i64, 1000, [250, 250, 246], [230, 240, 226], false);
    let c = synth(d.path(), 3, 1000 + 2 * W as i64, 1000, [240, 243, 232], [222, 236, 218], true);
    let h = run(&[a, b, c], 12.0);
    assert!(h.fields[0].is_identity() && h.fields[1].is_identity(), "{:?} {:?}", h.fields[0], h.fields[1]);
    assert!(h.fields[2].max_abs() > 3.0, "{:?}", h.fields[2]);
    assert!(h.report.sheets[2].follower);
}

fn cfg_h(harmonize: bool) -> histopo_core::Config {
    serde_json::from_value(serde_json::json!({
        "work_dir": "/unused",
        "aoi": {"name": "t", "geoid": "47141"},
        "bands": [{"name": "24k", "scales": [24000]}],
        "epochs": [{"name": "latest", "rule": "latest"}],
        "mosaic": {"jpeg_quality": 90, "harmonize": harmonize}
    }))
    .unwrap()
}

#[test]
fn cog_is_harmonised_end_to_end() {
    let gdal = histopo_core::Gdal::detect().unwrap();
    let d = tempfile::tempdir().unwrap();
    let layout = histopo_core::Layout::new(d.path(), "t");
    let src = d.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let a = synth(&src, 1, 1000, 1000, [255, 255, 255], [236, 245, 233], false);
    let b = synth(&src, 2, 1000 + W as i64, 1000, [246, 244, 238], [230, 240, 226], false);
    let sheets = vec![a.clone(), b.clone()];
    let read = |cog: &Path, x: i64, y: i64| -> [u8; 3] {
        let v = histopo_mosaic::cog::read_rgba_window(cog, x, y, 1, 1).unwrap();
        [v[0], v[1], v[2]]
    };
    // COG pixel of a sheet-local pixel: sheet extent relative to the COG's (tile-snapped) extent
    histopo_mosaic::build_layer(&gdal, &cfg_h(false), &layout, "latest", "24k", &sheets).unwrap();
    let cog = layout.cog_path("latest", "24k");
    let (_, _, ext) = histopo_mosaic::cog::cog_extent(&cog).unwrap();
    let res = zoom_res(Z);
    let cog_off = ((b.extent[0] - ext[0]) / res).round() as i64;
    let off_y = ((ext[3] - b.extent[3]) / res).round() as i64;
    let plain_paper = read(&cog, cog_off + 125, off_y + 125);
    assert!(plain_paper.iter().zip([246, 244, 238]).all(|(a, b)| (*a as i32 - b).abs() <= 2), "{plain_paper:?}");
    let (_, cog2) = histopo_mosaic::build_layer(&gdal, &cfg_h(true), &layout, "latest", "24k", &sheets).unwrap();
    assert!(layout.report("harmonize_latest_24k").exists());
    let paper = read(&cog2, cog_off + 125, off_y + 125);
    assert!(paper[0] > plain_paper[0] + 1 && paper[2] > plain_paper[2] + 1, "{paper:?} vs {plain_paper:?}");
    let ink = read(&cog2, cog_off + 100, off_y + 100);
    assert!(ink.iter().all(|&v| v < 60), "{ink:?}"); // JPEG-ringing tolerant
    // sheet a stays white
    let off_a = cog_off - W as i64; // b sits one sheet width east of a
    assert!(read(&cog2, off_a + 125, off_y + 125).iter().all(|&v| v >= 254));
}

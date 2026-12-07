//! Cross-block colour harmonisation: synthetic blocks of two sheets each with a tone offset between blocks.
use histopo_core::geom::zoom_res;
use histopo_core::{ClippedSheet, Config, Datum, Gdal, Layout};
use histopo_mosaic::blockharm::{self, BlockField, BlockSpec};
use histopo_mosaic::harmonize::{self, Field, HSheet};
use std::path::Path;

const WEB_HALF: f64 = 20037508.342789244;
const Z: u8 = 11;
const W: usize = 700;

fn synth(dir: &Path, id: u64, gx: i64, gy: i64, paper: [u8; 3], wood: [u8; 3]) -> ClippedSheet {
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
        fill_region: None,
        georef: None,
    }
}

fn cfg(blocks: bool) -> Config {
    serde_json::from_value(serde_json::json!({
        "work_dir": "/unused",
        "aoi": {"name": "t", "geoid": "47141"},
        "bands": [{"name": "24k", "scales": [24000]}],
        "epochs": [{"name": "latest", "rule": "latest"}],
        "mosaic": {"jpeg_quality": 92, "harmonize": true, "harmonize_blocks": blocks}
    }))
    .unwrap()
}

const WHITE: [u8; 3] = [255, 255, 255];
const WOOD_A: [u8; 3] = [236, 245, 233];
const TINT: [u8; 3] = [246, 244, 238];
const WOOD_B: [u8; 3] = [230, 240, 226];

struct Fx {
    _d: tempfile::TempDir,
    root: std::path::PathBuf,
    a: (Layout, Vec<ClippedSheet>),
    b: (Layout, Vec<ClippedSheet>),
    c: (Layout, Vec<ClippedSheet>),
}

fn setup() -> Fx {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let w = W as i64;
    let a = vec![synth(&src, 1, 1000, 1000, WHITE, WOOD_A), synth(&src, 2, 1000 + w, 1000, WHITE, WOOD_A)];
    let b = vec![synth(&src, 3, 1000 + 2 * w, 1000, TINT, WOOD_B), synth(&src, 4, 1000 + 3 * w, 1000, TINT, WOOD_B)];
    // far away: no neighbour block
    let c = vec![synth(&src, 5, 30000, 30000, TINT, WOOD_B), synth(&src, 6, 30000 + w, 30000, TINT, WOOD_B)];
    let g = Gdal::detect().unwrap();
    let mut fx = Fx { _d: d, root: root.clone(), a: (Layout::new(&root, "blk_a"), a), b: (Layout::new(&root, "blk_b"), b), c: (Layout::new(&root, "blk_c"), c) };
    for (l, s) in [&fx.a, &fx.b, &fx.c] {
        histopo_mosaic::build_layer(&g, &cfg(true), l, "latest", "24k", s).unwrap();
        assert!(l.report("harmonize_latest_24k").exists());
    }
    fx.root = root;
    fx
}

fn specs(fx: &Fx, order: &[char]) -> Vec<BlockSpec> {
    order
        .iter()
        .map(|c| {
            let (l, s) = match c {
                'a' => &fx.a,
                'b' => &fx.b,
                _ => &fx.c,
            };
            BlockSpec { name: l.aoi_name.clone(), layout: l.clone(), sheets: s.clone() }
        })
        .collect()
}

fn cog_px(cog: &Path, gx: i64, gy: i64) -> [u8; 3] {
    let (_, _, ext) = histopo_mosaic::cog::cog_extent(cog).unwrap();
    let res = zoom_res(Z);
    let ox = ((ext[0] + WEB_HALF) / res).round() as i64;
    let oy = ((WEB_HALF - ext[3]) / res).round() as i64;
    let v = histopo_mosaic::cog::read_rgba_window(cog, gx - ox, gy - oy, 1, 1).unwrap();
    [v[0], v[1], v[2]]
}

fn step(fx: &Fx) -> i32 {
    // last paper pixel of block A's east sheet vs first paper pixel of block B's west sheet (local y=125, x%50=25)
    let (gy, ga, gb) = (1000 + 125, 1000 + 2 * W as i64 - 25, 1000 + 2 * W as i64 + 25);
    let pa = cog_px(&fx.a.0.cog_path("latest", "24k"), ga, gy);
    let pb = cog_px(&fx.b.0.cog_path("latest", "24k"), gb, gy);
    (0..3).map(|c| (pa[c] as i32 - pb[c] as i32).abs()).sum()
}

fn cross_stats(fx: &Fx, fields_of: impl Fn(&Layout, &[ClippedSheet]) -> Vec<Field>) -> harmonize::SeamStats {
    let mut hs: Vec<HSheet> = vec![];
    let mut fs: Vec<Field> = vec![];
    for (l, s) in [&fx.a, &fx.b] {
        hs.extend(s.iter().map(HSheet::from_clipped));
        fs.extend(fields_of(l, s));
    }
    let all = harmonize::measure(&hs, Some(&fs)).unwrap();
    // cross-block pair only: sheets 2 (block a) and 3 (block b)
    let cross: Vec<_> = all.into_iter().filter(|s| (s.a == 2 && s.b == 3) || (s.a == 3 && s.b == 2)).collect();
    harmonize::stats(&cross)
}

#[test]
fn boundary_step_shrinks_deterministically_and_is_cheap_on_rerun() {
    let fx = setup();
    let g = Gdal::detect().unwrap();
    let c = cfg(true);
    let out1 = Layout::new(&fx.root, "combined1");
    let step_before = step(&fx);
    assert!(step_before >= 20, "synthetic step too small: {step_before}");

    let r = blockharm::harmonize_blocks_layer(&c, &out1, "latest", "24k", &specs(&fx, &['a', 'b', 'c'])).unwrap();
    assert_eq!(r.status, "solved");
    assert!(r.boundaries == 1 && r.samples >= 2, "{r:?}");
    assert!(r.predicted_after.de_mean < r.before.de_mean * 0.5, "{r:?}");
    let digests = |fx: &Fx| -> Vec<Option<String>> {
        [&fx.a.0, &fx.b.0, &fx.c.0].iter().map(|l| std::fs::read_to_string(blockharm::block_field_path(l, "latest", "24k")).ok().map(|t| serde_json::from_str::<BlockField>(&t).unwrap().digest)).collect()
    };
    let d1 = digests(&fx);
    assert!(d1[1].is_some(), "block b must get a field");
    assert!(d1[2].is_none(), "isolated block c keeps no field (within-block results unchanged)");

    // measured on the corrected pixels: the cross-block seam shrinks substantially
    let before = cross_stats(&fx, |_, s| vec![Field::identity(); s.len()]);
    let after = cross_stats(&fx, |l, s| {
        let bf = blockharm::load_block_field(&c, l, "latest", "24k", s);
        s.iter().map(|cs| bf.as_ref().map_or_else(Field::identity, |b| b.compose(&Field::identity(), &HSheet::from_clipped(cs)))).collect()
    });
    assert!(after.de_mean < before.de_mean * 0.5, "before {before:?} after {after:?}");

    // determinism: other block order + fresh output dir -> identical fields
    let out2 = Layout::new(&fx.root, "combined2");
    let r2 = blockharm::harmonize_blocks_layer(&c, &out2, "latest", "24k", &specs(&fx, &['c', 'b', 'a'])).unwrap();
    assert_eq!(r2.status, "solved");
    assert_eq!(d1, digests(&fx));
    assert_eq!(r.input_hash, r2.input_hash);

    // rerun with unchanged inputs does no measuring
    let r3 = blockharm::harmonize_blocks_layer(&c, &out1, "latest", "24k", &specs(&fx, &['b', 'a', 'c'])).unwrap();
    assert_eq!(r3.status, "up_to_date");
    assert!(blockharm::blocks_report_path(&out1, "latest", "24k").exists());

    // re-compose blocks from the lossless clipped sheets; white paper stays white, ink stays dark, step shrinks
    for (l, s) in [&fx.a, &fx.b, &fx.c] {
        let before_hash: Option<String> = std::fs::read_to_string(format!("{}.json", l.cog_path("latest", "24k").display())).ok();
        histopo_mosaic::build_layer(&g, &c, l, "latest", "24k", s).unwrap();
        let after_hash = std::fs::read_to_string(format!("{}.json", l.cog_path("latest", "24k").display())).ok();
        if l.aoi_name == "blk_b" {
            assert_ne!(before_hash, after_hash);
        } else {
            // white block a cannot move (paper 255 is protected) and isolated block c has no neighbour
            assert_eq!(before_hash, after_hash, "block without a field must keep its layer hash");
        }
    }
    let step_after = step(&fx);
    eprintln!("boundary step (sum |dRGB|) {step_before} -> {step_after}; dE76 mean {:.2} -> {:.2}", before.de_mean, after.de_mean);
    assert!(step_after * 2 <= step_before, "step {step_before} -> {step_after}");
    let pa = cog_px(&fx.a.0.cog_path("latest", "24k"), 1000 + 2 * W as i64 - 25, 1000 + 125);
    assert!(pa.iter().all(|&v| v >= 254), "white paper must stay white: {pa:?}");
    let ink = cog_px(&fx.b.0.cog_path("latest", "24k"), 1000 + 2 * W as i64 + 100, 1000 + 100);
    assert!(ink.iter().all(|&v| v < 60), "{ink:?}");

    // switching it off reverts the layer (field ignored)
    let off = cfg(false);
    assert!(blockharm::load_block_field(&off, &fx.b.0, "latest", "24k", &fx.b.1).is_none());
}

#[test]
fn stale_field_is_ignored_and_anchor_blocks_do_not_move() {
    let fx = setup();
    let c = cfg(true);
    let out = Layout::new(&fx.root, "combined3");
    blockharm::harmonize_blocks_layer(&c, &out, "latest", "24k", &specs(&fx, &['a', 'b'])).unwrap();
    assert!(blockharm::load_block_field(&c, &fx.b.0, "latest", "24k", &fx.b.1).is_some());
    // a changed sheet set invalidates the stored field
    let mut changed = fx.b.1.clone();
    changed[0].hash = "other".into();
    assert!(blockharm::load_block_field(&c, &fx.b.0, "latest", "24k", &changed).is_none());
    // block A without a pass-1 report is an anchor: it never gets a field, B still converges onto it
    std::fs::remove_file(fx.a.0.report("harmonize_latest_24k")).unwrap();
    let out2 = Layout::new(&fx.root, "combined4");
    let r = blockharm::harmonize_blocks_layer(&c, &out2, "latest", "24k", &specs(&fx, &['b', 'a'])).unwrap();
    let a = r.blocks.iter().find(|b| b.name == "blk_a").unwrap();
    assert_eq!((a.status.as_str(), a.digest.as_str()), ("anchor", "id"));
    assert!(blockharm::load_block_field(&c, &fx.b.0, "latest", "24k", &fx.b.1).is_some());
}

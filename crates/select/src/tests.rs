use super::*;
use histopo_core::{Bounds, Config};

fn cfg(policy: &str) -> Config {
    serde_json::from_value(serde_json::json!({
        "work_dir": "/tmp/x",
        "decade_policy": policy,
        "aoi": {"name": "t", "geoid": "1"},
        "bands": [
            {"name": "100k", "scales": [100000]},
            {"name": "24k", "scales": [24000]}
        ],
        "epochs": [
            {"name": "latest", "rule": "latest"},
            {"name": "earliest", "rule": "earliest"},
            {"name": "1950s", "rule": "decade", "decade": 1950}
        ]
    }))
    .unwrap()
}

fn aoi() -> aoi::Aoi {
    let gj = r#"{"type":"Feature","geometry":{"type":"Polygon","coordinates":
        [[[-85.0,36.0],[-84.9,36.0],[-84.9,36.1],[-85.0,36.1],[-85.0,36.0]]]},"properties":{}}"#;
    aoi::from_geojson_str(gj, "t", "1").unwrap()
}

/// Cell index 0..4 of a 2x2 grid (0.05 deg cells) over the AOI.
fn cell(i: usize) -> Bounds {
    let w = -85.0 + 0.05 * (i % 2) as f64;
    let s = 36.0 + 0.05 * (i / 2) as f64;
    Bounds { west: w, south: s, east: w + 0.05, north: s + 0.05 }
}

fn sheet(id: u64, c: usize, date: Option<i32>) -> Sheet {
    Sheet {
        scan_id: id,
        map_name: format!("m{id}"),
        state: "TN".into(),
        scale: 24000,
        bounds: cell(c),
        date_on_map: date,
        imprint_year: None,
        datum: "NAD27".into(),
        projection: "Polyconic".into(),
        print_release: "Standard".into(),
        publishers: String::new(),
        grid_size: String::new(),
        geotiff_url: format!("http://x/{id}.tif"),
        variations: String::new(),
    }
}

fn ids(plan: &Plan, epoch: &str, band: &str) -> Vec<u64> {
    plan.layer(epoch, band).unwrap().sheets.clone()
}

/// Cell 0: 1946,1955,1982; cell 1: 1946,1982; cell 2: 1955; cell 3: 1982.
fn grid() -> Vec<Sheet> {
    vec![
        sheet(1, 0, Some(1946)),
        sheet(2, 0, Some(1955)),
        sheet(3, 0, Some(1982)),
        sheet(4, 1, Some(1946)),
        sheet(5, 1, Some(1982)),
        sheet(6, 2, Some(1955)),
        sheet(7, 3, Some(1982)),
    ]
}

#[test]
fn geojson_fixture_bbox() {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/aoi_putnam.geojson");
    let a = aoi::from_geojson_str(&std::fs::read_to_string(p).unwrap(), "putnam", "47141").unwrap();
    assert!((a.bbox.west - -85.8093).abs() < 1e-3);
    assert!((a.bbox.south - 35.9785).abs() < 1e-3);
    assert!((a.bbox.east - -85.1002).abs() < 1e-3);
    assert!((a.bbox.north - 36.3051).abs() < 1e-3);
}

#[test]
fn latest_earliest_and_order() {
    let (plan, rep) = build_plan(&cfg("strict"), &aoi(), &grid(), &Overrides::default()).unwrap();
    // latest: 3 (c0), 5 (c1), 6 (c2), 7 (c3); date asc, newest on top
    assert_eq!(ids(&plan, "latest", "24k"), vec![6, 3, 5, 7]);
    // earliest: 1 (1946), 4 (1946), 6 (1955), 7 (1982); preference order, oldest on top
    // (1 and 4 tie on date; the lower scan_id is preferred).
    assert_eq!(ids(&plan, "earliest", "24k"), vec![7, 6, 4, 1]);
    let l = plan.layer("latest", "24k").unwrap();
    assert!(l.publish && (l.coverage - 1.0).abs() < 1e-9 && (l.aoi_coverage - 1.0).abs() < 1e-9);
    assert!(rep.aoi_points > 1000);
    // all (epoch, band) combos, epochs outer, bands inner
    assert_eq!(plan.layers.len(), 6);
    assert_eq!((plan.layers[0].epoch.as_str(), plan.layers[0].band.as_str()), ("latest", "100k"));
    assert_eq!(plan.layers[1].band, "24k");
    // empty band: no sheets, unpublished
    let e = plan.layer("latest", "100k").unwrap();
    assert!(!e.publish && e.sheets.is_empty());
    assert_eq!(rep.layers[0].reason, "no sheets");
    assert!(!plan.sheets.contains_key(&2));
    assert_eq!(plan.sheet_band[&3], "24k");
}

#[test]
fn decade_strict_vs_partial() {
    let (plan, rep) = build_plan(&cfg("strict"), &aoi(), &grid(), &Overrides::default()).unwrap();
    let l = plan.layer("1950s", "24k").unwrap();
    assert_eq!(l.sheets, vec![2, 6]);
    assert!(!l.publish);
    assert!(l.coverage < 1.0 && (l.coverage - 0.5).abs() < 0.05);
    assert_eq!(l.missing_cells.len(), 2);
    assert!(l.missing_cells.contains(&cell(1).cell_key()));
    assert!(l.missing_cells.contains(&cell(3).cell_key()));
    assert!(rep.layers.iter().any(|c| c.epoch == "1950s" && c.reason.starts_with("strict")));
    assert!(!plan.sheets.contains_key(&2));

    let (plan, _) = build_plan(&cfg("partial"), &aoi(), &grid(), &Overrides::default()).unwrap();
    assert!(plan.layer("1950s", "24k").unwrap().publish);
    assert!(plan.sheets.contains_key(&2) && plan.sheets.contains_key(&6));
}

#[test]
fn tie_breaks() {
    let mut a = sheet(10, 0, Some(1955));
    a.print_release = "Advance".into();
    let b = sheet(11, 0, Some(1955));
    let (p, _) = build_plan(&cfg("partial"), &aoi(), &[a.clone(), b.clone()], &Overrides::default()).unwrap();
    assert_eq!(ids(&p, "latest", "24k"), vec![11]);
    assert_eq!(ids(&p, "earliest", "24k"), vec![11]);

    let mut c = sheet(20, 0, Some(1955));
    c.imprint_year = Some(1960);
    let mut d = sheet(21, 0, Some(1955));
    d.imprint_year = Some(1970);
    let e = sheet(22, 0, Some(1955)); // None imprint
    let (p, _) = build_plan(&cfg("partial"), &aoi(), &[c, d, e], &Overrides::default()).unwrap();
    assert_eq!(ids(&p, "latest", "24k"), vec![21]);
    assert_eq!(ids(&p, "earliest", "24k"), vec![22]); // None treated as date_on_map (1955)
}

#[test]
fn blacklist_and_force() {
    let o = Overrides { blacklist: vec![3], ..Default::default() };
    let (p, rep) = build_plan(&cfg("partial"), &aoi(), &grid(), &o).unwrap();
    assert!(ids(&p, "latest", "24k").contains(&2));
    assert!(!ids(&p, "latest", "24k").contains(&3));
    assert!(rep.excluded.iter().any(|x| x.scan_id == 3));

    let o: Overrides = serde_json::from_value(
        serde_json::json!({"force_edition": [{"epoch": "latest", "scan_id": 1}]}),
    )
    .unwrap();
    let (p, _) = build_plan(&cfg("partial"), &aoi(), &grid(), &o).unwrap();
    let l = ids(&p, "latest", "24k");
    assert!(l.contains(&1) && !l.contains(&3) && !l.contains(&2));
    // other epochs unaffected
    assert!(ids(&p, "earliest", "24k").contains(&1));
}

#[test]
fn excluded_and_ignored() {
    let mut nodate = sheet(30, 0, None);
    nodate.geotiff_url = "http://x/30.tif".into();
    let mut odd = sheet(31, 1, Some(1950));
    odd.scale = 63360; // in no band
    let mut nourl = sheet(32, 2, Some(1950));
    nourl.geotiff_url.clear();
    let (p, rep) =
        build_plan(&cfg("partial"), &aoi(), &[nodate, odd, nourl], &Overrides::default()).unwrap();
    assert!(rep.excluded.iter().any(|x| x.scan_id == 30 && x.reason == "no date_on_map"));
    assert!(!rep.excluded.iter().any(|x| x.scan_id == 31));
    assert!(rep.excluded.iter().any(|x| x.scan_id == 32));
    assert!(p.layers.iter().all(|l| l.sheets.is_empty()));
}

#[test]
fn edition_rule_filters_year_and_imprint() {
    let mut s_1954_1954 = sheet(50, 0, Some(1954));
    s_1954_1954.imprint_year = Some(1954);
    let mut s_1954_1983 = sheet(51, 0, Some(1954));
    s_1954_1983.imprint_year = Some(1983);
    let mut s_1966_1983 = sheet(52, 1, Some(1966));
    s_1966_1983.imprint_year = Some(1983);

    let c: Config = serde_json::from_value(serde_json::json!({
        "work_dir": "/tmp/x",
        "aoi": {"name": "t", "geoid": "1"},
        "bands": [{"name": "24k", "scales": [24000]}],
        "epochs": [
            {"name": "y1954_imp1983", "rule": "edition", "year": 1954, "imprint": 1983},
            {"name": "y1954_all", "rule": "edition", "year": 1954},
            {"name": "imp1983_all", "rule": "edition", "imprint": 1983}
        ]
    }))
    .unwrap();
    c.validate().unwrap();
    let (p, _) = build_plan(&c, &aoi(), &[s_1954_1954, s_1954_1983, s_1966_1983], &Overrides::default()).unwrap();
    assert_eq!(ids(&p, "y1954_imp1983", "24k"), vec![51]);
    assert!(p.layer("y1954_imp1983", "24k").unwrap().publish);
    assert_eq!(ids(&p, "y1954_all", "24k"), vec![51]); // latest tie-break prefers higher imprint (1983 > 1954)
    assert_eq!(ids(&p, "imp1983_all", "24k"), vec![51, 52]);
}

#[test]
fn touching_sheet_not_eligible() {
    let mut t = sheet(40, 0, Some(1950));
    t.bounds = Bounds { west: -84.9, south: 36.0, east: -84.85, north: 36.05 }; // shares an edge
    let mut far = sheet(41, 0, Some(1950));
    far.bounds = Bounds { west: -80.0, south: 30.0, east: -79.9, north: 30.1 };
    let (p, rep) = build_plan(&cfg("partial"), &aoi(), &[t, far], &Overrides::default()).unwrap();
    assert!(p.layers.iter().all(|l| l.sheets.is_empty()));
    assert!(rep.excluded.is_empty());
}

#[test]
fn bands_are_independent() {
    let mut big = sheet(50, 0, Some(1990));
    big.scale = 100000;
    big.bounds = Bounds { west: -85.1, south: 35.9, east: -84.8, north: 36.2 };
    let mut v = grid();
    v.push(big);
    let (p, rep) = build_plan(&cfg("strict"), &aoi(), &v, &Overrides::default()).unwrap();
    assert_eq!(ids(&p, "latest", "100k"), vec![50]);
    assert_eq!(ids(&p, "latest", "24k").len(), 4);
    let c = rep.layers.iter().find(|c| c.epoch == "latest" && c.band == "100k").unwrap();
    assert!((c.aoi_coverage - 1.0).abs() < 1e-9 && (c.available_coverage - 1.0).abs() < 1e-9);
}

#[test]
#[ignore = "network"]
fn fetch_putnam_aoi() {
    let mut c = cfg("strict");
    c.aoi.geoid = "47141".into();
    let d = tempfile::tempdir().unwrap();
    let layout = histopo_core::Layout::new(d.path(), "t");
    let a = aoi::load_or_fetch(&c, &layout).unwrap();
    assert!(a.bbox.west < -85.0);
    assert!(layout.aoi_geojson().exists());
    aoi::load_or_fetch(&c, &layout).unwrap();
}

/// One band mixing grids: a big 1982 sheet over the whole AOI plus small 1890s sheets on
/// half of it (like 30'x60' vs 30'x30' in 100k). Earliest must show the 1890s sheets on top and
/// keep the 1982 sheet only for the rest; latest must use only the 1982 sheet.
#[test]
fn mixed_grids_choose_per_point() {
    let mut big = sheet(10, 0, Some(1982));
    big.bounds = Bounds { west: -85.0, south: 36.0, east: -84.9, north: 36.1 };
    let mut a = sheet(11, 0, Some(1892));
    a.bounds = Bounds { west: -85.0, south: 36.0, east: -84.95, north: 36.1 };
    let (plan, _) = build_plan(&cfg("strict"), &aoi(), &[big, a], &Overrides::default()).unwrap();
    assert_eq!(ids(&plan, "earliest", "24k"), vec![10, 11]);
    assert_eq!(ids(&plan, "latest", "24k"), vec![10]);
    let l = plan.layer("earliest", "24k").unwrap();
    assert!((l.coverage - 1.0).abs() < 1e-9);
}

#[test]
fn band_grid_size_filter() {
    let mut c = cfg("strict");
    c.bands[1].grid_sizes = vec!["7.5 X 7.5 Minute".into()];
    let mut a = sheet(1, 0, Some(1990));
    a.grid_size = "7.5 X 15 Minute".into();
    let mut b = sheet(2, 0, Some(1980));
    b.grid_size = "7.5 X 7.5 Minute".into();
    let (plan, _) = build_plan(&c, &aoi(), &[a, b], &Overrides::default()).unwrap();
    assert_eq!(ids(&plan, "latest", "24k"), vec![2]);
}

#[test]
fn orthophoto_editions_are_never_selected() {
    // Kyles Ford: newest edition is a 1976 orthophotoquad (aerial photo), older one a topo.
    let mut topo = sheet(30, 0, Some(1946));
    topo.variations = "Woodland".into();
    let mut photo = sheet(31, 0, Some(1976));
    photo.variations = "ShadedRelief,OrthophotoQuad".into();
    let (p, rep) = build_plan(&cfg("partial"), &aoi(), &[topo, photo], &Overrides::default()).unwrap();
    assert_eq!(ids(&p, "latest", "24k"), vec![30]);
    assert!(rep.excluded.iter().any(|e| e.scan_id == 31 && e.reason.contains("OrthophotoQuad")));
}

#[test]
fn series_takes_latest_in_window_else_nearest() {
    let mut c = cfg("strict");
    c.epochs = vec![serde_json::from_value(serde_json::json!({"name": "series", "rule": "series", "from": 1950, "to": 1959})).unwrap()];
    let mut g = grid();
    // cell 2 gets a later 1950s reprint of the same series: the latest version wins
    let mut r = sheet(8, 2, Some(1958));
    r.imprint_year = Some(1975);
    g.push(r);
    let (plan, _) = build_plan(&c, &aoi(), &g, &Overrides::default()).unwrap();
    let l = plan.layer("series", "24k").unwrap();
    // c0: 1955 (in window, not the 1982 latest); c1: 1946 (4 yrs from window) beats 1982 (23);
    // c2: 1958; c3: only 1982 (nearest available). Full coverage, published.
    let mut got = l.sheets.clone();
    got.sort();
    assert_eq!(got, vec![2, 4, 7, 8]);
    assert!(l.publish && (l.coverage - 1.0).abs() < 1e-9);
}

#[test]
fn series_requires_window() {
    let toml = "work_dir = \"/tmp/x\"\n[aoi]\nname = \"t\"\ngeoid = \"1\"\n[[bands]]\nname = \"24k\"\nscales = [24000]\n[[epochs]]\nname = \"s\"\nrule = \"series\"\n";
    let c: histopo_core::Config = toml::from_str(toml).unwrap();
    assert!(c.validate().is_err());
}

#[test]
fn unregistered_urls_skipped_and_fallback_fills_holes() {
    let mut c = cfg("strict");
    c.bands = vec![serde_json::from_value(serde_json::json!({
        "name": "24k",
        "scales": [24000],
        "fallback_scales": [62500],
        "fallback_grid_sizes": ["15 X 15 Minute"]
    })).unwrap()];
    c.epochs = vec![serde_json::from_value(serde_json::json!({"name": "latest", "rule": "latest"})).unwrap()];

    // cell 0..2 valid 24k, cell 2 has "Unregistered" 24k, cell 3 has OrthophotoQuad-only 24k,
    // plus one 62.5k 15' sheet covering the whole 2x2 AOI.
    let mut unreg = sheet(10, 2, Some(1981));
    unreg.geotiff_url = "Unregistered".into();
    let mut ortho = sheet(11, 3, Some(1977));
    ortho.variations = "OrthophotoQuad".into();
    let mut fb = sheet(99, 0, Some(1956));
    fb.scale = 62500;
    fb.grid_size = "15 X 15 Minute".into();
    fb.bounds = Bounds { west: -85.0, south: 36.0, east: -84.9, north: 36.1 };

    let input = vec![sheet(1, 0, Some(1980)), sheet(2, 1, Some(1980)), unreg, ortho, fb];
    let (plan, rep) = build_plan(&c, &aoi(), &input, &Overrides::default()).unwrap();
    assert!(rep.excluded.iter().any(|e| e.scan_id == 10 && e.reason.contains("Unregistered")));
    let l = plan.layer("latest", "24k").unwrap();
    // 62.5k fallback appears FIRST (drawn underneath primary 24k sheets 1 and 2) and yields 100% AOI coverage!
    assert_eq!(l.sheets[0], 99);
    assert!(l.sheets.contains(&1) && l.sheets.contains(&2));
    assert!(!l.sheets.contains(&10) && !l.sheets.contains(&11));
    assert!((l.aoi_coverage - 1.0).abs() < 1e-6);
}

#[test]
fn nearest_prefers_closest_base_or_rev_with_base_priority_and_bias() {
    // cell 0: photorevised 1975 (base 1953) vs base 1974 -> photorevised 1975 is closer (0 vs 1)
    let mut rev_1975 = sheet(10, 0, Some(1953));
    rev_1975.imprint_year = Some(1975);
    let base_1974 = sheet(11, 0, Some(1974));

    // cell 1: equal distance 0 at 1975: base 1975 strictly beats photorevised 1975
    let mut base_1975 = sheet(20, 1, Some(1975));
    base_1975.imprint_year = Some(1978);
    let mut rev_also_1975 = sheet(21, 1, Some(1956));
    rev_also_1975.imprint_year = Some(1975);

    // cell 2: symmetric 3-yr split around 1975 (1972 vs 1978)
    let older_1972 = sheet(30, 2, Some(1972));
    let newer_1978 = sheet(31, 2, Some(1978));

    // cell 3: closer newer (1976, +1) vs older (1968, -7); strict older bias (-1.0) prefers 1968,
    // soft older bias (-0.5, 2x penalty on after -> +1*2=2 vs 7) still picks closest 1976.
    let older_1968 = sheet(40, 3, Some(1968));
    let newer_1976 = sheet(41, 3, Some(1976));

    let all = vec![rev_1975, base_1974, base_1975, rev_also_1975, older_1972, newer_1978, older_1968, newer_1976];

    // Neutral (bias = 0.0)
    let mut c = cfg("strict");
    c.epochs = vec![serde_json::from_value(serde_json::json!({"name": "n1975", "rule": "nearest", "year": 1975, "bias": 0.0})).unwrap()];
    let (p_mid, _) = build_plan(&c, &aoi(), &all, &Overrides::default()).unwrap();
    let mut g_mid = p_mid.layer("n1975", "24k").unwrap().sheets.clone();
    g_mid.sort();
    assert_eq!(g_mid, vec![10, 20, 31, 41]);

    // Soft older bias (-0.5): equal-dist cell 2 flips to 1972 (30), cell 3 still picks close 1976 (41)
    c.epochs = vec![serde_json::from_value(serde_json::json!({"name": "n1975", "rule": "nearest", "year": 1975, "bias": -0.5})).unwrap()];
    let (p_old, _) = build_plan(&c, &aoi(), &all, &Overrides::default()).unwrap();
    let mut g_old = p_old.layer("n1975", "24k").unwrap().sheets.clone();
    g_old.sort();
    assert_eq!(g_old, vec![10, 20, 30, 41]);

    // Strict older bias (-1.0): cell 3 prefers pre-1975 (40) over 1976 (41)
    c.epochs = vec![serde_json::from_value(serde_json::json!({"name": "n1975", "rule": "nearest", "year": 1975, "bias": -1.0})).unwrap()];
    let (p_strict_old, _) = build_plan(&c, &aoi(), &all, &Overrides::default()).unwrap();
    let mut g_sold = p_strict_old.layer("n1975", "24k").unwrap().sheets.clone();
    g_sold.sort();
    assert_eq!(g_sold, vec![10, 20, 30, 40]);

    // Soft newer bias (+0.5): equal-dist cell 2 picks 1978 (31)
    c.epochs = vec![serde_json::from_value(serde_json::json!({"name": "n1975", "rule": "nearest", "year": 1975, "bias": 0.5})).unwrap()];
    let (p_new, _) = build_plan(&c, &aoi(), &all, &Overrides::default()).unwrap();
    let mut g_new = p_new.layer("n1975", "24k").unwrap().sheets.clone();
    g_new.sort();
    assert_eq!(g_new, vec![10, 20, 31, 41]);
}

#[test]
fn nearest_requires_valid_year_and_bias() {
    let base = "work_dir = \"/tmp/x\"\n[aoi]\nname = \"t\"\ngeoid = \"1\"\n[[bands]]\nname = \"24k\"\nscales = [24000]\n";
    let no_year: histopo_core::Config = toml::from_str(&format!("{base}[[epochs]]\nname = \"n\"\nrule = \"nearest\"\n")).unwrap();
    assert!(no_year.validate().is_err());

    let bad_bias: histopo_core::Config = toml::from_str(&format!("{base}[[epochs]]\nname = \"n\"\nrule = \"nearest\"\nyear = 1975\nbias = 1.5\n")).unwrap();
    assert!(bad_bias.validate().is_err());

    let ok: histopo_core::Config = toml::from_str(&format!("{base}[[epochs]]\nname = \"n\"\nrule = \"distribution\"\nyear = 1975\nbias = -0.4\n")).unwrap();
    ok.validate().unwrap();
}

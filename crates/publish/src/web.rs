//! Static web viewer & edition spatial index exporter (`editions.geojson`, `editions.fgb`,
//! `manifest.json`, and standalone `index.html`).

use anyhow::{Context, Result};
use histopo_core::{geom, Config, Gdal, Layout, Plan};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const VIEWER_HTML: &str = include_str!("web_viewer.html");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebLayerInfo {
    pub epoch: String,
    pub band: String,
    pub label: String,
    pub years: Vec<i32>,
    pub imprints: Vec<i32>,
    pub sheets: usize,
    pub bbox: [f64; 4],
    pub raster: Option<String>,
    pub pmtiles: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebExportReport {
    pub aoi: String,
    pub dir: String,
    pub index_html: String,
    pub geojson: String,
    pub flatgeobuf: String,
    pub manifest: String,
    pub features: usize,
    pub layers: Vec<WebLayerInfo>,
    pub bbox: [f64; 4],
}

fn rel_asset_path(out_dir: &Path, asset: &Path) -> Option<String> {
    if !asset.is_file() {
        return None;
    }
    let name = asset.file_name()?.to_string_lossy().to_string();
    if asset.parent() == Some(out_dir) {
        Some(name)
    } else if out_dir.parent() == asset.parent() {
        Some(format!("../{name}"))
    } else {
        Some(name)
    }
}

/// Export an interactive web edition explorer (`index.html`, `manifest.json`, `editions.geojson`,
/// and spatially-indexed `editions.fgb` in EPSG:4326) for every published layer in `plan`.
pub fn export_web(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan, out_dir: &Path) -> Result<WebExportReport> {
    std::fs::create_dir_all(out_dir).with_context(|| format!("creating web dir {}", out_dir.display()))?;
    let scratch = layout.scratch_dir();
    std::fs::create_dir_all(&scratch)?;
    let gpkg = scratch.join("web_editions.gpkg");
    let _ = std::fs::remove_file(&gpkg);

    let mut target_layers: Vec<_> = plan.layers.iter().filter(|l| l.publish).collect();
    if target_layers.is_empty() {
        target_layers = plan.layers.iter().collect();
    }

    let mut groups: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
    let mut layer_infos = Vec::new();
    let mut global_bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut feat_count = 0usize;

    for l in target_layers {
        let cog = layout.cog_path(&l.epoch, &l.band);
        let vrt = layout.aoi_dir().join(format!("histopo_{}_{}_{}.vrt", l.epoch, l.band, layout.aoi_name));
        let pm = layout.aoi_dir().join(format!("histopo_{}_{}_{}.pmtiles", l.epoch, l.band, layout.aoi_name));
        let raster_rel = rel_asset_path(out_dir, &cog).or_else(|| rel_asset_path(out_dir, &vrt));
        let pmtiles_rel = rel_asset_path(out_dir, &pm);

        let mut years = BTreeSet::new();
        let mut imprints = BTreeSet::new();
        let mut l_bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut sheet_count = 0usize;

        for id in &l.sheets {
            let Some(s) = plan.sheets.get(id) else { continue };
            let Some(epsg) = s.catalog_datum().geographic_epsg() else { continue };
            sheet_count += 1;
            if let Some(y) = s.date_on_map {
                years.insert(y);
            }
            if let Some(imp) = s.imprint_year {
                imprints.insert(imp);
            }
            let b = &s.bounds;
            for (dst, src) in [(l_bbox.as_mut_slice(), b), (global_bbox.as_mut_slice(), b)] {
                dst[0] = dst[0].min(src.west);
                dst[1] = dst[1].min(src.south);
                dst[2] = dst[2].max(src.east);
                dst[3] = dst[3].max(src.north);
            }
            feat_count += 1;
            groups.entry(epsg).or_default().push(json!({
                "type": "Feature",
                "geometry": { "type": "Polygon", "coordinates": [geom::densified_ring(b, 25)] },
                "properties": {
                    "scan_id": s.scan_id,
                    "name": s.map_name,
                    "state": s.state,
                    "year": s.date_on_map,
                    "imprint": s.imprint_year,
                    "epoch": l.epoch,
                    "band": l.band,
                    "scale": s.scale,
                    "west": b.west,
                    "south": b.south,
                    "east": b.east,
                    "north": b.north,
                    "pmtiles": pmtiles_rel,
                    "raster": raster_rel,
                    "url": s.geotiff_url,
                }
            }));
        }

        if sheet_count > 0 {
            layer_infos.push(WebLayerInfo {
                epoch: l.epoch.clone(),
                band: l.band.clone(),
                label: format!("{} ({})", l.epoch, l.band),
                years: years.into_iter().collect(),
                imprints: imprints.into_iter().collect(),
                sheets: sheet_count,
                bbox: l_bbox,
                raster: raster_rel,
                pmtiles: pmtiles_rel,
            });
        }
    }

    anyhow::ensure!(feat_count > 0, "no published sheets with valid georeferencing to export");

    let geojson_path = out_dir.join("editions.geojson");
    let fgb_path = out_dir.join("editions.fgb");
    let manifest_path = out_dir.join("manifest.json");
    let html_path = out_dir.join("index.html");
    for p in [&geojson_path, &fgb_path] {
        let _ = std::fs::remove_file(p);
    }

    let mut first = true;
    for (epsg, feats) in groups.into_iter().filter(|(_, v)| !v.is_empty()) {
        let src = scratch.join(format!("web_editions_{epsg}.geojson"));
        let fc = json!({
            "type": "FeatureCollection",
            "crs": { "type": "name", "properties": { "name": format!("EPSG:{epsg}") } },
            "features": feats
        });
        std::fs::write(&src, serde_json::to_vec(&fc)?)?;
        let mut args: Vec<String> = vec!["-f".into(), "GPKG".into()];
        if !first {
            args.extend(["-update".into(), "-append".into()]);
        }
        args.extend(["-s_srs", &format!("EPSG:{epsg}"), "-t_srs", "EPSG:4326", "-nln", "editions", "-nlt", "POLYGON"].map(String::from));
        args.push(gpkg.display().to_string());
        args.push(src.display().to_string());
        gdal.run("ogr2ogr", &args).with_context(|| format!("web editions EPSG:{epsg} -> GPKG"))?;
        let _ = std::fs::remove_file(&src);
        first = false;
    }

    gdal.run(
        "ogr2ogr",
        &["-f", "GeoJSON", &geojson_path.display().to_string(), &gpkg.display().to_string(), "editions"],
    )
    .context("writing editions.geojson")?;

    gdal.run(
        "ogr2ogr",
        &["-f", "FlatGeobuf", &fgb_path.display().to_string(), &gpkg.display().to_string(), "editions"],
    )
    .context("writing editions.fgb")?;

    let _ = std::fs::remove_file(&gpkg);

    let manifest = json!({
        "aoi": cfg.aoi.name,
        "center": [(global_bbox[0] + global_bbox[2]) / 2.0, (global_bbox[1] + global_bbox[3]) / 2.0],
        "bbox": global_bbox,
        "index": {
            "geojson": "editions.geojson",
            "flatgeobuf": "editions.fgb"
        },
        "layers": layer_infos,
    });
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)?;
    std::fs::write(&html_path, VIEWER_HTML)?;

    Ok(WebExportReport {
        aoi: cfg.aoi.name.clone(),
        dir: out_dir.display().to_string(),
        index_html: html_path.display().to_string(),
        geojson: geojson_path.display().to_string(),
        flatgeobuf: fgb_path.display().to_string(),
        manifest: manifest_path.display().to_string(),
        features: feat_count,
        layers: layer_infos,
        bbox: global_bbox,
    })
}

/// Export a web viewer + spatial index from either `<aoi>/plan.json` or merged `<aoi>/shapefiles/frames.shp.zip`.
pub fn export_web_from_layout(gdal: &Gdal, cfg: &Config, layout: &Layout, out_dir: &Path) -> Result<WebExportReport> {
    if layout.plan_json().is_file() {
        let plan: Plan = histopo_core::report::read_json(&layout.plan_json())?;
        return export_web(gdal, cfg, layout, &plan, out_dir);
    }
    let frames_zip = layout.aoi_dir().join("shapefiles").join("frames.shp.zip");
    anyhow::ensure!(frames_zip.is_file(), "neither {} nor {} exists", layout.plan_json().display(), frames_zip.display());

    std::fs::create_dir_all(out_dir).with_context(|| format!("creating web dir {}", out_dir.display()))?;
    let geojson_path = out_dir.join("editions.geojson");
    let fgb_path = out_dir.join("editions.fgb");
    let manifest_path = out_dir.join("manifest.json");
    let html_path = out_dir.join("index.html");
    for p in [&geojson_path, &fgb_path] {
        let _ = std::fs::remove_file(p);
    }

    let vsi_src = format!("/vsizip/{}", frames_zip.display());
    gdal.run(
        "ogr2ogr",
        &["-q", "-f", "GeoJSON", "-t_srs", "EPSG:4326", &geojson_path.display().to_string(), &vsi_src],
    )
    .context("converting frames.shp.zip -> editions.geojson")?;

    let mut fc: Value = serde_json::from_slice(&std::fs::read(&geojson_path)?)?;
    let feats = fc["features"].as_array_mut().ok_or_else(|| anyhow::anyhow!("invalid GeoJSON features"))?;
    let mut global_bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    struct Acc {
        epoch: String,
        band: String,
        years: BTreeSet<i32>,
        imprints: BTreeSet<i32>,
        sheets: usize,
        bbox: [f64; 4],
    }
    let mut by_key: BTreeMap<(String, String), Acc> = BTreeMap::new();
    let mut feat_count = 0usize;

    for f in feats.iter_mut() {
        let mut fb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        fn walk_coords(v: &Value, fb: &mut [f64; 4]) {
            if let Some(a) = v.as_array() {
                if a.len() >= 2 && a[0].is_number() && a[1].is_number() {
                    let (x, y) = (a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0));
                    fb[0] = fb[0].min(x);
                    fb[1] = fb[1].min(y);
                    fb[2] = fb[2].max(x);
                    fb[3] = fb[3].max(y);
                } else {
                    for c in a {
                        walk_coords(c, fb);
                    }
                }
            }
        }
        walk_coords(&f["geometry"]["coordinates"], &mut fb);
        let p = &mut f["properties"];
        let epoch = p["epoch"].as_str().unwrap_or("latest").to_string();
        let band = p["band"].as_str().unwrap_or("24k").to_string();
        let yr = p["year"].as_i64().map(|v| v as i32);
        let imp = p["imprint"].as_i64().map(|v| v as i32);
        let pm = layout.aoi_dir().join(format!("histopo_{epoch}_{band}_{}.pmtiles", layout.aoi_name));
        let vrt = layout.aoi_dir().join(format!("histopo_{epoch}_{band}_{}.vrt", layout.aoi_name));
        let cog = layout.cog_path(&epoch, &band);
        let pm_rel = rel_asset_path(out_dir, &pm);
        let ras_rel = rel_asset_path(out_dir, &cog).or_else(|| rel_asset_path(out_dir, &vrt));
        if let Some(obj) = p.as_object_mut() {
            obj.insert("west".into(), json!(fb[0]));
            obj.insert("south".into(), json!(fb[1]));
            obj.insert("east".into(), json!(fb[2]));
            obj.insert("north".into(), json!(fb[3]));
            obj.insert("pmtiles".into(), json!(pm_rel));
            obj.insert("raster".into(), json!(ras_rel));
        }
        for i in 0..2 {
            global_bbox[i] = global_bbox[i].min(fb[i]);
            global_bbox[i + 2] = global_bbox[i + 2].max(fb[i + 2]);
        }
        let ent = by_key.entry((epoch.clone(), band.clone())).or_insert_with(|| Acc {
            epoch,
            band,
            years: BTreeSet::new(),
            imprints: BTreeSet::new(),
            sheets: 0,
            bbox: [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
        });
        ent.sheets += 1;
        if let Some(y) = yr {
            ent.years.insert(y);
        }
        if let Some(im) = imp {
            ent.imprints.insert(im);
        }
        for i in 0..2 {
            ent.bbox[i] = ent.bbox[i].min(fb[i]);
            ent.bbox[i + 2] = ent.bbox[i + 2].max(fb[i + 2]);
        }
        feat_count += 1;
    }

    std::fs::write(&geojson_path, serde_json::to_vec(&fc)?)?;
    gdal.run(
        "ogr2ogr",
        &["-q", "-f", "FlatGeobuf", &fgb_path.display().to_string(), &geojson_path.display().to_string()],
    )
    .context("converting editions.geojson -> editions.fgb")?;

    let mut layer_infos = Vec::new();
    for acc in by_key.into_values() {
        let pm = layout.aoi_dir().join(format!("histopo_{}_{}_{}.pmtiles", acc.epoch, acc.band, layout.aoi_name));
        let vrt = layout.aoi_dir().join(format!("histopo_{}_{}_{}.vrt", acc.epoch, acc.band, layout.aoi_name));
        let cog = layout.cog_path(&acc.epoch, &acc.band);
        layer_infos.push(WebLayerInfo {
            epoch: acc.epoch.clone(),
            band: acc.band.clone(),
            label: format!("{} ({})", acc.epoch, acc.band),
            years: acc.years.into_iter().collect(),
            imprints: acc.imprints.into_iter().collect(),
            sheets: acc.sheets,
            bbox: acc.bbox,
            raster: rel_asset_path(out_dir, &cog).or_else(|| rel_asset_path(out_dir, &vrt)),
            pmtiles: rel_asset_path(out_dir, &pm),
        });
    }

    let manifest = json!({
        "aoi": cfg.aoi.name,
        "center": [(global_bbox[0] + global_bbox[2]) / 2.0, (global_bbox[1] + global_bbox[3]) / 2.0],
        "bbox": global_bbox,
        "index": { "geojson": "editions.geojson", "flatgeobuf": "editions.fgb" },
        "layers": layer_infos,
    });
    std::fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)?;
    std::fs::write(&html_path, VIEWER_HTML)?;

    Ok(WebExportReport {
        aoi: cfg.aoi.name.clone(),
        dir: out_dir.display().to_string(),
        index_html: html_path.display().to_string(),
        geojson: geojson_path.display().to_string(),
        flatgeobuf: fgb_path.display().to_string(),
        manifest: manifest_path.display().to_string(),
        features: feat_count,
        layers: layer_infos,
        bbox: global_bbox,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use histopo_core::{Bounds, PlannedLayer, Sheet};
    use std::collections::BTreeMap;

    #[test]
    fn exports_web_bundle_geojson_fgb_and_html() {
        let gdal = Gdal::detect().expect("gdal");
        let td = tempfile::tempdir().unwrap();
        let cfg: Config = serde_json::from_value(json!({
            "work_dir": td.path(),
            "aoi": { "name": "webtest", "geoid": "1" },
            "bands": [{ "name": "24k", "scales": [24000] }],
            "epochs": [{ "name": "y1954_imp1983", "rule": "edition", "year": 1954, "imprint": 1983 }]
        }))
        .unwrap();
        let layout = Layout::from_config(&cfg);
        let mut sheets = BTreeMap::new();
        sheets.insert(
            101,
            Sheet {
                scan_id: 101,
                map_name: "Cookeville".into(),
                state: "Tennessee".into(),
                scale: 24000,
                bounds: Bounds { west: -85.625, south: 36.125, east: -85.5, north: 36.25 },
                date_on_map: Some(1954),
                imprint_year: Some(1983),
                datum: "NAD27".into(),
                projection: "Polyconic".into(),
                print_release: "Standard".into(),
                publishers: "USGS".into(),
                grid_size: "7.5 X 7.5 Minute".into(),
                geotiff_url: "https://example.com/101.tif".into(),
                variations: "Woodland".into(),
            },
        );
        let mut sheet_band = BTreeMap::new();
        sheet_band.insert(101, "24k".into());
        let plan = Plan {
            aoi_name: "webtest".into(),
            created: "2026-12-01T00:00:00Z".into(),
            sheets,
            sheet_band,
            layers: vec![PlannedLayer {
                epoch: "y1954_imp1983".into(),
                band: "24k".into(),
                coverage: 1.0,
                aoi_coverage: 1.0,
                publish: true,
                sheets: vec![101],
                missing_cells: vec![],
            }],
        };

        let out_dir = layout.aoi_dir().join("web");
        let rep = export_web(&gdal, &cfg, &layout, &plan, &out_dir).unwrap();
        assert_eq!(rep.features, 1);
        assert!(Path::new(&rep.index_html).is_file());
        assert!(Path::new(&rep.geojson).is_file());
        assert!(Path::new(&rep.flatgeobuf).is_file());
        assert!(Path::new(&rep.manifest).is_file());

        let gj: Value = serde_json::from_str(&std::fs::read_to_string(&rep.geojson).unwrap()).unwrap();
        let props = &gj["features"][0]["properties"];
        assert_eq!(props["epoch"], "y1954_imp1983");
        assert_eq!(props["year"], 1954);
        assert_eq!(props["imprint"], 1983);
    }
}

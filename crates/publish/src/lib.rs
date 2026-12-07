//! histopo-publish: footprints GeoPackage + QGIS project (.qgs) for the published COGs.
//! See docs/specs/publish.md.

use anyhow::{bail, Context, Result};
use histopo_core::{geom, Config, Gdal, Layout, Plan, Quarantine};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

pub mod shapes;
pub mod web;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishedLayer {
    pub epoch: String,
    pub band: String,
    pub path: String,
    pub visible_below: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishReport {
    pub qgs: String,
    pub footprints: String,
    pub layers: Vec<PublishedLayer>,
    /// "epoch/band" planned+published but COG missing.
    pub missing: Vec<String>,
    pub footprint_features: usize,
}

const FOOTPRINT_LAYER: &str = "footprints";

// ---------------------------------------------------------------------------
// Footprints
// ---------------------------------------------------------------------------

/// Write `layout.footprints_gpkg()` (layer "footprints", EPSG:3857), one polygon per plan sheet.
pub fn write_footprints(gdal: &Gdal, layout: &Layout, plan: &Plan) -> Result<usize> {
    write_footprints_with_extent(gdal, layout, plan).map(|(n, _)| n)
}

/// As [`write_footprints`], also returning the EPSG:3857 extent `[xmin, ymin, xmax, ymax]` of all
/// footprint vertices (computed from the reprojected coordinates, no `ogrinfo` needed).
pub fn write_footprints_with_extent(gdal: &Gdal, layout: &Layout, plan: &Plan) -> Result<(usize, Option<[f64; 4]>)> {
    let quarantine = Quarantine::load(layout);
    let scratch = layout.scratch_dir();
    std::fs::create_dir_all(&scratch)?;
    let dst = layout.footprints_gpkg();
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    for ext in ["", "-wal", "-shm"] {
        let p = format!("{}{}", dst.display(), ext);
        let _ = std::fs::remove_file(p);
    }

    // epochs per sheet (published layers only)
    let mut sheet_epochs: BTreeMap<u64, BTreeSet<&str>> = BTreeMap::new();
    for l in plan.layers.iter().filter(|l| l.publish) {
        for id in &l.sheets {
            sheet_epochs.entry(*id).or_default().insert(l.epoch.as_str());
        }
    }

    // group sheets by datum EPSG
    let mut groups: BTreeMap<u32, Vec<serde_json::Value>> = BTreeMap::new();
    for (id, s) in &plan.sheets {
        let datum = s.catalog_datum();
        let Some(epsg) = datum.geographic_epsg() else {
            tracing::warn!("sheet {id}: unsupported datum {:?}, no footprint", s.datum);
            continue;
        };
        let ring = geom::densified_ring(&s.bounds, 25);
        let epochs = sheet_epochs.get(id).map(|e| e.iter().copied().collect::<Vec<_>>().join(",")).unwrap_or_default();
        let band = plan.sheet_band.get(id).cloned().unwrap_or_default();
        groups.entry(epsg).or_default().push(serde_json::json!({
            "type": "Feature",
            "properties": {
                "scan_id": id,
                "map_name": s.map_name,
                "edition": s.date_on_map,
                "imprint": s.imprint_year,
                "scale": s.scale,
                "band": band,
                "epochs": epochs,
                "quarantined": if quarantine.contains(*id) { 1 } else { 0 },
                "geotiff_url": s.geotiff_url,
            },
            "geometry": { "type": "Polygon", "coordinates": [ring] },
        }));
    }

    let total: usize = groups.values().map(Vec::len).sum();
    // One gdaltransform per datum group (none for groups already in 3857), then ONE ogr2ogr.
    let (mut features, extent) = reproject_groups(gdal, groups, 3857)?;
    // No features (e.g. every sheet unsupported / nothing planned): ogr2ogr cannot infer a schema
    // from an empty collection ("scan_id" not recognised), so write one placeholder feature and
    // filter it out with `WHERE scan_id >= 0`. The layer keeps the full schema with zero rows.
    let empty = features.is_empty();
    if empty {
        features.push(serde_json::json!({
            "type": "Feature",
            "properties": { "scan_id": -1, "map_name": "", "edition": 0, "imprint": 0, "scale": 0, "band": "", "epochs": "", "quarantined": 0, "geotiff_url": "" },
            "geometry": { "type": "Polygon", "coordinates": [[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]] },
        }));
    }
    let fc = serde_json::json!({ "type": "FeatureCollection", "features": features });
    let src = scratch.join(format!("{FOOTPRINT_LAYER}.geojson"));
    std::fs::write(&src, serde_json::to_vec(&fc)?)?;
    let sql = format!(
        "SELECT CAST(scan_id AS bigint) AS scan_id, CAST(map_name AS character(254)) AS map_name, \
         CAST(edition AS integer) AS edition, CAST(imprint AS integer) AS imprint, \
         CAST(scale AS integer) AS scale, CAST(band AS character(32)) AS band, \
         CAST(epochs AS character(254)) AS epochs, CAST(quarantined AS integer) AS quarantined, \
         CAST(geotiff_url AS character(254)) AS geotiff_url FROM \"{FOOTPRINT_LAYER}\"{}",
        if empty { " WHERE scan_id >= 0" } else { "" }
    );
    let mut args: Vec<String> = vec!["-f".into(), "GPKG".into()];
    args.extend(["-a_srs", "EPSG:3857", "-nln", FOOTPRINT_LAYER, "-dialect", "OGRSQL", "-sql", &sql].map(String::from));
    args.push(dst.display().to_string());
    args.push(src.display().to_string());
    gdal.run("ogr2ogr", &args).context("writing footprints")?;
    let _ = std::fs::remove_file(&src);
    Ok((total, extent))
}

fn collect_geom_coords(v: &serde_json::Value, out: &mut Vec<[f64; 2]>) {
    if let Some(a) = v.as_array() {
        if a.len() >= 2 && a[0].is_number() && a[1].is_number() {
            out.push([a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0)]);
        } else {
            a.iter().for_each(|x| collect_geom_coords(x, out));
        }
    }
}

fn replace_geom_coords(v: &mut serde_json::Value, it: &mut std::slice::Iter<'_, [f64; 2]>) {
    if let Some(a) = v.as_array_mut() {
        if a.len() >= 2 && a[0].is_number() && a[1].is_number() {
            if let Some(p) = it.next() {
                a[0] = serde_json::json!(p[0]);
                a[1] = serde_json::json!(p[1]);
            }
        } else {
            a.iter_mut().for_each(|x| replace_geom_coords(x, it));
        }
    }
}

/// Reproject every feature geometry of `groups` (keyed by source EPSG) to `EPSG:<dst_epsg>` with one
/// `gdaltransform` process per non-identical source CRS, returning the features (group order, then
/// feature order) plus the `[xmin, ymin, xmax, ymax]` of all output vertices. Output FeatureCollections
/// carry no `crs` member: the caller assigns the CRS (`-a_srs`) when converting.
pub(crate) fn reproject_groups(gdal: &Gdal, groups: BTreeMap<u32, Vec<serde_json::Value>>, dst_epsg: u32) -> Result<(Vec<serde_json::Value>, Option<[f64; 4]>)> {
    let dst = format!("EPSG:{dst_epsg}");
    let mut out = Vec::new();
    let mut ext = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for (epsg, mut feats) in groups {
        let mut pts = Vec::new();
        for f in &feats {
            collect_geom_coords(&f["geometry"]["coordinates"], &mut pts);
        }
        let t = geom::transform_points(gdal, &format!("EPSG:{epsg}"), &dst, &pts).with_context(|| format!("reprojecting EPSG:{epsg} -> {dst}"))?;
        for p in &t {
            ext = [ext[0].min(p[0]), ext[1].min(p[1]), ext[2].max(p[0]), ext[3].max(p[1])];
        }
        let mut it = t.iter();
        for f in feats.iter_mut() {
            replace_geom_coords(&mut f["geometry"]["coordinates"], &mut it);
        }
        out.extend(feats);
    }
    Ok((out, ext[0].is_finite().then_some(ext)))
}

// ---------------------------------------------------------------------------
// QGS rendering
// ---------------------------------------------------------------------------

fn esc(s: &str) -> String {
    quick_xml::escape::escape(s).into_owned()
}

const WKT_3857: &str = r#"PROJCRS["WGS 84 / Pseudo-Mercator",BASEGEOGCRS["WGS 84",ENSEMBLE["World Geodetic System 1984 ensemble",MEMBER["World Geodetic System 1984 (Transit)"],MEMBER["World Geodetic System 1984 (G730)"],MEMBER["World Geodetic System 1984 (G873)"],MEMBER["World Geodetic System 1984 (G1150)"],MEMBER["World Geodetic System 1984 (G1674)"],MEMBER["World Geodetic System 1984 (G1762)"],MEMBER["World Geodetic System 1984 (G2139)"],ELLIPSOID["WGS 84",6378137,298.257223563,LENGTHUNIT["metre",1]],ENSEMBLEACCURACY[2.0]],ID["EPSG",4326]],CONVERSION["Popular Visualisation Pseudo-Mercator",METHOD["Popular Visualisation Pseudo Mercator",ID["EPSG",1024]],PARAMETER["Latitude of natural origin",0,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8801]],PARAMETER["Longitude of natural origin",0,ANGLEUNIT["degree",0.0174532925199433],ID["EPSG",8802]],PARAMETER["False easting",0,LENGTHUNIT["metre",1],ID["EPSG",8806]],PARAMETER["False northing",0,LENGTHUNIT["metre",1],ID["EPSG",8807]]],CS[Cartesian,2],AXIS["easting (X)",east,ORDER[1],LENGTHUNIT["metre",1]],AXIS["northing (Y)",north,ORDER[2],LENGTHUNIT["metre",1]],USAGE[SCOPE["Web mapping and visualisation."],AREA["World between 85.06deg S and 85.06deg N."],BBOX[-85.06,-180,85.06,180]],ID["EPSG",3857]]"#;
const PROJ4_3857: &str = "+proj=merc +a=6378137 +b=6378137 +lat_ts=0 +lon_0=0 +x_0=0 +y_0=0 +k=1 +units=m +nadgrids=@null +wktext +no_defs";

/// `<spatialrefsys>` element (indent = leading spaces) for EPSG:3857.
fn srs_xml(tag: &str) -> String {
    format!(
        "<{tag}><spatialrefsys nativeFormat=\"Wkt\"><wkt>{}</wkt><proj4>{}</proj4><srsid>3857</srsid><srid>3857</srid>\
         <authid>EPSG:3857</authid><description>WGS 84 / Pseudo-Mercator</description><projectionacronym>merc</projectionacronym>\
         <ellipsoidacronym>EPSG:7030</ellipsoidacronym><geographicflag>false</geographicflag></spatialrefsys></{tag}>",
        esc(WKT_3857),
        esc(PROJ4_3857)
    )
}

fn layer_id(epoch: &str, band: &str) -> String {
    let clean: String = format!("histopo_{epoch}_{band}").chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    clean
}

fn osm_source(url: &str) -> String {
    let enc = url.replace('{', "%7B").replace('}', "%7D");
    format!("type=xyz&url={enc}&zmax=19&zmin=0")
}

struct TreeLayer {
    id: String,
    name: String,
    provider: &'static str,
    source: String,
    checked: bool,
}

fn tree_layer_xml(t: &TreeLayer) -> String {
    format!(
        "<layer-tree-layer id=\"{}\" name=\"{}\" providerKey=\"{}\" source=\"{}\" checked=\"{}\" expanded=\"0\" legend_exp=\"\" patch_size=\"-1,-1\" legend_split_behavior=\"0\"><customproperties><Option/></customproperties></layer-tree-layer>",
        esc(&t.id),
        esc(&t.name),
        t.provider,
        esc(&t.source),
        if t.checked { "Qt::Checked" } else { "Qt::Unchecked" }
    )
}

fn raster_maplayer_xml(id: &str, name: &str, provider: &str, source: &str, scale: Option<u32>, rgb: bool) -> String {
    let (flag, min) = match scale {
        Some(s) => ("1", s.to_string()),
        None => ("0", "100000000".to_string()),
    };
    let renderer = if rgb {
        "<rasterrenderer type=\"multibandcolor\" opacity=\"1\" alphaBand=\"-1\" redBand=\"1\" greenBand=\"2\" blueBand=\"3\" nodataColor=\"\">\
         <rasterTransparency/><minMaxOrigin><limits>None</limits><extent>WholeRaster</extent><statAccuracy>Estimated</statAccuracy>\
         <cumulativeCutLower>0.02</cumulativeCutLower><cumulativeCutUpper>0.98</cumulativeCutUpper><stdDevFactor>2</stdDevFactor></minMaxOrigin>\
         <redContrastEnhancement><minValue>0</minValue><maxValue>255</maxValue><algorithm>NoEnhancement</algorithm></redContrastEnhancement>\
         <greenContrastEnhancement><minValue>0</minValue><maxValue>255</maxValue><algorithm>NoEnhancement</algorithm></greenContrastEnhancement>\
         <blueContrastEnhancement><minValue>0</minValue><maxValue>255</maxValue><algorithm>NoEnhancement</algorithm></blueContrastEnhancement>\
         </rasterrenderer>"
    } else {
        "<rasterrenderer type=\"singlebandcolordata\" opacity=\"1\" alphaBand=\"-1\" band=\"1\" nodataColor=\"\"><rasterTransparency/>\
         <minMaxOrigin><limits>None</limits><extent>WholeRaster</extent><statAccuracy>Estimated</statAccuracy><cumulativeCutLower>0.02</cumulativeCutLower><cumulativeCutUpper>0.98</cumulativeCutUpper><stdDevFactor>2</stdDevFactor></minMaxOrigin></rasterrenderer>"
    };
    format!(
        "<maplayer type=\"raster\" autoRefreshEnabled=\"0\" autoRefreshTime=\"0\" hasScaleBasedVisibilityFlag=\"{flag}\" minScale=\"{min}\" maxScale=\"0\" refreshOnNotifyEnabled=\"0\" refreshOnNotifyMessage=\"\">\
         <id>{id}</id><datasource>{ds}</datasource><layername>{name}</layername>{srs}<provider>{prov}</provider>\
         <noData><noDataList bandNo=\"1\" useSrcNoData=\"0\"/></noData>\
         <pipe><provider><resampling enabled=\"true\" maxOversampling=\"2\" zoomedInResamplingMethod=\"cubic\" zoomedOutResamplingMethod=\"average\"/></provider>\
         {renderer}<brightnesscontrast brightness=\"0\" contrast=\"0\" gamma=\"1\"/><huesaturation colorizeOn=\"0\" colorizeRed=\"255\" colorizeGreen=\"128\" colorizeBlue=\"128\" colorizeStrength=\"100\" grayscaleMode=\"0\" invertColors=\"0\" saturation=\"0\"/>\
         <rasterresampler zoomedInResampler=\"cubic\" zoomedOutResampler=\"bilinear\" maxOversampling=\"2\"/></pipe>\
         <blendMode>0</blendMode></maplayer>",
        id = esc(id),
        ds = esc(source),
        name = esc(name),
        srs = srs_xml("srs"),
        prov = provider,
    )
}

fn footprints_maplayer_xml(id: &str, source: &str) -> String {
    format!(
        "<maplayer type=\"vector\" geometry=\"Polygon\" autoRefreshEnabled=\"0\" autoRefreshTime=\"0\" hasScaleBasedVisibilityFlag=\"0\" minScale=\"100000000\" maxScale=\"0\" labelsEnabled=\"0\" readOnly=\"0\" simplifyDrawingHints=\"1\">\
         <id>{id}</id><datasource>{ds}</datasource><layername>Footprints</layername>{srs}<provider encoding=\"UTF-8\">ogr</provider>\
         <geometryType>Polygon</geometryType>\
         <renderer-v2 type=\"singleSymbol\" symbollevels=\"0\" enableorderby=\"0\" forceraster=\"0\" referencescale=\"-1\">\
         <symbols><symbol type=\"fill\" name=\"0\" alpha=\"1\" clip_to_extent=\"1\" force_rhr=\"0\" frame_rate=\"10\" is_animated=\"0\">\
         <data_defined_properties><Option type=\"Map\"><Option name=\"name\" value=\"\" type=\"QString\"/><Option name=\"properties\"/><Option name=\"type\" value=\"collection\" type=\"QString\"/></Option></data_defined_properties>\
         <layer class=\"SimpleFill\" enabled=\"1\" pass=\"0\" locked=\"0\"><Option type=\"Map\">\
         <Option name=\"border_width_map_unit_scale\" value=\"3x:0,0,0,0,0,0\" type=\"QString\"/>\
         <Option name=\"color\" value=\"255,0,0,0\" type=\"QString\"/>\
         <Option name=\"joinstyle\" value=\"bevel\" type=\"QString\"/>\
         <Option name=\"offset\" value=\"0,0\" type=\"QString\"/>\
         <Option name=\"offset_unit\" value=\"MM\" type=\"QString\"/>\
         <Option name=\"outline_color\" value=\"255,0,0,255\" type=\"QString\"/>\
         <Option name=\"outline_style\" value=\"solid\" type=\"QString\"/>\
         <Option name=\"outline_width\" value=\"0.4\" type=\"QString\"/>\
         <Option name=\"outline_width_unit\" value=\"MM\" type=\"QString\"/>\
         <Option name=\"style\" value=\"no\" type=\"QString\"/>\
         </Option></layer></symbol></symbols></renderer-v2>\
         <blendMode>0</blendMode><featureBlendMode>0</featureBlendMode><layerOpacity>1</layerOpacity></maplayer>",
        id = esc(id),
        ds = esc(source),
        srs = srs_xml("srs"),
    )
}

/// Pure: render the .qgs XML text.
pub fn render_qgs(cfg: &Config, layout: &Layout, layers: &[PublishedLayer], aoi_extent_3857: [f64; 4]) -> String {
    let fp_id = "histopo_footprints".to_string();
    let fp_source = format!("{}|layername={FOOTPRINT_LAYER}", layout.footprints_gpkg().display());
    let osm_id = "histopo_osm".to_string();
    let osm_src = osm_source(&cfg.publish.osm_xyz_url);

    let band_idx = |b: &str| cfg.bands.iter().position(|x| x.name == b).unwrap_or(0);

    let mut tree = String::new();
    let mut maplayers = String::new();
    let mut order: Vec<String> = Vec::new();

    // 1. footprints
    tree.push_str(&tree_layer_xml(&TreeLayer { id: fp_id.clone(), name: "Footprints".into(), provider: "ogr", source: fp_source.clone(), checked: false }));
    maplayers.push_str(&footprints_maplayer_xml(&fp_id, &fp_source));
    order.push(fp_id.clone());

    // 2. epoch groups
    for (ei, epoch) in cfg.epochs.iter().enumerate() {
        let mut ls: Vec<&PublishedLayer> = layers.iter().filter(|l| l.epoch == epoch.name).collect();
        if ls.is_empty() {
            continue;
        }
        // fine at top: reverse config order (config is coarse -> fine)
        ls.sort_by_key(|l| std::cmp::Reverse(band_idx(&l.band)));
        let checked = if ei == 0 { "Qt::Checked" } else { "Qt::Unchecked" };
        let _ = write!(
            tree,
            "<layer-tree-group name=\"{}\" checked=\"{checked}\" expanded=\"{}\"><customproperties><Option/></customproperties>",
            esc(&epoch.name),
            if ei == 0 { 1 } else { 0 }
        );
        for l in ls {
            let id = layer_id(&l.epoch, &l.band);
            let name = format!("{} {}", l.epoch, l.band);
            tree.push_str(&tree_layer_xml(&TreeLayer { id: id.clone(), name: name.clone(), provider: "gdal", source: l.path.clone(), checked: true }));
            maplayers.push_str(&raster_maplayer_xml(&id, &name, "gdal", &l.path, l.visible_below, true));
            order.push(id);
        }
        tree.push_str("</layer-tree-group>");
    }

    // 3. OSM
    tree.push_str(&tree_layer_xml(&TreeLayer { id: osm_id.clone(), name: "OpenStreetMap".into(), provider: "wms", source: osm_src.clone(), checked: true }));
    maplayers.push_str(&raster_maplayer_xml(&osm_id, "OpenStreetMap", "wms", &osm_src, None, false));
    order.push(osm_id.clone());

    // canvas extent padded 5%
    let [x0, y0, x1, y1] = aoi_extent_3857;
    let (px, py) = ((x1 - x0) * 0.05, (y1 - y0) * 0.05);
    let (cx0, cy0, cx1, cy1) = (x0 - px, y0 - py, x1 + px, y1 + py);

    let mut out = String::new();
    out.push_str("<!DOCTYPE qgis PUBLIC 'http://mrcc.com/qgis.dtd' 'SYSTEM'>\n");
    let _ = writeln!(out, "<qgis projectname=\"{}\" version=\"3.40.0-Bratislava\">", esc(&format!("histopo {}", cfg.aoi.name)));
    let _ = writeln!(out, "<title>{}</title>", esc(&format!("histopo {}", cfg.aoi.name)));
    let _ = writeln!(out, "{}", srs_xml("projectCrs"));
    let _ = writeln!(out, "<layer-tree-group><customproperties><Option/></customproperties>{tree}<custom-order enabled=\"0\"/></layer-tree-group>");
    out.push_str("<snapping-settings enabled=\"0\" type=\"1\" unit=\"1\" mode=\"2\" tolerance=\"12\" intersection-snapping=\"0\"/>\n");
    let _ = writeln!(
        out,
        "<mapcanvas name=\"theMapCanvas\" annotationsVisible=\"1\"><units>meters</units><extent><xmin>{cx0}</xmin><ymin>{cy0}</ymin><xmax>{cx1}</xmax><ymax>{cy1}</ymax></extent><rotation>0</rotation>{}<rendermaptile>0</rendermaptile></mapcanvas>",
        srs_xml("destinationsrs")
    );
    out.push_str("<projectlayers>");
    out.push_str(&maplayers);
    out.push_str("</projectlayers>\n<layerorder>");
    for id in &order {
        let _ = write!(out, "<layer id=\"{}\"/>", esc(id));
    }
    out.push_str("</layerorder>\n");
    // QGIS ignores <projectCrs> (project CRS stays invalid, canvas scale becomes nonsense and all
    // scale-dependent layers hide) unless SpatialRefSys/ProjectionsEnabled is set.
    out.push_str("<properties><SpatialRefSys><ProjectionsEnabled type=\"int\">1</ProjectionsEnabled></SpatialRefSys><Paths><Absolute type=\"bool\">true</Absolute></Paths></properties>\n");
    out.push_str("</qgis>\n");
    out
}

// ---------------------------------------------------------------------------
// run_publish
// ---------------------------------------------------------------------------

fn extent_of_footprints(gdal: &Gdal, gpkg: &Path) -> Option<[f64; 4]> {
    let out = gdal.run("ogrinfo", &["-json", "-so", &gpkg.display().to_string(), FOOTPRINT_LAYER]).ok()?;
    let v: serde_json::Value = serde_json::from_str(&out).ok()?;
    let e = v["layers"][0]["geometryFields"][0]["extent"].as_array()?;
    if e.len() != 4 {
        return None;
    }
    Some([e[0].as_f64()?, e[1].as_f64()?, e[2].as_f64()?, e[3].as_f64()?])
}

fn collect_coords(v: &serde_json::Value, out: &mut Vec<[f64; 2]>) {
    if let Some(a) = v.as_array() {
        if a.len() >= 2 && a[0].is_number() && a[1].is_number() {
            out.push([a[0].as_f64().unwrap(), a[1].as_f64().unwrap()]);
        } else {
            for x in a {
                collect_coords(x, out);
            }
        }
    }
}

fn extent_of_aoi(gdal: &Gdal, path: &Path) -> Option<[f64; 4]> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let mut pts = Vec::new();
    fn walk(v: &serde_json::Value, pts: &mut Vec<[f64; 2]>) {
        if let Some(c) = v.get("coordinates") {
            collect_coords(c, pts);
        }
        if let Some(g) = v.get("geometry") {
            walk(g, pts);
        }
        if let Some(a) = v.get("features").and_then(|f| f.as_array()) {
            for f in a {
                walk(f, pts);
            }
        }
        if let Some(a) = v.get("geometries").and_then(|f| f.as_array()) {
            for f in a {
                walk(f, pts);
            }
        }
    }
    walk(&v, &mut pts);
    if pts.is_empty() {
        return None;
    }
    let w = pts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let e = pts.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let s = pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let n = pts.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
    let input = format!("{w} {s}\n{e} {n}\n");
    let out = gdal.run_stdin("gdaltransform", &["-s_srs", "EPSG:4269", "-t_srs", "EPSG:3857", "-output_xy"], Some(&input)).ok()?;
    let nums: Vec<f64> = out.split_whitespace().filter_map(|t| t.parse().ok()).collect();
    if nums.len() != 4 {
        return None;
    }
    Some([nums[0], nums[1], nums[2], nums[3]])
}

/// Discover COGs for plan layers with publish=true, write footprints and the .qgs.
pub fn run_publish(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan) -> Result<PublishReport> {
    let mut layers = Vec::new();
    let mut missing = Vec::new();
    for pl in plan.layers.iter().filter(|l| l.publish) {
        let cog = layout.cog_path(&pl.epoch, &pl.band);
        if cog.is_file() {
            layers.push(PublishedLayer {
                epoch: pl.epoch.clone(),
                band: pl.band.clone(),
                path: cog.display().to_string(),
                visible_below: cfg.band(&pl.band).and_then(|b| b.visible_below),
            });
        } else {
            missing.push(format!("{}/{}", pl.epoch, pl.band));
        }
    }

    let (n, fp_extent) = write_footprints_with_extent(gdal, layout, plan)?;
    let gpkg = layout.footprints_gpkg();
    let extent = fp_extent
        .or_else(|| extent_of_footprints(gdal, &gpkg))
        .or_else(|| extent_of_aoi(gdal, &layout.aoi_geojson()))
        .unwrap_or([-20037508.34, -20037508.34, 20037508.34, 20037508.34]);

    let xml = render_qgs(cfg, layout, &layers, extent);
    let qgs = layout.qgs_path();
    if let Some(d) = qgs.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = std::path::PathBuf::from(format!("{}.tmp", qgs.display()));
    std::fs::write(&tmp, xml.as_bytes())?;
    if let Err(e) = std::fs::rename(&tmp, &qgs) {
        bail!("renaming {} -> {}: {e}", tmp.display(), qgs.display());
    }

    Ok(PublishReport {
        qgs: qgs.display().to_string(),
        footprints: gpkg.display().to_string(),
        layers,
        missing,
        footprint_features: n,
    })
}

/// Append one vector layer from several sources into `out` (GPKG first, then the target format
/// when `out` is a .shp.zip). Missing sources are skipped; returns how many were merged.
pub fn merge_vectors(gdal: &Gdal, sources: &[(std::path::PathBuf, Option<String>)], layer: &str, srs: Option<&str>, out: &std::path::Path) -> Result<usize> {
    let gpkg = if out.extension().is_some_and(|e| e == "gpkg") { out.to_path_buf() } else { std::path::PathBuf::from(format!("{}.tmp.gpkg", out.display())) };
    let _ = std::fs::remove_file(&gpkg);
    let mut n = 0;
    for (src, src_layer) in sources.iter().filter(|(p, _)| p.exists()) {
        let mut args: Vec<std::ffi::OsString> = vec!["-q".into(), "-f".into(), "GPKG".into()];
        if n > 0 {
            args.push("-append".into());
        }
        args.extend(["-nln".into(), layer.into(), "-nlt".into(), "PROMOTE_TO_MULTI".into()]);
        if let Some(srs) = srs {
            args.extend(["-t_srs".into(), srs.into()]);
        }
        args.push(gpkg.clone().into_os_string());
        let path = if src.extension().is_some_and(|e| e == "zip") { std::ffi::OsString::from(format!("/vsizip/{}", src.display())) } else { src.clone().into_os_string() };
        args.push(path);
        if let Some(l) = src_layer {
            args.push(l.into());
        }
        gdal.run("ogr2ogr", &args).with_context(|| format!("merging {}", src.display()))?;
        n += 1;
    }
    if n > 0 && gpkg != out {
        let _ = std::fs::remove_file(out);
        gdal.run("ogr2ogr", &["-q".as_ref(), "-f".as_ref(), "ESRI Shapefile".as_ref(), out.as_os_str(), gpkg.as_os_str()])?;
        let _ = std::fs::remove_file(&gpkg);
    }
    Ok(n)
}

/// QGIS project and merged vectors for a combined (multi-block) area.
pub fn publish_combined(gdal: &Gdal, cfg: &Config, out: &Layout, layers: &[PublishedLayer], blocks: &[Layout]) -> Result<PublishReport> {
    std::fs::create_dir_all(out.aoi_dir().join("shapefiles"))?;
    for name in ["frames", "quads_all", "seams"] {
        let srcs: Vec<(std::path::PathBuf, Option<String>)> = blocks.iter().map(|b| (b.aoi_dir().join("shapefiles").join(format!("{name}.shp.zip")), None)).collect();
        merge_vectors(gdal, &srcs, name, Some("EPSG:4269"), &out.aoi_dir().join("shapefiles").join(format!("{name}.shp.zip")))?;
    }
    let fps: Vec<(std::path::PathBuf, Option<String>)> = blocks.iter().map(|b| (b.footprints_gpkg(), Some(FOOTPRINT_LAYER.to_string()))).collect();
    let n = merge_vectors(gdal, &fps, FOOTPRINT_LAYER, None, &out.footprints_gpkg())?;
    let extent = extent_of_footprints(gdal, &out.footprints_gpkg()).unwrap_or([-20037508.34, -20037508.34, 20037508.34, 20037508.34]);
    let xml = render_qgs(cfg, out, layers, extent);
    let qgs = out.qgs_path();
    std::fs::write(&qgs, xml.as_bytes())?;
    Ok(PublishReport { qgs: qgs.display().to_string(), footprints: out.footprints_gpkg().display().to_string(), layers: layers.to_vec(), missing: vec![], footprint_features: n })
}

#[cfg(test)]
mod tests {
    use super::*;
    use quick_xml::events::Event;
    use quick_xml::Reader;

    pub(crate) fn cfg() -> Config {
        serde_json::from_value(serde_json::json!({
            "work_dir": "/w",
            "aoi": {"name": "putnam", "geoid": "47141"},
            "bands": [
                {"name": "250k", "scales": [250000]},
                {"name": "100k", "scales": [100000], "visible_below": 300000},
                {"name": "62k", "scales": [62500], "visible_below": 150000},
                {"name": "24k", "scales": [24000], "visible_below": 75000}
            ],
            "epochs": [
                {"name": "latest", "rule": "latest"},
                {"name": "earliest", "rule": "earliest"}
            ]
        }))
        .unwrap()
    }

    fn pl(e: &str, b: &str, vb: Option<u32>) -> PublishedLayer {
        PublishedLayer { epoch: e.into(), band: b.into(), path: format!("/w/putnam/histopo_{e}_{b}_putnam.tif"), visible_below: vb }
    }

    fn layers() -> Vec<PublishedLayer> {
        vec![
            pl("latest", "250k", None),
            pl("latest", "100k", Some(300000)),
            pl("latest", "62k", Some(150000)),
            pl("latest", "24k", Some(75000)),
            pl("earliest", "250k", None),
        ]
    }

    #[test]
    fn qgs_structure() {
        let c = cfg();
        let l = Layout::new("/w", "putnam");
        let xml = render_qgs(&c, &l, &layers(), [0.0, 0.0, 100.0, 100.0]);

        let mut r = Reader::from_str(&xml);
        r.config_mut().trim_text(true);
        let mut groups: Vec<(String, String)> = Vec::new();
        let mut tree_layers: Vec<(String, Option<String>)> = Vec::new(); // (name, group)
        let mut cur_group: Option<String> = None;
        let mut maplayers: BTreeMap<String, (String, String)> = BTreeMap::new();
        let mut cur_ml: Option<String> = None;
        let mut in_id = false;
        let mut authid_in_project_crs = false;
        let mut in_project_crs = false;
        let mut in_authid = false;
        let mut datasources: Vec<String> = Vec::new();
        let mut in_ds = false;
        let mut ids: Vec<String> = Vec::new();
        loop {
            match r.read_event().expect("xml parses") {
                Event::Start(e) | Event::Empty(e) => {
                    let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                    let attr = |k: &str| e.attributes().filter_map(|a| a.ok()).find(|a| a.key.as_ref() == k.as_bytes()).map(|a| a.unescape_value().unwrap().to_string());
                    match name.as_str() {
                        "layer-tree-group" => {
                            if let Some(n) = attr("name") {
                                groups.push((n.clone(), attr("checked").unwrap()));
                                cur_group = Some(n);
                            }
                        }
                        "layer-tree-layer" => tree_layers.push((attr("name").unwrap(), cur_group.clone())),
                        "maplayer" => {
                            cur_ml = Some(String::new());
                            maplayers.insert("__cur".into(), (attr("hasScaleBasedVisibilityFlag").unwrap(), attr("minScale").unwrap()));
                        }
                        "id" if cur_ml.is_some() => in_id = true,
                        "projectCrs" => in_project_crs = true,
                        "authid" if in_project_crs => in_authid = true,
                        "datasource" => in_ds = true,
                        _ => {}
                    }
                }
                Event::Text(t) => {
                    let t = t.unescape().unwrap().to_string();
                    if in_id {
                        ids.push(t.clone());
                        let v = maplayers.remove("__cur").unwrap();
                        maplayers.insert(t.clone(), v);
                    }
                    if in_authid {
                        authid_in_project_crs = t == "EPSG:3857";
                    }
                    if in_ds {
                        datasources.push(t);
                    }
                }
                Event::End(e) => {
                    match e.name().as_ref() {
                        b"layer-tree-group" => cur_group = None,
                        b"id" => in_id = false,
                        b"projectCrs" => in_project_crs = false,
                        b"authid" => in_authid = false,
                        b"datasource" => in_ds = false,
                        _ => {}
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        assert!(authid_in_project_crs);
        assert!(xml.contains("<SpatialRefSys><ProjectionsEnabled type=\"int\">1</ProjectionsEnabled></SpatialRefSys>"));
        assert_eq!(groups, vec![("latest".to_string(), "Qt::Checked".to_string()), ("earliest".to_string(), "Qt::Unchecked".to_string())]);
        let in_latest: Vec<&str> = tree_layers.iter().filter(|t| t.1.as_deref() == Some("latest")).map(|t| t.0.as_str()).collect();
        assert_eq!(in_latest, vec!["latest 24k", "latest 62k", "latest 100k", "latest 250k"]);
        assert_eq!(tree_layers.first().unwrap().0, "Footprints");
        assert!(xml.contains("name=\"Footprints\" providerKey=\"ogr\"") && xml.contains("checked=\"Qt::Unchecked\""), "footprints off by default");
        assert_eq!(tree_layers.last().unwrap().0, "OpenStreetMap");
        assert_eq!(tree_layers.last().unwrap().1, None);
        assert_eq!(maplayers["histopo_latest_24k"], ("1".to_string(), "75000".to_string()));
        assert_eq!(maplayers["histopo_latest_250k"].0, "0");
        assert_eq!(maplayers["histopo_latest_100k"].1, "300000");
        assert!(datasources.iter().any(|d| d.contains("type=xyz") && d.contains("%7Bz%7D")));
        assert!(datasources.iter().any(|d| d == "/w/putnam/footprints.gpkg|layername=footprints"));
        assert!(xml.contains("<!DOCTYPE qgis PUBLIC 'http://mrcc.com/qgis.dtd' 'SYSTEM'>"));
        assert!(xml.contains("projectname=\"histopo putnam\""));
        assert!(xml.contains("<units>meters</units>"));
        // padded extent: -5 .. 105
        assert!(xml.contains("<xmin>-5</xmin>") && xml.contains("<xmax>105</xmax>"));
    }

    #[test]
    fn escapes_attrs() {
        let c = cfg();
        let l = Layout::new("/w", "putnam");
        let mut ls = layers();
        ls[0].path = "/w/a&b \"x\"<1>.tif".into();
        let xml = render_qgs(&c, &l, &ls, [0.0; 4]);
        let mut r = Reader::from_str(&xml);
        loop {
            if r.read_event().expect("xml parses") == Event::Eof {
                break;
            }
        }
        assert!(xml.contains("a&amp;b"));
    }
}

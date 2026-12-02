# Spec: histopo-publish

`histopo publish --target qgis`: footprint GeoPackage + a QGIS project (.qgs XML) at
`layout.qgs_path()` (e.g. ~/histopo-work/putnam/histopo_putnam.qgs).

## Public API
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishedLayer { pub epoch: String, pub band: String, pub path: String, pub visible_below: Option<u32> }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishReport {
    pub qgs: String, pub footprints: String,
    pub layers: Vec<PublishedLayer>,
    pub missing: Vec<String>,         // "epoch/band" planned+published but COG missing
    pub footprint_features: usize,
}

/// Write `layout.footprints_gpkg()` layer "footprints" (EPSG:3857) with one polygon per plan
/// sheet: fields scan_id (Integer64, the product id), map_name, edition (Integer, date_on_map),
/// imprint (Integer, nullable), scale (Integer), band, epochs (comma list of epochs whose
/// published layers use the sheet), quarantined (Integer 0/1), geotiff_url.
/// Geometry: densified neatline (geom::densified_ring n=25) in the sheet's datum CRS
/// (EPSG:4267 for Nad27, 4269 Nad83), written as GeoJSON to scratch, then
/// `ogr2ogr -f GPKG -overwrite -t_srs EPSG:3857 -nln footprints -s_srs EPSG:4267 ...`
/// (group sheets by datum: one ogr2ogr per datum, `-append` after the first).
pub fn write_footprints(gdal: &Gdal, layout: &Layout, plan: &Plan) -> Result<usize>;

/// Pure: render the .qgs XML text.
pub fn render_qgs(cfg: &Config, layout: &Layout, layers: &[PublishedLayer], aoi_extent_3857: [f64; 4]) -> String;

/// Discover COGs for plan layers with publish=true (missing files → `missing`), write footprints
/// and the .qgs, return the report (CLI writes reports/publish.json). AOI extent: union of the
/// footprints' 3857 extent (or read `layout.aoi_geojson()` and transform its bbox with
/// gdaltransform NAD83→3857).
pub fn run_publish(gdal: &Gdal, cfg: &Config, layout: &Layout, plan: &Plan) -> Result<PublishReport>;
```

## QGIS project requirements
- Project CRS EPSG:3857 (`<projectCrs>` with full `<spatialrefsys>`: wkt, proj4
  `+proj=merc +a=6378137 +b=6378137 +lat_ts=0 +lon_0=0 +x_0=0 +y_0=0 +k=1 +units=m +nadgrids=@null +wktext +no_defs`,
  srsid 3857, srid 3857, authid EPSG:3857, description "WGS 84 / Pseudo-Mercator",
  projectionacronym merc, ellipsoidacronym EPSG:7030, geographicflag false).
- Layer tree (top of tree = drawn on top):
  1. "Footprints" vector layer (ogr provider, datasource `<abs path>/footprints.gpkg|layername=footprints`),
     checked, outline-only symbol (no fill, red 0.4 mm), labels off.
  2. One `<layer-tree-group>` per epoch in config order, named after the epoch. Only the first
     epoch group ("latest") is checked; others unchecked. Inside each group the band layers
     ordered FINE AT TOP → COARSE AT BOTTOM (24k, 62k, 100k, 250k), i.e. reverse config order.
     Layer name "<epoch> <band>" (e.g. "latest 24k"). Only bands with a COG appear.
  3. "OpenStreetMap" XYZ raster at the bottom, provider `wms`, datasource
     `type=xyz&url=https://tile.openstreetmap.org/%7Bz%7D/%7Bx%7D/%7By%7D.png&zmax=19&zmin=0`
     (from cfg.publish.osm_xyz_url, braces percent-encoded, whole thing XML-escaped).
- Raster band layers: provider `gdal`, absolute datasource path, multibandcolor renderer
  (red 1, green 2, blue 3, no contrast enhancement), resampler bilinear zoomed-in/out.
  Scale visibility: `hasScaleBasedVisibilityFlag="1" minScale="<visible_below>" maxScale="0"`
  when visible_below is Some (QGIS: visible while scale denominator < minScale); else flag "0".
  Putnam config: 250k always; 100k minScale 200000; 62k 125000; 24k 50000 (~2x printed scale).
- Each `<maplayer>` has `<id>` (stable, e.g. `histopo_latest_24k`), `<datasource>`,
  `<layername>`, `<srs>` (3857 spatialrefsys; footprints also 3857), `<provider>`.
- `<layer-tree-layer id=... name=... providerKey=... source=... checked="Qt::Checked">`.
- `<mapcanvas name="theMapCanvas">` with `<units>meters</units>`, `<extent>` = AOI extent
  padded 5%, `<destinationsrs>` 3857.
- `<properties><Paths><Absolute type="bool">true</Absolute></Paths></properties>`.
- Root: `<!DOCTYPE qgis PUBLIC 'http://mrcc.com/qgis.dtd' 'SYSTEM'>` and
  `<qgis projectname="histopo <aoi>" version="3.40.0-Bratislava">`. Escape all text/attrs.
- Write to `<qgs>.tmp` then rename.

## Tests
- render_qgs for layers latest/{250k,100k,62k,24k} + earliest/{250k}: output parses with
  quick-xml; group order latest then earliest; within latest, layer-tree order 24k,62k,100k,250k;
  maplayer for 24k has minScale="75000" hasScaleBasedVisibilityFlag="1"; 250k flag "0"; OSM layer
  is the last layer-tree-layer and its datasource contains `type=xyz`; projectCrs authid EPSG:3857;
  only "latest" group checked.
- write_footprints with a Plan of the two fixture cells → GPKG exists, `ogrinfo -so` reports
  2 features, EPSG:3857, fields present.
- `#[ignore]` test: if `/Applications/QGIS-final-4_2_3.app` exists, load the project with its
  bundled python (`Contents/MacOS/bin/python3` or similar; find it) using
  `QgsApplication([], False)` + `QgsProject.instance().read(path)` and assert all layers valid.

## Added: shapefiles (`shapes.rs`)
`write_shapes` (run by the CLI after every mosaic) writes `<aoi>/shapefiles/{frames,quads_all,
seams}.shp.zip` in EPSG:4269 (GeoJSON -> ogr2ogr ESRI Shapefile .shp.zip).
- frames (sheets used): scan_id, name, state, year, imprint, scale, grid, print_rel,
  publisher, datum_cat, datum_file, proj, epoch, band, zoom, res_m, native_m, qa, qa_off_px,
  woodland, wb_adj (colour matrix applied), paper_r/g/b, editions, yr_first, yr_last,
  area_km2, url, built.
- quads_all: every catalog edition in the AOI with a `used` flag.
- seams: sheet pair, orientation, length, residue before/after/max, gap rows, colour step.

## Added: web explorer & spatial index (`web.rs`, `histopo export --format web`)
`export_web_from_layout` exports `<aoi>/web/` (from `plan.json` or combined `frames.shp.zip`):
- `editions.geojson` & `editions.fgb` (EPSG:4326, spatially indexed FlatGeobuf + GeoJSON per `(epoch, sheet)` polygon with `scan_id`, `name`, `state`, `year`, `imprint`, `epoch`, `band`, `west/south/east/north`, `pmtiles`, `raster`, `url`).
- `manifest.json`: AOI bbox, index paths, and per-layer metadata + relative PMTiles/COG paths.
- `index.html` (`web_viewer.html`): standalone MapLibre GL + PMTiles viewer with viewport-synced "In-View Editions" selection box (checkboxes + z-order ↑/↓ controls + hover highlight), year slider (`all`, `<=`, `==`, and `nearest` + age bias), and click-popup inspector.

## Batched reprojection (fewer GDAL spawns)
Vector writers no longer append one `ogr2ogr -s_srs/-t_srs` per datum group into a scratch GPKG.
`reproject_groups` (lib.rs) reprojects every vertex with one `geom::transform_points`
(`gdaltransform -output_xy`, 15 significant digits, traditional lon/lat axis order, skipped when
src == dst) per source CRS, then ONE `ogr2ogr` writes the final format with `-a_srs`:
`write_zip` (shapefile zip, was N+1 spawns), `write_footprints` (GPKG with the same OGRSQL CASTs,
was N; also returns the 3857 extent so `run_publish` no longer runs `ogrinfo`), `export_web`
(`editions.geojson` written from Rust, RFC 7946 EPSG:4326 with no `crs`, then one ogr2ogr to FGB; was N+2).
`tests/reproject.rs` compares against `tests/fixtures/reproject_old.json` (captured from the old
implementation) and asserts the spawn counts. `merge_vectors`/`publish_combined` are unchanged.

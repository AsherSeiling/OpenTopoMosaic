# Website handoff: histopo Tennessee mosaic

Brief for a new session that builds a website showing the histopo output. Written 2026-11-28.

## What exists

histopo is a Rust pipeline in this repo (`/Users/Asher/Desktop/TΝ Μosaic`; the path contains
Greek Ν/Μ, so always quote it). It turns USGS Historical Topographic Map Collection (HTMC)
GeoTIFF scans into one seamless, colour-matched mosaic:

- **Coverage:** all of Tennessee, 703 USGS 7.5′ (1:24,000) quads, the latest real topo edition
  per quad (not orthophoto or planimetric).
- **Processing per scan:** collar cropped at the neatline, georeferenced from NAD27 to WGS84
  with NADCON5, distortion corrected (neatline GCPs), colour corrected to the fixed USGS symbol
  standard (white paper, standard black ink, standard woodland green), seams repaired.
- **Resolution:** Web-Mercator zoom 16 (2.39 m/px). Overviews go down to whole-state views.
- **Edition years** range from about 1939 to 2003, so the map is a patchwork of dates. Each
  quad's year is in the footprint attributes, which suits an "edition year" popup or filter.

See `CLAUDE.md` for architecture, and `docs/specs/*.md` for each stage.

## Where the data is (never in the repo)

Everything lives in `~/histopo-work`. The current build is colour v19; a rebuild was in progress
at the time of writing and finishes around 17:30 on 2026-11-28. Check that
`~/histopo-work/tn_blocks.log` ends with `finished:` before using the files.

| Path | What |
|---|---|
| `~/histopo-work/tn/histopo_latest_24k_tn.vrt` | **The statewide mosaic.** GDAL VRT, EPSG:3857, 402176 × 108032 px, RGB plus mask. References the 32 block COGs below. |
| `~/histopo-work/tn_w*_*/histopo_latest_24k_tn_w*.tif` | 32 block COGs (1° × 0.5° each), about 12.2 GB total. Cloud Optimized GeoTIFF, GoogleMapsCompatible tiling, JPEG q85, internal mask, overviews. |
| `~/histopo-work/tn/vrt/` | Cross-block seam patches referenced by the VRT. The VRT needs them. |
| `~/histopo-work/tn/histopo_latest_24k_tn.vrt.ovr` | Overviews of the seam-repaired VRT (built by `combine` from the next build on). Tile from the VRT so they are used. |
| `~/histopo-work/tn/footprints.gpkg` | 703 quad footprints (EPSG:3857, layer `footprints`). |
| `~/histopo-work/tn/shapefiles/frames.shp.zip` | Richer per-quad frame attributes (see below). |
| `~/histopo-work/tn/shapefiles/quads_all.shp.zip`, `seams.shp.zip` | Every candidate edition per cell, and seam lines. |
| `~/histopo-work/tn/histopo_tn.qgs` | QGIS project, handy for checking things visually. QGIS 4.2 is at `/Applications/QGIS-final-4_2_3.app`. |
| `~/histopo-work/tn_w*/reports/`, `*_report.{pdf,md,json}` | Per-block QA, colour and seam reports. |

### Footprint attributes (`footprints.gpkg`)

`scan_id`, `map_name`, `edition` (year on map), `imprint` (print year), `scale` (24000),
`band`, `epochs`, `quarantined`, `geotiff_url` (link to the original USGS scan on
prd-tnm.s3.amazonaws.com).

### Frame attributes (`frames.shp.zip`, the richer option)

`scan_id`, `name`, `year`, `imprint`, `yr_first`/`yr_last`/`editions` (the range of editions
available for the cell), `publisher`, `state`, `scale`, `grid`, `datum_cat`/`datum_file`,
`native_m`/`res_m`/`zoom`, `qa`/`qa_off_px`, `paper_r/g/b`, `woodland`, `wb_adj`, `url`,
`built`, `print_rel`, `proj`, `epoch`, `band`.

## Suggested approach for the website (not decided; the user chooses)

The mosaic is huge (12 GB of COGs), so the site has to serve tiles, not the raw images.
- **Static tiles (simplest to host):** convert the VRT to a single **PMTiles** archive (raster,
  JPEG/WebP, z0–16) or to XYZ tiles, then show it with MapLibre GL or Leaflet. For example,
  `gdal_translate -of MBTILES` / `gdaladdo`, then `pmtiles convert`, or `gdal2tiles.py --xyz`.
  Expect tens of GB at z16; consider WebP and capping the public build at z15 if hosting is tight.
- **Dynamic (no pre-tiling):** a tiler such as TiTiler reading the COGs directly. This needs a
  server.
- **Footprint overlay:** export `footprints.gpkg` to GeoJSON (EPSG:4326) or vector PMTiles for
  click popups: quad name, edition year, link to the original USGS scan. An edition-year colour
  ramp or filter would show the date patchwork.
- **Attribution:** USGS Historical Topographic Map Collection (public domain), plus whatever
  basemap is used (e.g. OSM).

## Constraints from the user

- Data stays in `~/histopo-work` (or another data location), never committed to the repo.
- Privacy: never put the user's name or email in external requests or published pages;
  the HTTP user agent is `histopo/0.1`.
- Never trade quality for speed or size without saying so (e.g. note when tiles are
  recompressed or a zoom level is dropped).
- `~/histopo-work` is a symlink to an external drive (about 1.9 TB free), which must be mounted
  to read the mosaic. Write large tile sets there, not to the internal disk (about 40 GB free).
  Ask before deleting anything in `~/histopo-work`.
- GDAL: use the Homebrew build (`/opt/homebrew/bin`, 3.12), not MacPorts (`/opt/local`, much
  slower).
- Commits: only after `cargo test --workspace` and
  `cargo clippy --workspace --all-targets -- -D warnings` pass (if Rust is touched). Run
  `graphify update .` after code changes.

## Known open items in the mosaic

- Where two sheets meet, the seam repair leaves a faint blurred band 3–4 px wide (about 10 m);
  it shows at full zoom only.
- 37 seams exceed the 1 px gap/overlap QA limit (max 5 px), so those blocks exit 1. Nothing is
  missing from the image.
- Some sheets look darker green (dense forest), pink (urban areas) or brown (dense contours).
  That is real map content, not a colour error.

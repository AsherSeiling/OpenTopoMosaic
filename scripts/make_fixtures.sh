#!/usr/bin/env bash
# Regenerate tiny synthetic test fixtures in tests/fixtures/ (all < 1 MB).
# Synthetic "map sheets": NAD27 polyconic GeoTIFFs at 60 m/px with a white collar,
# a green map interior and a black neatline at the exact catalog corners.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=tests/fixtures
mkdir -p "$OUT" target/fixtures-tmp
T=target/fixtures-tmp

# make_sheet <out.tif> <west> <south> <east> <north> <datum> [shift_x_m]
make_sheet() {
  local out=$1 w=$2 s=$3 e=$4 n=$5 datum=$6 shift=${7:-0}
  rm -f target/fixtures-tmp/neat_p.gpkg target/fixtures-tmp/ring_p.gpkg
  local gsrs="EPSG:4267"; [ "$datum" = NAD83 ] && gsrs="EPSG:4269"
  local srs
  srs=$(python3 -I - "$w" "$s" "$e" "$n" "$gsrs" "$datum" "$T" <<'PY'
import json, sys
w, s, e, n = map(float, sys.argv[1:5]); crs, datum, t = sys.argv[5], sys.argv[6], sys.argv[7]; k = 50
pts = [(w+(e-w)*i/k, s) for i in range(k)] + [(e, s+(n-s)*i/k) for i in range(k)] \
    + [(e-(e-w)*i/k, n) for i in range(k)] + [(w, n-(n-s)*i/k) for i in range(k)] + [(w, s)]
c = {"type": "name", "properties": {"name": crs}}
json.dump({"type": "FeatureCollection", "crs": c, "features": [{"type": "Feature", "properties": {},
           "geometry": {"type": "Polygon", "coordinates": [pts]}}]}, open(t + "/neat.geojson", "w"))
json.dump({"type": "FeatureCollection", "crs": c, "features": [{"type": "Feature", "properties": {},
           "geometry": {"type": "LineString", "coordinates": pts}}]}, open(t + "/ring.geojson", "w"))
print(f"+proj=poly +lat_0={(s+n)/2} +lon_0={(w+e)/2} +x_0=0 +y_0=0 +datum={datum} +units=m +no_defs")
PY
)
  ogr2ogr -q -t_srs "$srs" "$T/neat_p.gpkg" "$T/neat.geojson"
  ogr2ogr -q -t_srs "$srs" "$T/ring_p.gpkg" "$T/ring.geojson"
  # raster extent: neatline + ~1.5 km collar, snapped to 60 m
  read -r xmin ymin xmax ymax < <(ogrinfo -so -al "$T/neat_p.gpkg" \
    | sed -n 's/^Extent: (\(.*\), \(.*\)) - (\(.*\), \(.*\))$/\1 \2 \3 \4/p' \
    | python3 -I -c "import math,sys;a,b,c,d=map(float,sys.stdin.read().split());print(math.floor((a-1500)/60)*60,math.floor((b-1500)/60)*60,math.ceil((c+1500)/60)*60,math.ceil((d+1500)/60)*60)")
  local cols=$(( (xmax - xmin) / 60 )) rows=$(( (ymax - ymin) / 60 ))
  gdal_create -q -of GTiff -ot Byte -bands 3 -burn 255 -outsize $cols $rows \
    -a_srs "$srs" -a_ullr "$xmin" "$ymax" "$xmax" "$ymin" "$T/sheet.tif"
  gdal_rasterize -q -b 1 -b 2 -b 3 -burn 120 -burn 180 -burn 90 "$T/neat_p.gpkg" "$T/sheet.tif"
  gdal_rasterize -q -at -b 1 -b 2 -b 3 -burn 0 -burn 0 -burn 0 "$T/ring_p.gpkg" "$T/sheet.tif"
  local src="$T/sheet.tif"
  if [ "$shift" != 0 ]; then
    # mis-registered scan: georeferencing moved by $shift metres in x
    gdal_translate -q -a_ullr $((xmin + shift)) "$ymax" $((xmax + shift)) "$ymin" "$T/sheet.tif" "$T/shifted.tif"
    src="$T/shifted.tif"
  fi
  gdal_translate -q -co COMPRESS=DEFLATE -co TILED=YES "$src" "$out"
}

make_sheet "$OUT/sheet_a_nad27.tif"   -85.75  36.125 -85.625 36.25 NAD27
make_sheet "$OUT/sheet_b_nad27.tif"   -85.625 36.125 -85.5   36.25 NAD27
make_sheet "$OUT/sheet_a_nad83.tif"   -85.75  36.125 -85.625 36.25 NAD83
make_sheet "$OUT/sheet_a_shifted.tif" -85.75  36.125 -85.625 36.25 NAD27 300
ls -la "$OUT"

#!/usr/bin/env python3
"""Localhost Area & Edition Planner GUI server for OpenTopoMosaic (histopo).

Stdlib-only HTTP + SQLite server serving scripts/gui.html and JSON endpoints to:
- Explore HTMC editions in <work>/catalog/htmc.sqlite by BBox, GeoJSON, State, County, or cells
- Filter and rank editions by band/scale, epoch rule, year range, custom year priority, and variations
- Preview per-cell winning editions, alternatives, coverage %, and size estimates
- Export valid histopo TOML configs, aoi.geojson, and overrides.toml, and optionally launch histopo
"""
from __future__ import annotations

import argparse
import collections
import csv
import functools
import http.server
import io
import json
import math
import os
import pathlib
import re
import shutil
import socketserver
import sqlite3
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from pdf_report import PdfReport  # noqa: E402
import block_packing  # noqa: E402
import progress_model  # noqa: E402
from progress_model import ProgressTracker  # noqa: E402

TIGERWEB_STATE_URL = (
    "https://tigerweb.geo.census.gov/arcgis/rest/services/TIGERweb/State_County/MapServer/0/query"
)
TIGERWEB_COUNTY_URL = (
    "https://tigerweb.geo.census.gov/arcgis/rest/services/TIGERweb/State_County/MapServer/1/query"
)

BAND_PRESETS = {
    "24k": {"scales": [20000, 21120, 24000, 25000, 30000, 31680], "grid_sizes": ["7.5 X 7.5 Minute"]},
    "62k": {"scales": [48000, 50000, 62500, 63360], "grid_sizes": ["15 X 15 Minute"]},
    "100k": {"scales": [100000, 125000], "grid_sizes": []},
    "250k": {"scales": [250000], "grid_sizes": []},
    "multiscale": {"scales": [20000, 21120, 24000, 25000, 30000, 31680], "grid_sizes": ["7.5 X 7.5 Minute"]},
}

# Output-size model, calibrated on the real Maine block (32 quads at 45N, z15): 154 MB COG for
# 373.5 Mpx of opaque pixels = 0.41 MB / Mpx. Raw GeoTIFF downloads ~8 MB per lower-48 7.5' quad
# (scaled by the quad's ground-area weight). Native scan pixel ~2.025 m on the ground at 1:24k
# (measured 2.155 m in EPSG:3857 at Hawaii's 20N), proportional to map scale.
COG_MB_PER_MPX = 0.41
RAW_MB_PER_QUAD = 8.0
NATIVE_GROUND_M_24K = 2.025
WM_EQUATOR_RES_Z0 = 156543.03392804097
WM_M_PER_DEG = 111319.49079327357
UPSAMPLE_TOLERANCE = 0.10


def est_cell_sizes(bounds: tuple[float, float, float, float], scale: float = 24000.0) -> tuple[float, float, int]:
    """(est COG MB, est raw download MB, band zoom) for one quad footprint (west, south, east, north).

    Pixels = Web-Mercator area of the footprint at the zoom the pipeline would pick (finest zoom not
    finer than the native pixel size / (1 + upsample_tolerance)), so quads widen/stretch with
    latitude: a z16 quad at 25N has ~1.3x the pixels of one at 45N (which runs at z15).
    """
    w, s, e, n = bounds
    lat_mid = max(-85.0, min(85.0, (s + n) / 2))
    native_wm = NATIVE_GROUND_M_24K * (float(scale) / 24000.0) / math.cos(math.radians(lat_mid))
    zoom = int(math.floor(math.log2(WM_EQUATOR_RES_Z0 * (1.0 + UPSAMPLE_TOLERANCE) / native_wm)))
    res = WM_EQUATOR_RES_Z0 / (2 ** zoom)

    def merc_y(lat: float) -> float:
        lat = max(-85.0, min(85.0, lat))
        return WM_M_PER_DEG * math.degrees(math.log(math.tan(math.pi / 4 + math.radians(lat) / 2)))

    px = (e - w) * WM_M_PER_DEG * abs(merc_y(n) - merc_y(s)) / (res * res)
    return px / 1e6 * COG_MB_PER_MPX, RAW_MB_PER_QUAD * block_packing.cell_weight((w, s, e, n)), zoom


MULTISCALE_BANDS = [
    {"name": "250k", "scales": [250000], "grid_sizes": ["1 X 2 Degree"], "visible_below": 5000000},
    {"name": "100k", "scales": [100000, 125000], "grid_sizes": ["30 X 60 Minute", "30 X 30 Minute"], "visible_below": 600000},
    {"name": "62k", "scales": [48000, 50000, 62500, 63360], "grid_sizes": ["15 X 15 Minute"], "visible_below": 200000},
    {"name": "24k", "scales": [20000, 21120, 24000, 25000, 30000, 31680], "grid_sizes": ["7.5 X 7.5 Minute"], "visible_below": 120000},
]

DEFAULT_EXCLUDED_VARIATIONS = {"orthophotoquad", "orthophotomap", "planimetric"}
CONUS_EXCLUDE = {
    "Alaska", "Hawaii", "Puerto Rico", "Virgin Islands", "Guam", "American Samoa",
    "Northern Mariana Islands", "Federated States of Micronesia", "Republic of Palau",
}


def sanitize_name(name: str) -> str:
    cleaned = re.sub(r"[^a-zA-Z0-9_-]+", "_", name.strip().lower()).strip("_-")
    return cleaned or "custom_aoi"


def _rings_from_geojson(gj: dict) -> list[list[list[tuple[float, float]]]]:
    """Return list of polygons, each [outer_ring, hole1, ...]."""
    t = gj.get("type")
    geoms = []
    if t == "FeatureCollection":
        geoms = [f.get("geometry") for f in gj.get("features", []) if f.get("geometry")]
    elif t == "Feature":
        if gj.get("geometry"):
            geoms = [gj["geometry"]]
    elif t in ("Polygon", "MultiPolygon"):
        geoms = [gj]
    polys = []
    for g in geoms:
        gt = g.get("type")
        coords = g.get("coordinates", [])
        if gt == "Polygon":
            polys.append([[(float(p[0]), float(p[1])) for p in r] for r in coords])
        elif gt == "MultiPolygon":
            for poly in coords:
                polys.append([[(float(p[0]), float(p[1])) for p in r] for r in poly])
    return polys


def geojson_bbox(gj: dict) -> list[float] | None:
    polys = _rings_from_geojson(gj)
    xs = [p[0] for poly in polys for r in poly for p in r]
    ys = [p[1] for poly in polys for r in poly for p in r]
    if not xs or not ys:
        return None
    return [min(xs), min(ys), max(xs), max(ys)]


def _ring_bbox(ring: list[tuple[float, float]]) -> tuple[float, float, float, float]:
    xs = [p[0] for p in ring]
    ys = [p[1] for p in ring]
    return (min(xs), min(ys), max(xs), max(ys)) if xs and ys else (0.0, 0.0, -1.0, -1.0)


def _poly_bbox(poly: list[list[tuple[float, float]]]) -> tuple[float, float, float, float]:
    return _ring_bbox(poly[0]) if poly else (0.0, 0.0, -1.0, -1.0)


def _in_ring(x: float, y: float, ring: list[tuple[float, float]], bbox: tuple[float, float, float, float] | None = None) -> bool:
    if bbox is not None and not (bbox[0] <= x <= bbox[2] and bbox[1] <= y <= bbox[3]):
        return False
    inside = False
    n = len(ring)
    for i in range(n):
        x1, y1 = ring[i]
        x2, y2 = ring[(i + 1) % n]
        if (y1 > y) != (y2 > y) and x < (x2 - x1) * (y - y1) / (y2 - y1) + x1:
            inside = not inside
    return inside


def _in_poly(x: float, y: float, poly: list[list[tuple[float, float]]], bbox: tuple[float, float, float, float] | None = None) -> bool:
    return bool(poly) and _in_ring(x, y, poly[0], bbox) and not any(_in_ring(x, y, h) for h in poly[1:])


def _rect_intersects_polys(w: float, s: float, e: float, n: float, polys: list, poly_bboxes: list | None = None) -> bool:
    if not polys:
        return True
    cx, cy = (w + e) / 2.0, (s + n) / 2.0
    pts = [(cx, cy), (w + 0.01, s + 0.01), (e - 0.01, s + 0.01), (e - 0.01, n - 0.01), (w + 0.01, n - 0.01)]
    for idx, poly in enumerate(polys):
        bb = poly_bboxes[idx] if poly_bboxes is not None else None
        if bb is not None and (bb[2] < w or bb[0] > e or bb[3] < s or bb[1] > n):
            continue
        if any(_in_poly(px, py, poly, bb) for px, py in pts):
            return True
        if any(w < vx < e and s < vy < n for r in poly for vx, vy in r):
            return True
    return False


def _cell_key(bounds: tuple[float, float, float, float]) -> str:
    w, s, e, n = bounds
    return f"{w:.5f}_{s:.5f}_{e:.5f}_{n:.5f}"


def _has_variation(variations: str, excluded: set[str]) -> bool:
    if not variations or not excluded:
        return False
    return any(v.strip().lower() in excluded for v in variations.split(",") if v.strip())


def edition_epoch_name(item: dict, layer_by: str = "year_imprint") -> str:
    y = item.get("date_on_map")
    imp = item.get("imprint_year")
    if layer_by == "year":
        return f"y{y}" if y is not None else "undated"
    if layer_by == "imprint":
        return f"imp{imp}" if imp is not None else (f"imp_none_y{y}" if y is not None else "imp_none")
    if y is not None and imp is not None:
        return f"y{y}_imp{imp}"
    return f"y{y}" if y is not None else "undated"


def _edition_layer_meta(item: dict, layer_by: str) -> tuple[str, int | None, int | None]:
    y = item.get("date_on_map")
    imp = item.get("imprint_year")
    name = edition_epoch_name(item, layer_by)
    if layer_by == "year":
        return (name, y, None)
    if layer_by == "imprint":
        return (name, None, imp)
    return (name, y, imp)


def _format_duration(seconds: float) -> str:
    s = max(1, int(round(seconds)))
    if s < 60:
        return f"~{s} sec"
    if s < 3600:
        return f"~{s / 60:.0f} min" if s >= 600 else f"~{s / 60:.1f} min"
    return f"~{s / 3600:.1f} hrs"


def select_editions(db_path: pathlib.Path, params: dict, work_dir: pathlib.Path | None = None) -> dict:
    """Query htmc.sqlite and apply edition filtering + per-cell winner ranking."""
    if not db_path.is_file():
        return {"error": f"Catalog database not found: {db_path}", "cells": [], "stats": {}}

    bbox = params.get("bbox")
    polygon_gj = params.get("polygon")
    selected_cells = set(params.get("selected_cells") or [])
    polys = _rings_from_geojson(polygon_gj) if polygon_gj else []
    if not bbox and polys:
        bbox = geojson_bbox(polygon_gj)
    if not bbox or len(bbox) != 4:
        return {"error": "Provide a bounding box, polygon, state, county, or saved region.", "cells": [], "stats": {}}

    w, s, e, n = [float(v) for v in bbox]
    if w >= e or s >= n:
        return {"error": "Invalid bounding box coordinates.", "cells": [], "stats": {}}

    band = params.get("band") or "24k"
    preset = BAND_PRESETS.get(band, BAND_PRESETS["24k"])
    scales = [int(x) for x in (params.get("scales") or preset["scales"])]
    grid_sizes = [g.strip().lower() for g in (params.get("grid_sizes") if params.get("grid_sizes") is not None else preset["grid_sizes"]) if g.strip()]
    excl_vars = {v.strip().lower() for v in (params.get("exclude_variations") if params.get("exclude_variations") is not None else DEFAULT_EXCLUDED_VARIATIONS) if v.strip()}
    year_min = params.get("year_min")
    year_max = params.get("year_max")
    standard_only = bool(params.get("standard_only", False))
    woodland_only = bool(params.get("woodland_only", False))
    blacklisted = {int(x) for x in (params.get("blacklisted") or [])}
    pinned = {str(k): int(v) for k, v in (params.get("pinned") or {}).items()}

    rule = params.get("rule") or "latest"
    series_from = int(params.get("year_from") or 1950)
    series_to = int(params.get("year_to") or 1959)
    decade = int(params.get("decade") or 1950)
    target_year = int(params.get("target_year") or params.get("edition_year") or 1975)
    try:
        year_bias = max(-1.0, min(1.0, float(params.get("year_bias") or 0.0)))
    except (TypeError, ValueError):
        year_bias = 0.0
    edition_year = int(params["edition_year"]) if params.get("edition_year") not in (None, "") else None
    edition_imprint = int(params["edition_imprint"]) if params.get("edition_imprint") not in (None, "") else None
    layer_by = params.get("layer_by") or "year_imprint"
    selected_epochs = set(params.get("selected_epochs") or [])
    custom_years = [int(y) for y in (params.get("custom_years") or [])]
    custom_rank = {y: idx for idx, y in enumerate(custom_years)}

    is_country = bool(params.get("is_country", False))
    state_name = (params.get("state_name") or "").strip()
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    try:
        placeholders = ",".join("?" for _ in scales) if scales else "0"
        extra = ""
        sql_params: list = [w, e, s, n, *scales]
        if is_country:
            ex_ph = ",".join("?" for _ in CONUS_EXCLUDE)
            extra = f" AND s.state NOT IN ({ex_ph})"
            sql_params.extend(sorted(CONUS_EXCLUDE))
        elif state_name and not polys:
            extra = " AND s.state = ?"
            sql_params.append(state_name)
        sql = (
            "SELECT s.scan_id, s.map_name, s.state, s.scale, s.west, s.south, s.east, s.north, "
            "s.date_on_map, s.imprint_year, s.datum, s.projection, s.print_release, s.publishers, "
            "s.grid_size, s.geotiff_url, s.variations "
            "FROM sheets s JOIN sheets_rtree r ON s.scan_id = r.id "
            f"WHERE r.maxx > ? AND r.minx < ? AND r.maxy > ? AND r.miny < ? AND s.scale IN ({placeholders}){extra}"
        )
        rows = conn.execute(sql, sql_params).fetchall()
    finally:
        conn.close()

    by_cell: dict[str, list[dict]] = collections.defaultdict(list)
    all_cells_bounds: dict[str, tuple[float, float, float, float]] = {}
    poly_bboxes = [_poly_bbox(p) for p in polys] if polys else []
    poly_hit: dict[str, bool] = {}

    for row in rows:
        rw, rs, re_, rn = float(row["west"]), float(row["south"]), float(row["east"]), float(row["north"])
        if not (rw < e and re_ > w and rs < n and rn > s):
            continue
        gs = (row["grid_size"] or "").strip()
        if grid_sizes and gs.lower() not in grid_sizes:
            continue
        url_val = (row["geotiff_url"] or "").strip()
        if not (url_val.startswith("http://") or url_val.startswith("https://")):
            continue
        ck = _cell_key((rw, rs, re_, rn))
        if selected_cells and ck not in selected_cells:
            continue
        if polys:
            hit = poly_hit.get(ck)
            if hit is None:
                hit = _rect_intersects_polys(rw, rs, re_, rn, polys, poly_bboxes)
                poly_hit[ck] = hit
            if not hit:
                continue
        all_cells_bounds[ck] = (rw, rs, re_, rn)
        item = {
            "scan_id": int(row["scan_id"]),
            "map_name": row["map_name"],
            "state": row["state"],
            "scale": int(row["scale"]),
            "bounds": [rw, rs, re_, rn],
            "date_on_map": row["date_on_map"],
            "imprint_year": row["imprint_year"],
            "datum": row["datum"],
            "projection": row["projection"],
            "print_release": row["print_release"],
            "publishers": row["publishers"],
            "grid_size": gs,
            "geotiff_url": row["geotiff_url"],
            "variations": row["variations"] or "",
        }
        by_cell[ck].append(item)

    def eligible(item: dict) -> bool:
        if item["scan_id"] in blacklisted:
            return False
        if _has_variation(item["variations"], excl_vars):
            return False
        yr = item["date_on_map"]
        if yr is None:
            return False
        if year_min is not None and yr < int(year_min):
            return False
        if year_max is not None and yr > int(year_max):
            return False
        if standard_only and (item["print_release"] or "").lower() != "standard":
            return False
        if woodland_only and "woodland" not in (item["variations"] or "").lower():
            return False
        if rule == "decade" and not (decade <= yr <= decade + 9):
            return False
        if rule == "edition":
            if edition_year is not None and yr != edition_year:
                return False
            if edition_imprint is not None and item["imprint_year"] != edition_imprint:
                return False
        if rule == "custom_order" and custom_rank and yr not in custom_rank:
            return False
        if rule == "all_editions" and selected_epochs:
            if edition_epoch_name(item, layer_by) not in selected_epochs:
                return False
        return True

    def _nearest_year_score(y: int, is_rev: bool) -> tuple[int, int, int, int]:
        delta = y - target_year
        if delta == 0:
            wrong_side, eff_dist = False, 0.0
        elif year_bias <= -0.999:
            wrong_side, eff_dist = delta > 0, float(abs(delta))
        elif year_bias >= 0.999:
            wrong_side, eff_dist = delta < 0, float(abs(delta))
        elif year_bias < 0.0:
            wrong_side = False
            eff_dist = float(-delta) if delta < 0 else float(delta) / (1.0 + year_bias)
        elif year_bias > 0.0:
            wrong_side = False
            eff_dist = float(delta) if delta > 0 else float(-delta) / (1.0 - year_bias)
        else:
            wrong_side, eff_dist = False, float(abs(delta))
        return (int(wrong_side), int(round(eff_dist * 1_000_000.0)), int(is_rev), y)

    def rank_key(item: dict):
        yr = item["date_on_map"] or 0
        has_wood = 1 if "woodland" in (item["variations"] or "").lower() else 0
        std = 1 if (item["print_release"] or "") == "Standard" else 0
        imp = item["imprint_year"] or 0
        sid = item["scan_id"]
        if rule == "earliest":
            return (-yr, has_wood, std, -imp, -sid)
        if rule == "series":
            dist = 0 if series_from <= yr <= series_to else (series_from - yr if yr < series_from else yr - series_to)
            return (-dist, yr, has_wood, std, imp, sid)
        if rule == "nearest":
            cands = [_nearest_year_score(int(yr), False)]
            if item["imprint_year"] is not None and int(item["imprint_year"]) != int(yr):
                cands.append(_nearest_year_score(int(item["imprint_year"]), True))
            best = min(cands, key=lambda t: (t[0], t[1], t[2]))
            dir_mul = -1 if year_bias < 0.0 else 1
            return (-best[0], -best[1], -best[2], dir_mul * best[3], has_wood, std, dir_mul * yr, dir_mul * imp, sid)
        if rule == "custom_order" and custom_rank:
            # Lower index in custom_years is higher priority.
            return (-custom_rank[yr], has_wood, std, imp, sid)
        return (yr, has_wood, std, imp, sid)

    cells_out = []
    blocks_agg: dict[tuple[float, float], dict] = {}
    year_hist: collections.Counter[int] = collections.Counter()
    avail_year_hist: collections.Counter[int] = collections.Counter()
    winner_ids: set[int] = set()
    covered = 0
    est_cog = est_dl = 0.0
    total_cells = len(all_cells_bounds)
    cell_rows: list[tuple[tuple[float, float, float, float], bool, int | None]] = []
    render_limit = int(params.get("render_limit") or 2000)
    detail_limit = int(params.get("detail_limit") or 1500)
    use_blocks = total_cells > render_limit
    include_editions = (not use_blocks) and (total_cells <= detail_limit)

    for ck, bounds in sorted(all_cells_bounds.items()):
        cands = by_cell[ck]
        for c in cands:
            if c["date_on_map"] is not None and not _has_variation(c["variations"], excl_vars):
                avail_year_hist[int(c["date_on_map"])] += 1

        pin_id = pinned.get(ck)
        winner = next((c for c in cands if c["scan_id"] == pin_id and c["scan_id"] not in blacklisted), None) if pin_id else None
        if winner is None:
            pool = [c for c in cands if eligible(c)]
            if pool:
                winner = max(pool, key=rank_key)

        if winner is not None:
            covered += 1
            c_mb, d_mb, _z = est_cell_sizes(bounds, float(winner["scale"] or 24000))
            est_cog += c_mb
            est_dl += d_mb
            winner_ids.add(int(winner["scan_id"]))
            if winner["date_on_map"] is not None:
                year_hist[int(winner["date_on_map"])] += 1

        if use_blocks:
            cell_rows.append((bounds, winner is not None, int(winner["date_on_map"]) if winner is not None and winner["date_on_map"] is not None else None))
        else:
            cell_entry = {
                "cell_key": ck,
                "bounds": list(bounds),
                "total_editions": len(cands),
                "winner": winner,
            }
            if include_editions:
                cell_entry["editions"] = sorted(cands, key=lambda c: (-(c["date_on_map"] or 0), -(c["imprint_year"] or 0), -c["scan_id"]))
            cells_out.append(cell_entry)

    blocks_out = []
    if use_blocks:
        # the blocks scripts/blocks.py would build (adaptive packing of true footprints)
        fps = [block_packing.fp_round(b) for b, _, _ in cell_rows]
        packed = block_packing.pack_blocks(sorted(set(fps)))
        owner = {fp: i for i, blk in enumerate(packed) for fp in blk["cells"]}
        agg = [{"total": 0, "covered": 0, "years": []} for _ in packed]
        for fp, (_, cov, yr) in zip(fps, cell_rows):
            info = agg[owner[fp]]
            info["total"] += 1
            if cov:
                info["covered"] += 1
                if yr is not None:
                    info["years"].append(yr)
        for blk, info in zip(packed, agg):
            yrs = sorted(info["years"])
            bw, bs, be, bn = block_packing.block_bbox(blk["cells"])
            blocks_out.append({
                "block_id": block_packing.block_name("", blk["anchor"]).lstrip("_"),
                "bounds": [bw, bs, be, bn],
                "total_cells": info["total"],
                "covered_cells": info["covered"],
                "median_year": yrs[len(yrs) // 2] if yrs else None,
                "weight": round(block_packing.block_weight(blk["cells"]), 1),
            })

    coverage_pct = round(100.0 * covered / total_cells, 1) if total_cells else 0.0
    years_used = sorted(year_hist)

    # Summarize every distinct year / (year, imprint) dataset layer in the AOI.
    ed_groups: dict[str, dict] = {}
    for ck, cands in by_cell.items():
        for c in cands:
            if c["scan_id"] in blacklisted or _has_variation(c["variations"], excl_vars):
                continue
            if c["date_on_map"] is None:
                continue
            if year_min is not None and c["date_on_map"] < int(year_min):
                continue
            if year_max is not None and c["date_on_map"] > int(year_max):
                continue
            if standard_only and (c["print_release"] or "").lower() != "standard":
                continue
            if woodland_only and "woodland" not in (c["variations"] or "").lower():
                continue
            ename, ey, eimp = _edition_layer_meta(c, layer_by)
            grp = ed_groups.setdefault(ename, {"epoch": ename, "year": ey, "imprint": eimp, "cells": set(), "scans": 0})
            grp["cells"].add(ck)
            grp["scans"] += 1
    edition_layers = [
        {"epoch": g["epoch"], "year": g["year"], "imprint": g["imprint"], "cells": len(g["cells"]), "scans": g["scans"]}
        for g in sorted(ed_groups.values(), key=lambda g: (g["year"] or 0, g["imprint"] or 0, g["epoch"]))
    ]

    # Estimate build duration (accounting for shared download cache, tiff-backed QA/grid,
    # batched seam transforms, multi-layer all_editions factor, and virtual combine VRT).
    cached_scans = 0
    if work_dir is not None and winner_ids:
        dl_cache = work_dir / "cache" / "downloads"
        if dl_cache.is_dir():
            sample_ids = list(winner_ids)[:500]
            hits = sum(1 for sid in sample_ids if (dl_cache / f"{sid}.tif").is_file())
            cached_scans = round(hits * len(winner_ids) / len(sample_ids))
    missing_dl = max(0, covered - cached_scans)
    selected_epochs = params.get("selected_epochs") or []
    n_layers = (len(selected_epochs) if selected_epochs else len(edition_layers)) if rule == "all_editions" else 1
    n_layers = max(1, n_layers)
    # Multi-layer builds clip each unique scan once when same scan appears, else scale sublinearly.
    layer_factor = 1.0 + 0.35 * min(n_layers - 1, 20)
    dl_secs = missing_dl * 0.9 if covered else 0.0
    # Post-optimization throughput: ~2.6s/quad effective wall (clip+QA+mosaic+publish at 4 jobs)
    proc_secs = covered * 2.6 * layer_factor if covered else 0.0
    comb_secs = (covered * 0.12 + 30.0) if (is_country or state_name or use_blocks) and covered else 0.0
    total_secs = max(dl_secs, proc_secs * 0.35) + proc_secs * 0.65 + comb_secs if covered else 0.0

    return {
        "bbox": [w, s, e, n],
        "render_mode": "blocks" if use_blocks else "cells",
        "cells": cells_out,
        "blocks": blocks_out,
        "include_editions": include_editions,
        "edition_layers": edition_layers,
        "stats": {
            "total_cells": total_cells,
            "covered_cells": covered,
            "missing_cells": total_cells - covered,
            "coverage_pct": coverage_pct,
            "total_candidates": sum(len(v) for v in by_cell.values()),
            "year_min": years_used[0] if years_used else None,
            "year_max": years_used[-1] if years_used else None,
            "est_download_mb": round(est_dl, 1),
            "est_cog_mb": round(est_cog, 1),
            "est_time": {
                "total_seconds": round(total_secs),
                "label": _format_duration(total_secs) if covered else "0 sec",
                "download_seconds": round(dl_secs),
                "process_seconds": round(proc_secs + comb_secs),
                "cached_scans": cached_scans,
                "missing_downloads": missing_dl,
                "layers_count": n_layers,
            },
            "year_hist": dict(sorted(year_hist.items())),
            "available_year_hist": dict(sorted(avail_year_hist.items())),
        },
    }


def build_editions_dataset(db_path: pathlib.Path, params: dict) -> dict:
    """Collect every eligible scan across all years & imprint revisions for the selected AOI."""
    res = select_editions(db_path, {**params, "rule": "latest", "render_limit": 200000, "detail_limit": 200000})
    if "error" in res and not res.get("cells"):
        return res
    layer_by = params.get("layer_by") or "year_imprint"
    excl_vars = {v.strip().lower() for v in (params.get("exclude_variations") if params.get("exclude_variations") is not None else DEFAULT_EXCLUDED_VARIATIONS) if v.strip()}
    blacklisted = {int(x) for x in (params.get("blacklisted") or [])}
    rows = []
    for cell in res.get("cells", []):
        for ed in cell.get("editions", []):
            if ed["scan_id"] in blacklisted or _has_variation(ed["variations"], excl_vars):
                continue
            b = ed["bounds"]
            rows.append({
                "scan_id": ed["scan_id"],
                "map_name": ed["map_name"],
                "state": ed["state"],
                "cell_key": cell["cell_key"],
                "west": b[0],
                "south": b[1],
                "east": b[2],
                "north": b[3],
                "scale": ed["scale"],
                "date_on_map": ed["date_on_map"],
                "imprint_year": ed["imprint_year"],
                "datum": ed["datum"],
                "print_release": ed["print_release"],
                "variations": ed["variations"],
                "epoch_year_imprint": edition_epoch_name(ed, "year_imprint"),
                "epoch_year": edition_epoch_name(ed, "year"),
                "epoch_imprint": edition_epoch_name(ed, "imprint"),
                "geotiff_url": ed["geotiff_url"],
            })
    rows.sort(key=lambda r: (r["date_on_map"] or 0, r["imprint_year"] or 0, r["cell_key"], r["scan_id"]))
    return {
        "aoi_name": sanitize_name(params.get("aoi_name") or "custom_aoi"),
        "band": params.get("band") or "24k",
        "layer_by": layer_by,
        "total_scans": len(rows),
        "total_cells": res["stats"]["total_cells"],
        "layers": res.get("edition_layers", []),
        "editions": rows,
    }


def build_editions_dataset_pdf_bytes(ds: dict) -> bytes:
    """Build a multi-page PDF summary report of an AOI's editions dataset."""
    aoi = ds.get("aoi_name") or "aoi"
    rep = PdfReport(
        f"Editions Dataset Report: {aoi}",
        f"Band: {ds.get('band', '24k')} | Layer grouping: {ds.get('layer_by', 'year_imprint')}",
        tool="gui / editions_dataset",
    )
    layers = ds.get("layers", [])
    rows = ds.get("editions", [])
    rep.facts([
        ("AOI", aoi),
        ("band", ds.get("band", "24k")),
        ("total cells", ds.get("total_cells", 0)),
        ("total candidate scans", ds.get("total_scans", len(rows))),
        ("distinct year layers", len(layers)),
        ("grouping", ds.get("layer_by", "year_imprint")),
    ])
    if layers:
        rep.heading("Year-type layers available in AOI")
        rep.table(
            ["epoch layer", "map year", "imprint", "cells", "scans"],
            [2.0, 0.9, 0.9, 0.8, 0.8],
            [[l.get("epoch"), l.get("year") or "-", l.get("imprint") or "-", l.get("cells", 0), l.get("scans", 0)] for l in layers[:80]],
        )
    if rows:
        rep.heading("Editions catalog (sample)")
        rep.table(
            ["scan_id", "map_name", "year", "imprint", "layer_key", "datum"],
            [1.0, 2.0, 0.7, 0.8, 1.6, 0.8],
            [[r.get("scan_id"), r.get("map_name"), r.get("date_on_map") or "-", r.get("imprint_year") or "-", r.get("epoch_year_imprint"), r.get("datum")] for r in rows[:80]],
        )
    return rep.render_bytes()


def write_editions_dataset(db_path: pathlib.Path, params: dict, out_dir: pathlib.Path) -> tuple[pathlib.Path, pathlib.Path, int]:
    """Write editions_dataset.{json,csv} and reports/pdf/editions_dataset_report.pdf into <work>/<aoi_name>/."""
    ds = build_editions_dataset(db_path, params)
    out_dir.mkdir(parents=True, exist_ok=True)
    json_path = out_dir / "editions_dataset.json"
    csv_path = out_dir / "editions_dataset.csv"
    pdf_path = out_dir / "reports" / "pdf" / "editions_dataset_report.pdf"
    json_path.write_text(json.dumps(ds, indent=1))
    rows = ds.get("editions", [])
    cols = [
        "scan_id", "map_name", "state", "cell_key", "west", "south", "east", "north", "scale",
        "date_on_map", "imprint_year", "datum", "print_release", "variations",
        "epoch_year_imprint", "epoch_year", "epoch_imprint", "geotiff_url",
    ]
    buf = io.StringIO()
    wr = csv.DictWriter(buf, fieldnames=cols)
    wr.writeheader()
    wr.writerows(rows)
    csv_path.write_text(buf.getvalue())
    pdf_path.parent.mkdir(parents=True, exist_ok=True)
    pdf_path.write_bytes(build_editions_dataset_pdf_bytes(ds))
    return json_path, csv_path, len(rows)


def build_toml(params: dict, work_dir_str: str = "~/histopo-work") -> str:
    """Render a valid histopo TOML config from GUI parameters."""
    aoi_name = sanitize_name(params.get("aoi_name") or "custom_aoi")
    geoid = str(params.get("geoid") or "00000")
    band = params.get("band") or "24k"
    preset = BAND_PRESETS.get(band, BAND_PRESETS["24k"])
    scales = [int(x) for x in (params.get("scales") or preset["scales"])]
    grid_sizes = params.get("grid_sizes") if params.get("grid_sizes") is not None else preset["grid_sizes"]
    excl = params.get("exclude_variations")
    if excl is None:
        excl = ["OrthophotoQuad", "OrthophotoMap", "Planimetric"]

    rule = params.get("rule") or "latest"
    if rule == "all_editions":
        layers_to_build = params.get("edition_layers_to_build") or []
        blocks = []
        for lyr in layers_to_build:
            ename = sanitize_name(lyr.get("epoch") or "edition")
            lines = [f'[[epochs]]', f'name = "{ename}"', 'rule = "edition"']
            if lyr.get("year") is not None:
                lines.append(f'year = {int(lyr["year"])}')
            if lyr.get("imprint") is not None:
                lines.append(f'imprint = {int(lyr["imprint"])}')
            blocks.append("\n".join(lines))
        epoch_block = ("\n\n".join(blocks) + "\n") if blocks else '[[epochs]]\nname = "latest"\nrule = "latest"\n'
    elif rule == "edition":
        y = params.get("edition_year")
        imp = params.get("edition_imprint")
        parts = []
        lines = ["[[epochs]]"]
        if y not in (None, ""):
            parts.append(f"y{int(y)}")
        if imp not in (None, ""):
            parts.append(f"imp{int(imp)}")
        ename = "_".join(parts) or "edition"
        lines.extend([f'name = "{ename}"', 'rule = "edition"'])
        if y not in (None, ""):
            lines.append(f"year = {int(y)}")
        if imp not in (None, ""):
            lines.append(f"imprint = {int(imp)}")
        epoch_block = "\n".join(lines) + "\n"
    elif rule == "custom_order":
        # Map custom year order to earliest/latest or series bounds for histopo TOML;
        # per-cell winners can also be pinned in overrides.toml.
        custom_years = [int(y) for y in (params.get("custom_years") or [])]
        if custom_years:
            epoch_block = (
                f'[[epochs]]\nname = "custom"\nrule = "series"\n'
                f"from = {min(custom_years)}\nto = {max(custom_years)}\n"
            )
        else:
            epoch_block = '[[epochs]]\nname = "latest"\nrule = "latest"\n'
    elif rule == "series":
        y0, y1 = int(params.get("year_from") or 1950), int(params.get("year_to") or 1959)
        epoch_block = f'[[epochs]]\nname = "{y0}_{y1}"\nrule = "series"\nfrom = {min(y0, y1)}\nto = {max(y0, y1)}\n'
    elif rule == "nearest":
        ty = int(params.get("target_year") or 1975)
        try:
            bias = max(-1.0, min(1.0, float(params.get("year_bias") or 0.0)))
        except (TypeError, ValueError):
            bias = 0.0
        lines = ["[[epochs]]", f'name = "nearest_{ty}"', 'rule = "nearest"', f"year = {ty}"]
        if abs(bias) > 1e-9:
            lines.append(f"bias = {round(bias, 3)}")
        epoch_block = "\n".join(lines) + "\n"
    elif rule == "decade":
        dec = int(params.get("decade") or 1950)
        epoch_block = f'[[epochs]]\nname = "{dec}s"\nrule = "decade"\ndecade = {dec}\n'
    elif rule == "earliest":
        epoch_block = '[[epochs]]\nname = "earliest"\nrule = "earliest"\n'
    else:
        epoch_block = '[[epochs]]\nname = "latest"\nrule = "latest"\n'

    decade_policy = "partial" if (params.get("decade_policy") == "partial" or rule in ("edition", "all_editions")) else "strict"
    prune_clipped = "true" if params.get("prune_clipped", False) else "false"
    keep_downloads = "true" if params.get("keep_downloads", True) else "false"
    remove_red_grid = "true" if params.get("remove_red_grid", False) else "false"

    excl_toml = json.dumps(list(excl))
    if band == "multiscale":
        band_blocks = []
        for mb in MULTISCALE_BANDS:
            band_blocks.append(
                f'[[bands]]\nname = "{mb["name"]}"\nscales = {json.dumps(mb["scales"])}\n'
                f'visible_below = {mb["visible_below"]}\n'
                f'grid_sizes = {json.dumps(mb["grid_sizes"])}\nexclude_variations = {excl_toml}'
            )
        bands_toml = "\n\n".join(band_blocks)
    else:
        gs_toml = json.dumps(list(grid_sizes))
        scales_toml = json.dumps(scales)
        fb_extra = (
            '\nfallback_scales = [48000, 50000, 62500, 63360]\nfallback_grid_sizes = ["15 X 15 Minute"]'
            if band == "24k"
            else ""
        )
        bands_toml = f'[[bands]]\nname = "{band}"\nscales = {scales_toml}\ngrid_sizes = {gs_toml}\nexclude_variations = {excl_toml}{fb_extra}'

    return f"""# Generated by OpenTopoMosaic Planner GUI
work_dir = "{work_dir_str}"
decade_policy = "{decade_policy}"

[aoi]
name = "{aoi_name}"
geoid = "{geoid}"

[catalog]
bulk_url = "https://thor-f5.er.usgs.gov/ngtoc/metadata/misc/topomaps_all.zip"
tnm_api_url = "https://tnmaccess.nationalmap.gov/api/v1/products"
max_age_days = 30

{bands_toml}

{epoch_block}
[fetch]
concurrency = 16
keep_downloads = {keep_downloads}
retries = 4
timeout_secs = 600
max_pending = 32

[clip]
jobs = 4
threads_per_job = 2
resampling = "auto"
densify = 100
upsample_tolerance = 0.10

[mosaic]
jpeg_quality = 85
prune_clipped = {prune_clipped}
remove_grid = true
remove_red_grid = {remove_red_grid}

[qa]
white_threshold = 235
collar_max_px = 1
offset_max_px = 2.0
seam_max_px = 1

[mosaic.color]
enabled = true
"""


def build_aoi_geojson(params: dict) -> dict:
    """Build an AOI GeoJSON matching histopo-select's expectations."""
    if params.get("polygon"):
        return params["polygon"]
    selected_cells = params.get("selected_cells_bounds") or []
    if selected_cells:
        e = 0.0005
        coords = [
            [[[w + e, s + e], [east - e, s + e], [east - e, n - e], [w + e, n - e], [w + e, s + e]]]
            for w, s, east, n in selected_cells
        ]
        return {
            "type": "FeatureCollection",
            "features": [{"type": "Feature", "properties": {"source": "gui"}, "geometry": {"type": "MultiPolygon", "coordinates": coords}}],
        }
    w, s, east, n = [float(v) for v in params["bbox"]]
    return {
        "type": "FeatureCollection",
        "features": [{
            "type": "Feature",
            "properties": {"source": "gui"},
            "geometry": {"type": "Polygon", "coordinates": [[[w, s], [east, s], [east, n], [w, n], [w, s]]]},
        }],
    }


def _disk_stats(path: pathlib.Path) -> dict:
    try:
        probe = path if path.exists() else path.parent
        while not probe.exists() and probe != probe.parent:
            probe = probe.parent
        du = shutil.disk_usage(str(probe))
        return {"free_gb": round(du.free / (1024 ** 3), 1), "total_gb": round(du.total / (1024 ** 3), 1)}
    except Exception:
        return {"free_gb": None, "total_gb": None}


def build_overrides_toml(params: dict) -> str:
    blacklist = sorted({int(x) for x in (params.get("blacklisted") or [])})
    qa_accept = sorted({int(x) for x in (params.get("qa_accept") or [])})
    pinned = params.get("pinned") or {}
    rule = params.get("rule") or "latest"
    epoch_name = (
        "custom" if rule == "custom_order"
        else f"nearest_{int(params.get('target_year') or 1975)}" if rule == "nearest"
        else f"{params.get('year_from', 1950)}_{params.get('year_to', 1959)}" if rule == "series"
        else f"{params.get('decade', 1950)}s" if rule == "decade"
        else "earliest" if rule == "earliest"
        else "latest"
    )
    lines = [
        "# Generated by OpenTopoMosaic Planner GUI — see crates/core/src/overrides.rs",
        f"blacklist = {json.dumps(blacklist)}",
        f"qa_accept = {json.dumps(qa_accept)}",
    ]
    # Also pin custom_order winners when custom_years is specified so exact stack wins in histopo.
    pin_ids = set(int(v) for v in pinned.values())
    if rule == "custom_order" and params.get("custom_pins"):
        pin_ids.update(int(v) for v in params["custom_pins"])
    for sid in sorted(pin_ids):
        lines.extend(["[[force_edition]]", f'epoch = "{epoch_name}"', f"scan_id = {sid}"])
    for fd in params.get("force_datum") or []:
        if fd.get("scan_id") and fd.get("datum"):
            lines.extend(["[[force_datum]]", f'scan_id = {int(fd["scan_id"])}', f'datum = "{fd["datum"]}"'])
    return "\n".join(lines) + "\n"


def _parse_stage_progress(line: str, cur_pct: int, cur_label: str) -> tuple[int, str]:
    low = line.lower()
    m = re.search(r"\[(\d+)\s*/\s*(\d+)\]", line)
    if m:
        cur, tot = int(m.group(1)), int(m.group(2))
        if tot > 0:
            pct = min(98, max(cur_pct, int(round(100.0 * cur / tot))))
            return pct, f"Block {cur}/{tot}"
    for tag, pct, lbl in [
        ("== stage plan", 10, "Planning"),
        ("[plan]", 15, "Planning"),
        ("== stage fetch", 28, "Fetching & Clipping"),
        ("[fetch]", 38, "Fetching"),
        ("[clip]", 52, "Clipping"),
        ("== stage qa", 65, "QA Checks"),
        ("[qa]", 72, "QA Checks"),
        ("== stage mosaic", 80, "Mosaicking & Seams"),
        ("[mosaic]", 88, "Mosaicking"),
        ("== stage publish", 94, "Publishing"),
        ("[publish]", 96, "Publishing"),
        ("[combine]", 92, "Combining Blocks"),
        ("[export]", 96, "Exporting Tiles"),
        ("[clean", 95, "Cleaning Cache"),
    ]:
        if tag in low:
            return max(cur_pct, pct), lbl
    return cur_pct, cur_label


class RunnerState:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.proc: subprocess.Popen | None = None
        self.lines: collections.deque[str] = collections.deque(maxlen=400)
        self.status = "idle"
        self.cmd = ""
        self.exit_code: int | None = None
        self.progress_pct = 0
        self.progress_label = "Idle"
        self.tracker: ProgressTracker | None = None
        self.cancelled = False
        self.started_at: float | None = None

    def start(self, cmd: list[str], cwd: pathlib.Path, meta: dict | None = None) -> tuple[bool, str]:
        with self.lock:
            if self.proc is not None and self.proc.poll() is None:
                return False, "A histopo process is already running."
            self.lines.clear()
            self.status = "running"
            self.cmd = " ".join(cmd)
            self.exit_code = None
            self.progress_pct = 5
            self.progress_label = "Starting…"
            self.cancelled = False
            self.started_at = time.time()
            self.tracker = ProgressTracker(meta or {"kind": "other", "title": " ".join(cmd[:3])}, self.started_at)
            self.proc = subprocess.Popen(
                cmd,
                cwd=str(cwd),
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                bufsize=1,
            )
            t = threading.Thread(target=self._pump, args=(self.proc,), daemon=True)
            t.start()
            return True, self.cmd

    def _pump(self, proc: subprocess.Popen) -> None:
        assert proc.stdout is not None
        for line in proc.stdout:
            s = line.rstrip("\n")
            with self.lock:
                self.lines.append(s)
                if self.tracker is not None:
                    self.tracker.feed_line(s)
                self.progress_pct, self.progress_label = _parse_stage_progress(
                    s, self.progress_pct, self.progress_label
                )
        rc = proc.wait()
        with self.lock:
            self.exit_code = rc
            self.progress_pct = 100 if rc in (0, 1) else self.progress_pct
            self.status = "done" if rc == 0 else ("warning" if rc == 1 else "failed")
            self.progress_label = "Cancelled" if self.cancelled else f"Finished ({self.status})"

    def snapshot(self) -> dict:
        with self.lock:
            tracker, running = self.tracker, self.status == "running"
            exit_code, cancelled = self.exit_code, self.cancelled
            started = self.started_at
            status, rc_now, label, pct_now = self.status, self.exit_code, self.progress_label, self.progress_pct
        # The tracker reads files (cached ~1 s): keep that outside the runner lock.
        progress = tracker.snapshot(running, exit_code, cancelled) if tracker is not None else None
        with self.lock:
            return {
                "cancelled": cancelled,
                "started_at": started,
                "progress": progress,
                "status": status,
                "cmd": self.cmd,
                "exit_code": rc_now,
                "progress_pct": pct_now,
                "progress_label": label,
                "lines": list(self.lines),
            }

    def stop(self) -> tuple[bool, str]:
        with self.lock:
            if self.proc is None or self.proc.poll() is not None:
                return False, "No active run to stop."
            self.proc.terminate()
            self.lines.append("--- Run cancelled by user (SIGTERM) ---")
            self.progress_label = "Cancelled"
            self.cancelled = True
            return True, "Sent stop signal."


class GuiHandler(http.server.BaseHTTPRequestHandler):
    server_version = "histopo-gui/0.1"

    def log_message(self, fmt: str, *args) -> None:
        pass  # Keep console clean; only errors/startup printed.

    def _send_json(self, payload: dict, status: int = 200) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _read_json(self) -> dict:
        n = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(n) if n > 0 else b"{}"
        return json.loads(raw.decode("utf-8"))

    def do_GET(self) -> None:
        parsed = urllib.parse.urlparse(self.path)
        ctx = self.server.ctx  # type: ignore[attr-defined]
        if parsed.path == "/":
            html = (ctx["repo"] / "scripts" / "gui.html").read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(html)))
            self.end_headers()
            self.wfile.write(html)
            return

        if parsed.path == "/api/info":
            cat_root = ctx["catalog_work"]
            db_path = cat_root / "catalog" / "htmc.sqlite"
            if not db_path.is_file():
                db_path = ctx["work"] / "catalog" / "htmc.sqlite"
            states = []
            catalog_summary = {"exists": db_path.is_file(), "rows": 0, "year_min": None, "year_max": None}
            if db_path.is_file():
                conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
                try:
                    states = [r[0] for r in conn.execute("SELECT DISTINCT state FROM sheets WHERE state != '' ORDER BY state")]
                    row = conn.execute("SELECT count(*), min(date_on_map), max(date_on_map) FROM sheets WHERE date_on_map IS NOT NULL").fetchone()
                    catalog_summary.update({"rows": row[0], "year_min": row[1], "year_max": row[2]})
                finally:
                    conn.close()
            regions_set = set()
            for rd in (ctx["work"] / "cache" / "regions", ctx["work"] / "regions", cat_root / "cache" / "regions", cat_root / "regions"):
                if rd.is_dir():
                    regions_set.update(p.stem for p in rd.glob("*.geojson"))
            regions = sorted(regions_set)
            configs = sorted(p.name for p in (ctx["repo"] / "configs").glob("*.toml")) if (ctx["repo"] / "configs").is_dir() else []
            self._send_json({
                "work_dir": str(ctx["work"]),
                "catalog_work": str(cat_root),
                "repo_dir": str(ctx["repo"]),
                "disk": _disk_stats(ctx["work"]),
                "has_binary": (ctx["repo"] / "target" / "release" / "histopo").is_file(),
                "catalog": catalog_summary,
                "states": states,
                "saved_regions": regions,
                "configs": configs,
                "bands": list(BAND_PRESETS.keys()),
            })
            return

        if parsed.path == "/api/region":
            qs = urllib.parse.parse_qs(parsed.query)
            kind = (qs.get("kind") or [""])[0]
            val = (qs.get("value") or [""])[0].strip()
            if kind == "country":
                db_path = ctx["work"] / "catalog" / "htmc.sqlite"
                if not db_path.is_file():
                    self._send_json({"error": "Catalog not found"}, 404)
                    return
                conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
                try:
                    ex_ph = ",".join("?" for _ in CONUS_EXCLUDE)
                    row = conn.execute(
                        f"SELECT min(west), min(south), max(east), max(north) FROM sheets "
                        f"WHERE grid_size LIKE '7.5%' AND state NOT IN ({ex_ph}) "
                        "AND west >= -125.5 AND east <= -66.5 AND south >= 24.0 AND north <= 50.0",
                        sorted(CONUS_EXCLUDE),
                    ).fetchone()
                finally:
                    conn.close()
                if not row or row[0] is None:
                    self._send_json({"error": "No CONUS sheets found in catalog"}, 404)
                    return
                self._send_json({
                    "geojson": None,
                    "bbox": [row[0], row[1], row[2], row[3]],
                    "name": "conus",
                    "geoid": "CONUS",
                    "is_country": True,
                })
                return
            if kind == "saved":
                fname = f"{pathlib.Path(val).name}.geojson"
                p = ctx["work"] / "cache" / "regions" / fname
                if not p.is_file():
                    p = ctx["work"] / "regions" / fname
                if not p.is_file():
                    self._send_json({"error": f"Region not found: {p}"}, 404)
                    return
                gj = json.loads(p.read_text())
                self._send_json({"geojson": gj, "bbox": geojson_bbox(gj), "name": val})
                return
            if kind == "state":
                if not val:
                    self._send_json({"error": "Select a state"}, 400)
                    return
                slug = f"{val.lower().replace(' ', '_')}.geojson"
                reg_dir = ctx["work"] / "cache" / "regions"
                reg_p = reg_dir / slug
                legacy_p = ctx["work"] / "regions" / slug
                existing = reg_p if reg_p.is_file() else (legacy_p if legacy_p.is_file() else None)
                if existing is not None:
                    gj = json.loads(existing.read_text())
                    self._send_json({"geojson": gj, "bbox": geojson_bbox(gj), "name": val, "state_name": val, "geoid": "00"})
                    return
                # Fetch and cache the state boundary from Census TIGERweb so block-mode builds
                # include border quads cleanly. Fall back to catalog state bounds if offline.
                try:
                    safe = val.replace("'", "''")
                    where_q = urllib.parse.quote(f"NAME='{safe}'")
                    url = (
                        f"{TIGERWEB_STATE_URL}?where={where_q}"
                        "&outFields=STATE,NAME&outSR=4269&f=geojson"
                    )
                    req = urllib.request.Request(url, headers={"User-Agent": "histopo/0.1"})
                    with urllib.request.urlopen(req, timeout=20) as resp:
                        gj = json.loads(resp.read().decode("utf-8"))
                    feats = gj.get("features") or []
                    if feats:
                        single = {"type": "FeatureCollection", "features": [feats[0]]}
                        reg_dir.mkdir(parents=True, exist_ok=True)
                        reg_p.write_text(json.dumps(single))
                        geoid = str(feats[0].get("properties", {}).get("STATE") or "00")
                        self._send_json({"geojson": single, "bbox": geojson_bbox(single), "name": val, "state_name": val, "geoid": geoid})
                        return
                except Exception:
                    pass
                db_path = ctx["work"] / "catalog" / "htmc.sqlite"
                if not db_path.is_file():
                    self._send_json({"error": "Catalog not found"}, 404)
                    return
                conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
                try:
                    row = conn.execute(
                        "SELECT min(west), min(south), max(east), max(north) FROM sheets WHERE state = ?",
                        (val,),
                    ).fetchone()
                finally:
                    conn.close()
                if not row or row[0] is None:
                    self._send_json({"error": f"No sheets found for state {val}"}, 404)
                    return
                self._send_json({"geojson": None, "bbox": [row[0], row[1], row[2], row[3]], "name": val, "state_name": val, "geoid": "00"})
                return
            if kind == "county":
                if not val:
                    self._send_json({"error": "Provide a 5-digit county GEOID or county name"}, 400)
                    return
                if re.fullmatch(r"\d{5}", val):
                    where = f"GEOID='{val}'"
                else:
                    safe = val.upper().replace("'", "''")
                    where = f"UPPER(BASENAME) LIKE '%{safe}%' OR UPPER(NAME) LIKE '%{safe}%'"
                url = (
                    f"{TIGERWEB_COUNTY_URL}?where={urllib.parse.quote(where)}"
                    "&outFields=GEOID,NAME,STATE&outSR=4269&f=geojson"
                )
                try:
                    req = urllib.request.Request(url, headers={"User-Agent": "histopo/0.1"})
                    with urllib.request.urlopen(req, timeout=20) as resp:
                        gj = json.loads(resp.read().decode("utf-8"))
                    feats = gj.get("features") or []
                    if not feats:
                        self._send_json({"error": f"No county matched '{val}' in TIGERweb"}, 404)
                        return
                    first = {"type": "FeatureCollection", "features": [feats[0]]}
                    props = feats[0].get("properties", {})
                    self._send_json({
                        "geojson": first,
                        "bbox": geojson_bbox(first),
                        "geoid": props.get("GEOID", ""),
                        "name": props.get("NAME", val),
                        "matches": [f.get("properties", {}) for f in feats[:10]],
                    })
                except Exception as exc:
                    self._send_json({"error": f"TIGERweb lookup failed: {exc}"}, 502)
                return
            self._send_json({"error": "Unknown region kind"}, 400)
            return

        if parsed.path == "/api/run/status":
            self._send_json(ctx["runner"].snapshot())
            return

        if parsed.path == "/api/outputs":
            qs = urllib.parse.parse_qs(parsed.query)
            aoi_name = sanitize_name((qs.get("aoi") or ["custom_aoi"])[0])
            aoi_dir = ctx["work"] / aoi_name
            if not aoi_dir.is_dir():
                self._send_json({"exists": False, "rasters": [], "pmtiles": [], "pdfs": [], "quarantine": []})
                return
            rasters = sorted(
                [p.name for p in aoi_dir.glob("histopo_*.tif")] + [p.name for p in aoi_dir.glob("histopo_*.vrt")]
            )
            pmtiles = sorted(
                [p.name for p in aoi_dir.glob("histopo_*.pmtiles")] + [p.name for p in aoi_dir.glob("histopo_*.mbtiles")]
            )
            pdfs = []
            main_pdf = aoi_dir / f"histopo_{aoi_name}_report.pdf"
            if main_pdf.is_file():
                pdfs.append({"label": main_pdf.name, "rel": main_pdf.name})
            ds_pdf = aoi_dir / "reports" / "pdf" / "editions_dataset_report.pdf"
            if ds_pdf.is_file():
                pdfs.append({"label": ds_pdf.name, "rel": "reports/pdf/editions_dataset_report.pdf"})
            for p in sorted((aoi_dir / "reports" / "pdf").glob("*.pdf")) if (aoi_dir / "reports" / "pdf").is_dir() else []:
                if p.name != "editions_dataset_report.pdf":
                    pdfs.append({"label": p.name, "rel": f"reports/pdf/{p.name}"})
            q_items = []
            qp = aoi_dir / "reports" / "quarantine.json"
            if qp.is_file():
                try:
                    raw_q = json.loads(qp.read_text())
                    entries = raw_q.get("entries", raw_q if isinstance(raw_q, list) else [])
                    for e in entries[:40]:
                        sid = e.get("scan_id")
                        thumb = aoi_dir / "reports" / "quarantine" / f"{sid}.png"
                        q_items.append({
                            "scan_id": sid,
                            "stage": e.get("stage", ""),
                            "check": e.get("check", ""),
                            "detail": e.get("detail", ""),
                            "thumb_rel": f"reports/quarantine/{sid}.png" if thumb.is_file() else None,
                        })
                except Exception:
                    pass
            align_path = aoi_dir / "reports" / "alignment.json"
            self._send_json({
                "exists": True,
                "aoi": aoi_name,
                "rasters": rasters,
                "pmtiles": pmtiles,
                "pdfs": pdfs,
                "quarantine": q_items,
                "has_alignment": align_path.is_file(),
                "has_web": (aoi_dir / "web" / "index.html").is_file(),
            })
            return

        if parsed.path.startswith("/web/"):
            parts = urllib.parse.unquote(parsed.path[5:]).split("/", 1)
            aoi_name = sanitize_name(parts[0] if parts else "")
            rel = parts[1] if len(parts) > 1 and parts[1] else "web/index.html"
            aoi_dir = (ctx["work"] / aoi_name).resolve()
            target = (aoi_dir / rel).resolve()
            if not target.is_file() or not target.is_relative_to(aoi_dir):
                self._send_json({"error": "Web asset not found"}, 404)
                return
            ext = target.suffix.lower()
            ctype = {
                ".html": "text/html; charset=utf-8",
                ".json": "application/json",
                ".geojson": "application/geo+json",
                ".fgb": "application/octet-stream",
                ".pmtiles": "application/vnd.pmtiles",
                ".js": "application/javascript",
                ".css": "text/css",
            }.get(ext, "application/octet-stream")
            size = target.stat().st_size
            rng = self.headers.get("Range")
            if rng and rng.startswith("bytes="):
                m_r = re.match(r"bytes=(\d*)-(\d*)", rng)
                if m_r:
                    start = int(m_r.group(1)) if m_r.group(1) else 0
                    end = int(m_r.group(2)) if m_r.group(2) else size - 1
                    end = min(end, size - 1)
                    if 0 <= start <= end < size:
                        with target.open("rb") as fh:
                            fh.seek(start)
                            chunk = fh.read(end - start + 1)
                        self.send_response(206)
                        self.send_header("Content-Type", ctype)
                        self.send_header("Accept-Ranges", "bytes")
                        self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
                        self.send_header("Content-Length", str(len(chunk)))
                        self.end_headers()
                        self.wfile.write(chunk)
                        return
            raw = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            return

        if parsed.path == "/api/file":
            qs = urllib.parse.parse_qs(parsed.query)
            aoi_name = sanitize_name((qs.get("aoi") or ["custom_aoi"])[0])
            rel = (qs.get("rel") or [""])[0]
            aoi_dir = (ctx["work"] / aoi_name).resolve()
            target = (aoi_dir / rel).resolve()
            if not rel or not target.is_file() or not target.is_relative_to(aoi_dir):
                self._send_json({"error": "File not found"}, 404)
                return
            ext = target.suffix.lower()
            ctype = {
                ".pdf": "application/pdf",
                ".png": "image/png",
                ".json": "application/json",
                ".csv": "text/csv; charset=utf-8",
                ".md": "text/markdown; charset=utf-8",
            }.get(ext, "application/octet-stream")
            raw = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            return

        if parsed.path == "/api/cog_preview":
            qs = urllib.parse.parse_qs(parsed.query)
            aoi_name = sanitize_name((qs.get("aoi") or ["custom_aoi"])[0])
            name = (qs.get("name") or [""])[0]
            aoi_dir = (ctx["work"] / aoi_name).resolve()
            src = (aoi_dir / name).resolve()
            if not name or not src.is_file() or not src.is_relative_to(aoi_dir):
                self._send_json({"error": "Output raster not found"}, 404)
                return
            gdal_bin = os.environ.get("HISTOPO_GDAL_BIN", "/opt/homebrew/bin")
            ginfo = shutil.which("gdalinfo", path=f"{gdal_bin}:{os.environ.get('PATH', '')}") or "gdalinfo"
            gtrans = shutil.which("gdal_translate", path=f"{gdal_bin}:{os.environ.get('PATH', '')}") or "gdal_translate"
            try:
                info = json.loads(subprocess.check_output([ginfo, "-json", str(src)], text=True, timeout=30))
                coords = info.get("wgs84Extent", {}).get("coordinates", [[]])[0]
                lons = [p[0] for p in coords]
                lats = [p[1] for p in coords]
                if not lons or not lats:
                    raise ValueError("Missing wgs84Extent")
                bounds = [min(lats), min(lons), max(lats), max(lons)]  # Leaflet [[s,w],[n,e]]
                prev_dir = aoi_dir / "reports" / "tmp_preview"
                prev_dir.mkdir(parents=True, exist_ok=True)
                png = prev_dir / f"{src.name}.preview.png"
                if not png.is_file() or png.stat().st_mtime < src.stat().st_mtime:
                    subprocess.check_call([gtrans, "-q", "-of", "PNG", "-outsize", "1024", "0", str(src), str(png)], timeout=60)
                rel = f"reports/tmp_preview/{png.name}"
                self._send_json({"ok": True, "bounds_sw_ne": [[bounds[0], bounds[1]], [bounds[2], bounds[3]]], "image_url": f"/api/file?aoi={urllib.parse.quote(aoi_name)}&rel={urllib.parse.quote(rel)}"})
            except Exception as exc:
                self._send_json({"error": f"Preview generation failed: {exc}"}, 400)
            return

        self._send_json({"error": "Not found"}, 404)

    def do_POST(self) -> None:
        parsed = urllib.parse.urlparse(self.path)
        ctx = self.server.ctx  # type: ignore[attr-defined]
        body = self._read_json()

        if parsed.path == "/api/query":
            db_path = ctx["catalog_work"] / "catalog" / "htmc.sqlite"
            if not db_path.is_file():
                db_path = ctx["work"] / "catalog" / "htmc.sqlite"
            res = select_editions(db_path, body, work_dir=ctx["work"])
            self._send_json(res, 400 if "error" in res and not res.get("cells") else 200)
            return

        if parsed.path == "/api/set_work":
            raw_dir = (body.get("work_dir") or "").strip()
            if not raw_dir:
                self._send_json({"error": "Output directory cannot be empty"}, 400)
                return
            try:
                new_work = pathlib.Path(raw_dir).expanduser().resolve()
                new_work.mkdir(parents=True, exist_ok=True)
                src_cat = ctx["catalog_work"] / "catalog"
                dst_cat = new_work / "catalog"
                if src_cat.is_dir() and not dst_cat.exists():
                    dst_cat.symlink_to(src_cat)
                ctx["work"] = new_work
                self._send_json({"ok": True, "work_dir": str(new_work), "disk": _disk_stats(new_work)})
            except Exception as exc:
                self._send_json({"error": f"Failed to set output directory: {exc}"}, 400)
            return

        if parsed.path == "/api/choose_dir":
            if sys.platform != "darwin":
                self._send_json({"error": "Native folder picker is macOS-only; enter path directly."}, 400)
                return
            try:
                out = subprocess.check_output(
                    ["osascript", "-e", 'POSIX path of (choose folder with prompt "Select OpenTopoMosaic Output Directory")'],
                    text=True,
                    timeout=60,
                ).strip()
                self._send_json({"ok": True, "path": out.rstrip("/") or "/"})
            except Exception:
                self._send_json({"error": "Folder selection cancelled."}, 400)
            return

        if parsed.path == "/api/preview_config":
            toml_text = build_toml(body, str(ctx["work"]))
            overrides_text = build_overrides_toml(body)
            aoi_name = sanitize_name(body.get("aoi_name") or "custom_aoi")
            cfg_path = ctx["repo"] / "configs" / f"{aoi_name}.toml"
            self._send_json({
                "toml": toml_text,
                "overrides": overrides_text,
                "config_path": str(cfg_path),
                "plan_cmd": f"./target/release/histopo plan --config {cfg_path}",
                "run_cmd": f"./target/release/histopo run --config {cfg_path} --resume",
            })
            return

        if parsed.path == "/api/save":
            aoi_name = sanitize_name(body.get("aoi_name") or "custom_aoi")
            target_work = pathlib.Path(body["work_dir"]).expanduser().resolve() if body.get("work_dir") else ctx["work"]
            target_work.mkdir(parents=True, exist_ok=True)
            src_cat = ctx["catalog_work"] / "catalog"
            if src_cat.is_dir() and not (target_work / "catalog").exists():
                (target_work / "catalog").symlink_to(src_cat)
            ctx["work"] = target_work
            cfg_path = ctx["repo"] / "configs" / f"{aoi_name}.toml"
            aoi_dir = target_work / aoi_name
            aoi_dir.mkdir(parents=True, exist_ok=True)
            cfg_path.parent.mkdir(parents=True, exist_ok=True)

            cfg_path.write_text(build_toml(body, str(target_work)))
            (aoi_dir / "aoi.geojson").write_text(json.dumps(build_aoi_geojson(body), indent=2))
            (aoi_dir / "overrides.toml").write_text(build_overrides_toml(body))
            db_path = target_work / "catalog" / "htmc.sqlite"
            if not db_path.is_file():
                db_path = ctx["catalog_work"] / "catalog" / "htmc.sqlite"
            ds_json, ds_csv, ds_count = (None, None, 0)
            if db_path.is_file():
                j_p, c_p, ds_count = write_editions_dataset(db_path, body, aoi_dir)
                ds_json, ds_csv = str(j_p), str(c_p)
            state_arg = "CONUS" if body.get("is_country") else (body.get("state_name") or "")
            prune_flag = " --prune" if body.get("prune_clipped", True) else ""
            blocks_cmd = (
                f"python3 scripts/blocks.py --state {json.dumps(state_arg)} --name {aoi_name} --template {cfg_path} --work {json.dumps(str(target_work))}{prune_flag}"
                if state_arg
                else None
            )
            self._send_json({
                "ok": True,
                "aoi_name": aoi_name,
                "work_dir": str(target_work),
                "config_path": str(cfg_path),
                "aoi_geojson": str(aoi_dir / "aoi.geojson"),
                "overrides_path": str(aoi_dir / "overrides.toml"),
                "dataset_json": ds_json,
                "dataset_csv": ds_csv,
                "dataset_scans": ds_count,
                "plan_cmd": f"./target/release/histopo plan --config {cfg_path}",
                "run_cmd": f"./target/release/histopo run --config {cfg_path} --resume",
                "blocks_cmd": blocks_cmd,
            })
            return

        if parsed.path == "/api/dataset":
            db_path = ctx["catalog_work"] / "catalog" / "htmc.sqlite"
            if not db_path.is_file():
                db_path = ctx["work"] / "catalog" / "htmc.sqlite"
            fmt = (body.get("format") or "json").lower()
            ds = build_editions_dataset(db_path, body)
            if "error" in ds and not ds.get("editions"):
                self._send_json(ds, 400)
                return
            if fmt == "csv":
                cols = [
                    "scan_id", "map_name", "state", "cell_key", "west", "south", "east", "north", "scale",
                    "date_on_map", "imprint_year", "datum", "print_release", "variations",
                    "epoch_year_imprint", "epoch_year", "epoch_imprint", "geotiff_url",
                ]
                buf = io.StringIO()
                wr = csv.DictWriter(buf, fieldnames=cols)
                wr.writeheader()
                wr.writerows(ds["editions"])
                raw = buf.getvalue().encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/csv; charset=utf-8")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return
            if fmt == "pdf":
                raw = build_editions_dataset_pdf_bytes(ds)
                self.send_response(200)
                self.send_header("Content-Type", "application/pdf")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return
            self._send_json(ds)
            return

        if parsed.path == "/api/triage":
            aoi_name = sanitize_name(body.get("aoi_name") or "custom_aoi")
            action = (body.get("action") or "").strip()
            try:
                scan_id = int(body.get("scan_id"))
            except Exception:
                self._send_json({"error": "Invalid scan_id"}, 400)
                return
            if action not in ("qa_accept", "blacklist", "force_datum"):
                self._send_json({"error": "action must be qa_accept, blacklist, or force_datum"}, 400)
                return
            ov_path = ctx["work"] / aoi_name / "overrides.toml"
            ov_path.parent.mkdir(parents=True, exist_ok=True)
            txt = ov_path.read_text() if ov_path.is_file() else "blacklist = []\nqa_accept = []\n"
            if action in ("qa_accept", "blacklist"):
                m = re.search(rf"(?m)^{action}\s*=\s*\[([^\]]*)\]", txt)
                vals = [int(x.strip()) for x in m.group(1).split(",") if x.strip()] if m else []
                if scan_id not in vals:
                    vals.append(scan_id)
                vals = sorted(set(vals))
                new_line = f"{action} = {json.dumps(vals)}"
                if m:
                    txt = txt[:m.start()] + new_line + txt[m.end():]
                else:
                    txt = new_line + "\n" + txt
            elif action == "force_datum":
                datum = (body.get("datum") or "NAD27").strip()
                block = f"\n[[force_datum]]\nscan_id = {scan_id}\ndatum = \"{datum}\"\n"
                if f"scan_id = {scan_id}" not in txt:
                    txt = txt.rstrip() + block
            ov_path.write_text(txt)
            self._send_json({"ok": True, "overrides_path": str(ov_path), "scan_id": scan_id, "action": action})
            return

        if parsed.path == "/api/run":
            mode = body.get("mode") or "plan"
            allowed = (
                "plan", "run", "blocks_plan", "blocks_run", "clean",
                "align_check", "align_apply", "export_pmtiles", "export_web", "years_audit", "bench_compare",
            )
            if mode not in allowed:
                self._send_json({"error": f"Unsupported mode '{mode}'"}, 400)
                return
            binary = ctx["repo"] / "target" / "release" / "histopo"
            if not binary.is_file() and mode in ("plan", "run", "blocks_plan", "blocks_run", "clean", "export_pmtiles", "export_web"):
                self._send_json({"error": f"Release binary not found at {binary}; run 'cargo build --release' first."}, 400)
                return
            aoi_name = sanitize_name(body.get("aoi_name") or "custom_aoi")
            cfg_path = ctx["repo"] / "configs" / f"{aoi_name}.toml"
            if mode not in ("years_audit", "bench_compare") and not cfg_path.is_file():
                self._send_json({"error": f"Save config first ({cfg_path} missing)."}, 400)
                return
            if mode == "clean":
                cmd = [str(binary), "clean", "--config", str(cfg_path), "--all-aois"]
                if body.get("prune_clipped", True):
                    cmd.append("--prune-clipped")
            elif mode == "export_pmtiles":
                cmd = [str(binary), "export", "--config", str(cfg_path), "--format", "pmtiles", "--all"]
            elif mode == "export_web":
                cmd = [str(binary), "export", "--config", str(cfg_path), "--format", "web"]
            elif mode in ("align_check", "align_apply"):
                cmd = [sys.executable, "-u", str(ctx["repo"] / "scripts" / "align_check.py"), "--config", str(cfg_path)]
                if mode == "align_apply":
                    cmd.append("--write-overrides")
            elif mode == "years_audit":
                aoi_gj = ctx["work"] / aoi_name / "aoi.geojson"
                out_md = ctx["work"] / aoi_name / "reports" / "years.md"
                out_md.parent.mkdir(parents=True, exist_ok=True)
                reg_arg = f"{aoi_name}={aoi_gj}" if aoi_gj.is_file() else f"{aoi_name}=conus"
                cmd = [sys.executable, "-u", str(ctx["repo"] / "scripts" / "years.py"), "--region", reg_arg, "--work", str(ctx["work"]), "--out", str(out_md)]
            elif mode == "bench_compare":
                base_aoi = (body.get("baseline_aoi") or "").strip()
                if not base_aoi:
                    self._send_json({"error": "Provide baseline AOI path or name for comparison."}, 400)
                    return
                base_path = pathlib.Path(base_aoi).expanduser()
                if not base_path.is_absolute():
                    base_path = ctx["work"] / base_aoi
                cmd = [sys.executable, "-u", str(ctx["repo"] / "scripts" / "bench_compare.py"), str(base_path), str(ctx["work"] / aoi_name)]
            elif mode in ("blocks_plan", "blocks_run"):
                state_arg = "CONUS" if body.get("is_country") else (body.get("state_name") or "").strip()
                if not state_arg:
                    self._send_json({"error": "Load a State or Entire Country (CONUS) before running blocks.py."}, 400)
                    return
                cmd = [
                    sys.executable, "-u", str(ctx["repo"] / "scripts" / "blocks.py"),
                    "--state", state_arg,
                    "--name", aoi_name,
                    "--template", str(cfg_path),
                    "--work", str(ctx["work"]),
                    "--bin", str(binary),
                ]
                if body.get("prune_clipped", True):
                    cmd.append("--prune")
                if body.get("min_free_gb") not in (None, ""):
                    cmd.extend(["--min-free-gb", str(float(body["min_free_gb"]))])
                if body.get("budget_gb") not in (None, ""):
                    cmd.extend(["--budget-gb", str(float(body["budget_gb"]))])
                if body.get("blocks_jobs") not in (None, ""):
                    cmd.extend(["--jobs", str(int(body["blocks_jobs"]))])
                if mode == "blocks_plan":
                    cmd.append("--plan-only")
            else:
                cmd = [str(binary), mode, "--config", str(cfg_path)]
                if mode == "run":
                    cmd.append("--resume")
            kind = {"run": "aoi_run", "plan": "aoi_plan", "blocks_run": "blocks_run", "blocks_plan": "blocks_plan"}.get(mode, "other")
            titles = {
                "plan": "Previewing plan", "run": "Building mosaic", "blocks_plan": "Planning blocks",
                "blocks_run": "Building blocks", "clean": "Cleaning work files", "align_check": "Checking alignment",
                "align_apply": "Checking alignment", "export_pmtiles": "Exporting PMTiles", "export_web": "Exporting web tiles",
                "years_audit": "Auditing edition years", "bench_compare": "Comparing runs",
            }
            meta = {"kind": kind, "mode": mode, "aoi_name": aoi_name, "work": str(ctx["work"]),
                    "title": f"{titles.get(mode, mode)}: {aoi_name}"}
            ok, msg = ctx["runner"].start(cmd, ctx["repo"], meta)
            self._send_json({"ok": ok, "message": msg}, 200 if ok else 409)
            return

        if parsed.path == "/api/run/stop":
            ok, msg = ctx["runner"].stop()
            self._send_json({"ok": ok, "message": msg}, 200 if ok else 400)
            return

        self._send_json({"error": "Not found"}, 404)


class ReusableThreadingServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    allow_reuse_address = True
    daemon_threads = True


def create_server(port: int, work_dir: pathlib.Path, repo_dir: pathlib.Path, host: str = "127.0.0.1") -> ReusableThreadingServer:
    srv = ReusableThreadingServer((host, port), GuiHandler)
    srv.ctx = {  # type: ignore[attr-defined]
        "work": work_dir,
        "catalog_work": work_dir,
        "repo": repo_dir,
        "runner": RunnerState(),
    }
    return srv


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--work", default="~/histopo-work")
    ap.add_argument("--repo", default=str(pathlib.Path(__file__).resolve().parent.parent))
    args = ap.parse_args()
    work = pathlib.Path(args.work).expanduser()
    repo = pathlib.Path(args.repo).resolve()
    srv = create_server(args.port, work, repo, host=args.host)
    print(f"OpenTopoMosaic GUI listening on http://{args.host}:{srv.server_address[1]}", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        print("\nShutting down GUI server.")
    finally:
        srv.server_close()


if __name__ == "__main__":
    main()

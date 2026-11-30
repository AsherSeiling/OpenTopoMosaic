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
}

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


def _in_ring(x: float, y: float, ring: list[tuple[float, float]]) -> bool:
    inside = False
    n = len(ring)
    for i in range(n):
        x1, y1 = ring[i]
        x2, y2 = ring[(i + 1) % n]
        if (y1 > y) != (y2 > y) and x < (x2 - x1) * (y - y1) / (y2 - y1) + x1:
            inside = not inside
    return inside


def _in_poly(x: float, y: float, poly: list[list[tuple[float, float]]]) -> bool:
    return bool(poly) and _in_ring(x, y, poly[0]) and not any(_in_ring(x, y, h) for h in poly[1:])


def _rect_intersects_polys(w: float, s: float, e: float, n: float, polys: list) -> bool:
    if not polys:
        return True
    cx, cy = (w + e) / 2.0, (s + n) / 2.0
    pts = [(cx, cy), (w + 0.01, s + 0.01), (e - 0.01, s + 0.01), (e - 0.01, n - 0.01), (w + 0.01, n - 0.01)]
    for poly in polys:
        if any(_in_poly(px, py, poly) for px, py in pts):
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

    for row in rows:
        rw, rs, re_, rn = float(row["west"]), float(row["south"]), float(row["east"]), float(row["north"])
        if not (rw < e and re_ > w and rs < n and rn > s):
            continue
        gs = (row["grid_size"] or "").strip()
        if grid_sizes and gs.lower() not in grid_sizes:
            continue
        if not (row["geotiff_url"] or "").strip():
            continue
        ck = _cell_key((rw, rs, re_, rn))
        if selected_cells and ck not in selected_cells:
            continue
        if polys and not _rect_intersects_polys(rw, rs, re_, rn, polys):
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
    total_cells = len(all_cells_bounds)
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
            winner_ids.add(int(winner["scan_id"]))
            if winner["date_on_map"] is not None:
                year_hist[int(winner["date_on_map"])] += 1

        if use_blocks:
            bw = math.floor(bounds[0]) * 1.0
            bs = math.floor(bounds[1] * 2.0) / 2.0
            bkey = (bw, bs)
            blk = blocks_agg.setdefault(bkey, {"total": 0, "covered": 0, "years": []})
            blk["total"] += 1
            if winner is not None:
                blk["covered"] += 1
                if winner["date_on_map"] is not None:
                    blk["years"].append(int(winner["date_on_map"]))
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
        for (bw, bs), info in sorted(blocks_agg.items()):
            yrs = sorted(info["years"])
            med_yr = yrs[len(yrs) // 2] if yrs else None
            lon_tag = f"e{abs(bw)*100:05.0f}" if bw >= 0 else f"w{abs(bw)*100:05.0f}"
            lat_tag = f"{abs(bs)*100:04.0f}"
            blocks_out.append({
                "block_id": f"{lon_tag}_{lat_tag}",
                "bounds": [bw, bs, bw + 1.0, bs + 0.5],
                "total_cells": info["total"],
                "covered_cells": info["covered"],
                "median_year": med_yr,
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
            "est_download_mb": round(covered * 8.0, 1),
            "est_cog_mb": round(covered * 13.6, 1),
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

    gs_toml = json.dumps(list(grid_sizes))
    excl_toml = json.dumps(list(excl))
    scales_toml = json.dumps(scales)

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

[[bands]]
name = "{band}"
scales = {scales_toml}
grid_sizes = {gs_toml}
exclude_variations = {excl_toml}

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


def build_overrides_toml(params: dict) -> str:
    blacklist = sorted({int(x) for x in (params.get("blacklisted") or [])})
    pinned = params.get("pinned") or {}
    rule = params.get("rule") or "latest"
    epoch_name = (
        "custom" if rule == "custom_order"
        else f"{params.get('year_from', 1950)}_{params.get('year_to', 1959)}" if rule == "series"
        else f"{params.get('decade', 1950)}s" if rule == "decade"
        else "earliest" if rule == "earliest"
        else "latest"
    )
    lines = [
        "# Generated by OpenTopoMosaic Planner GUI — see crates/core/src/overrides.rs",
        f"blacklist = {json.dumps(blacklist)}",
        "qa_accept = []",
    ]
    # Also pin custom_order winners when custom_years is specified so exact stack wins in histopo.
    pin_ids = set(int(v) for v in pinned.values())
    if rule == "custom_order" and params.get("custom_pins"):
        pin_ids.update(int(v) for v in params["custom_pins"])
    for sid in sorted(pin_ids):
        lines.extend(["[[force_edition]]", f'epoch = "{epoch_name}"', f"scan_id = {sid}"])
    return "\n".join(lines) + "\n"


class RunnerState:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.proc: subprocess.Popen | None = None
        self.lines: collections.deque[str] = collections.deque(maxlen=400)
        self.status = "idle"
        self.cmd = ""
        self.exit_code: int | None = None

    def start(self, cmd: list[str], cwd: pathlib.Path) -> tuple[bool, str]:
        with self.lock:
            if self.proc is not None and self.proc.poll() is None:
                return False, "A histopo process is already running."
            self.lines.clear()
            self.status = "running"
            self.cmd = " ".join(cmd)
            self.exit_code = None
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
            with self.lock:
                self.lines.append(line.rstrip("\n"))
        rc = proc.wait()
        with self.lock:
            self.exit_code = rc
            self.status = "done" if rc == 0 else ("warning" if rc == 1 else "failed")

    def snapshot(self) -> dict:
        with self.lock:
            return {
                "status": self.status,
                "cmd": self.cmd,
                "exit_code": self.exit_code,
                "lines": list(self.lines),
            }

    def stop(self) -> tuple[bool, str]:
        with self.lock:
            if self.proc is None or self.proc.poll() is not None:
                return False, "No active run to stop."
            self.proc.terminate()
            self.lines.append("--- Run cancelled by user (SIGTERM) ---")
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
                self._send_json({"ok": True, "work_dir": str(new_work)})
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

        if parsed.path == "/api/run":
            mode = body.get("mode") or "plan"
            if mode not in ("plan", "run", "blocks_plan", "blocks_run", "clean"):
                self._send_json({"error": "mode must be 'plan', 'run', 'blocks_plan', 'blocks_run', or 'clean'"}, 400)
                return
            binary = ctx["repo"] / "target" / "release" / "histopo"
            if not binary.is_file():
                self._send_json({"error": f"Release binary not found at {binary}; run 'cargo build --release' first."}, 400)
                return
            aoi_name = sanitize_name(body.get("aoi_name") or "custom_aoi")
            cfg_path = ctx["repo"] / "configs" / f"{aoi_name}.toml"
            if not cfg_path.is_file():
                self._send_json({"error": f"Save config first ({cfg_path} missing)."}, 400)
                return
            if mode == "clean":
                cmd = [str(binary), "clean", "--config", str(cfg_path), "--all-aois"]
                if body.get("prune_clipped", True):
                    cmd.append("--prune-clipped")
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
                if mode == "blocks_plan":
                    cmd.append("--plan-only")
            else:
                cmd = [str(binary), mode, "--config", str(cfg_path)]
                if mode == "run":
                    cmd.append("--resume")
            ok, msg = ctx["runner"].start(cmd, ctx["repo"])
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


def create_server(port: int, work_dir: pathlib.Path, repo_dir: pathlib.Path) -> ReusableThreadingServer:
    srv = ReusableThreadingServer(("127.0.0.1", port), GuiHandler)
    srv.ctx = {  # type: ignore[attr-defined]
        "work": work_dir,
        "catalog_work": work_dir,
        "repo": repo_dir,
        "runner": RunnerState(),
    }
    return srv


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--work", default="~/histopo-work")
    ap.add_argument("--repo", default=str(pathlib.Path(__file__).resolve().parent.parent))
    args = ap.parse_args()
    work = pathlib.Path(args.work).expanduser()
    repo = pathlib.Path(args.repo).resolve()
    srv = create_server(args.port, work, repo)
    print(f"OpenTopoMosaic GUI listening on http://127.0.0.1:{srv.server_address[1]}", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        print("\nShutting down GUI server.")
    finally:
        srv.server_close()


if __name__ == "__main__":
    main()

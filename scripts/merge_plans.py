#!/usr/bin/env python3
"""Merge the per-block plan.json files of a blocks.py area into one selection catalog.

    scripts/merge_plans.py --name tn50s --epoch 1950s --from 1950 --to 1959 [--compare tn]

Writes <work>/<name>/catalog_<epoch>.{json,csv,md}: one row per 7.5' cell with the scan the
software picked (scan id, map name, survey year, imprint, distance from the window, URL).
With --compare, each row also gets the pick of another area's first layer (e.g. the latest
mosaic) and whether it changed. Reads plans only; nothing is downloaded or built.
"""
import argparse, collections, csv, glob, json, os, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pdf_report import PdfReport  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--name", required=True, help="block prefix used with blocks.py")
ap.add_argument("--epoch", required=True)
ap.add_argument("--from", dest="y0", type=int, required=True)
ap.add_argument("--to", dest="y1", type=int, required=True)
ap.add_argument("--compare", help="another block prefix whose plans to compare against")
ap.add_argument("--work", default="~/histopo-work")
a = ap.parse_args()
work = os.path.expanduser(a.work)


def picks(prefix, epoch=None):
    """cell (west, south) -> sheet dict, from the top-most sheet of each layer per block."""
    out = {}
    plans = sorted(glob.glob(os.path.join(work, "blocks", prefix, "aois", f"{prefix}_*", "plan.json")))
    if not plans:
        plans = sorted(glob.glob(os.path.join(work, f"{prefix}_*", "plan.json")))
    for p in plans:
        plan = json.load(open(p))
        for layer in plan["layers"]:
            if epoch and layer["epoch"] != epoch:
                continue
            for sid in layer["sheets"]:  # preference order: the first sheet covering a cell wins
                s = plan["sheets"][str(sid)]
                b = s["bounds"]
                key = (round(b["west"], 4), round(b["south"], 4))
                out.setdefault(key, s)
            if not epoch:
                break
    return out


def off(y):
    if y is None:
        return None
    return a.y0 - y if y < a.y0 else (y - a.y1 if y > a.y1 else 0)


sel = picks(a.name, a.epoch)
if not sel:
    raise SystemExit(f"no plans with epoch {a.epoch} under {work}/{a.name}_*")
cmp = picks(a.compare) if a.compare else {}
outdir = os.path.join(work, a.name)
os.makedirs(outdir, exist_ok=True)
rows = []
for (w, s), sh in sorted(sel.items(), key=lambda kv: (-kv[0][1], kv[0][0])):
    y = sh.get("date_on_map")
    r = {"west": w, "south": s, "name": sh["map_name"], "scan_id": sh["scan_id"], "year": y,
         "imprint": sh.get("imprint_year"), "years_off": off(y),
         "source": "in window" if off(y) == 0 else ("older" if y and y < a.y0 else "newer"),
         "url": sh["geotiff_url"]}
    if a.compare:
        c = cmp.get((w, s))
        r["compare_scan"] = c["scan_id"] if c else None
        r["compare_year"] = c.get("date_on_map") if c else None
        r["changed"] = bool(c and c["scan_id"] != sh["scan_id"])
    rows.append(r)

base = os.path.join(outdir, f"catalog_{a.epoch}")
json.dump({"epoch": a.epoch, "window": [a.y0, a.y1], "cells": len(rows), "picks": rows}, open(base + ".json", "w"), indent=1)
with open(base + ".csv", "w", newline="") as f:
    wr = csv.DictWriter(f, fieldnames=list(rows[0]))
    wr.writeheader()
    wr.writerows(rows)

src = collections.Counter(r["source"] for r in rows)
dec = collections.Counter(f"{r['year'] // 10 * 10}s" for r in rows if r["year"])
offs = collections.Counter(r["years_off"] for r in rows if r["source"] != "in window")
md = [f"# {a.epoch} selection catalog ({a.name})", "",
      f"Rule: latest edition surveyed {a.y0}-{a.y1} per 7.5' cell; otherwise the edition closest in age "
      "(older or newer; equal distance -> newer). Line-drawn topos only; content-check exclusions applied.", "",
      f"- Cells: **{len(rows)}**",
      f"- In the window: **{src['in window']}** ({100 * src['in window'] / len(rows):.0f}%)",
      f"- Fallback older: {src['older']}, newer: {src['newer']}"]
if a.compare:
    ch = sum(r["changed"] for r in rows)
    md.append(f"- Different scan from `{a.compare}` (latest mosaic): {ch} cells")
md += ["", "| decade | cells |", "|---|---:|"] + [f"| {k} | {v} |" for k, v in sorted(dec.items())]
md += ["", "| years outside the window | cells |", "|---:|---:|"] + [f"| {k} | {v} |" for k, v in sorted(offs.items())]
open(base + ".md", "w").write("\n".join(md) + "\n")
print("\n".join(md))

rep = PdfReport(
    f"merge_plans.py report: {a.name} ({a.epoch})",
    f"Window {a.y0}-{a.y1} | Combined selection catalog",
    tool="merge_plans.py",
)
rep.facts([
    ("area", a.name),
    ("epoch", a.epoch),
    ("window", f"{a.y0}-{a.y1}"),
    ("cells", len(rows)),
    ("in window", f"{src['in window']} ({100 * src['in window'] / len(rows):.0f}%)"),
    ("fallback", f"{src['older']} older / {src['newer']} newer"),
])
rep.heading("Selection by decade")
rep.table(["decade", "cells"], [1.0, 1.0], [[k, v] for k, v in sorted(dec.items())])
rep.heading("Selected quads (sample)")
rep.table(
    ["name", "scan_id", "year", "imprint", "source", "offset"],
    [2.2, 1.0, 0.8, 0.9, 1.2, 0.8],
    [[r["name"], r["scan_id"], r["year"] or "-", r["imprint"] or "-", r["source"], r["years_off"]] for r in rows[:60]],
)
pdf_p = rep.save(os.path.join(outdir, "reports", "pdf", f"merge_plans_{a.epoch}_report.pdf"))
print(f"\nwrote {base}.json/.csv/.md and {pdf_p}")

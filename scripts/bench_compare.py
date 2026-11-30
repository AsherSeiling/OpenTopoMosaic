#!/usr/bin/env python3
"""Compare two histopo AOI/block runs for speed, GDAL subprocess count, and raster quality.

Enforces the rule from docs/BACKLOG.md: "After each run, read the log and optimise.
Never optimise to the point of quality loss."

Usage:
  scripts/bench_compare.py <baseline_aoi_dir> <candidate_aoi_dir> [--layer latest_24k]
"""
from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from pdf_report import PdfReport  # noqa: E402


def load_json(path: Path) -> dict | list | None:
    if not path.is_file():
        return None
    return json.loads(path.read_text())


def summarize_run(aoi_dir: Path) -> dict:
    rep = load_json(aoi_dir / "reports" / "run.json")
    if not isinstance(rep, dict):
        raise SystemExit(f"missing {aoi_dir / 'reports' / 'run.json'}")
    stages = {}
    total_s = 0.0
    total_gdal_calls = 0
    for st in rep.get("stages", []):
        calls = sum(v[0] for v in st.get("gdal", {}).values())
        gdal_s = sum(v[1] for v in st.get("gdal", {}).values())
        total_s += st.get("seconds", 0.0)
        total_gdal_calls += calls
        stages[st["stage"]] = {
            "seconds": st.get("seconds", 0.0),
            "gdal_calls": calls,
            "gdal_cpu_s": gdal_s,
            "ok": st.get("ok", False),
        }
    return {
        "exit_code": rep.get("exit_code"),
        "wall_s": total_s,
        "gdal_calls": total_gdal_calls,
        "stages": stages,
    }


def summarize_qa(aoi_dir: Path) -> dict:
    qa = load_json(aoi_dir / "reports" / "qa.json")
    if not isinstance(qa, dict):
        return {}
    sheets = qa.get("sheets", [])
    max_collar = max((max(s.get("collar_px", [0])) for s in sheets), default=0)
    max_offset = max((s.get("offset_px", 0.0) for s in sheets), default=0.0)
    return {
        "sheets": qa.get("sheets_checked", 0),
        "failed": qa.get("sheets_failed", 0),
        "quarantined": qa.get("sheets_quarantined", 0),
        "carried_forward": qa.get("carried_forward", 0),
        "seams_failed": qa.get("seams_failed", 0),
        "max_collar_px": max_collar,
        "max_offset_px": round(max_offset, 3),
    }


def summarize_seams(aoi_dir: Path, layer: str) -> dict:
    seams = load_json(aoi_dir / "reports" / f"seams_{layer}.json")
    if not isinstance(seams, list) or not seams:
        return {}
    res_after = [s["residue_after"] for s in seams if math.isfinite(s.get("residue_after", float("nan")))]
    color_step = [s["color_step"] for s in seams if math.isfinite(s.get("color_step", float("nan")))]
    return {
        "count": len(seams),
        "mean_residue_after": round(sum(res_after) / len(res_after), 3) if res_after else None,
        "max_residue_after": round(max(res_after), 3) if res_after else None,
        "mean_color_step": round(sum(color_step) / len(color_step), 3) if color_step else None,
    }


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("baseline", type=Path)
    ap.add_argument("candidate", type=Path)
    ap.add_argument("--layer", default="latest_24k")
    ap.add_argument("--pdf", type=Path, help="Output PDF path (default: <candidate>/reports/pdf/bench_compare_report.pdf)")
    args = ap.parse_args()

    b_run, c_run = summarize_run(args.baseline), summarize_run(args.candidate)
    speedup = (b_run["wall_s"] / c_run["wall_s"]) if c_run["wall_s"] > 0 else float("inf")
    print(f"Wall time: {b_run['wall_s']:.1f}s -> {c_run['wall_s']:.1f}s ({speedup:.2f}x)")
    print(f"GDAL calls: {b_run['gdal_calls']} -> {c_run['gdal_calls']} ({c_run['gdal_calls'] - b_run['gdal_calls']:+d})")
    print(f"Exit code:  {b_run['exit_code']} -> {c_run['exit_code']}")
    print("\nStage breakdown:")
    for name in sorted(set(b_run["stages"]) | set(c_run["stages"])):
        bs = b_run["stages"].get(name, {})
        cs = c_run["stages"].get(name, {})
        print(
            f"  {name:8s}: {bs.get('seconds', 0):6.1f}s ({bs.get('gdal_calls', 0):4d} gdal) -> "
            f"{cs.get('seconds', 0):6.1f}s ({cs.get('gdal_calls', 0):4d} gdal)"
        )

    b_qa, c_qa = summarize_qa(args.baseline), summarize_qa(args.candidate)
    if b_qa or c_qa:
        print("\nQA metrics:")
        for k in ("sheets", "failed", "quarantined", "carried_forward", "seams_failed", "max_collar_px", "max_offset_px"):
            print(f"  {k:16s}: {b_qa.get(k)} -> {c_qa.get(k)}")

    b_sm, c_sm = summarize_seams(args.baseline, args.layer), summarize_seams(args.candidate, args.layer)
    if b_sm or c_sm:
        print(f"\nSeam metrics ({args.layer}):")
        for k in ("count", "mean_residue_after", "max_residue_after", "mean_color_step"):
            print(f"  {k:20s}: {b_sm.get(k)} -> {c_sm.get(k)}")

    rep = PdfReport(
        "bench_compare.py benchmark diff",
        f"Baseline: {args.baseline.name}  vs  Candidate: {args.candidate.name}",
        tool="bench_compare.py",
    )
    rep.facts([
        ("baseline", args.baseline.name),
        ("candidate", args.candidate.name),
        ("wall speedup", f"{speedup:.2f}x ({b_run['wall_s']:.1f}s -> {c_run['wall_s']:.1f}s)"),
        ("GDAL calls", f"{b_run['gdal_calls']} -> {c_run['gdal_calls']}"),
        ("exit code", f"{b_run['exit_code']} -> {c_run['exit_code']}"),
        ("layer", args.layer),
    ])
    rep.heading("Stage breakdown")
    rep.table(
        ["stage", "base s", "base gdal", "cand s", "cand gdal"],
        [1.4, 1.0, 1.0, 1.0, 1.0],
        [[n, f"{b_run['stages'].get(n, {}).get('seconds', 0):.1f}", b_run['stages'].get(n, {}).get('gdal_calls', 0),
          f"{c_run['stages'].get(n, {}).get('seconds', 0):.1f}", c_run['stages'].get(n, {}).get('gdal_calls', 0)]
         for n in sorted(set(b_run["stages"]) | set(c_run["stages"]))],
    )
    if b_qa or c_qa:
        rep.heading("QA metrics")
        rep.table(
            ["metric", "baseline", "candidate"],
            [2.0, 1.2, 1.2],
            [[k, b_qa.get(k), c_qa.get(k)] for k in ("sheets", "failed", "quarantined", "carried_forward", "seams_failed", "max_collar_px", "max_offset_px")],
        )
    if b_sm or c_sm:
        rep.heading(f"Seam metrics ({args.layer})")
        rep.table(
            ["metric", "baseline", "candidate"],
            [2.0, 1.2, 1.2],
            [[k, b_sm.get(k), c_sm.get(k)] for k in ("count", "mean_residue_after", "max_residue_after", "mean_color_step")],
        )
    pdf_out = args.pdf or (args.candidate / "reports" / "pdf" / "bench_compare_report.pdf")
    rep.save(pdf_out)
    print(f"\nReport PDF: {pdf_out}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Structured build-progress model shared by the planner GUI and scripts/progress.py.

Pure stdlib. Everything is derived from files histopo / blocks.py already write:

* blocks.py log  `<work>/blocks/<name>/logs/blocks.log` (legacy `<work>/<name>_blocks.log`)
* each AOI's debug log `<aoi>/reports/logs/<stamp>_<cmd>.log` (`== stage <name> ==` markers)
* `<aoi>/plan.json` (sheets to build), `cache/downloads/<id>.tif`, `<aoi>/clipped/<band>/<id>.json`

`ProgressTracker.snapshot()` returns the JSON-able dict the GUI renders. It is cheap (results are
cached for ~1 s, logs are read incrementally, file lookups are remembered) and monotone: the
overall percentage never goes backwards within one job.
"""
from __future__ import annotations

import glob
import json
import math
import os
import re
import threading
import time

STAGES = ["plan", "fetch", "clip", "qa", "mosaic", "publish"]
STAGE_W = {"plan": 0.03, "fetch": 0.05, "clip": 0.62, "qa": 0.1, "mosaic": 0.17, "publish": 0.03}
STAGE_LABEL = {
    "plan": "Plan", "fetch": "Fetch", "clip": "Clip", "qa": "QA", "mosaic": "Mosaic",
    "publish": "Publish", "combine": "Combine",
}
STAGE_VERB = {
    "plan": "Planning", "fetch": "Downloading", "clip": "Clipping", "qa": "Checking quality",
    "mosaic": "Building mosaic and repairing seams", "publish": "Publishing", "combine": "Combining blocks",
}
STAGE_UNIT = {"fetch": "sheets", "clip": "sheets"}
COMBINE_SHARE = 0.08  # share of a blocks build given to the final combine step

_STAGE_RE = re.compile(r"== stage ([\w+]+)")
_TS_FMT = "%Y-%m-%d %H:%M:%S"


def stages_from_marker(name: str) -> list[str]:
    """`fetch+clip` (pipelined) -> ["fetch", "clip"]; unknown names -> []."""
    return [s for s in name.split("+") if s in STAGES]


def _ts(s: str) -> float | None:
    try:
        return time.mktime(time.strptime(s[:19], _TS_FMT))
    except ValueError:
        return None


# --------------------------------------------------------------------------- blocks.py log
def parse_blocks_log(path: str | None, started_after: float | None = None) -> dict:
    """Parse the newest run of a blocks.py log. Handles sequential and concurrent (--jobs) logs.

    Returns keys: total, cells_total, blocks [(n, aoi, cells, secs, code)], current (n, aoi, cells, t)
    of the most recently started running block (or None), running {aoi: (n, cells, t)}, t0, combine
    (timestamp or False), finished, stop, failures, planned.
    If `started_after` is given and the newest run began before it, the log is stale: empty state.
    """
    st = {"total": None, "cells_total": 0, "blocks": [], "current": None, "running": {}, "t0": None,
          "combine": False, "finished": None, "stop": None, "failures": [], "planned": None}
    if not path or not os.path.exists(path):
        return st
    try:
        with open(path, errors="replace") as f:
            lines = f.read().splitlines()
    except OSError:
        return st
    starts = [i for i, l in enumerate(lines) if re.search(r" \w+: \d+ cells$", l)]
    if starts:
        lines = lines[starts[-1]:]
    order: list[str] = []
    for l in lines:
        ts = _ts(l)
        if m := re.search(r": (\d+) cells$", l):
            st["cells_total"] = int(m.group(1))
            st["t0"] = ts
        elif m := re.search(r"block (\d+)/(\d+) (\S+): (\d+) cells", l):
            st["total"] = int(m.group(2))
            aoi = m.group(3)
            st["running"][aoi] = (int(m.group(1)), int(m.group(4)), ts or time.time())
            order.append(aoi)
        elif m := re.search(r"^\S+ \S+\s+(\S+): exit (\d+) in (\d+)s", l):
            aoi = m.group(1)
            if aoi in st["running"]:
                n, cells, _ = st["running"].pop(aoi)
                st["blocks"].append((n, aoi, cells, int(m.group(3)), int(m.group(2))))
        elif m := re.search(r"exit (\d+) in (\d+)s", l):  # legacy log without the block name
            if order and order[-1] in st["running"]:
                aoi = order[-1]
                n, cells, _ = st["running"].pop(aoi)
                st["blocks"].append((n, aoi, cells, int(m.group(2)), int(m.group(1))))
        elif "HARD FAILURE" in l:
            st["failures"].append(l[20:])
        elif "combining" in l and "COMBINE FAILED" not in l:
            st["combine"] = ts or time.time()
        elif m := re.search(r"planned (\d+) blocks", l):
            st["planned"] = int(m.group(1))
        elif "finished:" in l:
            st["finished"] = l[20:]
        elif " STOP " in l:
            st["stop"] = l[20:]
    live = [a for a in order if a in st["running"]]
    if live:
        n, cells, t = st["running"][live[-1]]
        st["current"] = (n, live[-1], cells, t)
    if started_after is not None and (st["t0"] is None or st["t0"] < started_after - 3):
        return {"total": None, "cells_total": 0, "blocks": [], "current": None, "running": {}, "t0": None,
                "combine": False, "finished": None, "stop": None, "failures": [], "planned": None}
    return st


# --------------------------------------------------------------------------- one AOI
class _LogTail:
    """Incrementally reads an AOI debug log for the newest `== stage` marker."""

    def __init__(self, path: str):
        self.path, self.offset, self.stages, self.stage_t, self.warn, self.err = path, 0, [], None, 0, 0

    def poll(self, limit: int = 4_000_000) -> None:
        try:
            size = os.path.getsize(self.path)
            if size < self.offset:
                self.offset = 0
            if size == self.offset:
                return
            with open(self.path, "rb") as f:
                f.seek(self.offset)
                chunk = f.read(min(limit, size - self.offset))
            # only consume whole lines
            nl = chunk.rfind(b"\n")
            if nl < 0:
                return
            chunk = chunk[: nl + 1]
            self.offset += len(chunk)
        except OSError:
            return
        for raw in chunk.splitlines():
            l = raw.decode("utf-8", "replace")
            if " WARN " in l:
                self.warn += 1
            elif " ERROR " in l:
                self.err += 1
            if "== stage" in l and (m := _STAGE_RE.search(l)):
                got = stages_from_marker(m.group(1))
                if got:
                    self.stages = got
                    self.stage_t = time.time()


class AoiProbe:
    """Measures how far one AOI build has got from its files."""

    def __init__(self, aoi_dir: str, work: str, started: float):
        self.dir, self.work, self.started = aoi_dir, work, started
        self.ids: list[str] = []
        self.bands: dict[str, str] = {}
        self._plan_mtime = None
        self._dl: set[str] = set()
        self._clip: set[str] = set()
        self._tail: _LogTail | None = None
        self.stage_hint: list[str] = []  # from stdout markers (single-AOI runs)
        self.stage_started: dict[str, float] = {}
        self.cur_stages: list[str] = []

    # plan.json is only trusted once it was written by this job (a resumed AOI keeps an old one)
    def _load_plan(self, trust_old: bool) -> None:
        p = os.path.join(self.dir, "plan.json")
        try:
            mt = os.path.getmtime(p)
        except OSError:
            return
        if mt == self._plan_mtime or (mt < self.started - 2 and not trust_old):
            return
        try:
            with open(p) as f:
                d = json.load(f)
        except (OSError, ValueError):
            return
        sheets = d.get("sheets") or {}
        self._plan_mtime = mt
        self.ids = [str(k) for k in sheets]
        self.bands = {str(k): str(v) for k, v in (d.get("sheet_band") or {}).items()}
        self._dl, self._clip = set(), set()

    def _find_log(self) -> None:
        logs = glob.glob(os.path.join(self.dir, "reports", "logs", "*.log"))
        logs = [p for p in logs if os.path.getmtime(p) >= self.started - 2]
        if not logs:
            return
        newest = max(logs, key=os.path.getmtime)
        if self._tail is None or self._tail.path != newest:
            self._tail = _LogTail(newest)

    def counts(self) -> tuple[int, int, int]:
        """(total sheets, downloaded, clipped); total 0 while the plan is unknown."""
        shared = os.path.join(self.work, "cache", "downloads")
        dl_dir = shared if os.path.isdir(shared) else os.path.join(self.dir, "downloads")
        for sid in self.ids:
            if sid not in self._dl and os.path.exists(os.path.join(dl_dir, f"{sid}.tif")):
                self._dl.add(sid)
            if sid not in self._clip:
                band = self.bands.get(sid)
                bands = [band] if band else [os.path.basename(d) for d in glob.glob(os.path.join(self.dir, "clipped", "*"))]
                if any(os.path.exists(os.path.join(self.dir, "clipped", b, f"{sid}.json")) for b in bands):
                    self._clip.add(sid)
        # a clipped sheet was necessarily downloaded (the raw may have been pruned from the cache)
        return len(self.ids), len(self._dl | self._clip), len(self._clip)

    def refresh(self) -> None:
        stage_seen = bool(self.stage_hint or (self._tail and self._tail.stages))
        self._load_plan(trust_old=stage_seen and any(s != "plan" for s in self.stage_hint))
        self._find_log()
        if self._tail:
            self._tail.poll()
            if self._tail.stages:
                self.set_stages(self._tail.stages)

    def set_stages(self, stages: list[str]) -> None:
        """Record the currently active stage(s) (log or stdout marker). Never moves backwards."""
        if not stages:
            return
        if self.cur_stages and max(STAGES.index(s) for s in stages) < max(STAGES.index(s) for s in self.cur_stages):
            return
        if stages != self.cur_stages:
            for s in stages:
                self.stage_started.setdefault(s, time.time())
            self.cur_stages = list(stages)

    def fractions(self, plan_only: bool = False) -> tuple[dict, dict]:
        """({stage: state}, {stage: fraction 0..1}) for the six build stages."""
        self.refresh()
        total, dl, clipped = self.counts()
        cur = self.cur_stages
        top = max((STAGES.index(s) for s in cur), default=-1)
        n = max(total, 1)
        states, frac = {}, {}
        for i, s in enumerate(STAGES):
            if cur and s in cur:
                states[s] = "active"
            elif i < top:
                states[s] = "done"
            else:
                states[s] = "pending"
            frac[s] = 1.0 if states[s] == "done" else 0.0
        now = time.time()
        for s in cur:
            if s == "fetch":
                frac[s] = dl / n if total else 0.0
            elif s == "clip":
                frac[s] = clipped / n if total else 0.0
            else:
                t = now - self.stage_started.get(s, now)
                tau = {"plan": 8.0, "qa": max(3.0, 0.3 * n), "mosaic": max(15.0, 3.0 * n), "publish": 10.0}.get(s, 30.0)
                frac[s] = min(0.95, 1.0 - math.exp(-t / tau))
        if not cur:  # nothing seen yet: still starting up (plan)
            states["plan"] = "active"
            frac["plan"] = 0.0
        # when fetch finishes its count while clip is still going, fetch is effectively done
        if "fetch" in cur and "clip" in cur and total and dl >= total:
            states["fetch"], frac["fetch"] = "done", 1.0
        return states, frac


# --------------------------------------------------------------------------- tracker
def _fmt_count(done: int, total: int) -> str:
    return f"{done} / {total}" if total else f"{done}"


class ProgressTracker:
    """Progress for one GUI job. meta: {"kind": aoi_run|aoi_plan|blocks_run|blocks_plan|other,
    "aoi_name", "work", "title", "mode"}."""

    def __init__(self, meta: dict, started: float | None = None):
        self.meta = dict(meta)
        self.kind = meta.get("kind", "other")
        self.work = os.path.expanduser(str(meta.get("work") or ""))
        self.name = meta.get("aoi_name") or ""
        self.started = started if started is not None else time.time()
        self.max_pct = 0.0
        self.warnings = 0
        self.errors = 0
        self.last_line = ""
        self.generic: tuple[int, int] | None = None
        self.lines_total = 0
        self._cache: dict | None = None
        self._cache_t = 0.0
        self._probe: AoiProbe | None = None
        self._block_probes: dict[str, AoiProbe] = {}
        self._eta: float | None = None
        self._lock = threading.RLock()
        if self.kind in ("aoi_run", "aoi_plan"):
            self._probe = AoiProbe(os.path.join(self.work, self.name), self.work, self.started)

    # ---- stdout hooks
    def feed_line(self, line: str) -> None:
        with self._lock:
            self._feed_line(line)

    def _feed_line(self, line: str) -> None:
        self.lines_total += 1
        s = line.strip()
        if s:
            self.last_line = s
        if " WARN " in line or line.lstrip().startswith("WARN"):
            self.warnings += 1
        elif " ERROR " in line or line.lstrip().startswith("ERROR"):
            self.errors += 1
        if self._probe and (m := _STAGE_RE.search(line)):
            got = stages_from_marker(m.group(1))
            if got:
                self._probe.stage_hint = got
                self._probe.set_stages(got)
                self._cache = None
        if self.kind == "other":
            if m := re.search(r"\[(\d+)\s*/\s*(\d+)\]", line):
                a, b = int(m.group(1)), int(m.group(2))
                if b > 0:
                    self.generic = (min(a, b), b)

    # ---- helpers
    def _blocks_log_path(self) -> str:
        new = os.path.join(self.work, "blocks", self.name, "logs", "blocks.log")
        old = os.path.join(self.work, f"{self.name}_blocks.log")
        return new if os.path.exists(new) or not os.path.exists(old) else old

    def _block_probe(self, aoi: str, t_start: float) -> AoiProbe:
        p = self._block_probes.get(aoi)
        if p is None:
            d = os.path.join(self.work, "blocks", self.name, "aois", aoi)
            if not os.path.isdir(d):
                d = os.path.join(self.work, aoi)
            p = AoiProbe(d, self.work, t_start)
            self._block_probes[aoi] = p
        return p

    def _stage_entries(self, states: dict, frac: dict, probe: AoiProbe, only: list[str] | None = None) -> list[dict]:
        total, dl, clipped = probe.counts()
        out = []
        for s in only or STAGES:
            e = {"name": s, "label": STAGE_LABEL[s], "state": states.get(s, "pending"), "done": None, "total": None,
                 "unit": STAGE_UNIT.get(s)}
            if s == "fetch" and total:
                e["done"], e["total"] = dl, total
            elif s == "clip" and total:
                e["done"], e["total"] = clipped, total
            out.append(e)
        return out

    @staticmethod
    def _detail(stage_names: list[str], entries: list[dict]) -> str:
        by = {e["name"]: e for e in entries}
        parts = []
        for s in stage_names:
            e = by.get(s)
            if e and e["total"]:
                parts.append(f"{STAGE_VERB[s]} {e['done']} / {e['total']} sheets")
            else:
                parts.append(STAGE_VERB.get(s, s) + "…")
        if "fetch" in stage_names and "clip" in stage_names:
            f, c = by.get("fetch"), by.get("clip")
            if f and c and f["total"]:
                return f"Clipping {c['done']} / {c['total']} sheets (downloaded {f['done']})"
        return " · ".join(parts)

    # ---- main entry
    def snapshot(self, running: bool, exit_code: int | None, cancelled: bool = False, force: bool = False) -> dict:
        with self._lock:
            return self._snapshot(running, exit_code, cancelled, force)

    def _snapshot(self, running: bool, exit_code: int | None, cancelled: bool, force: bool) -> dict:
        now = time.time()
        if not force and running and self._cache is not None and now - self._cache_t < 0.9:
            out = dict(self._cache)
            out["elapsed_s"] = int(now - self.started)
            return out
        try:
            out = self._compute(running, exit_code, cancelled, now)
        except Exception as e:  # progress is advisory: never break the status endpoint
            out = {"mode": "other", "state": "running" if running else "done", "stages": [], "current_stage": None,
                   "current_detail": f"(progress unavailable: {e})", "pct": self.max_pct, "indeterminate": True,
                   "elapsed_s": int(now - self.started), "eta_s": None, "blocks": None,
                   "warnings": self.warnings, "errors": self.errors}
        self._cache, self._cache_t = out, now
        return out

    def _finish_state(self, running: bool, exit_code: int | None, cancelled: bool) -> str:
        if running:
            return "running"
        if cancelled:
            return "cancelled"
        return "done" if exit_code == 0 else ("warning" if exit_code == 1 else "failed")

    def _compute(self, running: bool, exit_code: int | None, cancelled: bool, now: float) -> dict:
        state = self._finish_state(running, exit_code, cancelled)
        finished_ok = state in ("done", "warning")
        elapsed = now - self.started
        out: dict = {"mode": "other", "state": state, "stages": [], "current_stage": None, "current_detail": "",
                     "pct": 0.0, "indeterminate": False, "elapsed_s": int(elapsed), "eta_s": None, "blocks": None,
                     "warnings": self.warnings, "errors": self.errors, "title": self.meta.get("title") or ""}
        pct = 0.0
        if self.kind in ("aoi_run", "aoi_plan"):
            plan_only = self.kind == "aoi_plan"
            assert self._probe is not None
            states, frac = self._probe.fractions()
            if plan_only:
                if not running:
                    states["plan"] = "done" if finished_ok else "failed"
                entries = self._stage_entries(states, frac, self._probe, ["plan"])
                pct = 100 * frac["plan"] if running else 100.0 * (1 if finished_ok else frac["plan"])
                out.update(mode="aoi", stages=entries, current_stage="plan", current_detail="Selecting editions and checking titles…")
            else:
                if not running:
                    states, frac = self._finalise(states, frac, finished_ok)
                entries = self._stage_entries(states, frac, self._probe)
                pct = 100 * sum(STAGE_W[s] * frac[s] for s in STAGES)
                cur = [s for s in STAGES if states[s] == "active"]
                out.update(mode="aoi", stages=entries, current_stage=cur[0] if cur else None,
                           current_detail=self._detail(cur, entries) if cur else "")
            out["indeterminate"] = running and pct <= 0.0
            self.warnings = max(self.warnings, self._probe._tail.warn if self._probe._tail else 0)
            out["warnings"] = self.warnings
        elif self.kind == "blocks_run":
            pct = self._compute_blocks(out, running, finished_ok, now)
        elif self.kind == "blocks_plan":
            st = parse_blocks_log(self._blocks_log_path(), self.started)
            if st["planned"] is not None or (not running and finished_ok):
                pct = 100.0
            else:
                pct = min(90.0, 90 * (1 - math.exp(-elapsed / 30.0)))
            out.update(mode="aoi", stages=[{"name": "plan", "label": "Plan", "state": "done" if pct >= 100 else "active",
                                            "done": None, "total": None, "unit": None}],
                       current_stage="plan", current_detail=self.last_line[:120] or "Planning all blocks…")
        else:
            if self.generic and running:
                pct = 100.0 * self.generic[0] / self.generic[1]
                out["current_detail"] = f"{self.generic[0]} / {self.generic[1]} · {self.last_line[:100]}"
            else:
                out["indeterminate"] = running
                out["current_detail"] = self.last_line[:140] or "Working…"
            out["current_stage"] = None
        # monotone, capped while running
        if running:
            pct = min(99.0, pct)
            self.max_pct = max(self.max_pct, pct)
            pct = self.max_pct
        else:
            pct = 100.0 if finished_ok else max(self.max_pct, min(pct, 99.0))
            self.max_pct = max(self.max_pct, pct)
            out["indeterminate"] = False
        out["pct"] = round(pct, 1)
        out["eta_s"] = self._estimate_eta(out, running, elapsed)
        return out

    @staticmethod
    def _finalise(states: dict, frac: dict, finished_ok: bool) -> tuple[dict, dict]:
        """Job ended: pin each stage to a final state."""
        states, frac = dict(states), dict(frac)
        last = max((i for i, s in enumerate(STAGES) if states[s] != "pending"), default=0)
        for i, s in enumerate(STAGES):
            if finished_ok:
                states[s] = "done" if states[s] in ("done", "active") else "skipped"
                if states[s] == "done":
                    frac[s] = 1.0
            elif states[s] == "active":
                states[s] = "failed"
            elif i > last:
                states[s] = "pending"
        return states, frac

    def _estimate_eta(self, out: dict, running: bool, elapsed: float) -> float | None:
        if not running:
            return None
        bl = out.get("blocks")
        if bl and bl.get("eta_s") is not None:
            return bl["eta_s"]
        pct = out["pct"]
        if out.get("indeterminate") or pct < 6.0 or elapsed < 8.0:
            return None
        raw = elapsed * (100.0 - pct) / pct
        self._eta = raw if self._eta is None else 0.7 * self._eta + 0.3 * raw
        return max(0, int(self._eta))

    # ---- blocks
    def _compute_blocks(self, out: dict, running: bool, finished_ok: bool, now: float) -> float:
        st = parse_blocks_log(self._blocks_log_path(), self.started)
        total_cells = st["cells_total"] or 0
        total_blocks = st["total"]
        done_cells = sum(b[2] for b in st["blocks"])
        failed = [b for b in st["blocks"] if b[4] == 2]
        cur_items = sorted(st["running"].items(), key=lambda kv: kv[1][0])
        cur_info, partial = [], 0.0
        step_probe, step_states, step_frac = None, None, None
        for aoi, (n, cells, t) in cur_items:
            probe = self._block_probe(aoi, t)
            states, frac = probe.fractions()
            f = min(0.99, sum(STAGE_W[s] * frac[s] for s in STAGES))
            partial += f * cells
            act = [s for s in STAGES if states[s] == "active"]
            entries = self._stage_entries(states, frac, probe)
            cur_info.append({"name": aoi, "index": n, "cells": cells, "stage": act[0] if act else None,
                             "detail": self._detail(act, entries) if act else "", "frac": round(f, 3)})
            step_probe, step_states, step_frac = probe, states, frac
        blocks_share = 1.0 - COMBINE_SHARE
        if total_cells:
            frac_total = blocks_share * (done_cells + partial) / total_cells
        else:
            frac_total = 0.0
        combining = bool(st["combine"]) and not st["finished"]
        if st["combine"]:
            frac_total = blocks_share + COMBINE_SHARE * (0.5 if not st["finished"] else 1.0)
        if st["finished"] or (not running and finished_ok):
            frac_total = 1.0
        # stepper: stages of the newest running block, plus a final combine step
        if step_probe is not None and not combining:
            states, frac = step_states, step_frac
            entries = self._stage_entries(states, frac, step_probe)
        else:
            all_done = bool(st["blocks"]) and not cur_items
            entries = [{"name": s, "label": STAGE_LABEL[s], "state": "done" if all_done else "pending",
                        "done": None, "total": None, "unit": STAGE_UNIT.get(s)} for s in STAGES]
        if not running and not finished_ok:
            for e in entries:
                if e["state"] == "active":
                    e["state"] = "failed"
        comb_state = "pending"
        if combining and running:
            comb_state = "active"
        elif st["finished"] or (not running and finished_ok):
            comb_state = "done"
        entries.append({"name": "combine", "label": "Combine", "state": comb_state, "done": None, "total": None, "unit": None})
        if st["finished"] or (not running and finished_ok):
            for e in entries:
                if e["state"] != "skipped":
                    e["state"] = "done"
        # ETA from finished blocks (seconds per cell), as progress.py does
        eta = None
        built = [b for b in st["blocks"] if b[4] != 2]
        if running and built and total_cells and not st["finished"]:
            rate = sum(b[3] for b in built) / max(sum(b[2] for b in built), 1)
            left = max(total_cells - done_cells - partial, 0)
            jobs = max(len(cur_items), 1)
            eta_combine = sum(b[3] for b in built) / len(built) * 1.5
            eta = rate * left / jobs + eta_combine
            if combining:
                eta = max(eta_combine - (now - st["combine"]), 0) or None
        if st["current"] or cur_info:
            lead = cur_info[0] if cur_info else None
            detail = ""
            if lead:
                detail = f"Block {lead['index']} of {total_blocks or '?'} · {lead['name']}"
                if lead["detail"]:
                    detail += f" · {lead['detail']}"
                if len(cur_info) > 1:
                    detail += f" (+{len(cur_info) - 1} more running)"
        elif combining:
            detail = "Combining blocks: repairing seams across block edges…"
        elif st["stop"]:
            detail = st["stop"]
        elif total_blocks is None:
            detail = "Selecting blocks…"
        else:
            detail = f"{len(st['blocks'])} of {total_blocks} blocks built"
        cur_stage = "combine" if combining else (cur_info[0]["stage"] if cur_info else None)
        out.update(
            mode="blocks", stages=entries, current_stage=cur_stage, current_detail=detail,
            blocks={"done": len(st["blocks"]), "total": total_blocks, "cells_done": done_cells, "cells_total": total_cells,
                    "failed": len(failed), "current": cur_info, "eta_s": int(eta) if eta else None,
                    "stopped": st["stop"]},
            errors=len(failed) + len(st["failures"]),
        )
        out["indeterminate"] = running and total_blocks is None
        return 100.0 * frac_total

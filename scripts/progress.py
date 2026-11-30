#!/usr/bin/env python3
"""Live terminal progress for a blocks.py build.

    scripts/progress.py --name tn50s [--pid <blocks.py pid>] [--open]

Reads <work>/<name>_blocks.log (blocks done, timings), each running block's newest debug log
(current stage) and its clipped/ sidecars (sheets done), and redraws a progress bar with percent
finished, estimated time remaining, the current task and the major tasks completed. Exits when
the log says `finished:` (or the pid is gone); with --open it then opens the combined folder.
"""
import argparse, glob, os, re, subprocess, sys, time

ap = argparse.ArgumentParser()
ap.add_argument("--name", required=True)
ap.add_argument("--work", default="~/histopo-work")
ap.add_argument("--pid", type=int)
ap.add_argument("--open", action="store_true", help="open <work>/<name> in Finder when finished")
ap.add_argument("--combine-share", type=float, default=0.08, help="share of the total time given to combine")
a = ap.parse_args()
work = os.path.expanduser(a.work)
log_new = os.path.join(work, "blocks", a.name, "logs", "blocks.log")
log_old = os.path.join(work, f"{a.name}_blocks.log")
log_path = log_new if os.path.exists(log_new) or not os.path.exists(log_old) else log_old
STAGES = ["plan", "fetch", "clip", "qa", "mosaic", "publish"]
STAGE_W = {"plan": 0.03, "fetch": 0.05, "clip": 0.62, "qa": 0.1, "mosaic": 0.17, "publish": 0.03}


def fmt(s):
    if s is None or s < 0:
        return "--:--"
    s = int(s)
    return f"{s // 3600}h{s % 3600 // 60:02d}m" if s >= 3600 else f"{s // 60}m{s % 60:02d}s"


def alive(pid):
    if not pid:
        return True
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def parse():
    st = {"total": None, "cells_total": 0, "blocks": [], "current": None, "cur_cells": 0, "t0": None,
          "combine": False, "finished": None, "stop": None, "failures": [], "this_run": 0}
    if not os.path.exists(log_path):
        return st
    lines = open(log_path).read().splitlines()
    # only the last run of blocks.py in this log
    starts = [i for i, l in enumerate(lines) if re.search(r" \w+: \d+ cells$", l)]
    if starts:
        lines = lines[starts[-1]:]
    for l in lines:
        ts = l[:19]
        if m := re.search(r": (\d+) cells$", l):
            st["cells_total"] = int(m.group(1))
            st["t0"] = time.mktime(time.strptime(ts, "%Y-%m-%d %H:%M:%S"))
        elif m := re.search(r"block (\d+)/(\d+) (\S+): (\d+) cells", l):
            st["total"] = int(m.group(2))
            st["current"] = (int(m.group(1)), m.group(3), int(m.group(4)), time.mktime(time.strptime(ts, "%Y-%m-%d %H:%M:%S")))
        elif m := re.search(r"exit (\d+) in (\d+)s", l):
            if st["current"]:
                n, aoi, cells, _ = st["current"]
                st["blocks"].append((n, aoi, cells, int(m.group(2)), int(m.group(1))))
                st["current"] = None
        elif "HARD FAILURE" in l:
            st["failures"].append(l[20:])
        elif "combining" in l:
            st["combine"] = time.mktime(time.strptime(ts, "%Y-%m-%d %H:%M:%S"))
        elif "finished:" in l:
            st["finished"] = l[20:]
        elif " STOP " in l:
            st["stop"] = l[20:]
    return st


def block_detail(aoi, cells):
    """(stage, fraction of the block done, detail text) from the block's newest run log."""
    nested = os.path.join(work, "blocks", a.name, "aois", aoi)
    d = nested if os.path.isdir(nested) else os.path.join(work, aoi)
    logs = sorted(glob.glob(os.path.join(d, "reports", "logs", "*_run.log")), key=os.path.getmtime)
    stage = "plan"
    if logs:
        try:
            for l in open(logs[-1], errors="replace"):
                if m := re.search(r"== stage (\w+) ==", l):
                    stage = m.group(1)
        except OSError:
            pass
    clipped = len(glob.glob(os.path.join(d, "clipped", "*", "*.json")))
    shared_dl = os.path.join(work, "cache", "downloads")
    dl = len(glob.glob(os.path.join(shared_dl if os.path.isdir(shared_dl) else os.path.join(d, "downloads"), "*.tif")))
    i = STAGES.index(stage) if stage in STAGES else 0
    done_w = sum(STAGE_W[s] for s in STAGES[:i])
    inner = 0.0
    if stage in ("fetch", "clip"):  # fetch and clip are pipelined: count clipped sheets
        inner = min(clipped / max(cells, 1), 1.0)
        done_w = STAGE_W["plan"]
        frac = done_w + (STAGE_W["fetch"] + STAGE_W["clip"]) * inner
    else:
        frac = done_w + STAGE_W.get(stage, 0) * 0.5
    return stage, min(frac, 0.99), f"{dl} downloaded, {clipped}/{cells} clipped"


def bar(frac, width=40):
    n = int(frac * width)
    return "█" * n + "░" * (width - n)


def draw(st):
    out = []
    now = time.time()
    total_cells = st["cells_total"] or 1
    done_cells = sum(b[2] for b in st["blocks"])
    cur_txt, cur_frac, cur_cells = "starting…", 0.0, 0
    if st["current"]:
        n, aoi, cells, t_start = st["current"]
        stage, cur_frac, detail = block_detail(aoi, cells)
        cur_cells = cells
        cur_txt = f"block {n}/{st['total']} {aoi}: {stage} ({detail}), {fmt(now - t_start)} in"
    if st["combine"]:
        ovr = glob.glob(os.path.join(work, a.name, "*.vrt.ovr"))
        step = f"building statewide overviews, {os.path.getsize(ovr[0]) / 1e9:.1f} GB written" if ovr else "repairing seams across blocks"
        cur_txt = f"combining blocks: {step} ({fmt(now - st['combine'])} in)"
    block_share = 1.0 - a.combine_share
    frac = block_share * (done_cells + cur_frac * cur_cells) / total_cells
    if st["combine"]:
        frac = block_share + a.combine_share * 0.5
    if st["finished"]:
        frac = 1.0
    eta = None
    elapsed = now - st["t0"] if st["t0"] else 0
    built = [b for b in st["blocks"] if b[4] != 2]
    if built and not st["finished"]:
        rate = sum(b[3] for b in built) / max(sum(b[2] for b in built), 1)  # s per cell
        left_cells = total_cells - done_cells - cur_frac * cur_cells
        eta_blocks = rate * left_cells
        eta_combine = sum(b[3] for b in built) / max(len(built), 1) * 1.5
        # combine has no progress signal: show its estimate until it runs over, then "--:--"
        eta = (eta_blocks + eta_combine) if not st["combine"] else (eta_combine - (now - st["combine"]))
        if eta is not None and eta <= 0:
            eta = None
    out.append(f"\033[1mhistopo build: {a.name}\033[0m   ({time.strftime('%H:%M:%S')})")
    out.append("")
    out.append(f"  {bar(frac)}  {frac * 100:5.1f}%")
    rem = fmt(eta) if eta or not st["combine"] else "unknown (final step, no progress signal)"
    out.append(f"  elapsed {fmt(elapsed)}   remaining ~{rem}" + (f"   (done about {time.strftime('%H:%M', time.localtime(now + eta))})" if eta else ""))
    out.append("")
    out.append(f"  \033[1mNow:\033[0m {cur_txt}")
    out.append("")
    out.append(f"  \033[1mCompleted ({len(st['blocks'])}/{st['total'] or '?'} blocks, {done_cells}/{total_cells} quads):\033[0m")
    for n, aoi, cells, secs, code in st["blocks"][-12:]:
        flag = {0: "ok", 1: "ok, QA notes", 2: "FAILED"}.get(code, f"exit {code}")
        out.append(f"    ✓ block {n:>2} {aoi:<20} {cells:>2} quads  {fmt(secs):>7}  {flag}")
    if len(st["blocks"]) > 12:
        out.append(f"    … and {len(st['blocks']) - 12} earlier blocks")
    for f in st["failures"][-3:]:
        out.append(f"    ! {f[:110]}")
    if st["stop"]:
        out.append(f"  ! {st['stop']}")
    if st["finished"]:
        out.append("")
        out.append(f"  \033[1mDone:\033[0m {st['finished']}")
    sys.stdout.write("\033[H\033[2J" + "\n".join(out) + "\n")
    sys.stdout.flush()


while True:
    st = parse()
    draw(st)
    if st["finished"] or not alive(a.pid):
        break
    time.sleep(5)
st = parse()
draw(st)
if a.open:
    target = os.path.join(work, a.name)
    if os.path.isdir(target):
        subprocess.run(["open", target])

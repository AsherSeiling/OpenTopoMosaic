#!/usr/bin/env python3
"""Build a large area (e.g. a state) as blocks of 7.5' cells, then combine them.

Each block is an ordinary histopo AOI (its aoi.geojson = the block's cells, shrunk slightly so
neighbouring cells are not selected), built with pruning on, so peak disk stays at about one
block of intermediates. Blocks run nearest-first from --start, so a run cut short (disk budget,
time) still leaves a contiguous area. Every sheet is colour-corrected to the same fixed USGS
standard in clip, so blocks match without shared targets. A frozen copy of the binary is
used, so rebuilding histopo mid-run is safe.

  scripts/blocks.py --state Tennessee --name tn --template configs/putnam.toml \\
      --budget-gb 34
"""
import argparse, concurrent.futures, json, math, os, re, shutil, sqlite3, subprocess, sys, threading, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pdf_report import PdfReport  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--state", required=True)
ap.add_argument("--name", required=True, help="prefix for block AOI names; combined AOI = <name>")
ap.add_argument("--template", required=True)
ap.add_argument("--color-from", help="ignored (colour is corrected to the fixed USGS standard in clip)")
ap.add_argument("--work", default="~/histopo-work")
ap.add_argument("--region", help="state boundary GeoJSON (default <work>/cache/regions/<state>.geojson, fallback <work>/regions/); cells overlapping it are included")
ap.add_argument("--block-w", type=float, default=1.0, help="block width (deg)")
ap.add_argument("--block-h", type=float, default=0.5, help="block height (deg)")
ap.add_argument("--start", default="-85.5,36.15", help="lon,lat to build outward from")
ap.add_argument("--budget-gb", type=float, default=0.0, help="max total size of this area's dirs (0 = no limit)")
ap.add_argument("--min-free-gb", type=float, default=50.0, help="stop before a block would leave less free space on the work volume")
ap.add_argument("--prune", action="store_true", help="delete clipped sheets after each block's mosaic (for areas whose clips do not fit, e.g. CONUS at ~80 MB/quad); default keeps them so colour/seam changes only re-run the mosaic")
ap.add_argument("--peak-mb-per-sheet", type=float, default=180.0)
ap.add_argument("--bin", default="target/release/histopo")
ap.add_argument("--jobs", type=int, default=1, help="max concurrent blocks to build (overlapping downloads, clips, and COG encoding)")
ap.add_argument("--dry-run", action="store_true")
ap.add_argument("--plan-only", action="store_true", help="only plan all blocks (batched local catalog selection via `histopo plan-blocks`, no downloads or build) and skip combine")
ap.add_argument("--full-plan", action="store_true", help="with --plan-only: run remote /vsicurl/ title OCR and woodland probes during planning instead of fast local selection")
a = ap.parse_args()

work = os.path.expanduser(a.work)
if not os.path.isdir(work):
    sys.exit(f"work dir {work} not found (external drive not mounted?)")
block_root = os.path.join(work, "blocks", a.name)
cfg_dir = os.path.join(block_root, "configs")
aois_root = os.path.join(block_root, "aois")
log_dir = os.path.join(block_root, "logs")
os.makedirs(cfg_dir, exist_ok=True)
os.makedirs(aois_root, exist_ok=True)
os.makedirs(log_dir, exist_ok=True)
log_path = os.path.join(log_dir, "blocks.log")


def log(msg):
    line = f"{time.strftime('%Y-%m-%d %H:%M:%S')} {msg}"
    print(line, flush=True)
    with open(log_path, "a") as f:
        f.write(line + "\n")


def du(path):
    total = 0
    for root, _, files in os.walk(path):
        for f in files:
            try:
                total += os.lstat(os.path.join(root, f)).st_size
            except OSError:
                pass
    return total


SIZE_LEDGER = os.path.join(block_root, "sizes.json")
LEGACY_LEDGER = os.path.join(work, f"{a.name}_sizes.json")


def _load_sizes():
    for ledger in (SIZE_LEDGER, LEGACY_LEDGER):
        if os.path.exists(ledger):
            try:
                return json.load(open(ledger))
            except (OSError, json.JSONDecodeError):
                pass
    # Seed once from existing dirs on disk so resumed runs keep accurate totals.
    sizes = {}
    comb_dir = os.path.join(work, a.name)
    if os.path.isdir(comb_dir):
        sizes[a.name] = du(comb_dir)
    for root in (aois_root, work):
        if not os.path.isdir(root):
            continue
        for d in os.listdir(root):
            if d.startswith(a.name + "_"):
                sizes[d] = du(os.path.join(root, d))
    return sizes


_block_sizes = {} if a.plan_only else _load_sizes()


def _save_sizes():
    tmp = f"{SIZE_LEDGER}.tmp.{os.getpid()}"
    with open(tmp, "w") as f:
        json.dump(_block_sizes, f)
    os.replace(tmp, SIZE_LEDGER)


def update_block_size(aoi, path=None):
    p = path or (os.path.join(work, aoi) if aoi == a.name else os.path.join(aois_root, aoi))
    if os.path.isdir(p):
        _block_sizes[aoi] = du(p)
        _save_sizes()


def area_bytes():
    return sum(_block_sizes.values())


def free_bytes():
    return shutil.disk_usage(work).free


# cells of the state (or entire contiguous US when --state CONUS), 7.5' grid: every cell
# filed under the state plus every cell that overlaps the state boundary.
CONUS_EXCLUDE = (
    "Alaska", "Hawaii", "Puerto Rico", "Virgin Islands", "Guam", "American Samoa",
    "Northern Mariana Islands", "Federated States of Micronesia", "Republic of Palau",
)
db = sqlite3.connect(os.path.join(work, "catalog", "htmc.sqlite"))
if a.state.upper() == "CONUS":
    ph = ",".join("?" for _ in CONUS_EXCLUDE)
    cells = {(round(w * 8) / 8, round(s * 8) / 8) for w, s in db.execute(
        f"select west, south from sheets where grid_size like '7.5%' and state not in ({ph}) "
        "and west >= -125.5 and east <= -66.5 and south >= 24.0 and north <= 50.0",
        CONUS_EXCLUDE,
    )}
else:
    cells = {(round(w * 8) / 8, round(s * 8) / 8) for w, s in db.execute(
        "select west, south from sheets where state = ? and grid_size like '7.5%'", (a.state,))}
n_primary = len(cells)
region_slug = a.state.lower().replace(" ", "_") + ".geojson"
if a.region:
    region = os.path.expanduser(a.region)
else:
    cand_cache = os.path.join(work, "cache", "regions", region_slug)
    cand_legacy = os.path.join(work, "regions", region_slug)
    region = cand_cache if os.path.exists(cand_cache) else cand_legacy
if a.state.upper() != "CONUS" and os.path.exists(region):
    g = json.load(open(region))
    geoms = [f["geometry"] for f in g["features"]] if "features" in g else [g]
    rings = [poly[0] for gm in geoms for poly in (gm["coordinates"] if gm["type"] == "MultiPolygon" else [gm["coordinates"]])]

    ring_boxes = []
    for r in rings:
        if not r:
            continue
        rxs = [p[0] for p in r]
        rys = [p[1] for p in r]
        ring_boxes.append((r, min(rxs), min(rys), max(rxs), max(rys)))

    def inside(x, y):
        c = False
        for r, rx0, ry0, rx1, ry1 in ring_boxes:
            if not (rx0 <= x <= rx1 and ry0 <= y <= ry1):
                continue
            for i in range(len(r) - 1):
                (x1, y1), (x2, y2) = r[i], r[i + 1]
                if (y1 > y) != (y2 > y) and x < x1 + (y - y1) * (x2 - x1) / (y2 - y1):
                    c = not c
        return c

    verts = [p for r in rings for p in r]
    xs, ys = [p[0] for p in verts], [p[1] for p in verts]

    def overlaps(w, s, n=8):
        if not any(rx0 <= w + 0.125 and rx1 >= w and ry0 <= s + 0.125 and ry1 >= s for _, rx0, ry0, rx1, ry1 in ring_boxes):
            return False
        if any(inside(w + (i + 0.5) / n * 0.125, s + (j + 0.5) / n * 0.125) for i in range(n) for j in range(n)):
            return True
        return any(w < x < w + 0.125 and s < y < s + 0.125 for r, rx0, ry0, rx1, ry1 in ring_boxes if rx0 <= w + 0.125 and rx1 >= w and ry0 <= s + 0.125 and ry1 >= s for x, y in r)  # sliver: boundary vertex in the cell

    border = {(round(w * 8) / 8, round(s * 8) / 8) for (w, s) in db.execute(
        "select west, south from sheets where grid_size like '7.5%' and west > ? and west < ? and south > ? and south < ?",
        (min(xs) - 0.2, max(xs) + 0.2, min(ys) - 0.2, max(ys) + 0.2))}
    cells |= {c for c in border - cells if overlaps(*c)}
else:
    log(f"no boundary file {region}: using cells filed under {a.state} only")
cells = sorted(cells)
log(f"{a.state}: {len(cells)} cells")
log(f"  ({n_primary} filed under {a.state}, {len(cells) - n_primary} border cells filed under neighbouring states)")

blocks = {}
for w, s in cells:
    key = (math.floor(w / a.block_w) * a.block_w, math.floor(s / a.block_h) * a.block_h)
    blocks.setdefault(key, []).append((w, s))
x0, y0 = map(float, a.start.split(","))
order = sorted(blocks, key=lambda k: math.hypot(k[0] + a.block_w / 2 - x0, (k[1] + a.block_h / 2 - y0) * 1.2))

template = open(a.template).read()


def make_config(aoi, geoid="00", aoi_dir=None):
    t = re.sub(r'(?m)^dir = ".*"\n', "", template)
    repl = f'name = "{aoi}"' + (f'\ndir = "{aoi_dir}"' if aoi_dir else "")
    t = re.sub(r'(?m)^name = ".*"$', repl, t, count=1)
    t = re.sub(r'(?m)^geoid = ".*"$', f'geoid = "{geoid}"', t, count=1)
    t = re.sub(r"(?m)^prune_clipped = .*$", f"prune_clipped = {'true' if a.prune else 'false'}", t)
    p = os.path.join(cfg_dir, f"{aoi}.toml")
    open(p, "w").write(t)
    return p


binary = os.path.join(block_root, "bin", "histopo")
os.makedirs(os.path.dirname(binary), exist_ok=True)
# copy to a temp file and rename: overwriting a binary in place leaves macOS with a stale code
# signature for that inode and every later launch is killed (SIGKILL, exit -9)
shutil.copy2(a.bin, binary + ".new")
os.replace(binary + ".new", binary)

done, configs, block_rows = [], [], []
combine_status = "skipped"
run_t0 = time.time()
_state_lock = threading.Lock()
_reserved_bytes = 0
_stop_budget = False


def _prepare_block(i, key):
    global _reserved_bytes, _stop_budget
    cs = blocks[key]
    aoi = f"{a.name}_{key[0]:+07.2f}_{key[1]:05.2f}".replace("+", "e").replace("-", "w").replace(".", "")
    cfg = make_config(aoi, aoi_dir=f"blocks/{a.name}/aois/{aoi}")
    d = os.path.join(aois_root, aoi)
    os.makedirs(d, exist_ok=True)
    e = 0.002
    feats = [[[[w + e, s + e], [w + 0.125 - e, s + e], [w + 0.125 - e, s + 0.125 - e], [w + e, s + 0.125 - e], [w + e, s + e]]] for w, s in cs]
    json.dump({"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"block": aoi},
               "geometry": {"type": "MultiPolygon", "coordinates": feats}}]}, open(os.path.join(d, "aoi.geojson"), "w"))
    need = len(cs) * a.peak_mb_per_sheet * 1e6
    with _state_lock:
        if _stop_budget:
            return None
        used, free = area_bytes(), free_bytes()
        if (a.budget_gb > 0 and used + _reserved_bytes + need > a.budget_gb * 1e9) or free - _reserved_bytes - need < a.min_free_gb * 1e9:
            log(f"STOP before block {i + 1}/{len(order)} {aoi}: area {used / 1e9:.1f} GB, free {free / 1e9:.1f} GB, block needs ~{need / 1e9:.1f} GB")
            _stop_budget = True
            return ("budget_stop", i, aoi, len(cs), cfg, d, need)
        _reserved_bytes += need
    return ("ready", i, aoi, len(cs), cfg, d, need)


def _run_block(item):
    global _reserved_bytes
    _, i, aoi, n_cells, cfg, d, need = item
    with _state_lock:
        log(f"block {i + 1}/{len(order)} {aoi}: {n_cells} cells (area {area_bytes() / 1e9:.1f} GB, free {free_bytes() / 1e9:.1f} GB)")
    t0 = time.time()
    cmd = [binary, "plan", "--config", cfg] if a.plan_only else [binary, "run", "--config", cfg, "--resume"]
    r = subprocess.run(cmd, capture_output=True, text=True)
    dt = time.time() - t0
    with _state_lock:
        _reserved_bytes = max(0, _reserved_bytes - need)
        tail = [l for l in r.stdout.splitlines() if l.startswith("[")]
        log(f"  {aoi}: exit {r.returncode} in {dt:.0f}s")
        for l in tail:
            log("    " + l[:160])
        if r.returncode == 2:
            log("  HARD FAILURE: " + (r.stderr.strip().splitlines() or ["?"])[-1][:300])
            return (i, aoi, n_cells, False, cfg, [aoi, n_cells, "FAILED (2)", f"{dt:.0f}s", "-"])
        update_block_size(aoi, d)
        return (i, aoi, n_cells, True, cfg, [aoi, n_cells, f"ok ({r.returncode})", f"{dt:.0f}s", f"{_block_sizes.get(aoi, 0) / 1e6:.0f} MB"])


if a.dry_run:
    for i, key in enumerate(order):
        res = _prepare_block(i, key)
        if res is None:
            break
        status, _, aoi, n_cells, cfg, _, _ = res
        if status == "budget_stop":
            block_rows.append([aoi, n_cells, "budget_stop", "-", f"{_block_sizes.get(aoi, 0) / 1e6:.0f} MB"])
            break
        log(f"would build {aoi} ({n_cells} cells)")
        configs.append(cfg)
        block_rows.append([aoi, n_cells, "dry_run", "-", "-"])
elif a.plan_only:
    plan_items = []
    e = 0.002
    for i, key in enumerate(order):
        cs = blocks[key]
        aoi = f"{a.name}_{key[0]:+07.2f}_{key[1]:05.2f}".replace("+", "e").replace("-", "w").replace(".", "")
        cfg = make_config(aoi, aoi_dir=f"blocks/{a.name}/aois/{aoi}")
        d = os.path.join(aois_root, aoi)
        os.makedirs(d, exist_ok=True)
        feats = [[[[w + e, s + e], [w + 0.125 - e, s + e], [w + 0.125 - e, s + 0.125 - e], [w + e, s + 0.125 - e], [w + e, s + e]]] for w, s in cs]
        with open(os.path.join(d, "aoi.geojson"), "w") as f:
            json.dump({"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"block": aoi},
                       "geometry": {"type": "MultiPolygon", "coordinates": feats}}]}, f)
        plan_items.append((i, aoi, len(cs), cfg))
    manifest = os.path.join(block_root, "plan_manifest.txt")
    with open(manifest, "w") as f:
        for _, _, _, cfg in plan_items:
            f.write(cfg + "\n")
    mode_label = "full" if a.full_plan else "fast"
    log(f"batch-planning {len(plan_items)} blocks via histopo plan-blocks ({mode_label})")
    t0 = time.time()
    cmd = [binary, "plan-blocks", "--blocks-file", manifest]
    if not a.full_plan:
        cmd.append("--fast")
    r = subprocess.run(cmd, capture_output=True, text=True)
    dt = time.time() - t0
    by_aoi = {}
    for line in r.stdout.splitlines():
        if line.startswith("[plan-block] "):
            rest = line[len("[plan-block] "):]
            blk_name, _, note = rest.partition(":")
            by_aoi[blk_name.strip()] = note.strip()
        elif line.startswith("["):
            log("  " + line[:160])
    if r.returncode != 0:
        log("  PLAN-BLOCKS FAILED: " + (r.stderr.strip().splitlines() or ["?"])[-1][:300])
        for _, aoi, n_cells, _ in plan_items:
            block_rows.append([aoi, n_cells, f"FAILED ({r.returncode})", f"{dt:.1f}s", "-"])
    else:
        log(f"planned {len(plan_items)} blocks in {dt:.2f}s ({mode_label})")
        for _, aoi, n_cells, cfg in plan_items:
            configs.append(cfg)
            done.append(aoi)
            block_rows.append([aoi, n_cells, "ok (0)", f"{dt:.1f}s", by_aoi.get(aoi, "planned")])
else:
    jobs = max(1, int(a.jobs))
    results_by_idx = {}
    if jobs == 1:
        for i, key in enumerate(order):
            res = _prepare_block(i, key)
            if res is None:
                break
            if res[0] == "budget_stop":
                block_rows.append([res[2], res[3], "budget_stop", "-", f"{_block_sizes.get(res[2], 0) / 1e6:.0f} MB"])
                break
            r = _run_block(res)
            results_by_idx[i] = r
    else:
        log(f"running up to {jobs} blocks concurrently")
        pending = []
        with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as ex:
            for i, key in enumerate(order):
                res = _prepare_block(i, key)
                if res is None:
                    break
                if res[0] == "budget_stop":
                    results_by_idx[i] = (i, res[2], res[3], False, res[4], [res[2], res[3], "budget_stop", "-", f"{_block_sizes.get(res[2], 0) / 1e6:.0f} MB"])
                    break
                pending.append(ex.submit(_run_block, res))
                # Bound concurrent in-flight blocks to `jobs` so budget checks see completed pruning.
                while len(pending) >= jobs:
                    done_f, not_done = concurrent.futures.wait(pending, return_when=concurrent.futures.FIRST_COMPLETED)
                    for fut in done_f:
                        r = fut.result()
                        results_by_idx[r[0]] = r
                    pending = list(not_done)
                    if _stop_budget:
                        break
                if _stop_budget:
                    break
            for fut in concurrent.futures.as_completed(pending):
                r = fut.result()
                results_by_idx[r[0]] = r
    for i in sorted(results_by_idx):
        _, aoi, _, ok, cfg, row = results_by_idx[i]
        block_rows.append(row)
        if ok:
            configs.append(cfg)
            done.append(aoi)

if configs and not a.dry_run and not a.plan_only:
    combined = make_config(a.name, "04")
    log(f"combining {len(configs)} blocks -> {a.name}")
    r = subprocess.run([binary, "combine", "--config", combined, "--blocks", *configs], capture_output=True, text=True)
    for l in r.stdout.splitlines():
        log("  " + l)
    if r.returncode:
        combine_status = f"failed ({r.returncode})"
        log("  COMBINE FAILED: " + r.stderr.strip()[-500:])
    else:
        combine_status = "ok"
    update_block_size(a.name, os.path.join(work, a.name))
log(f"finished: {len(done)} blocks built; area {area_bytes() / 1e9:.1f} GB, free {free_bytes() / 1e9:.1f} GB")

rep = PdfReport(
    f"blocks.py report: {a.name}",
    f"State/area: {a.state} | Mode: {'dry-run' if a.dry_run else ('plan-only' if a.plan_only else 'build+combine')} | Block workspace: {block_root}",
    tool="blocks.py",
)
rep.facts([
    ("area / state", a.state),
    ("total cells", len(cells)),
    ("total blocks", len(order)),
    ("blocks finished", len(done)),
    ("combine status", combine_status),
    ("prune_clipped", str(bool(a.prune))),
    ("area footprint", f"{area_bytes() / 1e9:.2f} GB"),
    ("elapsed", f"{time.time() - run_t0:.1f} s"),
])
rep.heading("Block execution table")
rep.table(["block", "cells", "status", "time", "size"], [2.8, 0.8, 1.4, 1.0, 1.2], block_rows)
blocks_pdf = os.path.join(block_root, "reports", "blocks_report.pdf")
rep.save(blocks_pdf)
if not a.dry_run:
    comb_pdf = os.path.join(work, a.name, "reports", "pdf", "blocks_report.pdf")
    rep.save(comb_pdf)
log(f"report: {blocks_pdf}")

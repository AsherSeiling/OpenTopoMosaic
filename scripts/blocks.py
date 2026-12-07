#!/usr/bin/env python3
"""Build a large area (e.g. a state) as blocks of 7.5' cells, then combine them.

Each block is an ordinary histopo AOI (its aoi.geojson = the block's cells, shrunk slightly so
neighbouring cells are not selected), built with pruning on, so peak disk stays at about one
block of intermediates. Blocks run nearest-first from --start, so a run cut short (disk budget,
time) still leaves a contiguous area. Every sheet is colour-corrected to the same fixed USGS
standard in clip, so blocks match without shared targets. A frozen copy of the binary is
used, so rebuilding histopo mid-run is safe.

Block packing (--packing adaptive, default): cells are first bucketed into the fixed 1 x 0.5 deg
lattice, then undersized blocks (< --min-cells) are merged into neighbours (edge-sharing first,
then nearest) within --max-cells / --max-span / --min-fill, because each block costs a fixed
~30-45 s of plan/QA/mosaic/publish overhead. --packing grid keeps the plain lattice. See
scripts/block_packing.py. Ordering: with --jobs 1 blocks run nearest-first from --start (a cut-short
run leaves a contiguous area); with --jobs > 1 the largest blocks start first (longest-processing-
time-first, avoids a long tail) and --start is ignored. Cells on both sides of the antimeridian
(Aleutians) are never in one block and are combined as separate groups (<name>_e / <name>_w).

  scripts/blocks.py --state Tennessee --name tn --template configs/putnam.toml \\
      --budget-gb 34
"""
import argparse, concurrent.futures, json, math, os, re, shutil, sqlite3, subprocess, sys, threading, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pdf_report import PdfReport  # noqa: E402
import block_packing as bp  # noqa: E402

# The histopo binary reads `zoom = <u8>` in [[bands]] (pinned band zoom, probes skipped); pass --no-pin-zoom to turn off.
PIN_ZOOM_DEFAULT = True

ap = argparse.ArgumentParser()
ap.add_argument("--state", required=True)
ap.add_argument("--name", required=True, help="prefix for block AOI names; combined AOI = <name>")
ap.add_argument("--template", required=True)
ap.add_argument("--color-from", help="ignored (colour is corrected to the fixed USGS standard in clip)")
ap.add_argument("--work", default="~/histopo-work")
ap.add_argument("--region", help="state boundary GeoJSON (default <work>/cache/regions/<state>.geojson, fallback <work>/regions/); cells overlapping it are included")
ap.add_argument("--block-w", type=float, default=1.0, help="block width (deg)")
ap.add_argument("--block-h", type=float, default=0.5, help="block height (deg)")
ap.add_argument("--packing", choices=["adaptive", "grid"], default="adaptive", help="adaptive: merge undersized lattice blocks into neighbours; grid: fixed block-w x block-h lattice")
ap.add_argument("--min-cells", type=int, default=12, help="adaptive packing: blocks lighter than this many quad-equivalents (area weight: 1 = a 0.125 deg quad; wide high-latitude and irregular sheets scale by ground area) are merged into a neighbour when possible")
ap.add_argument("--max-cells", type=int, default=0, help="adaptive packing: never exceed this weight (quad-equivalents) per block (0 = a full lattice block, 32 for 1 x 0.5 deg)")
ap.add_argument("--max-span", default="2.0,1.0", help="adaptive packing: max merged block bbox 'W,H' in degrees")
ap.add_argument("--min-fill", type=float, default=0.15, help="adaptive packing: min cells area / bbox area of a merged block")
ap.add_argument("--pin-zoom", action=argparse.BooleanOptionalAction, default=PIN_ZOOM_DEFAULT, help="write one `zoom = N` per band (most common zoom over all blocks' band_res.json, from a cheap `plan-blocks --fast` pass) into every block config so blocks share one resolution; histopo reads [[bands]] zoom and skips its zoom probes")
ap.add_argument("--batch-plan", action=argparse.BooleanOptionalAction, default=True, help="before building, plan ALL blocks in one parallel `histopo plan-blocks` pass (title OCR, woodland and band probes cached for every block's own plan stage); no effect on --plan-only/--dry-run")
ap.add_argument("--prefetch-blocks", type=int, default=3, help="while blocks build, fetch (download) the raw scans of the next N blocks in a background thread (0 = off; needs --batch-plan for plan.json). Raw files go to the shared cache/downloads, ~8 MB per quad, checked against --min-free-gb")
ap.add_argument("--start", default="-85.5,36.15", help="lon,lat to build outward from")
ap.add_argument("--budget-gb", type=float, default=0.0, help="max total size of this area's dirs (0 = no limit)")
ap.add_argument("--min-free-gb", type=float, default=50.0, help="stop before a block would leave less free space on the work volume")
ap.add_argument("--prune", action="store_true", help="delete clipped sheets after each block's mosaic (for areas whose clips do not fit, e.g. CONUS at ~80 MB/quad); default keeps them so colour/seam changes only re-run the mosaic")
ap.add_argument("--peak-mb-per-sheet", type=float, default=180.0)
ap.add_argument("--bin", default="target/release/histopo")
ap.add_argument("--jobs", type=int, default=1, help="max concurrent blocks to build (overlapping downloads, clips, and COG encoding)")
ap.add_argument("--harmonize-blocks", action=argparse.BooleanOptionalAction, default=True, help="before combine, remove the tone step across block boundaries (`histopo harmonize-blocks`; also needs [mosaic] harmonize / harmonize_blocks, default on). Re-composes only the affected blocks from their clipped sheets (not with --prune); a rerun with unchanged inputs only hash-checks")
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
    cells = {bp.fp_round(r) for r in db.execute(
        f"select west, south, east, north from sheets where grid_size like '7.5%' and state not in ({ph}) "
        "and west >= -125.5 and east <= -66.5 and south >= 24.0 and north <= 50.0",
        CONUS_EXCLUDE,
    )}
else:
    # true sheet footprints (quads widen in longitude with latitude: 0.125 deg in the lower 48,
    # 0.17-0.3 deg in Alaska, irregular in Hawaii / Puerto Rico), not a fixed 1/8 deg lattice
    cells = {bp.fp_round(r) for r in db.execute(
        "select west, south, east, north from sheets where state = ? and grid_size like '7.5%'", (a.state,))}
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

    def overlaps(fp, n=8):
        w, s, e, nn = fp
        if not any(rx0 <= e and rx1 >= w and ry0 <= nn and ry1 >= s for _, rx0, ry0, rx1, ry1 in ring_boxes):
            return False
        if any(inside(w + (i + 0.5) / n * (e - w), s + (j + 0.5) / n * (nn - s)) for i in range(n) for j in range(n)):
            return True
        return any(w < x < e and s < y < nn for r, rx0, ry0, rx1, ry1 in ring_boxes if rx0 <= e and rx1 >= w and ry0 <= nn and ry1 >= s for x, y in r)  # sliver: boundary vertex in the cell

    border = {bp.fp_round(r) for r in db.execute(
        "select west, south, east, north from sheets where grid_size like '7.5%' and west > ? and west < ? and south > ? and south < ?",
        (min(xs) - 0.4, max(xs) + 0.4, min(ys) - 0.4, max(ys) + 0.4))}
    cells |= {c for c in border - cells if overlaps(c)}
else:
    log(f"no boundary file {region}: using cells filed under {a.state} only")
n_raw = len(cells)
cells = bp.dedupe_footprints(cells)  # editions with slightly different bounds -> one footprint
log(f"{a.state}: {len(cells)} cells (weight {bp.block_weight(cells):.1f} quad-equivalents; {n_raw - len(cells)} overlapping duplicate footprints merged)")
log(f"  ({n_primary} filed under {a.state}, {len(cells) - n_primary} border cells filed under neighbouring states)")

lattice_blocks = bp.lattice(cells, a.block_w, a.block_h)
if a.packing == "adaptive":
    max_span = tuple(float(x) for x in a.max_span.split(","))
    packed = bp.pack_blocks(cells, a.block_w, a.block_h, a.min_cells, a.max_cells, max_span, a.min_fill)
else:
    packed = [{"anchor": k, "cells": cs, "members": [k], "side": bp.lon_side(cs[0][0])} for k, cs in sorted(lattice_blocks.items())]
blocks = {b["anchor"]: b["cells"] for b in packed}
block_side = {b["anchor"]: b["side"] for b in packed}
x0, y0 = map(float, a.start.split(","))


def _center(k):
    bw_, bs_, be_, bn_ = bp.block_bbox(blocks[k])
    return math.hypot((bw_ + be_) / 2 - x0, ((bs_ + bn_) / 2 - y0) * 1.2)


if a.jobs > 1:
    # longest-processing-time-first: biggest blocks start first so the tail is made of small ones
    order = sorted(blocks, key=lambda k: (-round(bp.block_weight(blocks[k]), 3), _center(k), k))
else:
    order = sorted(blocks, key=lambda k: (_center(k), k))

n_before, n_after = len(lattice_blocks), len(blocks)
mn0, md0, mx0 = bp.size_stats([len(v) for v in lattice_blocks.values()])
mn1, md1, mx1 = bp.size_stats([len(v) for v in blocks.values()])
wmn, wmd, wmx = bp.size_stats([round(bp.block_weight(v), 1) for v in blocks.values()])
saved_s = (n_before - n_after) * bp.OVERHEAD_S
log(f"packing={a.packing}: {n_before} lattice blocks -> {n_after} blocks; cells/block min/median/max {mn0}/{md0:g}/{mx0} -> {mn1}/{md1:g}/{mx1}; "
    f"weight min/median/max {wmn}/{wmd:g}/{wmx}; {sum(1 for v in blocks.values() if bp.block_weight(v) < a.min_cells)} blocks still < {a.min_cells} weight; "
    f"est. fixed overhead saved ~{saved_s / 60:.1f} min (@{bp.OVERHEAD_S:.0f} s/block)")
sides = sorted(set(block_side.values()))
if len(sides) > 1:
    log("ANTIMERIDIAN: cells on both sides of +/-180 deg; they are kept in separate blocks. `histopo combine` builds one 3857 VRT "
        "over all block COGs, so a +/-180 span would be a world-wide raster: combining each side as its own group "
        f"({a.name}_e = lon >= 0, {a.name}_w = lon < 0), no combined layer across the antimeridian.")

template = open(a.template).read()
PINNED_ZOOMS = {}  # band -> zoom, set by _pin_zooms() when --pin-zoom


def make_config(aoi, geoid="00", aoi_dir=None):
    t = re.sub(r'(?m)^dir = ".*"\n', "", template)
    repl = f'name = "{aoi}"' + (f'\ndir = "{aoi_dir}"' if aoi_dir else "")
    t = re.sub(r'(?m)^name = ".*"$', repl, t, count=1)
    t = re.sub(r'(?m)^geoid = ".*"$', f'geoid = "{geoid}"', t, count=1)
    t = re.sub(r"(?m)^prune_clipped = .*$", f"prune_clipped = {'true' if a.prune else 'false'}", t)
    if PINNED_ZOOMS:
        t = bp.pin_zoom_in_config(t, PINNED_ZOOMS)
    p = os.path.join(cfg_dir, f"{aoi}.toml")
    open(p, "w").write(t)
    return p


def block_aoi_name(key):
    return bp.block_name(a.name, key)


def _write_block(key):
    """Write the block's aoi.geojson + config; returns (aoi, cfg, dir)."""
    cs = blocks[key]
    aoi = block_aoi_name(key)
    cfg = make_config(aoi, aoi_dir=f"blocks/{a.name}/aois/{aoi}")
    d = os.path.join(aois_root, aoi)
    os.makedirs(d, exist_ok=True)
    e = 0.002
    feats = [[[[w + e, s + e], [we - e, s + e], [we - e, sn - e], [w + e, sn - e], [w + e, s + e]]] for w, s, we, sn in cs]
    with open(os.path.join(d, "aoi.geojson"), "w") as f:
        json.dump({"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"block": aoi},
                   "geometry": {"type": "MultiPolygon", "coordinates": feats}}]}, f)
    return aoi, cfg, d


def _read_json(path):
    try:
        return json.load(open(path))
    except (OSError, json.JSONDecodeError):
        return None


def _pin_zooms(keys, write_keys=None, quiet=False):
    """Most common band zoom (weighted by probe samples) over `keys`' reports/band_res.json, which
    `histopo run` writes during clip (plan does not): so it comes from an earlier/resumed run or from
    the calibration block. Pins it in the configs of `write_keys` (default: keys)."""
    global PINNED_ZOOMS
    res = [_read_json(os.path.join(aois_root, block_aoi_name(k), "reports", "band_res.json")) for k in keys]
    res = [r for r in res if r]
    zooms = bp.pick_zooms(res)
    if not zooms:
        if not quiet:
            log("pin-zoom: no band_res.json found in any block (written by `run`, not `plan`); zoom NOT pinned")
        return
    spread = {}
    for r in res:
        for band, v in r.items():
            spread.setdefault(band, {}).setdefault(v.get("zoom"), 0)
            spread[band][v.get("zoom")] += 1
    log(f"pin-zoom: zoom per band {zooms} (blocks per zoom: {spread}); rewriting block configs")
    PINNED_ZOOMS = zooms
    for k in (write_keys if write_keys is not None else keys):
        _write_block(k)


def block_is_empty(d):
    """True when the block's mosaic built nothing (every sheet quarantined/dropped)."""
    m = _read_json(os.path.join(d, "reports", "mosaic.json"))
    if not m:
        return False
    layers = m.get("layers") or []
    return not m.get("built") and not m.get("reused") and all(l.get("status") == "empty" for l in layers)


def combine_group_name(key):
    return a.name if len(sides) == 1 else f"{a.name}_{block_side[key]}"


binary = os.path.join(block_root, "bin", "histopo")
os.makedirs(os.path.dirname(binary), exist_ok=True)
# copy to a temp file and rename: overwriting a binary in place leaves macOS with a stale code
# signature for that inode and every later launch is killed (SIGKILL, exit -9)
shutil.copy2(a.bin, binary + ".new")
os.replace(binary + ".new", binary)

done, configs, block_rows = [], [], []
combine_status = "skipped"
harmonize_blocks_status = "skipped"
run_t0 = time.time()
_state_lock = threading.Lock()
_reserved_bytes = 0
_stop_budget = False


def _prepare_block(i, key):
    global _reserved_bytes, _stop_budget
    cs = blocks[key]
    aoi, cfg, d = _write_block(key)
    need = bp.block_weight(cs) * a.peak_mb_per_sheet * 1e6
    with _state_lock:
        if _stop_budget:
            return None
        used, free = area_bytes(), free_bytes()
        if (a.budget_gb > 0 and used + _reserved_bytes + need > a.budget_gb * 1e9) or free - _reserved_bytes - need < a.min_free_gb * 1e9:
            log(f"STOP before block {i + 1}/{len(order)} {aoi}: area {used / 1e9:.1f} GB, free {free / 1e9:.1f} GB, block needs ~{need / 1e9:.1f} GB")
            _stop_budget = True
            return ("budget_stop", i, aoi, len(cs), cfg, d, need, key)
        _reserved_bytes += need
    return ("ready", i, aoi, len(cs), cfg, d, need, key)


# ---- background prefetch: `histopo run --stage fetch --resume` for the next --prefetch-blocks blocks ----
_pf_cond = threading.Condition()
_pf_frontier = 0          # blocks with index < frontier have started building
_pf_state = {}            # index -> running | done | skipped
_pf_bytes = {}            # index -> reserved raw bytes of a prefetched, not yet built block
_pf_quit = False
RAW_MB_PER_WEIGHT = 8.0   # raw GeoTIFF download per standard quad (area weight 1)


def _prefetch_loop():
    for i, key in enumerate(order):
        with _pf_cond:
            while not _pf_quit and i >= _pf_frontier + a.prefetch_blocks:
                _pf_cond.wait(timeout=5)
            if _pf_quit or _stop_budget:
                return
            if i < max(1, a.jobs) or i < _pf_frontier or _pf_state.get(i):
                continue  # the first wave starts at once (its own pipelined fetch+clip is as fast)
            aoi = block_aoi_name(key)
            d = os.path.join(aois_root, aoi)
            raw = bp.block_weight(blocks[key]) * RAW_MB_PER_WEIGHT * 1e6
            if not os.path.exists(os.path.join(d, "plan.json")):
                _pf_state[i] = "skipped"
                continue
            with _state_lock:
                if free_bytes() - _reserved_bytes - sum(_pf_bytes.values()) - raw < a.min_free_gb * 1e9:
                    log(f"prefetch: stopping at block {i + 1} {aoi}: not enough free space for ~{raw / 1e9:.2f} GB of raw scans")
                    return
            _pf_state[i] = "running"
            _pf_bytes[i] = raw
        t0 = time.time()
        r = subprocess.run([binary, "run", "--config", os.path.join(cfg_dir, f"{aoi}.toml"), "--stage", "fetch", "--resume"], capture_output=True, text=True)
        note = next((l[:140] for l in r.stdout.splitlines() if l.startswith("[")), "")
        log(f"prefetch block {i + 1}/{len(order)} {aoi}: exit {r.returncode} in {time.time() - t0:.1f}s {note}")
        with _pf_cond:
            _pf_state[i] = "done"
            _pf_cond.notify_all()


def _pf_block_started(i):
    """Called when block i starts building: wait for its prefetch (no two fetchers on one block), move the window."""
    global _pf_frontier
    with _pf_cond:
        _pf_frontier = max(_pf_frontier, i + 1)
        if _pf_state.get(i) is None:
            _pf_state[i] = "skipped"
        while _pf_state.get(i) == "running":
            _pf_cond.wait(timeout=5)
        _pf_cond.notify_all()


def _pf_block_finished(i):
    with _pf_cond:
        _pf_bytes.pop(i, None)


def _run_block(item):
    global _reserved_bytes
    _, i, aoi, n_cells, cfg, d, need, key = item
    if a.prefetch_blocks > 0 and a.batch_plan:
        _pf_block_started(i)
    with _state_lock:
        log(f"block {i + 1}/{len(order)} {aoi}: {n_cells} cells (area {area_bytes() / 1e9:.1f} GB, free {free_bytes() / 1e9:.1f} GB)")
    t0 = time.time()
    cmd = [binary, "plan", "--config", cfg] if a.plan_only else [binary, "run", "--config", cfg, "--resume"]
    r = subprocess.run(cmd, capture_output=True, text=True)
    dt = time.time() - t0
    _pf_block_finished(i)
    with _state_lock:
        _reserved_bytes = max(0, _reserved_bytes - need)
        tail = [l for l in r.stdout.splitlines() if l.startswith("[")]
        log(f"  {aoi}: exit {r.returncode} in {dt:.0f}s")
        for l in tail:
            log("    " + l[:160])
        if not a.plan_only and block_is_empty(d):
            # all sheets quarantined/dropped: nothing to combine; not a hard failure whatever the exit code
            log(f"  {aoi}: EMPTY (0 sheets built, exit {r.returncode}); excluded from combine")
            update_block_size(aoi, d)
            return (i, aoi, n_cells, False, cfg, [aoi, n_cells, f"EMPTY (exit {r.returncode})", f"{dt:.0f}s", f"{_block_sizes.get(aoi, 0) / 1e6:.0f} MB"], key, "empty")
        if r.returncode == 2:
            log("  HARD FAILURE: " + (r.stderr.strip().splitlines() or ["?"])[-1][:300])
            return (i, aoi, n_cells, False, cfg, [aoi, n_cells, "FAILED (2)", f"{dt:.0f}s", "-"], key, "failed")
        update_block_size(aoi, d)
        return (i, aoi, n_cells, True, cfg, [aoi, n_cells, f"ok ({r.returncode})", f"{dt:.0f}s", f"{_block_sizes.get(aoi, 0) / 1e6:.0f} MB"], key, "ok")


# existing block dirs from an earlier run (e.g. the old fixed lattice) that this packing does not use
_new_names = {block_aoi_name(k) for k in blocks}
_orphans = sorted(d for d in os.listdir(aois_root) if d.startswith(a.name + "_") and d not in _new_names and os.path.isdir(os.path.join(aois_root, d)))
if _orphans:
    log(f"NOTE: {len(_orphans)} existing block dir(s) under {aois_root} are not in this block set (earlier packing/lattice?); left untouched, "
        f"not combined: {', '.join(_orphans)}")


combine_groups = {}  # group name -> [cfg, ...]
empty_blocks, failed_blocks = [], []

if a.dry_run:
    if a.pin_zoom:
        log("pin-zoom: dry-run does not plan, zoom not pinned (use --plan-only to see the chosen zoom)")
    for i, key in enumerate(order):
        res = _prepare_block(i, key)
        if res is None:
            break
        status, _, aoi, n_cells, cfg, _, _, _ = res
        if status == "budget_stop":
            block_rows.append([aoi, n_cells, "budget_stop", "-", f"{_block_sizes.get(aoi, 0) / 1e6:.0f} MB"])
            break
        log(f"would build {aoi} ({n_cells} cells)")
        configs.append(cfg)
        done.append(aoi)
        block_rows.append([aoi, n_cells, "dry_run", "-", "-"])
elif a.plan_only:
    plan_items = []
    for i, key in enumerate(order):
        aoi, cfg, d = _write_block(key)
        plan_items.append((i, aoi, len(blocks[key]), cfg, key))
    manifest = os.path.join(block_root, "plan_manifest.txt")
    with open(manifest, "w") as f:
        for _, _, _, cfg, _ in plan_items:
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
        for _, aoi, n_cells, _, _ in plan_items:
            block_rows.append([aoi, n_cells, f"FAILED ({r.returncode})", f"{dt:.1f}s", "-"])
    else:
        log(f"planned {len(plan_items)} blocks in {dt:.2f}s ({mode_label})")
        if a.pin_zoom:
            log("pin-zoom (plan-only): band zoom is only measured by `run`; using band_res.json of any earlier run of these blocks")
            _pin_zooms([k for *_, k in plan_items])
        for _, aoi, n_cells, cfg, _ in plan_items:
            configs.append(cfg)
            done.append(aoi)
            block_rows.append([aoi, n_cells, "ok (0)", f"{dt:.1f}s", by_aoi.get(aoi, "planned")])
else:
    jobs = max(1, int(a.jobs))
    calibrate = False
    if a.pin_zoom:
        # zoom comes from band_res.json of earlier runs of these blocks; else the largest block is
        # built first (alone), its zoom is pinned in every other block's config
        _pin_zooms(order, quiet=True)
        if not PINNED_ZOOMS and order:
            big = max(order, key=lambda k: (round(bp.block_weight(blocks[k]), 3), tuple(-x for x in k)))
            order.remove(big)
            order.insert(0, big)
            calibrate = True
            log(f"pin-zoom: no earlier band_res.json; calibrating on the largest block {block_aoi_name(big)} first")
    if a.batch_plan:
        for k in order:
            _write_block(k)
        manifest = os.path.join(block_root, "plan_manifest.txt")
        with open(manifest, "w") as f:
            for k in order:
                f.write(os.path.join(cfg_dir, f"{block_aoi_name(k)}.toml") + "\n")
        log(f"batch-planning {len(order)} blocks (histopo plan-blocks, full: title OCR + woodland probes in parallel, cached for each block's run)")
        t0 = time.time()
        pr = subprocess.run([binary, "plan-blocks", "--blocks-file", manifest], capture_output=True, text=True)
        log(f"  batch plan {'ok' if pr.returncode == 0 else 'FAILED (' + str(pr.returncode) + '): ' + (pr.stderr.strip().splitlines() or ['?'])[-1][:200]} in {time.time() - t0:.1f}s")
    elif a.prefetch_blocks > 0:
        log("prefetch needs --batch-plan (plan.json per block): prefetch disabled")
    _pf_thread = None
    if a.batch_plan and a.prefetch_blocks > 0 and len(order) > 1:
        _pf_thread = threading.Thread(target=_prefetch_loop, daemon=True, name="prefetch")
        _pf_thread.start()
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
            if calibrate and i == 0:
                _pin_zooms([key], order[1:])
    else:
        log(f"running up to {jobs} blocks concurrently, largest blocks first")
        pending = []
        with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as ex:
            for i, key in enumerate(order):
                res = _prepare_block(i, key)
                if res is None:
                    break
                if res[0] == "budget_stop":
                    results_by_idx[i] = (i, res[2], res[3], False, res[4], [res[2], res[3], "budget_stop", "-", f"{_block_sizes.get(res[2], 0) / 1e6:.0f} MB"], res[7], "budget_stop")
                    break
                pending.append(ex.submit(_run_block, res))
                if calibrate and i == 0:
                    r = pending.pop().result()
                    results_by_idx[r[0]] = r
                    _pin_zooms([key], order[1:])
                    continue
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
        _, aoi, _, ok, cfg, row, key, kind = results_by_idx[i]
        block_rows.append(row)
        if ok:
            combine_groups.setdefault(combine_group_name(key), []).append(cfg)
            done.append(aoi)
        elif kind == "empty":
            empty_blocks.append(aoi)
        elif kind == "failed":
            failed_blocks.append(aoi)
    configs = [c for g in combine_groups.values() for c in g]
    with _pf_cond:
        _pf_quit = True
        _pf_cond.notify_all()

if combine_groups:
    for gname, gcfgs in sorted(combine_groups.items()):
        combined = make_config(gname, "04")
        hcmd = bp.harmonize_blocks_command(binary, combined, gcfgs, enabled=a.harmonize_blocks and not a.prune)
        if hcmd:
            log(f"cross-block colour harmonisation: {len(gcfgs)} blocks -> {gname} (measure block boundaries, solve per-block fields, re-compose changed blocks)")
            hr = subprocess.run(hcmd, capture_output=True, text=True)
            for l in hr.stdout.splitlines():
                log("  " + l)
            if hr.returncode:
                harmonize_blocks_status = f"failed ({hr.returncode})"
                log(f"  HARMONIZE-BLOCKS FAILED ({gname}; combining the blocks as built): " + hr.stderr.strip()[-500:])
            else:
                harmonize_blocks_status = "ok" if harmonize_blocks_status in ("skipped", "ok") else harmonize_blocks_status
        elif a.harmonize_blocks and a.prune and len(gcfgs) > 1:
            log("cross-block colour harmonisation skipped: --prune deletes the clipped sheets it re-composes from")
        log(f"combining {len(gcfgs)} blocks -> {gname}")
        r = subprocess.run([binary, "combine", "--config", combined, "--blocks", *gcfgs], capture_output=True, text=True)
        for l in r.stdout.splitlines():
            log("  " + l)
        if r.returncode:
            combine_status = f"failed ({r.returncode})" if combine_status in ("skipped", "ok") else combine_status + f"; {gname} failed ({r.returncode})"
            log(f"  COMBINE FAILED ({gname}): " + r.stderr.strip()[-500:])
        elif combine_status == "skipped":
            combine_status = "ok"
        update_block_size(gname, os.path.join(work, gname))
if empty_blocks:
    log(f"EMPTY blocks (all sheets quarantined; not failures, excluded from combine): {', '.join(empty_blocks)}")
if failed_blocks:
    log(f"FAILED blocks: {', '.join(failed_blocks)}")
if a.dry_run:
    verb = f"{len(done)} blocks would be built"
elif a.plan_only:
    verb = f"{len(done)} blocks planned"
else:
    verb = f"{len(done)} blocks built ({len(empty_blocks)} empty, {len(failed_blocks)} failed)"
log(f"finished: {verb}; area {area_bytes() / 1e9:.1f} GB, free {free_bytes() / 1e9:.1f} GB")

rep = PdfReport(
    f"blocks.py report: {a.name}",
    f"State/area: {a.state} | Mode: {'dry-run' if a.dry_run else ('plan-only' if a.plan_only else 'build+combine')} | Block workspace: {block_root}",
    tool="blocks.py",
)
rep.facts([
    ("area / state", a.state),
    ("total cells", len(cells)),
    ("packing", f"{a.packing}: {n_before} lattice blocks -> {n_after} blocks, cells/block min/median/max {mn1}/{md1:g}/{mx1}"),
    ("total blocks", len(order)),
    ("blocks " + ("planned" if a.plan_only else "would build" if a.dry_run else "finished"), len(done)),
    ("empty blocks (no sheets built)", ", ".join(empty_blocks) or "none"),
    ("zoom pinned", str(PINNED_ZOOMS) if PINNED_ZOOMS else "no"),
    ("cross-block harmonisation", harmonize_blocks_status),
    ("combine status", combine_status),
    ("prune_clipped", str(bool(a.prune))),
    ("area footprint", f"{area_bytes() / 1e9:.2f} GB"),
    ("elapsed", f"{time.time() - run_t0:.1f} s"),
])
rep.heading("Block execution table")
rep.table(["block", "cells", "status", "time", "size"], [2.8, 0.8, 1.4, 1.0, 1.2], block_rows)
blocks_pdf = os.path.join(block_root, "reports", "blocks_report.pdf")
rep.save(blocks_pdf)
if not a.dry_run and not a.plan_only:
    for gname in sorted(combine_groups) or [a.name]:
        if os.path.isdir(os.path.join(work, gname)):
            rep.save(os.path.join(work, gname, "reports", "pdf", "blocks_report.pdf"))
log(f"report: {blocks_pdf}")

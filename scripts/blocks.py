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
import argparse, json, math, os, re, shutil, sqlite3, subprocess, sys, time

ap = argparse.ArgumentParser()
ap.add_argument("--state", required=True)
ap.add_argument("--name", required=True, help="prefix for block AOI names; combined AOI = <name>")
ap.add_argument("--template", required=True)
ap.add_argument("--color-from", help="ignored (colour is corrected to the fixed USGS standard in clip)")
ap.add_argument("--work", default="~/histopo-work")
ap.add_argument("--region", help="state boundary GeoJSON (default <work>/regions/<state>.geojson); cells overlapping it are included")
ap.add_argument("--block-w", type=float, default=1.0, help="block width (deg)")
ap.add_argument("--block-h", type=float, default=0.5, help="block height (deg)")
ap.add_argument("--start", default="-85.5,36.15", help="lon,lat to build outward from")
ap.add_argument("--budget-gb", type=float, default=0.0, help="max total size of this area's dirs (0 = no limit)")
ap.add_argument("--min-free-gb", type=float, default=50.0, help="stop before a block would leave less free space on the work volume")
ap.add_argument("--prune", action="store_true", help="delete clipped sheets after each block's mosaic (for areas whose clips do not fit, e.g. CONUS at ~80 MB/quad); default keeps them so colour/seam changes only re-run the mosaic")
ap.add_argument("--peak-mb-per-sheet", type=float, default=180.0)
ap.add_argument("--bin", default="target/release/histopo")
ap.add_argument("--dry-run", action="store_true")
ap.add_argument("--plan-only", action="store_true", help="only run `histopo plan` per block (selection catalog, no downloads or build) and skip combine")
a = ap.parse_args()

work = os.path.expanduser(a.work)
if not os.path.isdir(work):
    sys.exit(f"work dir {work} not found (external drive not mounted?)")
cfg_dir = os.path.join(work, f"{a.name}_configs")
os.makedirs(cfg_dir, exist_ok=True)
log_path = os.path.join(work, f"{a.name}_blocks.log")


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


SIZE_LEDGER = os.path.join(work, f"{a.name}_sizes.json")


def _load_sizes():
    if os.path.exists(SIZE_LEDGER):
        try:
            return json.load(open(SIZE_LEDGER))
        except (OSError, json.JSONDecodeError):
            pass
    # Seed once from existing dirs on disk so resumed runs keep accurate totals.
    sizes = {}
    for d in os.listdir(work):
        if d == a.name or d.startswith(a.name + "_"):
            sizes[d] = du(os.path.join(work, d))
    return sizes


_block_sizes = _load_sizes()


def _save_sizes():
    tmp = SIZE_LEDGER + ".tmp"
    json.dump(_block_sizes, open(tmp, "w"))
    os.replace(tmp, SIZE_LEDGER)


def update_block_size(aoi):
    p = os.path.join(work, aoi)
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
region = os.path.expanduser(a.region) if a.region else os.path.join(work, "regions", a.state.lower().replace(" ", "_") + ".geojson")
if a.state.upper() != "CONUS" and os.path.exists(region):
    g = json.load(open(region))
    geoms = [f["geometry"] for f in g["features"]] if "features" in g else [g]
    rings = [poly[0] for gm in geoms for poly in (gm["coordinates"] if gm["type"] == "MultiPolygon" else [gm["coordinates"]])]

    def inside(x, y):
        c = False
        for r in rings:
            for i in range(len(r) - 1):
                (x1, y1), (x2, y2) = r[i], r[i + 1]
                if (y1 > y) != (y2 > y) and x < x1 + (y - y1) * (x2 - x1) / (y2 - y1):
                    c = not c
        return c

    verts = [p for r in rings for p in r]
    xs, ys = [p[0] for p in verts], [p[1] for p in verts]

    def overlaps(w, s, n=8):
        if any(inside(w + (i + 0.5) / n * 0.125, s + (j + 0.5) / n * 0.125) for i in range(n) for j in range(n)):
            return True
        return any(w < x < w + 0.125 and s < y < s + 0.125 for x, y in verts)  # sliver: boundary vertex in the cell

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


def make_config(aoi, geoid="00"):
    t = re.sub(r'(?m)^name = ".*"$', f'name = "{aoi}"', template, count=1)
    t = re.sub(r'(?m)^geoid = ".*"$', f'geoid = "{geoid}"', t, count=1)
    t = re.sub(r"(?m)^prune_clipped = .*$", f"prune_clipped = {'true' if a.prune else 'false'}", t)
    p = os.path.join(cfg_dir, f"{aoi}.toml")
    open(p, "w").write(t)
    return p


binary = os.path.join(work, f"{a.name}_bin", "histopo")
os.makedirs(os.path.dirname(binary), exist_ok=True)
# copy to a temp file and rename: overwriting a binary in place leaves macOS with a stale code
# signature for that inode and every later launch is killed (SIGKILL, exit -9)
shutil.copy2(a.bin, binary + ".new")
os.replace(binary + ".new", binary)

done, configs = [], []
for i, key in enumerate(order):
    cs = blocks[key]
    aoi = f"{a.name}_{key[0]:+07.2f}_{key[1]:05.2f}".replace("+", "e").replace("-", "w").replace(".", "")
    cfg = make_config(aoi)
    d = os.path.join(work, aoi)
    os.makedirs(d, exist_ok=True)
    e = 0.002
    feats = [[[[w + e, s + e], [w + 0.125 - e, s + e], [w + 0.125 - e, s + 0.125 - e], [w + e, s + 0.125 - e], [w + e, s + e]]] for w, s in cs]
    json.dump({"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"block": aoi},
               "geometry": {"type": "MultiPolygon", "coordinates": feats}}]}, open(os.path.join(d, "aoi.geojson"), "w"))
    need = len(cs) * a.peak_mb_per_sheet * 1e6
    used, free = area_bytes(), free_bytes()
    if (a.budget_gb > 0 and used + need > a.budget_gb * 1e9) or free - need < a.min_free_gb * 1e9:
        log(f"STOP before block {i + 1}/{len(order)} {aoi}: area {used / 1e9:.1f} GB, free {free / 1e9:.1f} GB, block needs ~{need / 1e9:.1f} GB")
        break
    if a.dry_run:
        log(f"would build {aoi} ({len(cs)} cells)")
        configs.append(cfg)
        continue
    log(f"block {i + 1}/{len(order)} {aoi}: {len(cs)} cells (area {used / 1e9:.1f} GB, free {free / 1e9:.1f} GB)")
    t0 = time.time()
    cmd = [binary, "plan", "--config", cfg] if a.plan_only else [binary, "run", "--config", cfg, "--resume"]
    r = subprocess.run(cmd, capture_output=True, text=True)
    tail = [l for l in r.stdout.splitlines() if l.startswith("[")]
    log(f"  exit {r.returncode} in {time.time() - t0:.0f}s")
    for l in tail:
        log("    " + l[:160])
    if r.returncode == 2:
        log("  HARD FAILURE: " + (r.stderr.strip().splitlines() or ["?"])[-1][:300])
        continue
    configs.append(cfg)
    done.append(aoi)
    update_block_size(aoi)

if configs and not a.dry_run and not a.plan_only:
    combined = make_config(a.name, "04")
    log(f"combining {len(configs)} blocks -> {a.name}")
    r = subprocess.run([binary, "combine", "--config", combined, "--blocks", *configs], capture_output=True, text=True)
    for l in r.stdout.splitlines():
        log("  " + l)
    if r.returncode:
        log("  COMBINE FAILED: " + r.stderr.strip()[-500:])
    update_block_size(a.name)
log(f"finished: {len(done)} blocks built; area {area_bytes() / 1e9:.1f} GB, free {free_bytes() / 1e9:.1f} GB")

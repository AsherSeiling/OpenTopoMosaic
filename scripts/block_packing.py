"""Adaptive block packing for scripts/blocks.py (pure functions, no I/O).

Cells are 7.5' (0.125 deg) squares identified by their (west, south) corner. Blocks start as
the fixed lattice (`block_w` x `block_h` degrees; default 1 x 0.5 = up to 32 cells) and
undersized blocks are then merged into neighbours, because every block is a full `histopo run`
with a fixed ~30-45 s overhead (plan + title OCR, zoom probe, QA, mosaic, publish, report).

Limits (a merge is rejected if it would break any of them):
  * merged cell count <= max_cells (default: the cell count of a full lattice block)
  * merged bbox <= max_span_w x max_span_h degrees (the block raster extent = its bbox)
  * merged fill ratio (cells area / bbox area) >= min_fill
  * never across the antimeridian: cells at west >= 0 and west < 0 are never in one block
    (a block spanning +179.9 .. -179.9 would have a 360 deg wide bbox)

Merge preference: partner sharing an edge (seams stay inside one block, where seam repair is
better than cross-block combine repair), then smallest gap, then most compact result.
Everything is deterministic (stable sort keys only).
"""
import math

CELL = 0.125
OVERHEAD_S = 35.0  # fixed per-block overhead, mid of the observed 30-45 s
REF_LAT = 49.0     # below this a quad's weight is its degree area / 0.125^2; above, ground area


def fp_round(fp):
    return tuple(round(float(x), 4) for x in fp)


def fp_area(fp):
    return max(0.0, fp[2] - fp[0]) * max(0.0, fp[3] - fp[1])


def cell_weight(fp):
    """Work/size of a footprint in 'lower-48 quad' units (1.0 = a 0.125 x 0.125 deg quad).

    Quads widen in longitude with latitude, so below 49N it is the degree area / 0.125^2 and above
    it the ground area (lon width x cos(lat) x lat height) relative to a 0.125 quad at 49N: a
    0.1875-wide quad at 58N weighs ~1.2, not 1.5.
    """
    a = fp_area(fp) / (CELL * CELL)
    lat = abs((fp[1] + fp[3]) / 2)
    if lat <= REF_LAT:
        return a
    return a * math.cos(math.radians(lat)) / math.cos(math.radians(REF_LAT))


def _overlap_frac(a, b):
    iw = min(a[2], b[2]) - max(a[0], b[0])
    ih = min(a[3], b[3]) - max(a[1], b[1])
    if iw <= 0 or ih <= 0:
        return 0.0
    return iw * ih / max(1e-12, min(fp_area(a), fp_area(b)))


def dedupe_footprints(fps, overlap=0.5):
    """Distinct quad footprints from catalog rows (one row per edition/scan, so repeats).

    Footprints are rounded to 1e-4 deg. Footprints that overlap an already-kept one by more than
    `overlap` of the smaller area are editions of the same cell with slightly different bounds
    (irregular Hawaii / Puerto Rico sheets): the most frequent (then larger, then smaller coords)
    footprint wins. Genuinely different neighbouring quads (overlap < 50%) are all kept.
    Deterministic, spatially indexed (fast for CONUS).
    """
    counts = {}
    for fp in fps:
        k = fp_round(fp)
        counts[k] = counts.get(k, 0) + 1
    order = sorted(counts, key=lambda k: (-counts[k], -fp_area(k), k))
    kept, index = [], {}
    for k in order:
        cells = {(i, j) for i in range(math.floor(k[0] / 0.5), math.floor(k[2] / 0.5) + 1)
                 for j in range(math.floor(k[1] / 0.5), math.floor(k[3] / 0.5) + 1)}
        if any(_overlap_frac(k, o) > overlap for c in cells for o in index.get(c, ())):
            continue
        kept.append(k)
        for c in cells:
            index.setdefault(c, []).append(k)
    return sorted(kept)


def lon_side(w):
    """'e' for cells east of the prime meridian (incl. the Aleutians west of 180E), else 'w'."""
    return "e" if w >= 0 else "w"


def lattice_key(c, block_w, block_h):
    return (math.floor(c[0] / block_w + 1e-9) * block_w, math.floor(c[1] / block_h + 1e-9) * block_h)


def lattice(cells, block_w=1.0, block_h=0.5):
    """The old behaviour: {lattice key (floor of footprint west/south): sorted footprints}."""
    out = {}
    for c in sorted(cells):
        out.setdefault(lattice_key(c, block_w, block_h), []).append(c)
    return out


class _G:
    __slots__ = ("anchor", "anchor_n", "cells", "members", "side", "box", "wt")

    def __init__(self, anchor, cells, side):
        self.anchor = anchor
        self.cells = list(cells)
        self.wt = sum(cell_weight(c) for c in cells)
        self.anchor_n = self.wt
        self.members = [anchor]
        self.side = side
        self.box = _box(self.cells)

    @property
    def n(self):
        return self.wt


def _box(cells):
    return (min(c[0] for c in cells), min(c[1] for c in cells), max(c[2] for c in cells), max(c[3] for c in cells))


def _union_box(a, b):
    return (min(a[0], b[0]), min(a[1], b[1]), max(a[2], b[2]), max(a[3], b[3]))


TOL = 1e-3


def _gap_and_edge(a, b):
    """(distance in degrees between the closest footprints, whether the groups share an edge)."""
    best = None
    edge = False
    for p in a.cells:
        for q in b.cells:
            dx = max(0.0, max(p[0], q[0]) - min(p[2], q[2]))
            dy = max(0.0, max(p[1], q[1]) - min(p[3], q[3]))
            if (dx < TOL and dy < TOL):
                pass
            if dx < TOL and min(p[3], q[3]) - max(p[1], q[1]) > TOL:
                edge = True
            if dy < TOL and min(p[2], q[2]) - max(p[0], q[0]) > TOL:
                edge = True
            d = math.hypot(dx, dy)
            if best is None or d < best:
                best = d
    return best, edge


def pack_blocks(cells, block_w=1.0, block_h=0.5, min_cells=12, max_cells=0,
                max_span=(2.0, 1.0), min_fill=0.15):
    """Return a list of blocks sorted by anchor key.

    `cells` are true footprints (west, south, east, north). Sizes (`min_cells`, `max_cells`) are
    in weight units (see cell_weight; 1.0 = standard quad). Each block: {"anchor": lattice key of
    its heaviest member, "cells": sorted footprints, "members": sorted lattice keys merged,
    "side": 'e'|'w'}.  `max_cells` 0 = weight of a full lattice block (block_w/0.125 * block_h/0.125).
    """
    if max_cells <= 0:
        max_cells = max(1, round(block_w / CELL) * round(block_h / CELL))
    lat = lattice(set(cells), block_w, block_h)
    groups = {}
    for key, cs in lat.items():
        # a lattice block can't straddle the antimeridian, but keep the sides apart regardless
        for side in ("e", "w"):
            sub = [c for c in cs if lon_side(c[0]) == side]
            if sub:
                groups[(key, side)] = _G(key, sub, side)
    settled = set()

    def fits(a, b):
        if a.side != b.side or a.n + b.n > max_cells + 1e-9:
            return None
        box = _union_box(a.box, b.box)
        if box[2] - box[0] > max_span[0] + 1e-9 or box[3] - box[1] > max_span[1] + 1e-9:
            return None
        fill = (sum(fp_area(c) for c in a.cells) + sum(fp_area(c) for c in b.cells)) / ((box[2] - box[0]) * (box[3] - box[1]))
        return fill if fill >= min_fill else None

    while True:
        small = sorted((g for k, g in groups.items() if g.n < min_cells and k not in settled),
                       key=lambda g: (round(g.n, 6), g.anchor, g.side))
        if not small:
            break
        a = small[0]
        akey = (a.anchor, a.side)
        best = None
        for bkey in sorted(groups):
            b = groups[bkey]
            if b is a:
                continue
            fill = fits(a, b)
            if fill is None:
                continue
            gap, edge = _gap_and_edge(a, b)
            score = (0 if edge else 1, round(gap, 4), -round(fill, 6), round(b.n, 6), b.anchor, b.side)
            if best is None or score < best[0]:
                best = (score, bkey)
        if best is None:
            settled.add(akey)
            continue
        b = groups[best[1]]
        # merged group is anchored on its heaviest member (ties: smaller key)
        keep, drop = (a, b) if (round(a.anchor_n, 6), tuple(-x for x in a.anchor)) > (round(b.anchor_n, 6), tuple(-x for x in b.anchor)) else (b, a)
        keep.cells = sorted(keep.cells + drop.cells)
        keep.wt += drop.wt
        keep.members = sorted(keep.members + drop.members)
        keep.box = _box(keep.cells)
        del groups[(drop.anchor, drop.side)]
        settled.discard((keep.anchor, keep.side))
    out = [{"anchor": g.anchor, "cells": sorted(g.cells), "members": sorted(g.members), "side": g.side}
           for g in groups.values()]
    out.sort(key=lambda b: (b["anchor"], b["side"]))
    return out


def block_weight(cells):
    return sum(cell_weight(c) for c in cells)


def block_bbox(cells):
    """(west, south, east, north) in degrees."""
    return _box(list(cells))


def fill_ratio(cells):
    x0, y0, x1, y1 = _box(list(cells))
    return sum(fp_area(c) for c in cells) / ((x1 - x0) * (y1 - y0))


def block_name(prefix, key):
    return f"{prefix}_{key[0]:+07.2f}_{key[1]:05.2f}".replace("+", "e").replace("-", "w").replace(".", "")


def size_stats(sizes):
    """(min, median, max) of block cell counts."""
    s = sorted(sizes)
    if not s:
        return (0, 0, 0)
    n = len(s)
    med = s[n // 2] if n % 2 else (s[n // 2 - 1] + s[n // 2]) / 2
    return (s[0], med, s[-1])


def pick_zooms(band_res_list):
    """Most common zoom per band over blocks, weighted by `samples` (ties -> finest).

    `band_res_list` = parsed band_res.json dicts: {band: {"zoom": z, "samples": n, ...}}.
    """
    votes = {}
    for br in band_res_list:
        for band, v in (br or {}).items():
            z = v.get("zoom")
            if z is None:
                continue
            votes.setdefault(band, {}).setdefault(int(z), 0)
            votes[band][int(z)] += max(1, int(v.get("samples") or 1))
    return {band: max(zs, key=lambda z: (zs[z], z)) for band, zs in votes.items()}


def pin_zoom_in_config(text, zooms):
    """Write `zoom = N` right after `name = "<band>"` in each matching `[[bands]]` table."""
    lines = text.split("\n")
    out, in_band, cur = [], False, None
    for ln in lines:
        s = ln.strip()
        if s.startswith("["):
            in_band = s == "[[bands]]"
            cur = None
        if in_band and s.startswith("zoom") and "=" in s and s.split("=")[0].strip() == "zoom":
            continue  # replaced below
        out.append(ln)
        if in_band and s.startswith("name") and s.split("=")[0].strip() == "name":
            cur = s.split("=", 1)[1].strip().strip('"').strip("'")
            if cur in zooms:
                out.append(f"zoom = {int(zooms[cur])}")
    return "\n".join(out)


def harmonize_blocks_command(binary, combined_cfg, block_cfgs, enabled=True):
    """argv of the cross-block colour pass for one combine group, or None when it does not apply
    (switched off, or fewer than 2 blocks). The binary itself honours `[mosaic] harmonize` /
    `harmonize_blocks`, skips unchanged inputs (`reports/harmonize_blocks_<epoch>_<band>.json` in the
    combined area) and only re-composes blocks whose colour field changed."""
    cfgs = list(block_cfgs)
    if not enabled or len(cfgs) < 2:
        return None
    return [binary, "harmonize-blocks", "--config", combined_cfg, "--blocks", *sorted(cfgs)]

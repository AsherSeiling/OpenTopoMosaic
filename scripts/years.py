#!/usr/bin/env python3
"""Year availability of 7.5' topo quads per region (runs queries/years.sql).

usage: scripts/years.py --catalog ~/histopo-work/catalog/htmc.sqlite \
           --region putnam=~/histopo-work/putnam/aoi.geojson \
           --region tn=path/to/tn.geojson --region conus=conus [--out report.md]

A region is a GeoJSON (Polygon/MultiPolygon features; the 7.5' cells intersecting it) or the
word "conus" (every cell with a quad from the 48 contiguous states + DC). Stdlib only.
"""
import argparse, json, math, os, pathlib, re, sqlite3, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pdf_report import PdfReport  # noqa: E402

CONUS_EXCLUDE = {"Alaska", "Hawaii", "Puerto Rico", "Virgin Islands", "Guam", "American Samoa",
                 "Northern Mariana Islands", "Federated States of Micronesia", "Republic of Palau"}
SQL = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "queries", "years.sql")


def rings(geojson):
    feats = geojson["features"] if geojson.get("type") == "FeatureCollection" else [geojson]
    for f in feats:
        g = f.get("geometry", f)
        polys = [g["coordinates"]] if g["type"] == "Polygon" else g["coordinates"]
        for poly in polys:
            yield poly  # [outer, hole...]


def in_ring(x, y, ring):
    inside = False
    for (x1, y1), (x2, y2) in zip(ring, ring[1:] + ring[:1]):
        if (y1 > y) != (y2 > y) and x < (x2 - x1) * (y - y1) / (y2 - y1) + x1:
            inside = not inside
    return inside


def in_poly(x, y, poly):
    return in_ring(x, y, poly[0]) and not any(in_ring(x, y, h) for h in poly[1:])


def seg_cross(a, b, c, d):
    def o(p, q, r):
        return (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    return o(a, b, c) * o(a, b, d) < 0 and o(c, d, a) * o(c, d, b) < 0


def rect_hits_poly(w, s, e, n, poly):
    corners = [(w, s), (e, s), (e, n), (w, n)]
    if any(in_poly(x, y, poly) for x, y in corners):
        return True
    for ring in poly:
        if any(w < x < e and s < y < n for x, y in ring):
            return True
    edges = list(zip(corners, corners[1:] + corners[:1]))
    for ring in poly:
        for a, b in zip(ring, ring[1:] + ring[:1]):
            if any(seg_cross(a, b, c, d) for c, d in edges):
                return True
    return False


def cells_for_geojson(path):
    polys = [[[tuple(p[:2]) for p in r] for r in poly] for poly in rings(json.load(open(os.path.expanduser(path))))]
    out = set()
    for poly in polys:
        xs = [p[0] for p in poly[0]]
        ys = [p[1] for p in poly[0]]
        for row in range(math.floor(min(ys) * 8), math.floor(max(ys) * 8) + 1):
            for col in range(math.floor(min(xs) * 8), math.floor(max(xs) * 8) + 1):
                w, s = col / 8, row / 8
                if rect_hits_poly(w, s, w + 0.125, s + 0.125, poly):
                    out.add(f"{row}_{col}")
    return out


def statements(text):
    """Yield (name or None, sql) in file order."""
    name, buf = None, []
    for line in text.splitlines():
        s = line.strip()
        m = re.match(r"--\s*name:\s*(\w+)", s)
        if m:
            name = m.group(1)
            continue
        if not s or s.startswith("--"):
            continue  # comments may contain ';'
        buf.append(line)
        if s.endswith(";"):
            yield name, "\n".join(buf).rstrip().rstrip(";")
            name, buf = None, []


def md_table(cur, rows):
    cols = [d[0] for d in cur.description]
    out = ["| " + " | ".join(cols) + " |", "|" + "---|" * len(cols)]
    out += ["| " + " | ".join("" if v is None else str(v) for v in r) + " |" for r in rows]
    return "\n".join(out)


def run_region(catalog, name, spec, pdf_sections=None):
    # In-memory main db; the catalog is attached read-only as `cat`.
    db = sqlite3.connect("file::memory:", uri=True)
    db.execute("ATTACH DATABASE ? AS cat", (f"file:{os.path.expanduser(catalog)}?mode=ro",))
    db.create_function("floor", 1, lambda v: None if v is None else math.floor(v), deterministic=True)
    db.execute("CREATE TEMP TABLE region_cells(cell TEXT PRIMARY KEY)")
    text = open(SQL).read()
    out = [f"## {name}\n"]
    if spec.lower() == "conus":
        for n, sql in statements(text):
            if n is None:
                db.execute(sql)
        states = ",".join("?" * len(CONUS_EXCLUDE))
        db.execute(f"INSERT OR IGNORE INTO region_cells SELECT DISTINCT cell FROM q WHERE state NOT IN ({states})", sorted(CONUS_EXCLUDE))
        region_desc = "every 7.5' cell with a quad from the 48 contiguous states + DC"
        out.append(f"Region: {region_desc}.\n")
    else:
        cells = cells_for_geojson(spec)
        db.executemany("INSERT INTO region_cells VALUES (?)", [(c,) for c in cells])
        for n, sql in statements(text):
            if n is None:
                db.execute(sql)
        region_desc = f"7.5' cells intersecting {os.path.basename(spec)}"
        out.append(f"Region: 7.5' cells intersecting `{os.path.basename(spec)}`.\n")
    tables = []
    for n, sql in statements(text):
        if n is None:
            continue
        cur = db.execute(sql)
        rows = cur.fetchall()
        cols = [d[0] for d in cur.description]
        out.append(f"**{n}**\n\n{md_table(cur, rows)}\n")
        tables.append((n, cols, rows))
    if pdf_sections is not None:
        pdf_sections.append((name, region_desc, tables))
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--catalog", default="~/histopo-work/catalog/htmc.sqlite")
    ap.add_argument("--region", action="append", required=True, help="name=geojson|conus")
    ap.add_argument("--out")
    ap.add_argument("--pdf", help="PDF report path (default: <out>.pdf or <catalog_dir>/reports/years_report.pdf)")
    a = ap.parse_args()
    parts = ["# 7.5' quad year availability\n"]
    sections = []
    for r in a.region:
        name, spec = r.split("=", 1)
        parts.append(run_region(a.catalog, name, spec, sections))
        print(f"done: {name}", file=sys.stderr)
    text = "\n".join(parts)
    if a.out:
        out_p = pathlib.Path(os.path.expanduser(a.out))
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(text)
    if a.pdf:
        pdf_p = pathlib.Path(os.path.expanduser(a.pdf))
    elif a.out:
        pdf_p = pathlib.Path(os.path.expanduser(a.out)).with_suffix(".pdf")
    else:
        pdf_p = pathlib.Path(os.path.expanduser(a.catalog)).parent / "reports" / "years_report.pdf"
    rep = PdfReport("years.py edition coverage report", f"Catalog: {os.path.expanduser(a.catalog)}", tool="years.py")
    for rname, desc, tables in sections:
        rep.heading(f"Region: {rname}")
        rep.line(desc, size=8.5, color=(0.35, 0.35, 0.38))
        for tname, cols, rows in tables:
            rep.line(tname, size=9.5, bold=True)
            rep.table(cols, [1.0] * len(cols), rows[:40], size=7.0)
    rep.save(pdf_p)
    print(f"report: {pdf_p}", file=sys.stderr)
    print(text)


if __name__ == "__main__":
    main()

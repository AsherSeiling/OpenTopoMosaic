#!/usr/bin/env python3
"""Measure each sheet's horizontal alignment against modern references (backlog 12, 13.2).

Per sheet of a built AOI (measurement only; the mosaic is not changed):
  * DEM:  contours derived from USGS 3DEP (exportImage at ~10 m, 20 ft interval) vs the scan's brown
          contour lines.
  * NHD:  USGS NHD large-scale flowlines vs the scan's blue line work.
Masks are blurred and cross-correlated (FFT) within +-SEARCH px; the peak gives the shift of
the scan relative to the reference (east/north metres on the ground) and the normalised
correlation r at that shift (r < 0.15 or no interior peak = unreliable). Output: <aoi>/reports/alignment.json (+ .csv), joinable to
the frames shapefile by scan_id.

  scripts/align_check.py --config configs/putnam.toml [--raster path/to/mosaic.tif|vrt]
"""
import argparse, concurrent.futures, json, math, os, re, shutil, subprocess, sys, tempfile, time, urllib.parse, urllib.request
import numpy as np

try:
    import cv2  # type: ignore
except ImportError:
    cv2 = None

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pdf_report import PdfReport  # noqa: E402

UA = {"User-Agent": "histopo/0.1"}
DEM_URL = "https://elevation.nationalmap.gov/arcgis/rest/services/3DEPElevation/ImageServer/exportImage"
NHD_URL = "https://hydro.nationalmap.gov/arcgis/rest/services/nhd/MapServer/6/query"
RES = 4.777314267823516  # z15 (EPSG:3857 units)
SEARCH = 12              # px (~45 m ground at 36 N)
CI = 20 * 0.3048         # contour interval (m)
BIN = os.environ.get("HISTOPO_GDAL_BIN", "/opt/homebrew/bin")

ap = argparse.ArgumentParser()
ap.add_argument("--config", required=True)
ap.add_argument("--raster", help="mosaic to measure (default: the AOI's latest/24k COG)")
ap.add_argument("--limit", type=int, default=0)
ap.add_argument("--write-overrides", action="store_true", help="write reliable alignment shifts as [[shift]] entries in overrides.toml")
ap.add_argument("--min-r", type=float, default=0.25, help="minimum correlation r when writing overrides (default 0.25)")
ap.add_argument("--max-shift-m", type=float, default=60.0, help="clamp/reject outlier shifts above this distance in metres")
ap.add_argument("--jobs", type=int, default=4, help="concurrent sheets to fetch/correlate (default 4)")
a = ap.parse_args()

toml = open(a.config).read()
work = os.path.expanduser(re.search(r'(?m)^work_dir = "(.*)"', toml).group(1))
aoi = re.search(r'(?m)^name = "(.*)"', toml).group(1)
adir = os.path.join(work, aoi)
plan = json.load(open(os.path.join(adir, "plan.json")))
raster = a.raster or os.path.join(adir, f"histopo_latest_24k_{aoi}.tif")
tmp = tempfile.mkdtemp(prefix="align_", dir=os.path.join(adir, "reports"))


def merc(lon, lat):
    return lon * 20037508.342789244 / 180, math.log(math.tan((90 + lat) * math.pi / 360)) * 6378137


def http(url, params, out=None, tries=4):
    req = urllib.request.Request(url + "?" + urllib.parse.urlencode(params), headers=UA)
    for t in range(tries):
        try:
            with urllib.request.urlopen(req, timeout=180) as r:
                data = r.read()
            break
        except Exception:
            if t == tries - 1:
                raise
            time.sleep(10 * (t + 1))
    if out:
        open(out, "wb").write(data)
    return data


def read_envi(path, bands, w, h):
    return np.fromfile(path, np.uint8 if bands > 1 or path.endswith(".u8") else np.float32).reshape(bands, h, w)


def blur(m, s=2):
    if cv2 is not None:
        ksize = int(6 * s + 1) | 1
        return cv2.GaussianBlur(m.astype(np.float32), (ksize, ksize), sigmaX=s, sigmaY=s, borderType=cv2.BORDER_CONSTANT)
    k = np.exp(-0.5 * (np.arange(-3 * s, 3 * s + 1) / s) ** 2)
    k /= k.sum()
    m = np.apply_along_axis(lambda v: np.convolve(v, k, "same"), 0, m)
    return np.apply_along_axis(lambda v: np.convolve(v, k, "same"), 1, m)


def xcorr(scan, ref):
    """Shift (dx, dy) px of `scan` relative to `ref` and the peak correlation r."""
    a, b = blur(scan), blur(ref)
    if a.std() == 0 or b.std() == 0:
        return None
    if cv2 is not None and a.shape[0] > 2 * SEARCH + 4 and a.shape[1] > 2 * SEARCH + 4:
        templ = b[SEARCH:-SEARCH, SEARCH:-SEARCH]
        if templ.std() == 0:
            return None
        win = cv2.matchTemplate(a, templ, cv2.TM_CCOEFF_NORMED).astype(np.float64)
        _, _, _, (ix, iy) = cv2.minMaxLoc(win)
    else:
        a = a.astype(float) - float(a.mean())
        b = b.astype(float) - float(b.mean())
        c = np.fft.irfft2(np.fft.rfft2(a) * np.conj(np.fft.rfft2(b)), s=a.shape)
        c = np.fft.fftshift(c)
        cy, cx = a.shape[0] // 2, a.shape[1] // 2
        win = c[cy - SEARCH:cy + SEARCH + 1, cx - SEARCH:cx + SEARCH + 1] / (a.std() * b.std() * a.size)
        iy, ix = np.unravel_index(np.argmax(win), win.shape)
    if iy in (0, 2 * SEARCH) or ix in (0, 2 * SEARCH):
        return None  # peak on the search border: no clear match
    # sub-pixel parabola
    def sub(m1, m0, p1):
        d = m1 - 2 * m0 + p1
        return 0.0 if d == 0 else 0.5 * (m1 - p1) / d
    dy = iy - SEARCH + sub(win[iy - 1, ix], win[iy, ix], win[iy + 1, ix])
    dx = ix - SEARCH + sub(win[iy, ix - 1], win[iy, ix], win[iy, ix + 1])
    return dx, dy, float(win[iy, ix])


def _process_sheet(idx, sid):
    s = plan["sheets"][str(sid)]
    b = s["bounds"]
    m = 0.004  # stay inside the neatline
    x0, y0 = merc(b["west"] + m, b["south"] + m)
    x1, y1 = merc(b["east"] - m, b["north"] - m)
    w, h = int((x1 - x0) / RES), int((y1 - y0) / RES)
    lat = (b["south"] + b["north"]) / 2
    ground = RES * math.cos(math.radians(lat))
    rec = {"scan_id": sid, "name": s["map_name"], "year": s["date_on_map"]}
    stmp = tempfile.mkdtemp(prefix=f"s{sid}_", dir=tmp)
    try:
        scan = os.path.join(stmp, f"{sid}.bin")
        subprocess.run([f"{BIN}/gdal_translate", "-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-b", "1", "-b", "2", "-b", "3",
                        "-projwin", str(x0), str(y1), str(x1), str(y0), "-outsize", str(w), str(h), "-r", "average", raster, scan], check=True)
        px = np.fromfile(scan, np.uint8).reshape(3, h, w).astype(int)
        r, g, bl = px
        lum = 0.299 * r + 0.587 * g + 0.114 * bl
        blue = (bl - r > 35) & (lum < 225)
        brown = (r - bl > 60) & (r > g + 10) & (g > 0.45 * r) & (lum < 215)
        rec["blue_px"], rec["brown_px"] = int(blue.sum()), int(brown.sum())
        # DEM contours
        dem = os.path.join(stmp, f"{sid}_dem.tif")
        http(DEM_URL, {"bbox": f"{x0},{y0},{x1},{y1}", "bboxSR": 3857, "imageSR": 3857, "size": f"{w // 2},{h // 2}", "format": "tiff",
                       "pixelType": "F32", "interpolation": "RSP_BilinearInterpolation", "f": "image"}, dem)
        demb = dem + ".bin"
        subprocess.run([f"{BIN}/gdal_translate", "-q", "-of", "ENVI", "-ot", "Float32", "-r", "bilinear", "-outsize", str(w), str(h), dem, demb], check=True)
        z = np.fromfile(demb, np.float32).reshape(h, w)
        k = np.floor(z / CI)
        cont = np.zeros_like(z, bool)
        cont[:, :-1] |= k[:, :-1] != k[:, 1:]
        cont[:-1, :] |= k[:-1, :] != k[1:, :]
        res = xcorr(brown, cont) if brown.sum() > 500 else None
        if res:
            rec.update(dem_dx_m=round(res[0] * ground, 1), dem_dy_m=round(-res[1] * ground, 1), dem_r=round(float(res[2]), 3))
        # NHD flowlines
        gj = os.path.join(stmp, f"{sid}_nhd.geojson")
        http(NHD_URL, {"geometry": f"{x0},{y0},{x1},{y1}", "geometryType": "esriGeometryEnvelope", "inSR": 3857, "outSR": 3857,
                       "spatialRel": "esriSpatialRelIntersects", "where": "1=1", "outFields": "ftype", "returnGeometry": "true",
                       "f": "geojson"}, gj)
        nb = os.path.join(stmp, f"{sid}_nhd.u8")
        subprocess.run([f"{BIN}/gdal_rasterize", "-q", "-of", "ENVI", "-burn", "1", "-ot", "Byte", "-te", str(x0), str(y0), str(x1), str(y1),
                        "-ts", str(w), str(h), "-a_srs", "EPSG:3857", gj, nb], check=True)
        nhd = np.fromfile(nb, np.uint8).reshape(h, w) > 0
        rec["nhd_px"] = int(nhd.sum())
        res = xcorr(blue, nhd) if blue.sum() > 300 and nhd.sum() > 300 else None
        if res:
            rec.update(nhd_dx_m=round(res[0] * ground, 1), nhd_dy_m=round(-res[1] * ground, 1), nhd_r=round(float(res[2]), 3))
    except Exception as e:  # keep going; record why
        rec["error"] = str(e)[:200]
    finally:
        shutil.rmtree(stmp, ignore_errors=True)
    return idx, rec


rows_by_idx = {}
layer = plan["layers"][0]
ids = layer["sheets"][: a.limit or None]
jobs = max(1, int(a.jobs))
if jobs == 1 or len(ids) <= 1:
    for idx, sid in enumerate(ids):
        _, rec = _process_sheet(idx, sid)
        rows_by_idx[idx] = rec
        print(json.dumps(rec), flush=True)
else:
    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as ex:
        futs = [ex.submit(_process_sheet, idx, sid) for idx, sid in enumerate(ids)]
        for fut in concurrent.futures.as_completed(futs):
            idx, rec = fut.result()
            rows_by_idx[idx] = rec
            print(json.dumps(rec), flush=True)
rows = [rows_by_idx[i] for i in sorted(rows_by_idx)]
shutil.rmtree(tmp, ignore_errors=True)

out = os.path.join(adir, "reports", "alignment.json")
json.dump(rows, open(out, "w"), indent=1)
keys = ["scan_id", "name", "year", "dem_dx_m", "dem_dy_m", "dem_r", "nhd_dx_m", "nhd_dy_m", "nhd_r", "blue_px", "brown_px", "nhd_px", "error"]
with open(out.replace(".json", ".csv"), "w") as f:
    f.write(",".join(keys) + "\n")
    for r in rows:
        f.write(",".join(str(r.get(k, "")) for k in keys) + "\n")
good = [r for r in rows if r.get("dem_r", 0) >= 0.15 or r.get("nhd_r", 0) >= 0.15]
rep = PdfReport(
    f"align_check.py report: {aoi}",
    f"Raster: {raster} | 3DEP contour & NHD flowline cross-correlation",
    tool="align_check.py",
)
rep.facts([
    ("AOI", aoi),
    ("sheets measured", len(rows)),
    ("reliable matches", len(good)),
    ("raster", os.path.basename(raster)),
])
rep.heading("Per-sheet alignment offsets (metres)")
rep.table(
    ["scan_id", "map_name", "year", "dem_dx", "dem_dy", "dem_r", "nhd_dx", "nhd_dy", "nhd_r"],
    [1.1, 2.0, 0.7, 0.9, 0.9, 0.8, 0.9, 0.9, 0.8],
    [[r.get("scan_id"), r.get("name"), r.get("year") or "-", r.get("dem_dx_m", "-"), r.get("dem_dy_m", "-"),
      r.get("dem_r", "-"), r.get("nhd_dx_m", "-"), r.get("nhd_dy_m", "-"), r.get("nhd_r", "-")] for r in rows[:80]],
)
pdf_out = rep.save(os.path.join(adir, "reports", "pdf", "align_check_report.pdf"))
print(f"{len(rows)} sheets, {len(good)} with a reliable match -> {out} (+ {pdf_out})")

if a.write_overrides:
    ov_path = os.path.join(adir, "overrides.toml")
    existing = open(ov_path).read() if os.path.isfile(ov_path) else ""
    applied = 0
    additions = []
    # Strip existing auto-alignment entries before rewriting fresh ones
    cleaned_lines = []
    skip_block = False
    for line in existing.splitlines():
        if line.strip() == "# BEGIN align_check auto-shifts":
            skip_block = True
            continue
        if line.strip() == "# END align_check auto-shifts":
            skip_block = False
            continue
        if not skip_block:
            cleaned_lines.append(line)
    for r in rows:
        sid = str(r["scan_id"])
        s = plan["sheets"].get(sid, {})
        cand = []
        if r.get("nhd_r", 0) >= a.min_r:
            cand.append((r["nhd_r"], r["nhd_dx_m"], r["nhd_dy_m"], "nhd"))
        if r.get("dem_r", 0) >= a.min_r:
            cand.append((r["dem_r"], r["dem_dx_m"], r["dem_dy_m"], "dem"))
        if not cand:
            continue
        best_r, dx_m, dy_m, tag = max(cand, key=lambda x: x[0])
        if math.hypot(dx_m, dy_m) > a.max_shift_m or math.hypot(dx_m, dy_m) < 1.0:
            continue
        if re.search(rf"\[\[shift\]\][^\[]*scan_id\s*=\s*{sid}\b", "\n".join(cleaned_lines)):
            continue
        b = s.get("bounds", {})
        lat_rad = math.radians((b.get("south", 36.0) + b.get("north", 36.0)) / 2.0)
        # Convert EPSG:3857 ground metres into geographic degrees (NAD27/NAD83) so raw georef moves cleanly
        m_per_deg_lat = 111132.92 - 559.82 * math.cos(2 * lat_rad)
        m_per_deg_lon = 111412.84 * math.cos(lat_rad)
        dx_deg = dx_m / m_per_deg_lon
        dy_deg = dy_m / m_per_deg_lat
        additions.append(
            f"[[shift]] # align_check ({tag}, r={best_r:.3f}, dx={dx_m:+.1f}m, dy={dy_m:+.1f}m)\n"
            f"scan_id = {sid}\ndx = {dx_deg:.8f}\ndy = {dy_deg:.8f}\n"
        )
        applied += 1
    body = "\n".join(cleaned_lines).rstrip()
    if additions:
        body += "\n\n# BEGIN align_check auto-shifts\n" + "\n".join(additions) + "# END align_check auto-shifts\n"
    elif body:
        body += "\n"
    open(ov_path, "w").write(body)
    print(f"Wrote {applied} reliable [[shift]] alignment overrides -> {ov_path}")

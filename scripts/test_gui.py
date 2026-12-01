#!/usr/bin/env python3
"""Tests for scripts/gui.py (selection rules, TOML/GeoJSON/overrides export, live HTTP server)."""
from __future__ import annotations

import json
import pathlib
import sqlite3
import sys
import tempfile
import threading
import unittest
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import gui  # noqa: E402

SCHEMA = """
CREATE TABLE sheets(
  scan_id INTEGER PRIMARY KEY, map_name TEXT, state TEXT, scale INTEGER,
  west REAL, south REAL, east REAL, north REAL,
  date_on_map INTEGER NULL, imprint_year INTEGER NULL,
  datum TEXT, projection TEXT, print_release TEXT, publishers TEXT, grid_size TEXT,
  geotiff_url TEXT, source TEXT, variations TEXT NOT NULL DEFAULT '');
CREATE VIRTUAL TABLE sheets_rtree USING rtree(id, minx, maxx, miny, maxy);
"""


def make_catalog(db_path: pathlib.Path) -> None:
    conn = sqlite3.connect(db_path)
    conn.executescript(SCHEMA)
    rows = [
        (101, "Cookeville", "Tennessee", 24000, -85.625, 36.125, -85.5, 36.25, 1953, 1953, "NAD27", "Polyconic", "Standard", "USGS", "7.5 X 7.5 Minute", "https://example/101.tif", "csv", "Woodland"),
        (102, "Cookeville", "Tennessee", 24000, -85.625, 36.125, -85.5, 36.25, 1966, 1978, "NAD27", "Polyconic", "Standard", "USGS", "7.5 X 7.5 Minute", "https://example/102.tif", "csv", "Woodland"),
        (103, "Cookeville", "Tennessee", 24000, -85.625, 36.125, -85.5, 36.25, 1979, 1979, "NAD27", "Polyconic", "Standard", "USGS", "7.5 X 7.5 Minute", "https://example/103.tif", "csv", "OrthophotoQuad"),
        (104, "Cookeville", "Tennessee", 24000, -85.625, 36.125, -85.5, 36.25, 1954, 1983, "NAD27", "Polyconic", "Standard", "USGS", "7.5 X 7.5 Minute", "https://example/104.tif", "csv", "Woodland"),
        (201, "Algood", "Tennessee", 24000, -85.5, 36.125, -85.375, 36.25, 1955, 1955, "NAD27", "Polyconic", "Standard", "USGS", "7.5 X 7.5 Minute", "https://example/201.tif", "csv", ""),
        (202, "Algood", "Tennessee", 24000, -85.5, 36.125, -85.375, 36.25, 1988, 1988, "NAD83", "TM", "Advance", "USGS", "7.5 X 7.5 Minute", "https://example/202.tif", "csv", "Woodland"),
    ]
    for r in rows:
        conn.execute("INSERT INTO sheets VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", r)
        conn.execute("INSERT INTO sheets_rtree VALUES(?,?,?,?,?)", (r[0], r[4] - 1e-5, r[6] + 1e-5, r[5] - 1e-5, r[7] + 1e-5))
    conn.commit()
    conn.close()


class GuiTests(unittest.TestCase):
    def setUp(self) -> None:
        self.td = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.td.name)
        self.work = self.root / "work"
        self.repo = self.root / "repo"
        (self.work / "catalog").mkdir(parents=True)
        (self.repo / "scripts").mkdir(parents=True)
        (self.repo / "configs").mkdir(parents=True)
        src_html = pathlib.Path(__file__).resolve().parent / "gui.html"
        (self.repo / "scripts" / "gui.html").write_text(src_html.read_text())
        self.db = self.work / "catalog" / "htmc.sqlite"
        make_catalog(self.db)

    def tearDown(self) -> None:
        self.td.cleanup()

    def test_rules_and_overrides(self) -> None:
        bbox = [-85.7, 36.1, -85.35, 36.3]
        # Latest excludes OrthophotoQuad 103, picks 102 (1966) and 202 (1988)
        r = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "latest"})
        self.assertEqual(r["stats"]["covered_cells"], 2)
        years = sorted(c["winner"]["scan_id"] for c in r["cells"])
        self.assertEqual(years, [102, 202])

        # Series 1950-1959 picks 104 (1954) and 201 (1955)
        r_ser = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "series", "year_from": 1950, "year_to": 1959})
        self.assertEqual(sorted(c["winner"]["scan_id"] for c in r_ser["cells"]), [104, 201])

        # Custom order [1955, 1953] matches only those two years
        r_cust = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "custom_order", "custom_years": [1955, 1953]})
        self.assertEqual(sorted(c["winner"]["scan_id"] for c in r_cust["cells"]), [101, 201])

        # Pin & blacklist
        ck = next(c["cell_key"] for c in r["cells"] if c["winner"]["scan_id"] == 102)
        r_pin = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "latest", "pinned": {ck: 101}, "blacklisted": [202]})
        self.assertEqual(sorted(c["winner"]["scan_id"] for c in r_pin["cells"]), [101, 201])

        # Exact edition filter: 1954 map revised/imprinted in 1983 -> 104
        r_ed = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "edition", "edition_year": 1954, "edition_imprint": 1983})
        self.assertEqual([c["winner"]["scan_id"] for c in r_ed["cells"] if c["winner"]], [104])

        # Nearest distribution around 1978:
        # Cookeville: 102 has imprint 1978 (dist 0 via rev) vs 104 imprint 1983 (5) vs 101 (25) -> 102 wins
        # Algood: 201 (1955, -23) vs 202 (1988, +10); balanced picks 202, strict older (-1.0) picks 201
        r_nr = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "nearest", "target_year": 1978, "year_bias": 0.0})
        self.assertEqual(sorted(c["winner"]["scan_id"] for c in r_nr["cells"]), [102, 202])
        r_nr_old = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "nearest", "target_year": 1978, "year_bias": -1.0})
        self.assertEqual(sorted(c["winner"]["scan_id"] for c in r_nr_old["cells"]), [102, 201])
        toml_nr = gui.build_toml({"aoi_name": "nr_test", "rule": "nearest", "target_year": 1978, "year_bias": -0.5})
        self.assertIn('rule = "nearest"', toml_nr)
        self.assertIn("year = 1978", toml_nr)
        self.assertIn("bias = -0.5", toml_nr)

        # Every edition dataset grouping
        self.assertIn("y1954_imp1983", [l["epoch"] for l in r["edition_layers"]])
        toml_multi = gui.build_toml({
            "aoi_name": "ds_test",
            "rule": "all_editions",
            "edition_layers_to_build": [{"epoch": "y1954_imp1983", "year": 1954, "imprint": 1983}],
        })
        self.assertIn('name = "y1954_imp1983"', toml_multi)
        self.assertIn('rule = "edition"', toml_multi)
        self.assertIn("year = 1954", toml_multi)
        self.assertIn("imprint = 1983", toml_multi)

        # Block aggregation mode when cell count exceeds render_limit
        r_blk = gui.select_editions(self.db, {"bbox": bbox, "band": "24k", "rule": "latest", "render_limit": 1, "is_country": True})
        self.assertEqual(r_blk["render_mode"], "blocks")
        self.assertEqual(r_blk["stats"]["covered_cells"], 2)
        self.assertTrue(len(r_blk["blocks"]) >= 1)

    def test_http_endpoints_and_save(self) -> None:
        srv = gui.create_server(0, self.work, self.repo)
        port = srv.server_address[1]
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/") as resp:
                self.assertEqual(resp.status, 200)
                self.assertIn(b"OpenTopoMosaic Planner", resp.read())

            with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/info") as resp:
                info = json.loads(resp.read().decode())
                self.assertTrue(info["catalog"]["exists"])
                self.assertEqual(info["states"], ["Tennessee"])
                self.assertEqual(pathlib.Path(info["work_dir"]).resolve(), self.work.resolve())

            payload = {
                "aoi_name": "my_test_area",
                "geoid": "47141",
                "bbox": [-85.7, 36.1, -85.35, 36.3],
                "band": "24k",
                "rule": "series",
                "year_from": 1950,
                "year_to": 1959,
                "blacklisted": [103],
            }
            q_req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/query",
                data=json.dumps(payload).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(q_req) as resp:
                q_res = json.loads(resp.read().decode())
                et = q_res["stats"]["est_time"]
                self.assertGreater(et["total_seconds"], 0)
                self.assertIn("label", et)
                self.assertEqual(et["cached_scans"], 0)

            alt_work = self.work.parent / "alt_work"
            sw_req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/set_work",
                data=json.dumps({"work_dir": str(alt_work)}).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(sw_req) as resp:
                sw_res = json.loads(resp.read().decode())
                self.assertTrue(sw_res["ok"])
                self.assertTrue((alt_work / "catalog" / "htmc.sqlite").exists())
            sw_back = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/set_work",
                data=json.dumps({"work_dir": str(self.work)}).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(sw_back) as resp:
                self.assertTrue(json.loads(resp.read().decode())["ok"])

            # /api/run rejects bad mode cleanly (400)
            bad_req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/run",
                data=json.dumps({**payload, "mode": "bogus"}).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with self.assertRaises(urllib.error.HTTPError) as ctx_err:
                urllib.request.urlopen(bad_req)
            self.assertEqual(ctx_err.exception.code, 400)

            req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/save",
                data=json.dumps(payload).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(req) as resp:
                saved = json.loads(resp.read().decode())
                self.assertTrue(saved["ok"])
                self.assertEqual(saved["dataset_scans"], 5)

            cfg_txt = (self.repo / "configs" / "my_test_area.toml").read_text()
            self.assertIn('name = "my_test_area"', cfg_txt)
            self.assertIn('rule = "series"', cfg_txt)
            self.assertTrue((self.work / "my_test_area" / "aoi.geojson").is_file())
            self.assertTrue((self.work / "my_test_area" / "editions_dataset.csv").is_file())
            self.assertTrue((self.work / "my_test_area" / "editions_dataset.json").is_file())
            pdf_saved = self.work / "my_test_area" / "reports" / "pdf" / "editions_dataset_report.pdf"
            self.assertTrue(pdf_saved.is_file())
            self.assertTrue(pdf_saved.read_bytes().startswith(b"%PDF-1.4"))
            self.assertIn("blacklist = [103]", (self.work / "my_test_area" / "overrides.toml").read_text())

            # /api/dataset CSV + PDF download
            ds_req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/dataset",
                data=json.dumps({**payload, "format": "csv"}).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(ds_req) as resp:
                csv_txt = resp.read().decode()
                self.assertIn("y1954_imp1983", csv_txt)

            pdf_req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/dataset",
                data=json.dumps({**payload, "format": "pdf"}).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(pdf_req) as resp:
                pdf_bytes = resp.read()
                self.assertTrue(pdf_bytes.startswith(b"%PDF-1.4"))
                self.assertIn(b"%%EOF", pdf_bytes)

            # Quarantine triage, /api/outputs, multiscale TOML + Unregistered URL filtering + progress parser
            self.assertIn("free_gb", info["disk"])
            triage_req = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/triage",
                data=json.dumps({"aoi_name": "my_test_area", "scan_id": 104, "action": "qa_accept"}).encode(),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(triage_req) as resp:
                self.assertTrue(json.loads(resp.read().decode())["ok"])
            self.assertIn("qa_accept = [104]", (self.work / "my_test_area" / "overrides.toml").read_text())

            with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/outputs?aoi=my_test_area") as resp:
                outs = json.loads(resp.read().decode())
                self.assertTrue(outs["exists"])
                self.assertFalse(outs["has_web"])
                self.assertTrue(any(p["label"] == "editions_dataset_report.pdf" for p in outs["pdfs"]))

            # /web/<aoi>/... serving + HTTP Range support for FlatGeobuf/PMTiles
            (self.work / "my_test_area" / "web").mkdir(parents=True, exist_ok=True)
            (self.work / "my_test_area" / "web" / "index.html").write_text("<html>web</html>")
            (self.work / "my_test_area" / "sample.pmtiles").write_bytes(b"0123456789ABCDEF")
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/outputs?aoi=my_test_area") as resp:
                self.assertTrue(json.loads(resp.read().decode())["has_web"])
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/web/my_test_area/web/index.html") as resp:
                self.assertEqual(resp.read().decode(), "<html>web</html>")
            rng_req = urllib.request.Request(
                f"http://127.0.0.1:{port}/web/my_test_area/sample.pmtiles",
                headers={"Range": "bytes=4-7"},
            )
            with urllib.request.urlopen(rng_req) as resp:
                self.assertEqual(resp.status, 206)
                self.assertEqual(resp.read(), b"4567")

            ms_toml = gui.build_toml({**payload, "band": "multiscale", "remove_red_grid": True})
            self.assertIn('name = "250k"', ms_toml)
            self.assertIn('name = "24k"', ms_toml)
            self.assertIn("remove_red_grid = true", ms_toml)
            self.assertEqual(gui._parse_stage_progress("[3/12] running", 0, "Idle")[0], 25)
        finally:
            srv.shutdown()
            srv.server_close()


if __name__ == "__main__":
    unittest.main()

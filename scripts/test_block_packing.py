import os, random, sys, unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import block_packing as bp  # noqa: E402

C = bp.CELL


def fp(w, s, dw=C, dh=C):
    return bp.fp_round((w, s, w + dw, s + dh))


def grid(w0, s0, nw, ns):
    return [fp(w0 + i * C, s0 + j * C) for i in range(nw) for j in range(ns)]


def check(tc, cells, blocks, min_fill=0.15, max_cells=32, span=(2.0, 1.0)):
    cells = list(cells)
    seen = [c for b in blocks for c in b["cells"]]
    tc.assertEqual(sorted(seen), sorted(set(cells)))
    tc.assertEqual(len(seen), len(set(seen)))
    anchors = [b["anchor"] for b in blocks]
    tc.assertEqual(len(anchors), len(set(anchors)))
    for b in blocks:
        w0, s0, w1, s1 = bp.block_bbox(b["cells"])
        if len(b["members"]) > 1:
            tc.assertLessEqual(bp.block_weight(b["cells"]), max_cells + 1e-6)
            tc.assertLessEqual(w1 - w0, span[0] + 1e-9)
            tc.assertLessEqual(s1 - s0, span[1] + 1e-9)
            tc.assertGreaterEqual(bp.fill_ratio(b["cells"]), min_fill - 1e-9)
        tc.assertEqual(len({bp.lon_side(c[0]) for c in b["cells"]}), 1)


class Packing(unittest.TestCase):
    def test_dense_unchanged(self):
        cells = grid(-86.0, 35.0, 16, 8)  # 2x1 deg fully dense = 4 full lattice blocks
        blocks = bp.pack_blocks(cells)
        self.assertEqual(len(blocks), 4)
        self.assertEqual(sorted(b["anchor"] for b in blocks), sorted(bp.lattice(cells)))
        check(self, cells, blocks)

    def test_island_chain_merges_neighbours(self):
        # 8 islands of 2 cells each, one per lattice block, in a row
        cells = []
        for k in range(8):
            cells += grid(-160.0 + k * 1.0 + 0.25, 20.0 + 0.125, 2, 1)
        blocks = bp.pack_blocks(cells)
        self.assertLess(len(blocks), 8)
        check(self, cells, blocks)

    def test_coast_sliver_joins_edge_neighbour(self):
        full = grid(-80.0, 35.0, 8, 4)
        sliver = grid(-81.0, 35.25, 1, 2)  # 2 cells in the block to the west, touching the full block? no: gap
        blocks = bp.pack_blocks(full + sliver)
        check(self, full + sliver, blocks)
        # 32-cell full block cannot absorb anything (max_cells), sliver stays alone
        self.assertEqual(len(blocks), 2)
        # with room it does merge with the edge neighbour
        part = grid(-80.0, 35.0, 8, 2)
        sl = grid(-80.125, 35.0, 1, 2)
        b2 = bp.pack_blocks(part + sl)
        check(self, part + sl, b2)
        self.assertEqual(len(b2), 1)
        self.assertEqual(b2[0]["anchor"], (-80.0, 35.0))

    def test_alaska_wide_quads(self):
        # 60-65N quads are 0.25 wide: weight ~1.0-1.3 each (ground area), not 2.0
        q = fp(-150.0, 62.0, 0.25)
        self.assertLess(bp.cell_weight(q), 1.5)
        self.assertLess(bp.cell_weight(fp(-150.0, 58.0, 0.1875)), 1.3)
        self.assertGreater(bp.cell_weight(q), 0.9)
        self.assertAlmostEqual(bp.cell_weight(fp(-86.0, 35.0)), 1.0)
        row = [fp(-150.0 + i * 0.25, 62.0 + j * 0.125, 0.25) for i in range(4) for j in range(2)]
        blocks = bp.pack_blocks(row)
        self.assertEqual(len(blocks), 1)
        self.assertEqual(blocks[0]["cells"], sorted(row))
        self.assertEqual(bp.block_bbox(row), (-150.0, 62.0, -149.0, 62.25))
        check(self, row, blocks)

    def test_irregular_sheets_dedupe(self):
        base = [(-155.5, 19.0, -155.375, 19.125)] * 3
        variant = [(-155.5, 19.0, -155.375, 19.14)]       # same cell, other edition bounds
        other = [(-155.375, 19.0, -155.25, 19.125)]       # genuine neighbour: kept
        pr = [(-66.4, 18.1, -66.083, 18.2)]               # 0.317 x 0.1 irregular
        out = bp.dedupe_footprints(base + variant + other + pr)
        self.assertEqual(len(out), 3)
        self.assertIn((-155.5, 19.0, -155.375, 19.125), out)
        self.assertAlmostEqual(bp.cell_weight(pr[0]), 0.317 * 0.1 / C ** 2, places=2)
        blocks = bp.pack_blocks(out)
        check(self, out, blocks)

    def test_isolated_island_stays(self):
        cells = grid(-80.0, 35.0, 8, 4) + grid(-70.0, 40.0, 2, 2)
        blocks = bp.pack_blocks(cells)
        self.assertEqual(len(blocks), 2)

    def test_l_shape(self):
        cells = grid(-90.0, 30.0, 8, 4) + grid(-89.0, 30.5, 8, 1)[:3] + grid(-90.0, 30.5, 1, 1)
        cells = sorted(set(cells + grid(-90.0, 31.0, 4, 3)))
        blocks = bp.pack_blocks(cells)
        check(self, cells, blocks)

    def test_antimeridian_never_mixed(self):
        east = grid(179.0, 52.0, 8, 1)[:3] + grid(178.0, 52.0, 1, 1)
        west = grid(-180.0, 52.0, 2, 1) + grid(-179.5, 52.0, 2, 1)
        cells = east + west
        blocks = bp.pack_blocks(cells)
        check(self, cells, blocks)
        self.assertGreaterEqual(len(blocks), 2)
        for b in blocks:
            ws = [c[0] for c in b["cells"]]
            self.assertFalse(min(ws) < 0 <= max(ws))

    def test_deterministic_and_limits_random(self):
        rng = random.Random(7)
        for _ in range(20):
            cells = list({fp(-100 + rng.randrange(0, 40) * C, 30 + rng.randrange(0, 30) * C) for _ in range(rng.randrange(20, 300))})
            a = bp.pack_blocks(cells)
            b = bp.pack_blocks(list(reversed(sorted(cells))))
            self.assertEqual(a, b)
            check(self, cells, a)

    def test_custom_limits_respected(self):
        cells = list({fp(-100 + i * C, 30 + j * C) for i in range(0, 40, 3) for j in range(0, 30, 3)})
        blocks = bp.pack_blocks(cells, min_cells=20, max_cells=10, max_span=(1.0, 0.5), min_fill=0.3)
        check(self, cells, blocks, min_fill=0.3, max_cells=10, span=(1.0, 0.5))

    def test_pin_zoom_and_pick(self):
        self.assertEqual(bp.pick_zooms([{"24k": {"zoom": 14, "samples": 3}}, {"24k": {"zoom": 16, "samples": 27}},
                                        {"24k": {"zoom": 16, "samples": 2}}]), {"24k": 16})
        t = '[[bands]]\nname = "24k"\nscales = [1]\n[[bands]]\nname = "100k"\nzoom = 9\n[[epochs]]\nname = "x"\n'
        out = bp.pin_zoom_in_config(t, {"24k": 16})
        self.assertIn('name = "24k"\nzoom = 16\nscales', out)
        self.assertNotIn("zoom = 9", out)
        self.assertIn('name = "x"', out)
        self.assertEqual(bp.pin_zoom_in_config(out, {"24k": 15}).count("zoom ="), 1)

    def test_harmonize_blocks_command(self):
        cfgs = ["/w/b.toml", "/w/a.toml"]
        cmd = bp.harmonize_blocks_command("histopo", "/w/c.toml", cfgs)
        self.assertEqual(cmd, ["histopo", "harmonize-blocks", "--config", "/w/c.toml", "--blocks", "/w/a.toml", "/w/b.toml"])
        # order-independent argv (deterministic regardless of build order), skipped for one block or when off
        self.assertEqual(cmd, bp.harmonize_blocks_command("histopo", "/w/c.toml", list(reversed(cfgs))))
        self.assertIsNone(bp.harmonize_blocks_command("histopo", "/w/c.toml", ["/w/a.toml"]))
        self.assertIsNone(bp.harmonize_blocks_command("histopo", "/w/c.toml", cfgs, enabled=False))

    def test_names(self):
        self.assertEqual(bp.block_name("hawaii", (-155.0, 19.0)), "hawaii_w15500_1900")


if __name__ == "__main__":
    unittest.main()

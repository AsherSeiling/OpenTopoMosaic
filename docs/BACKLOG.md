# Backlog

Requests logged 2026-11-28 (user, after colour-matching build). Status: open unless marked.

## Report (PDF)
1. Add a **processing-time summary breakdown**: per stage, plus sub-steps such as fetch, clip,
   QA, colour sampling/rendering, COG write and restore pass; wall vs CPU time; share of total.
2. **Clean up the report format** (layout, consistency, readability).
3. Add a **pie chart of edition years** (or decades, if there are too many years).
4. Also write a **machine-readable report that Claude can read** (Markdown + JSON) alongside the
   PDF. Keep **a new copy for every run** (history, like `reports/history/`).

## Outputs
5. **Zip a shapefile of all quad outlines** (neatline footprints).
6. **On every mosaic build, write a shapefile of each frame** (the sheet footprint actually used)
   with attributes: sheet/scan id, year (date_on_map), imprint year, datum (catalog and file),
   map name, state, scale, grid size, print release, edition/version fields, product URL,
   QA status, colour-matching anchors and adjustment, pixel size and zoom, clip date.
   Purpose: future CONUS-scale use, so that selecting a large area gives statistics for it.
   Zip it too.

## Seams (high priority)
7. There are clearly visible seams in the raster. The user attached three examples:
   - **(a)** A horizontal break: green woodland above, a white scan below with no woodland,
     plus a thin white or light gap line.
   - **(b)** A vertical dark grey line along a sheet edge, which is neatline or collar residue.
   - **(c)** A vertical line with green on the left and pale on the right, plus a short
     horizontal tick, which is a neatline tick or corner mark.
   - Next step: build a **seam shapefile** (the edges shared by adjacent frames). Use it to
     measure and document each seam: line residue, gap or overlap, colour step across the edge,
     and offset in metres. Record the results in the seam shapefile's attributes and in the
     report.
   - Then find and implement a fix. Candidates:
     - pull the cutline inward by 1–3 px, or erode the alpha;
     - remove neatline pixels by detecting dark lines along the edge;
     - overlap neighbours and feather;
     - correct the colour step locally near the edges.
8. **Most colour problems look like white balance**: the paper colour cast differs between
   scans. Revisit colour matching with white balance as the main correction (per-channel gain
   that sets paper to neutral or target). Keep the ink/tint anchors secondary, and check that
   tint matching doesn't over-correct.

## Process
9. **Detailed logs during Putnam trial runs** (until the AOI moves beyond Putnam County):
   - Log everything with timings: each GDAL command and its duration, bytes, decisions, per-sheet
     measurements.
   - After each run, read the log and optimise.
   - **Never optimise to the point of quality loss.**

## Selection: duplicate scans of one edition (found 2026-11-28)
10. Campbell Junction and Clarkrange (1950) each have **two scans of the same edition**:
    - Selected: 9476091 and 9476111. These printings have **no woodland green plate**, so
      they show as the "white maps".
    - Alternatives: 148800 and 148966, the same 1950 maps **with woodland green** (a yellowish
      "file copy" scan).
    - Fix: when there is a tie on date_on_map and imprint year, prefer the scan whose
      woodland/colour content matches its neighbours. Cheap options are a header or overview
      probe, or a colour sample after clip. Otherwise allow `force_edition` in overrides.
      Re-check the whole AOI for other duplicate pairs.

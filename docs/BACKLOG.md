# Backlog

Requests logged 2026-11-28 (user, after colour-matching build). Status: open unless marked.

## Report (PDF)
1. **[done 2026-11-28]** Add a **processing-time summary breakdown**: per stage, plus sub-steps such as fetch, clip,
   QA, colour sampling/rendering, COG write and restore pass; wall vs CPU time; share of total.
2. **[done 2026-11-28]** **Clean up the report format** (layout, consistency, readability).
3. **[done 2026-11-28]** Add a **pie chart of edition years** (or decades, if there are too many years).
4. **[done 2026-11-28]** Also write a **machine-readable report that Claude can read** (Markdown + JSON) alongside the
   PDF. Keep **a new copy for every run** (history, like `reports/history/`).

## Outputs
5. **[done 2026-11-28]** **Zip a shapefile of all quad outlines** (neatline footprints).
6. **[done 2026-11-28]** **On every mosaic build, write a shapefile of each frame** (the sheet footprint actually used)
   with attributes: sheet/scan id, year (date_on_map), imprint year, datum (catalog and file),
   map name, state, scale, grid size, print release, edition/version fields, product URL,
   QA status, colour-matching anchors and adjustment, pixel size and zoom, clip date.
   Purpose: future CONUS-scale use, so that selecting a large area gives statistics for it.
   Zip it too.

## Seams (high priority)
7. **[done 2026-11-28]** There are clearly visible seams in the raster. The user attached three examples:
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
8. **[done 2026-11-28]** **Most colour problems look like white balance**: the paper colour cast differs between
   scans. Revisit colour matching with white balance as the main correction (per-channel gain
   that sets paper to neutral or target). Keep the ink/tint anchors secondary, and check that
   tint matching doesn't over-correct.

## Process
9. **[done 2026-11-28]** **Detailed logs during Putnam trial runs** (until the AOI moves beyond Putnam County):
   - Log everything with timings: each GDAL command and its duration, bytes, decisions, per-sheet
     measurements.
   - After each run, read the log and optimise.
   - **Never optimise to the point of quality loss.**

## Selection: duplicate scans of one edition (found 2026-11-28)
10. **[done 2026-11-28]** Campbell Junction and Clarkrange (1950) each have **two scans of the same edition**:
    - Selected: 9476091 and 9476111. These printings have **no woodland green plate**, so
      they show as the "white maps".
    - Alternatives: 148800 and 148966, the same 1950 maps **with woodland green** (a yellowish
      "file copy" scan).
    - Fix: when there is a tie on date_on_map and imprint year, prefer the scan whose
      woodland/colour content matches its neighbours. Cheap options are a header or overview
      probe, or a colour sample after clip. Otherwise allow `force_edition` in overrides.
      Re-check the whole AOI for other duplicate pairs.
    - **Decision (user, 2026-11-28): always pick the scan with the woodland tint.** When two
      or more scans of one edition exist, choose the one that has the green woodland plate.

## Grid lines (logged 2026-11-28)
11. **[done 2026-11-28]** **Remove grid lines very efficiently**: the printed grids on the quads, such as the
    1000 m UTM / 10,000 ft state-plane ticks, full grid lines on later editions, and red
    land-survey lines.
    - Ideas:
      - Grid geometry is known from the sheet's projection, so draw the expected lines in
        pixel space and only test pixels along them (cheap, no full-image search).
      - Mask thin straight dark or red lines with directional morphology along the expected
        orientation.
      - Inpaint with the median of the pixels across the line (1–3 px).
    - Must not remove contours, roads or text that cross the lines. Measure the result on
      Putnam before applying it everywhere.

## DEM alignment (logged 2026-11-28)
12. **[measured 2026-11-28: scripts/align_check.py, DEM-contour correlation; correction still open]** **Check, and optionally correct, alignment against 3DEP DEM** (NAD83, 1/3" or 1 m lidar):
    - Measure: per sheet, compare the printed blue-line streams and contours with
      DEM-derived drainage and contours (cross-correlation or matched stream junctions). Report
      the offset vector and RMS per sheet in the frame shapefile and the report.
    - Correct, opt-in only: apply the per-sheet shift (overrides `shift`), or a low-order
      GCP warp (`gdalwarp -order 1/2`, or thin-plate spline with seam-shared edge points)
      when the residuals are systematic. Never warp beyond what the tie points support.
    - Expected limits: 1:24k National Map Accuracy Standards are 12.2 m (40 ft) for 90% of
      well-defined points. Old plane-table surveys and generalised features such as roads
      and boundaries can be off by more. Vertical datum is NGVD29 on the maps vs NAVD88 on
      the DEM (small in TN).

## Feature-based alignment at seams (logged 2026-11-28)
13. **[measured 2026-11-28: seam jog_px (edge matching) + NHD correlation in align_check.py; roads and correction still open]** Use linear features to measure and fix misalignment, in this priority order:
    1. **Edge matching between neighbours** (no external data). Detect where contours,
       streams and roads cross the shared neatline on each side of the seam. Pair the
       crossings by colour class and position, and fit the offset along the edge with a
       robust (RANSAC) fit. This directly measures the seam jog seen in the user's images (b)
       and (c), and goes into the seam shapefile.
    2. **NHD hydrography** (USGS National Hydrography Dataset): streams change much less
       than roads. Rasterize the flowlines and correlate them with the scan's blue-line
       mask, per sheet and per sub-window.
    3. **USGS/TNM roads** (from TIGER, modern): use only as a supplementary check. Many
       roads were realigned, widened or built after 1950–68. Use stable segments only, such
       as old state highways and rail lines, and RANSAC-reject the rest.
    - Correction: per-sheet shift, or a low-order warp from consistent tie points only.
      Shared edge points keep neighbours continuous. Tie points come from feature-matching
      networks (USGS, OSM/TIGER) fetched per AOI; tests use fixtures and never the network.

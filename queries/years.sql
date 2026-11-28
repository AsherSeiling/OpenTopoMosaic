-- histopo: which years of 7.5' x 7.5' topo quads exist for a region, and can separate years be
-- built as seamless layers? Run via scripts/years.py, which attaches the catalog as `cat` and
-- fills temp table region_cells(cell) with the 7.5' cells of the region (cell = "row_col",
-- row = floor(lat*8), col = floor(lon*8)). Each query is "-- name: <id>" + one SELECT.

-- Every dated 7.5' quad (all 7.5' scales: 1:24k, 1:31,680, 1:25k metric, 1:20k PR, ...),
-- keyed by the 7.5' cell that contains its centre (robust to slightly odd catalog corners).
CREATE TEMP VIEW q AS
SELECT s.scan_id, s.date_on_map AS yr, s.imprint_year, s.print_release, s.scale, s.state,
       CAST(floor((s.south + s.north) / 2 * 8) AS INTEGER) || '_' ||
       CAST(floor((s.west + s.east) / 2 * 8) AS INTEGER) AS cell
FROM cat.sheets s
WHERE s.grid_size = '7.5 X 7.5 Minute' AND s.date_on_map IS NOT NULL;

CREATE TEMP VIEW rq AS SELECT q.* FROM q JOIN region_cells r ON r.cell = q.cell;

-- name: summary
SELECT (SELECT count(*) FROM region_cells)                       AS region_cells,
       count(DISTINCT cell)                                      AS cells_with_quads,
       count(*)                                                  AS editions,
       round(count(*) * 1.0 / count(DISTINCT cell), 1)           AS editions_per_cell,
       min(yr) AS first_year, max(yr) AS last_year
FROM rq;

-- name: editions_per_cell
-- How many editions each cell has (1 = only one map ever made there).
SELECT n AS editions, count(*) AS cells
FROM (SELECT cell, count(*) AS n FROM rq GROUP BY cell)
GROUP BY n ORDER BY n;

-- name: by_decade
-- Per decade: editions printed, and cells that have an edition dated in that decade
-- (a "strict decade" layer needs this to reach 100%).
SELECT (yr / 10) * 10 AS decade,
       count(*) AS editions,
       count(DISTINCT cell) AS cells,
       round(100.0 * count(DISTINCT cell) / (SELECT count(DISTINCT cell) FROM rq), 1) AS pct_cells
FROM rq GROUP BY decade ORDER BY decade;

-- name: best_exact_years
-- Single years with the most cells: an "exact year" layer is only complete if pct = 100.
SELECT yr, count(DISTINCT cell) AS cells,
       round(100.0 * count(DISTINCT cell) / (SELECT count(DISTINCT cell) FROM rq), 1) AS pct_cells
FROM rq GROUP BY yr ORDER BY cells DESC LIMIT 5;

-- name: as_of
-- "As of year Y": every cell shows its newest edition dated <= Y. Coverage = cells that have
-- any edition by Y; changed = cells whose as-of edition differs from the latest edition.
WITH years(y) AS (VALUES (1900),(1910),(1920),(1930),(1940),(1950),(1960),(1970),(1980),(1990),(2000),(2010),(2020)),
first AS (SELECT cell, min(yr) AS first_yr, max(yr) AS last_yr FROM rq GROUP BY cell)
SELECT y AS as_of,
       sum(first_yr <= y) AS cells_covered,
       round(100.0 * sum(first_yr <= y) / count(*), 1) AS pct_cells,
       sum(first_yr <= y AND last_yr > y) AS cells_differing_from_latest
FROM years CROSS JOIN first GROUP BY y ORDER BY y;

-- name: complete_as_of
-- First year at which an as-of layer covers every cell that has quads (= newest first edition).
SELECT max(first_yr) AS first_complete_as_of_year,
       (SELECT cell FROM (SELECT cell, min(yr) AS f FROM rq GROUP BY cell) ORDER BY f DESC LIMIT 1) AS last_cell_to_get_a_map
FROM (SELECT cell, min(yr) AS first_yr FROM rq GROUP BY cell);

-- name: latest
-- The latest-edition layer: age profile of the newest map in each cell.
SELECT (last_yr / 10) * 10 AS latest_edition_decade, count(*) AS cells
FROM (SELECT cell, max(yr) AS last_yr FROM rq GROUP BY cell)
GROUP BY 1 ORDER BY 1;

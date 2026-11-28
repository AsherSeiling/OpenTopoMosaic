# report

PDF statistics report, generated automatically by the CLI at the end of every `run` (and any
command that writes RUN_SUMMARY.md). Failure to write it is a warning, never a run failure.

## API
- `Input { cfg, layout, plan: Option<&Plan>, run: &Value (run summary JSON), available: &[Sheet] }`
  - `available`: catalog sheets in the plan's bbox that fall in a configured band
    (`Config::band_for_sheet`), used for "available vs used".
- `year_stats(plan, available) -> YearStats` (pure; unit-tested).
- `write_pdf(&Input) -> Result<PathBuf>`: writes `Layout::report_pdf()` atomically and copies it
  to `Layout::report_history_dir()/report_<UTC stamp>.pdf`.

## Pages (A4, builtin Helvetica, ASCII-sanitised text)
1. Run summary: exit code, stages table (status, seconds, note), process statistics
   (sheets, coverage, downloads, clip, band zoom vs native, QA, mosaics, quarantine).
2. Edition years: quads used by `date_on_map` year (bar chart), editions available vs used by
   decade (chart + table with % of cells that have an edition in each decade).
3. Map: used quads coloured by edition decade, year + name labels, AOI outline.
4. Table of quads used: scan_id, name, state, year, imprint, scale, print, datum, QA status.

Years are always `date_on_map`; imprint year is shown separately.

## Added (2026-11-28)
- `summary()` JSON drives three outputs: `histopo_<aoi>_report.{pdf,md,json}`, each also
  copied to `reports/history/report_<UTC stamp>.{pdf,md,json}` (Markdown/JSON for Claude).
- Page 1 adds processing time: stacked bar per stage, table with GDAL calls, tool seconds,
  parallelism, top tool, mosaic sub-steps (colour, seams, COG). Page 2 adds a pie of years.
  The quality page lists seams (residue before/after).

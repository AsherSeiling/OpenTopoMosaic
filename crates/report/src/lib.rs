//! histopo-report: statistics PDF written after every run. Where the topos came from (edition
//! years used vs. available), per-stage stats, a map of the quads coloured by edition decade, and
//! a sheet table. Reads only files in the work dir plus the catalog editions the CLI passes in.
//! See docs/specs/report.md.

use anyhow::{Context, Result};
use histopo_core::report::read_json;
use histopo_core::{Config, Layout, Plan, Sheet};
use printpdf::path::PaintMode;
use printpdf::{BuiltinFont, Color, IndirectFontRef, Line, Mm, PdfDocument, PdfDocumentReference, PdfLayerReference, Point, Rect, Rgb};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::BufWriter;
use std::path::PathBuf;

pub struct Input<'a> {
    pub cfg: &'a Config,
    pub layout: &'a Layout,
    pub plan: Option<&'a Plan>,
    /// reports/run.json of this invocation.
    pub run: &'a Value,
    /// Catalog editions (any year) of the configured bands around the AOI; filtered here to the
    /// cells of the used sheets. Empty = availability section omitted.
    pub available: &'a [Sheet],
}

/// Edition-year statistics (independent of the PDF, unit-tested).
#[derive(Debug, Default)]
pub struct YearStats {
    /// (scan_id, date_on_map) of the sheets used in published layers, sorted by year.
    pub used: Vec<(u64, i32)>,
    pub used_by_year: BTreeMap<i32, usize>,
    pub used_by_decade: BTreeMap<i32, usize>,
    /// decade -> (editions available, cells with an edition in that decade)
    pub avail_by_decade: BTreeMap<i32, (usize, usize)>,
    pub cells: usize,
    pub available_editions: usize,
    pub min: Option<i32>,
    pub max: Option<i32>,
    pub median: Option<i32>,
    pub imprint_min: Option<i32>,
    pub imprint_max: Option<i32>,
}

fn centre(s: &Sheet) -> (f64, f64) {
    ((s.bounds.west + s.bounds.east) / 2.0, (s.bounds.south + s.bounds.north) / 2.0)
}

pub fn year_stats(plan: &Plan, available: &[Sheet]) -> YearStats {
    let used_ids: BTreeSet<u64> = plan.layers.iter().filter(|l| l.publish).flat_map(|l| l.sheets.iter().copied()).collect();
    let used_sheets: Vec<&Sheet> = used_ids.iter().filter_map(|id| plan.sheets.get(id)).collect();
    let mut st = YearStats { cells: used_sheets.len(), ..Default::default() };
    st.used = used_sheets.iter().filter_map(|s| s.date_on_map.map(|y| (s.scan_id, y))).collect();
    st.used.sort_by_key(|&(id, y)| (y, id));
    for &(_, y) in &st.used {
        *st.used_by_year.entry(y).or_default() += 1;
        *st.used_by_decade.entry(y / 10 * 10).or_default() += 1;
    }
    st.min = st.used.first().map(|x| x.1);
    st.max = st.used.last().map(|x| x.1);
    st.median = (!st.used.is_empty()).then(|| st.used[st.used.len() / 2].1);
    let imprints: Vec<i32> = used_sheets.iter().filter_map(|s| s.imprint_year).collect();
    st.imprint_min = imprints.iter().min().copied();
    st.imprint_max = imprints.iter().max().copied();
    // Available: catalog editions whose centre lies in a used sheet's footprint (= same cell).
    let mut cells_by_decade: BTreeMap<i32, BTreeSet<u64>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for a in available {
        let Some(y) = a.date_on_map else { continue };
        if !seen.insert(a.scan_id) {
            continue;
        }
        let (x, yy) = centre(a);
        let Some(cell) = used_sheets.iter().find(|u| u.bounds.contains_point(x, yy)) else { continue };
        st.available_editions += 1;
        st.avail_by_decade.entry(y / 10 * 10).or_default().0 += 1;
        cells_by_decade.entry(y / 10 * 10).or_default().insert(cell.scan_id);
    }
    for (d, c) in cells_by_decade {
        st.avail_by_decade.entry(d).or_default().1 = c.len();
    }
    st
}

// ---------------------------------------------------------------------------------------------
// PDF plumbing (A4 portrait, Helvetica). Built-in fonts are WinAnsi, so text is reduced to ASCII.

const PW: f32 = 210.0;
const PH: f32 = 297.0;
const M: f32 = 15.0;
const PT: f32 = 0.3528; // mm per point

fn ascii(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2014}' | '\u{2013}' => '-',
            '\u{2032}' | '\u{2019}' | '\u{2018}' => '\'',
            '\u{2033}' | '\u{201c}' | '\u{201d}' => '"',
            '\u{00d7}' => 'x',
            c if c.is_ascii() && !c.is_ascii_control() => c,
            _ => '?',
        })
        .collect()
}

fn rgb(c: (f32, f32, f32)) -> Color {
    Color::Rgb(Rgb::new(c.0, c.1, c.2, None))
}

/// Decade colours, light (old) -> dark (new), readable under black labels.
fn decade_color(d: i32) -> (f32, f32, f32) {
    const P: [(f32, f32, f32); 12] = [
        (0.99, 0.91, 0.65),
        (0.99, 0.82, 0.55),
        (0.98, 0.70, 0.45),
        (0.95, 0.58, 0.42),
        (0.88, 0.47, 0.47),
        (0.78, 0.42, 0.58),
        (0.66, 0.44, 0.70),
        (0.52, 0.51, 0.78),
        (0.40, 0.60, 0.80),
        (0.35, 0.70, 0.75),
        (0.40, 0.78, 0.62),
        (0.55, 0.84, 0.50),
    ];
    P[((d - 1900) / 10).clamp(0, 11) as usize]
}

struct Doc {
    doc: PdfDocumentReference,
    font: IndirectFontRef,
    bold: IndirectFontRef,
    layer: PdfLayerReference,
    y: f32,
    page: usize,
    footer: String,
}

impl Doc {
    fn new(title: &str, footer: String) -> Result<Self> {
        let (doc, p, l) = PdfDocument::new(ascii(title), Mm(PW), Mm(PH), "main");
        let font = doc.add_builtin_font(BuiltinFont::Helvetica).context("font")?;
        let bold = doc.add_builtin_font(BuiltinFont::HelveticaBold).context("font")?;
        let layer = doc.get_page(p).get_layer(l);
        let d = Doc { doc, font, bold, layer, y: PH - M, page: 1, footer };
        d.draw_footer();
        Ok(d)
    }
    fn draw_footer(&self) {
        self.layer.set_fill_color(rgb((0.45, 0.45, 0.45)));
        self.layer.use_text(ascii(&format!("{}  -  page {}", self.footer, self.page)), 7.0, Mm(M), Mm(8.0), &self.font);
        self.layer.set_fill_color(rgb((0.0, 0.0, 0.0)));
    }
    fn new_page(&mut self) {
        let (p, l) = self.doc.add_page(Mm(PW), Mm(PH), "main");
        self.layer = self.doc.get_page(p).get_layer(l);
        self.page += 1;
        self.y = PH - M;
        self.draw_footer();
    }
    fn ensure(&mut self, h: f32) {
        if self.y - h < M + 4.0 {
            self.new_page();
        }
    }
    fn text_at(&self, s: &str, size: f32, x: f32, y: f32, bold: bool) {
        self.layer.use_text(ascii(s), size, Mm(x), Mm(y), if bold { &self.bold } else { &self.font });
    }
    fn line(&mut self, s: &str, size: f32, bold: bool) {
        let h = size * PT * 1.5;
        self.ensure(h);
        self.y -= h;
        self.text_at(s, size, M, self.y, bold);
    }
    fn heading(&mut self, s: &str) {
        self.ensure(20.0);
        self.y -= 3.0;
        self.line(s, 13.0, true);
        self.y -= 1.0;
    }
    fn gap(&mut self, mm: f32) {
        self.y -= mm;
    }
    fn rect(&self, x: f32, y: f32, w: f32, h: f32, fill: Option<(f32, f32, f32)>, stroke: Option<(f32, f32, f32)>) {
        let mode = match (fill, stroke) {
            (Some(f), Some(s)) => {
                self.layer.set_fill_color(rgb(f));
                self.layer.set_outline_color(rgb(s));
                PaintMode::FillStroke
            }
            (Some(f), None) => {
                self.layer.set_fill_color(rgb(f));
                PaintMode::Fill
            }
            (None, s) => {
                self.layer.set_outline_color(rgb(s.unwrap_or((0.0, 0.0, 0.0))));
                PaintMode::Stroke
            }
        };
        self.layer.add_rect(Rect::new(Mm(x), Mm(y), Mm(x + w), Mm(y + h)).with_mode(mode));
        self.layer.set_fill_color(rgb((0.0, 0.0, 0.0)));
    }
    fn polyline(&self, pts: &[(f32, f32)], closed: bool, color: (f32, f32, f32), width: f32) {
        if pts.len() < 2 {
            return;
        }
        self.layer.set_outline_color(rgb(color));
        self.layer.set_outline_thickness(width);
        self.layer.add_line(Line { points: pts.iter().map(|&(x, y)| (Point::new(Mm(x), Mm(y)), false)).collect(), is_closed: closed });
        self.layer.set_outline_thickness(1.0);
    }
    /// Simple table; widths in mm, text clipped to the column width.
    fn table(&mut self, headers: &[&str], widths: &[f32], rows: &[Vec<String>], size: f32) {
        let h = size * PT * 1.6;
        let clip = |s: &str, w: f32| -> String {
            let max = (w / (size * PT * 0.52)).floor() as usize;
            let s = ascii(s);
            if s.chars().count() > max && max > 1 {
                s.chars().take(max - 1).collect::<String>() + "~"
            } else {
                s
            }
        };
        let header = |d: &mut Doc| {
            d.ensure(2.0 * h);
            d.y -= h;
            d.rect(M, d.y - 1.0, widths.iter().sum(), h, Some((0.90, 0.90, 0.92)), None);
            let mut x = M + 1.0;
            for (t, w) in headers.iter().zip(widths) {
                d.text_at(&clip(t, *w - 1.5), size, x, d.y, true);
                x += w;
            }
        };
        header(self);
        for (i, r) in rows.iter().enumerate() {
            if self.y - h < M + 4.0 {
                self.new_page();
                header(self);
            }
            self.y -= h;
            if i % 2 == 1 {
                self.rect(M, self.y - 1.0, widths.iter().sum(), h, Some((0.97, 0.97, 0.98)), None);
            }
            let mut x = M + 1.0;
            for (t, w) in r.iter().zip(widths) {
                self.text_at(&clip(t, *w - 1.5), size, x, self.y, false);
                x += w;
            }
        }
        self.y -= 2.0;
    }
    /// Vertical bar chart; one or two series per label.
    fn bars(&mut self, title: &str, labels: &[String], series: &[Series], height: f32) {
        self.ensure(height + 24.0);
        self.line(title, 10.0, true);
        // legend row under the title
        let mut x = M + 10.0;
        let ly = self.y - 4.5;
        for (name, color, _) in series {
            self.rect(x, ly - 0.3, 3.0, 2.5, Some(*color), None);
            self.text_at(name, 7.0, x + 4.0, ly, false);
            x += 8.0 + name.len() as f32 * 1.5;
        }
        let top = ly - 5.0;
        let base = top - height;
        let left = M + 10.0;
        let width = PW - M - left;
        let maxv = series.iter().flat_map(|s| s.2.iter().copied()).fold(0.0f64, f64::max).max(1.0);
        // axis + 4 gridlines
        for k in 0..=4 {
            let v = maxv * k as f64 / 4.0;
            let y = base + height * (k as f32 / 4.0);
            self.polyline(&[(left, y), (left + width, y)], false, (0.85, 0.85, 0.85), 0.3);
            self.text_at(&format!("{}", v.round()), 6.0, M, y - 1.0, false);
        }
        let n = labels.len().max(1) as f32;
        let slot = width / n;
        let bw = (slot * 0.8 / series.len().max(1) as f32).max(0.3);
        let every = ((n / 30.0).ceil() as usize).max(1);
        for (i, lab) in labels.iter().enumerate() {
            let x0 = left + slot * i as f32 + slot * 0.1;
            for (k, (_, color, vals)) in series.iter().enumerate() {
                let v = vals.get(i).copied().unwrap_or(0.0);
                if v > 0.0 {
                    let h = height * (v / maxv) as f32;
                    self.rect(x0 + bw * k as f32, base, bw, h, Some(*color), None);
                }
            }
            if i % every == 0 {
                self.text_at(lab, 5.5, x0, base - 3.5, false);
            }
        }
        self.y = base - 7.0;
    }
}

/// One bar series: name, RGB colour, value per label.
type Series<'a> = (&'a str, (f32, f32, f32), Vec<f64>);

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// AOI rings (lon/lat) from the AOI GeoJSON, if present.
fn aoi_rings(layout: &Layout) -> Vec<Vec<(f64, f64)>> {
    let Ok(v) = read_json::<Value>(&layout.aoi_geojson()) else { return vec![] };
    let mut out = Vec::new();
    let feats = v["features"].as_array().cloned().unwrap_or_else(|| vec![v.clone()]);
    for ft in feats {
        let g = if ft["geometry"].is_object() { &ft["geometry"] } else { &ft };
        let polys: Vec<Value> = match g["type"].as_str() {
            Some("Polygon") => vec![g["coordinates"].clone()],
            Some("MultiPolygon") => g["coordinates"].as_array().cloned().unwrap_or_default(),
            _ => vec![],
        };
        for p in polys {
            for ring in p.as_array().cloned().unwrap_or_default() {
                out.push(ring.as_array().map(|a| a.iter().filter_map(|c| Some((c[0].as_f64()?, c[1].as_f64()?))).collect()).unwrap_or_default());
            }
        }
    }
    out
}

/// Write the PDF (and a timestamped copy under reports/history/). Returns the main path.
pub fn write_pdf(inp: &Input) -> Result<PathBuf> {
    let (cfg, layout, run) = (inp.cfg, inp.layout, inp.run);
    let load = |n: &str| read_json::<Value>(&layout.report(n)).unwrap_or(Value::Null);
    let (qa, mosaic, fetch, clip) = (load("qa"), load("mosaic"), load("fetch"), load("clip"));
    let finished = chrono::DateTime::parse_from_rfc3339(&s(&run["finished"])).map(|t| t.with_timezone(&chrono::Utc).format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_else(|_| s(&run["finished"]));
    let mut d = Doc::new(&format!("histopo report - {}", cfg.aoi.name), format!("histopo {} - {}", cfg.aoi.name, finished))?;

    // ---- Page 1: run summary
    d.line(&format!("histopo run report - {}", cfg.aoi.name), 18.0, true);
    d.line(&format!("Seamless 7.5' topographic quads, latest edition per cell. Generated {}", chrono::Utc::now().format("%Y-%m-%d %H:%M UTC")), 9.0, false);
    d.gap(2.0);
    let code = run["exit_code"].as_u64().unwrap_or(0);
    let status = match code {
        0 => "clean",
        1 => "finished with quarantined sheets / QA issues",
        _ => "FAILED",
    };
    d.line(&format!("Exit code {code} ({status})   resume: {}   config: {}", run["resume"], s(&run["config"])), 9.0, false);
    if let Some(e) = run["error"].as_str() {
        d.line(&format!("Error: {e}"), 9.0, true);
    }
    d.heading("Stages");
    let rows: Vec<Vec<String>> = run["stages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|st| {
            vec![
                s(&st["stage"]),
                if st["ok"].as_bool().unwrap_or(false) { "ok".into() } else { "FAIL".into() },
                format!("{:.1}", f(&st["seconds"])),
                s(&st["note"]),
            ]
        })
        .collect();
    d.table(&["stage", "ok", "seconds", "note"], &[18.0, 10.0, 16.0, 136.0], &rows, 7.5);

    d.heading("Process statistics");
    let mut stat = Vec::new();
    if let Some(p) = inp.plan {
        stat.push(vec!["sheets selected".into(), p.sheets.len().to_string()]);
        stat.push(vec!["layers published".into(), p.layers.iter().filter(|l| l.publish).map(|l| format!("{}/{}", l.epoch, l.band)).collect::<Vec<_>>().join(", ")]);
        for l in p.layers.iter().filter(|l| l.publish) {
            stat.push(vec![format!("coverage {}/{}", l.epoch, l.band), format!("{:.1}% of AOI", 100.0 * l.aoi_coverage)]);
        }
    }
    if !fetch.is_null() {
        stat.push(vec!["downloads (this run)".into(), format!("{} ok, {} failed, {:.1} MB", fetch["ok"], fetch["failed"], f(&fetch["total_bytes"]) / 1e6)]);
    }
    if !clip.is_null() {
        stat.push(vec!["clipped (this run)".into(), format!("{} new, {} reused, {} quarantined, {} errors", clip["done"], clip["reused"], clip["quarantined"], clip["errors"])]);
        if let Some(br) = clip["band_res"].as_object() {
            for (b, v) in br {
                stat.push(vec![format!("resolution {b}"), format!("web zoom {} = {:.2} m/px (scan native {:.2} m)", v["zoom"], f(&v["res"]), f(&v["native_median"]))]);
            }
        }
    }
    if !qa.is_null() {
        stat.push(vec!["QA sheets".into(), format!("{} checked, {} failed, {} quarantined", qa["sheets_checked"], qa["sheets_failed"], qa["sheets_quarantined"])]);
        stat.push(vec!["QA seams".into(), format!("{} checked, {} failed", qa["seams_checked"], qa["seams_failed"])]);
    }
    if let Some(ls) = mosaic["layers"].as_array() {
        let mb: f64 = ls.iter().map(|l| f(&l["bytes"])).sum::<f64>() / 1e6;
        stat.push(vec!["mosaics".into(), format!("{} layers, {:.0} MB of COGs", ls.iter().filter(|l| l["cog"].is_string()).count(), mb)]);
    }
    for (e, b) in cfg.epochs.iter().flat_map(|e| cfg.bands.iter().map(move |b| (e.name.clone(), b.name.clone()))) {
        let c = load(&format!("color_{e}_{b}"));
        let Some(sheets) = c["sheets"].as_array() else { continue };
        let rgb = |v: &Value| v.as_array().map(|a| a.iter().map(|x| format!("{:.0}", f(x))).collect::<Vec<_>>().join(",")).unwrap_or_else(|| "-".into());
        let adjusted = sheets.iter().filter(|s| s["curves"].as_array().is_some_and(|c| c.iter().any(|ch| ch.as_array().is_some_and(|a| !a.is_empty())))).count();
        let t = &c["target"];
        stat.push(vec![
            format!("colour matching {e}/{b}"),
            format!("{adjusted}/{} sheets adjusted; target paper ({}) ink ({}) woodland ({})", sheets.len(), rgb(&t["paper"]), rgb(&t["ink"]), rgb(&t["tint"])),
        ]);
    }
    let quar = load("quarantine");
    stat.push(vec!["quarantined sheets".into(), quar["entries"].as_array().map(|a| a.len()).unwrap_or(0).to_string()]);
    d.table(&["item", "value"], &[45.0, 135.0], &stat, 8.0);

    // ---- Years
    let Some(plan) = inp.plan else {
        return save(d, layout);
    };
    let ys = year_stats(plan, inp.available);
    d.new_page();
    d.line("Where the topos came from: edition years", 16.0, true);
    d.line("Year = date on map (survey/edition year). Imprint = year that copy was printed or revised.", 8.0, false);
    d.gap(2.0);
    d.line(
        &format!(
            "{} quads used. Edition years {} - {} (median {}). Imprint years {} - {}.",
            ys.used.len(),
            ys.min.map(|x| x.to_string()).unwrap_or("-".into()),
            ys.max.map(|x| x.to_string()).unwrap_or("-".into()),
            ys.median.map(|x| x.to_string()).unwrap_or("-".into()),
            ys.imprint_min.map(|x| x.to_string()).unwrap_or("-".into()),
            ys.imprint_max.map(|x| x.to_string()).unwrap_or("-".into()),
        ),
        10.0,
        false,
    );
    if !inp.available.is_empty() {
        d.line(
            &format!(
                "The catalog holds {} editions for these {} cells ({:.1} per cell); the newest edition of each cell is used.",
                ys.available_editions,
                ys.cells,
                ys.available_editions as f64 / ys.cells.max(1) as f64
            ),
            10.0,
            false,
        );
    }
    d.gap(3.0);
    if let (Some(lo), Some(hi)) = (ys.min, ys.max) {
        let years: Vec<i32> = (lo..=hi).collect();
        let labels: Vec<String> = years.iter().map(|y| y.to_string()).collect();
        let vals: Vec<f64> = years.iter().map(|y| *ys.used_by_year.get(y).unwrap_or(&0) as f64).collect();
        d.bars("Quads used, by edition year", &labels, &[("quads used", (0.25, 0.45, 0.70), vals)], 45.0);
    }
    let decades: Vec<i32> = ys.avail_by_decade.keys().chain(ys.used_by_decade.keys()).copied().collect::<BTreeSet<_>>().into_iter().collect();
    if !decades.is_empty() {
        let labels: Vec<String> = decades.iter().map(|d| format!("{d}s")).collect();
        let mut series = vec![("quads used (latest)", (0.25, 0.45, 0.70), decades.iter().map(|x| *ys.used_by_decade.get(x).unwrap_or(&0) as f64).collect::<Vec<_>>())];
        if !inp.available.is_empty() {
            series.insert(0, ("editions available", (0.75, 0.78, 0.82), decades.iter().map(|x| ys.avail_by_decade.get(x).map(|v| v.0).unwrap_or(0) as f64).collect()));
        }
        d.bars("Editions available vs. used, by decade", &labels, &series, 45.0);
        let rows: Vec<Vec<String>> = decades
            .iter()
            .map(|x| {
                let (ed, cells) = ys.avail_by_decade.get(x).copied().unwrap_or((0, 0));
                vec![
                    format!("{x}s"),
                    ed.to_string(),
                    format!("{cells} ({:.0}%)", 100.0 * cells as f64 / ys.cells.max(1) as f64),
                    ys.used_by_decade.get(x).copied().unwrap_or(0).to_string(),
                ]
            })
            .collect();
        d.table(&["decade", "editions available", "cells with an edition in decade", "quads used"], &[25.0, 40.0, 70.0, 45.0], &rows, 8.0);
        d.line("A decade could only be published as its own seamless layer if every cell had an edition in it.", 7.5, false);
    }

    // ---- Map
    let used: Vec<&Sheet> = ys.used.iter().filter_map(|(id, _)| plan.sheets.get(id)).collect();
    if !used.is_empty() {
        d.new_page();
        d.line("Quads by edition decade", 16.0, true);
        let rings = aoi_rings(layout);
        let (mut w, mut so, mut e, mut n) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for sh in &used {
            w = w.min(sh.bounds.west);
            so = so.min(sh.bounds.south);
            e = e.max(sh.bounds.east);
            n = n.max(sh.bounds.north);
        }
        let k = ((so + n) / 2.0).to_radians().cos();
        let (bw, bh) = ((e - w) * k, n - so);
        let (boxw, boxh) = (PW - 2.0 * M, 200.0f32);
        let scale = (boxw as f64 / bw).min(boxh as f64 / bh);
        let top = d.y - 4.0;
        let ox = M + (boxw - (bw * scale) as f32) / 2.0;
        let oy = top - (bh * scale) as f32;
        let tx = |lon: f64, lat: f64| -> (f32, f32) { (ox + ((lon - w) * k * scale) as f32, oy + ((lat - so) * scale) as f32) };
        for sh in &used {
            let (x0, y0) = tx(sh.bounds.west, sh.bounds.south);
            let (x1, y1) = tx(sh.bounds.east, sh.bounds.north);
            let yr = sh.date_on_map.unwrap_or(0);
            d.rect(x0, y0, x1 - x0, y1 - y0, Some(decade_color(yr / 10 * 10)), Some((1.0, 1.0, 1.0)));
            let fs = ((x1 - x0) / 6.0).clamp(3.0, 9.0) / PT * 0.35;
            d.text_at(&yr.to_string(), fs, (x0 + x1) / 2.0 - fs * PT * 1.1, (y0 + y1) / 2.0 - fs * PT * 0.35, true);
            if x1 - x0 > 25.0 {
                d.text_at(&sh.map_name, fs * 0.6, x0 + 1.0, y0 + 1.5, false);
            }
        }
        for r in &rings {
            let pts: Vec<(f32, f32)> = r.iter().map(|&(x, y)| tx(x, y)).collect();
            d.polyline(&pts, true, (0.1, 0.1, 0.1), 1.2);
        }
        d.y = oy - 6.0;
        let mut x = M;
        for dec in ys.used_by_decade.keys() {
            d.rect(x, d.y, 4.0, 3.0, Some(decade_color(*dec)), Some((0.5, 0.5, 0.5)));
            d.text_at(&format!("{dec}s ({})", ys.used_by_decade[dec]), 7.5, x + 5.0, d.y + 0.5, false);
            x += 28.0;
        }
        d.y -= 4.0;
        d.line("Black outline: AOI. Labels: edition year (date on map).", 7.5, false);
    }

    // ---- Sheet table
    d.new_page();
    d.line("Quads used", 16.0, true);
    let qa_by: BTreeMap<u64, String> = qa["sheets"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|q| {
            let st = if q["passed"] == true {
                "pass".to_string()
            } else if q["accepted_override"] == true {
                "accepted".to_string()
            } else {
                format!("FAIL {}", q["failures"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("; ")).unwrap_or_default())
            };
            Some((q["scan_id"].as_u64()?, st))
        })
        .collect();
    let rows: Vec<Vec<String>> = used
        .iter()
        .map(|sh| {
            vec![
                sh.scan_id.to_string(),
                sh.map_name.clone(),
                sh.state.clone(),
                sh.date_on_map.map(|x| x.to_string()).unwrap_or_default(),
                sh.imprint_year.map(|x| x.to_string()).unwrap_or_default(),
                format!("1:{}", sh.scale),
                sh.print_release.clone(),
                sh.datum.clone(),
                qa_by.get(&sh.scan_id).cloned().unwrap_or_else(|| "-".into()),
            ]
        })
        .collect();
    d.table(&["scan_id", "map name", "state", "year", "imprint", "scale", "print", "datum", "QA"], &[16.0, 36.0, 18.0, 11.0, 13.0, 15.0, 18.0, 16.0, 37.0], &rows, 7.0);
    save(d, layout)
}

fn save(d: Doc, layout: &Layout) -> Result<PathBuf> {
    let path = layout.report_pdf();
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension("pdf.tmp");
    d.doc.save(&mut BufWriter::new(std::fs::File::create(&tmp)?)).context("writing PDF")?;
    std::fs::rename(&tmp, &path)?;
    let hist = layout.report_history_dir();
    std::fs::create_dir_all(&hist)?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    std::fs::copy(&path, hist.join(format!("report_{stamp}.pdf")))?;
    Ok(path)
}

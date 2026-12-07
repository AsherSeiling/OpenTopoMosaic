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
use std::path::{Path, PathBuf};

pub mod tools;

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

pub(crate) const PW: f32 = 210.0;
pub(crate) const PH: f32 = 297.0;
pub(crate) const M: f32 = 15.0;
pub(crate) const PT: f32 = 0.3528; // mm per point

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

pub(crate) struct Doc {
    pub(crate) doc: PdfDocumentReference,
    pub(crate) font: IndirectFontRef,
    pub(crate) bold: IndirectFontRef,
    pub(crate) layer: PdfLayerReference,
    pub(crate) y: f32,
    pub(crate) page: usize,
    pub(crate) footer: String,
}

impl Doc {
    pub(crate) fn new(title: &str, footer: String) -> Result<Self> {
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
    pub(crate) fn new_page(&mut self) {
        let (p, l) = self.doc.add_page(Mm(PW), Mm(PH), "main");
        self.layer = self.doc.get_page(p).get_layer(l);
        self.page += 1;
        self.y = PH - M;
        self.draw_footer();
    }
    pub(crate) fn ensure(&mut self, h: f32) {
        if self.y - h < M + 4.0 {
            self.new_page();
        }
    }
    pub(crate) fn text_at(&self, s: &str, size: f32, x: f32, y: f32, bold: bool) {
        self.layer.use_text(ascii(s), size, Mm(x), Mm(y), if bold { &self.bold } else { &self.font });
    }
    pub(crate) fn line(&mut self, s: &str, size: f32, bold: bool) {
        let h = size * PT * 1.5;
        self.ensure(h);
        self.y -= h;
        self.text_at(s, size, M, self.y, bold);
    }
    pub(crate) fn heading(&mut self, s: &str) {
        self.ensure(20.0);
        self.y -= 3.0;
        self.line(s, 13.0, true);
        self.y -= 1.0;
    }
    pub(crate) fn gap(&mut self, mm: f32) {
        self.y -= mm;
    }
    pub(crate) fn rect(&self, x: f32, y: f32, w: f32, h: f32, fill: Option<(f32, f32, f32)>, stroke: Option<(f32, f32, f32)>) {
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
    pub(crate) fn polyline(&self, pts: &[(f32, f32)], closed: bool, color: (f32, f32, f32), width: f32) {
        if pts.len() < 2 {
            return;
        }
        self.layer.set_outline_color(rgb(color));
        self.layer.set_outline_thickness(width);
        self.layer.add_line(Line { points: pts.iter().map(|&(x, y)| (Point::new(Mm(x), Mm(y)), false)).collect(), is_closed: closed });
        self.layer.set_outline_thickness(1.0);
    }
    /// Simple table; widths in mm, text clipped to the column width.
    pub(crate) fn table(&mut self, headers: &[&str], widths: &[f32], rows: &[Vec<String>], size: f32) {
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
    pub(crate) fn bars(&mut self, title: &str, labels: &[String], series: &[Series], height: f32) {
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

impl Doc {
    /// Pie chart at (cx, cy) radius r with a legend to the right. Slices: (label, value, colour).
    fn pie(&self, cx: f32, cy: f32, r: f32, slices: &[(String, f64, (f32, f32, f32))]) {
        use printpdf::path::WindingOrder;
        use printpdf::Polygon;
        let total: f64 = slices.iter().map(|s| s.1).sum();
        if total <= 0.0 {
            return;
        }
        let mut a0 = std::f64::consts::FRAC_PI_2;
        for (_, v, c) in slices {
            let sweep = v / total * std::f64::consts::TAU;
            let steps = ((sweep / 0.05).ceil() as usize).max(2);
            let mut pts = vec![(Point::new(Mm(cx), Mm(cy)), false)];
            for k in 0..=steps {
                let a = a0 - sweep * k as f64 / steps as f64;
                pts.push((Point::new(Mm(cx + r * a.cos() as f32), Mm(cy + r * a.sin() as f32)), false));
            }
            self.layer.set_fill_color(rgb(*c));
            self.layer.set_outline_color(rgb((1.0, 1.0, 1.0)));
            self.layer.set_outline_thickness(0.6);
            self.layer.add_polygon(Polygon { rings: vec![pts], mode: PaintMode::FillStroke, winding_order: WindingOrder::NonZero });
            a0 -= sweep;
        }
        self.layer.set_outline_thickness(1.0);
        self.layer.set_fill_color(rgb((0.0, 0.0, 0.0)));
        let (lx, mut ly) = (cx + r + 8.0, cy + r - 3.0);
        let step = ((2.0 * r) / slices.len().max(1) as f32).min(5.5);
        for (label, v, c) in slices {
            self.rect(lx, ly - 0.4, 3.5, 2.8, Some(*c), None);
            self.text_at(&format!("{label}  {v:.0}  ({:.0}%)", 100.0 * v / total), 8.0, lx + 5.0, ly, false);
            ly -= step;
        }
    }
    /// Two-column key facts box.
    pub(crate) fn facts(&mut self, items: &[(String, String)]) {
        let rows = items.len().div_ceil(2);
        let h = rows as f32 * 6.0 + 4.0;
        self.ensure(h + 2.0);
        let top = self.y - 1.0;
        self.rect(M, top - h, PW - 2.0 * M, h, Some((0.95, 0.96, 0.98)), Some((0.80, 0.83, 0.88)));
        let colw = (PW - 2.0 * M) / 2.0;
        for (i, (k, v)) in items.iter().enumerate() {
            let (col, row) = (i / rows, i % rows);
            let x = M + 3.0 + col as f32 * colw;
            let y = top - 5.5 - row as f32 * 6.0;
            self.text_at(k, 7.5, x, y, false);
            self.text_at(v, 9.0, x + 32.0, y, true);
        }
        self.y = top - h - 2.0;
    }
    /// Horizontal stacked bar of shares with a legend below.
    pub(crate) fn stacked(&mut self, parts: &[(String, f64, (f32, f32, f32))]) {
        let total: f64 = parts.iter().map(|p| p.1).sum();
        if total <= 0.0 {
            return;
        }
        self.ensure(16.0);
        let (w, h) = (PW - 2.0 * M, 6.0);
        let y = self.y - h - 1.0;
        let mut x = M;
        for (_, v, c) in parts {
            let pw = (w as f64 * v / total) as f32;
            self.rect(x, y, pw, h, Some(*c), Some((1.0, 1.0, 1.0)));
            x += pw;
        }
        let mut lx = M;
        let ly = y - 4.0;
        for (name, v, c) in parts.iter().filter(|p| p.1 / total >= 0.005) {
            self.rect(lx, ly - 0.4, 3.0, 2.5, Some(*c), None);
            let label = format!("{name} {:.0}%", 100.0 * v / total);
            self.text_at(&label, 7.0, lx + 4.0, ly, false);
            lx += 8.0 + label.len() as f32 * 1.45;
        }
        self.y = ly - 3.0;
    }
}

/// Stage / slice palette (qualitative, colour-blind friendly-ish).
const PALETTE: [(f32, f32, f32); 10] = [
    (0.27, 0.47, 0.67),
    (0.40, 0.73, 0.67),
    (0.13, 0.53, 0.20),
    (0.80, 0.73, 0.27),
    (0.93, 0.40, 0.47),
    (0.67, 0.20, 0.47),
    (0.55, 0.55, 0.55),
    (0.30, 0.65, 0.85),
    (0.85, 0.55, 0.25),
    (0.50, 0.40, 0.75),
];

/// One bar series: name, RGB colour, value per label.
type Series<'a> = (&'a str, (f32, f32, f32), Vec<f64>);

pub(crate) fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

pub(crate) fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// AOI rings (lon/lat) from the AOI GeoJSON, if present.
pub(crate) fn aoi_rings(layout: &Layout) -> Vec<Vec<(f64, f64)>> {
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


pub(crate) fn yr(v: Option<i32>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "-".into())
}

pub(crate) fn hms(s: f64) -> String {
    if s >= 60.0 {
        format!("{}m {:02.0}s", (s / 60.0).floor(), s % 60.0)
    } else {
        format!("{s:.1}s")
    }
}

/// Everything the report shows, as one JSON value (also written as the machine-readable report).
pub fn summary(inp: &Input) -> Value {
    let (cfg, layout, run) = (inp.cfg, inp.layout, inp.run);
    let load = |n: &str| read_json::<Value>(&layout.report(n)).unwrap_or(Value::Null);
    let (qa, mosaic, fetch, clip) = (load("qa"), load("mosaic"), load("fetch"), load("clip"));
    let stages = run["stages"].as_array().cloned().unwrap_or_default();
    let total: f64 = stages.iter().map(|s| f(&s["seconds"])).sum();
    // per-stage timing with GDAL tool breakdown
    let timing: Vec<Value> = stages
        .iter()
        .map(|st| {
            let tools: BTreeMap<String, (u64, f64)> = st["gdal"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), (v[0].as_u64().unwrap_or(0), f(&v[1])))).collect()).unwrap_or_default();
            let tool_s: f64 = tools.values().map(|v| v.1).sum();
            let calls: u64 = tools.values().map(|v| v.0).sum();
            let top = tools.iter().max_by(|a, b| a.1 .1.total_cmp(&b.1 .1)).map(|(k, v)| format!("{k} {:.0}s/{}x", v.1, v.0)).unwrap_or_default();
            serde_json::json!({
                "stage": st["stage"], "ok": st["ok"], "seconds": f(&st["seconds"]),
                "share": if total > 0.0 { f(&st["seconds"]) / total } else { 0.0 },
                "gdal_calls": calls, "gdal_tool_seconds": tool_s,
                "parallelism": if f(&st["seconds"]) > 0.5 { tool_s / f(&st["seconds"]) } else { 0.0 },
                "top_tool": top, "note": st["note"], "tools": tools,
            })
        })
        .collect();
    let mut substeps = Vec::new();
    let mut colour = Vec::new();
    let mut seams = Vec::new();
    for l in inp.plan.map(|p| p.layers.iter().filter(|l| l.publish).collect::<Vec<_>>()).unwrap_or_default() {
        let tm = load(&format!("timing_{}_{}", l.epoch, l.band));
        if !tm.is_null() {
            substeps.push(serde_json::json!({"layer": format!("{}/{}", l.epoch, l.band), "colour_s": tm["color_s"], "grid_s": tm["grid_s"], "seams_s": tm["seams_s"], "cog_s": tm["cog_s"]}));
        }
        let c = load(&format!("color_{}_{}", l.epoch, l.band));
        if let Some(sh) = c["sheets"].as_array() {
            let adjusted = sh.iter().filter(|s| s["matrix"].is_array()).count();
            colour.push(serde_json::json!({"layer": format!("{}/{}", l.epoch, l.band), "sheets": sh.len(), "adjusted": adjusted, "target": c["target"]}));
        }
        let sm = load(&format!("seams_{}_{}", l.epoch, l.band));
        for s in sm.as_array().into_iter().flatten() {
            let nm = |k: &str| s[k].as_u64().and_then(|id| inp.plan.and_then(|p| p.sheets.get(&id))).map(|x| x.map_name.clone()).unwrap_or_default();
            seams.push(serde_json::json!({
                "a": s["a"], "b": s["b"], "name_a": nm("a"), "name_b": nm("b"), "orient": s["orient"],
                "residue_before": s["residue_before"], "residue_after": s["residue_after"], "residue_after_max": s["residue_after_max"], "gap_rows": s["gap_rows"],
                "color_step": s["color_step"], "line_offset_px": s["line_offset_px"], "fixed_px": s["fixed_px"],
            }));
        }
    }
    let mut out = serde_json::json!({
        "aoi": cfg.aoi.name, "generated": chrono::Utc::now().to_rfc3339(), "finished": run["finished"],
        "exit_code": run["exit_code"], "error": run["error"], "resume": run["resume"], "config": run["config"], "log": run["log"],
        "total_seconds": total, "timing": timing, "mosaic_substeps": substeps,
        "fetch": {"ok": fetch["ok"], "failed": fetch["failed"], "mb": f(&fetch["total_bytes"]) / 1e6},
        "clip": {"done": clip["done"], "reused": clip["reused"], "quarantined": clip["quarantined"], "errors": clip["errors"], "band_res": clip["band_res"]},
        "qa": {"sheets_checked": qa["sheets_checked"], "sheets_failed": qa["sheets_failed"], "quarantined": qa["sheets_quarantined"], "seams_checked": qa["seams_checked"], "seams_failed": qa["seams_failed"]},
        "mosaic": {"layers": mosaic["layers"].as_array().map(|a| a.len()).unwrap_or(0), "cog_mb": mosaic["layers"].as_array().map(|a| a.iter().map(|l| f(&l["bytes"])).sum::<f64>() / 1e6).unwrap_or(0.0)},
        "colour": colour, "seams": seams,
        "quarantined": load("quarantine")["entries"].as_array().map(|a| a.len()).unwrap_or(0),
        "shapefiles": load("shapes"),
    });
    if let Some(plan) = inp.plan {
        let ys = year_stats(plan, inp.available);
        let qa_by: BTreeMap<u64, String> = qa["sheets"]
            .as_array()
            .into_iter()
            .flatten()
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
        let sheets: Vec<Value> = ys
            .used
            .iter()
            .filter_map(|(id, _)| plan.sheets.get(id))
            .map(|s| serde_json::json!({"scan_id": s.scan_id, "name": s.map_name, "state": s.state, "year": s.date_on_map, "imprint": s.imprint_year, "scale": s.scale, "print": s.print_release, "datum": s.datum, "qa": qa_by.get(&s.scan_id), "georef": georef_of(layout, plan, s)}))
            .collect();
        // Scans without a published GeoTIFF: rasterised from the GeoPDF and georeferenced by clip
        // (PDF registration confirmed by the neatline fit); the sidecar keeps the fit numbers.
        let selfgeo: Vec<Value> = ys
            .used
            .iter()
            .filter_map(|(id, _)| plan.sheets.get(id))
            .filter(|s| georef_of(layout, plan, s).is_some())
            .map(|s| {
                let sc = plan.sheet_band.get(&s.scan_id).and_then(|b| read_json::<histopo_core::ClippedSheet>(&layout.clipped_meta(b, s.scan_id)).ok());
                let d = sc.as_ref().and_then(|c| c.distortion.as_ref());
                serde_json::json!({
                    "scan_id": s.scan_id, "name": s.map_name, "year": s.date_on_map, "source": "GeoPDF",
                    "edges_found": d.map(|d| d.edges_found.iter().filter(|f| **f).count()),
                    "mean_px": d.map(|d| d.mean_px), "max_px": d.map(|d| d.max_px),
                })
            })
            .collect();
        out["self_georeferenced"] = selfgeo.into();
        out["coverage"] = plan.layers.iter().filter(|l| l.publish).map(|l| (format!("{}/{}", l.epoch, l.band), serde_json::json!(l.aoi_coverage))).collect::<serde_json::Map<_, _>>().into();
        out["years"] = serde_json::json!({
            "quads": ys.used.len(), "min": ys.min, "max": ys.max, "median": ys.median, "imprint_min": ys.imprint_min, "imprint_max": ys.imprint_max,
            "by_year": ys.used_by_year, "by_decade": ys.used_by_decade,
            "available_editions": ys.available_editions, "cells": ys.cells,
            "available_by_decade": ys.avail_by_decade.iter().map(|(d, (e, c))| (d.to_string(), serde_json::json!({"editions": e, "cells": c}))).collect::<serde_json::Map<_, _>>(),
        });
        out["sheets"] = sheets.into();
    }
    out
}

/// Markdown rendering of `summary` (readable by people and by Claude).
pub fn markdown(r: &Value) -> String {
    use std::fmt::Write as _;
    let mut m = String::new();
    let _ = writeln!(m, "# histopo run report: {}\n", s(&r["aoi"]));
    let _ = writeln!(m, "- finished: {}  |  exit code: {}  |  total stage time: {}", s(&r["finished"]), r["exit_code"], hms(f(&r["total_seconds"])));
    let _ = writeln!(m, "- config: `{}`  |  resume: {}  |  log: `{}`", s(&r["config"]), r["resume"], s(&r["log"]));
    if let Some(e) = r["error"].as_str() {
        let _ = writeln!(m, "- **error:** {e}");
    }
    let y = &r["years"];
    if !y.is_null() {
        let _ = writeln!(m, "- quads: {}  |  edition years {}-{} (median {})  |  imprints {}-{}", y["quads"], y["min"], y["max"], y["median"], y["imprint_min"], y["imprint_max"]);
    }
    let _ = writeln!(m, "\n## Processing time\n\n| stage | wall | share | GDAL calls | GDAL tool-time | parallelism | top tool | note |\n|---|---|---|---|---|---|---|---|");
    for t in r["timing"].as_array().into_iter().flatten() {
        let _ = writeln!(
            m,
            "| {} | {} | {:.0}% | {} | {:.0}s | {:.1}x | {} | {} |",
            s(&t["stage"]),
            hms(f(&t["seconds"])),
            100.0 * f(&t["share"]),
            t["gdal_calls"],
            f(&t["gdal_tool_seconds"]),
            f(&t["parallelism"]),
            s(&t["top_tool"]),
            s(&t["note"]).replace('|', "/")
        );
    }
    for sstep in r["mosaic_substeps"].as_array().into_iter().flatten() {
        let _ = writeln!(m, "\nMosaic {}: colour {}, grid lines {}, seams {}, COG {}", s(&sstep["layer"]), hms(f(&sstep["colour_s"])), hms(f(&sstep["grid_s"])), hms(f(&sstep["seams_s"])), hms(f(&sstep["cog_s"])));
    }
    if !y.is_null() {
        let _ = writeln!(m, "\n## Edition years\n\n| year | quads |\n|---|---|");
        for (k, v) in y["by_year"].as_object().into_iter().flatten() {
            let _ = writeln!(m, "| {k} | {v} |");
        }
        let _ = writeln!(m, "\n| decade | editions available | cells with an edition | quads used |\n|---|---|---|---|");
        let used = y["by_decade"].as_object().cloned().unwrap_or_default();
        for (k, v) in y["available_by_decade"].as_object().into_iter().flatten() {
            let _ = writeln!(m, "| {k}s | {} | {} | {} |", v["editions"], v["cells"], used.get(k).cloned().unwrap_or(serde_json::json!(0)));
        }
    }
    let _ = writeln!(m, "\n## Quality\n");
    let q = &r["qa"];
    let _ = writeln!(m, "- QA: {} sheets checked, {} failed, {} quarantined; {} seams checked, {} failed", q["sheets_checked"], q["sheets_failed"], q["quarantined"], q["seams_checked"], q["seams_failed"]);
    for c in r["colour"].as_array().into_iter().flatten() {
        let _ = writeln!(m, "- colour {}: {}/{} sheets adjusted; target {}", s(&c["layer"]), c["adjusted"], c["sheets"], c["target"]);
    }
    if let Some(sm) = r["seams"].as_array().filter(|a| !a.is_empty()) {
        let _ = writeln!(m, "\n| seam | orient | residue before -> after | gap rows | colour step | line offset px | repaired px |\n|---|---|---|---|---|---|---|");
        for x in sm {
            let _ = writeln!(m, "| {} / {} | {} | {:.0} -> {:.0} ({:.0}) | {} | {:.1} | {:.1} | {} |", s(&x["name_a"]), s(&x["name_b"]), s(&x["orient"]), f(&x["residue_before"]), f(&x["residue_after"]), f(&x["residue_after_max"]), x["gap_rows"], f(&x["color_step"]), f(&x["line_offset_px"]), x["fixed_px"]);
        }
    }
    if let Some(sh) = r["sheets"].as_array() {
        let _ = writeln!(m, "\n## Quads used\n\n| scan_id | name | year | imprint | print | datum | QA |\n|---|---|---|---|---|---|---|");
        for x in sh {
            let _ = writeln!(m, "| {} | {} | {} | {} | {} | {} | {} |", x["scan_id"], s(&x["name"]), x["year"], x["imprint"], s(&x["print"]), s(&x["datum"]), s(&x["qa"]));
        }
    }
    if let Some(sg) = r["self_georeferenced"].as_array().filter(|a| !a.is_empty()) {
        let _ = writeln!(m, "\n## Self-georeferenced quads ({})\n\nNo GeoTIFF is published for these scans (catalog `Unregistered`); the GeoPDF was rasterised and georeferenced from its own registration, confirmed by the neatline fit (quarantined otherwise).\n\n| scan_id | name | year | neatline edges found | mean / max deviation px |\n|---|---|---|---|---|", sg.len());
        for x in sg {
            let _ = writeln!(m, "| {} | {} | {} | {}/4 | {} / {} |", x["scan_id"], s(&x["name"]), x["year"], x["edges_found"], x["mean_px"].as_f64().map(|v| format!("{v:.1}")).unwrap_or_default(), x["max_px"].as_f64().map(|v| format!("{v:.1}")).unwrap_or_default());
        }
    }
    let _ = writeln!(m, "\n## Outputs\n\n- shapefiles: {}", r["shapefiles"]);
    m
}

/// Write the PDF, Markdown and JSON reports (+ timestamped copies of each under
/// reports/history/). Returns the PDF path.
pub fn write_pdf(inp: &Input) -> Result<PathBuf> {
    let (cfg, layout) = (inp.cfg, inp.layout);
    let r = summary(inp);
    let finished = chrono::DateTime::parse_from_rfc3339(&s(&r["finished"])).map(|t| t.with_timezone(&chrono::Utc).format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_else(|_| s(&r["finished"]));
    let mut d = Doc::new(&format!("histopo report - {}", cfg.aoi.name), format!("histopo  |  {}  |  {}", cfg.aoi.name, finished))?;

    // ---- Page 1: summary + processing time
    d.line(&format!("histopo run report: {}", cfg.aoi.name), 18.0, true);
    d.line("Seamless 7.5' USGS topographic quads, latest edition per cell (with woodland tint where a choice exists).", 8.5, false);
    d.gap(2.0);
    let code = r["exit_code"].as_u64().unwrap_or(0);
    let status = match code {
        0 => "clean",
        1 => "issues (see quality)",
        _ => "FAILED",
    };
    let y = &r["years"];
    let mut facts = vec![
        ("status".to_string(), format!("exit {code}: {status}")),
        ("finished".into(), finished.clone()),
        ("stage time".into(), hms(f(&r["total_seconds"]))),
        ("quads".into(), y["quads"].to_string()),
        ("edition years".into(), format!("{} - {} (median {})", yr(y["min"].as_i64().map(|v| v as i32)), yr(y["max"].as_i64().map(|v| v as i32)), yr(y["median"].as_i64().map(|v| v as i32)))),
        ("COG size".into(), format!("{:.0} MB", f(&r["mosaic"]["cog_mb"]))),
    ];
    for (k, v) in r["coverage"].as_object().into_iter().flatten() {
        facts.push((format!("coverage {k}"), format!("{:.1}% of AOI", 100.0 * f(v))));
    }
    for (b, v) in r["clip"]["band_res"].as_object().into_iter().flatten() {
        facts.push((format!("resolution {b}"), format!("z{} = {:.2} m/px (scan {:.2})", v["zoom"], f(&v["res"]), f(&v["native_median"]))));
    }
    if let Some(e) = r["error"].as_str() {
        facts.push(("error".into(), e.chars().take(60).collect()));
    }
    d.facts(&facts);

    d.heading("Processing time");
    let timing = r["timing"].as_array().cloned().unwrap_or_default();
    let parts: Vec<(String, f64, (f32, f32, f32))> = timing.iter().enumerate().map(|(i, t)| (s(&t["stage"]), f(&t["seconds"]), PALETTE[i % PALETTE.len()])).collect();
    d.stacked(&parts);
    let rows: Vec<Vec<String>> = timing
        .iter()
        .map(|t| {
            vec![
                s(&t["stage"]),
                if t["ok"] == true { "ok".into() } else { "FAIL".into() },
                hms(f(&t["seconds"])),
                format!("{:.0}%", 100.0 * f(&t["share"])),
                t["gdal_calls"].to_string(),
                format!("{:.0}s", f(&t["gdal_tool_seconds"]).abs()),
                if f(&t["parallelism"]) > 0.0 { format!("{:.1}x", f(&t["parallelism"])) } else { "-".into() },
                s(&t["top_tool"]),
            ]
        })
        .collect();
    d.table(&["stage", "", "wall", "share", "GDAL calls", "tool time", "parallel", "top GDAL tool"], &[18.0, 9.0, 18.0, 14.0, 20.0, 18.0, 16.0, 67.0], &rows, 7.5);
    for st in r["mosaic_substeps"].as_array().into_iter().flatten() {
        d.line(&format!("Mosaic {}: colour matching {}, grid lines {}, seam repair {}, COG write {}.", s(&st["layer"]), hms(f(&st["colour_s"])), hms(f(&st["grid_s"])), hms(f(&st["seams_s"])), hms(f(&st["cog_s"]))), 8.0, false);
    }
    d.line("Tool time sums parallel GDAL calls; parallel = tool time / wall time.", 7.0, false);
    d.heading("Stage notes");
    let notes: Vec<Vec<String>> = timing.iter().map(|t| vec![s(&t["stage"]), s(&t["note"])]).collect();
    d.table(&["stage", "note"], &[18.0, 162.0], &notes, 7.0);

    // ---- Page 2: years
    let Some(plan) = inp.plan else {
        return save_all(d, layout, &r);
    };
    let ys = year_stats(plan, inp.available);
    d.new_page();
    d.line("Edition years: where the topos came from", 16.0, true);
    d.line("Year = date on map (survey / edition). Imprint = year that copy was printed.", 8.0, false);
    d.gap(1.0);
    d.line(&format!("{} quads. Edition years {} - {} (median {}). Imprints {} - {}.", ys.used.len(), yr(ys.min), yr(ys.max), yr(ys.median), yr(ys.imprint_min), yr(ys.imprint_max)), 9.5, false);
    if !inp.available.is_empty() {
        d.line(&format!("The catalog holds {} editions for these {} quads ({:.1} each); the newest edition of each is used.", ys.available_editions, ys.cells, ys.available_editions as f64 / ys.cells.max(1) as f64), 9.5, false);
    }
    // pie: years if few, else decades
    let slices: Vec<(String, f64, (f32, f32, f32))> = if ys.used_by_year.len() <= 10 {
        ys.used_by_year.iter().enumerate().map(|(i, (y, n))| (y.to_string(), *n as f64, PALETTE[i % PALETTE.len()])).collect()
    } else {
        ys.used_by_decade.iter().map(|(dd, n)| (format!("{dd}s"), *n as f64, decade_color(*dd))).collect()
    };
    d.gap(3.0);
    d.line(if ys.used_by_year.len() <= 10 { "Quads by edition year" } else { "Quads by edition decade" }, 10.0, true);
    let r_pie = 28.0;
    let cy = d.y - r_pie - 4.0;
    d.pie(M + r_pie + 4.0, cy, r_pie, &slices);
    d.y = cy - r_pie - 6.0;
    if let (Some(lo), Some(hi)) = (ys.min, ys.max) {
        let years: Vec<i32> = (lo..=hi).collect();
        let labels: Vec<String> = years.iter().map(|y| y.to_string()).collect();
        let vals: Vec<f64> = years.iter().map(|y| *ys.used_by_year.get(y).unwrap_or(&0) as f64).collect();
        d.bars("Quads used, by edition year", &labels, &[("quads used", PALETTE[0], vals)], 35.0);
    }
    let decades: Vec<i32> = ys.avail_by_decade.keys().chain(ys.used_by_decade.keys()).copied().collect::<BTreeSet<_>>().into_iter().collect();
    if !decades.is_empty() {
        let rows: Vec<Vec<String>> = decades
            .iter()
            .map(|x| {
                let (ed, cells) = ys.avail_by_decade.get(x).copied().unwrap_or((0, 0));
                vec![format!("{x}s"), ed.to_string(), format!("{cells} ({:.0}%)", 100.0 * cells as f64 / ys.cells.max(1) as f64), ys.used_by_decade.get(x).copied().unwrap_or(0).to_string()]
            })
            .collect();
        d.heading("Editions available vs. used, by decade");
        d.table(&["decade", "editions available", "quads with an edition in decade", "quads used"], &[25.0, 40.0, 70.0, 45.0], &rows, 8.0);
        d.line("A decade could only be its own seamless layer if every quad had an edition in it.", 7.5, false);
    }

    // ---- Page 3: map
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
        let (boxw, boxh) = (PW - 2.0 * M, 190.0f32);
        let scale = (boxw as f64 / bw).min(boxh as f64 / bh);
        let top = d.y - 4.0;
        let ox = M + (boxw - (bw * scale) as f32) / 2.0;
        let oy = top - (bh * scale) as f32;
        let tx = |lon: f64, lat: f64| -> (f32, f32) { (ox + ((lon - w) * k * scale) as f32, oy + ((lat - so) * scale) as f32) };
        for sh in &used {
            let (x0, y0) = tx(sh.bounds.west, sh.bounds.south);
            let (x1, y1) = tx(sh.bounds.east, sh.bounds.north);
            let yv = sh.date_on_map.unwrap_or(0);
            d.rect(x0, y0, x1 - x0, y1 - y0, Some(decade_color(yv / 10 * 10)), Some((1.0, 1.0, 1.0)));
            let fs = ((x1 - x0) / 5.0).clamp(6.0, 11.0);
            d.text_at(&yv.to_string(), fs, (x0 + x1) / 2.0 - fs * PT * 1.1, (y0 + y1) / 2.0, true);
            let nfs = ((x1 - x0) / 4.5).clamp(4.5, 7.0);
            let name: String = sh.map_name.chars().take(((x1 - x0) / (nfs * PT * 0.55)) as usize).collect();
            d.text_at(&name, nfs, x0 + 1.2, (y0 + y1) / 2.0 - fs * PT * 1.4, false);
        }
        for ring in &rings {
            let pts: Vec<(f32, f32)> = ring.iter().map(|&(x, y)| tx(x, y)).collect();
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
        d.line("Black outline: AOI (Census TIGER county). Labels: edition year and quad name.", 7.5, false);
    }

    // ---- Page 4: quality
    d.new_page();
    d.line("Quality: QA, colour matching, seams", 16.0, true);
    let q = &r["qa"];
    d.line(&format!("QA: {} sheets checked, {} failed, {} quarantined. Seam geometry: {} checked, {} failed.", q["sheets_checked"], q["sheets_failed"], q["quarantined"], q["seams_checked"], q["seams_failed"]), 9.0, false);
    let rgbs = |v: &Value| v.as_array().map(|a| a.iter().map(|x| format!("{:.0}", f(x))).collect::<Vec<_>>().join(",")).unwrap_or_else(|| "-".into());
    for c in r["colour"].as_array().into_iter().flatten() {
        let t = &c["target"];
        d.line(&format!("White balance / colour {}: {}/{} sheets adjusted. Target paper ({}), ink ({}), woodland ({}).", s(&c["layer"]), c["adjusted"], c["sheets"], rgbs(&t["paper"]), rgbs(&t["ink"]), rgbs(&t["tint"])), 9.0, false);
    }
    if let Some(sm) = r["seams"].as_array().filter(|a| !a.is_empty()) {
        d.heading("Seams between sheets");
        d.line("Residue = darkness of the printed neatline at the seam (0-255; below ~15 is invisible), mean and worst 256-px segment. Gap rows = rows with a transparent gap (filled).", 7.0, false);
        let rows: Vec<Vec<String>> = sm
            .iter()
            .map(|x| {
                vec![
                    format!("{} / {}", s(&x["name_a"]), s(&x["name_b"])),
                    s(&x["orient"]),
                    format!("{:.0}", f(&x["residue_before"])),
                    format!("{:.0} / {:.0}", f(&x["residue_after"]), f(&x["residue_after_max"])),
                    x["gap_rows"].to_string(),
                    if f(&x["color_step"]).is_finite() { format!("{:.1}", f(&x["color_step"])) } else { "-".into() },
                    format!("{:+.1}", f(&x["line_offset_px"])),
                    x["fixed_px"].to_string(),
                ]
            })
            .collect();
        d.table(&["seam", "dir", "residue before", "after mean/max", "gap rows", "colour step", "line offset px", "core px"], &[58.0, 9.0, 20.0, 22.0, 15.0, 18.0, 21.0, 17.0], &rows, 7.0);
    }

    // ---- Page 5: sheet table
    d.new_page();
    d.line("Quads used", 16.0, true);
    let rows: Vec<Vec<String>> = r["sheets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            vec![
                x["scan_id"].to_string(),
                s(&x["name"]),
                s(&x["state"]),
                x["year"].as_i64().map(|v| v.to_string()).unwrap_or_default(),
                x["imprint"].as_i64().map(|v| v.to_string()).unwrap_or_default(),
                format!("1:{}", x["scale"]),
                s(&x["print"]),
                s(&x["datum"]),
                format!("{}{}", x["qa"].as_str().unwrap_or("-"), if x["georef"] == "self" { " (self-georef)" } else { "" }),
            ]
        })
        .collect();
    d.table(&["scan_id", "map name", "state", "year", "imprint", "scale", "print", "datum", "QA"], &[16.0, 36.0, 18.0, 11.0, 13.0, 15.0, 18.0, 16.0, 37.0], &rows, 7.0);
    save_all(d, layout, &r)
}

pub(crate) fn save_pdf_file(d: Doc, path: &Path) -> Result<PathBuf> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension("pdf.tmp");
    d.doc.save(&mut BufWriter::new(std::fs::File::create(&tmp)?)).context("writing PDF")?;
    std::fs::rename(&tmp, path)?;
    Ok(path.to_path_buf())
}

fn save_all(d: Doc, layout: &Layout, r: &Value) -> Result<PathBuf> {
    let path = layout.report_pdf();
    save_pdf_file(d, &path)?;
    let md_path = path.with_extension("md");
    let json_path = path.with_extension("json");
    std::fs::write(&md_path, markdown(r))?;
    std::fs::write(&json_path, serde_json::to_vec_pretty(r)?)?;
    let hist = layout.report_history_dir();
    std::fs::create_dir_all(&hist)?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    for (src, ext) in [(&path, "pdf"), (&md_path, "md"), (&json_path, "json")] {
        std::fs::copy(src, hist.join(format!("report_{stamp}.{ext}")))?;
    }
    Ok(path)
}

/// Georeferencing marker of a sheet: the clip sidecar's `georef` when present, else inferred from the source URL
/// (sidecars written before the field existed).
fn georef_of(layout: &histopo_core::Layout, plan: &histopo_core::Plan, s: &histopo_core::Sheet) -> Option<&'static str> {
    let sidecar = plan.sheet_band.get(&s.scan_id).and_then(|b| read_json::<histopo_core::ClippedSheet>(&layout.clipped_meta(b, s.scan_id)).ok());
    match sidecar.and_then(|c| c.georef) {
        Some(_) => Some("self"),
        None => s.is_geopdf().then_some("self"),
    }
}

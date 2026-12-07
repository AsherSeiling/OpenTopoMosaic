//! Raster-run representation of the part of a filler sheet that is used, on a fine grid
//! (`FINE_STEP_DEG` = 1e-4 deg, ~10 m) anchored at the AOI bbox SW corner (the same origin as the
//! coarse lattice cells). Rows hold sorted, disjoint, non-adjacent inclusive runs `(i0, i1)`, so
//! shapes union/dilate cheaply and convert to DISJOINT rectangles for `FillRegion`.

use geo::Polygon;
use std::collections::{BTreeMap, BTreeSet};

/// Fine cells per lattice cell side.
pub const FINE_PER_CELL: i64 = 25;
/// Fine grid step in degrees (`LATTICE_STEP_DEG / FINE_PER_CELL`).
pub const FINE_STEP_DEG: f64 = crate::LATTICE_STEP_DEG / FINE_PER_CELL as f64;

type Runs = Vec<(i64, i64)>;

#[derive(Debug, Clone, Default)]
pub struct FillShape {
    rows: BTreeMap<i64, Runs>,
}

fn normalize(runs: &mut Runs) {
    runs.sort_unstable();
    let mut out: Runs = Vec::with_capacity(runs.len());
    for &(a, b) in runs.iter() {
        match out.last_mut() {
            Some(l) if a <= l.1 + 1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    *runs = out;
}

impl FillShape {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Lattice `cells` dilated by `margin` cells (Chebyshev), as fine runs.
    pub fn from_cells(cells: &BTreeSet<(i64, i64)>, margin: i64) -> Self {
        let mut grown: BTreeSet<(i64, i64)> = BTreeSet::new();
        for &(i, j) in cells {
            for dj in -margin..=margin {
                for di in -margin..=margin {
                    grown.insert((i + di, j + dj));
                }
            }
        }
        let mut coarse: BTreeMap<i64, Runs> = BTreeMap::new();
        for &(i, j) in &grown {
            let runs = coarse.entry(j).or_default();
            match runs.last_mut() {
                Some(last) if last.1 + 1 == i => last.1 = i,
                _ => runs.push((i, i)),
            }
        }
        let mut rows = BTreeMap::new();
        for (j, runs) in coarse {
            let fine: Runs = runs.iter().map(|&(a, b)| (a * FINE_PER_CELL, (b + 1) * FINE_PER_CELL - 1)).collect();
            for k in 0..FINE_PER_CELL {
                rows.insert(j * FINE_PER_CELL + k, fine.clone());
            }
        }
        Self { rows }
    }

    /// Fine cells whose centre lies inside `poly` (even-odd over exterior + holes).
    pub fn from_polygon(poly: &Polygon<f64>, origin: (f64, f64)) -> Self {
        let step = FINE_STEP_DEG;
        let mut edges: Vec<([f64; 2], [f64; 2])> = Vec::new();
        for ring in std::iter::once(poly.exterior()).chain(poly.interiors().iter()) {
            for w in ring.0.windows(2) {
                edges.push(([w[0].x, w[0].y], [w[1].x, w[1].y]));
            }
        }
        let (mut y0, mut y1) = (f64::INFINITY, f64::NEG_INFINITY);
        for e in &edges {
            y0 = y0.min(e.0[1]).min(e.1[1]);
            y1 = y1.max(e.0[1]).max(e.1[1]);
        }
        let mut rows = BTreeMap::new();
        if edges.is_empty() {
            return Self { rows };
        }
        let (j0, j1) = (((y0 - origin.1) / step).floor() as i64, ((y1 - origin.1) / step).ceil() as i64);
        for j in j0..=j1 {
            let y = origin.1 + (j as f64 + 0.5) * step;
            let mut xs: Vec<f64> = edges
                .iter()
                .filter(|(a, b)| (a[1] > y) != (b[1] > y))
                .map(|(a, b)| a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]))
                .collect();
            xs.sort_by(|a, b| a.total_cmp(b));
            let mut runs: Runs = Vec::new();
            for pair in xs.as_chunks::<2>().0 {
                let i0 = ((pair[0] - origin.0) / step - 0.5).ceil() as i64;
                let i1 = ((pair[1] - origin.0) / step - 0.5).floor() as i64;
                if i0 <= i1 {
                    runs.push((i0, i1));
                }
            }
            if !runs.is_empty() {
                normalize(&mut runs);
                rows.insert(j, runs);
            }
        }
        Self { rows }
    }

    /// Whether fine cell `(i, j)` is in the shape.
    pub fn contains(&self, i: i64, j: i64) -> bool {
        self.rows.get(&j).is_some_and(|runs| {
            let k = runs.partition_point(|r| r.1 < i);
            runs.get(k).is_some_and(|r| r.0 <= i)
        })
    }

    /// The cells of `self` for which `keep(i, j)` holds.
    pub fn retain(&self, keep: impl Fn(i64, i64) -> bool) -> Self {
        let mut rows = BTreeMap::new();
        for (&j, runs) in &self.rows {
            let mut out: Runs = Vec::new();
            for &(a, b) in runs {
                for i in a..=b {
                    if keep(i, j) {
                        match out.last_mut() {
                            Some(l) if l.1 + 1 == i => l.1 = i,
                            _ => out.push((i, i)),
                        }
                    }
                }
            }
            if !out.is_empty() {
                rows.insert(j, out);
            }
        }
        Self { rows }
    }

    /// Only the cells of `self` that lie BETWEEN cells of `solid`: walking at most `reach` fine cells
    /// in both opposite directions along x (or along y) hits `solid` on both sides.
    pub fn enclosed_by(&self, solid: &FillShape, reach: i64) -> Self {
        let hit = |i: i64, j: i64, di: i64, dj: i64| (1..=reach).any(|k| solid.contains(i + di * k, j + dj * k));
        self.retain(|i, j| (hit(i, j, -1, 0) && hit(i, j, 1, 0)) || (hit(i, j, 0, -1) && hit(i, j, 0, 1)))
    }

    /// Chebyshev dilation by `m` fine cells.
    pub fn dilate(&self, m: i64) -> Self {
        if m <= 0 {
            return self.clone();
        }
        let mut rows: BTreeMap<i64, Runs> = BTreeMap::new();
        for (&j, runs) in &self.rows {
            for dj in -m..=m {
                rows.entry(j + dj).or_default().extend(runs.iter().map(|&(a, b)| (a - m, b + m)));
            }
        }
        for runs in rows.values_mut() {
            normalize(runs);
        }
        Self { rows }
    }

    pub fn union(&mut self, other: &FillShape) {
        for (&j, runs) in &other.rows {
            let r = self.rows.entry(j).or_default();
            r.extend(runs.iter().copied());
            normalize(r);
        }
    }

    /// DISJOINT rectangles `[west, south, east, north]` (identical runs of consecutive rows stacked).
    pub fn to_rects(&self, origin: (f64, f64)) -> Vec<[f64; 4]> {
        let mut done: Vec<(i64, i64, i64, i64)> = Vec::new(); // i0, i1, j0, j1
        let mut open: BTreeMap<(i64, i64), (i64, i64)> = BTreeMap::new();
        let mut prev_j: Option<i64> = None;
        for (&j, runs) in &self.rows {
            let contiguous = prev_j == Some(j - 1);
            let mut next: BTreeMap<(i64, i64), (i64, i64)> = BTreeMap::new();
            for &run in runs {
                match open.remove(&run) {
                    Some((j0, _)) if contiguous => {
                        next.insert(run, (j0, j));
                    }
                    other => {
                        if let Some((j0, j1)) = other {
                            done.push((run.0, run.1, j0, j1));
                        }
                        next.insert(run, (j, j));
                    }
                }
            }
            for (run, (j0, j1)) in open {
                done.push((run.0, run.1, j0, j1));
            }
            open = next;
            prev_j = Some(j);
        }
        for (run, (j0, j1)) in open {
            done.push((run.0, run.1, j0, j1));
        }
        let s = FINE_STEP_DEG;
        let mut rects: Vec<[f64; 4]> = done
            .into_iter()
            .map(|(i0, i1, j0, j1)| [origin.0 + i0 as f64 * s, origin.1 + j0 as f64 * s, origin.0 + (i1 + 1) as f64 * s, origin.1 + (j1 + 1) as f64 * s])
            .collect();
        rects.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        rects
    }
}

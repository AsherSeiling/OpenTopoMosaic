//! True footprints: a sheet's catalog neatline lives on its own map datum's graticule (NAD27,
//! Old Hawaiian, NAD83, ...), so quads of different datums do not tile on the ground. This module
//! converts a sheet's densified neatline to NAD83 (= WGS 84 for planning, ~1 m) with the SAME
//! PROJ path `clip` uses for the cutline (`Gdal` -> `gdaltransform`, NADCON5 grids,
//! `PROJ_ONLY_BEST_DEFAULT=YES`), batched per datum and de-duplicated per (datum, bounds).

use crate::geom::{densified_ring, transform_points};
use crate::model::{Bounds, Sheet};
use crate::Gdal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

/// Vertices per neatline edge of the transformed ring (a quad edge is ~12 km; the transform is
/// smooth, 4 segments keep the polygon within centimetres of the exact curve).
pub const FOOTPRINT_EDGE_SEGMENTS: usize = 4;
/// Planning CRS (the AOI is NAD83/WGS 84).
pub const FOOTPRINT_CRS: &str = "EPSG:4269";

/// A sheet's neatline in NAD83 lon/lat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrueFootprint {
    /// Closed ring (first == last), counter-clockwise from the SW corner.
    pub ring: Vec<[f64; 2]>,
    /// Envelope of `ring`.
    pub bbox: Bounds,
    /// Mean (true - map) offset in degrees `[dlon, dlat]`: map-datum coords = true coords - shift.
    pub shift: [f64; 2],
}

impl TrueFootprint {
    /// Footprint of a sheet whose map datum is already NAD83 (or unknown): bounds as they are.
    pub fn identity(b: &Bounds) -> Self {
        Self::from_ring(b, densified_ring(b, 1))
    }
    /// The bounds rigidly translated by `shift` (tests / local approximations).
    pub fn translated(b: &Bounds, shift: [f64; 2]) -> Self {
        let ring = densified_ring(b, FOOTPRINT_EDGE_SEGMENTS).into_iter().map(|p| [p[0] + shift[0], p[1] + shift[1]]).collect();
        Self::from_ring(b, ring)
    }
    /// Footprint from the transformed densified ring of `map` (open or closed).
    pub fn from_ring(map: &Bounds, mut ring: Vec<[f64; 2]>) -> Self {
        if ring.first() != ring.last() {
            ring.push(ring[0]);
        }
        let mapring = densified_ring(map, (ring.len() - 1) / 4);
        let n = ring.len().min(mapring.len()) as f64;
        let mut sh = [0.0, 0.0];
        for (t, m) in ring.iter().zip(&mapring) {
            sh[0] += t[0] - m[0];
            sh[1] += t[1] - m[1];
        }
        let bbox = Bounds {
            west: ring.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min),
            south: ring.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min),
            east: ring.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max),
            north: ring.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max),
        };
        Self { ring, bbox, shift: [sh[0] / n, sh[1] / n] }
    }
    /// Point-in-polygon (even-odd) with an envelope pre-test.
    pub fn contains(&self, lon: f64, lat: f64) -> bool {
        if !self.bbox.contains_point(lon, lat) {
            return false;
        }
        let mut inside = false;
        for w in self.ring.windows(2) {
            let (a, b) = (w[0], w[1]);
            if (a[1] > lat) != (b[1] > lat) && lon < (b[0] - a[0]) * (lat - a[1]) / (b[1] - a[1]) + a[0] {
                inside = !inside;
            }
        }
        inside
    }
}

/// True footprints per scan id. Sheets without an entry fall back to their catalog bounds.
#[derive(Debug, Clone, Default)]
pub struct TrueFootprints {
    by_id: HashMap<u64, TrueFootprint>,
}

type RingCache = Mutex<HashMap<String, Vec<[f64; 2]>>>;

fn ring_cache() -> &'static RingCache {
    static C: OnceLock<RingCache> = OnceLock::new();
    C.get_or_init(Default::default)
}

impl TrueFootprints {
    /// Every sheet keeps its catalog bounds (no datum conversion).
    pub fn identity() -> Self {
        Self::default()
    }
    pub fn insert(&mut self, scan_id: u64, fp: TrueFootprint) {
        self.by_id.insert(scan_id, fp);
    }
    pub fn is_identity(&self) -> bool {
        self.by_id.is_empty()
    }
    /// Footprint of `s` (catalog bounds when none is known).
    pub fn get(&self, s: &Sheet) -> TrueFootprint {
        self.by_id.get(&s.scan_id).cloned().unwrap_or_else(|| TrueFootprint::identity(&s.bounds))
    }

    /// Convert `sheets` to NAD83 with ONE `gdaltransform` per distinct map datum over the unique
    /// (datum, bounds) cells; results are cached for the life of the process (re-plans are free).
    /// A datum that is NAD83 already, has no geographic EPSG, or fails to transform (missing grid:
    /// such sheets are excluded from selection anyway) keeps its catalog bounds.
    pub fn compute(gdal: &Gdal, sheets: &[Sheet]) -> Self {
        let bin = gdal.bin().map(|p| p.display().to_string()).unwrap_or_default();
        let mut todo: BTreeMap<u32, BTreeMap<String, Bounds>> = BTreeMap::new();
        let mut keyed: Vec<(u64, String, Bounds)> = Vec::new();
        {
            let cache = ring_cache().lock().unwrap_or_else(|e| e.into_inner());
            for s in sheets {
                let datum = s.catalog_datum();
                let Some(epsg) = datum.geographic_epsg() else { continue };
                if FOOTPRINT_CRS == format!("EPSG:{epsg}") {
                    continue;
                }
                let key = format!("{bin}|{epsg}|{}", s.bounds.cell_key());
                if !cache.contains_key(&key) {
                    todo.entry(epsg).or_default().insert(key.clone(), s.bounds);
                }
                keyed.push((s.scan_id, key, s.bounds));
            }
        }
        for (epsg, cells) in todo {
            let rings: Vec<(&String, Vec<[f64; 2]>)> = cells
                .iter()
                .map(|(k, b)| {
                    let mut r = densified_ring(b, FOOTPRINT_EDGE_SEGMENTS);
                    r.pop();
                    (k, r)
                })
                .collect();
            let flat: Vec<[f64; 2]> = rings.iter().flat_map(|(_, r)| r.iter().copied()).collect();
            match transform_points(gdal, &format!("EPSG:{epsg}"), FOOTPRINT_CRS, &flat) {
                Ok(out) => {
                    let mut cache = ring_cache().lock().unwrap_or_else(|e| e.into_inner());
                    let mut at = 0;
                    for (k, r) in &rings {
                        cache.insert((*k).clone(), out[at..at + r.len()].to_vec());
                        at += r.len();
                    }
                }
                Err(e) => tracing::warn!("true footprints: EPSG:{epsg} -> {FOOTPRINT_CRS} failed, catalog bounds used: {e:#}"),
            }
        }
        let cache = ring_cache().lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Self::default();
        for (id, key, b) in keyed {
            if let Some(r) = cache.get(&key) {
                out.by_id.insert(id, TrueFootprint::from_ring(&b, r.clone()));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translated_footprint_shift_and_contains() {
        let b = Bounds { west: -155.625, south: 20.0, east: -155.5, north: 20.15 };
        let f = TrueFootprint::translated(&b, [0.002, -0.001]);
        assert!((f.shift[0] - 0.002).abs() < 1e-12 && (f.shift[1] + 0.001).abs() < 1e-12);
        assert!(f.contains(-155.5 + 0.0015, 20.1));
        assert!(!f.contains(-155.5 + 0.0025, 20.1));
        assert!((f.bbox.west - (-155.623)).abs() < 1e-12);
        let id = TrueFootprint::identity(&b);
        assert_eq!(id.shift, [0.0, 0.0]);
        assert!(id.contains(-155.55, 20.05) && !id.contains(-155.4, 20.05));
    }
}

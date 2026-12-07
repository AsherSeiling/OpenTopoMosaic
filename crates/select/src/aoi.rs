//! AOI loading (cached TIGERweb county polygon).

use anyhow::{anyhow, bail, Context, Result};
use geo::{Area, BooleanOps, BoundingRect, MultiPolygon, Polygon, Rect};
use histopo_core::{Bounds, Config, Layout};

#[derive(Debug, Clone)]
pub struct Aoi {
    pub name: String,
    pub geoid: String,
    /// lon/lat, NAD83 (EPSG:4269)
    pub polygon: MultiPolygon<f64>,
    pub bbox: Bounds,
    /// Sliver-fill halo (degrees) around rectangular AOI components, see `Aoi::fill_domain`.
    pub fill_halo: f64,
}

/// Default halo for block AOIs (`scripts/blocks.py` writes `properties.block`): a block is a union of
/// 7.5' cells cut from UNTRANSFORMED catalog bounds and inset by 0.002 deg per side, so the strip
/// between two neighbouring blocks (inset 2 x 0.002 plus a datum shift of up to ~0.003 deg) lies in
/// no block AOI. The halo lets the sliver fill of each block reach across that border.
pub const BLOCK_FILL_HALO_DEG: f64 = 0.0075;

impl Aoi {
    /// Where sliver fill may place gap filler: the AOI itself, plus `fill_halo` around every
    /// axis-aligned RECTANGULAR component (block cells). Free-form components (county outlines)
    /// are not grown. Equals `polygon` when the halo is 0.
    pub fn fill_domain(&self) -> MultiPolygon<f64> {
        if self.fill_halo <= 0.0 {
            return self.polygon.clone();
        }
        let mut out = self.polygon.clone();
        for p in &self.polygon.0 {
            let Some(r) = p.bounding_rect() else { continue };
            let rect_area = r.width() * r.height();
            if p.interiors().is_empty() && (rect_area - p.unsigned_area()).abs() <= 1e-9 * rect_area.max(1e-12) {
                let h = self.fill_halo;
                let grown = Rect::new((r.min().x - h, r.min().y - h), (r.max().x + h, r.max().y + h)).to_polygon();
                out = out.union(&MultiPolygon(vec![grown]));
            }
        }
        out
    }
}

/// Use cached `layout.aoi_geojson()` if present; else fetch from TIGERweb, validate, save.
pub fn load_or_fetch(cfg: &Config, layout: &Layout) -> Result<Aoi> {
    let path = layout.aoi_geojson();
    if path.exists() {
        let s = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        return from_geojson_str(&s, &cfg.aoi.name, &cfg.aoi.geoid);
    }
    let sep = if cfg.aoi.tigerweb_url.contains('?') { '&' } else { '?' };
    let url = format!(
        "{}{}where=GEOID%3D%27{}%27&outFields=GEOID,NAME&outSR=4269&f=geojson",
        cfg.aoi.tigerweb_url, sep, cfg.aoi.geoid
    );
    let client = reqwest::blocking::Client::builder()
        .user_agent("histopo/0.1")
        .timeout(std::time::Duration::from_secs(60))
        .build()?;
    let body = client
        .get(&url)
        .send()
        .and_then(|r| r.error_for_status())
        .with_context(|| format!("fetching AOI from {}", cfg.aoi.tigerweb_url))?
        .text()?;
    let v: serde_json::Value = serde_json::from_str(&body).context("AOI response is not JSON")?;
    let n = v.get("features").and_then(|f| f.as_array()).map_or(0, |f| f.len());
    if n != 1 {
        bail!("expected exactly 1 TIGERweb feature for GEOID {}, got {n}", cfg.aoi.geoid);
    }
    let aoi = from_geojson_str(&body, &cfg.aoi.name, &cfg.aoi.geoid)?;
    std::fs::create_dir_all(layout.aoi_dir())?;
    std::fs::write(&path, &body).with_context(|| format!("writing {}", path.display()))?;
    Ok(aoi)
}

/// Parse a GeoJSON FeatureCollection/Feature/Geometry with Polygon or MultiPolygon geometry.
pub fn from_geojson_str(s: &str, name: &str, geoid: &str) -> Result<Aoi> {
    let gj: geojson::GeoJson = s.parse().context("parsing AOI GeoJSON")?;
    let mut fill_halo = 0.0f64;
    let geoms: Vec<geojson::Geometry> = match gj {
        geojson::GeoJson::FeatureCollection(fc) => {
            for f in &fc.features {
                fill_halo = fill_halo.max(halo_of(f));
            }
            fc.features.into_iter().filter_map(|f| f.geometry).collect()
        }
        geojson::GeoJson::Feature(f) => {
            fill_halo = halo_of(&f);
            f.geometry.into_iter().collect()
        }
        geojson::GeoJson::Geometry(g) => vec![g],
    };
    let mut polys: Vec<Polygon<f64>> = Vec::new();
    for g in geoms {
        let g: geo::Geometry<f64> = g.try_into().map_err(|e| anyhow!("bad geometry: {e}"))?;
        match g {
            geo::Geometry::Polygon(p) => polys.push(p),
            geo::Geometry::MultiPolygon(m) => polys.extend(m.0),
            other => bail!("AOI geometry must be Polygon or MultiPolygon, got {other:?}"),
        }
    }
    if polys.is_empty() {
        bail!("AOI GeoJSON contains no polygon geometry");
    }
    let (mut w, mut so, mut e, mut n) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in &polys {
        for c in p.exterior().coords() {
            w = w.min(c.x);
            e = e.max(c.x);
            so = so.min(c.y);
            n = n.max(c.y);
        }
    }
    Ok(Aoi {
        name: name.into(),
        geoid: geoid.into(),
        polygon: MultiPolygon::new(polys),
        bbox: Bounds { west: w, south: so, east: e, north: n },
        fill_halo,
    })
}

/// `properties.fill_halo` (degrees) if given, else `BLOCK_FILL_HALO_DEG` for a block AOI
/// (`properties.block`), else 0.
fn halo_of(f: &geojson::Feature) -> f64 {
    let Some(props) = &f.properties else { return 0.0 };
    match props.get("fill_halo").and_then(|v| v.as_f64()) {
        Some(h) => h.max(0.0),
        None if props.contains_key("block") => BLOCK_FILL_HALO_DEG,
        None => 0.0,
    }
}

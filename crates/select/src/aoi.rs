//! AOI loading (cached TIGERweb county polygon).

use anyhow::{anyhow, bail, Context, Result};
use geo::{MultiPolygon, Polygon};
use histopo_core::{Bounds, Config, Layout};

#[derive(Debug, Clone)]
pub struct Aoi {
    pub name: String,
    pub geoid: String,
    /// lon/lat, NAD83 (EPSG:4269)
    pub polygon: MultiPolygon<f64>,
    pub bbox: Bounds,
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
    let geoms: Vec<geojson::Geometry> = match gj {
        geojson::GeoJson::FeatureCollection(fc) => {
            fc.features.into_iter().filter_map(|f| f.geometry).collect()
        }
        geojson::GeoJson::Feature(f) => f.geometry.into_iter().collect(),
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
    })
}

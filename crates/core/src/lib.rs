//! Shared contract for all histopo crates: config, data model, path layout,
//! GDAL runner + PROJ preflight, reports, overrides, hashing, geometry helpers.

pub mod color;
pub mod config;
pub mod content;
pub mod distortion;
pub mod edge;
pub mod footprint;
pub mod gdal;
pub mod geom;
pub mod grid;
pub mod hash;
pub mod model;
pub mod overrides;
pub mod paths;
pub mod raster;
pub mod report;
pub mod selfgeoref;
pub mod sys;
pub mod turbojpeg;

pub use config::{BandConfig, Config, DecadePolicy, EpochConfig, EpochRule};
pub use footprint::{TrueFootprint, TrueFootprints};
pub use gdal::Gdal;
pub use model::{is_geopdf_url, Bounds, ClippedSheet, Datum, FillRegion, Plan, PlannedLayer, Sheet};
pub use overrides::Overrides;
pub use paths::Layout;
pub use report::{Quarantine, QuarantineEntry};

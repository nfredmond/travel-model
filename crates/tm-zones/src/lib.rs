//! Zones and the land-use table for a region.
//!
//! - [`zones`]: one zone per census block group with land, numbered 1 to N
//!   in GEOID order, with polygons, land area, and centroids weighted by 2020
//!   residents and LODES jobs.
//! - [`geojson`]: zone polygons and centroids for the map, with optional
//!   simplification that keeps shared edges matched ([`simplify`]).
//! - [`landuse`]: the land-use table in Travel Model One (MTC) layout, with
//!   every default and estimate returned as a [`notice::ZoneNotice`].
//! - [`output`]: `land_use.csv` as the engine reads it, and notices as JSON.
//! - [`build`]: fetches everything for a region through a
//!   [`tm_data::DataSession`] and builds both.
//!
//! Everything is deterministic: inputs are sorted by GEOID or ID, sums run in
//! that order, and output is formatted with fixed rules.

pub mod build;
pub mod error;
pub mod geojson;
pub mod geom;
pub mod landuse;
pub mod notice;
pub mod output;
pub mod sectors;
pub mod simplify;
pub mod zones;

pub use error::{Error, Result};
pub use landuse::{EnrollmentPoint, LandUseInputs, LandUseRow, LandUseTable, PopulationTotals};
pub use notice::{NoticeKind, ZoneNotice};
pub use zones::{JobsByBlock, UrbanShareBasis, Zone, ZoneSystem, build_zone_system};

/// The NCES Data Usage Agreement a user must read and accept before
/// `BuildOptions::schools.accept_nces_data_usage_agreement` is set, and
/// where NCES publishes it in full. A command line or app shows these; the
/// same text is in the notice that says private schools are missing.
pub use tm_data::schools::{NCES_DATA_USAGE_AGREEMENT, NCES_DATA_USAGE_AGREEMENT_URL};

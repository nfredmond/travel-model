//! Public data for travel models.
//!
//! This crate is the foundation of the data layer: downloading and caching,
//! a provenance ledger, vintage discovery, regions, the Census Bureau
//! sources a travel model needs, and the raw material for the road, walk,
//! bicycle, and transit networks.
//!
//! - [`session::DataSession`] holds one downloader, one cache directory
//!   (supplied by the caller), and one [`provenance::Ledger`]. Every dataset
//!   fetched or re-used is recorded with its source, vintage, retrieval time,
//!   size, SHA-256, terms, and attribution.
//! - Sources add methods to the session: [`region`] (national county list),
//!   [`tiger`] (TIGER/Line boundaries), [`lodes`] (LEHD LODES 8), [`acs`] (ACS
//!   5-year estimates from the summary file or the Census Data API), and
//!   [`pums`] (ACS PUMS), [`osm`] (OpenStreetMap ways and nodes from
//!   Geofabrik extracts, unfiltered), and [`gtfs`] (transit feeds found
//!   through the Mobility Database catalog). [`geo`] holds the buffered
//!   region test and great-circle lengths they share.
//! - [`county_change`] converts files coded with 2020 counties to the current
//!   county codes where the two differ (Connecticut), as each file is read.
//! - Files the publisher replaces under the same URL (a daily extract, an
//!   agency's latest feed) are kept as dated snapshots, so a state extract is
//!   downloaded once and an interrupted download resumes in a later run.
//! - Offline mode ([`cache::NetworkMode::Offline`]) uses only the cache and
//!   lists every missing file.
//!
//! Everything except the Census Data API path works with no key. The key, when
//! given, is held in [`secret::ApiKey`] and never appears in an error, a log
//! line from this crate, the ledger, or a cache file name.

pub mod acs;
mod archive;
pub mod cache;
pub mod county_change;
pub mod cpi;
pub mod deflate64;
pub mod error;
pub mod fetch;
pub mod gather;
pub mod geo;
pub mod gtfs;
pub mod hpms;
pub mod http;
pub mod lodes;
pub mod lodes_external;
pub mod md5;
pub mod ntd;
pub mod osm;
pub mod picker;
pub mod pl94;
pub mod provenance;
pub mod puma;
pub mod pums;
pub mod region;
pub mod schools;
pub mod secret;
pub mod session;
pub mod sha256;
mod snapshot;
pub mod tiger;
pub mod utc;
pub mod vintage;

pub use cache::NetworkMode;
pub use error::{DataError, Result};
pub use fetch::{CancelFlag, Progress};
pub use provenance::{Ledger, Notice, ProvenanceRecord};
pub use region::{CountyFips, Region, StateFips};
pub use secret::ApiKey;
pub use session::{DataSession, SessionOptions};
pub use vintage::{Vintage, YearChoice};

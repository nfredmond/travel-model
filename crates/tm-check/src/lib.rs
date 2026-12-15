//! The reality check: model results beside public observed data.
//!
//! The app's demand model borrows MTC Travel Model One's coefficients whole,
//! so its results for any region outside the San Francisco Bay Area are
//! uncalibrated. This crate shows the planner how far the model is from what
//! public data observe, with the published guideline ranges beside each
//! measure and no pass or fail badge (plan, "Coefficients: borrow one model
//! whole, label it, and show the gap").
//!
//! Inputs are plain types the run crate fills ([`model`]): the engine's
//! final tables, a zone-to-zone time and distance matrix, the zone to block
//! group crosswalk, and daily link volumes with geometry
//! ([`traffic::ModelLink`], or [`traffic::links_from_roadnet`]). Observed
//! data come from `tm-data`.
//!
//! | Comparison | Function | Observed data |
//! |---|---|---|
//! | Vehicles available per household, region and tract | [`vehicles::vehicles_available`] | ACS B25044 |
//! | Commute mode | [`commute::commute_mode`] | ACS B08301 |
//! | Commute travel time | [`commute::commute_time`] | ACS B08303, B08013 |
//! | Commute distance | [`flows::commute_distance`] | LODES origin-destination |
//! | Home-to-work flows, with flows leaving and entering the region | [`flows::home_to_work_flows`] | LODES, including other states' aux files |
//! | Daily traffic volumes | [`traffic::traffic_volumes`] | FHWA HPMS AADT |
//! | Transit trips | [`transit::transit_boardings`] | FTA NTD |
//!
//! Each returns a [`report::Comparison`]: tables with typed cells, summary
//! sentences, notes on definitions, sources, and [`guidelines::Guideline`]s
//! with document, table, and page. [`unobserved::unobserved`] lists what no
//! public source observes. Results are deterministic: maps are ordered and
//! sums run in a fixed order.
//!
//! [`check::reality_check`] runs all of them in one call and returns a
//! [`check::RealityCheck`] that serializes to JSON for the app; its module
//! notes list every input and where a run folder holds it.

pub mod acs;
pub mod check;
pub mod commute;
pub mod flows;
pub mod guidelines;
pub mod model;
pub mod report;
pub mod traffic;
pub mod transit;
pub mod unobserved;
pub mod vehicles;

pub use check::{
    AdjustmentNote, RealityCheck, RealityCheckInputs, TrafficCoverage, apply_coverage,
    mark_targets, reality_check,
};
pub use model::{CheckError, ModelRun, ZoneCrosswalk, ZoneMatrix};
pub use report::{Cell, Comparison, Table, UNCALIBRATED_LABEL, Unit};

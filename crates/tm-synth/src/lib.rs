//! Synthetic population for a region of whole US counties, from public
//! data only. Zones are census block groups; tract zones are not supported
//! yet.
//!
//! The method is PopulationSim's (ActivitySim/populationsim 0.10.0,
//! BSD-3-Clause), rewritten in Rust; no PopulationSim code is copied:
//!
//! - **Seed** ([`seed`]): ACS PUMS five-year households, and people in
//!   noninstitutional group quarters as one-person units, coded the way MTC's
//!   Travel Model One population synthesis codes them ([`recode`]).
//! - **Controls** ([`controls`]): ACS five-year tables by block group
//!   (households, every size class from 1 to 7 or more, type, income,
//!   persons by age), workers per household by tract where the ACS has no
//!   block-group estimates, and 2020 Census group quarters by type. The
//!   household size table and the population table are made to agree
//!   before balancing ([`Reconcile`]).
//! - **Balancing** ([`balance`]): list balancing with control relaxation,
//!   at the PUMA, tract, and block-group levels.
//! - **Integerizing** ([`integerize`]): a seeded, deterministic rounding
//!   with exact zone totals, in place of PopulationSim's linear program.
//! - **Drawing and reports** ([`synth`], [`fit`]): household and person
//!   tables in MTC coding, per-zone totals for the land-use table, and a
//!   fit report for every control.
//! - **Inputs and files** ([`data`], [`output`]): fetching through
//!   `tm_data::DataSession`, and CSV files the model reads.
//!
//! Results depend only on the inputs and the seed: every sum runs in a
//! fixed order, no hash-map order reaches a result, and each zone draws from
//! its own random stream. The inputs include the zone list: zones that share
//! a PUMA are fitted together, so a zone's households change when zones of
//! its PUMA are added or removed.
//!
//! Person IDs start after the last household ID, so the two never overlap.

pub mod balance;
pub mod controls;
pub mod data;
pub mod error;
pub mod fit;
pub mod integerize;
pub mod output;
pub mod recode;
pub mod seed;
pub mod synth;

pub use controls::{ControlSpec, Controls, Level, Reconcile};
pub use data::{PrepareOptions, Prepared, prepare, run};
pub use error::{Result, SynthError};
pub use fit::{ControlFit, FitReport};
pub use output::{CsvOptions, write_all};
pub use seed::Seed;
pub use synth::{SynthHousehold, SynthOptions, SynthPerson, Synthesis, ZoneTotals, synthesize};

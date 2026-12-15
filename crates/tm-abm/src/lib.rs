//! The activity-based demand engine: model packs, configuration, skims,
//! input tables, and the model steps, run as ActivitySim 1.6.0 runs them.
//!
//! Inputs:
//! - [`pack`]: a donor model's unmodified config folder and its manifest,
//!   with optional config folders a run may search first (the
//!   work-from-home and telecommute-frequency options).
//! - [`config`]: settings with inheritance, model settings, spec,
//!   coefficient, and template files, and the float32 coefficient matrix.
//! - [`los`]: the skim store and time periods.
//! - [`inputs`]: the tables named in `input_table_list`.
//!
//! Running a model:
//! - [`pipeline`]: the run state (tables, random streams, settings) and the
//!   step runner.
//! - [`host`]: what model expressions can see, bound to the run state.
//! - [`steps`]: the model steps.
//! - [`location`]: school and workplace location choice.
//! - [`size_terms`]: destination size terms.
//!
//! Supporting modules: [`yaml`] (PyYAML's YAML 1.1 typing), [`pandas_csv`]
//! (pandas' CSV parser rules), and [`coef_expr`] (arithmetic in coefficient
//! cells).

pub mod coef_expr;
pub mod config;
pub mod destination;
pub mod eet;
mod error;
pub mod host;
pub mod input_checker;
pub mod inputs;
pub mod interaction_simulate;
pub mod location;
pub mod los;
pub mod mode;
pub mod pack;
pub mod pandas_csv;
pub mod pipeline;
pub mod scheduling;
pub mod size_terms;
pub mod steps;
pub mod summarize;
pub mod tours;
pub mod trips;
pub mod yaml;

pub use error::{Error, Result};

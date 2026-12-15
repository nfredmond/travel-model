//! School and workplace location choice, and the destination-choice
//! machinery later destination steps share.
//!
//! ActivitySim 1.6.0 `abm/models/location_choice.py` runs each location
//! model in three parts per segment (`school_location`: university,
//! highschool, gradeschool; `workplace_location`: four income segments):
//!
//! 1. **Sample** ([`sample::interaction_sample`]): utilities of every zone
//!    with a positive size term from the sample spec, probabilities, and
//!    `SAMPLE_SIZE` inverse-CDF draws per chooser (clamped to the number of
//!    zones), collapsed to distinct zones with pick counts; with explicit
//!    error terms, Poisson sampling instead (one draw per zone, keyed to the
//!    zone's place among all zones, pick count 1).
//! 2. **Logsums** ([`logsums::compute_location_choice_logsums`]): for every
//!    sampled (person, zone), the tour mode choice preprocessor (which makes
//!    six lognormal draws per person) and the nested logit logsum of the
//!    tour mode choice spec for the segment's tour purpose.
//! 3. **Choice** ([`sample_simulate::interaction_sample_simulate`]): the
//!    full spec, including the logsum and the sampling correction factor
//!    `log(pick_count / prob)`, over the sampled zones, and one draw per
//!    chooser (with explicit error terms, a Gumbel draw per zone ID).
//!
//! [`location_choice::iterate_location_choice`] wraps the three parts in
//! the shadow-pricing loop (one pass when shadow pricing is off; with it on,
//! passes repeat with adjusted shadow prices until the modeled size fits
//! the size table or the iterations run out), writes the choices and
//! logsums to persons, the shadow price and modeled size tables, and runs
//! the model's `annotate_*` specs.
//!
//! Modules:
//!
//! - [`frames`], the chooser-by-alternative tables and column pruning.
//! - [`sample`], `interaction_sample` and `eval_interaction_utilities`.
//! - [`logsums`], mode choice logsums for sampled destinations.
//! - [`sample_simulate`], `interaction_sample_simulate`.
//! - [`shadow_pricing`], the shadow price calculator (ctramp, daysim, and
//!   simulation methods, saved prices) and the per-iteration report.
//! - [`location_choice`], the two steps.

pub mod frames;
pub mod location_choice;
pub mod logsums;
pub mod sample;
pub mod sample_simulate;
pub mod shadow_pricing;

pub use location_choice::{school_location, workplace_location};

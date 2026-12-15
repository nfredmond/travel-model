//! Tour creation shared by every tour frequency step.
//!
//! ActivitySim 1.6.0 builds the tours table in pieces: mandatory tours at
//! `mandatory_tour_frequency`, joint tours at `joint_tour_frequency`,
//! non-mandatory tours at `non_mandatory_tour_frequency`, and at-work
//! subtours at `atwork_subtour_frequency`. Each step turns its choices into
//! tour rows with the same helpers and appends them to the tours table.
//!
//! - [`canonical_ids`], the tour, trip, and participant ID spaces
//!   (`abm/models/util/canonical_ids.py`). Tour IDs feed the random seeds of
//!   the `tours` channel.
//! - [`frequency`], tour rows from frequency choices
//!   (`abm/models/util/tour_frequency.py`).
//! - [`table`], the pandas merges, reindexing, categorical casts, and
//!   `State.extend_table` that append tours with pandas' dtype rules.
//!
//! What a later tour frequency step adds: read its alternatives with
//! [`frequency::FrequencyAlts::read`], turn its choices into rows with the
//! matching `process_*` function (which also assigns stable tour IDs), cast
//! `tour_type` to its categorical, append with [`table::extend_table`], and
//! extend the `tours` random channel with the new rows
//! ([`crate::pipeline::Pipeline::add_channel`]).

pub mod canonical_ids;
pub mod frequency;
pub mod table;

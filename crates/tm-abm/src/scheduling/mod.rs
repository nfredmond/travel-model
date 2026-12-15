//! Tour scheduling shared by every scheduling step.
//!
//! ActivitySim 1.6.0 schedules mandatory, joint, non-mandatory, and at-work
//! tours with one engine (`abm/models/util/vectorize_tour_scheduling.py`
//! and `tour_scheduling.py`). Each tour chooses a departure and arrival hour
//! (a "tdd" alternative from `tour_departure_and_duration_alternatives.csv`)
//! among those that still fit the person's day, tours are scheduled one tour
//! number at a time, and each choice is written into the person time
//! windows before the next tour number is scheduled.
//!
//! - [`settings`], `TourSchedulingSettings`.
//! - [`timetable`], the `person_windows` table, the tdd alternatives and
//!   representative segments, and the nonce timetables of joint tours and
//!   subtours. The time-window engine itself is `tm_timetable`.
//! - [`expressions`], the `tt.*` methods and the overlap helpers as spec
//!   expressions call them through [`crate::host::ModelHost`].
//! - [`logsums`], mode choice logsums by time of day.
//! - [`vectorize`], the scheduling loop and its joint tour and subtour
//!   variants.
//! - [`tour_scheduling`], `run_tour_scheduling`, shared by mandatory and
//!   non-mandatory scheduling.
//!
//! What the later scheduling steps use:
//!
//! - `non_mandatory_tour_scheduling`: [`tour_scheduling::run_tour_scheduling`]
//!   with no segment column (an unsegmented spec, no logsums), then
//!   `assign_in_place` of the choices into the tours table.
//! - `joint_tour_scheduling`: load the persons timetable with
//!   [`timetable::person_timetable`], call
//!   [`vectorize::vectorize_joint_tour_scheduling`] with the joint tours and
//!   participants, and write the timetable back with
//!   [`timetable::replace_table`].
//! - `atwork_subtour_scheduling`: [`vectorize::vectorize_subtour_scheduling`]
//!   with the parent tours' IDs and chosen tdds; no persons timetable update.
//! - Tour frequency steps whose preprocessors call the overlap helpers set
//!   the persons timetable with [`crate::pipeline::Pipeline::set_timetable`]
//!   (or [`timetable::with_timetable`]) and bind the helpers with
//!   [`expressions::overlap_locals`].

pub mod expressions;
pub mod logsums;
pub mod settings;
pub mod timetable;
pub mod tour_scheduling;
pub mod vectorize;

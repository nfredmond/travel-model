//! Tour destination choice (`abm/models/util/tour_destination.py`), shared
//! by joint, non-mandatory, and at-work subtour destination.
//!
//! Tours choose their destination zone in the same three phases school and
//! workplace location use, segment by segment (`SEGMENTS`, selected by
//! `CHOOSER_SEGMENT_COLUMN_NAME`, usually `tour_type`):
//!
//! 1. **Sample** ([`tour_destination::run_destination_sample`]): the tours
//!    of the segment, merged with their person's `persons_merged` row, meet
//!    every zone whose segment size term is positive
//!    ([`crate::size_terms::SizeTermCalculator`]); the sample spec gives
//!    utilities and [`crate::location::sample::interaction_sample`] draws
//!    `SAMPLE_SIZE` zones per tour from the tours channel.
//! 2. **Logsums** ([`tour_destination::run_destination_logsums`]): each
//!    sampled (tour, zone) row, merged with the person, gets the tour mode
//!    choice logsum for the segment's purpose
//!    ([`crate::location::logsums::compute_location_choice_logsums`]), which
//!    makes the preprocessor's lognormal draws once per tour.
//! 3. **Choice** ([`tour_destination::run_destination_simulate`]): the
//!    sampled zones get their size term back, and
//!    [`crate::location::sample_simulate::interaction_sample_simulate`]
//!    chooses one per tour with the full spec.
//!
//! [`tour_destination::run_tour_destination`] runs the phases for every
//! segment and concatenates the choices in segment order;
//! [`tour_destination::assign_tour_destinations`] writes `destination` and
//! the logsum column into the tours table as the steps do.
//!
//! What later steps add:
//!
//! - `atwork_subtour_destination` (`abm/models/atwork_subtour_destination.py`)
//!   calls [`tour_destination::run_tour_destination`] with the subtours, a
//!   `persons_merged` whose `CHOOSER_ORIG_COL_NAME` is the parent work
//!   tour's destination (`workplace_zone_id`), and the `atwork` size term
//!   selector; it has one segment and no segment column. Its writes go
//!   through [`tour_destination::assign_tour_destinations`] too.
//! - Trip destination (`abm/models/trip_destination.py`) does not use these
//!   phases: it samples per trip with its own spec, its own logsums
//!   (`compute_ood_logsums`), and size terms looked up per row through a
//!   [`crate::size_terms::DataFrameMatrix`] bound as `size_terms` with
//!   [`crate::host::ModelHost::bind_size_terms`]. It can reuse
//!   [`crate::size_terms::SizeTermCalculator`] (selector `trip`) and the
//!   samplers.

pub mod tour_destination;

pub use tour_destination::{
    DestinationChoices, TourDestinationModel, assign_tour_destinations, run_tour_destination,
};

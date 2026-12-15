//! `atwork_subtour_destination` (`abm/models/atwork_subtour_destination.py`).

use crate::destination::tour_destination::tour_destination_step;
use crate::error::Result;
use crate::pipeline::Pipeline;

/// `atwork_subtour_destination` (`atwork_subtour_destination.py:18-130`),
/// without estimation or saved sample tables.
///
/// At-work subtours (`tour_category == "atwork"`, `:52`) choose a
/// destination zone with the shared tour destination engine
/// ([`crate::destination`]). The settings give one segment (`atwork`), the
/// `atwork` size term selector, and `workplace_zone_id` as the chooser's
/// origin (`CHOOSER_ORIG_COL_NAME`; `config.future_component_settings`
/// supplies the same three values when a file omits them, `:34-41`), so the
/// sample, the logsums (`IN_PERIOD` and `OUT_PERIOD` 14), and the choice
/// start from each person's workplace. `destination` and
/// `destination_logsum` are written into the tours table with
/// `assign_in_place` (`:91-106`), and the settings' `annotate_*` specs run
/// with no locals (`:124-130`). Unlike non-mandatory destination, no check
/// that every tour has a destination follows. No subtours means no change
/// (`tracing.no_results`, `:54-57`).
pub fn atwork_subtour_destination(p: &mut Pipeline) -> Result<()> {
    tour_destination_step(
        p,
        "atwork_subtour_destination.yaml",
        "atwork",
        false,
        "atwork_subtour_destination",
    )
}

//! `non_mandatory_tour_destination` (`abm/models/non_mandatory_destination.py`).

use crate::destination::tour_destination::tour_destination_step;
use crate::error::Result;
use crate::pipeline::Pipeline;

/// `non_mandatory_tour_destination` (`non_mandatory_destination.py:17-153`),
/// without estimation or saved sample tables. With school escorting, pure
/// escort tours keep their destination (`:54-62`, `:104-108`).
///
/// Non-mandatory tours (`tour_category == "non_mandatory"`, `:50`) choose a
/// destination zone by tour type with the shared tour destination engine
/// ([`crate::destination`]); `destination` and `destination_logsum` are
/// written into the tours table (`:102-124`), every tour must then have a
/// destination (`:126-128`), and the settings' `annotate_*` specs run with
/// no locals (`:147-153`).
pub fn non_mandatory_tour_destination(p: &mut Pipeline) -> Result<()> {
    tour_destination_step(
        p,
        "non_mandatory_tour_destination.yaml",
        "non_mandatory",
        true,
        "non_mandatory_tour_destination",
    )
}

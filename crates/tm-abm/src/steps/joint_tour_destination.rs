//! `joint_tour_destination` (`abm/models/joint_tour_destination.py`).

use crate::destination::tour_destination::tour_destination_step;
use crate::error::Result;
use crate::pipeline::Pipeline;

/// `joint_tour_destination` (`joint_tour_destination.py:18-124`), without
/// estimation or saved sample tables.
///
/// Joint tours (`tour_category == "joint"`, `:50`) choose a destination
/// zone by tour type with the shared tour destination engine
/// ([`crate::destination`]). The settings include
/// `non_mandatory_tour_destination.yaml`, so the specs, segments, and size
/// terms are the non-mandatory ones; the chooser of each joint tour is its
/// point person, whose `persons_merged` row the sample, logsums, and choice
/// see (the logsums see no tour columns, so they are computed as for an
/// individual tour of one person). `destination` and `destination_logsum`
/// are written into the tours table (`:89-106`; upstream adds the table
/// between the two writes, but both land in the same frame), and the
/// settings' `annotate_*` specs run with no locals (`:118-124`).
pub fn joint_tour_destination(p: &mut Pipeline) -> Result<()> {
    tour_destination_step(
        p,
        "joint_tour_destination.yaml",
        "joint",
        false,
        "joint_tour_destination",
    )
}

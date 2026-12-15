//! `non_mandatory_tour_scheduling` (`abm/models/non_mandatory_scheduling.py`).

use tm_expr::value::Frame;

use crate::config::Preprocessor;
use crate::error::Result;
use crate::pipeline::Pipeline;
use crate::scheduling::settings::TourSchedulingSettings;
use crate::scheduling::tour_scheduling::run_tour_scheduling;
use crate::steps::expressions::{annotate_tables, assign_in_place};
use crate::steps::tables::persons_merged;
use crate::tours::table::labels;

/// `non_mandatory_tour_scheduling` (`non_mandatory_scheduling.py:19-90`),
/// without estimation.
///
/// Non-mandatory tours (`:40`) are scheduled with one unsegmented spec and
/// no logsums (`tour_segment_col = None`, `:47`): the preprocessor
/// annotates the tours with `tt` and the constants, tours are scheduled one
/// tour number at a time against the person time windows, which are
/// written back to `person_windows` ([`run_tour_scheduling`]). The chosen
/// `tdd`, `start`, `end`, and `duration` are merged into the tours table
/// (`assign_in_place`, `:59-62`), and the settings' `annotate_*` specs run
/// with no locals (`:84-90`). No non-mandatory tours means no change.
pub fn non_mandatory_tour_scheduling(p: &mut Pipeline) -> Result<()> {
    let model_name = "non_mandatory_tour_scheduling";
    let trace_label = model_name;
    let model = TourSchedulingSettings::read(p, &format!("{model_name}.yaml"))?;

    let mut tours = p.dataframe("tours")?;
    let persons_merged = persons_merged(p)?;

    // non_mandatory_scheduling.py:40
    let category = labels(tours.column("tour_category")?, "tour_category")?;
    let rows: Vec<usize> = (0..tours.len())
        .filter(|&i| category[i].as_deref() == Some("non_mandatory"))
        .collect();
    // non_mandatory_scheduling.py:43-45
    if rows.is_empty() {
        return Ok(());
    }
    let mut non_mandatory_tours = tours.take(&rows);

    // non_mandatory_scheduling.py:49-57
    let choices = run_tour_scheduling(
        p,
        &model,
        &mut non_mandatory_tours,
        &persons_merged,
        None,
        trace_label,
    )?;

    // non_mandatory_scheduling.py:59-62
    assign_in_place(&mut tours, &Frame::from_table(&choices))?;
    p.add_table(tours)?;

    // non_mandatory_scheduling.py:84-90
    let annotate = model.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &[])
}

//! `mandatory_tour_scheduling` (`abm/models/mandatory_scheduling.py`).

use tm_core::table::{Column, Table};
use tm_expr::value::Frame;

use crate::config::Preprocessor;
use crate::error::{Result, bail};
use crate::pipeline::Pipeline;
use crate::scheduling::settings::TourSchedulingSettings;
use crate::scheduling::tour_scheduling::run_tour_scheduling;
use crate::steps::expressions::{annotate_tables, assign_in_place};
use crate::steps::tables::persons_merged;
use crate::tours::table::{labels, reindex_column};

/// The segment column the step adds (`mandatory_scheduling.py:54`).
pub const TOUR_SEGMENT_COL: &str = "mandatory_tour_seg";

/// `mandatory_tour_scheduling` (`mandatory_scheduling.py:20-104`), without
/// estimation.
///
/// Mandatory tours are segmented by primary purpose: school tours of
/// university students form the `univ` segment, the rest keep their tour
/// type (`:54-61`), so logsums use the work, school, or university
/// coefficients while work and school tours keep their own specs. The tours
/// are scheduled ([`run_tour_scheduling`], which also writes
/// `person_windows`), the chosen `tdd`, `start`, `end`, and `duration` are
/// merged into the tours table (`assign_in_place`, `:73-76`), and the
/// settings' `annotate_*` specs run with no locals (`:98-104`).
pub fn mandatory_tour_scheduling(p: &mut Pipeline) -> Result<()> {
    let model_name = "mandatory_tour_scheduling";
    let trace_label = model_name;
    let model = TourSchedulingSettings::read(p, &format!("{model_name}.yaml"))?;

    let mut tours = p.dataframe("tours")?;
    let persons_merged = persons_merged(p)?;

    let Some(mut mandatory_tours) = mandatory_tours_with_segments(&tours, &persons_merged)? else {
        // mandatory_scheduling.py:43-45
        return Ok(());
    };

    // mandatory_scheduling.py:63-71
    let choices = run_tour_scheduling(
        p,
        &model,
        &mut mandatory_tours,
        &persons_merged,
        Some(TOUR_SEGMENT_COL),
        trace_label,
    )?;

    // mandatory_scheduling.py:73-76
    assign_in_place(&mut tours, &Frame::from_table(&choices))?;
    p.add_table(tours)?;

    // mandatory_scheduling.py:98-104
    let annotate = model.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &[])
}

/// The mandatory tours with their scheduling segment in
/// `mandatory_tour_seg` (`mandatory_scheduling.py:40-61`): the tour type,
/// except `univ` for the school tours of university students. `None` when
/// there are no mandatory tours.
pub fn mandatory_tours_with_segments(
    tours: &Table,
    persons_merged: &Table,
) -> Result<Option<Table>> {
    // mandatory_scheduling.py:40
    let category = labels(tours.column("tour_category")?, "tour_category")?;
    let rows: Vec<usize> = (0..tours.len())
        .filter(|&i| category[i].as_deref() == Some("mandatory"))
        .collect();
    // mandatory_scheduling.py:43-45
    if rows.is_empty() {
        return Ok(None);
    }
    let mut mandatory_tours = tours.take(&rows);

    // mandatory_scheduling.py:55-61
    if mandatory_tours.has(TOUR_SEGMENT_COL) {
        bail!("tours already have a '{TOUR_SEGMENT_COL}' column");
    }
    let Some(person_id) = mandatory_tours.column("person_id")?.to_i64() else {
        bail!("tours.person_id is not an integer column");
    };
    let is_university = match reindex_column(persons_merged, "is_university", &person_id)? {
        Column::Bool(v) => v,
        other => bail!("persons.is_university is {}, not bool", other.dtype()),
    };
    let tour_type_col = mandatory_tours.column("tour_type")?.clone();
    let tour_type = labels(&tour_type_col, "tour_type")?;
    let segment = match &tour_type_col {
        // Categorical.where(cond, "univ") stays categorical when "univ" is a
        // category; the values are what segmentation reads.
        Column::Cat {
            codes,
            categories,
            ordered,
        } => {
            let Some(univ) = categories.iter().position(|c| c == "univ") else {
                bail!("tour_type categories lack 'univ' (pandas raises on setting a new category)");
            };
            Column::Cat {
                codes: (0..codes.len())
                    .map(|i| {
                        let univ_tour =
                            tour_type[i].as_deref() == Some("school") && is_university[i];
                        if univ_tour { univ as i32 } else { codes[i] }
                    })
                    .collect(),
                categories: categories.clone(),
                ordered: *ordered,
            }
        }
        _ => Column::Str(
            (0..tour_type.len())
                .map(|i| {
                    let univ_tour = tour_type[i].as_deref() == Some("school") && is_university[i];
                    if univ_tour {
                        Some("univ".to_string())
                    } else {
                        tour_type[i].clone()
                    }
                })
                .collect(),
        ),
    };
    mandatory_tours.set(TOUR_SEGMENT_COL, segment)?;
    Ok(Some(mandatory_tours))
}

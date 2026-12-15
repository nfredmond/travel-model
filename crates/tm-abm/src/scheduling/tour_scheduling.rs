//! `run_tour_scheduling` (`abm/models/util/tour_scheduling.py:121-282`):
//! the part of mandatory and non-mandatory tour scheduling that is the same
//! for both.

use tm_core::table::{Column, Table};
use tm_expr::Value;

use crate::config::CoefficientMatrix;
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::scheduling::expressions::tt_local;
use crate::scheduling::settings::TourSchedulingSettings;
use crate::scheduling::timetable::{
    person_timetable, replace_table, tdd_alts, tdd_alts_frame, with_timetable,
};
use crate::scheduling::vectorize::{
    TDD_CHOICE_COLUMN, TourSegment, TourSegments, vectorize_tour_scheduling,
};
use crate::steps::expressions::annotate_preprocessor;

/// A spec with its coefficients, as `eval_coefficients` returns it.
fn spec_with_coefficients(
    p: &Pipeline,
    spec: &str,
    coefficients: Option<&str>,
    what: &str,
) -> Result<CoefficientMatrix> {
    let Some(coef) = coefficients else {
        bail!("{what}: COEFFICIENTS is required");
    };
    let s = p.config().spec(spec)?;
    let c = p.config().coefficients(coef)?;
    p.config().coefficient_matrix(&s, &c)
}

/// The specs by tour segment (`tour_scheduling.py:153-228`).
pub fn load_tour_segments(p: &Pipeline, model: &TourSchedulingSettings) -> Result<TourSegments> {
    if !model.tour_spec_segments.is_empty() {
        let mut specs: Vec<(String, CoefficientMatrix)> = Vec::new();
        for seg in &model.spec_segments {
            let what = format!("{} SPEC_SEGMENTS.{}", model.file, seg.name);
            specs.push((
                seg.name.clone(),
                spec_with_coefficients(p, &seg.spec, seg.coefficients.as_deref(), &what)?,
            ));
        }
        let mut segments = Vec::new();
        for (tour_segment, spec_segment) in &model.tour_spec_segments {
            let Some((_, spec)) = specs.iter().find(|(n, _)| n == spec_segment) else {
                bail!(
                    "{}: TOUR_SPEC_SEGMENTS names spec segment '{spec_segment}', which SPEC_SEGMENTS lacks",
                    model.file
                );
            };
            segments.push(TourSegment {
                name: tour_segment.clone(),
                spec_segment_name: spec_segment.clone(),
                spec: spec.clone(),
            });
        }
        Ok(TourSegments::Segmented(segments))
    } else {
        // tour_scheduling.py:202-205
        if !model.spec_segments.is_empty() {
            bail!(
                "{}: SPEC_SEGMENTS should be omitted without TOUR_SPEC_SEGMENTS",
                model.file
            );
        }
        let Some(spec) = &model.spec else {
            bail!("{}: SPEC is required for an unsegmented model", model.file);
        };
        Ok(TourSegments::Unsegmented(spec_with_coefficients(
            p,
            spec,
            model.coefficients.as_deref(),
            &model.file,
        )?))
    }
}

/// `run_tour_scheduling(state, model_settings, chooser_tours, persons_merged,
/// tdd_alts, tour_segment_col, trace_label)` without estimation.
///
/// Builds the persons timetable from `person_windows`, runs the settings'
/// `preprocessor` over `chooser_tours` with `tt` and the constants
/// (`:135-149`), schedules the tours ([`vectorize_tour_scheduling`]),
/// writes the timetable back to `person_windows` (`:274`), and returns the
/// choices as a table indexed by tour ID (in scheduling order) with `tdd`
/// and the chosen alternative's columns (`pd.merge(..., tdd_alts, ...)`,
/// `:278-280`).
pub fn run_tour_scheduling(
    p: &mut Pipeline,
    model: &TourSchedulingSettings,
    chooser_tours: &mut Table,
    persons_merged: &Table,
    tour_segment_col: Option<&str>,
    trace_label: &str,
) -> Result<Table> {
    let alts = tdd_alts(p)?;
    let (timetable, windows_index) = person_timetable(p, &alts)?;
    let segments = load_tour_segments(p, model)?;
    // tour_scheduling.py:196-198
    let tour_segment_col = match (&segments, tour_segment_col) {
        (TourSegments::Segmented(_), None) => Some("tour_type"),
        (TourSegments::Unsegmented(_), Some(_)) => {
            bail!("{trace_label}: an unsegmented spec takes no tour segment column")
        }
        (_, c) => c,
    };
    let mut alts_frame = tdd_alts_frame(&alts);
    let (choices, timetable) = with_timetable(p, timetable, |p| {
        // tour_scheduling.py:138-149
        let mut locals: Vec<(String, Value)> = vec![tt_local()];
        locals.extend(mapping_names(&model.constants));
        annotate_preprocessor(p, chooser_tours, model.preprocessor.as_ref(), &locals)?;
        vectorize_tour_scheduling(
            p,
            chooser_tours,
            persons_merged,
            &mut alts_frame,
            &segments,
            tour_segment_col,
            model,
            trace_label,
        )
    })?;
    // tour_scheduling.py:274
    replace_table(p, &timetable, &windows_index)?;

    // tour_scheduling.py:278-280
    let index_name = chooser_tours.index_name().to_string();
    let mut out = Table::new("choices", &index_name, choices.tour_ids.clone());
    let n_alts = alts.len() as i64;
    let mut rows = Vec::with_capacity(choices.len());
    for &t in &choices.tdds {
        if !(0..n_alts).contains(&t) {
            bail!("chosen tdd {t} is not an alternative");
        }
        rows.push(t as usize);
    }
    out.set(TDD_CHOICE_COLUMN, Column::I64(choices.tdds.clone()))?;
    out.set(
        "start",
        Column::I8(rows.iter().map(|&r| alts.start[r]).collect()),
    )?;
    out.set(
        "end",
        Column::I8(rows.iter().map(|&r| alts.end[r]).collect()),
    )?;
    out.set(
        "duration",
        Column::I8(rows.iter().map(|&r| alts.duration[r]).collect()),
    )?;
    Ok(out)
}

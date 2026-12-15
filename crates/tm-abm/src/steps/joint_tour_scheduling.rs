//! `joint_tour_scheduling` (`abm/models/joint_tour_scheduling.py`).

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{CoefficientMatrix, Preprocessor};
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::scheduling::expressions::TT;
use crate::scheduling::settings::TourSchedulingSettings;
use crate::scheduling::timetable::{
    person_timetable, replace_table, tdd_alts, tdd_alts_frame, with_timetable,
};
use crate::scheduling::vectorize::{TDD_CHOICE_COLUMN, vectorize_joint_tour_scheduling};
use crate::steps::expressions::{annotate_preprocessor, annotate_tables, assign_in_place};
use crate::steps::joint_tour_frequency::{int_values, joint_tour_rows};
use crate::steps::tables::persons_merged;

/// `joint_tour_scheduling` (`joint_tour_scheduling.py:29-167`), without
/// estimation.
///
/// The joint tours are annotated by the preprocessor with the persons
/// timetable bound as `timetable` (`:73-87`), then scheduled one tour number
/// at a time so each tour fits every participant's window
/// ([`vectorize_joint_tour_scheduling`], `:103-116`). The persons timetable
/// is written back to `person_windows` (`:140`) and the chosen `tdd`,
/// `start`, `end`, and `duration` are merged into the tours table
/// (`:144-151`).
pub fn joint_tour_scheduling(p: &mut Pipeline) -> Result<()> {
    let trace_label = "joint_tour_scheduling";
    let model = TourSchedulingSettings::read(p, "joint_tour_scheduling.yaml")?;

    let mut tours = p.dataframe("tours")?;
    let joint_rows = joint_tour_rows(&tours)?;
    // joint_tour_scheduling.py:53-55
    if joint_rows.is_empty() {
        return Ok(());
    }
    let mut joint_tours = tours.take(&joint_rows);

    // joint_tour_scheduling.py:58
    let participants = p.dataframe("joint_tour_participants")?;

    // joint_tour_scheduling.py:66
    let pm = persons_merged(p)?;
    let n_joint = int_values(&pm, "num_hh_joint_tours")?;
    let keep: Vec<usize> = (0..pm.len()).filter(|&i| n_joint[i] > 0).collect();
    let pm = pm.take(&keep);

    // joint_tour_scheduling.py:73-87: `timetable` is the persons timetable,
    // whose methods resolve as `tt`'s do.
    let constants: Vec<(String, Value)> = mapping_names(&model.constants).into_iter().collect();
    let mut locals_d: Vec<(String, Value)> =
        vec![("timetable".to_string(), Value::Host(Rc::from(TT)))];
    locals_d.extend(constants.iter().cloned());
    let alts = tdd_alts(p)?;
    let (timetable, windows_index) = person_timetable(p, &alts)?;
    let (_, mut timetable) = with_timetable(p, timetable, |p| {
        annotate_preprocessor(p, &mut joint_tours, model.preprocessor.as_ref(), &locals_d)
    })?;

    // joint_tour_scheduling.py:91-95
    let spec = scheduling_spec(p, &model)?;

    // joint_tour_scheduling.py:103-116
    let alts_frame = tdd_alts_frame(&alts);
    let choices = vectorize_joint_tour_scheduling(
        p,
        &joint_tours,
        &participants,
        &pm,
        &alts_frame,
        &alts,
        &mut timetable,
        &spec,
        &model,
        trace_label,
    )?;

    // joint_tour_scheduling.py:140
    replace_table(p, &timetable, &windows_index)?;

    // joint_tour_scheduling.py:144-146: tdd, then the alternative's start,
    // end, and duration, in scheduling order.
    let n_alts = alts.len() as i64;
    let mut rows = Vec::with_capacity(choices.len());
    for &t in &choices.tdds {
        if !(0..n_alts).contains(&t) {
            bail!("{trace_label}: chosen tdd {t} is not an alternative");
        }
        rows.push(t as usize);
    }
    let mut chosen = Table::new("choices", tours.index_name(), choices.tour_ids.clone());
    chosen.set(TDD_CHOICE_COLUMN, Column::I64(choices.tdds.clone()))?;
    chosen.set(
        "start",
        Column::I8(rows.iter().map(|&r| alts.start[r]).collect()),
    )?;
    chosen.set(
        "end",
        Column::I8(rows.iter().map(|&r| alts.end[r]).collect()),
    )?;
    chosen.set(
        "duration",
        Column::I8(rows.iter().map(|&r| alts.duration[r]).collect()),
    )?;

    // joint_tour_scheduling.py:148-151
    assign_in_place(&mut tours, &Frame::from_table(&chosen))?;
    p.add_table(tours)?;

    // joint_tour_scheduling.py:161-167
    let annotate = model.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    let alts = tdd_alts(p)?;
    let (timetable, _) = person_timetable(p, &alts)?;
    let (r, _) = with_timetable(p, timetable, |p| annotate_tables(p, &refs, &locals_d))?;
    Ok(r)
}

/// The unsegmented spec with its coefficients (`read_model_spec`,
/// `read_model_coefficients`, `eval_coefficients`, `:91-95`).
fn scheduling_spec(p: &Pipeline, model: &TourSchedulingSettings) -> Result<CoefficientMatrix> {
    let Some(spec) = &model.spec else {
        bail!("{}: SPEC is required", model.file);
    };
    let Some(coef) = &model.coefficients else {
        bail!("{}: COEFFICIENTS is required", model.file);
    };
    let s = p.config().spec(spec)?;
    let c = p.config().coefficients(coef)?;
    p.config().coefficient_matrix(&s, &c)
}

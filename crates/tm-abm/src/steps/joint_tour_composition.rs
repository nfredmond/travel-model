//! `joint_tour_composition` (`abm/models/joint_tour_composition.py`).

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::LogitSettings;
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::scheduling::expressions::overlap_locals;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::joint_tour_frequency::{
    int_values, joint_tour_rows, logit_spec, rows_in_households, with_person_timetable,
};
use crate::steps::simulate::simple_simulate_mnl;
use crate::tours::table::merge_on_right_index;

/// The categories of `composition` when there are no joint tours
/// (`joint_tour_composition.py:28-30`).
pub const NULL_COMPOSITION_CATEGORIES: [&str; 4] = ["", "adults", "children", "mixed"];

/// `add_null_results` (`joint_tour_composition.py:25-32`): every tour gets
/// composition "".
fn add_null_results(p: &mut Pipeline, mut tours: Table) -> Result<()> {
    let categories: Vec<String> = NULL_COMPOSITION_CATEGORIES
        .iter()
        .map(|s| s.to_string())
        .collect();
    tours.set(
        "composition",
        Column::Cat {
            codes: vec![0; tours.len()],
            categories,
            ordered: false,
        },
    )?;
    p.add_table(tours)
}

/// `joint_tour_composition` (`joint_tour_composition.py:43-165`), without
/// estimation.
///
/// Households with joint tours are annotated by the preprocessor (time
/// window overlaps and person counts, `:73-104`), each joint tour is merged
/// with its household (`:106-108`) and chooses adults, children, or mixed
/// with an MNL model on the `tours` channel (`:116-126`). The choice becomes
/// a categorical over the spec's alternatives plus "", and every other
/// tour gets "" (`:129-146`).
pub fn joint_tour_composition(p: &mut Pipeline) -> Result<()> {
    let trace_label = "joint_tour_composition";
    let file = "joint_tour_composition.yaml";
    let tours = p.dataframe("tours")?;
    // joint_tour_composition.py:57
    let joint_rows = joint_tour_rows(&tours)?;
    let raw = p.config().model_settings(file)?;
    let settings = LogitSettings::from_settings(&raw)?;

    // joint_tour_composition.py:66-68
    if joint_rows.is_empty() {
        return add_null_results(p, tours);
    }
    let joint_tours = tours.take(&joint_rows);

    // joint_tour_composition.py:73-75
    let households = p.dataframe("households")?;
    let n_joint = int_values(&households, "num_hh_joint_tours")?;
    let hrows: Vec<usize> = (0..households.len()).filter(|&i| n_joint[i] > 0).collect();
    let mut households = households.take(&hrows);
    let persons = p.dataframe("persons")?;
    let prow = rows_in_households(&persons, households.index())?;
    let persons = persons.take(&prow);

    // joint_tour_composition.py:82-89
    let spec = logit_spec(p, &settings, file)?;
    let constants: Vec<(String, Value)> = mapping_names(&settings.constants).into_iter().collect();

    // joint_tour_composition.py:91-104
    let mut locals_dict: Vec<(String, Value)> = vec![(
        "persons".to_string(),
        Value::Frame(Rc::new(Frame::from_table(&persons))),
    )];
    locals_dict.extend(overlap_locals(&["hh_time_window_overlap"]));
    locals_dict.extend(constants.iter().cloned());
    with_person_timetable(p, |p| {
        annotate_preprocessor(
            p,
            &mut households,
            settings.preprocessor.as_ref(),
            &locals_dict,
        )
    })?;

    // joint_tour_composition.py:106-108: a left merge; every joint tour's
    // household has joint tours, so no row is lost.
    let merged = merge_on_right_index(&joint_tours, "household_id", &households, ("_x", "_y"))?;
    if merged.len() != joint_tours.len() {
        bail!("{trace_label}: some joint tours have no household with joint tours");
    }

    // joint_tour_composition.py:116-126
    let frame = Rc::new(Frame::from_table(&merged));
    let result = simple_simulate_mnl(p, frame, &spec, &constants, trace_label)?;

    // joint_tour_composition.py:129-133
    let mut categories = spec.columns.clone();
    categories.push(String::new());
    let empty = (categories.len() - 1) as i32;
    let by_id = merged.positions_by_id()?;
    let mut chosen = Vec::with_capacity(result.choices.len());
    for &c in &result.choices {
        if c < 0 || c as usize >= spec.columns.len() {
            bail!(
                "{trace_label}: choice {c} is not an alternative (upstream would raise IndexError)"
            );
        }
        chosen.push(c);
    }

    // joint_tour_composition.py:145-146
    let mut tours = tours;
    let codes: Vec<i32> = tours
        .index()
        .iter()
        .map(|id| by_id.get(id).map_or(empty, |&r| chosen[r]))
        .collect();
    tours.set(
        "composition",
        Column::Cat {
            codes,
            categories,
            ordered: false,
        },
    )?;
    p.add_table(tours)?;

    // joint_tour_composition.py:159-165
    with_person_timetable(p, |p| {
        annotate_tables(
            p,
            &[
                ("trips", settings.annotate_trips.as_ref()),
                ("tours", settings.annotate_tours.as_ref()),
                ("persons", settings.annotate_persons.as_ref()),
                ("households", settings.annotate_households.as_ref()),
            ],
            &locals_dict,
        )
    })
}

//! `joint_tour_frequency` (`abm/models/joint_tour_frequency.py`), and small
//! helpers the other joint tour steps share.

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{CoefficientMatrix, LogitSettings, LogitType};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::scheduling::expressions::overlap_locals;
use crate::scheduling::timetable::{person_timetable, tdd_alts, with_timetable};
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::simulate::simple_simulate_mnl;
use crate::tours::frequency::{AltLabel, FrequencyAlts, process_joint_tours};
use crate::tours::table::{extend_table, labels, to_categorical};

/// A boolean column's values.
pub(crate) fn bool_values(t: &Table, name: &str) -> Result<Vec<bool>> {
    match t.column(name)? {
        Column::Bool(v) => Ok(v.clone()),
        other => bail!("{}.{name} is {}, not bool", t.name(), other.dtype()),
    }
}

/// An integer column's values.
pub(crate) fn int_values(t: &Table, name: &str) -> Result<Vec<i64>> {
    t.column(name)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{}.{name} is not an integer column", t.name())))
}

/// Rows whose `household_id` column is one of `household_ids`
/// (`df[df.household_id.isin(ids)]`), in table order.
pub(crate) fn rows_in_households(t: &Table, household_ids: &[i64]) -> Result<Vec<usize>> {
    let mut ids = household_ids.to_vec();
    ids.sort_unstable();
    let hh = int_values(t, "household_id")?;
    Ok((0..hh.len())
        .filter(|&i| ids.binary_search(&hh[i]).is_ok())
        .collect())
}

/// Rows of the tours table whose `tour_category` is `joint`
/// (`tours[tours.tour_category == "joint"]`).
pub(crate) fn joint_tour_rows(tours: &Table) -> Result<Vec<usize>> {
    let category = labels(tours.column("tour_category")?, "tour_category")?;
    Ok((0..tours.len())
        .filter(|&i| category[i].as_deref() == Some("joint"))
        .collect())
}

/// The model's spec with its coefficients (`read_model_spec`,
/// `read_model_coefficients`, `eval_coefficients`). Only MNL models are
/// supported: `nest_spec` is `None` for every joint tour model in the pack.
pub(crate) fn logit_spec(
    p: &Pipeline,
    settings: &LogitSettings,
    file: &str,
) -> Result<CoefficientMatrix> {
    if settings.logit_type != LogitType::Mnl {
        bail!("{file}: a nested logit model is not implemented for this step");
    }
    let spec = p.config().spec(&settings.spec)?;
    let Some(coef_file) = &settings.coefficients else {
        bail!("{file}: COEFFICIENTS is required");
    };
    let coefficients = p.config().coefficients(coef_file)?;
    p.config().coefficient_matrix(&spec, &coefficients)
}

/// Run `f` with the persons timetable (the `timetable` injectable,
/// `abm/tables/time_windows.py:69-74`) held where the overlap helpers read
/// it. The timetable is only read here, so it is not written back.
pub(crate) fn with_person_timetable<T>(
    p: &mut Pipeline,
    f: impl FnOnce(&mut Pipeline) -> Result<T>,
) -> Result<T> {
    let alts = tdd_alts(p)?;
    let (tt, _) = person_timetable(p, &alts)?;
    let (out, _) = with_timetable(p, tt, f)?;
    Ok(out)
}

/// `temp_point_persons` (`joint_tour_frequency.py:140-151`): the person
/// with `PNUM == 1` of each household, as a table indexed by household with
/// `person_id` and `home_zone_id`, in persons order.
fn temp_point_persons(persons: &Table) -> Result<Table> {
    if !persons.has("PNUM") {
        // joint_tour_frequency.py:144-148 takes groupby(...).first() with
        // as_index=False, whose index is 0..n, not person IDs.
        bail!("persons have no PNUM column; upstream's fallback point person is not reproduced");
    }
    let pnum = int_values(persons, "PNUM")?;
    let rows: Vec<usize> = (0..persons.len()).filter(|&i| pnum[i] == 1).collect();
    let hh = int_values(persons, "household_id")?;
    let mut t = Table::new(
        "temp_point_persons",
        "household_id",
        rows.iter().map(|&i| hh[i]).collect(),
    );
    t.set(
        "person_id",
        Column::I64(rows.iter().map(|&i| persons.index()[i]).collect()),
    )?;
    t.set("home_zone_id", persons.column("home_zone_id")?.take(&rows))?;
    Ok(t)
}

/// `joint_tour_frequency` (`joint_tour_frequency.py:35-226`), without
/// estimation.
///
/// Households flagged `participates_in_jtf_model` choose a joint tour
/// alternative with an MNL model, after the preprocessor annotates them
/// with the household time window overlaps (`:58-116`). Each household's
/// tours are created under its `PNUM == 1` person as a temporary point
/// person, given stable joint tour IDs (`process_joint_tours`), and
/// appended to the tours table, whose `tours` random channel is extended
/// (`:140-164`). Every household gets its choice (or the first alternative)
/// and its number of joint tours (`:168-182`).
pub fn joint_tour_frequency(p: &mut Pipeline) -> Result<()> {
    let trace_label = "joint_tour_frequency";
    let file = "joint_tour_frequency.yaml";
    let raw = p.config().model_settings(file)?;
    let settings = LogitSettings::from_settings(&raw)?;
    let constants: Vec<(String, Value)> = mapping_names(&settings.constants).into_iter().collect();

    // joint_tour_frequency.py:58-60
    let alternatives =
        FrequencyAlts::read(p, "joint_tour_frequency_alternatives.csv", Some("alt"))?;

    // joint_tour_frequency.py:64-68
    let mut households = p.dataframe("households")?;
    let participates = bool_values(&households, "participates_in_jtf_model")?;
    let rows: Vec<usize> = (0..households.len()).filter(|&i| participates[i]).collect();
    let mut multi_person_households = households.take(&rows);
    let persons = p.dataframe("persons")?;
    let prow = rows_in_households(&persons, multi_person_households.index())?;
    let persons = persons.take(&prow);
    if multi_person_households.is_empty() {
        // ActivitySim stops here: joint_tour_frequency.py:106 hands the
        // empty table to simple_simulate, which asserts
        // `len(choosers) > 0` (core/simulate.py:1861). Proven on a
        // population of one-person households (`one_person_seed0`). With the
        // run option on, no household chooses and none gets a joint tour.
        p.model_without_choosers(
            trace_label,
            "no household takes part in joint tours (participates_in_jtf_model is false for all)",
        )?;
    }

    // joint_tour_frequency.py:75-82
    let spec = logit_spec(p, &settings, file)?;

    // joint_tour_frequency.py:85-98
    let mut locals_dict: Vec<(String, Value)> = vec![(
        "persons".to_string(),
        Value::Frame(Rc::new(Frame::from_table(&persons))),
    )];
    locals_dict.extend(overlap_locals(&["hh_time_window_overlap"]));
    locals_dict.extend(constants.iter().cloned());
    let choices: Vec<i32> = if multi_person_households.is_empty() {
        Vec::new()
    } else {
        with_person_timetable(p, |p| {
            annotate_preprocessor(
                p,
                &mut multi_person_households,
                settings.preprocessor.as_ref(),
                &locals_dict,
            )
        })?;

        // joint_tour_frequency.py:106-116
        let frame = Rc::new(Frame::from_table(&multi_person_households));
        simple_simulate_mnl(p, frame, &spec, &constants, trace_label)?.choices
    };

    // joint_tour_frequency.py:119-124
    let mut codes = Vec::with_capacity(choices.len());
    for &c in &choices {
        if c < 0 || c as usize >= spec.columns.len() {
            bail!(
                "{trace_label}: choice {c} is not an alternative (upstream would raise IndexError)"
            );
        }
        codes.push(c);
    }
    let choice_labels: Vec<AltLabel> = codes
        .iter()
        .map(|&c| AltLabel::Str(spec.columns[c as usize].clone()))
        .collect();

    // joint_tour_frequency.py:140-153
    let point_persons = temp_point_persons(&persons)?;
    let mut joint_tours = process_joint_tours(
        p,
        multi_person_households.index(),
        &choice_labels,
        &alternatives,
        &point_persons,
    )?;

    // joint_tour_frequency.py:156-159
    let tour_type = to_categorical(
        joint_tours.column("tour_type")?,
        &alternatives.columns,
        "tour_type",
    )?;
    joint_tours.set("tour_type", tour_type)?;

    // joint_tour_frequency.py:161-164
    extend_table(p, "tours", joint_tours.clone())?;
    p.add_channel("tours", &joint_tours)?;

    // joint_tour_frequency.py:169-172: the first alternative, whatever its
    // counts (`(alternatives.sum(axis=1) == 0).index[0]`).
    let Some(AltLabel::Str(no_tours_alt)) = alternatives.labels.first() else {
        bail!("{trace_label}: the alternatives have no text label to backfill households with");
    };
    let Some(fill) = spec.columns.iter().position(|c| c == no_tours_alt) else {
        bail!("{trace_label}: alternative '{no_tours_alt}' is not a spec column (fillna raises)");
    };
    let by_id = multi_person_households.positions_by_id()?;
    let all_codes: Vec<i32> = households
        .index()
        .iter()
        .map(|id| by_id.get(id).map_or(fill as i32, |&r| codes[r]))
        .collect();
    households.set(
        "joint_tour_frequency",
        Column::Cat {
            codes: all_codes,
            categories: spec.columns.clone(),
            ordered: false,
        },
    )?;

    // joint_tour_frequency.py:174-180
    let tour_households = int_values(&joint_tours, "household_id")?;
    let mut counts: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for h in tour_households {
        *counts.entry(h).or_insert(0) += 1;
    }
    households.set(
        "num_hh_joint_tours",
        Column::I8(
            households
                .index()
                .iter()
                .map(|id| counts.get(id).copied().unwrap_or(0) as i8)
                .collect(),
        ),
    )?;
    p.add_table(households)?;

    // joint_tour_frequency.py:220-226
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

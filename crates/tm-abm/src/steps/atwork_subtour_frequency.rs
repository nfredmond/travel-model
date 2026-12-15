//! `atwork_subtour_frequency` (`abm/models/atwork_subtour_frequency.py`).

use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::LogitSettings;
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::joint_tour_frequency::logit_spec;
use crate::steps::simulate::simple_simulate_mnl;
use crate::steps::tables::persons_merged;
use crate::tours::frequency::{AltLabel, FrequencyAlts, process_atwork_subtours};
use crate::tours::table::{extend_table, labels, merge_on_right_index, to_categorical};

/// The choice column (`atwork_subtour_frequency.py:141`).
pub const FREQUENCY_COLUMN: &str = "atwork_subtour_frequency";

/// `atwork_subtour_frequency` (`atwork_subtour_frequency.py:44-174`),
/// without estimation.
///
/// Work tours (`tour_type == "work"`, `:60`), merged with their persons
/// (`:86-88`, an inner merge with suffixes `_x` and `_y`), are annotated by
/// the preprocessor with the model constants (`:96-103`) and choose a
/// subtour alternative with an MNL model (`:111-121`). The choice labels,
/// as a categorical over the alternatives plus `""` (`:124-129`), are
/// written to every tour, missing for tours that are not work tours
/// (`:141`); the tours table is added (`:142`). Each work tour's subtours
/// are created with stable IDs ([`process_atwork_subtours`], `:145-148`),
/// their `tour_type` cast to a categorical over the alternatives' columns
/// plus `atwork` (`:151-154`), appended to the tours table
/// ([`extend_table`], which also fills the frequency column of every tour
/// without one with `""`), and the `tours` random channel is extended
/// (`:156-159`). The settings' `annotate_*` specs run with the constants
/// (`:168-174`). With no work tours every tour gets `""` (`:25-32`).
pub fn atwork_subtour_frequency(p: &mut Pipeline) -> Result<()> {
    let trace_label = "atwork_subtour_frequency";
    let file = "atwork_subtour_frequency.yaml";
    let mut tours = p.dataframe("tours")?;

    // atwork_subtour_frequency.py:60
    let tour_type = labels(tours.column("tour_type")?, "tour_type")?;
    let work_rows: Vec<usize> = (0..tours.len())
        .filter(|&i| tour_type[i].as_deref() == Some("work"))
        .collect();

    // atwork_subtour_frequency.py:63-65, add_null_results (:25-32)
    if work_rows.is_empty() {
        tours.set(
            FREQUENCY_COLUMN,
            Column::Cat {
                codes: vec![0; tours.len()],
                categories: vec![String::new()],
                ordered: false,
            },
        )?;
        // Not upstream (see `Pipeline::set_skip_models_without_choosers`). A
        // run with a work tour gets `parent_tour_id` when the subtours are
        // appended to tours (:139-141), and trip_destination reads it
        // (`TOURS_MERGED_CHOOSER_COLUMNS`). With no work tour ActivitySim
        // never adds it and would stop there with a KeyError, as the engine
        // does. With the run option on, tours get the column a full run
        // gives them: no parent tour.
        if p.skip_models_without_choosers() && !tours.has("parent_tour_id") {
            tours.set("parent_tour_id", Column::F64(vec![f64::NAN; tours.len()]))?;
            p.note_model_without_choosers(trace_label);
        }
        return p.add_table(tours);
    }

    let raw = p.config().model_settings(file)?;
    let settings = LogitSettings::from_settings(&raw)?;
    // atwork_subtour_frequency.py:75-79
    let spec = logit_spec(p, &settings, file)?;
    // atwork_subtour_frequency.py:81-83
    let alternatives =
        FrequencyAlts::read(p, "atwork_subtour_frequency_alternatives.csv", Some("alt"))?;

    // atwork_subtour_frequency.py:86-88
    let pm = persons_merged(p)?;
    let mut work_tours =
        merge_on_right_index(&tours.take(&work_rows), "person_id", &pm, ("_x", "_y"))?;

    // atwork_subtour_frequency.py:92-103
    let constants: Vec<(String, Value)> = mapping_names(&settings.constants).into_iter().collect();
    annotate_preprocessor(
        p,
        &mut work_tours,
        settings.preprocessor.as_ref(),
        &constants,
    )?;

    // atwork_subtour_frequency.py:111-121
    let frame = Rc::new(Frame::from_table(&work_tours));
    let result = simple_simulate_mnl(p, frame, &spec, &constants, trace_label)?;

    // atwork_subtour_frequency.py:124-129
    let mut categories: Vec<String> = Vec::with_capacity(alternatives.labels.len() + 1);
    for l in &alternatives.labels {
        match l {
            AltLabel::Str(s) => categories.push(s.clone()),
            AltLabel::Int(i) => bail!(
                "{trace_label}: alternative label {i} is not text; the choices would not match the categories"
            ),
        }
    }
    categories.push(String::new());
    let mut chosen: Vec<i32> = Vec::with_capacity(result.choices.len());
    for &c in &result.choices {
        if c < 0 || c as usize >= spec.columns.len() {
            bail!(
                "{trace_label}: choice {c} is not an alternative (upstream would raise IndexError)"
            );
        }
        let label = &spec.columns[c as usize];
        // astype(cat_type): a label that is not a category becomes NaN.
        chosen.push(
            categories
                .iter()
                .position(|k| k == label)
                .map_or(-1, |k| k as i32),
        );
    }

    // atwork_subtour_frequency.py:141: choices.reindex(tours.index)
    let by_id = work_tours.positions_by_id()?;
    let codes: Vec<i32> = tours
        .index()
        .iter()
        .map(|id| by_id.get(id).map_or(-1, |&r| chosen[r]))
        .collect();
    tours.set(
        FREQUENCY_COLUMN,
        Column::Cat {
            codes,
            categories,
            ordered: false,
        },
    )?;
    p.add_table(tours.clone())?;

    // atwork_subtour_frequency.py:145-148
    let work_tours = tours.take(&work_rows);
    if labels(work_tours.column(FREQUENCY_COLUMN)?, FREQUENCY_COLUMN)?
        .iter()
        .any(Option::is_none)
    {
        bail!("{trace_label}: a work tour has no atwork_subtour_frequency");
    }
    let mut subtours = process_atwork_subtours(p, &work_tours, &alternatives)?;

    // atwork_subtour_frequency.py:151-154
    let mut purpose_categories = alternatives.columns.clone();
    purpose_categories.push("atwork".to_string());
    let subtour_type = to_categorical(
        subtours.column("tour_type")?,
        &purpose_categories,
        "tour_type",
    )?;
    subtours.set("tour_type", subtour_type)?;

    // atwork_subtour_frequency.py:156-159
    extend_table(p, "tours", subtours.clone())?;
    p.add_channel("tours", &subtours)?;

    // atwork_subtour_frequency.py:168-174
    annotate_tables(
        p,
        &[
            ("trips", settings.annotate_trips.as_ref()),
            ("tours", settings.annotate_tours.as_ref()),
            ("persons", settings.annotate_persons.as_ref()),
            ("households", settings.annotate_households.as_ref()),
        ],
        &constants,
    )
}

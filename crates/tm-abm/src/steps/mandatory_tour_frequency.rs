//! `mandatory_tour_frequency` (`abm/models/mandatory_tour_frequency.py`).

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::value::Frame;

use crate::config::{LogitSettings, LogitType};
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::simulate::simple_simulate_mnl;
use crate::steps::tables::persons_merged;
use crate::tours::frequency::{FrequencyAlts, process_mandatory_tours};
use crate::tours::table::{extend_table, labels, to_categorical};

/// The tour types added to the alternatives' columns in the `tour_type`
/// categorical (`mandatory_tour_frequency.py:166-168`).
pub const EXTRA_TOUR_TYPES: [&str; 3] = ["univ", "home", "escort"];

/// `add_null_results` (`mandatory_tour_frequency.py:29-53`): no person has a
/// mandatory activity pattern.
fn add_null_results(p: &mut Pipeline, settings: &LogitSettings) -> Result<()> {
    let mut persons = p.dataframe("persons")?;
    let cats: Vec<String> = [
        "",
        "work1",
        "work2",
        "school1",
        "school2",
        "work_and_school",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    persons.set(
        "mandatory_tour_frequency",
        Column::Cat {
            codes: vec![0; persons.len()],
            categories: cats,
            ordered: false,
        },
    )?;
    // mandatory_tour_frequency.py:39-44: an empty tours table whose columns
    // pandas types as object.
    let mut tours = Table::new("tours", "tour_id", Vec::new());
    for c in ["tour_category", "tour_type", "person_id"] {
        tours.set(c, Column::Str(Vec::new()))?;
    }
    p.add_table(tours)?;
    // mandatory_tour_frequency.py:46-51: assign_columns on persons with the
    // annotate_persons settings (no constants), then add persons.
    if let Some(pre) = &settings.annotate_persons {
        crate::steps::expressions::assign_columns(p, &mut persons, pre, &[])?;
    }
    p.add_table(persons)
}

/// `mandatory_tour_frequency` (`mandatory_tour_frequency.py:65-204`), without
/// estimation.
///
/// Persons whose CDAP activity is `M` choose among the spec's alternatives
/// (`work1`, `work2`, `school1`, `school2`, `work_and_school`) with an MNL
/// model (`:86-133`). The choices become a categorical over the
/// alternatives plus "" (`:136-140`), the tours are created with stable IDs
/// ([`process_mandatory_tours`], `:156-163`), `tour_type` becomes a
/// categorical over the alternatives' columns plus univ, home, and escort
/// (`:166-169`), the tours are appended to the tours table and given random
/// streams (`:171-173`), every person gets the choice or "" (`:176-181`),
/// and the settings' `annotate_*` specs run with the constants
/// (`:198-204`).
pub fn mandatory_tour_frequency(p: &mut Pipeline) -> Result<()> {
    let trace_label = "mandatory_tour_frequency";
    let raw = p.config().model_settings("mandatory_tour_frequency.yaml")?;
    let settings = LogitSettings::from_settings(&raw)?;
    let constants: Vec<(String, tm_expr::Value)> =
        mapping_names(&settings.constants).into_iter().collect();

    // mandatory_tour_frequency.py:86-88
    let persons_merged = persons_merged(p)?;
    let activity = labels(persons_merged.column("cdap_activity")?, "cdap_activity")?;
    let rows: Vec<usize> = (0..persons_merged.len())
        .filter(|&i| activity[i].as_deref() == Some("M"))
        .collect();
    let mut choosers = persons_merged.take(&rows);
    // mandatory_tour_frequency.py:92-94
    if choosers.is_empty() {
        return add_null_results(p, &settings);
    }

    // mandatory_tour_frequency.py:98-105
    let spec = p.config().spec(&settings.spec)?;
    let Some(coef_file) = &settings.coefficients else {
        bail!("mandatory_tour_frequency.yaml: COEFFICIENTS is required");
    };
    let coefficients = p.config().coefficients(coef_file)?;
    let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
    if settings.logit_type != LogitType::Mnl {
        bail!("mandatory tour frequency as a nested logit model is not implemented");
    }

    // mandatory_tour_frequency.py:108-115
    annotate_preprocessor(p, &mut choosers, settings.preprocessor.as_ref(), &constants)?;

    // mandatory_tour_frequency.py:123-133
    let frame = Rc::new(Frame::from_table(&choosers));
    let result = simple_simulate_mnl(p, frame, &spec, &constants, trace_label)?;

    // mandatory_tour_frequency.py:136-140
    let mut categories = spec.columns.clone();
    categories.push(String::new());
    let mut codes = Vec::with_capacity(result.choices.len());
    for &c in &result.choices {
        if c < 0 || c as usize >= spec.columns.len() {
            bail!(
                "{trace_label}: choice {c} is not an alternative (upstream would raise IndexError)"
            );
        }
        codes.push(c);
    }
    let choices = Column::Cat {
        codes,
        categories: categories.clone(),
        ordered: false,
    };

    // mandatory_tour_frequency.py:156-163
    let alternatives =
        FrequencyAlts::read(p, "mandatory_tour_frequency_alternatives.csv", Some("alt"))?;
    choosers.set("mandatory_tour_frequency", choices.clone())?;
    let mut mandatory_tours = process_mandatory_tours(p, &choosers, &alternatives)?;

    // mandatory_tour_frequency.py:166-169
    let mut purpose_cats = alternatives.columns.clone();
    purpose_cats.extend(EXTRA_TOUR_TYPES.iter().map(|s| s.to_string()));
    let tour_type = to_categorical(
        mandatory_tours.column("tour_type")?,
        &purpose_cats,
        "tour_type",
    )?;
    mandatory_tours.set("tour_type", tour_type)?;

    // mandatory_tour_frequency.py:171-173
    extend_table(p, "tours", mandatory_tours.clone())?;
    p.add_channel("tours", &mandatory_tours)?;

    // mandatory_tour_frequency.py:176-181: reindex to every person, "" for
    // persons who did not choose.
    let mut persons = p.dataframe("persons")?;
    let by_id = choosers.positions_by_id()?;
    let chosen_codes = match &choices {
        Column::Cat { codes, .. } => codes,
        _ => unreachable!("built above"),
    };
    let empty = (categories.len() - 1) as i32;
    let all_codes: Vec<i32> = persons
        .index()
        .iter()
        .map(|id| by_id.get(id).map_or(empty, |&r| chosen_codes[r]))
        .collect();
    persons.set(
        "mandatory_tour_frequency",
        Column::Cat {
            codes: all_codes,
            categories,
            ordered: false,
        },
    )?;
    p.add_table(persons)?;

    // mandatory_tour_frequency.py:198-204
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

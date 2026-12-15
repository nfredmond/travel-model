//! Daily telecommuting, following ActivitySim 1.6.0
//! `abm/models/telecommute_status.py:25-125`. No regional defaults are supplied.

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::value::Frame;

use crate::config::{LogitSettings, LogitType, ModelSettings};
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_tables, assign_columns};
use crate::steps::simulate::{nest_spec, simple_simulate_mnl};
use crate::steps::tables::persons_merged;

/// The three models share simulation machinery, but not filtering or output rules.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum WorkerModel {
    Telecommute,
    Subsidy,
    Ownership,
}

/// Run the upstream step, including its model-specific ordering and dtypes.
/// Estimation and sharrow are outside the native simulation path.
pub(crate) fn run_worker_model(p: &mut Pipeline, model: WorkerModel) -> Result<()> {
    let (step, output) = match model {
        WorkerModel::Telecommute => ("telecommute_status", "is_telecommuting"),
        WorkerModel::Subsidy => ("transit_pass_subsidy", "transit_pass_subsidy"),
        WorkerModel::Ownership => ("transit_pass_ownership", "transit_pass_ownership"),
    };
    let raw = p.config().model_settings(&format!("{step}.yaml"))?;
    validate_keys(&raw, model)?;
    let preprocessors = raw.preprocessors("preprocessor")?;
    // LogitSettings holds one preprocessor; run the full upstream list ourselves.
    let mut without_preprocessors = raw.clone();
    without_preprocessors.values.remove("preprocessor");
    let settings = LogitSettings::from_settings(&without_preprocessors)?;
    let constants: Vec<_> = mapping_names(&settings.constants).into_iter().collect();
    let telecommute_alt = if model == WorkerModel::Telecommute {
        Some(raw.opt_i64("TELECOMMUTE_ALT")?.ok_or_else(|| {
            crate::error::Error::new("telecommute_status.yaml: TELECOMMUTE_ALT is required")
        })?)
    } else {
        None
    };
    let filter = match model {
        WorkerModel::Telecommute => {
            if raw
                .get("CHOOSER_FILTER_COLUMN_NAME")
                .is_some_and(|value| value.is_null())
            {
                bail!("telecommute_status.yaml: CHOOSER_FILTER_COLUMN_NAME cannot be null");
            }
            Some(
                raw.opt_str("CHOOSER_FILTER_COLUMN_NAME")?
                    .unwrap_or_else(|| "is_worker".into()),
            )
        }
        WorkerModel::Subsidy => raw.opt_str("CHOOSER_FILTER_COLUMN_NAME")?,
        WorkerModel::Ownership => None,
    };
    let mut choosers = persons_merged(p)?;
    // telecommute_status.py:55-57 filters BEFORE preprocessing.
    if model == WorkerModel::Telecommute {
        choosers = filtered(&choosers, filter.as_deref().expect("default worker filter"))?;
    }
    for preprocessor in &preprocessors {
        assign_columns(p, &mut choosers, preprocessor, &constants)?;
    }
    // transit_pass_subsidy.py:57-69 preprocesses BEFORE filtering.
    if model == WorkerModel::Subsidy
        && let Some(filter) = &filter
    {
        choosers = filtered(&choosers, filter)?;
    }
    let spec = p.config().spec(&settings.spec)?;
    // Despite the optional schema field, core/simulate.py:217-229 always
    // resolves a coefficient filename. Preserve that runtime requirement.
    let coefficients = match &settings.coefficients {
        Some(file) => p.config().coefficients(file)?,
        None => bail!(
            "{}: COEFFICIENTS is required by read_model_coefficients",
            raw.file_name
        ),
    };
    let matrix = p.config().coefficient_matrix(&spec, &coefficients)?;
    // Deliberately preserve upstream's failure for zero choosers.
    // core/simulate.py:1861 asserts len(choosers) > 0.
    let frame = Rc::new(Frame::from_table(&choosers));
    let choices = match settings.logit_type {
        LogitType::Mnl => simple_simulate_mnl(p, frame, &matrix, &constants, step)?.choices,
        LogitType::Nl => {
            let nest = p
                .config()
                .nests(&settings, &coefficients)?
                .ok_or_else(|| crate::error::Error::new("NL model needs NESTS"))?;
            crate::mode::simple_simulate_nl(
                p,
                frame,
                &matrix,
                &nest_spec(&nest)?,
                &constants,
                false,
                step,
            )?
            .choices
        }
    };
    let mut persons = p.dataframe("persons")?;
    let positions = persons.positions_by_id()?;
    let mut values = vec![0_i64; persons.len()];
    for (&id, &choice) in choosers.index().iter().zip(&choices) {
        // Simple-simulate alternatives are zero-based POSITIONS, not CSV labels.
        values[positions[&id]] = match telecommute_alt {
            Some(alt) => i64::from(i64::from(choice) == alt),
            None => i64::from(choice),
        };
    }
    // telecommute_status.py:108: reindex.fillna(0).astype(bool).
    // transit_pass_subsidy.py:106-108: reindex.fillna(0).astype(int).
    // transit_pass_ownership.py:103: reindex without astype, retaining
    // make_choices' int32 positions (int64 with explicit error terms).
    let column = if model == WorkerModel::Telecommute {
        Column::Bool(values.iter().map(|&value| value != 0).collect())
    } else if model == WorkerModel::Ownership && !crate::eet::enabled(p)? {
        Column::I32(values.iter().map(|&value| value as i32).collect())
    } else {
        Column::I64(values)
    };
    persons.set(output, column)?;
    p.add_table(persons)?;
    annotate_tables(
        p,
        &[
            ("trips", settings.annotate_trips.as_ref()),
            ("tours", settings.annotate_tours.as_ref()),
            ("vehicles", raw.preprocessor("annotate_vehicles")?.as_ref()),
            ("persons", settings.annotate_persons.as_ref()),
            ("households", settings.annotate_households.as_ref()),
        ],
        &constants,
    )
}

fn filtered(table: &Table, name: &str) -> Result<Table> {
    let Column::Bool(values) = table.column(name)? else {
        bail!("{}.{name} must be bool to select choosers", table.name());
    };
    Ok(table.take(
        &values
            .iter()
            .enumerate()
            .filter_map(|(i, &keep)| keep.then_some(i))
            .collect::<Vec<_>>(),
    ))
}

fn validate_keys(settings: &ModelSettings, model: WorkerModel) -> Result<()> {
    // Each upstream settings class uses extra="forbid".
    const COMMON: &[&str] = &[
        "source_file_paths",
        "compute_settings",
        "sharrow_skip",
        "SPEC",
        "COEFFICIENTS",
        "CONSTANTS",
        "preprocessor",
        "annotate_households",
        "annotate_persons",
        "annotate_tours",
        "annotate_trips",
        "annotate_vehicles",
        "LOGIT_TYPE",
        "NESTS",
    ];
    for (key, _) in settings.values.iter() {
        let name = key.as_str().unwrap_or_default();
        if COMMON.contains(&name)
            || (model == WorkerModel::Telecommute && name == "TELECOMMUTE_ALT")
            || (model != WorkerModel::Ownership && name == "CHOOSER_FILTER_COLUMN_NAME")
        {
            continue;
        }
        bail!(
            "{}: unknown setting '{name}' (ActivitySim forbids extra keys)",
            settings.file_name
        );
    }
    Ok(())
}

/// Predict whether each eligible person telecommutes on the modeled day.
pub fn telecommute_status(p: &mut Pipeline) -> Result<()> {
    run_worker_model(p, WorkerModel::Telecommute)
}

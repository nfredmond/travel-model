//! `telecommute_frequency` (`abm/models/telecommute_frequency.py`): how many
//! days a week each worker with a workplace telecommutes. Not in
//! `prototype_mtc`; the pack's `options/telecommute_frequency` adds it.

use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::value::Frame;

use crate::config::{LogitSettings, LogitType};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::simulate::simple_simulate_mnl;
use crate::steps::tables::persons_merged;

/// The persons column the step writes (`telecommute_frequency.py:115`).
pub const COLUMN: &str = "telecommute_frequency";

/// `telecommute_frequency` (`telecommute_frequency.py:32-132`), without
/// estimation.
///
/// Persons with a workplace (`workplace_zone_id > -1`, `:55-56`) choose
/// among the spec's alternatives with a simple-simulate MNL model
/// (`:62-98`). A worker the work-from-home step kept at home has
/// `workplace_zone_id` -1 and does not choose. The choices become a
/// categorical over the spec's columns plus "" (`:100-105`); every other
/// person gets "" (`:115`). The settings' `annotate_*` specs then run with
/// the constants (`:126-132`).
pub fn telecommute_frequency(p: &mut Pipeline) -> Result<()> {
    let trace_label = "telecommute_frequency";
    let raw = p.config().model_settings("telecommute_frequency.yaml")?;
    let settings = LogitSettings::from_settings(&raw)?;
    // telecommute_frequency.py:80: get_logit_model_settings gives no nest
    // spec for MNL; the MWCOG and SEMCOG examples both ship MNL.
    if settings.logit_type != LogitType::Mnl {
        bail!("telecommute frequency as a nested logit model is not implemented");
    }
    // telecommute_frequency.py:62: the model's own CONSTANTS.
    let constants: Vec<(String, tm_expr::Value)> =
        mapping_names(&settings.constants).into_iter().collect();

    // telecommute_frequency.py:55-56
    let merged = persons_merged(p)?;
    let zones = merged
        .column("workplace_zone_id")?
        .to_i64()
        .ok_or_else(|| Error::new("persons_merged.workplace_zone_id is not an integer column"))?;
    let keep: Vec<usize> = (0..merged.len()).filter(|&i| zones[i] > -1).collect();
    let mut choosers = merged.take(&keep);

    // telecommute_frequency.py:65-72
    annotate_preprocessor(p, &mut choosers, settings.preprocessor.as_ref(), &constants)?;

    // telecommute_frequency.py:74-78
    let spec = p.config().spec(&settings.spec)?;
    let Some(coef_file) = &settings.coefficients else {
        bail!("telecommute_frequency.yaml: COEFFICIENTS is required");
    };
    let coefficients = p.config().coefficients(coef_file)?;
    let spec = p.config().coefficient_matrix(&spec, &coefficients)?;

    // telecommute_frequency.py:100-105: the spec's columns plus "".
    let mut categories = spec.columns.clone();
    categories.push(String::new());
    let empty = (categories.len() - 1) as i32;

    let mut persons = p.dataframe("persons")?;
    let mut codes = vec![empty; persons.len()];
    // telecommute_frequency.py:88-98. With no chooser ActivitySim stops
    // here: simple_simulate asserts `len(choosers) > 0`
    // (core/simulate.py:1861). With the run option on, every person gets "".
    if choosers.is_empty() {
        p.model_without_choosers(trace_label, "no person has a workplace")?;
    } else {
        let frame = Rc::new(Frame::from_table(&choosers));
        let result = simple_simulate_mnl(p, frame, &spec, &constants, trace_label)?;
        // telecommute_frequency.py:115: choices.reindex(persons.index)
        // .fillna(""); persons who did not choose get "".
        let by_id = persons.positions_by_id()?;
        for (id, &c) in choosers.index().iter().zip(&result.choices) {
            if c < 0 || c as usize >= spec.columns.len() {
                bail!(
                    "{trace_label}: choice {c} is not an alternative (upstream would raise IndexError)"
                );
            }
            let Some(&i) = by_id.get(id) else {
                bail!("telecommute frequency chooser {id} is not in persons");
            };
            codes[i] = c;
        }
    }
    persons.set(
        COLUMN,
        Column::Cat {
            codes,
            categories,
            ordered: false,
        },
    )?;
    // telecommute_frequency.py:117
    p.add_table(persons)?;

    // telecommute_frequency.py:126-132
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

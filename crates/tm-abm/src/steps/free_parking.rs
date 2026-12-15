//! `free_parking` (`abm/models/free_parking.py`): whether each worker has
//! free parking at work.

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

/// `free_parking` (`abm/models/free_parking.py:33-145`): a simple-simulate
/// MNL choice for every person with a workplace, written to
/// `persons.free_parking_at_work` as a bool (true when the chosen
/// alternative is `FREE_PARKING_ALT`; false for everyone else).
pub fn free_parking(p: &mut Pipeline) -> Result<()> {
    let trace_label = "free_parking";
    let raw = p.config().model_settings("free_parking.yaml")?;
    let settings = LogitSettings::from_settings(&raw)?;
    // FreeParkingSettings.FREE_PARKING_ALT: int, required (free_parking.py:29).
    let Some(free_parking_alt) = raw.opt_i64("FREE_PARKING_ALT")? else {
        bail!("free_parking.yaml: FREE_PARKING_ALT is required");
    };
    if settings.logit_type != LogitType::Mnl {
        bail!("free parking as a nested logit model is not implemented");
    }
    let spec = p.config().spec(&settings.spec)?;
    let Some(coef_file) = &settings.coefficients else {
        bail!("free_parking.yaml: COEFFICIENTS is required");
    };
    let coefficients = p.config().coefficients(coef_file)?;
    let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
    let constants: Vec<(String, tm_expr::Value)> =
        mapping_names(&settings.constants).into_iter().collect();

    let mut persons = p.dataframe("persons")?;
    // free_parking.py:70-71: persons with a workplace.
    let merged = persons_merged(p)?;
    let zones = merged
        .column("workplace_zone_id")?
        .to_i64()
        .ok_or_else(|| Error::new("persons_merged.workplace_zone_id is not an integer column"))?;
    let keep: Vec<usize> = (0..merged.len()).filter(|&i| zones[i] > -1).collect();
    let mut choosers = merged.take(&keep);

    // free_parking.py:86-93
    annotate_preprocessor(p, &mut choosers, settings.preprocessor.as_ref(), &constants)?;

    // free_parking.py:103-116. With no chooser ActivitySim stops here:
    // simple_simulate asserts `len(choosers) > 0` (core/simulate.py:1861),
    // proven on populations with no worker (`no_workers_seed0`,
    // `dorm_seed0`). With the run option on, nobody has free parking.
    if choosers.is_empty() {
        p.model_without_choosers(trace_label, "no person has a workplace")?;
    }
    let mut free = vec![false; persons.len()];
    if !choosers.is_empty() {
        let frame = Rc::new(Frame::from_table(&choosers));
        let result = simple_simulate_mnl(p, frame, &spec, &constants, trace_label)?;
        // free_parking.py:126-128: choices.reindex(persons.index).fillna(0)
        // .astype(bool); persons who did not choose are false.
        let by_id = persons.positions_by_id()?;
        for (id, &c) in choosers.index().iter().zip(&result.choices) {
            let Some(&i) = by_id.get(id) else {
                bail!("free parking chooser {id} is not in persons");
            };
            free[i] = i64::from(c) == free_parking_alt;
        }
    }
    persons.set("free_parking_at_work", Column::Bool(free))?;
    p.add_table(persons)?;

    // free_parking.py:139-145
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

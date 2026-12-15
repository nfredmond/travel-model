//! `auto_ownership_simulate` (`abm/models/auto_ownership.py`).

use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::value::Frame;

use crate::config::LogitType;
use crate::error::{Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::simulate::simple_simulate_mnl;
use crate::steps::tables::{households_merged, persons_merged};

/// `auto_ownership_simulate` (`abm/models/auto_ownership.py:33-124`): the
/// number of cars each household owns, as the position of the chosen
/// alternative (`cars0` to `cars4`), written to `households.auto_ownership`
/// as int32.
pub fn auto_ownership_simulate(p: &mut Pipeline) -> Result<()> {
    let trace_label = "auto_ownership_simulate";
    let settings = p.config().auto_ownership()?;
    let spec = p.config().spec(&settings.spec)?;
    let Some(coef_file) = &settings.coefficients else {
        bail!("auto_ownership.yaml: COEFFICIENTS is required");
    };
    let coefficients = p.config().coefficients(coef_file)?;
    let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
    if settings.logit_type != LogitType::Mnl {
        bail!("auto ownership as a nested logit model is not implemented");
    }
    let constants: Vec<(String, tm_expr::Value)> =
        mapping_names(&settings.constants).into_iter().collect();

    let mut households = p.dataframe("households")?;
    let mut choosers = households_merged(p)?;
    // auto_ownership.py:38-39: persons_merged is requested but unused; it
    // still checks that the join keeps every person.
    persons_merged(p)?;

    // auto_ownership.py:70-77
    annotate_preprocessor(p, &mut choosers, settings.preprocessor.as_ref(), &constants)?;

    let frame = Rc::new(Frame::from_table(&choosers));
    let result = simple_simulate_mnl(p, frame, &spec, &constants, trace_label)?;

    // auto_ownership.py:106-109: the choices have the households' index
    // because every household was a chooser.
    if choosers.index() != households.index() {
        bail!("auto ownership choosers lost households in the land use join");
    }
    // The probability draw returns int32 positions; with explicit error
    // terms they come from `np.empty(n_rows, dtype=np.int64)`
    // (core/random.py:463), so the column is int64.
    let column = if crate::eet::enabled(p)? {
        Column::I64(result.choices.iter().map(|&c| i64::from(c)).collect())
    } else {
        Column::I32(result.choices)
    };
    households.set("auto_ownership", column)?;
    p.add_table(households)?;

    // auto_ownership.py:118-124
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

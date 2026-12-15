//! The nested logit choice path of `simple_simulate` (`core/simulate.py`):
//! `_simple_simulate` into `eval_nl` (`:1465-1702`), with or without
//! explicit error terms, and without sharrow, estimation, or a custom
//! chooser.

use std::rc::Rc;

use tm_choice::nested::{self, NestSpec};
use tm_choice::{FailedRows, FailureReason, MatrixRef};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::CoefficientMatrix;
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::steps::simulate::eval_utilities;

/// What [`simple_simulate_nl`] returns.
#[derive(Clone, Debug)]
pub struct NlResult {
    /// Positions into the spec's columns (int32), -99 for rows whose
    /// probabilities failed (`core/logit.py:800`).
    pub choices: Vec<i32>,
    /// `np.log(nested_exp_utilities.root)` per chooser, when asked for
    /// (with explicit error terms, the root of `compute_nested_utilities`).
    pub logsums: Option<Vec<f64>>,
    /// Raw utilities, row-major (`choosers x alternatives`); validated
    /// (`validate_utils`) with explicit error terms.
    pub utilities: Vec<f64>,
    /// Base (leaf) probabilities in spec column order, row-major; empty with
    /// explicit error terms, which make none.
    pub base_probabilities: Vec<f64>,
    /// The uniform draw of each chooser; zeros with explicit error terms.
    pub rands: Vec<f64>,
}

/// Where a failure was reported: the nested probabilities' `utils_to_probs`
/// calls, the 0.001 sum check in `eval_nl` (`core/simulate.py:1637-1648`),
/// or the check inside `make_choices` (`core/logit.py:778-794`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureSite {
    NestedProbabilities,
    SumCheck,
    MakeChoices,
}

/// The site of each failure `eval_nl` returns, in its order: nested
/// probability failures, then at most one sum check, then `make_choices`.
fn failure_sites(failed: &[FailedRows]) -> Vec<FailureSite> {
    let mut seen_sum_check = false;
    failed
        .iter()
        .map(|f| match f.reason {
            FailureReason::ProbabilitiesDoNotSumToOne if !seen_sum_check => {
                seen_sum_check = true;
                FailureSite::SumCheck
            }
            FailureReason::ProbabilitiesDoNotSumToOne => FailureSite::MakeChoices,
            _ => FailureSite::NestedProbabilities,
        })
        .collect()
}

/// The household IDs `report_bad_choices` records for failed rows
/// (`core/logit.py:111-115`, `tracing.trace_id_for_chooser`,
/// `core/tracing.py:283-308`): the first of `household_id` and `person_id`
/// that is the index name or a column, looked up in the choosers for the sum
/// check (`trace_choosers=choosers`) and in the probabilities frame, which
/// has only the choosers' index, elsewhere. Upstream records nothing (it
/// drops the missing IDs) when neither name is found, and it records person
/// IDs when the choosers have `person_id` but not `household_id` (as
/// at-work subtours merged with `_x` and `_y` suffixes do).
fn failure_ids(choosers: &Frame, rows: &[usize], with_choosers: bool) -> Result<Vec<i64>> {
    for name in ["household_id", "person_id"] {
        if choosers.index.name.as_deref() == Some(name) {
            return Ok(rows.iter().map(|&r| choosers.index.values[r]).collect());
        }
        if with_choosers && let Some(c) = choosers.column(name) {
            let Some(v) = c.to_i64() else {
                bail!("choosers.{name} is not an integer column");
            };
            return Ok(rows.iter().map(|&r| v[r]).collect());
        }
    }
    Ok(Vec::new())
}

/// The trace label a failure is filed under.
fn failure_label(trace_label: &str, site: FailureSite) -> String {
    let base = format!("{trace_label}.eval_nl");
    match site {
        FailureSite::SumCheck => format!("{base}.bad_probs"),
        FailureSite::MakeChoices => format!("{base}.make_choices.bad_probs"),
        FailureSite::NestedProbabilities => format!("{base}.utils_to_probs"),
    }
}

/// `simple_simulate(choosers, spec, nest_spec, locals_d, want_logsums)` for
/// a nested logit model (`core/simulate.py:1836-1900`, `_simple_simulate`
/// `:1705-1833`, `eval_nl` `:1465-1702`) with one chunk:
///
/// 1. utilities from the spec and its float32 coefficients
///    ([`eval_utilities`]; skim wrappers among `locals` read the choosers,
///    as `set_skim_wrapper_targets` arranges, `:1781-1782`);
/// 2. nested exponentiated utilities, nested probabilities, and base
///    probabilities in spec column order, the logsum `ln(root)` when
///    `want_logsums` (`:1600-1633`);
/// 3. the 0.001 sum check (`:1637-1661`), then `make_choices` with one
///    uniform per chooser from the choosers' random channel (`:1672-1674`,
///    `core/logit.py:796`).
///
/// With `skip_failed_choices` on, failed rows get choice -99 and the
/// households `report_bad_choices` finds for them are recorded as skipped
/// ([`failure_ids`]); with it off a failed row is an error. Dropping unused chooser columns (`:1788-1803`) changes no value
/// and is not done.
pub fn simple_simulate_nl(
    p: &mut Pipeline,
    choosers: Rc<Frame>,
    spec: &CoefficientMatrix,
    nest: &NestSpec,
    locals: &[(String, Value)],
    want_logsums: bool,
    trace_label: &str,
) -> Result<NlResult> {
    // core/simulate.py:1858
    if choosers.is_empty() {
        bail!("{trace_label}: simple_simulate needs at least one chooser");
    }
    let n = choosers.len();
    let k = spec.columns.len();
    let utilities = eval_utilities(p, spec, choosers.clone(), locals)?;
    let skip = p.skip_failed_choices()?;
    let channel = p
        .channel_for_index(choosers.index.name.as_deref().unwrap_or(""))?
        .to_string();
    if crate::eet::enabled(p)? {
        return explicit_error_terms(
            p,
            &choosers,
            spec,
            nest,
            utilities,
            want_logsums,
            &channel,
            trace_label,
        );
    }
    // core/logit.py:796: one uniform per chooser. Nothing else draws between
    // the utilities and the choice, so drawing first gives the same values.
    let rands = p
        .rng_mut()
        .random_for_ids(&channel, &choosers.index.values, 1)
        .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
    let um = MatrixRef::new(&utilities, n, k).map_err(|e| Error::new(e.to_string()))?;
    let r = nested::eval_nl(um, &spec.columns, nest, &rands, want_logsums, skip)
        .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
    for (f, site) in r.failed.iter().zip(failure_sites(&r.failed)) {
        let ids = failure_ids(&choosers, &f.rows, site == FailureSite::SumCheck)?;
        p.record_skipped_households(&failure_label(trace_label, site), &ids);
    }
    Ok(NlResult {
        choices: r.choices,
        logsums: r.logsums,
        utilities,
        base_probabilities: r.base_probabilities,
        rands,
    })
}

/// The explicit-error-term branch of `eval_nl` (`core/simulate.py:1553-1582`):
/// `validate_utils` on the leaf utilities, `make_choices_utility_based` with
/// the nest spec (`core/logit.py:657-741`, `:558-606`), and, when asked,
/// the logsum from `compute_nested_utilities` on the validated utilities.
///
/// `validate_utils` and `make_choices_utility_based` get no
/// `trace_choosers` here, so a failed row is filed by the household or
/// person ID only when the choosers' index is one ([`failure_ids`]).
/// The result has no base probabilities, and its draws are zeros, as
/// `make_choices_utility_based` returns (`core/logit.py:736-739`).
#[allow(clippy::too_many_arguments)]
fn explicit_error_terms(
    p: &mut Pipeline,
    choosers: &Frame,
    spec: &CoefficientMatrix,
    nest: &NestSpec,
    mut utilities: Vec<f64>,
    want_logsums: bool,
    channel: &str,
    trace_label: &str,
) -> Result<NlResult> {
    use crate::eet;
    let k = spec.columns.len();
    let label = format!("{trace_label}.eval_nl");
    // core/simulate.py:1554-1556
    let zero = eet::validate_utils(&mut utilities, k, false);
    // core/simulate.py:1568-1573
    let made = eet::make_choices_utility_based_nl(
        p,
        channel,
        &choosers.index.values,
        &utilities,
        &spec.columns,
        nest,
        false,
        vec![zero],
        &label,
    )?;
    for f in &made.failed {
        let ids = failure_ids(choosers, &f.rows, false)?;
        p.record_skipped_households(&format!("{label}.{}", f.label), &ids);
    }
    // core/simulate.py:1575-1582
    let logsums = if want_logsums {
        Some(
            eet::nested_utilities_logsum(&utilities, &spec.columns, nest)
                .map_err(|e| e.context(trace_label))?,
        )
    } else {
        None
    };
    let choices = made
        .positions
        .iter()
        .map(|&c| i32::try_from(c).map_err(|_| Error::new("choice position overflows int32")))
        .collect::<Result<Vec<i32>>>()?;
    let n = choices.len();
    Ok(NlResult {
        choices,
        logsums,
        utilities,
        base_probabilities: Vec::new(),
        rands: vec![0.0; n],
    })
}

//! `simple_simulate` for multinomial logit models (`core/simulate.py`):
//! utilities from a spec, probabilities, and one choice per chooser; and
//! `simple_simulate_logsums` for multinomial and nested logit models
//! (`eval_mnl_logsums`, `eval_nl_logsums`).

use std::rc::Rc;

use tm_choice::logit::{ProbsOptions, draw_and_make_choices, utils_to_probs};
use tm_choice::nested::{NestAlternative, NestSpec, NestTree};
use tm_choice::{FailedRows, MatrixRef};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{CoefficientMatrix, Nest, NestNode};
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;

/// What [`simple_simulate_mnl`] returns besides the choices.
#[derive(Clone, Debug)]
pub struct MnlResult {
    /// Column positions into the spec's alternatives (int32), -99 for rows
    /// whose probabilities failed.
    pub choices: Vec<i32>,
    /// Utilities, row-major (`choosers x alternatives`).
    pub utilities: Vec<f64>,
    /// Probabilities, row-major.
    pub probs: Vec<f64>,
    /// The uniform draw of each chooser.
    pub rands: Vec<f64>,
}

/// `eval_utilities` (`core/simulate.py:571-780`) without sharrow: evaluate
/// each kept spec row over the choosers with `locals` (bound in order after
/// the global constants) and `df`, then multiply by the float32
/// coefficients. Returns utilities row-major.
///
/// ActivitySim sums with `np.dot`; this sums rows in spec order. The two
/// differ by less than 2e-12 (`docs/dtype-census.md` section 4).
pub fn eval_utilities(
    p: &mut Pipeline,
    spec: &CoefficientMatrix,
    choosers: Rc<Frame>,
    locals: &[(String, Value)],
) -> Result<Vec<f64>> {
    // Rows that call a method in pandas' dialect run in their `@` form
    // (see crate::steps::vehicle_expressions::PANDAS_CALL_ROWS), and
    // absolute differences are rewritten (see
    // crate::steps::school_escort_expressions::utility_expression).
    let exprs: Vec<String> = spec
        .rows
        .iter()
        .map(|r| {
            crate::steps::school_escort_expressions::utility_expression(
                crate::steps::vehicle_expressions::utility_expression(&r.expression),
            )
            .into_owned()
        })
        .collect();
    let n = choosers.len();
    let matrix = {
        let mut host = p.host();
        for (k, v) in locals {
            host.bind(k, v.clone());
        }
        let (_, matrix) = tm_expr::simulate::eval_utilities_rows(&mut host, &exprs, choosers)
            .map_err(|e| Error::new(e.to_string()).context(&spec.file))?;
        matrix
    };
    let u = tm_expr::simulate::utilities(&matrix, &spec.values, n);
    Ok(u.into_iter().flatten().collect())
}

/// The household of each chooser, for `report_bad_choices`
/// (`tracing.trace_id_for_chooser`, `core/tracing.py:283-308`): the index
/// when it is `household_id`, else the choosers' `household_id` column;
/// failing both, the same for `person_id`, as upstream falls back to it
/// (at-work subtour choosers merged with `_x` and `_y` suffixes have
/// `person_id` but no `household_id`; upstream then records person IDs).
pub fn chooser_household_ids(choosers: &Frame) -> Result<Vec<i64>> {
    if choosers.index.name.as_deref() == Some("household_id") {
        return Ok(choosers.index.values.clone());
    }
    let column = |name: &str| choosers.column(name).and_then(|c| c.to_i64());
    match column("household_id").or_else(|| {
        if choosers.index.name.as_deref() == Some("person_id") {
            Some(choosers.index.values.clone())
        } else {
            column("person_id")
        }
    }) {
        Some(v) => Ok(v),
        None => bail!(
            "choosers indexed by {:?} have no household_id column to report failed choices by",
            choosers.index.name
        ),
    }
}

fn record_failed(p: &mut Pipeline, trace_label: &str, failed: &[FailedRows], households: &[i64]) {
    for f in failed {
        let ids: Vec<i64> = f.rows.iter().map(|&r| households[r]).collect();
        p.record_skipped_households(trace_label, &ids);
    }
}

/// `simple_simulate` with an MNL model (`core/simulate.py:1836-1900`, via
/// `_simple_simulate` and `eval_mnl`, `:1307-1462`), without explicit error
/// terms or a custom chooser: utilities, `utils_to_probs`, then
/// `make_choices` with one uniform per chooser from the choosers' random
/// channel. With `skip_failed_choices` on, households of failed rows are
/// recorded as skipped and those rows get choice -99; otherwise a failed row
/// is an error.
pub fn simple_simulate_mnl(
    p: &mut Pipeline,
    choosers: Rc<Frame>,
    spec: &CoefficientMatrix,
    locals: &[(String, Value)],
    trace_label: &str,
) -> Result<MnlResult> {
    if choosers.is_empty() {
        bail!("{trace_label}: simple_simulate needs at least one chooser");
    }
    let n = choosers.len();
    let k = spec.columns.len();
    let utilities = eval_utilities(p, spec, choosers.clone(), locals)?;
    let skip = p.skip_failed_choices()?;
    let households = if skip {
        chooser_household_ids(&choosers)?
    } else {
        Vec::new()
    };
    if crate::eet::enabled(p)? {
        return mnl_explicit_error_terms(p, &choosers, utilities, k, trace_label);
    }
    let um = MatrixRef::new(&utilities, n, k).map_err(|e| Error::new(e.to_string()))?;
    let probs = utils_to_probs(um, ProbsOptions::default(), skip)
        .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
    record_failed(
        p,
        &format!("{trace_label}.utils_to_probs"),
        &probs.failed,
        &households,
    );
    let channel = p
        .channel_for_index(choosers.index.name.as_deref().unwrap_or(""))?
        .to_string();
    let pm = MatrixRef::new(&probs.probs, n, k).map_err(|e| Error::new(e.to_string()))?;
    let (choices, rands) = draw_and_make_choices(
        p.rng_mut(),
        &channel,
        &choosers.index.values,
        pm,
        false,
        skip,
    )
    .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
    record_failed(
        p,
        &format!("{trace_label}.make_choices.bad_probs"),
        &choices.failed,
        &households,
    );
    Ok(MnlResult {
        choices: choices.choices,
        utilities,
        probs: probs.probs,
        rands,
    })
}

/// The explicit-error-term branch of `eval_mnl` (`core/simulate.py:1395-1408`):
/// `validate_utils`, then `make_choices_utility_based` with no nest spec.
/// The result has no probabilities, and `rands` are zeros, as upstream
/// returns them (`core/logit.py:737-739`). Households of failed rows are
/// recorded as skipped under the labels upstream reports them by.
pub(crate) fn mnl_explicit_error_terms(
    p: &mut Pipeline,
    choosers: &Frame,
    mut utilities: Vec<f64>,
    k: usize,
    trace_label: &str,
) -> Result<MnlResult> {
    let n = choosers.len();
    let zero = crate::eet::validate_utils(&mut utilities, k, false);
    let channel = p
        .channel_for_index(choosers.index.name.as_deref().unwrap_or(""))?
        .to_string();
    let made = crate::eet::make_choices_utility_based_mnl(
        p,
        &channel,
        &choosers.index.values,
        &utilities,
        k,
        None,
        false,
        vec![zero],
        trace_label,
    )?;
    if !made.failed.is_empty() {
        crate::eet::record_failed(p, trace_label, &made.failed, choosers)?;
    }
    Ok(MnlResult {
        choices: made.positions.iter().map(|&c| c as i32).collect(),
        utilities,
        probs: Vec::new(),
        rands: vec![0.0; n],
    })
}

/// A nest tree from configuration (`config::Nest`, coefficients already
/// resolved by `eval_nest_coefficients`) as the choice kernels take it,
/// validated by `validate_nest_spec` (`core/logit.py:932-948`).
pub fn nest_spec(nest: &Nest) -> Result<NestSpec> {
    fn tree(n: &Nest) -> NestTree<f64> {
        NestTree {
            name: n.name.clone(),
            coefficient: n.coefficient,
            alternatives: n
                .alternatives
                .iter()
                .map(|a| match a {
                    NestNode::Alternative(s) => NestAlternative::Leaf(s.clone()),
                    NestNode::Nest(sub) => NestAlternative::Nest(tree(sub)),
                })
                .collect(),
        }
    }
    NestSpec::new(tree(nest)).map_err(|e| Error::new(e.to_string()))
}

/// `eval_mnl_logsums` (`core/simulate.py:1956-2017`): utilities, then
/// `log(sum(exp(utilities)))` per chooser with no shift.
pub fn eval_mnl_logsums(
    p: &mut Pipeline,
    spec: &CoefficientMatrix,
    choosers: Rc<Frame>,
    locals: &[(String, Value)],
) -> Result<Vec<f64>> {
    let n = choosers.len();
    let k = spec.columns.len();
    let u = eval_utilities(p, spec, choosers, locals)?;
    let um = MatrixRef::new(&u, n, k).map_err(|e| Error::new(e.to_string()))?;
    Ok(tm_choice::logit::mnl_logsums(um))
}

/// `eval_nl_logsums` (`core/simulate.py:2020-2096`): utilities, the nested
/// exponentiated utilities (`compute_nested_exp_utilities`), and
/// `np.log(nested_exp_utilities.root)` per chooser. No random draws.
pub fn eval_nl_logsums(
    p: &mut Pipeline,
    spec: &CoefficientMatrix,
    choosers: Rc<Frame>,
    nest: &NestSpec,
    locals: &[(String, Value)],
) -> Result<Vec<f64>> {
    let n = choosers.len();
    let k = spec.columns.len();
    let u = eval_utilities(p, spec, choosers, locals)?;
    let um = MatrixRef::new(&u, n, k).map_err(|e| Error::new(e.to_string()))?;
    tm_choice::nested::nl_logsums(um, &spec.columns, nest)
        .map_err(|e| Error::new(e.to_string()).context(&spec.file))
}

/// `simple_simulate_logsums` (`core/simulate.py:2099-2230`) with one chunk:
/// [`eval_nl_logsums`] when a nest spec is given, else
/// [`eval_mnl_logsums`]. Skim wrappers among `locals` read the choosers
/// (`set_skim_wrapper_targets(choosers, skims)`, `:2120-2121`); dropping
/// unused chooser columns (`:2129-2141`) does not change any value and is
/// not done.
pub fn simple_simulate_logsums(
    p: &mut Pipeline,
    choosers: Rc<Frame>,
    spec: &CoefficientMatrix,
    nest: Option<&NestSpec>,
    locals: &[(String, Value)],
) -> Result<Vec<f64>> {
    // core/simulate.py:2191
    if choosers.is_empty() {
        bail!("simple_simulate_logsums needs at least one chooser");
    }
    match nest {
        Some(nest) => eval_nl_logsums(p, spec, choosers, nest, locals),
        None => eval_mnl_logsums(p, spec, choosers, locals),
    }
}

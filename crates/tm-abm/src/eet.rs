//! Explicit error terms (`use_explicit_error_terms`, added in ActivitySim
//! 1.6; `core/configuration/top.py:784-795`).
//!
//! With the setting on, a logit choice is made by drawing a Gumbel error
//! term for every chooser and alternative, adding it to the utility, and
//! taking the alternative with the greatest total, instead of drawing one
//! uniform against cumulative probabilities. The utilities are the same;
//! only the draw changes (`docs/dev-guide/explicit-error-terms.md`).
//!
//! What is ported here:
//!
//! - [`validate_utils`] (`core/logit.py:212-275`): utilities at or below
//!   `UTIL_MIN` become `UTIL_UNAVAILABLE`, and rows with nothing available
//!   are reported.
//! - [`make_choices_utility_based_mnl`] (`core/logit.py:609-741`, the MNL
//!   branch): the no-available-alternative check and the Gumbel argmax of
//!   `Random.gumbel_choice_positions_for_df` (`core/random.py:426-520`,
//!   `:1066-1091`), with or without draws keyed to alternative IDs
//!   (`alt_nrs_df` and `n_rands`).
//! - [`make_choices_utility_based_nl`] (`core/logit.py:452-606`, the nested
//!   branch): Galichon's exact nested logit error terms, a log
//!   positive-stable draw per nest node ([`log_positive_stable`]) plus a
//!   scaled Gumbel per leaf, and the argmax of utility plus error.
//! - [`nested_utilities_logsum`] (`core/simulate.py:1141-1178`): the logsum
//!   `eval_nl` returns under EET, from the validated utilities.
//! - [`utils_to_logsums`] (`core/logit.py:175-209`): the logsum
//!   `interaction_sample_simulate` returns under EET.
//!
//! Every model step of `prototype_mtc` has its EET path. A path that is not
//! ported refuses the setting through [`refuse`], so a run never mixes the
//! two methods silently.

use tm_choice::nested::{NestKind, NestSpec};
use tm_choice::numsum::np_row_sum as numpy_row_sum;

use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;

/// `EXP_UTIL_MIN` (`core/logit.py:26`).
pub const EXP_UTIL_MIN: f64 = 1e-300;
/// `UTIL_LARGE_ENOUGH` (`core/logit.py:37`): the utility forced on the
/// first alternative of a row with nothing available when zero
/// probabilities are allowed.
pub const UTIL_LARGE_ENOUGH: f64 = 3.0;
/// `MASKED_ALT_ID` (`core/random.py:24`): an alternative-number cell that
/// holds no alternative.
pub const MASKED_ALT_ID: i64 = -999;

/// `UTIL_MIN = np.log(EXP_UTIL_MIN)` (`core/logit.py:29`).
pub fn util_min() -> f64 {
    tm_core::math::ln(EXP_UTIL_MIN)
}

/// `UTIL_UNAVAILABLE = 1000.0 * (UTIL_MIN - 1.0)` (`core/logit.py:30`).
pub fn util_unavailable() -> f64 {
    1000.0 * (util_min() - 1.0)
}

/// Whether `use_explicit_error_terms` is on (default false).
pub fn enabled(p: &Pipeline) -> Result<bool> {
    match p.config().settings().get("use_explicit_error_terms") {
        None => Ok(false),
        Some(v) if v.is_null() => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| {
            Error::new(format!(
                "settings.yaml: use_explicit_error_terms must be true or false, not {v:?}"
            ))
        }),
    }
}

/// Stop with a clear message when explicit error terms are on and `what`
/// has no EET port yet.
pub fn refuse(p: &Pipeline, what: &str) -> Result<()> {
    if enabled(p)? {
        bail!("use_explicit_error_terms is on, and its path is not ported for {what}");
    }
    Ok(())
}

/// Rows that failed a check, by the message ActivitySim reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Failed {
    pub label: &'static str,
    pub rows: Vec<usize>,
}

/// `validate_utils` (`core/logit.py:212-275`) on a row-major `n x k`
/// matrix, in place: values at or below `UTIL_MIN` become
/// `UTIL_UNAVAILABLE` (`:255`). Unless `allow_zero_probs`, rows whose NumPy
/// row sum is at or below `k * UTIL_UNAVAILABLE` are returned
/// (`:257-270`, "all probabilities are zero").
pub fn validate_utils(utils: &mut [f64], k: usize, allow_zero_probs: bool) -> Failed {
    let min = util_min();
    let unavailable = util_unavailable();
    for u in utils.iter_mut() {
        // np.putmask(utils_arr, utils_arr <= UTIL_MIN, UTIL_UNAVAILABLE)
        if *u <= min {
            *u = unavailable;
        }
    }
    let mut rows = Vec::new();
    if !allow_zero_probs && k > 0 {
        let limit = k as f64 * unavailable;
        for (i, row) in utils.chunks_exact(k).enumerate() {
            if numpy_row_sum(row) <= limit {
                rows.push(i);
            }
        }
    }
    Failed {
        label: "validate_utils.zero_prob_utils",
        rows,
    }
}

/// `AltsContext` (`core/logit.py:43-67`): the range of alternative IDs a
/// choice's error terms are keyed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AltsContext {
    pub min_alt_id: i64,
    pub max_alt_id: i64,
}

impl AltsContext {
    /// `AltsContext.from_series` (`core/logit.py:50-54`).
    pub fn from_ids(ids: &[i64]) -> Option<AltsContext> {
        Some(AltsContext {
            min_alt_id: *ids.iter().min()?,
            max_alt_id: *ids.iter().max()?,
        })
    }

    /// `n_alts_to_cover_max_id` (`core/logit.py:64-67`): `max_alt_id + 1`.
    pub fn n_alts_to_cover_max_id(&self) -> usize {
        (self.max_alt_id + 1).max(0) as usize
    }
}

/// Alternative numbers keyed to a stable universe of alternatives: the
/// `alt_nrs_df` and `n_rands` arguments of `gumbel_choice_positions_for_df`.
#[derive(Clone, Copy, Debug)]
pub struct AltNumbers<'a> {
    /// Row-major `n x k`: the alternative number of each utility cell, or
    /// [`MASKED_ALT_ID`].
    pub numbers: &'a [i64],
    /// Uniform draws per chooser (`AltsContext.n_alts_to_cover_max_id`).
    pub n_rands: usize,
}

/// `np.argmax` of one row: the first maximum, or the first NaN.
fn argmax(values: impl Iterator<Item = f64>) -> usize {
    let mut best = 0;
    let mut best_v = f64::NEG_INFINITY;
    for (j, v) in values.enumerate() {
        if v.is_nan() {
            return j;
        }
        if j == 0 || v > best_v {
            best = j;
            best_v = v;
        }
    }
    best
}

/// `gumbel_choice_positions_for_df` (`core/random.py:426-520`): per
/// chooser, `n_rands` uniforms from the chooser's stream (advancing its
/// offset by `n_rands`), then the position of the greatest
/// `utility - log(-log(uniform))`. With alternative numbers, cell `j` uses
/// uniform `numbers[j]`, masked cells are never chosen, and a row with
/// every cell masked returns position 0 (`:505-519`).
pub fn gumbel_choice_positions(
    p: &mut Pipeline,
    channel: &str,
    ids: &[i64],
    utils: &[f64],
    k: usize,
    alt_numbers: Option<AltNumbers>,
) -> Result<Vec<usize>> {
    let n = ids.len();
    if utils.len() != n * k {
        bail!(
            "gumbel choice: {} utilities for {n} choosers and {k} alternatives",
            utils.len()
        );
    }
    let ln = tm_core::math::ln;
    let n_rands = match alt_numbers {
        // random.py:478-490
        Some(a) => {
            if a.numbers.len() != n * k {
                bail!("gumbel choice: alternative numbers do not match the utilities");
            }
            if let Some(bad) = a.numbers.iter().find(|&&x| x < 0 && x != MASKED_ALT_ID) {
                bail!(
                    "alt_nrs contains negative values other than the {MASKED_ALT_ID} sentinel: {bad}"
                );
            }
            if let Some(bad) = a.numbers.iter().find(|&&x| x >= a.n_rands as i64) {
                // NumPy would raise IndexError indexing row_randoms.
                bail!(
                    "alternative number {bad} is outside the {} draws",
                    a.n_rands
                );
            }
            a.n_rands
        }
        // random.py:491-497
        None => k,
    };
    let rands = p
        .rng_mut()
        .random_for_ids(channel, ids, n_rands)
        .map_err(|e| Error::new(e.to_string()))?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let row = &utils[i * k..(i + 1) * k];
        let r = &rands[i * n_rands..(i + 1) * n_rands];
        match alt_numbers {
            // random.py:503-506: utility_row - np.log(-np.log(row_randoms))
            None => out.push(argmax(row.iter().zip(r).map(|(&u, &x)| u - ln(-ln(x))))),
            // random.py:507-519
            Some(a) => {
                let nrs = &a.numbers[i * k..(i + 1) * k];
                let active: Vec<usize> = (0..k).filter(|&j| nrs[j] != MASKED_ALT_ID).collect();
                if active.is_empty() {
                    out.push(0);
                    continue;
                }
                let best = argmax(active.iter().map(|&j| row[j] - ln(-ln(r[nrs[j] as usize]))));
                out.push(active[best]);
            }
        }
    }
    Ok(out)
}

/// What [`make_choices_utility_based_mnl`] returns.
#[derive(Clone, Debug, Default)]
pub struct EetChoices {
    /// The chosen column position per chooser.
    pub positions: Vec<usize>,
    /// Rows reported as failed (only with `skip_failed_choices`; without it
    /// a failure is an error).
    pub failed: Vec<Failed>,
}

/// The MNL path of `make_choices_utility_based` (`core/logit.py:657-741`)
/// on utilities that have been through [`validate_utils`]: unless
/// `allow_zero_probs`, rows with no utility above `UTIL_MIN` are reported
/// (`:705-716`); then [`gumbel_choice_positions`] (`:609-648`, `:717-726`).
/// `failed` carries rows already reported by [`validate_utils`]; with
/// `skip_failed_choices` off any failure is an error, as
/// `report_bad_choices` raises (`:171-172`).
#[allow(clippy::too_many_arguments)]
pub fn make_choices_utility_based_mnl(
    p: &mut Pipeline,
    channel: &str,
    ids: &[i64],
    utils: &[f64],
    k: usize,
    alt_numbers: Option<AltNumbers>,
    allow_zero_probs: bool,
    failed: Vec<Failed>,
    trace_label: &str,
) -> Result<EetChoices> {
    let failed = report_unavailable(p, ids, utils, k, allow_zero_probs, failed, trace_label)?;
    let positions = gumbel_choice_positions(p, channel, ids, utils, k, alt_numbers)?;
    Ok(EetChoices { positions, failed })
}

/// The checks `make_choices_utility_based` makes before any draw
/// (`core/logit.py:705-716`): unless `allow_zero_probs`, rows with no
/// utility above `UTIL_MIN` are reported; with `skip_failed_choices` off
/// any failure, these or the ones passed in, is an error.
fn report_unavailable(
    p: &Pipeline,
    ids: &[i64],
    utils: &[f64],
    k: usize,
    allow_zero_probs: bool,
    mut failed: Vec<Failed>,
    trace_label: &str,
) -> Result<Vec<Failed>> {
    if utils.len() != ids.len() * k {
        bail!(
            "{trace_label}: {} utilities for {} choosers and {k} alternatives",
            utils.len(),
            ids.len()
        );
    }
    let skip = p.skip_failed_choices()?;
    if !allow_zero_probs {
        let min = util_min();
        let rows: Vec<usize> = (0..ids.len())
            .filter(|&i| !utils[i * k..(i + 1) * k].iter().any(|&u| u > min))
            .collect();
        failed.push(Failed {
            label: "make_choices_utility_based.no_available_alts",
            rows,
        });
    }
    failed.retain(|f| !f.rows.is_empty());
    if !skip && let Some(f) = failed.first() {
        bail!(
            "{trace_label}.{}: {} of {} rows have no available alternative",
            f.label,
            f.rows.len(),
            ids.len()
        );
    }
    Ok(failed)
}

/// `np.isclose(a, b)` with its defaults (`rtol=1e-05`, `atol=1e-08`).
fn isclose(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-8 + 1e-5 * b.abs()
}

/// The log of a positive-stable variate for one chooser, from its two
/// uniforms (`_log_positive_stable_for_df`, `core/logit.py:452-479`), with
/// the operations in NumPy's order. A nest coefficient close to 1 gives 0
/// (`:462-466`); the caller still draws both uniforms.
pub fn log_positive_stable(alpha: f64, u0: f64, u1: f64) -> f64 {
    use tm_core::math::{ln, sin};
    // core/logit.py:462-466
    if isclose(alpha, 1.0) {
        return 0.0;
    }
    // core/logit.py:455: np.finfo(np.float64).eps
    let eps = f64::EPSILON;
    // core/logit.py:468-469: np.clip(x, eps, 1 - eps)
    let clip = |x: f64| x.max(eps).min(1.0 - eps);
    let angle_uniform = clip(u0);
    let exp_uniform = clip(u1);
    // core/logit.py:471-472
    let u = eps + (std::f64::consts::PI - 2.0 * eps) * angle_uniform;
    let w = -ln(exp_uniform);
    // core/logit.py:474-478, evaluated left to right.
    ln(sin(alpha * u)) - ln(sin(u)) / alpha
        + ((1.0 - alpha) / alpha) * (ln(sin((1.0 - alpha) * u)) - ln(w))
}

/// `sample_nested_logit_exact_leaf_error_terms` (`core/logit.py:500-555`):
/// the error term of every leaf for every chooser, row-major `n x k` in the
/// order of `names` (the utilities' columns).
///
/// For each node below the root, in the tree's pre-order, every chooser
/// draws two uniforms from its stream; the node's log positive-stable
/// variate, times the node's product of coefficients, is added to each leaf
/// under it (`:510-536`). Then every chooser draws `k` uniforms, one
/// Gumbel per column, each scaled by its leaf's product of coefficients and
/// added (`:538-553`). The root's coefficient must be 1 (`:513-516`).
pub fn nested_logit_error_terms(
    p: &mut Pipeline,
    channel: &str,
    ids: &[i64],
    names: &[String],
    nest: &NestSpec,
) -> Result<Vec<f64>> {
    let ln = tm_core::math::ln;
    let n = ids.len();
    let k = names.len();
    let col = |name: &str| -> Result<usize> {
        names.iter().position(|c| c == name).ok_or_else(|| {
            Error::new(format!(
                "nested logit error terms: leaf {name} is not among the utilities' columns"
            ))
        })
    };
    // core/logit.py:1077-1090: the leaves under each node, in leaf pre-order.
    let leaves = nest.each_nest(NestKind::Leaf, false);
    let mut children: Vec<(String, Vec<usize>)> = Vec::new();
    for leaf in &leaves {
        for ancestor in &leaf.ancestors {
            if *ancestor == leaf.name {
                continue;
            }
            let c = col(&leaf.name)?;
            match children.iter_mut().find(|(a, _)| a == ancestor) {
                Some((_, v)) => v.push(c),
                None => children.push((ancestor.clone(), vec![c])),
            }
        }
    }
    let mut error = vec![0.0; n * k];
    for (i, node) in nest.each_nest(NestKind::All, false).iter().enumerate() {
        // core/logit.py:511-516
        if i == 0 {
            if !isclose(node.coefficient, 1.0) {
                bail!("EET for nested logit requires root coefficient of 1.0");
            }
            continue;
        }
        if node.is_leaf() {
            continue;
        }
        // core/logit.py:520-523, :457-460: two uniforms per chooser.
        let rands = p
            .rng_mut()
            .random_for_ids(channel, ids, 2)
            .map_err(|e| Error::new(e.to_string()))?;
        // core/logit.py:524-528: a node with no leaf discards its draw.
        let Some((_, cols)) = children.iter().find(|(a, _)| *a == node.name) else {
            continue;
        };
        for r in 0..n {
            let term = node.product_of_coefficients
                * log_positive_stable(node.coefficient, rands[2 * r], rands[2 * r + 1]);
            // core/logit.py:531-532
            for &c in cols {
                error[r * k + c] += term;
            }
        }
    }
    // core/logit.py:482-497: each column's leaf path coefficient.
    let mut coefficients = Vec::with_capacity(k);
    let mut missing = Vec::new();
    for name in names {
        match leaves.iter().find(|l| l.name == *name) {
            Some(l) => coefficients.push(l.product_of_coefficients),
            None => missing.push(name.clone()),
        }
    }
    if !missing.is_empty() {
        bail!("leaf alternatives missing from nest spec: {missing:?}");
    }
    // core/logit.py:538-553: gumbel_for_df (core/random.py:302-344),
    // -log(-log(u)), times the leaf's coefficient, added to the error.
    let rands = p
        .rng_mut()
        .random_for_ids(channel, ids, k)
        .map_err(|e| Error::new(e.to_string()))?;
    for r in 0..n {
        for c in 0..k {
            let gumbel = -ln(-ln(rands[r * k + c]));
            error[r * k + c] += gumbel * coefficients[c];
        }
    }
    Ok(error)
}

/// The nested logit path of `make_choices_utility_based`
/// (`core/logit.py:657-741` with `make_choices_explicit_error_term_nl`,
/// `:558-606`) on leaf utilities that have been through
/// [`validate_utils`]: the availability check of
/// [`make_choices_utility_based_mnl`], then [`nested_logit_error_terms`]
/// added to the utilities and the position of each row's maximum
/// (`np.argmax`: the first maximum, or the first NaN).
#[allow(clippy::too_many_arguments)]
pub fn make_choices_utility_based_nl(
    p: &mut Pipeline,
    channel: &str,
    ids: &[i64],
    utils: &[f64],
    names: &[String],
    nest: &NestSpec,
    allow_zero_probs: bool,
    failed: Vec<Failed>,
    trace_label: &str,
) -> Result<EetChoices> {
    let k = names.len();
    let failed = report_unavailable(p, ids, utils, k, allow_zero_probs, failed, trace_label)?;
    let error = nested_logit_error_terms(p, channel, ids, names, nest)?;
    // core/logit.py:592-605: error terms plus utilities, then argmax.
    let positions = (0..ids.len())
        .map(|r| argmax((0..k).map(|c| error[r * k + c] + utils[r * k + c])))
        .collect();
    Ok(EetChoices { positions, failed })
}

/// pandas `DataFrame.sum(axis=1)` (skipna): NaN counts as zero, terms left
/// to right.
fn pandas_row_sum(row: &[f64]) -> f64 {
    row.iter()
        .fold(0.0, |acc, &x| if x.is_nan() { acc } else { acc + x })
}

/// The logsum `eval_nl` returns with explicit error terms: the root column
/// of `compute_nested_utilities` (`core/simulate.py:1141-1178`, used at
/// `:1577-1582`) on the validated leaf utilities. A leaf is its utility
/// over its product of coefficients; a node is its coefficient times the
/// log of the pandas row sum of its alternatives' exponentiated values.
pub fn nested_utilities_logsum(
    utils: &[f64],
    names: &[String],
    nest: &NestSpec,
) -> Result<Vec<f64>> {
    use tm_core::math::{exp, ln};
    let k = names.len();
    if k == 0 || !utils.len().is_multiple_of(k) {
        bail!(
            "nested utilities: {} utilities for {k} columns",
            utils.len()
        );
    }
    let n = utils.len() / k;
    let mut done: Vec<(String, Vec<f64>)> = Vec::new();
    for node in nest.each_nest(NestKind::All, true) {
        let values: Vec<f64> = match &node.alternatives {
            // core/simulate.py:1167-1170
            None => {
                let Some(c) = names.iter().position(|x| *x == node.name) else {
                    bail!("nested utilities: no utility column for leaf {}", node.name);
                };
                (0..n)
                    .map(|r| utils[r * k + c] / node.product_of_coefficients)
                    .collect()
            }
            // core/simulate.py:1171-1176: post-order, so the alternatives
            // are done.
            Some(alts) => {
                let mut cols: Vec<&Vec<f64>> = Vec::with_capacity(alts.len());
                for a in alts {
                    match done.iter().find(|(name, _)| name == a) {
                        Some((_, v)) => cols.push(v),
                        None => bail!("nested utilities: no column {a}"),
                    }
                }
                let mut buf = Vec::with_capacity(cols.len());
                (0..n)
                    .map(|r| {
                        buf.clear();
                        buf.extend(cols.iter().map(|v| exp(v[r])));
                        node.coefficient * ln(pandas_row_sum(&buf))
                    })
                    .collect()
            }
        };
        done.push((node.name.clone(), values));
    }
    let root = &nest.root().name;
    done.into_iter()
        .find(|(name, _)| name == root)
        .map(|(_, v)| v)
        .ok_or_else(|| Error::new("nested utilities: no root column"))
}

/// `utils_to_logsums` (`core/logit.py:175-209`) on a row-major `n x k`
/// matrix: exponentiate, clip to `[EXP_UTIL_MIN, inf]`, set values equal to
/// `EXP_UTIL_MIN` to zero, and take the log of NumPy's row sum.
pub fn utils_to_logsums(utils: &[f64], k: usize) -> Vec<f64> {
    use tm_core::math::{exp, ln};
    if k == 0 {
        return Vec::new();
    }
    let mut buf = vec![0.0; k];
    utils
        .chunks_exact(k)
        .map(|row| {
            for (b, &u) in buf.iter_mut().zip(row) {
                // core/logit.py:199: np.clip to [EXP_UTIL_MIN, inf]; NaN
                // stays NaN.
                let e = exp(u);
                let e = if e < EXP_UTIL_MIN { EXP_UTIL_MIN } else { e };
                // core/logit.py:201
                *b = if e == EXP_UTIL_MIN { 0.0 } else { e };
            }
            // core/logit.py:203-204
            ln(numpy_row_sum(&buf))
        })
        .collect()
}

/// Record the households of failed rows as skipped, under
/// `{trace_label}.{label}` as `report_bad_choices` names them.
pub fn record_failed(
    p: &mut Pipeline,
    trace_label: &str,
    failed: &[Failed],
    choosers: &tm_expr::value::Frame,
) -> Result<()> {
    if failed.is_empty() {
        return Ok(());
    }
    let households = crate::steps::simulate::chooser_household_ids(choosers)?;
    for f in failed {
        let ids: Vec<i64> = f.rows.iter().map(|&r| households[r]).collect();
        p.record_skipped_households(&format!("{trace_label}.{}", f.label), &ids);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn util_min_is_numpys() {
        // np.log(1e-300) and 1000.0 * (np.log(1e-300) - 1.0) in NumPy 2.2.6.
        assert_eq!(util_min(), -690.7755278982137);
        assert_eq!(util_unavailable(), -691775.5278982137);
    }

    #[test]
    fn validate_marks_unavailable_and_empty_rows() {
        let mut u = vec![-1000.0, 0.5, -700.0, -800.0];
        let f = validate_utils(&mut u, 2, false);
        assert_eq!(u[0], util_unavailable());
        assert_eq!(u[1], 0.5);
        assert_eq!(f.rows, vec![1]);
        let f = validate_utils(&mut u, 2, true);
        assert!(f.rows.is_empty());
    }

    #[test]
    fn argmax_is_numpys() {
        assert_eq!(argmax([1.0, 3.0, 3.0, 2.0].into_iter()), 1);
        assert_eq!(argmax([1.0, f64::NAN, 3.0].into_iter()), 1);
        assert_eq!(
            argmax([f64::NEG_INFINITY, f64::NEG_INFINITY].into_iter()),
            0
        );
    }
}

//! `interaction_sample` (`core/interaction_sample.py:1005-1170`) with the
//! default `inverse_cdf` method: utilities of every alternative for every
//! chooser from an interaction spec, probabilities, `sample_size` draws per
//! chooser, pick counts, and the sample in canonical order.

use std::rc::Rc;

use tm_choice::logit::{ProbsOptions, utils_to_probs};
use tm_choice::sample::{
    Sample, canonical_order, collapse_duplicates, make_sample_choices, zero_prob_rows,
};
use tm_choice::{FailedRows, MatrixRef};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::CoefficientMatrix;
use crate::error::{Error, Result, bail};
use crate::location::frames::{drop_unused_columns, interaction_dataset, is_monotonic_increasing};
use crate::pipeline::Pipeline;
use crate::steps::simulate::chooser_household_ids;

/// The rows of a one-column interaction spec as the evaluator takes them:
/// the expression and its float32 coefficient as a Python float.
pub fn interaction_rows(spec: &CoefficientMatrix) -> Result<Vec<(String, f64)>> {
    // core/interaction_sample.py:558-559, core/interaction_sample_simulate.py:127-128
    if spec.columns.len() != 1 {
        bail!(
            "{}: spec must have only one column (have {:?})",
            spec.file,
            spec.columns
        );
    }
    Ok(spec
        .rows
        .iter()
        .zip(&spec.values)
        // Rows that call a method in pandas' dialect run in their `@` form
        // (see crate::steps::vehicle_expressions::PANDAS_CALL_ROWS), and
        // absolute differences are rewritten (see
        // crate::steps::school_escort_expressions::utility_expression).
        .map(|(r, v)| {
            (
                crate::steps::school_escort_expressions::utility_expression(
                    crate::steps::vehicle_expressions::utility_expression(&r.expression),
                )
                .into_owned(),
                f64::from(v[0]),
            )
        })
        .collect())
}

/// The expressions of a spec, for [`drop_unused_columns`].
pub fn spec_expressions(spec: &CoefficientMatrix) -> Vec<&str> {
    spec.rows.iter().map(|r| r.expression.as_str()).collect()
}

/// `eval_interaction_utilities` (`core/interaction_simulate.py:211-380`)
/// over `df` with the global constants and `locals` (`{**global_constants,
/// **locals_d}`, `:215`). Returns one float64 utility per row of `df`.
pub fn eval_interaction_utilities(
    p: &mut Pipeline,
    spec: &CoefficientMatrix,
    df: Rc<Frame>,
    locals: &[(String, Value)],
) -> Result<Vec<f64>> {
    let rows = interaction_rows(spec)?;
    let mut host = p.host();
    for (k, v) in locals {
        host.bind(k, v.clone());
    }
    let (_, utility) = tm_expr::interaction::eval_interaction_utilities(&mut host, &rows, df)
        .map_err(|e| Error::new(e.to_string()).context(&spec.file))?;
    Ok(utility)
}

/// Record the households of failed chooser rows as skipped
/// (`report_bad_choices` with `skip_failed_choices`, `core/logit.py:132-169`).
pub fn record_failed_rows(
    p: &mut Pipeline,
    trace_label: &str,
    failed: &[FailedRows],
    choosers: &Frame,
) -> Result<()> {
    if failed.is_empty() {
        return Ok(());
    }
    let households = chooser_household_ids(choosers)?;
    for f in failed {
        let ids: Vec<i64> = f.rows.iter().map(|&r| households[r]).collect();
        p.record_skipped_households(trace_label, &ids);
    }
    Ok(())
}

/// `resolve_sample_method` (`core/interaction_sample.py:57-92`) for the
/// settings this engine supports: `sample_method` unset (or
/// `inverse_cdf`) and `use_explicit_error_terms` off. Anything else is
/// refused.
pub fn require_inverse_cdf(p: &Pipeline) -> Result<()> {
    let s = p.config().settings();
    if s.get("use_explicit_error_terms")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        bail!("use_explicit_error_terms is on; only the inverse_cdf sampling path is ported");
    }
    match s.get("sample_method") {
        None => Ok(()),
        Some(v) if v.is_null() => Ok(()),
        Some(v) if v.as_str() == Some("inverse_cdf") => Ok(()),
        Some(v) => bail!(
            "sample_method {:?} is not supported; only inverse_cdf is ported",
            v.as_str().unwrap_or("(not a string)")
        ),
    }
}

/// How [`interaction_sample`] draws its sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleMethod {
    /// `sample_size` draws with replacement against cumulative probabilities.
    InverseCdf,
    /// One Bernoulli draw per chooser and alternative (`make_sample_choices_poisson`).
    Poisson,
}

/// `resolve_sample_method` (`core/interaction_sample.py:57-92`) from the
/// run settings: `sample_method`, or when it is unset `poisson` with
/// explicit error terms and `inverse_cdf` without (`:83-86`).
///
/// Refused: `eet` sampling, and `poisson` without explicit error terms
/// (neither has a reference case), and
/// `bias_location_choice_logsums_for_poisson_sampling` (`maybe_bias_logsums`,
/// `abm/models/util/bias_logsums.py:16-50`, not ported). A model's own
/// `compute_settings.sample_method` is not read.
pub fn resolve_sample_method(p: &Pipeline) -> Result<SampleMethod> {
    let eet = crate::eet::enabled(p)?;
    let s = p.config().settings();
    let method = match s.get("sample_method") {
        None => None,
        Some(v) if v.is_null() => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| Error::new("settings.yaml: sample_method is not a string"))?,
        ),
    };
    let method = match method {
        // core/interaction_sample.py:83-86
        None if eet => SampleMethod::Poisson,
        None => SampleMethod::InverseCdf,
        Some("inverse_cdf") => SampleMethod::InverseCdf,
        Some("poisson") if eet => SampleMethod::Poisson,
        Some("poisson") => {
            bail!("sample_method poisson is supported only with use_explicit_error_terms")
        }
        Some(other) => bail!(
            "sample_method {other:?} is not supported; inverse_cdf, and poisson with explicit error terms, are ported"
        ),
    };
    if method == SampleMethod::Poisson
        && s.get("bias_location_choice_logsums_for_poisson_sampling")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        bail!("bias_location_choice_logsums_for_poisson_sampling is not supported");
    }
    Ok(method)
}

/// The alternatives' places in a larger, stable universe of alternatives
/// (`stable_alt_positions` and `n_total_alts`): with explicit error terms,
/// each chooser draws one uniform for every alternative of the universe and
/// keeps those of the active alternatives, so a zone's draw does not depend
/// on which other zones are available (`core/random.py:253-300`).
#[derive(Clone, Copy, Debug)]
pub struct StableAlts<'a> {
    /// For each active alternative, in order, its position in the universe.
    pub positions: &'a [usize],
    /// The size of the universe.
    pub n_total: usize,
}

/// What [`interaction_sample`] needs besides the run state.
pub struct SampleCall<'a> {
    /// One row per chooser, index ascending and unique.
    pub choosers: &'a Frame,
    /// One row per alternative, indexed by alternative ID.
    pub alternatives: &'a Frame,
    /// A one-column interaction spec with float32 coefficients.
    pub spec: &'a CoefficientMatrix,
    pub sample_size: usize,
    /// Name of the sampled-alternative column (`alt_col_name`).
    pub alt_col_name: &'a str,
    pub allow_zero_probs: bool,
    /// Whether a skim wrapper reads the interaction table, so the
    /// alternatives' index is copied into a column of the same name
    /// (`:561-565`).
    pub uses_skims: bool,
    /// Names the spec can see, after the global constants.
    pub locals: &'a [(String, Value)],
    pub trace_label: &'a str,
    /// With explicit error terms, the alternatives' places in the stable
    /// universe their Poisson draws are keyed to; `None` keys them to the
    /// alternatives' own positions. Ignored by inverse-CDF sampling
    /// (`core/interaction_sample.py:1101-1107`).
    pub stable_alts: Option<StableAlts<'a>>,
}

/// `interaction_sample` (`core/interaction_sample.py:1005-1170`) with one
/// chunk and `inverse_cdf` or `poisson` sampling ([`resolve_sample_method`]).
///
/// - With inverse-CDF sampling the sample size is clamped to the number of
///   alternatives (`:1109-1112`); Poisson sampling keeps it, as the rate of
///   its inclusion probabilities.
/// - Choosers and alternatives lose the columns the spec does not name
///   (`drop_unused_columns`, `:588-612`), then every chooser meets every
///   alternative (`interaction_dataset`, `:638-644`).
/// - Utilities are summed term by term (`eval_interaction_utilities`),
///   reshaped to one row per chooser, and turned into probabilities with
///   `overflow_protection = not allow_zero_probs` (`:826-833`).
/// - Inverse CDF: `make_sample_choices` (`:360-451`) draws `sample_size`
///   uniforms per chooser from the choosers' random channel; then pick
///   counts and de-duplication (`:960-975`).
/// - Poisson: [`poisson_sample`] (`:907-952`, `make_sample_choices_poisson`
///   `:208-357`); every pick count is 1 (`:957-958`).
/// - Float32 probabilities and uint32 pick counts (`:997-1000`), and the
///   canonical order: by chooser, then by alternative (`:1167-1168`).
///
/// A zero sample size keeps every alternative with probability and
/// pick count one and consumes no draw (core/interaction_sample.py:796-822).
pub fn interaction_sample(p: &mut Pipeline, call: &SampleCall<'_>) -> Result<Sample> {
    interaction_sample_observed(p, call, None)
}

/// Observation of the draws actually used to select alternatives. Data
/// are in chooser-major order. Recording never asks the generator for a draw.
pub struct SampleDraws {
    pub index_name: String,
    pub ids: Vec<i64>,
    pub count: usize,
    pub values: Vec<f64>,
}

/// Opt-in records of the intermediate tables used for accessibility.
#[derive(Default)]
pub struct SampleTrace {
    pub draws: Vec<SampleDraws>,
    pub samples: Vec<tm_core::table::Table>,
}

impl SampleTrace {
    pub(crate) fn record(&mut self, name: &str, f: Frame) -> Result<()> {
        self.samples
            .push(crate::pipeline::table_from_frame(name, &f)?);
        Ok(())
    }
}

/// interaction_sample.py:796-822 uses integer columns for the
/// full-alternative path. Preserve these dtypes for the model's actual
/// preprocessor and simulation frames, as well as for observers.
pub(crate) fn sample_columns<'a>(
    name: &'a str,
    ids: &[i32],
    prob: &[f32],
    counts: &[u32],
    full: bool,
) -> Vec<(&'a str, tm_core::table::Column)> {
    use tm_core::table::Column;
    if full {
        vec![
            (
                name,
                Column::I64(ids.iter().map(|&v| i64::from(v)).collect()),
            ),
            (
                "prob",
                Column::I64(prob.iter().map(|&v| v as i64).collect()),
            ),
            (
                "pick_count",
                Column::I64(counts.iter().map(|&v| i64::from(v)).collect()),
            ),
        ]
    } else {
        vec![
            (name, Column::I32(ids.to_vec())),
            ("prob", Column::F32(prob.to_vec())),
            ("pick_count", Column::U32(counts.to_vec())),
        ]
    }
}

/// Both paths value the same alternatives. Accessibility ends after
/// evaluating the destination logsum, without drawing a final destination.
pub(crate) enum DestinationRun<'a> {
    Choose,
    Logsums(Option<&'a mut SampleTrace>),
}
impl DestinationRun<'_> {
    pub(crate) fn trace(&mut self) -> Option<&mut SampleTrace> {
        match self {
            Self::Choose => None,
            Self::Logsums(trace) => trace.as_deref_mut(),
        }
    }
    pub(crate) fn logsums_only(&self) -> bool {
        matches!(self, Self::Logsums(_))
    }
}

pub(crate) fn interaction_sample_observed(
    p: &mut Pipeline,
    call: &SampleCall<'_>,
    trace: Option<&mut SampleTrace>,
) -> Result<Sample> {
    let trace_label = format!("{}.interaction_sample", call.trace_label);
    // core/interaction_sample.py:1095-1096
    if !is_monotonic_increasing(&call.choosers.index.values) {
        bail!("{trace_label}: choosers index is not monotonic increasing");
    }
    let method = resolve_sample_method(p)?;
    let n_alts = call.alternatives.len();
    // core/interaction_sample.py:1109-1112: only the with-replacement
    // methods clamp the sample size.
    let sample_size = match method {
        SampleMethod::InverseCdf => call.sample_size.min(n_alts),
        SampleMethod::Poisson => call.sample_size,
    };
    if n_alts == 0 {
        bail!("{trace_label}: no alternatives");
    }
    // core/interaction_sample.py:545
    if call.choosers.is_empty() {
        bail!("{trace_label}: no choosers");
    }

    // core/interaction_sample.py:561-565
    let mut alternatives = call.alternatives.clone();
    if call.uses_skims
        && let Some(name) = alternatives.index.name.clone()
        && !alternatives.has(&name)
    {
        let ids = alternatives.index.values.clone();
        alternatives.set(&name, tm_core::table::Column::I64(ids));
    }
    // core/interaction_sample.py:588-612
    let exprs = spec_expressions(call.spec);
    let choosers = drop_unused_columns(call.choosers, &exprs, call.locals, &[])?;
    let alternatives = drop_unused_columns(&alternatives, &exprs, call.locals, &["tdd"])?;
    let alt_ids = alternatives.index.values.clone();
    let chooser_ids = choosers.index.values.clone();

    let df = Rc::new(interaction_dataset(&choosers, &alternatives)?);
    let utilities = eval_interaction_utilities(p, call.spec, df, call.locals)
        .map_err(|e| e.context(&trace_label))?;
    drop(choosers);

    if sample_size == 0 {
        // pd.melt followed by a stable sort on the chooser index leaves
        // alternatives in source order for each chooser.
        let ids = alt_ids
            .iter()
            .map(|&z| {
                i32::try_from(z)
                    .map_err(|_| Error::new(format!("Unsampled alternative {z} exceeds int32")))
            })
            .collect::<Result<Vec<_>>>()?;
        let n = utilities.len();
        return Ok(Sample {
            chooser_ids: chooser_ids
                .iter()
                .flat_map(|&c| std::iter::repeat_n(c, n_alts))
                .collect(),
            alternatives: ids.repeat(chooser_ids.len()),
            probs: vec![1.; n],
            pick_counts: vec![1; n],
        });
    }

    // core/interaction_sample.py:826-833
    let n = chooser_ids.len();
    let skip = p.skip_failed_choices()?;
    let um = MatrixRef::new(&utilities, n, n_alts).map_err(|e| Error::new(e.to_string()))?;
    let probs = utils_to_probs(
        um,
        ProbsOptions {
            exponentiated: false,
            allow_zero_probs: call.allow_zero_probs,
            overflow_protection: !call.allow_zero_probs,
            return_logsums: false,
        },
        skip,
    )
    .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
    record_failed_rows(
        p,
        &format!("{trace_label}.utils_to_probs"),
        &probs.failed,
        call.choosers,
    )?;
    if method == SampleMethod::Poisson {
        let channel = p
            .channel_for_index(call.choosers.index.name.as_deref().unwrap_or(""))?
            .to_string();
        let sample = poisson_sample(
            p,
            &channel,
            &chooser_ids,
            &alt_ids,
            &probs.probs,
            sample_size,
            call.allow_zero_probs,
            call.stable_alts,
        )
        .map_err(|e| e.context(&trace_label))?;
        let sample = canonical_order(&sample);
        // core/interaction_sample.py:1163-1165
        if !call.allow_zero_probs {
            let mut distinct = sample.chooser_ids.clone();
            distinct.dedup();
            if distinct.len() != n {
                bail!("{trace_label}: the sample does not cover every chooser");
            }
        }
        return Ok(sample);
    }

    // core/interaction_sample.py:397-409: rows whose probabilities are all
    // zero are dropped before the draw when zero probabilities are allowed.
    let pm = MatrixRef::new(&probs.probs, n, n_alts).map_err(|e| Error::new(e.to_string()))?;
    let drawn_ids: Vec<i64> = if call.allow_zero_probs {
        let zero = zero_prob_rows(pm);
        chooser_ids
            .iter()
            .zip(&zero)
            .filter(|(_, z)| !**z)
            .map(|(&id, _)| id)
            .collect()
    } else {
        chooser_ids.clone()
    };
    let channel = p
        .channel_for_index(call.choosers.index.name.as_deref().unwrap_or(""))?
        .to_string();
    let rands = if drawn_ids.is_empty() {
        Vec::new()
    } else {
        p.rng_mut()
            .random_for_ids(&channel, &drawn_ids, sample_size)
            .map_err(|e| Error::new(e.to_string()).context(&trace_label))?
    };
    if let Some(trace) = trace {
        trace.draws.push(SampleDraws {
            index_name: call.choosers.index.name.clone().unwrap_or_default(),
            ids: drawn_ids,
            count: sample_size,
            values: rands.clone(),
        });
    }
    let draws = make_sample_choices(
        pm,
        &chooser_ids,
        &alt_ids,
        sample_size,
        &rands,
        call.allow_zero_probs,
    )
    .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
    let sample = canonical_order(&collapse_duplicates(&draws));
    // core/interaction_sample.py:1163-1165
    if !call.allow_zero_probs {
        let mut distinct = sample.chooser_ids.clone();
        distinct.dedup();
        if distinct.len() != n {
            bail!("{trace_label}: the sample does not cover every chooser");
        }
    }
    Ok(sample)
}

/// `POISSON_EMPTY_SAMPLE_TOLERANCE` (`core/interaction_sample.py:54`).
pub const POISSON_EMPTY_SAMPLE_TOLERANCE: f64 = 1e-12;

/// Poisson sampling of alternatives (`core/interaction_sample.py:907-952`
/// and `make_sample_choices_poisson`, `:208-357`) on the row-major
/// `choosers x alternatives` probabilities:
///
/// - with `allow_zero_probs`, choosers whose probabilities are all zero are
///   left out before any draw (`:907-918`);
/// - each alternative's inclusion probability is
///   `q = 1 - (1 - p)^sample_size`, and a chooser's chance of drawing
///   nothing is the product of `1 - q` across its alternatives, multiplied
///   left to right (`:299-304`);
/// - each chooser draws one uniform per alternative, or one per alternative
///   of the stable universe keeping those of the active alternatives
///   (`random_for_df_stable_alt_positions`, `core/random.py:253-300`), and
///   an alternative is in the sample when its uniform is below `q`
///   (`:95-122`);
/// - a chooser who drew nothing takes its `min(sample_size, k)` most
///   probable alternatives with a positive probability, ties to the first
///   column; that set's probabilities, for every chooser whose chance of an
///   empty draw is above [`POISSON_EMPTY_SAMPLE_TOLERANCE`] as well, gain
///   that chance (`:125-149`, `:306-342`);
/// - the sample holds each (chooser, alternative) drawn, by chooser then by
///   column, with its probability narrowed to float32 and a pick count of 1
///   (`:344-357`, `:957-958`, `:997-1000`).
#[allow(clippy::too_many_arguments)]
pub fn poisson_sample(
    p: &mut Pipeline,
    channel: &str,
    chooser_ids: &[i64],
    alt_ids: &[i64],
    probs: &[f64],
    sample_size: usize,
    allow_zero_probs: bool,
    stable: Option<StableAlts<'_>>,
) -> Result<Sample> {
    let k = alt_ids.len();
    if probs.len() != chooser_ids.len() * k {
        bail!(
            "poisson sample: {} probabilities for {} choosers and {k} alternatives",
            probs.len(),
            chooser_ids.len()
        );
    }
    if let Some(st) = stable {
        // core/random.py:282-289
        if st.positions.len() != k {
            bail!("stable_alt_positions must be a 1-D array aligned to df columns");
        }
        if st.positions.iter().any(|&x| x >= st.n_total) {
            bail!("stable_alt_positions values must be within [0, n_total_alts)");
        }
    }
    // core/interaction_sample.py:907-918
    let rows: Vec<usize> = (0..chooser_ids.len())
        .filter(|&r| !allow_zero_probs || probs[r * k..(r + 1) * k].iter().any(|&x| x != 0.0))
        .collect();
    let mut out = Sample {
        chooser_ids: Vec::new(),
        alternatives: Vec::new(),
        probs: Vec::new(),
        pick_counts: Vec::new(),
    };
    if rows.is_empty() {
        return Ok(out);
    }
    let ids: Vec<i64> = rows.iter().map(|&r| chooser_ids[r]).collect();
    // core/interaction_sample.py:95-122
    let n_draws = stable.map_or(k, |st| st.n_total);
    let rands = p
        .rng_mut()
        .random_for_ids(channel, &ids, n_draws)
        .map_err(|e| Error::new(e.to_string()))?;
    let size = sample_size as f64;
    let mut q = vec![0.0; k];
    let mut sampled = vec![false; k];
    for (i, &r) in rows.iter().enumerate() {
        let pr = &probs[r * k..(r + 1) * k];
        // core/interaction_sample.py:299: 1.0 - np.power(1.0 - p, sample_size)
        for (qj, &pj) in q.iter_mut().zip(pr) {
            *qj = 1.0 - tm_core::math::pow(1.0 - pj, size);
        }
        // core/interaction_sample.py:303: np.prod(1.0 - q, axis=1)
        let empty_prob = q.iter().fold(1.0, |acc, &qj| acc * (1.0 - qj));
        let draws = &rands[i * n_draws..(i + 1) * n_draws];
        for j in 0..k {
            let u = match stable {
                Some(st) => draws[st.positions[j]],
                None => draws[j],
            };
            // core/interaction_sample.py:122
            sampled[j] = u < q[j];
        }
        // core/interaction_sample.py:315
        let empty = !sampled.iter().any(|&b| b);
        // core/interaction_sample.py:331-342
        if empty || empty_prob > POISSON_EMPTY_SAMPLE_TOLERANCE {
            // :146-149: np.argsort(-p, kind="stable")[:min(sample_size, k)]
            let mut order: Vec<usize> = (0..k).collect();
            order.sort_by(|&a, &b| {
                pr[b]
                    .partial_cmp(&pr[a])
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for &j in order.iter().take(sample_size.min(k)) {
                // :325-330: zero-probability alternatives are dropped.
                if pr[j] > 0.0 {
                    q[j] += empty_prob;
                    if empty {
                        sampled[j] = true;
                    }
                }
            }
        }
        // core/interaction_sample.py:344-357
        for j in 0..k {
            if sampled[j] {
                let Ok(alt) = i32::try_from(alt_ids[j]) else {
                    bail!("alternative ID {} does not fit int32", alt_ids[j]);
                };
                out.chooser_ids.push(ids[i]);
                out.alternatives.push(alt);
                // core/interaction_sample.py:998
                out.probs.push(q[j] as f32);
                out.pick_counts.push(1);
            }
        }
    }
    Ok(out)
}

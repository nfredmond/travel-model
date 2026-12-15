//! `interaction_sample_simulate` (`core/interaction_sample_simulate.py`):
//! the choice among each chooser's sampled alternatives, by probability
//! draw or, with explicit error terms, by Gumbel argmax.

use std::rc::Rc;

use tm_choice::sampled_choice::{SampledChoiceOptions, choose_among_sampled};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::CoefficientMatrix;
use crate::error::{Error, Result, bail};
use crate::location::frames::{
    drop_unused_columns, is_monotonic_increasing, join_sampled_alternatives,
};
use crate::location::sample::{eval_interaction_utilities, record_failed_rows, spec_expressions};
use crate::pipeline::Pipeline;

/// What [`interaction_sample_simulate`] needs besides the run state.
pub struct SampleSimulateCall<'a> {
    /// One row per chooser, index ascending and unique.
    pub choosers: &'a Frame,
    /// One row per sampled (chooser, alternative), indexed by chooser ID and
    /// grouped by chooser in the choosers' order.
    pub alternatives: &'a Frame,
    /// A one-column interaction spec with float32 coefficients.
    pub spec: &'a CoefficientMatrix,
    /// The alternatives column holding each alternative's ID.
    pub choice_column: &'a str,
    pub allow_zero_probs: bool,
    pub zero_prob_choice_val: Option<i64>,
    pub want_logsums: bool,
    /// Names the spec can see, after the global constants.
    pub locals: &'a [(String, Value)],
    pub trace_label: &'a str,
    /// With explicit error terms, the range of alternative IDs the draws
    /// are keyed to (`alts_context`); `None` keys them to the padded
    /// positions, as upstream does when a caller passes none.
    pub alts_context: Option<crate::eet::AltsContext>,
}

/// One choice per chooser, in the choosers' order.
#[derive(Clone, Debug)]
pub struct SampledChoice {
    pub chooser_ids: Vec<i64>,
    /// The chosen alternative's ID (`alternatives[choice_column]`).
    pub choices: Vec<i64>,
    /// The logsum over each chooser's sampled alternatives, when asked for.
    pub logsums: Option<Vec<f64>>,
}

/// `interaction_sample_simulate` (`core/interaction_sample_simulate.py:486-655`)
/// with one chunk. The public choice path draws from the random
/// channel. Accessibility instead uses the logsum-only return.
///
/// - checks that both tables are sorted and that the alternatives' chooser
///   IDs, taken once each, are the choosers' index (`:104-113`);
/// - drops columns the spec does not name (`:156-196`) and joins each
///   alternative row with its chooser (`:198`);
/// - sums the interaction terms, pads every chooser to the largest sample
///   with -999, turns the rows into probabilities (with logsums when
///   asked), draws one uniform per chooser, and maps each chosen position
///   back to the alternative's ID (`:262-447`, in
///   [`tm_choice::sampled_choice::choose_among_sampled`]).
pub fn interaction_sample_simulate(
    p: &mut Pipeline,
    call: &SampleSimulateCall<'_>,
) -> Result<SampledChoice> {
    evaluate_sample(p, call, false)
}

/// Stop at the logsum return for accessibility, before the random draw.
pub(crate) fn evaluate_sample(
    p: &mut Pipeline,
    call: &SampleSimulateCall<'_>,
    logsums_only: bool,
) -> Result<SampledChoice> {
    let trace_label = format!("{}.interaction_sample_simulate", call.trace_label);
    let chooser_ids = call.choosers.index.values.clone();
    let alt_index = &call.alternatives.index.values;
    // core/interaction_sample_simulate.py:104-105
    if !is_monotonic_increasing(&chooser_ids) || !is_monotonic_increasing(alt_index) {
        bail!("{trace_label}: choosers and alternatives must be sorted by chooser");
    }
    // core/interaction_sample_simulate.py:110-113
    let mut distinct = alt_index.clone();
    distinct.dedup();
    if chooser_ids.len() != 1 && distinct != chooser_ids {
        bail!("{trace_label}: the sampled alternatives do not cover exactly the choosers");
    }
    let Some(choice_col) = call.alternatives.column(call.choice_column) else {
        bail!(
            "{trace_label}: alternatives have no choice column '{}'",
            call.choice_column
        );
    };
    let Some(alt_ids) = choice_col.to_i64() else {
        bail!(
            "{trace_label}: choice column '{}' is not integer",
            call.choice_column
        );
    };

    // core/interaction_sample_simulate.py:156-198
    let exprs = spec_expressions(call.spec);
    let choosers = drop_unused_columns(call.choosers, &exprs, call.locals, &[])?;
    let alternatives = drop_unused_columns(call.alternatives, &exprs, call.locals, &["tdd"])?;
    let df = Rc::new(join_sampled_alternatives(&alternatives, &choosers)?);
    drop((choosers, alternatives));
    let utilities = eval_interaction_utilities(p, call.spec, df, call.locals)
        .map_err(|e| e.context(&trace_label))?;

    if logsums_only {
        if crate::eet::enabled(p)? {
            bail!("Prototype accessibility with explicit error terms is unsupported");
        }
        let logsums = tm_choice::sampled_choice::sampled_logsums(
            alt_index,
            &utilities,
            call.allow_zero_probs,
            p.skip_failed_choices()?,
        )
        .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
        return Ok(SampledChoice {
            chooser_ids,
            choices: vec![],
            logsums: Some(logsums),
        });
    }

    // core/logit.py:796, inside make_choices: one uniform per chooser.
    let channel = p
        .channel_for_index(call.choosers.index.name.as_deref().unwrap_or(""))?
        .to_string();
    if crate::eet::enabled(p)? {
        return explicit_error_terms(
            p,
            call,
            &trace_label,
            chooser_ids,
            &utilities,
            &alt_ids,
            &channel,
        );
    }
    let rands = p
        .rng_mut()
        .random_for_ids(&channel, &chooser_ids, 1)
        .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
    let skip = p.skip_failed_choices()?;
    let r = choose_among_sampled(
        alt_index,
        &utilities,
        &alt_ids,
        &rands,
        SampledChoiceOptions {
            allow_zero_probs: call.allow_zero_probs,
            want_logsums: call.want_logsums,
            zero_prob_choice_val: call.zero_prob_choice_val,
        },
        skip,
    )
    .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
    record_failed_rows(p, &trace_label, &r.failed, call.choosers)?;
    Ok(SampledChoice {
        chooser_ids,
        choices: r.choices,
        logsums: r.logsums,
    })
}

/// The explicit-error-term branch of `_interaction_sample_simulate`
/// (`core/interaction_sample_simulate.py:262-300`, `:330-372`, `:407-430`):
/// pad each chooser's utilities to the largest sample with -999 (and the
/// alternative IDs with `MASKED_ALT_ID`), take the logsums when asked
/// (`utils_to_logsums`, before validation), `validate_utils`, force the
/// first alternative of rows with nothing available when zero
/// probabilities are allowed, then `make_choices_utility_based` with the
/// draws keyed to alternative IDs when the call has an `alts_context`.
fn explicit_error_terms(
    p: &mut Pipeline,
    call: &SampleSimulateCall<'_>,
    trace_label: &str,
    chooser_ids: Vec<i64>,
    utilities: &[f64],
    alt_ids: &[i64],
    channel: &str,
) -> Result<SampledChoice> {
    use crate::eet;
    let alt_index = &call.alternatives.index.values;
    // :267-284: sample counts, in chooser order.
    let mut counts: Vec<usize> = Vec::with_capacity(chooser_ids.len());
    let mut i = 0;
    while i < alt_index.len() {
        let mut j = i;
        while j < alt_index.len() && alt_index[j] == alt_index[i] {
            j += 1;
        }
        counts.push(j - i);
        i = j;
    }
    let n = counts.len();
    if n != chooser_ids.len() {
        bail!(
            "{trace_label}: {n} groups of alternatives for {} choosers",
            chooser_ids.len()
        );
    }
    let k = counts.iter().copied().max().unwrap_or(0);
    // :287-299: pad at the end of each chooser's alternatives.
    let mut padded = vec![-999.0; n * k];
    let mut numbers = vec![eet::MASKED_ALT_ID; n * k];
    let mut first = Vec::with_capacity(n);
    let mut at = 0;
    for (r, &c) in counts.iter().enumerate() {
        first.push(at);
        padded[r * k..r * k + c].copy_from_slice(&utilities[at..at + c]);
        numbers[r * k..r * k + c].copy_from_slice(&alt_ids[at..at + c]);
        at += c;
    }
    // :331-335: logsums from the padded utilities, before validate_utils.
    let logsums = call.want_logsums.then(|| eet::utils_to_logsums(&padded, k));
    // :344-350
    let zero = eet::validate_utils(&mut padded, k, call.allow_zero_probs);
    // :352-359
    let mut zero_rows = Vec::new();
    if call.allow_zero_probs {
        let limit = k as f64 * eet::util_unavailable();
        for r in 0..n {
            if tm_choice::numsum::np_row_sum(&padded[r * k..(r + 1) * k]) <= limit {
                padded[r * k] = eet::UTIL_LARGE_ENOUGH;
                zero_rows.push(r);
            }
        }
    }
    // :361-368, with core/logit.py:609-648
    let n_rands = call.alts_context.map(|a| a.n_alts_to_cover_max_id());
    let made = eet::make_choices_utility_based_mnl(
        p,
        channel,
        &chooser_ids,
        &padded,
        k,
        n_rands.map(|n_rands| eet::AltNumbers {
            numbers: &numbers,
            n_rands,
        }),
        false,
        vec![zero],
        trace_label,
    )?;
    eet::record_failed(p, trace_label, &made.failed, call.choosers)?;
    // :410-424: `alternatives[choice_column].take(positions +
    // first_row_offsets)`, after asserting no position is past the padded
    // width.
    let mut choices = Vec::with_capacity(n);
    for (r, &pos) in made.positions.iter().enumerate() {
        if pos >= k {
            bail!("{trace_label}: chosen position {pos} is past the padded width {k}");
        }
        let row = first[r] + pos;
        if row >= alt_ids.len() {
            bail!("{trace_label}: chosen position {pos} of chooser {r} is out of bounds");
        }
        choices.push(alt_ids[row]);
    }
    // :428-430
    if let Some(v) = call.zero_prob_choice_val {
        for &r in &zero_rows {
            choices[r] = v;
        }
    }
    Ok(SampledChoice {
        chooser_ids,
        choices,
        logsums,
    })
}

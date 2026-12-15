//! `interaction_simulate` (`core/interaction_simulate.py:651-1080`): a
//! multinomial logit choice where every chooser meets a fixed table of
//! alternatives, so the utilities can use interaction terms (chooser
//! columns combined with alternative columns).
//!
//! The steps, as `_interaction_simulate` runs them without sharrow,
//! estimation, explicit error terms, or chunking:
//!
//! 1. The sample size defaults to every alternative and is clipped to the
//!    number of alternatives (`:736-743`).
//! 2. With skims, the alternatives' index is copied into a column of the
//!    same name so a skim wrapper can read it as the destination
//!    (`:747-749`).
//! 3. Chooser columns the spec does not name are dropped
//!    (`util.drop_unused_columns`, `:766-786`); the alternatives keep all
//!    of theirs.
//! 4. `logit.interaction_dataset` (`:827-834`, `core/logit.py:807-884`):
//!    each chooser meets every alternative in order, or, with a sample
//!    smaller than the alternatives, `choice(n_alts, sample_size,
//!    replace=False)` drawn from the chooser's stream.
//! 5. Utilities summed term by term in spec order
//!    (`eval_interaction_utilities`, `:860-870`), reshaped to one row per
//!    chooser (`:899-902`).
//! 6. `logit.utils_to_probs` with its defaults and `logit.make_choices` with
//!    one uniform per chooser from the choosers' channel (`:924-950`).
//! 7. The chosen position is mapped back to the alternative's index value:
//!    `interaction_utilities.index.take(positions + offsets)` (`:958-962`).
//!
//! The utility evaluation and the logit kernels are
//! [`crate::location::sample::eval_interaction_utilities`] (which calls
//! [`tm_expr::interaction`]) and [`tm_choice::logit`].

use std::rc::Rc;

use tm_choice::MatrixRef;
use tm_choice::logit::{ProbsOptions, draw_and_make_choices, interaction_dataset_positions};
use tm_core::table::Column;
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::CoefficientMatrix;
use crate::error::{Error, Result, bail};
use crate::location::frames::drop_unused_columns;
use crate::location::sample::{eval_interaction_utilities, record_failed_rows, spec_expressions};
use crate::pipeline::Pipeline;

/// What [`interaction_simulate`] needs besides the run state.
pub struct InteractionSimulateCall<'a> {
    /// One row per chooser, index unique.
    pub choosers: &'a Frame,
    /// One row per alternative, index unique (its values are the choices).
    pub alternatives: &'a Frame,
    /// A one-column interaction spec with float32 coefficients.
    pub spec: &'a CoefficientMatrix,
    /// Whether a skim wrapper reads the interaction table (`skims is not
    /// None` upstream), so the alternatives' index is copied into a column.
    pub uses_skims: bool,
    /// Names the spec can see, after the global constants (`locals_d`).
    pub locals: &'a [(String, Value)],
    /// `sample_size`: `None` (or zero) for every alternative.
    pub sample_size: Option<usize>,
    /// The caller's trace label, before `interaction_simulate` extends it.
    pub trace_label: &'a str,
}

/// One choice per chooser, in the choosers' order.
#[derive(Clone, Debug)]
pub struct InteractionChoices {
    pub chooser_ids: Vec<i64>,
    /// The chosen alternative's index value.
    pub choices: Vec<i64>,
    /// The chosen column of each chooser's probability row (int32), or -99
    /// for a row whose probabilities failed.
    pub positions: Vec<i32>,
    /// The uniform draw of each chooser.
    pub rands: Vec<f64>,
    /// Alternatives per chooser (the clipped sample size).
    pub sample_size: usize,
    /// Utilities, row-major (`choosers x sample_size`).
    pub utilities: Vec<f64>,
    /// Probabilities, row-major.
    pub probs: Vec<f64>,
}

/// `logit.interaction_dataset(state, choosers, alternatives, sample_size)`
/// (`core/logit.py:807-884`) without the optional ID columns: the
/// alternatives taken at `positions` (keeping their index), followed by
/// each chooser column repeated `sample_size` times. A chooser column whose
/// name the alternatives already use gets `_chooser` appended (`:874`).
fn interaction_dataset_at(
    choosers: &Frame,
    alternatives: &Frame,
    positions: &[usize],
    sample_size: usize,
) -> Result<Frame> {
    // core/logit.py:836-843
    let unique = |v: &[i64]| {
        let mut s = v.to_vec();
        s.sort_unstable();
        s.windows(2).all(|w| w[0] != w[1])
    };
    if !unique(&choosers.index.values) {
        bail!("ERROR: choosers index is not unique, sample will not work correctly");
    }
    if !unique(&alternatives.index.values) {
        bail!("ERROR: alternatives index is not unique, sample will not work correctly");
    }
    if positions.len() != choosers.len() * sample_size {
        bail!("interaction_dataset: positions do not cover choosers x sample size");
    }
    // core/logit.py:859
    let mut out = alternatives.take(positions);
    // core/logit.py:871-875
    let repeat: Vec<usize> = (0..choosers.len())
        .flat_map(|c| std::iter::repeat_n(c, sample_size))
        .collect();
    for (n, c) in choosers.names.iter().zip(&choosers.columns) {
        let name = if alternatives.has(n) {
            format!("{n}_chooser")
        } else {
            n.clone()
        };
        out.set(&name, c.take(&repeat));
    }
    Ok(out)
}

/// `interaction_simulate(state, choosers, alternatives, spec, skims,
/// locals_d, sample_size, trace_label)` (`core/interaction_simulate.py:982-1080`)
/// with one chunk, without estimation, sharrow, or explicit error terms.
/// See the module documentation for the steps.
///
/// With `skip_failed_choices` on, households of rows whose probabilities
/// failed are recorded as skipped (they leave the tables at the next
/// `add_table`), and the row's choice is what upstream's
/// `index.take(-99 + offset)` gives: a position counted from the end when
/// negative, as NumPy does.
pub fn interaction_simulate(
    p: &mut Pipeline,
    call: &InteractionSimulateCall<'_>,
) -> Result<InteractionChoices> {
    // core/interaction_simulate.py:1062, then :716 inside _interaction_simulate
    let trace_label = format!(
        "{}.interaction_simulate.interaction_simulate",
        call.trace_label
    );
    // core/interaction_simulate.py:1064
    if call.choosers.is_empty() {
        bail!("{trace_label}: no choosers");
    }
    // core/interaction_simulate.py:731-732
    if call.spec.columns.len() > 1 {
        bail!("{trace_label}: spec must have only one column");
    }
    let n_alts = call.alternatives.len();
    if n_alts == 0 {
        bail!("{trace_label}: no alternatives");
    }
    // core/interaction_simulate.py:734-743: `sample_size or len(alternatives)`,
    // then clipped.
    let sample_size = match call.sample_size {
        Some(s) if s > 0 => s.min(n_alts),
        _ => n_alts,
    };

    // core/interaction_simulate.py:747-749
    let mut alternatives = call.alternatives.clone();
    if call.uses_skims
        && let Some(name) = alternatives.index.name.clone()
        && !alternatives.has(&name)
    {
        let ids = alternatives.index.values.clone();
        alternatives.set(&name, Column::I64(ids));
    }

    // core/interaction_simulate.py:766-786 (drop_unused_columns is on by default,
    // ComputeSettings.drop_unused_columns, core/configuration/base.py:221)
    let exprs = spec_expressions(call.spec);
    let choosers = drop_unused_columns(call.choosers, &exprs, call.locals, &[])?;
    let chooser_ids = choosers.index.values.clone();
    let n = chooser_ids.len();

    // core/logit.py:845-857: the sample draw (when smaller than the
    // alternatives) uses the choosers' channel.
    let channel = p
        .channel_for_index(call.choosers.index.name.as_deref().unwrap_or(""))?
        .to_string();
    let positions = interaction_dataset_positions(
        p.rng_mut(),
        &channel,
        &chooser_ids,
        n_alts,
        Some(sample_size),
    )
    .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
    let df = Rc::new(interaction_dataset_at(
        &choosers,
        &alternatives,
        &positions,
        sample_size,
    )?);
    let alt_index: Vec<i64> = df.index.values.clone();
    drop(choosers);

    // core/interaction_simulate.py:860-870
    let utilities = eval_interaction_utilities(p, call.spec, df, call.locals)
        .map_err(|e| e.context(&trace_label))?;

    // core/interaction_simulate.py:916-924: with explicit error terms,
    // validate_utils and make_choices_utility_based instead of
    // probabilities and one uniform.
    if crate::eet::enabled(p)? {
        let mut utilities = utilities;
        let zero = crate::eet::validate_utils(&mut utilities, sample_size, false);
        let made = crate::eet::make_choices_utility_based_mnl(
            p,
            &channel,
            &chooser_ids,
            &utilities,
            sample_size,
            None,
            false,
            vec![zero],
            &trace_label,
        )?;
        crate::eet::record_failed(p, &trace_label, &made.failed, call.choosers)?;
        let positions: Vec<i32> = made.positions.iter().map(|&c| c as i32).collect();
        // core/interaction_simulate.py:958-962
        let chosen: Vec<i64> = positions
            .iter()
            .enumerate()
            .map(|(i, &pos)| alt_index[pos as usize + i * sample_size])
            .collect();
        return Ok(InteractionChoices {
            chooser_ids,
            choices: chosen,
            positions,
            // core/logit.py:737-739: zeros.
            rands: vec![0.0; n],
            sample_size,
            utilities,
            probs: Vec::new(),
        });
    }

    // core/interaction_simulate.py:924-926: utils_to_probs with its defaults.
    let skip = p.skip_failed_choices()?;
    let um = MatrixRef::new(&utilities, n, sample_size).map_err(|e| Error::new(e.to_string()))?;
    let probs = tm_choice::logit::utils_to_probs(um, ProbsOptions::default(), skip)
        .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
    record_failed_rows(
        p,
        &format!("{trace_label}.utils_to_probs"),
        &probs.failed,
        call.choosers,
    )?;

    // core/interaction_simulate.py:946-950: make_choices, one uniform per
    // chooser (core/logit.py:796).
    let pm = MatrixRef::new(&probs.probs, n, sample_size).map_err(|e| Error::new(e.to_string()))?;
    let (choices, rands) =
        draw_and_make_choices(p.rng_mut(), &channel, &chooser_ids, pm, false, skip)
            .map_err(|e| Error::new(e.to_string()).context(&trace_label))?;
    record_failed_rows(
        p,
        &format!("{trace_label}.make_choices.bad_probs"),
        &choices.failed,
        call.choosers,
    )?;

    // core/interaction_simulate.py:958-962:
    // interaction_utilities.index.take(positions + offsets).
    let len = alt_index.len() as i64;
    let mut chosen = Vec::with_capacity(n);
    for (i, &pos) in choices.choices.iter().enumerate() {
        let mut k = i64::from(pos) + (i * sample_size) as i64;
        if k < 0 {
            k += len;
        }
        if !(0..len).contains(&k) {
            bail!("{trace_label}: chosen position {pos} of chooser {i} is out of bounds");
        }
        chosen.push(alt_index[k as usize]);
    }
    Ok(InteractionChoices {
        chooser_ids,
        choices: chosen,
        positions: choices.choices,
        rands,
        sample_size,
        utilities,
        probs: probs.probs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_expr::value::Index;

    #[test]
    fn dataset_tiles_alternatives_and_repeats_choosers() {
        let mut ch = Frame::new(Index::new(Some("person_id"), vec![7, 9]));
        ch.set("escort", Column::I64(vec![1, 2]));
        ch.set("age", Column::I64(vec![30, 40]));
        let mut alts = Frame::new(Index::new(None, vec![0, 1, 2]));
        alts.set("escort", Column::I64(vec![0, 1, 2]));
        let pos = vec![0, 1, 2, 0, 1, 2];
        let df = interaction_dataset_at(&ch, &alts, &pos, 3).unwrap();
        assert_eq!(df.index.values, vec![0, 1, 2, 0, 1, 2]);
        assert_eq!(df.names, ["escort", "escort_chooser", "age"]);
        assert_eq!(
            df.column("escort_chooser"),
            Some(&Column::I64(vec![1, 1, 1, 2, 2, 2]))
        );
        // a sampled dataset keeps the sampled alternatives' index values
        let df = interaction_dataset_at(&ch, &alts, &[2, 0, 1, 2], 2).unwrap();
        assert_eq!(df.index.values, vec![2, 0, 1, 2]);
        assert!(interaction_dataset_at(&ch, &alts, &[0, 1], 2).is_err());
    }
}

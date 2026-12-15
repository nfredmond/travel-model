//! The choice among sampled alternatives, ported from ActivitySim 1.6.0
//! `core/interaction_sample_simulate.py` (`_interaction_sample_simulate`,
//! the path without explicit error terms), starting from the interaction
//! utilities.
//!
//! Each chooser has a ragged list of sampled alternatives. The utilities are
//! padded to a rectangle with a utility so low it is never chosen, turned
//! into probabilities, and a choice is made by position, which is then mapped
//! back to the alternative's ID.

use crate::error::{ChoiceError, FailedRows};
use crate::logit::{self, ProbsOptions};
use crate::matrix::{MatrixRef, pandas_row_sum};

/// Utility of padding cells (`core/interaction_sample_simulate.py:289`,
/// `np.insert(..., inserts, -999)`).
pub const PADDING_UTILITY: f64 = -999.0;

/// Options of `interaction_sample_simulate` that affect the kernel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampledChoiceOptions {
    /// Choosers whose sampled alternatives are all unavailable get the first
    /// alternative forced (`:425-430`), then `zero_prob_choice_val`.
    pub allow_zero_probs: bool,
    /// Return the logsum of each chooser's (padded) utilities.
    pub want_logsums: bool,
    /// The choice written for all-unavailable choosers when
    /// `allow_zero_probs` is set (`:465-467`); trip destination passes -1.
    pub zero_prob_choice_val: Option<i64>,
}

/// Result of [`choose_among_sampled`].
#[derive(Clone, Debug, PartialEq)]
pub struct SampledChoices {
    /// Number of choosers (rows of the padded matrices).
    pub n_choosers: usize,
    /// Width of the padded matrices: the largest sample of any chooser.
    pub max_sample_count: usize,
    /// Padded utilities, row-major (`utilities_df`).
    pub padded_utilities: Vec<f64>,
    /// Probabilities after the all-zero patch, row-major.
    pub probs: Vec<f64>,
    /// Positions chosen within each chooser's sample, after the clip to 0
    /// for failed rows when `skip_failed_choices` is on (`:442-443`).
    pub positions: Vec<i32>,
    /// Chosen alternative IDs, one per chooser.
    pub choices: Vec<i64>,
    /// One per chooser when `want_logsums` was set.
    pub logsums: Option<Vec<f64>>,
    /// Bad rows reported and skipped.
    pub failed: Vec<FailedRows>,
}

/// Group sizes of a chooser-ID column that must be ascending
/// (`interaction_utilities.groupby(index).size()`, `:268-270`, with the
/// `is_monotonic_increasing` asserts at the top of the function).
pub fn sample_counts(chooser_ids: &[i64]) -> Result<Vec<usize>, ChoiceError> {
    let mut counts = Vec::new();
    for (i, &id) in chooser_ids.iter().enumerate() {
        if i == 0 || id != chooser_ids[i - 1] {
            if i > 0 && id < chooser_ids[i - 1] {
                return Err(ChoiceError::ChoosersNotSorted);
            }
            counts.push(1);
        } else {
            *counts.last_mut().expect("pushed above") += 1;
        }
    }
    Ok(counts)
}

/// `_interaction_sample_simulate` from the interaction utilities on
/// (`core/interaction_sample_simulate.py:262-470`).
///
/// - `chooser_ids`, `utilities`, `alt_ids`: one entry per sampled
///   (chooser, alternative) row, grouped by chooser in ascending chooser ID.
///   `alt_ids` is the choice column (`alternatives[choice_column]`).
/// - `rands`: one uniform per chooser, the draw `make_choices` makes.
/// - `skip_failed_choices`: ActivitySim's setting (on by default in 1.6).
///
/// Steps: pad each chooser's utilities at the end with [`PADDING_UTILITY`]
/// to the largest sample (`:268-289`); `utils_to_probs` with
/// `overflow_protection = !allow_zero_probs` (`:381-399`); with
/// `allow_zero_probs`, a row of zero probabilities gets probability 1 on its
/// first column (`:425-430`); `make_choices` (`:434`); with
/// `skip_failed_choices`, a `-99` position becomes 0 (`:442-443`); the
/// position indexes the chooser's own rows (`:445`); with
/// `allow_zero_probs` and a value given, all-zero choosers get
/// `zero_prob_choice_val` (`:465-467`).
pub fn choose_among_sampled(
    chooser_ids: &[i64],
    utilities: &[f64],
    alt_ids: &[i64],
    rands: &[f64],
    opts: SampledChoiceOptions,
    skip_failed_choices: bool,
) -> Result<SampledChoices, ChoiceError> {
    if utilities.len() != chooser_ids.len() || alt_ids.len() != chooser_ids.len() {
        return Err(ChoiceError::Shape {
            what: "utilities and alternative IDs (one per sampled row)",
            expected: chooser_ids.len(),
            got: utilities.len().min(alt_ids.len()),
        });
    }
    let PreparedSample {
        first_row,
        padded,
        width,
        probabilities: p,
    } = prepare(chooser_ids, utilities, opts, skip_failed_choices)?;
    let n = first_row.len();
    let mut probs = p.probs;
    let mut failed = p.failed;
    let zero_rows: Vec<bool> = if opts.allow_zero_probs {
        (0..n)
            .map(|r| pandas_row_sum(&probs[r * width..(r + 1) * width]) == 0.0)
            .collect()
    } else {
        vec![false; n]
    };
    for (r, &z) in zero_rows.iter().enumerate() {
        if z {
            probs[r * width] = 1.0;
        }
    }

    let c = logit::make_choices(
        MatrixRef::new(&probs, n, width)?,
        rands,
        false,
        skip_failed_choices,
    )?;
    failed.extend(c.failed);
    let mut positions = c.choices;
    if skip_failed_choices {
        positions.iter_mut().for_each(|x| *x = (*x).max(0));
    }
    let mut choices: Vec<i64> = positions
        .iter()
        .zip(&first_row)
        // A -99 position without skipping indexes from the end in pandas
        // `take`; upstream only gets here with skipping on or no bad rows.
        .map(|(&pos, &f)| alt_ids[(f as i64 + i64::from(pos)) as usize])
        .collect();
    if let Some(v) = opts.zero_prob_choice_val {
        for (ch, &z) in choices.iter_mut().zip(&zero_rows) {
            if z {
                *ch = v;
            }
        }
    }
    Ok(SampledChoices {
        n_choosers: n,
        max_sample_count: width,
        padded_utilities: padded,
        probs,
        positions,
        choices,
        logsums: p.logsums,
        failed,
    })
}

struct PreparedSample {
    first_row: Vec<usize>,
    padded: Vec<f64>,
    width: usize,
    probabilities: logit::Probabilities,
}

fn prepare(
    chooser_ids: &[i64],
    utilities: &[f64],
    opts: SampledChoiceOptions,
    skip_failed_choices: bool,
) -> Result<PreparedSample, ChoiceError> {
    if chooser_ids.len() != utilities.len() {
        return Err(ChoiceError::Shape {
            what: "utilities per sampled row",
            expected: chooser_ids.len(),
            got: utilities.len(),
        });
    }
    let counts = sample_counts(chooser_ids)?;
    let n = counts.len();
    let width = counts.iter().copied().max().unwrap_or(0);
    let mut first_row = Vec::with_capacity(n);
    let mut padded = Vec::with_capacity(n * width);
    let mut start = 0;
    for &c in &counts {
        first_row.push(start);
        padded.extend_from_slice(&utilities[start..start + c]);
        padded.extend(std::iter::repeat_n(PADDING_UTILITY, width - c));
        start += c;
    }

    let p = logit::utils_to_probs(
        MatrixRef::new(&padded, n, width)?,
        ProbsOptions {
            exponentiated: false,
            allow_zero_probs: opts.allow_zero_probs,
            overflow_protection: !opts.allow_zero_probs,
            return_logsums: opts.want_logsums,
        },
        skip_failed_choices,
    )?;

    Ok(PreparedSample {
        first_row,
        padded,
        width,
        probabilities: p,
    })
}

/// The skip_choice return at core/interaction_sample_simulate.py:416.
/// Compute a logsum per chooser without taking a choice draw.
pub fn sampled_logsums(
    chooser_ids: &[i64],
    utilities: &[f64],
    allow_zero_probs: bool,
    skip_failed_choices: bool,
) -> Result<Vec<f64>, ChoiceError> {
    let opts = SampledChoiceOptions {
        allow_zero_probs,
        want_logsums: true,
        zero_prob_choice_val: None,
    };
    let prepared = prepare(chooser_ids, utilities, opts, skip_failed_choices)?;
    Ok(prepared.probabilities.logsums.expect("requested logsums"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_and_mapping() {
        // Chooser 1 has two alternatives, chooser 2 one.
        let ids = [1, 1, 2];
        let u = [0.0, 0.0, 5.0];
        let alts = [101, 102, 205];
        let r = choose_among_sampled(
            &ids,
            &u,
            &alts,
            &[0.75, 0.2],
            SampledChoiceOptions {
                want_logsums: true,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(r.max_sample_count, 2);
        assert_eq!(r.padded_utilities, vec![0.0, 0.0, 5.0, PADDING_UTILITY]);
        assert_eq!(r.probs[3], 0.0);
        assert_eq!(r.choices, vec![102, 205]);
        assert_eq!(r.logsums.unwrap()[1], 5.0);
    }

    #[test]
    fn all_unavailable_with_allow_zero_probs() {
        let ids = [1, 2];
        let u = [-2000.0, 0.0];
        let alts = [7, 8];
        let r = choose_among_sampled(
            &ids,
            &u,
            &alts,
            &[0.5, 0.5],
            SampledChoiceOptions {
                allow_zero_probs: true,
                want_logsums: false,
                zero_prob_choice_val: Some(-1),
            },
            true,
        )
        .unwrap();
        assert_eq!(r.choices, vec![-1, 8]);
        assert_eq!(r.positions, vec![0, 0]);
    }

    #[test]
    fn unsorted_choosers_rejected() {
        assert!(sample_counts(&[2, 1]).is_err());
        assert_eq!(sample_counts(&[1, 1, 3]).unwrap(), vec![2, 1]);
    }
}

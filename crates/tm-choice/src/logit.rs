//! Multinomial logit: utilities to probabilities, probabilities to choices,
//! and MNL logsums. Ported from ActivitySim 1.6.0 `core/logit.py`,
//! `core/choosing.py`, and `core/simulate.py`.
//!
//! Dtypes follow upstream (`docs/dtype-census.md` section 6): utilities,
//! probabilities, and logsums are float64; choices are int32 positions into
//! the probability columns; uniforms are float64.

use tm_core::math;
use tm_core::rng::Random;

use crate::error::{ChoiceError, FailedRows, FailureReason};
use crate::matrix::{MatrixRef, numpy_row_sum, pandas_row_sum};

/// Exponentiated utilities at or below this become zero
/// (`core/logit.py:26`, used at `:382`).
pub const EXP_UTIL_MIN: f64 = 1e-300;
/// Upper clip for exponentiated utilities in `utils_to_logsums`
/// (`core/logit.py:27`).
pub const EXP_UTIL_MAX: f64 = f64::INFINITY;
/// Lower clip for probabilities (`core/logit.py:39`).
pub const PROB_MIN: f64 = 0.0;
/// Upper clip for probabilities (`core/logit.py:40`).
pub const PROB_MAX: f64 = 1.0;
/// A row whose probabilities miss 1 by more than this is a bad row
/// (`core/logit.py:778`, again in `core/simulate.py` `eval_nl`).
pub const BAD_PROB_THRESHOLD: f64 = 0.001;
/// Choice code ActivitySim writes for a bad row (`core/logit.py:800`).
pub const BAD_CHOICE: i32 = -99;

/// The keyword arguments of `logit.utils_to_probs` (`core/logit.py:277-286`).
/// `Default` gives upstream's defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbsOptions {
    /// The utilities are already exponentiated.
    pub exponentiated: bool,
    /// Rows whose alternatives are all unavailable get all-zero
    /// probabilities instead of being reported.
    pub allow_zero_probs: bool,
    /// Shift each row so its largest utility is zero before exponentiating.
    /// Forced off by `allow_zero_probs` and by `skip_failed_choices`.
    pub overflow_protection: bool,
    /// Also return `ln(sum(exp(u)))` per row.
    pub return_logsums: bool,
}

impl Default for ProbsOptions {
    fn default() -> Self {
        ProbsOptions {
            exponentiated: false,
            allow_zero_probs: false,
            overflow_protection: true,
            return_logsums: false,
        }
    }
}

/// Result of [`utils_to_probs`].
#[derive(Clone, Debug, PartialEq)]
pub struct Probabilities {
    /// Row-major, same shape as the utilities.
    pub probs: Vec<f64>,
    /// One per row when `return_logsums` was set.
    pub logsums: Option<Vec<f64>>,
    /// Rows reported as bad and skipped (only with `skip_failed_choices`).
    pub failed: Vec<FailedRows>,
}

/// `report_bad_choices` (`core/logit.py:70-172`): with `skip_failed_choices`
/// the rows are logged and skipped (`:132-169`); otherwise it raises
/// (`:171-172`).
fn report(
    failed: &mut Vec<FailedRows>,
    reason: FailureReason,
    mask: &[bool],
    skip_failed_choices: bool,
) -> Result<(), ChoiceError> {
    let rows: Vec<usize> = mask
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| b.then_some(i))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let entry = FailedRows { reason, rows };
    if skip_failed_choices {
        failed.push(entry);
        Ok(())
    } else {
        Err(ChoiceError::BadChoices(entry))
    }
}

/// NumPy `max` along a row: NaN propagates.
fn numpy_row_max(row: &[f64]) -> f64 {
    let mut m = row[0];
    for &x in &row[1..] {
        if m.is_nan() || x.is_nan() {
            m = f64::NAN;
        } else if x > m {
            m = x;
        }
    }
    m
}

/// `logit.utils_to_probs` (`core/logit.py:277-449`) for float64 utilities.
///
/// `skip_failed_choices` is ActivitySim's `settings.skip_failed_choices`,
/// `true` by default in 1.6. With it on, overflow protection is always off
/// and bad rows are returned in [`Probabilities::failed`] with all-zero
/// probabilities; with it off, the first bad set of rows is an error.
///
/// The float32 branch of upstream (`utils_arr.dtype == np.float32 and
/// utils_arr.max() > 85`, `:349`, `:356`) never applies to float64
/// utilities, which every `prototype_mtc` call passes.
pub fn utils_to_probs(
    utils: MatrixRef,
    opts: ProbsOptions,
    skip_failed_choices: bool,
) -> Result<Probabilities, ChoiceError> {
    let (rows, cols) = (utils.rows(), utils.cols());

    // core/logit.py:344-357: with allow_zero_probs, overflow protection is
    // replaced by the float32 test, which is false for float64.
    let mut overflow_protection = if opts.allow_zero_probs {
        false
    } else {
        opts.overflow_protection
    };
    // core/logit.py:362-363: skipping failed choices turns the shift off.
    if skip_failed_choices {
        overflow_protection = false;
    }

    let mut arr = utils.data().to_vec();

    // core/logit.py:365-370: subtract each row's maximum. Upstream does this
    // even when `exponentiated` is set; so does this port.
    let shifts = if overflow_protection && rows > 0 {
        if cols == 0 {
            return Err(ChoiceError::EmptyRows);
        }
        let mut shifts = Vec::with_capacity(rows);
        for r in 0..rows {
            let row = &mut arr[r * cols..(r + 1) * cols];
            let m = numpy_row_max(row);
            row.iter_mut().for_each(|x| *x -= m);
            shifts.push(m);
        }
        Some(shifts)
    } else {
        None
    };

    // core/logit.py:372-380
    if !opts.exponentiated {
        arr.iter_mut().for_each(|x| *x = math::exp(*x));
    }

    // core/logit.py:382: `<=`, so exactly 1e-300 becomes zero too. NaN stays.
    arr.iter_mut().for_each(|x| {
        if *x <= EXP_UTIL_MIN {
            *x = 0.0;
        }
    });

    // core/logit.py:384, NumPy's pairwise order for row-contiguous arrays.
    let sums: Vec<f64> = (0..rows)
        .map(|r| numpy_row_sum(&arr[r * cols..(r + 1) * cols]))
        .collect();

    // core/logit.py:386-393
    let logsums = opts.return_logsums.then(|| {
        sums.iter()
            .enumerate()
            .map(|(r, &s)| {
                let l = math::ln(s);
                match &shifts {
                    Some(sh) => l + sh[r],
                    None => l,
                }
            })
            .collect()
    });

    let mut failed = Vec::new();
    // core/logit.py:395-406: exactly zero.
    if !opts.allow_zero_probs {
        let zero: Vec<bool> = sums.iter().map(|&s| s == 0.0).collect();
        report(
            &mut failed,
            FailureReason::AllProbabilitiesZero,
            &zero,
            skip_failed_choices,
        )?;
    }
    // core/logit.py:408-418
    let inf: Vec<bool> = sums.iter().map(|s| s.is_infinite()).collect();
    report(
        &mut failed,
        FailureReason::InfiniteExpUtilities,
        &inf,
        skip_failed_choices,
    )?;
    // core/logit.py:420-431
    let nan: Vec<bool> = sums.iter().map(|s| s.is_nan()).collect();
    report(
        &mut failed,
        FailureReason::NanExpUtilities,
        &nan,
        skip_failed_choices,
    )?;

    // core/logit.py:438 divide; :441 NaN (0/0, inf/inf, NaN rows) to PROB_MIN;
    // :443 clip to [0, 1] (x/0 for x > 0 gives inf, which clips to 1).
    for r in 0..rows {
        let s = sums[r];
        for x in &mut arr[r * cols..(r + 1) * cols] {
            let mut p = *x / s;
            if p.is_nan() {
                p = PROB_MIN;
            }
            *x = p.clamp(PROB_MIN, PROB_MAX);
        }
    }

    Ok(Probabilities {
        probs: arr,
        logsums,
        failed,
    })
}

/// Rows whose probabilities miss 1 by more than [`BAD_PROB_THRESHOLD`]
/// (`core/logit.py:778-781`). The sum is pandas' `sum(axis=1)`, which skips
/// NaN.
pub fn bad_prob_rows(probs: MatrixRef) -> Vec<bool> {
    (0..probs.rows())
        .map(|r| (pandas_row_sum(probs.row(r)) - 1.0).abs() > BAD_PROB_THRESHOLD)
        .collect()
}

/// `choosing.choice_maker` (`core/choosing.py:6-28`): one uniform per row;
/// subtract probabilities in column order and take the first column where the
/// remainder is `<= 0` (`:14-16`). If none is found, take the first column
/// with the strictly largest probability (`:18-27`).
///
/// A row whose probabilities are all zero or NaN leaves upstream's output
/// uninitialized (`np.empty`); such a row always fails the sum check, so
/// [`make_choices`] overwrites it with [`BAD_CHOICE`]. Here it is
/// [`BAD_CHOICE`] directly.
pub fn choice_maker(probs: MatrixRef, rands: &[f64]) -> Result<Vec<i32>, ChoiceError> {
    if rands.len() != probs.rows() {
        return Err(ChoiceError::Shape {
            what: "uniforms (one per row)",
            expected: probs.rows(),
            got: rands.len(),
        });
    }
    let mut out = Vec::with_capacity(probs.rows());
    for (r, &rn) in rands.iter().enumerate() {
        let row = probs.row(r);
        let mut z = rn;
        let mut choice = None;
        for (col, &p) in row.iter().enumerate() {
            z -= p;
            // core/choosing.py:15: `<=`, not `<`.
            if z <= 0.0 {
                choice = Some(col);
                break;
            }
        }
        let choice = match choice {
            Some(c) => c as i32,
            None => {
                // core/choosing.py:23-27: strict `>` against a running max that starts at 0.0.
                let mut max_pr = 0.0;
                let mut pick = BAD_CHOICE;
                for (col, &p) in row.iter().enumerate() {
                    if p > max_pr {
                        pick = col as i32;
                        max_pr = p;
                    }
                }
                pick
            }
        };
        out.push(choice);
    }
    Ok(out)
}

/// Result of [`make_choices`].
#[derive(Clone, Debug, PartialEq)]
pub struct Choices {
    /// Column positions (int32), or [`BAD_CHOICE`] for bad rows.
    pub choices: Vec<i32>,
    /// Bad rows that were reported and skipped.
    pub failed: Vec<FailedRows>,
}

/// `logit.make_choices` (`core/logit.py:747-804`) given the uniforms.
///
/// Upstream draws `rands = random_for_df(probs)` (one per row, `:796`)
/// after the bad-probability check. When this returns an error, upstream
/// would have raised before drawing, so a caller replaying the random
/// streams must check [`bad_prob_rows`] first or not advance its offsets.
///
/// Rows that miss 1 by more than 0.001 get [`BAD_CHOICE`] whatever
/// `allow_bad_probs` says (`:800` is unconditional); `allow_bad_probs` only
/// suppresses the report.
pub fn make_choices(
    probs: MatrixRef,
    rands: &[f64],
    allow_bad_probs: bool,
    skip_failed_choices: bool,
) -> Result<Choices, ChoiceError> {
    let bad = bad_prob_rows(probs);
    let mut failed = Vec::new();
    if !allow_bad_probs {
        report(
            &mut failed,
            FailureReason::ProbabilitiesDoNotSumToOne,
            &bad,
            skip_failed_choices,
        )?;
    }
    let mut choices = choice_maker(probs, rands)?;
    for (c, &b) in choices.iter_mut().zip(&bad) {
        if b {
            *c = BAD_CHOICE;
        }
    }
    Ok(Choices { choices, failed })
}

/// `make_choices` with its draw: one uniform per chooser from `channel`
/// (`core/logit.py:796`), drawn only when the bad-probability check passes
/// or is skipped. Returns the choices and the uniforms.
pub fn draw_and_make_choices(
    rng: &mut Random,
    channel: &str,
    chooser_ids: &[i64],
    probs: MatrixRef,
    allow_bad_probs: bool,
    skip_failed_choices: bool,
) -> Result<(Choices, Vec<f64>), ChoiceError> {
    if chooser_ids.len() != probs.rows() {
        return Err(ChoiceError::Shape {
            what: "chooser IDs (one per row)",
            expected: probs.rows(),
            got: chooser_ids.len(),
        });
    }
    if !allow_bad_probs && !skip_failed_choices {
        let bad = bad_prob_rows(probs);
        report(
            &mut Vec::new(),
            FailureReason::ProbabilitiesDoNotSumToOne,
            &bad,
            false,
        )?;
    }
    let rands = rng.random_for_ids(channel, chooser_ids, 1)?;
    let choices = make_choices(probs, &rands, allow_bad_probs, skip_failed_choices)?;
    Ok((choices, rands))
}

/// Result of [`eval_mnl`].
#[derive(Clone, Debug, PartialEq)]
pub struct MnlChoices {
    pub probs: Vec<f64>,
    pub choices: Vec<i32>,
    pub failed: Vec<FailedRows>,
}

/// The choice part of `simulate.eval_mnl` without explicit error terms
/// (`core/simulate.py` `eval_mnl`): `utils_to_probs` with default options,
/// then `make_choices` with the given uniforms.
pub fn eval_mnl(
    utils: MatrixRef,
    rands: &[f64],
    skip_failed_choices: bool,
) -> Result<MnlChoices, ChoiceError> {
    let p = utils_to_probs(utils, ProbsOptions::default(), skip_failed_choices)?;
    let probs_ref = MatrixRef::new(&p.probs, utils.rows(), utils.cols())?;
    let c = make_choices(probs_ref, rands, false, skip_failed_choices)?;
    let mut failed = p.failed;
    failed.extend(c.failed);
    Ok(MnlChoices {
        probs: p.probs,
        choices: c.choices,
        failed,
    })
}

/// `simulate.eval_mnl_logsums` (`core/simulate.py` `eval_mnl_logsums`):
/// `np.log(np.exp(utilities).sum(axis=1))`, with no clipping and no shift.
pub fn mnl_logsums(utils: MatrixRef) -> Vec<f64> {
    let mut buf = Vec::with_capacity(utils.cols());
    (0..utils.rows())
        .map(|r| {
            buf.clear();
            buf.extend(utils.row(r).iter().map(|&u| math::exp(u)));
            math::ln(numpy_row_sum(&buf))
        })
        .collect()
}

/// The draw in `logit.interaction_dataset` (`core/logit.py:845-857`): the
/// positions of the alternatives each chooser sees, chooser-major.
///
/// `sample_size` of `None` or `Some(0)` means every alternative (Python's
/// `sample_size or numalts`). When the sample is smaller than the
/// alternatives, each chooser gets `choice(n_alts, sample_size,
/// replace=False)` from its stream (`:853-855`); otherwise every
/// alternative in order (`:857`). A sample larger than the alternatives is
/// an error, as the column repeat at `:875` fails upstream.
pub fn interaction_dataset_positions(
    rng: &mut Random,
    channel: &str,
    chooser_ids: &[i64],
    n_alts: usize,
    sample_size: Option<usize>,
) -> Result<Vec<usize>, ChoiceError> {
    let sample_size = match sample_size {
        Some(s) if s > 0 => s,
        _ => n_alts,
    };
    if sample_size < n_alts {
        let positions = rng.choice_for_ids(channel, chooser_ids, n_alts, sample_size)?;
        Ok(positions.into_iter().map(|p| p as usize).collect())
    } else if sample_size == n_alts {
        Ok((0..chooser_ids.len()).flat_map(|_| 0..n_alts).collect())
    } else {
        Err(ChoiceError::Shape {
            what: "interaction_dataset sample (alternatives per chooser)",
            expected: sample_size,
            got: n_alts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(data: &[f64], rows: usize, cols: usize) -> MatrixRef<'_> {
        MatrixRef::new(data, rows, cols).unwrap()
    }

    #[test]
    fn probabilities_sum_to_one_and_match_softmax() {
        let u = [0.0, 1.0, -2.0];
        let p = utils_to_probs(m(&u, 1, 3), ProbsOptions::default(), true).unwrap();
        let e: Vec<f64> = u.iter().map(|&x| math::exp(x)).collect();
        let s: f64 = e.iter().sum();
        for (got, want) in p.probs.iter().zip(e.iter().map(|x| x / s)) {
            assert_eq!(*got, want);
        }
    }

    #[test]
    fn exp_util_min_is_inclusive() {
        // exp(ln(1e-300)) lands at or just around 1e-300; feed exponentiated
        // values to test the threshold exactly.
        let u = [1e-300, 1.0, 2e-300];
        let opts = ProbsOptions {
            exponentiated: true,
            ..ProbsOptions::default()
        };
        let p = utils_to_probs(m(&u, 1, 3), opts, true).unwrap();
        assert_eq!(p.probs[0], 0.0);
        assert!(p.probs[2] > 0.0);
    }

    #[test]
    fn all_unavailable_row_is_reported_or_skipped() {
        let u = [-1000.0, -2000.0, 0.0, 0.0];
        let p = utils_to_probs(m(&u, 2, 2), ProbsOptions::default(), true).unwrap();
        assert_eq!(&p.probs[..2], &[0.0, 0.0]);
        assert_eq!(&p.probs[2..], &[0.5, 0.5]);
        assert_eq!(p.failed.len(), 1);
        assert_eq!(p.failed[0].reason, FailureReason::AllProbabilitiesZero);
        assert_eq!(p.failed[0].rows, vec![0]);
        // Without skipping, the overflow shift rescues the row ...
        let p = utils_to_probs(m(&u, 2, 2), ProbsOptions::default(), false).unwrap();
        assert_eq!(&p.probs[..2], &[1.0, 0.0]);
        // ... and with the shift off it is an error.
        let no_shift = ProbsOptions {
            overflow_protection: false,
            ..ProbsOptions::default()
        };
        let err = utils_to_probs(m(&u, 2, 2), no_shift, false).unwrap_err();
        assert!(matches!(err, ChoiceError::BadChoices(f) if f.rows == vec![0]));
        // allow_zero_probs: no report, zeros returned.
        let opts = ProbsOptions {
            allow_zero_probs: true,
            ..ProbsOptions::default()
        };
        let p = utils_to_probs(m(&u, 2, 2), opts, false).unwrap();
        assert!(p.failed.is_empty());
        assert_eq!(&p.probs[..2], &[0.0, 0.0]);
    }

    #[test]
    fn overflow_shift_only_without_skip() {
        let u = [800.0, 799.0];
        // Skipping failed choices turns the shift off: exp overflows, inf/inf.
        let p = utils_to_probs(m(&u, 1, 2), ProbsOptions::default(), true).unwrap();
        assert_eq!(p.failed[0].reason, FailureReason::InfiniteExpUtilities);
        assert_eq!(p.probs, vec![0.0, 0.0]);
        // Without skipping, the shift keeps it finite.
        let opts = ProbsOptions {
            return_logsums: true,
            ..ProbsOptions::default()
        };
        let p = utils_to_probs(m(&u, 1, 2), opts, false).unwrap();
        assert!((p.probs[0] - 1.0 / (1.0 + math::exp(-1.0))).abs() < 1e-15);
        let l = p.logsums.unwrap()[0];
        assert!((l - (800.0 + math::ln(1.0 + math::exp(-1.0)))).abs() < 1e-12);
    }

    #[test]
    fn choice_maker_uses_less_or_equal() {
        // z - 0.25 == 0 exactly picks column 0.
        let p = [0.25, 0.75];
        assert_eq!(choice_maker(m(&p, 1, 2), &[0.25]).unwrap(), vec![0]);
        assert_eq!(
            choice_maker(m(&p, 1, 2), &[f64::from_bits(0.25f64.to_bits() + 1)]).unwrap(),
            vec![1]
        );
    }

    #[test]
    fn choice_maker_fallback_takes_first_largest() {
        // Probabilities sum to 0.9995 (not bad); a draw above the sum falls through.
        let p = [0.4, 0.5995, 0.0];
        assert_eq!(choice_maker(m(&p, 1, 3), &[0.9999]).unwrap(), vec![1]);
        let p = [0.49975, 0.49975, 0.0];
        assert_eq!(choice_maker(m(&p, 1, 3), &[0.9999]).unwrap(), vec![0]);
    }

    #[test]
    fn bad_rows_get_minus_99_even_when_allowed() {
        let p = [0.5, 0.4, 0.5, 0.5];
        let c = make_choices(m(&p, 2, 2), &[0.1, 0.1], true, false).unwrap();
        assert_eq!(c.choices, vec![BAD_CHOICE, 0]);
        assert!(c.failed.is_empty());
        let c = make_choices(m(&p, 2, 2), &[0.1, 0.1], false, true).unwrap();
        assert_eq!(c.choices, vec![BAD_CHOICE, 0]);
        assert_eq!(c.failed[0].rows, vec![0]);
        assert!(make_choices(m(&p, 2, 2), &[0.1, 0.1], false, false).is_err());
        // Within 0.001 of 1 is good.
        let p = [0.5, 0.4995];
        assert_eq!(
            make_choices(m(&p, 1, 2), &[0.1], false, false)
                .unwrap()
                .choices,
            vec![0]
        );
    }

    #[test]
    fn mnl_logsum() {
        let u = [0.0, 0.0];
        assert_eq!(mnl_logsums(m(&u, 1, 2)), vec![math::ln(2.0)]);
    }

    #[test]
    fn interaction_dataset_draws_only_when_sampling() {
        let mut rng = Random::new();
        rng.begin_step("test_step").unwrap();
        rng.add_channel("persons", &[1, 2]).unwrap();
        let all = interaction_dataset_positions(&mut rng, "persons", &[1, 2], 3, None).unwrap();
        assert_eq!(all, vec![0, 1, 2, 0, 1, 2]);
        assert_eq!(rng.channel("persons").unwrap().offset(1), Some(0));
        let some = interaction_dataset_positions(&mut rng, "persons", &[1, 2], 3, Some(2)).unwrap();
        assert_eq!(some.len(), 4);
        assert!(some.iter().all(|&p| p < 3));
        assert_ne!(some[0], some[1]);
        assert_eq!(rng.channel("persons").unwrap().offset(1), Some(2));
        assert!(interaction_dataset_positions(&mut rng, "persons", &[1, 2], 3, Some(4)).is_err());
    }
}

//! Inverse-CDF sampling of alternatives, ported from ActivitySim 1.6.0
//! `core/choosing.py` (`_sample_choices_maker_preserve_ordering`) and
//! `core/interaction_sample.py` (`make_sample_choices`, the pick-count and
//! de-duplication block of `_interaction_sample`, and the final ordering in
//! `interaction_sample`).
//!
//! Only the default `inverse_cdf` method is ported; explicit error terms and
//! Poisson sampling are off in `prototype_mtc`.
//!
//! Dtypes (`docs/dtype-census.md` section 6): sampled alternatives int32,
//! `prob` float32, `pick_count` uint32, uniforms float64.

use std::collections::BTreeMap;

use crate::error::ChoiceError;
use crate::matrix::{MatrixRef, pandas_row_sum};

/// `_sample_choices_maker_preserve_ordering` (`core/choosing.py:93-153`).
///
/// `rands` holds `sample_size` uniforms per chooser, row-major. For each
/// chooser the uniforms are visited in ascending order while a running sum of
/// probabilities walks the alternatives; a uniform takes the current
/// alternative while `running_sum > uniform`, strictly (`:130`). Results
/// keep the uniforms' original positions (`:131-132`), so the output is
/// chooser-major in draw order: element `c * sample_size + s` belongs to
/// uniform `s` of chooser `c` (`core/interaction_sample.py:430-436` flattens
/// in Fortran order).
///
/// If the uniforms outrun the probabilities (a sum below 1), the rest take the
/// last alternative whose probability is at least 1e-30 (`:139-151`).
///
/// Alternative IDs are stored as int32 (`:121`); a wider ID wraps, as the
/// numba store does. Probabilities are stored as float32 (`:124`), rounded
/// to nearest.
pub fn sample_choices_maker(
    probs: MatrixRef,
    rands: &[f64],
    sample_size: usize,
    alt_ids: &[i64],
) -> Result<(Vec<i32>, Vec<f32>), ChoiceError> {
    let (n_choosers, n_alts) = (probs.rows(), probs.cols());
    if rands.len() != n_choosers * sample_size {
        return Err(ChoiceError::Shape {
            what: "uniforms (sample_size per chooser)",
            expected: n_choosers * sample_size,
            got: rands.len(),
        });
    }
    if alt_ids.len() != n_alts {
        return Err(ChoiceError::Shape {
            what: "alternative IDs (one per column)",
            expected: n_alts,
            got: alt_ids.len(),
        });
    }
    if n_alts == 0 && n_choosers > 0 && sample_size > 0 {
        return Err(ChoiceError::NoAlternatives);
    }
    let mut choices = vec![0i32; n_choosers * sample_size];
    let mut choice_probs = vec![0f32; n_choosers * sample_size];
    let mut order: Vec<usize> = Vec::with_capacity(sample_size);
    for c in 0..n_choosers {
        let row = probs.row(c);
        let r = &rands[c * sample_size..(c + 1) * sample_size];
        // core/choosing.py:127 `np.argsort`, not stable; uniforms that tie
        // fall in the same alternative, so the order among ties cannot change
        // the result.
        order.clear();
        order.extend(0..sample_size);
        order.sort_by(|&a, &b| r[a].total_cmp(&r[b]));
        let out = c * sample_size;
        let mut s = 0usize;
        let mut z = 0.0f64;
        for a in 0..n_alts {
            z += row[a];
            // core/choosing.py:130: strict `>`.
            while s < sample_size && z > r[order[s]] {
                choices[out + order[s]] = alt_ids[a] as i32;
                choice_probs[out + order[s]] = row[a] as f32;
                s += 1;
            }
            if s >= sample_size {
                break;
            }
        }
        if s < sample_size {
            // core/choosing.py:144-147: slip back past alternatives below 1e-30.
            let mut a = n_alts - 1;
            while row[a] < 1e-30 && a > 0 {
                a -= 1;
            }
            while s < sample_size {
                choices[out + order[s]] = alt_ids[a] as i32;
                choice_probs[out + order[s]] = row[a] as f32;
                s += 1;
            }
        }
    }
    Ok((choices, choice_probs))
}

/// Rows whose probabilities sum to exactly zero (`core/interaction_sample.py:398`,
/// pandas' NaN-skipping sum). With `allow_zero_probs`, these rows are
/// dropped before the uniforms are drawn.
pub fn zero_prob_rows(probs: MatrixRef) -> Vec<bool> {
    (0..probs.rows())
        .map(|r| pandas_row_sum(probs.row(r)) == 0.0)
        .collect()
}

/// The long table `make_sample_choices` returns: one row per draw,
/// chooser-major in draw order (`core/interaction_sample.py:430-437`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SampleDraws {
    pub chooser_ids: Vec<i64>,
    pub alternatives: Vec<i32>,
    pub rands: Vec<f64>,
    pub probs: Vec<f32>,
}

impl SampleDraws {
    pub fn len(&self) -> usize {
        self.chooser_ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chooser_ids.is_empty()
    }
}

/// `make_sample_choices` (`core/interaction_sample.py:360-451`).
///
/// `probs` has one row per chooser (IDs in `chooser_ids`) and one column per
/// alternative (IDs in `alt_ids`). With `allow_zero_probs`, rows whose
/// probabilities sum to zero are dropped first (`:397-405`) and `rands`
/// covers only the rows kept, as `random_for_df(probs, n=sample_size)` is
/// called after the drop (`:408`); see [`zero_prob_rows`].
pub fn make_sample_choices(
    probs: MatrixRef,
    chooser_ids: &[i64],
    alt_ids: &[i64],
    sample_size: usize,
    rands: &[f64],
    allow_zero_probs: bool,
) -> Result<SampleDraws, ChoiceError> {
    if chooser_ids.len() != probs.rows() {
        return Err(ChoiceError::Shape {
            what: "chooser IDs (one per row)",
            expected: probs.rows(),
            got: chooser_ids.len(),
        });
    }
    let cols = probs.cols();
    let (kept_data, kept_ids): (Vec<f64>, Vec<i64>) = if allow_zero_probs {
        let zero = zero_prob_rows(probs);
        if zero.iter().all(|&z| z) {
            // core/interaction_sample.py:399-402: an empty frame.
            return Ok(SampleDraws::default());
        }
        let mut data = Vec::new();
        let mut ids = Vec::new();
        for (r, &z) in zero.iter().enumerate() {
            if !z {
                data.extend_from_slice(probs.row(r));
                ids.push(chooser_ids[r]);
            }
        }
        (data, ids)
    } else {
        (probs.data().to_vec(), chooser_ids.to_vec())
    };
    let kept = MatrixRef::new(&kept_data, kept_ids.len(), cols)?;
    let (alternatives, out_probs) = sample_choices_maker(kept, rands, sample_size, alt_ids)?;
    let chooser_ids = kept_ids
        .iter()
        .flat_map(|&id| std::iter::repeat_n(id, sample_size))
        .collect();
    Ok(SampleDraws {
        chooser_ids,
        alternatives,
        rands: rands.to_vec(),
        probs: out_probs,
    })
}

/// The sample `_interaction_sample` returns: one row per distinct
/// (chooser, alternative), with its probability and how many draws picked it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub chooser_ids: Vec<i64>,
    pub alternatives: Vec<i32>,
    /// float32 (`core/interaction_sample.py:998`).
    pub probs: Vec<f32>,
    /// uint32 (`core/interaction_sample.py:1000`).
    pub pick_counts: Vec<u32>,
}

impl Sample {
    pub fn len(&self) -> usize {
        self.chooser_ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chooser_ids.is_empty()
    }
}

/// Pick counts and de-duplication (`core/interaction_sample.py:960-1000`):
/// `pick_count` is the number of draws of each (chooser, alternative); only
/// the first draw of each pair is kept, in draw order (`:963-974`). The
/// `rand` column is dropped (`:991-993`).
pub fn collapse_duplicates(draws: &SampleDraws) -> Sample {
    let mut counts: BTreeMap<(i64, i32), u32> = BTreeMap::new();
    for (&c, &a) in draws.chooser_ids.iter().zip(&draws.alternatives) {
        *counts.entry((c, a)).or_insert(0) += 1;
    }
    let mut seen: BTreeMap<(i64, i32), ()> = BTreeMap::new();
    let mut out = Sample::default();
    for i in 0..draws.len() {
        let key = (draws.chooser_ids[i], draws.alternatives[i]);
        if seen.insert(key, ()).is_none() {
            out.chooser_ids.push(key.0);
            out.alternatives.push(key.1);
            out.probs.push(draws.probs[i]);
            out.pick_counts.push(counts[&key]);
        }
    }
    out
}

/// The order `interaction_sample` leaves the sample in
/// (`core/interaction_sample.py:1167-1168`): `sort_values(by=alt)` then a
/// stable `sort_index`, which is ascending chooser ID, then ascending
/// alternative within a chooser (alternatives are unique per chooser after
/// [`collapse_duplicates`], so the unstable first sort cannot matter).
pub fn canonical_order(sample: &Sample) -> Sample {
    let mut idx: Vec<usize> = (0..sample.len()).collect();
    idx.sort_by_key(|&i| (sample.chooser_ids[i], sample.alternatives[i]));
    Sample {
        chooser_ids: idx.iter().map(|&i| sample.chooser_ids[i]).collect(),
        alternatives: idx.iter().map(|&i| sample.alternatives[i]).collect(),
        probs: idx.iter().map(|&i| sample.probs[i]).collect(),
        pick_counts: idx.iter().map(|&i| sample.pick_counts[i]).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_comparison_and_original_positions() {
        // Running sums 0.25, 0.75, 1.0. A uniform equal to 0.25 is not below
        // the first sum (strict `>`), so it takes alternative 1.
        let p = [0.25, 0.5, 0.25];
        let m = MatrixRef::new(&p, 1, 3).unwrap();
        let (alts, probs) = sample_choices_maker(m, &[0.9, 0.25, 0.1], 3, &[10, 20, 30]).unwrap();
        assert_eq!(alts, vec![30, 20, 10]);
        assert_eq!(probs, vec![0.25f32, 0.5, 0.25]);
    }

    #[test]
    fn slip_back_over_tiny_probabilities() {
        // Sum 0.9; a uniform of 0.95 falls off the end and slips back past the
        // 1e-31 alternative to alternative 1.
        let p = [0.5, 0.4, 1e-31];
        let m = MatrixRef::new(&p, 1, 3).unwrap();
        let (alts, _) = sample_choices_maker(m, &[0.95, 0.1], 2, &[1, 2, 3]).unwrap();
        assert_eq!(alts, vec![2, 1]);
    }

    #[test]
    fn collapse_counts_and_keeps_first() {
        let d = SampleDraws {
            chooser_ids: vec![7, 7, 7, 5, 5],
            alternatives: vec![3, 1, 3, 2, 2],
            rands: vec![0.0; 5],
            probs: vec![0.5, 0.25, 0.5, 1.0, 1.0],
        };
        let s = collapse_duplicates(&d);
        assert_eq!(s.chooser_ids, vec![7, 7, 5]);
        assert_eq!(s.alternatives, vec![3, 1, 2]);
        assert_eq!(s.pick_counts, vec![2, 1, 2]);
        let c = canonical_order(&s);
        assert_eq!(c.chooser_ids, vec![5, 7, 7]);
        assert_eq!(c.alternatives, vec![2, 1, 3]);
        assert_eq!(c.pick_counts, vec![2, 1, 2]);
    }

    #[test]
    fn zero_rows_dropped_before_drawing() {
        let p = [0.0, 0.0, 0.5, 0.5];
        let m = MatrixRef::new(&p, 2, 2).unwrap();
        let d = make_sample_choices(m, &[1, 2], &[10, 11], 2, &[0.1, 0.9], true).unwrap();
        assert_eq!(d.chooser_ids, vec![2, 2]);
        assert_eq!(d.alternatives, vec![10, 11]);
        assert!(make_sample_choices(m, &[1, 2], &[10, 11], 2, &[0.1, 0.9], false).is_err());
    }
}

//! Probabilistic scheduling (`abm/models/util/probabilistic_scheduling.py`)
//! in its departure-based mode: each chooser joins a row of a probability
//! table, probabilities outside the chooser's earliest-to-latest window are
//! zeroed, the residual becomes a `fail` alternative, and one uniform per
//! chooser picks a column.
//!
//! The stop-duration and relative modes are not ported; `prototype_mtc`
//! uses the departure mode.

use std::collections::HashMap;

use tm_choice::MatrixRef;
use tm_choice::logit::{bad_prob_rows, draw_and_make_choices};
use tm_choice::numsum::np_row_sum;
use tm_core::rng::Random;
use tm_core::table::Column;

use crate::error::{Error, Result, bail};
use crate::pandas_csv::{CsvColumn, CsvFrame};

/// `PROBS_JOIN_COLUMNS_DEPARTURE_BASED` (`abm/models/trip_scheduling.py:46-51`).
pub const PROBS_JOIN_COLUMNS_DEPARTURE_BASED: [&str; 4] =
    ["primary_purpose", "outbound", "tour_hour", "trip_num"];

/// One value of a join column, compared as pandas `merge` compares the
/// values of a categorical or string, bool, or integer column.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum JoinKey {
    Str(String),
    Bool(bool),
    Int(i64),
    /// NaN or a missing label; pandas joins it to nothing here (the
    /// probability tables have no missing keys).
    Missing,
}

/// The join values of one column, one per row.
pub fn join_keys(c: &Column, what: &str) -> Result<Vec<JoinKey>> {
    Ok(match c {
        Column::Bool(v) => v.iter().map(|&b| JoinKey::Bool(b)).collect(),
        Column::Str(_) | Column::Cat { .. } => crate::tours::table::labels(c, what)?
            .into_iter()
            .map(|l| l.map_or(JoinKey::Missing, JoinKey::Str))
            .collect(),
        other => match other.to_i64() {
            Some(v) => v.into_iter().map(JoinKey::Int).collect(),
            None => bail!(
                "{what}: a {} column cannot be a join key here",
                other.dtype()
            ),
        },
    })
}

fn csv_join_keys(c: &CsvColumn, what: &str) -> Result<Vec<JoinKey>> {
    Ok(match c {
        CsvColumn::Bool(v) => v.iter().map(|&b| JoinKey::Bool(b)).collect(),
        CsvColumn::Int(v) => v.iter().map(|&i| JoinKey::Int(i)).collect(),
        CsvColumn::Str(v) => v
            .iter()
            .map(|s| s.clone().map_or(JoinKey::Missing, JoinKey::Str))
            .collect(),
        CsvColumn::Float(_) => bail!("{what}: a float column cannot be a join key here"),
    })
}

/// A probability table (`trip_scheduling_probs.csv` and the like): the join
/// columns, and the probability columns (every other column, in file order,
/// `probabilistic_scheduling.py:117`).
#[derive(Clone, Debug)]
pub struct ProbsSpec {
    pub join_cols: Vec<String>,
    pub prob_cols: Vec<String>,
    /// Join key of each row to its row position.
    rows: HashMap<Vec<JoinKey>, usize>,
    /// `probs[row][column]`
    pub probs: Vec<Vec<f64>>,
}

impl ProbsSpec {
    /// Build from the CSV as `pd.read_csv(comment="#")` reads it.
    pub fn from_csv(f: &CsvFrame, join_cols: &[String], file: &str) -> Result<ProbsSpec> {
        let mut key_cols = Vec::new();
        for c in join_cols {
            let Some(col) = f.column(c) else {
                bail!("{file} has no join column '{c}'");
            };
            key_cols.push(csv_join_keys(col, &format!("{file}.{c}"))?);
        }
        let prob_cols: Vec<String> = f
            .names
            .iter()
            .filter(|n| !join_cols.contains(n))
            .cloned()
            .collect();
        let mut prob_values = Vec::new();
        for c in &prob_cols {
            let v = match f.column(c).expect("listed") {
                CsvColumn::Float(v) => v.clone(),
                CsvColumn::Int(v) => v.iter().map(|&x| x as f64).collect(),
                other => bail!(
                    "{file}: probability column '{c}' is {}, not numeric",
                    other.dtype_name()
                ),
            };
            prob_values.push(v);
        }
        let n = f.len();
        let mut rows = HashMap::new();
        let mut probs = Vec::with_capacity(n);
        for r in 0..n {
            let key: Vec<JoinKey> = key_cols.iter().map(|k| k[r].clone()).collect();
            if rows.insert(key.clone(), r).is_some() {
                // A left merge would give the chooser one row per match.
                bail!("{file}: two rows have the join key {key:?}");
            }
            probs.push(prob_values.iter().map(|v| v[r]).collect());
        }
        Ok(ProbsSpec {
            join_cols: join_cols.to_vec(),
            prob_cols,
            rows,
            probs,
        })
    }

    /// The row a key joins, if any.
    pub fn row(&self, key: &[JoinKey]) -> Option<usize> {
        self.rows.get(key).copied()
    }
}

/// `DataFrame.sum(axis=1)` (skipping NaN) of a float frame held row-major
/// here, in the order pandas sums it.
///
/// pandas sums `axis=1` over the transposed block, a column-major view of
/// the rows, so NumPy adds each row's values left to right. When any value
/// in the frame is NaN, `nanops` first makes a row-major copy with NaN set
/// to zero, and NumPy then sums each row pairwise
/// (`pandas/core/nanops.py` `_get_values`; `pandas/core/frame.py` `_reduce`).
pub fn frame_row_sums(data: &[f64], rows: usize, cols: usize) -> Vec<f64> {
    let any_nan = data.iter().any(|x| x.is_nan());
    (0..rows)
        .map(|r| {
            let row = &data[r * cols..(r + 1) * cols];
            if any_nan {
                let filled: Vec<f64> = row
                    .iter()
                    .map(|&x| if x.is_nan() { 0.0 } else { x })
                    .collect();
                np_row_sum(&filled)
            } else {
                let mut s = 0.0;
                for &x in row {
                    s += x;
                }
                s
            }
        })
        .collect()
}

/// The choosers of one [`make_scheduling_choices`] call.
pub struct SchedulingChoosers<'a> {
    /// Row IDs (trip IDs), which seed the draws.
    pub ids: &'a [i64],
    /// Join key of each chooser, in the spec's join column order.
    pub keys: &'a [Vec<JoinKey>],
    /// Earliest and latest allowed period (float64 upstream; NaN allows none).
    pub earliest: &'a [f64],
    pub latest: &'a [f64],
}

/// What [`make_scheduling_choices`] returns.
#[derive(Clone, Debug, Default)]
pub struct SchedulingChoices {
    /// The chosen period for each chooser, `None` where the `fail`
    /// alternative was chosen.
    pub depart: Vec<Option<i64>>,
    /// The probabilities passed to `make_choices`, row-major, with `fail` last.
    pub probs: Vec<f64>,
    /// The chosen column of each chooser (`fail` is the last).
    pub positions: Vec<i32>,
    /// The uniform draw of each chooser.
    pub rands: Vec<f64>,
}

/// `make_scheduling_choices` (`probabilistic_scheduling.py:242-365`) with
/// `scheduling_mode="departure"` and `clip_earliest_latest=True`:
///
/// 1. Left-join each chooser to the probability table on the join columns
///    (`:284-286`); a chooser with no row gets NaN probabilities.
/// 2. `_clip_probs` (`:16-62`): divide each row by its sum, then zero the
///    columns whose period (`depart_alt_base` plus the column position) is
///    before `earliest` or after `latest`.
/// 3. For the first trip in a leg, divide by the row sum again and set NaN
///    to 0 (`:123-125`).
/// 4. Add `fail = 1 - clip(row sum, 0, 1)` (`:196`).
/// 5. `make_choices` with one uniform per chooser from `channel`
///    (`:309-311`), then period = column + `depart_alt_base`, and `fail`
///    means no choice (`:201-239`, `:353-355`).
///
/// A chooser's choice must fall inside its window (`:357-363`, asserted
/// upstream). No draw is made for an empty set of choosers.
pub fn make_scheduling_choices(
    rng: &mut Random,
    channel: &str,
    choosers: &SchedulingChoosers<'_>,
    spec: &ProbsSpec,
    depart_alt_base: i64,
    first_trip_in_leg: bool,
    skip_failed_choices: bool,
) -> Result<SchedulingChoices> {
    let n = choosers.ids.len();
    if n == 0 {
        return Ok(SchedulingChoices::default());
    }
    let k = spec.prob_cols.len();
    // :284-286 and :117-121
    let mut probs = vec![f64::NAN; n * k];
    for (i, key) in choosers.keys.iter().enumerate() {
        if let Some(r) = spec.row(key) {
            probs[i * k..(i + 1) * k].copy_from_slice(&spec.probs[r]);
        }
    }
    // :41 probs.div(probs.sum(axis=1), axis=0)
    let sums = frame_row_sums(&probs, n, k);
    for i in 0..n {
        for j in 0..k {
            probs[i * k + j] /= sums[i];
        }
    }
    // :43-60 probs * clip_mask
    for i in 0..n {
        let (lo, hi) = (choosers.earliest[i], choosers.latest[i]);
        for j in 0..k {
            let period = (j as i64 + depart_alt_base) as f64;
            let inside = period >= lo && period <= hi;
            probs[i * k + j] *= if inside { 1.0 } else { 0.0 };
        }
    }
    // :123-125
    if first_trip_in_leg {
        let sums = frame_row_sums(&probs, n, k);
        for i in 0..n {
            for j in 0..k {
                let v = probs[i * k + j] / sums[i];
                probs[i * k + j] = if v.is_nan() { 0.0 } else { v };
            }
        }
    }
    // :196 chooser_probs["fail"] = 1 - chooser_probs.sum(axis=1).clip(0, 1)
    let sums = frame_row_sums(&probs, n, k);
    let kk = k + 1;
    let mut with_fail = Vec::with_capacity(n * kk);
    for i in 0..n {
        with_fail.extend_from_slice(&probs[i * k..(i + 1) * k]);
        let s = sums[i];
        // Series.clip leaves NaN as it is.
        let clipped = if s.is_nan() { s } else { s.clamp(0.0, 1.0) };
        with_fail.push(1.0 - clipped);
    }
    let pm = MatrixRef::new(&with_fail, n, kk).map_err(|e| Error::new(e.to_string()))?;
    if bad_prob_rows(pm).iter().any(|&b| b) {
        // With the fail column every row sums to 1; upstream would report
        // the rows and, with skip_failed_choices, skip their households.
        bail!(
            "probabilistic scheduling: probabilities do not add up to 1 (not reached in prototype_mtc)"
        );
    }
    let (choices, rands) =
        draw_and_make_choices(rng, channel, choosers.ids, pm, false, skip_failed_choices)
            .map_err(|e| Error::new(e.to_string()))?;
    // :210 failed = choices == choice_cols.get_loc("fail")
    let fail = k as i32;
    let mut depart = Vec::with_capacity(n);
    for i in 0..n {
        let c = choices.choices[i];
        if c == fail {
            depart.push(None);
            continue;
        }
        if c < 0 {
            bail!(
                "probabilistic scheduling: chooser {} got choice {c}",
                choosers.ids[i]
            );
        }
        // :237
        let d = i64::from(c) + depart_alt_base;
        // :357-363
        let df = d as f64;
        if !(df >= choosers.earliest[i] && df <= choosers.latest[i]) {
            bail!(
                "probabilistic scheduling: trip {} departs at {d}, outside [{}, {}]",
                choosers.ids[i],
                choosers.earliest[i],
                choosers.latest[i]
            );
        }
        depart.push(Some(d));
    }
    Ok(SchedulingChoices {
        depart,
        probs: with_fail,
        positions: choices.choices,
        rands,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_sums_follow_pandas() {
        // No NaN: left to right.
        let a = [1e16, 1.0, -1e16, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        assert_eq!(
            frame_row_sums(&a, 1, 10),
            vec![((((1e16 + 1.0) - 1e16) + 1.0) + 1.0)]
        );
        // A NaN anywhere: pairwise with NaN as zero, for every row.
        let mut b = vec![0.0; 32];
        b[0] = 1e16;
        b[8] = -1e16;
        b[1] = 1.0;
        b[9] = 1.0;
        b[20] = f64::NAN;
        let s = frame_row_sums(&b, 2, 16);
        assert_eq!(s[0], 2.0);
        assert_eq!(s[1], 0.0);
        // The same first row without any NaN in the frame sums left to right.
        b[20] = 0.0;
        assert_eq!(frame_row_sums(&b, 2, 16)[0], 1.0);
    }
}

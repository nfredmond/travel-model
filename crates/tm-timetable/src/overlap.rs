//! Household and person time-window overlap, ported from ActivitySim 1.6.0
//! `abm/models/util/overlap.py`.
//!
//! These read the person timetable after mandatory tour scheduling and
//! measure free time: the longest run of periods two household members are
//! both free (`hh_time_window_overlap`, `person_time_window_overlap`), and
//! each person's longest free run (`person_max_window`). Joint tour
//! frequency, composition, and participation and non-mandatory tour
//! frequency use them.
//!
//! Results keep upstream's types. The overlap tables are int8, except that
//! `hh_time_window_overlap` adds a pair type no household has as an int64
//! column of zeros (`overlap.py:182-184`). A max-run Series is int64 when
//! every row had a free run and float64 otherwise, because pandas'
//! `reindex` introduces NaN before `fillna(0)` (`overlap.py:131-132`,
//! `:244-245`); [`MaxRun::float64`] says which.

use std::collections::BTreeMap;

use tm_core::table::{Column, Table};

use crate::{Grid, Result, TimeTable, TimetableError, same_len};

/// Run-length encoding of the rows of an array (`rle`,
/// `abm/models/util/overlap.py:15-92`).
///
/// The first and last columns are padding and belong to no run. For each
/// run of equal values in columns `1..cols - 1`, in row-major order: the
/// row, the start column, the length, and the value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rle {
    pub row_id: Vec<i64>,
    pub start_pos: Vec<i64>,
    pub run_length: Vec<i64>,
    pub run_val: Vec<i64>,
}

/// `rle(a)` (`overlap.py:15-92`), step for step.
pub fn rle(a: &Grid<i64>) -> Result<Rle> {
    if a.cols < 2 {
        // changed[..., 0] = True on a zero-width array raises IndexError.
        return Err(TimetableError::Shape(format!(
            "rle needs at least two columns, found {}",
            a.cols
        )));
    }
    let width = a.cols - 1;
    // overlap.py:51-55: element differs from the next one; the first and
    // last real columns always count as changed.
    let mut changed_rows = Vec::new();
    let mut changed_cols = Vec::new();
    for r in 0..a.rows {
        let row = a.row(r);
        for j in 0..width {
            let changed = j == 0 || j == width - 1 || row[j] != row[j + 1];
            if changed {
                // overlap.py:63 np.where(changed), row-major
                changed_rows.push(r as i64);
                changed_cols.push(j as i64);
            }
        }
    }
    if changed_rows.is_empty() {
        return Ok(Rle::default());
    }
    // overlap.py:67-68
    let row_id_all: Vec<i64> = changed_rows[1..].to_vec();
    let row_changed: Vec<i64> = changed_rows.windows(2).map(|w| w[1] - w[0]).collect();
    let run_length_all: Vec<i64> = changed_cols.windows(2).map(|w| w[1] - w[0]).collect();
    // overlap.py:74: np.cumsum(np.append(0, run_length))[:-1] + 1
    let mut start_pos_all = Vec::with_capacity(run_length_all.len());
    let mut acc = 0i64;
    for &l in &run_length_all {
        start_pos_all.push(acc + 1);
        acc += l;
    }
    // overlap.py:78-81: drop the negative run lengths where the row changes
    let mut out = Rle::default();
    for k in 0..row_id_all.len() {
        if row_changed[k] == 0 {
            out.row_id.push(row_id_all[k]);
            out.run_length.push(run_length_all[k]);
            out.start_pos.push(start_pos_all[k]);
        }
    }
    // overlap.py:84: run_val = a[(row_id, start_pos)]
    out.run_val = out
        .row_id
        .iter()
        .zip(&out.start_pos)
        .map(|(&r, &c)| a.get(r as usize, c as usize))
        .collect();
    Ok(out)
}

/// The longest run per row, as a pandas Series built by
/// `df.groupby("row_ids").run_length.max().reindex(range(n)).fillna(0)`
/// (`overlap.py:125-132`, `:238-245`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaxRun {
    /// One value per input row, 0 where the row had no run of 1s.
    pub values: Vec<i64>,
    /// True when some row had no run, so pandas' `reindex` produced NaN and
    /// the Series is float64; false when it stayed int64.
    pub float64: bool,
}

/// Longest run of value 1 in each of `n_rows` rows (`overlap.py:120-132`).
fn max_run_of_ones(runs: &Rle, n_rows: usize) -> MaxRun {
    let mut best: Vec<Option<i64>> = vec![None; n_rows];
    for k in 0..runs.row_id.len() {
        // overlap.py:121: target_rows = np.where(run_val == 1)
        if runs.run_val[k] != 1 {
            continue;
        }
        let r = runs.row_id[k] as usize;
        let l = runs.run_length[k];
        best[r] = Some(best[r].map_or(l, |b| b.max(l)));
    }
    MaxRun {
        float64: best.iter().any(Option::is_none),
        values: best.iter().map(|b| b.unwrap_or(0)).collect(),
    }
}

/// Max overlap of free time for each pair `(p1_ids[i], p2_ids[i])`
/// (`p2p_time_window_overlap`, `overlap.py:95-137`): the longest run of
/// periods, padding excluded, in which neither window is `I_MIDDLE`.
pub fn p2p_time_window_overlap(tt: &TimeTable, p1_ids: &[i64], p2_ids: &[i64]) -> Result<MaxRun> {
    // overlap.py:110
    same_len("second person ids", p1_ids.len(), p2_ids.len())?;
    // overlap.py:116
    let available = tt.pairwise_available(p1_ids, p2_ids)?;
    let runs = rle(&available)?;
    Ok(max_run_of_ones(&runs, p1_ids.len()))
}

/// The persons columns the overlap helpers read: the index, `household_id`,
/// and `adult`.
#[derive(Clone, Copy, Debug)]
pub struct Persons<'a> {
    pub person_id: &'a [i64],
    pub household_id: &'a [i64],
    pub adult: &'a [bool],
}

/// Household pair type by number of adults (`overlap.py:158-160`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum P2pType {
    /// Two adults.
    Aa,
    /// One adult and one child.
    Ac,
    /// Two children.
    Cc,
}

impl P2pType {
    /// The column label upstream uses.
    pub fn label(self) -> &'static str {
        match self {
            P2pType::Aa => "aa",
            P2pType::Ac => "ac",
            P2pType::Cc => "cc",
        }
    }

    /// `{0: "cc", 1: "ac", 2: "aa"}` by number of adults (`overlap.py:158-160`).
    pub fn from_adults(n: usize) -> P2pType {
        match n {
            0 => P2pType::Cc,
            1 => P2pType::Ac,
            _ => P2pType::Aa,
        }
    }
}

/// One pair of persons in the same household, `person1 < person2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersonPair {
    pub household_id: i64,
    pub person1: i64,
    pub person2: i64,
    pub p2p_type: P2pType,
}

/// Every pair of persons in the same household with `person1 < person2`
/// (`person_pairs`, `overlap.py:140-164`).
///
/// Upstream builds them with an outer self-merge on `household_id`, which
/// orders the keys ascending and, within a household, pairs each person
/// (in table order) with each person (in table order), then keeps
/// `person1 < person2`. The order matters only for intermediate rows: every
/// result built from the pairs is grouped by key.
pub fn person_pairs(persons: &Persons<'_>) -> Result<Vec<PersonPair>> {
    let n = persons.person_id.len();
    same_len("household ids", n, persons.household_id.len())?;
    same_len("adult flags", n, persons.adult.len())?;
    let mut by_household: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        by_household
            .entry(persons.household_id[i])
            .or_default()
            .push(i);
    }
    let mut out = Vec::new();
    for (&hh, members) in &by_household {
        for &x in members {
            for &y in members {
                let (p1, p2) = (persons.person_id[x], persons.person_id[y]);
                // overlap.py:153
                if p1 < p2 {
                    let adults = usize::from(persons.adult[x]) + usize::from(persons.adult[y]);
                    out.push(PersonPair {
                        household_id: hh,
                        person1: p1,
                        person2: p2,
                        p2p_type: P2pType::from_adults(adults),
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Max overlap by `(key, pair type)`, unstacked into one column per pair
/// type found, columns in sorted label order (`groupby(...).max().unstack()`).
fn unstack_max(
    entries: impl Iterator<Item = (i64, P2pType, i64)>,
) -> BTreeMap<P2pType, BTreeMap<i64, i64>> {
    let mut out: BTreeMap<P2pType, BTreeMap<i64, i64>> = BTreeMap::new();
    for (key, t, v) in entries {
        let slot = out.entry(t).or_default().entry(key).or_insert(v);
        *slot = (*slot).max(v);
    }
    out
}

/// Each household's largest free-time overlap between two adults (`aa`),
/// two children (`cc`), and an adult and a child (`ac`)
/// (`hh_time_window_overlap`, `overlap.py:167-186`).
///
/// Rows follow `households`. Columns are the pair types that occur in some
/// household, in label order (`unstack`, `:172-176`), as int8 after
/// `reindex(households).fillna(0).astype(int8)` (`:179`); a pair type that
/// occurs nowhere is then added as an int64 column of zeros, in the order
/// aa, cc, ac (`:182-184`).
pub fn hh_time_window_overlap(
    tt: &TimeTable,
    households: &[i64],
    persons: &Persons<'_>,
) -> Result<Table> {
    let pairs = person_pairs(persons)?;
    let p1: Vec<i64> = pairs.iter().map(|p| p.person1).collect();
    let p2: Vec<i64> = pairs.iter().map(|p| p.person2).collect();
    let max_overlap = p2p_time_window_overlap(tt, &p1, &p2)?;
    let grouped = unstack_max(
        pairs
            .iter()
            .zip(&max_overlap.values)
            .map(|(p, &v)| (p.household_id, p.p2p_type, v)),
    );
    let mut table = Table::new("hh_overlap", "household_id", households.to_vec());
    for (t, by_hh) in &grouped {
        // overlap.py:179: missing households are NaN, then 0, then int8
        let col: Vec<i8> = households
            .iter()
            .map(|hh| by_hh.get(hh).copied().unwrap_or(0) as i8)
            .collect();
        set(&mut table, t.label(), Column::I8(col))?;
    }
    // overlap.py:182-184
    for t in [P2pType::Aa, P2pType::Cc, P2pType::Ac] {
        if !grouped.contains_key(&t) {
            set(
                &mut table,
                t.label(),
                Column::I64(vec![0; households.len()]),
            )?;
        }
    }
    Ok(table)
}

/// Each person's largest free-time overlap with another household member,
/// by pair type (`person_time_window_overlap`, `overlap.py:189-220`).
///
/// Rows follow `persons`. Columns are the pair types found, in label order,
/// then any missing type in the order aa, cc, ac; unlike the household
/// version the missing columns are added before the int8 cast
/// (`:213-218`), so every column is int8.
pub fn person_time_window_overlap(tt: &TimeTable, persons: &Persons<'_>) -> Result<Table> {
    let pairs = person_pairs(persons)?;
    let p1: Vec<i64> = pairs.iter().map(|p| p.person1).collect();
    let p2: Vec<i64> = pairs.iter().map(|p| p.person2).collect();
    let max_overlap = p2p_time_window_overlap(tt, &p1, &p2)?;
    // overlap.py:195-206: person1 rows, then person2 rows, grouped by person
    let entries = pairs
        .iter()
        .zip(&max_overlap.values)
        .map(|(p, &v)| (p.person1, p.p2p_type, v))
        .chain(
            pairs
                .iter()
                .zip(&max_overlap.values)
                .map(|(p, &v)| (p.person2, p.p2p_type, v)),
        );
    let grouped = unstack_max(entries);
    let mut order: Vec<P2pType> = grouped.keys().copied().collect();
    // overlap.py:213-215
    for t in [P2pType::Aa, P2pType::Cc, P2pType::Ac] {
        if !grouped.contains_key(&t) {
            order.push(t);
        }
    }
    let mut table = Table::new("p_overlap", "person_id", persons.person_id.to_vec());
    for t in order {
        let by_person = grouped.get(&t);
        // overlap.py:218: reindex(persons.index).fillna(0).astype(np.int8)
        let col: Vec<i8> = persons
            .person_id
            .iter()
            .map(|p| by_person.and_then(|m| m.get(p)).copied().unwrap_or(0) as i8)
            .collect();
        set(&mut table, t.label(), Column::I8(col))?;
    }
    Ok(table)
}

/// Each person's longest run of free periods, padding excluded
/// (`person_max_window`, `overlap.py:223-250`).
pub fn person_max_window(tt: &TimeTable, person_ids: &[i64]) -> Result<MaxRun> {
    // overlap.py:228-229
    let available = tt.individually_available(person_ids)?;
    let runs = rle(&available)?;
    Ok(max_run_of_ones(&runs, person_ids.len()))
}

/// The longest run of 1s in each row (`calculate_consecutive`,
/// `overlap.py:253-274`). NumPy raises when no row has a 1 at all (the
/// maximum of an empty axis); so does this.
pub fn calculate_consecutive(array: &Grid<i64>) -> Result<Vec<i64>> {
    let mut out = vec![0i64; array.rows];
    let mut any_run = false;
    for r in 0..array.rows {
        let mut current = 0i64;
        for &v in array.row(r) {
            // overlap.py:259: (array_ext == 1)
            if v == 1 {
                current += 1;
                any_run = true;
                out[r] = out[r].max(current);
            } else {
                current = 0;
            }
        }
    }
    if !any_run && array.rows > 0 {
        return Err(TimetableError::Shape(
            "calculate_consecutive: no available period in any row (NumPy raises on c.max() of zero starts)".into(),
        ));
    }
    Ok(out)
}

/// Available periods per person, optionally limited to the bins
/// `start_bin..=end_bin` (0 is the first real period), counted in total or
/// as the longest continuous run (`person_available_periods`,
/// `overlap.py:277-345`). int64.
pub fn person_available_periods(
    tt: &TimeTable,
    person_ids: &[i64],
    start_bin: Option<i64>,
    end_bin: Option<i64>,
    continuous: bool,
) -> Result<Vec<i64>> {
    // overlap.py:322
    let available = tt.individually_available(person_ids)?;
    let n = available.cols;
    // overlap.py:325-333
    let mut mask = vec![true; n];
    if n > 0 {
        mask[0] = false;
        mask[n - 1] = false;
    }
    if let Some(s) = start_bin {
        // mask[: start_bin + 1] = False
        for m in mask.iter_mut().take(slice_end(s + 1, n)) {
            *m = false;
        }
    }
    if let Some(e) = end_bin {
        // mask[end_bin + 2 :] = False
        for m in mask.iter_mut().skip(slice_end(e + 2, n)) {
            *m = false;
        }
    }
    let kept: Vec<usize> = (0..n).filter(|&j| mask[j]).collect();
    let mut data = Vec::with_capacity(available.rows * kept.len());
    for r in 0..available.rows {
        let row = available.row(r);
        data.extend(kept.iter().map(|&j| row[j]));
    }
    let masked = Grid {
        rows: available.rows,
        cols: kept.len(),
        data,
    };
    if continuous {
        // overlap.py:341-342
        calculate_consecutive(&masked)
    } else {
        // overlap.py:339
        Ok((0..masked.rows)
            .map(|r| masked.row(r).iter().sum())
            .collect())
    }
}

/// A Python slice bound `x` on a sequence of length `n`, as a position.
fn slice_end(x: i64, n: usize) -> usize {
    let n = n as i64;
    let p = if x < 0 { (n + x).max(0) } else { x.min(n) };
    p as usize
}

fn set(table: &mut Table, name: &str, column: Column) -> Result<()> {
    table
        .set(name, column)
        .map_err(|e| TimetableError::Shape(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TddAlts, TimeTable, create_timetable_windows};

    #[test]
    fn rle_matches_upstream_comment() {
        // overlap.py:43-46 and the results printed at :86-90
        let a = Grid::new(
            4,
            10,
            vec![
                1, 1, 1, 1, 0, 1, 1, 1, 0, 1, //
                1, 1, 1, 0, 0, 1, 1, 0, 1, 1, //
                1, 0, 1, 0, 0, 1, 1, 0, 1, 1, //
                1, 1, 1, 1, 1, 1, 1, 0, 1, 1,
            ],
        )
        .unwrap();
        let r = rle(&a).unwrap();
        assert_eq!(
            r.row_id,
            [0, 0, 0, 0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 3, 3, 3]
        );
        assert_eq!(
            r.run_length,
            [3, 1, 3, 1, 2, 2, 2, 1, 1, 1, 1, 2, 2, 1, 1, 6, 1, 1]
        );
        assert_eq!(
            r.start_pos,
            [1, 4, 5, 8, 1, 3, 5, 7, 8, 1, 2, 3, 5, 7, 8, 1, 7, 8]
        );
        assert_eq!(
            r.run_val,
            [1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 1, 0, 1]
        );
    }

    /// prototype_mtc's alternatives: every start and end with
    /// 5 <= start <= end <= 23.
    fn mtc_alts() -> TddAlts {
        let mut s = Vec::new();
        let mut e = Vec::new();
        for start in 5..=23 {
            for end in start..=23 {
                s.push(start);
                e.push(end);
            }
        }
        TddAlts::new(&s, &e).unwrap()
    }

    /// Upstream's `abm/models/util/test/test_person_available_periods.py`.
    #[test]
    fn upstream_person_available_periods() {
        let alts = mtc_alts();
        let persons = [1, 2, 3, 4];
        let mut tt =
            TimeTable::new(create_timetable_windows(&persons, &alts), &alts, None).unwrap();
        let all = person_available_periods(&tt, &persons, None, None, false).unwrap();
        assert_eq!(all, [19, 19, 19, 19]);
        // tours by tour_num, one assign per tour number
        tt.assign(&[1, 2, 3, 4], &[1, 13, 98, 183]).unwrap();
        tt.assign(&[1, 2], &[89, 181]).unwrap();
        // (start_bin, end_bin, continuous, expected)
        type Case = (Option<i64>, Option<i64>, bool, [i64; 4]);
        let cases: [Case; 5] = [
            (None, None, false, [16, 7, 7, 17]),
            (None, None, true, [10, 6, 6, 16]),
            (Some(11), None, true, [8, 6, 1, 5]),
            (None, Some(11), false, [9, 1, 6, 12]),
            (Some(8), Some(15), true, [7, 3, 0, 8]),
        ];
        for (s, e, c, want) in cases {
            assert_eq!(
                person_available_periods(&tt, &persons, s, e, c).unwrap(),
                want,
                "start {s:?} end {e:?} continuous {c}"
            );
        }
        // person_max_window equals the continuous count over the whole day
        let mw = person_max_window(&tt, &persons).unwrap();
        assert_eq!(mw.values, [10, 6, 6, 16]);
        assert!(!mw.float64);
    }

    #[test]
    fn household_and_person_overlap() {
        let alts = mtc_alts();
        let ids = [10, 11, 12, 20];
        let mut tt = TimeTable::new(create_timetable_windows(&ids, &alts), &alts, None).unwrap();
        // person 10 busy 6..=10 (tdd 24 is start 6 end 10), person 11 busy all day
        let tdd = |s: i64, e: i64| -> i64 {
            (0..alts.len())
                .find(|&k| i64::from(alts.start[k]) == s && i64::from(alts.end[k]) == e)
                .unwrap() as i64
        };
        tt.assign(&[10, 11], &[tdd(6, 10), tdd(5, 23)]).unwrap();
        let persons = Persons {
            person_id: &ids,
            household_id: &[1, 1, 1, 2],
            adult: &[true, true, false, true],
        };
        // Expected values computed with upstream's overlap.py on the same
        // inputs (ActivitySim 1.6.0).
        let hh = hh_time_window_overlap(&tt, &[1, 2, 3], &persons).unwrap();
        // pairs: (10,11) aa, (10,12) ac, (11,12) ac; no cc pair anywhere
        assert_eq!(hh.column_names(), ["aa", "ac", "cc"]);
        // 11 is free only at 5 and 23 (its start and end), 10 is free at
        // 5, 6, and 10..=23, so they overlap one period at a time.
        assert_eq!(hh.column("aa").unwrap(), &Column::I8(vec![1, 0, 0]));
        // 10 with child 12: 10's longest free run is 10..=23 (14 periods)
        assert_eq!(hh.column("ac").unwrap(), &Column::I8(vec![14, 0, 0]));
        assert_eq!(hh.column("cc").unwrap(), &Column::I64(vec![0, 0, 0]));
        let p = person_time_window_overlap(&tt, &persons).unwrap();
        assert_eq!(p.column_names(), ["aa", "ac", "cc"]);
        assert_eq!(p.column("aa").unwrap(), &Column::I8(vec![1, 1, 0, 0]));
        assert_eq!(p.column("ac").unwrap(), &Column::I8(vec![14, 1, 14, 0]));
        assert_eq!(p.column("cc").unwrap(), &Column::I8(vec![0, 0, 0, 0]));
        let mw = person_max_window(&tt, &ids).unwrap();
        assert_eq!(mw.values, [14, 1, 19, 19]);
        assert!(!mw.float64);
    }

    #[test]
    fn slice_bounds() {
        assert_eq!(slice_end(3, 5), 3);
        assert_eq!(slice_end(9, 5), 5);
        assert_eq!(slice_end(-1, 5), 4);
        assert_eq!(slice_end(-9, 5), 0);
    }
}

//! `assign_cdap_rank` (`abm/models/util/cdap.py:55-177`): the order in
//! which CDAP considers household members.
//!
//! Up to two workers come first (full-time before part-time), then up to
//! three children (by person type), then members picked at random to fill
//! the household to five, then everyone else. Within those groups members
//! are ordered by age. Ranks start at 1; members ranked above
//! [`super::spec::MAX_HHSIZE`] get their pattern from fixed proportions.
//!
//! Every sort here is pandas' multi-column `sort_values`, which uses the
//! stable `np.lexsort` (`docs/dtype-census.md` section 7), so ties keep
//! the persons table's row order. Rust's `sort_by` is stable too.

use std::cmp::Ordering;

use super::spec::MAX_HHSIZE;

// cdap.py:101-104: transient categories before the final rank.
const RANK_WORKER: i64 = 1;
const RANK_CHILD: i64 = 2;
const RANK_BACKFILL: i64 = 3;
const RANK_UNASSIGNED: i64 = 9;

/// The persons CDAP ranks, in the persons table's row order.
pub struct RankInputs<'a> {
    pub household_id: &'a [i64],
    pub ptype: &'a [i64],
    pub age: &'a [i64],
    /// `PERSON_TYPE_MAP["WORKER"]`.
    pub worker_ptypes: &'a [i64],
    /// `PERSON_TYPE_MAP["CHILD"]`.
    pub child_ptypes: &'a [i64],
    /// One uniform per person from the persons channel
    /// (`random_for_df(persons)`, `cdap.py:145`).
    pub random_order: &'a [f64],
}

/// The rows of `sorted` (already sorted by household) that are among the
/// first `n` of their household: `groupby(household_id).head(n)`.
fn head_per_household(sorted: &[usize], household_id: &[i64], n: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut count = 0;
    let mut last: Option<i64> = None;
    for &i in sorted {
        if last != Some(household_id[i]) {
            last = Some(household_id[i]);
            count = 0;
        }
        if count < n {
            out.push(i);
        }
        count += 1;
    }
    out
}

/// `cdap_rank` for every person, in input order.
pub fn assign_cdap_rank(x: &RankInputs<'_>) -> Vec<i64> {
    let n = x.household_id.len();
    let hh = x.household_id;
    let mut rank = vec![RANK_UNASSIGNED; n];

    // cdap.py:107-117: up to 2 workers per household, sorted by
    // (household_id, ptype) ascending, so full-time (1) before part-time (2).
    let mut workers: Vec<usize> = (0..n)
        .filter(|&i| x.worker_ptypes.contains(&x.ptype[i]))
        .collect();
    workers.sort_by_key(|&i| (hh[i], x.ptype[i]));
    for i in head_per_household(&workers, hh, 2) {
        rank[i] = RANK_WORKER;
    }

    // cdap.py:120-130: up to 3 children per household, also sorted by
    // (household_id, ptype), not by age: driving-age children (6) come
    // before younger ones (7, 8).
    let mut children: Vec<usize> = (0..n)
        .filter(|&i| x.child_ptypes.contains(&x.ptype[i]))
        .collect();
    children.sort_by_key(|&i| (hh[i], x.ptype[i]));
    for i in head_per_household(&children, hh, 3) {
        rank[i] = RANK_CHILD;
    }

    // cdap.py:140-155: every person sorted by (household_id, random_order);
    // of the first MAX_HHSIZE in each household, those still unassigned are
    // backfilled.
    let mut others: Vec<usize> = (0..n).collect();
    others.sort_by(|&a, &b| {
        hh[a].cmp(&hh[b]).then_with(|| {
            x.random_order[a]
                .partial_cmp(&x.random_order[b])
                .unwrap_or(Ordering::Equal)
        })
    });
    for i in head_per_household(&others, hh, MAX_HHSIZE) {
        if rank[i] == RANK_UNASSIGNED {
            rank[i] = RANK_BACKFILL;
        }
    }

    // cdap.py:162-168: sort by (household_id, category, age) and number the
    // members of each household 1, 2, ... in that order.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (hh[i], rank[i], x.age[i]));
    let mut out = vec![0i64; n];
    let mut last: Option<i64> = None;
    let mut k = 0;
    for &i in &order {
        if last != Some(hh[i]) {
            last = Some(hh[i]);
            k = 0;
        }
        k += 1;
        out[i] = k;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workers_children_backfill_then_age() {
        // One household of seven: two full-time workers, a part-time
        // worker, three children (ptypes 8, 6, 7), and a retiree.
        let hh = [1; 7];
        let ptype = [2, 1, 1, 8, 6, 7, 5];
        let age = [30, 50, 40, 2, 17, 12, 80];
        // The retiree draws the smallest number, so it is backfilled.
        let random_order = [0.9, 0.8, 0.7, 0.6, 0.5, 0.4, 0.1];
        let rank = assign_cdap_rank(&RankInputs {
            household_id: &hh,
            ptype: &ptype,
            age: &age,
            worker_ptypes: &[1, 2],
            child_ptypes: &[6, 7, 8],
            random_order: &random_order,
        });
        // Workers (by age): 40 then 50. Children (by age): 2, 12, 17.
        // Backfill: the retiree. Unassigned: the part-time worker.
        assert_eq!(rank, vec![7, 2, 1, 3, 5, 4, 6]);
    }

    #[test]
    fn ties_keep_row_order() {
        let hh = [5, 5, 5];
        let ptype = [1, 1, 1];
        let age = [40, 40, 40];
        let rank = assign_cdap_rank(&RankInputs {
            household_id: &hh,
            ptype: &ptype,
            age: &age,
            worker_ptypes: &[1, 2],
            child_ptypes: &[6, 7, 8],
            random_order: &[0.1, 0.2, 0.3],
        });
        // The first two rows are the workers; the third is backfilled.
        assert_eq!(rank, vec![1, 2, 3]);
    }
}

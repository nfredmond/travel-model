//! Integer household counts from balanced float weights, without a linear
//! program.
//!
//! PopulationSim rounds each weight down and then solves a linear program
//! (OR-Tools or CVXPY) to choose which residuals round up, so that the
//! controls are met as closely as possible (`integerizing/single_integerizer.py`).
//! This app has no LP solver, so it uses a seeded, deterministic heuristic
//! that keeps PopulationSim's feasible set (every weight ends at its floor or
//! its ceiling) and its exact totals:
//!
//! 1. **Scale and floor.** Within each class of unit (households, group
//!    quarters), weights are scaled to sum to that class's exact total, then
//!    rounded down. `K` = total minus the sum of floors units must round up.
//! 2. **Systematic selection.** Units are taken in their incidence-signature
//!    order (similar units next to each other) and `K` are chosen by
//!    systematic sampling with probability equal to the residual, from one
//!    seeded random start. Each unit rounds up with probability equal to its
//!    residual, and the ordering spreads choices across categories, the
//!    survey technique of implicit stratification.
//! 3. **Swaps.** While some swap lowers the fit error, one unit that rounded
//!    up rounds down and another rounds up instead (same class, so totals
//!    stay exact). The error is `sum_c (x_c - t_c)^2 / max(t_c, 1)` over
//!    the zone's controls. Candidates are the 16 best single additions and
//!    16 best single removals; their 256 pairs are scored exactly.
//!
//! Ties break by larger residual, then by position, so the result depends
//! only on the inputs and the random start.

use serde::{Deserialize, Serialize};
use tm_core::rng::RandomState;

/// Candidates kept on each side of a swap search.
const SWAP_CANDIDATES: usize = 16;

/// An integerization problem for one zone.
pub struct IntProblem<'a> {
    /// Float weight of each unit (or group of identical units).
    pub weights: &'a [f64],
    /// Class of each unit (0 households, 1 group quarters); swaps stay
    /// within a class.
    pub class: &'a [u8],
    /// Exact total for each class.
    pub totals: &'a [u64],
    /// Each unit's incidence: `(control, value)`, sorted by control.
    pub rows: &'a [Vec<(u32, u16)>],
    /// Target for every control in `rows`.
    pub targets: &'a [f64],
}

/// Integer counts and how the search went.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Integerized {
    pub counts: Vec<u32>,
    /// Units that could not be placed in a class because it had no weight.
    pub shortfall: Vec<u64>,
    /// Fit error after systematic selection and after the swaps.
    pub error_selected: f64,
    pub error_final: f64,
    pub swaps: usize,
}

fn error(x: &[f64], t: &[f64]) -> f64 {
    let mut e = 0.0;
    for c in 0..t.len() {
        let d = x[c] - t[c];
        e += d * d / t[c].max(1.0);
    }
    e
}

/// Integerizes, drawing one uniform number per class from `rng`.
pub fn integerize(p: &IntProblem<'_>, rng: &mut RandomState) -> Integerized {
    let n = p.weights.len();
    let nk = p.totals.len();
    let nc = p.targets.len();
    let mut floor = vec![0u32; n];
    let mut resid = vec![0.0f64; n];
    let mut up = vec![false; n];
    let mut shortfall = vec![0u64; nk];
    for k in 0..nk {
        let members: Vec<usize> = (0..n).filter(|&i| p.class[i] as usize == k).collect();
        let total = p.totals[k];
        let w_sum: f64 = members.iter().map(|&i| p.weights[i].max(0.0)).sum();
        if total == 0 {
            continue;
        }
        if w_sum <= 0.0 {
            shortfall[k] = total;
            // Still draw, so later classes see the same stream either way.
            let _ = rng.random_sample();
            continue;
        }
        let scale = total as f64 / w_sum;
        let mut fsum: u64 = 0;
        for &i in &members {
            let w = p.weights[i].max(0.0) * scale;
            let f = w.floor();
            floor[i] = f as u32;
            resid[i] = w - f;
            fsum += f as u64;
        }
        let need = total.saturating_sub(fsum) as usize;
        // Systematic selection over residuals, in member order.
        let u = rng.random_sample();
        let mut chosen = 0usize;
        let mut cum = 0.0;
        let mut next = u;
        for &i in &members {
            if chosen >= need {
                break;
            }
            cum += resid[i];
            if next < cum && resid[i] > 0.0 {
                up[i] = true;
                chosen += 1;
                next += 1.0;
            }
        }
        // Rounding can leave the last point just past the end: fill with
        // the largest remaining residuals.
        if chosen < need {
            let mut rest: Vec<usize> = members.iter().copied().filter(|&i| !up[i]).collect();
            rest.sort_by(|&a, &b| resid[b].total_cmp(&resid[a]).then(a.cmp(&b)));
            for &i in rest.iter().take(need - chosen) {
                up[i] = true;
            }
        }
    }

    // Current control totals.
    let count = |i: usize, up: &[bool]| floor[i] as f64 + if up[i] { 1.0 } else { 0.0 };
    let mut x = vec![0.0; nc];
    for i in 0..n {
        let k = count(i, &up);
        if k > 0.0 {
            for &(c, a) in &p.rows[i] {
                x[c as usize] += k * a as f64;
            }
        }
    }
    let inv_s: Vec<f64> = p.targets.iter().map(|t| 1.0 / t.max(1.0)).collect();
    let error_selected = error(&x, p.targets);

    // Swap search.
    let k_total: usize = up.iter().filter(|&&u| u).count();
    let max_swaps = 2 * k_total + 50;
    let mut swaps = 0;
    let mut gain = vec![0.0f64; n];
    for _ in 0..max_swaps {
        let e: Vec<f64> = (0..nc).map(|c| x[c] - p.targets[c]).collect();
        for i in 0..n {
            let add = !up[i];
            if add && resid[i] <= 0.0 {
                continue;
            }
            let mut g = 0.0;
            for &(c, a) in &p.rows[i] {
                let a = a as f64;
                let c = c as usize;
                g += if add {
                    2.0 * e[c] * a + a * a
                } else {
                    -2.0 * e[c] * a + a * a
                } * inv_s[c];
            }
            gain[i] = g;
        }
        let mut best: Option<(f64, usize, usize)> = None;
        for k in 0..nk as u8 {
            let pick = |want_up: bool| -> Vec<usize> {
                let mut v: Vec<usize> = (0..n)
                    .filter(|&i| p.class[i] == k && up[i] == want_up && (want_up || resid[i] > 0.0))
                    .collect();
                v.sort_by(|&a, &b| {
                    gain[a]
                        .total_cmp(&gain[b])
                        .then(if want_up {
                            resid[a].total_cmp(&resid[b])
                        } else {
                            resid[b].total_cmp(&resid[a])
                        })
                        .then(a.cmp(&b))
                });
                v.truncate(SWAP_CANDIDATES);
                v
            };
            let adds = pick(false);
            let rems = pick(true);
            for &j in &adds {
                for &i in &rems {
                    // Shared controls: subtract the cross term.
                    let (ri, rj) = (&p.rows[i], &p.rows[j]);
                    let (mut a, mut b) = (0, 0);
                    let mut cross = 0.0;
                    while a < ri.len() && b < rj.len() {
                        match ri[a].0.cmp(&rj[b].0) {
                            std::cmp::Ordering::Less => a += 1,
                            std::cmp::Ordering::Greater => b += 1,
                            std::cmp::Ordering::Equal => {
                                cross += ri[a].1 as f64 * rj[b].1 as f64 * inv_s[ri[a].0 as usize];
                                a += 1;
                                b += 1;
                            }
                        }
                    }
                    let d = gain[j] + gain[i] - 2.0 * cross;
                    if best.is_none_or(|(bd, _, _)| d < bd) {
                        best = Some((d, j, i));
                    }
                }
            }
        }
        match best {
            Some((d, j, i)) if d < -1e-9 => {
                up[j] = true;
                up[i] = false;
                for &(c, a) in &p.rows[j] {
                    x[c as usize] += a as f64;
                }
                for &(c, a) in &p.rows[i] {
                    x[c as usize] -= a as f64;
                }
                swaps += 1;
            }
            _ => break,
        }
    }
    let counts: Vec<u32> = (0..n).map(|i| floor[i] + u32::from(up[i])).collect();
    let error_final = error(&x, p.targets);
    Integerized {
        counts,
        shortfall,
        error_selected,
        error_final,
        swaps,
    }
}

/// Splits `count` copies among units in proportion to `weights` (floor,
/// then systematic selection on the residuals from one seeded start).
pub fn apportion(count: u32, weights: &[f64], rng: &mut RandomState) -> Vec<u32> {
    let n = weights.len();
    let mut out = vec![0u32; n];
    if count == 0 || n == 0 {
        return out;
    }
    let total: f64 = weights.iter().map(|w| w.max(0.0)).sum();
    if total <= 0.0 {
        // No usable weights: spread evenly.
        for k in 0..count as usize {
            out[k % n] += 1;
        }
        return out;
    }
    let scale = count as f64 / total;
    let mut resid = vec![0.0; n];
    let mut fsum = 0u32;
    for i in 0..n {
        let w = weights[i].max(0.0) * scale;
        let f = w.floor();
        out[i] = f as u32;
        resid[i] = w - f;
        fsum += f as u32;
    }
    let need = count.saturating_sub(fsum) as usize;
    let u = rng.random_sample();
    let (mut cum, mut next, mut chosen) = (0.0, u, 0usize);
    let mut picked = vec![false; n];
    for i in 0..n {
        if chosen >= need {
            break;
        }
        cum += resid[i];
        if next < cum && resid[i] > 0.0 {
            picked[i] = true;
            chosen += 1;
            next += 1.0;
        }
    }
    if chosen < need {
        let mut rest: Vec<usize> = (0..n).filter(|&i| !picked[i]).collect();
        rest.sort_by(|&a, &b| resid[b].total_cmp(&resid[a]).then(a.cmp(&b)));
        for &i in rest.iter().take(need - chosen) {
            picked[i] = true;
        }
    }
    for i in 0..n {
        out[i] += u32::from(picked[i]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_single(n: usize, ctrl: impl Fn(usize) -> u32) -> Vec<Vec<(u32, u16)>> {
        (0..n).map(|i| vec![(0, 1), (ctrl(i), 1)]).collect()
    }

    #[test]
    fn totals_exact_and_counts_are_floor_or_ceiling() {
        let w = [0.4, 1.7, 2.2, 0.9, 0.3, 3.5];
        let class = [0u8; 6];
        let rows = rows_single(6, |i| 1 + (i % 2) as u32);
        // Weights sum to 9; totals of 9 and 18 (weights that missed their
        // total by half) both come out exact.
        for (seed, total) in (0..20).flat_map(|s| [(s, 9u64), (s, 18)]) {
            let p = IntProblem {
                weights: &w,
                class: &class,
                totals: &[total],
                rows: &rows,
                targets: &[
                    total as f64,
                    total as f64 * 4.0 / 9.0,
                    total as f64 * 5.0 / 9.0,
                ],
            };
            let r = integerize(&p, &mut RandomState::new(seed));
            assert_eq!(r.counts.iter().sum::<u32>() as u64, total, "seed {seed}");
            let scale = total as f64 / w.iter().sum::<f64>();
            for (c, wi) in r.counts.iter().zip(w) {
                let s = wi * scale;
                assert!(
                    *c as f64 >= s.floor() && *c as f64 <= s.ceil(),
                    "{c} vs {s}"
                );
            }
            assert!(r.error_final <= r.error_selected + 1e-12);
        }
    }

    #[test]
    fn swaps_repair_a_poor_selection() {
        // 20 units, 10 in category A (control 1) and 10 in B (control 2),
        // all weight 0.5: the total is 10 and the targets want 5 and 5.
        let n = 20;
        let w = vec![0.5; n];
        let class = vec![0u8; n];
        let rows = rows_single(n, |i| if i < 10 { 1 } else { 2 });
        let p = IntProblem {
            weights: &w,
            class: &class,
            totals: &[10],
            rows: &rows,
            targets: &[10.0, 7.0, 3.0],
        };
        let r = integerize(&p, &mut RandomState::new(1));
        let a: u32 = r.counts[..10].iter().sum();
        assert_eq!(a, 7, "{:?}", r.counts);
        assert_eq!(r.error_final, 0.0);
    }

    #[test]
    fn classes_keep_separate_totals_and_report_shortfall() {
        let w = [1.5, 0.5, 0.0];
        let class = [0u8, 0, 1];
        let rows = vec![vec![(0, 1)], vec![(0, 1)], vec![(1, 1)]];
        let p = IntProblem {
            weights: &w,
            class: &class,
            totals: &[3, 2],
            rows: &rows,
            targets: &[3.0, 2.0],
        };
        let r = integerize(&p, &mut RandomState::new(3));
        assert_eq!(r.counts[0] + r.counts[1], 3);
        assert_eq!(r.counts[2], 0);
        assert_eq!(r.shortfall, [0, 2]);
    }

    #[test]
    fn seeds_change_choices_but_not_totals() {
        let n = 200;
        let w: Vec<f64> = (0..n).map(|i| 0.1 + (i % 7) as f64 * 0.1).collect();
        let class = vec![0u8; n];
        let rows = rows_single(n, |i| 1 + (i % 3) as u32);
        let t = w.iter().sum::<f64>().round() as u64;
        let p = IntProblem {
            weights: &w,
            class: &class,
            totals: &[t],
            rows: &rows,
            targets: &[t as f64, t as f64 / 3.0, t as f64 / 3.0, t as f64 / 3.0],
        };
        let a = integerize(&p, &mut RandomState::new(7));
        let b = integerize(&p, &mut RandomState::new(7));
        let c = integerize(&p, &mut RandomState::new(8));
        assert_eq!(a, b);
        assert_ne!(a.counts, c.counts);
        assert_eq!(c.counts.iter().map(|&x| x as u64).sum::<u64>(), t);
    }

    #[test]
    fn apportion_follows_weights() {
        let mut rng = RandomState::new(5);
        let v = apportion(10, &[1.0, 1.0, 3.0, 0.0], &mut rng);
        assert_eq!(v.iter().sum::<u32>(), 10);
        assert_eq!(v[3], 0);
        assert!(v[2] >= 6 && v[2] <= 7, "{v:?}");
        assert_eq!(apportion(0, &[1.0], &mut rng), [0]);
        assert_eq!(apportion(3, &[0.0, 0.0], &mut rng), [2, 1]);
    }
}

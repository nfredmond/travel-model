//! List balancing with control relaxation: PopulationSim's single-geography
//! balancer, rewritten for a sparse incidence table.
//!
//! Method from PopulationSim 0.10.0 (`populationsim/balancing/balancers.py`,
//! `np_balancer_py`, lines 20-118, and `balancing/constants.py`;
//! ActivitySim/populationsim, BSD-3-Clause). Each pass visits the controls
//! in order, the total-households control last, and for control `c`
//! computes
//!
//! ```text
//! xx = sum_i w_i a_ic          yy = sum_i w_i a_ic^2
//! r  = max(target_c * relax_c, 0.1)
//! gamma_c = 1 - (xx - r) / (yy + r / importance_c)
//! w_i *= gamma_c ^ a_ic, then clipped to [lb_i, ub_i]
//! relax_c *= (1 / gamma_c) ^ (1 / importance_c), capped at 1e6
//! ```
//!
//! Every 100 passes the importance of every control except the total is
//! halved (not below 1). It stops when the mean absolute weight change is
//! below 1e-9 and every `|gamma - 1|` is below 1e-5, or when the mean
//! change falls below 1e-14 (no progress), or after the pass limit. Gamma
//! is kept at or above 1e-10, as PopulationSim's simultaneous balancer does
//! (`balancers.py:211`).
//!
//! Differences from the source, all for determinism or speed, none changing
//! the arithmetic: incidence is stored per control as a sparse list;
//! `gamma ^ a` for a whole-number `a` is repeated multiplication; `x ^ y`
//! for the relaxation update uses the software `pow` in `tm_core::math`;
//! sums run in a fixed order.

use serde::{Deserialize, Serialize};

const MAX_DELTA: f64 = 1.0e-9;
const MAX_GAMMA: f64 = 1.0e-5;
const MIN_GAMMA: f64 = 1.0e-10;
const IMPORTANCE_ADJUST: f64 = 2.0;
const IMPORTANCE_ADJUST_COUNT: usize = 100;
const MIN_IMPORTANCE: f64 = 1.0;
const MAX_RELAXATION_FACTOR: f64 = 1_000_000.0;
const MIN_CONTROL_VALUE: f64 = 0.1;
const ALT_MAX_DELTA: f64 = 1.0e-14;

/// PopulationSim's pass limit (`DEFAULT_MAX_ITERATIONS`).
pub const DEFAULT_MAX_ITERATIONS: usize = 10_000;

/// A balancing problem.
pub struct Problem<'a> {
    /// For each control, the units with a nonzero incidence and its value.
    pub incidence: &'a [Vec<(u32, u16)>],
    pub targets: &'a [f64],
    pub importance: &'a [f64],
    /// The total control, balanced last at full importance.
    pub master: Option<usize>,
    pub initial: &'a [f64],
    pub lower: &'a [f64],
    pub upper: &'a [f64],
    pub max_iterations: usize,
}

/// The balanced weights and how the run ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Balanced {
    pub weights: Vec<f64>,
    /// Final relaxation factor of each control (1 means met exactly).
    pub relaxation: Vec<f64>,
    pub converged: bool,
    pub iterations: usize,
    pub delta: f64,
    pub max_gamma_dif: f64,
}

/// `g ^ k` by repeated multiplication.
#[inline]
fn ipow(g: f64, k: u16) -> f64 {
    match k {
        0 => 1.0,
        1 => g,
        2 => g * g,
        _ => {
            let mut r = g;
            for _ in 1..k {
                r *= g;
            }
            r
        }
    }
}

/// Runs the balancer.
pub fn balance(p: &Problem<'_>) -> Balanced {
    let nc = p.incidence.len();
    let n = p.initial.len();
    assert_eq!(p.targets.len(), nc);
    assert_eq!(p.importance.len(), nc);
    assert_eq!(p.lower.len(), n);
    assert_eq!(p.upper.len(), n);
    let constraint: Vec<f64> = p
        .targets
        .iter()
        .map(|&t| t.max(MIN_CONTROL_VALUE))
        .collect();
    let importance: Vec<f64> = p
        .importance
        .iter()
        .map(|&i| i.max(MIN_IMPORTANCE))
        .collect();
    let mut order: Vec<usize> = (0..nc).collect();
    if let Some(m) = p.master {
        order.retain(|&c| c != m);
        order.push(m);
    }
    let mut relax = vec![1.0; nc];
    let mut adjust = 1.0;
    let mut w = p.initial.to_vec();
    let mut prev = w.clone();
    let mut gamma = vec![1.0; nc];
    let (mut delta, mut max_gamma_dif) = (0.0, 0.0);
    for iter in 0..p.max_iterations {
        prev.copy_from_slice(&w);
        gamma.iter_mut().for_each(|g| *g = 1.0);
        if iter > 0 && iter % IMPORTANCE_ADJUST_COUNT == 0 {
            adjust /= IMPORTANCE_ADJUST;
        }
        for &c in &order {
            let col = &p.incidence[c];
            let (mut xx, mut yy) = (0.0, 0.0);
            for &(i, a) in col {
                let wa = w[i as usize] * a as f64;
                xx += wa;
                yy += wa * a as f64;
            }
            let imp = if Some(c) == p.master {
                importance[c]
            } else {
                (importance[c] * adjust).max(MIN_IMPORTANCE)
            };
            if xx > 0.0 {
                let r = (constraint[c] * relax[c]).max(MIN_CONTROL_VALUE);
                gamma[c] = (1.0 - (xx - r) / (yy + r / imp)).max(MIN_GAMMA);
            }
            let g = gamma[c];
            if g != 1.0 {
                for &(i, a) in col {
                    let i = i as usize;
                    w[i] = (w[i] * ipow(g, a)).clamp(p.lower[i], p.upper[i]);
                }
            }
            relax[c] *= tm_core::math::pow(1.0 / g, 1.0 / imp);
            if relax[c] > MAX_RELAXATION_FACTOR {
                relax[c] = MAX_RELAXATION_FACTOR;
            }
        }
        max_gamma_dif = gamma.iter().map(|g| (g - 1.0).abs()).fold(0.0, f64::max);
        let mut s = 0.0;
        for i in 0..n {
            s += (w[i] - prev[i]).abs();
        }
        delta = if n > 0 { s / n as f64 } else { 0.0 };
        let converged = delta < MAX_DELTA && max_gamma_dif < MAX_GAMMA;
        let no_progress = delta < ALT_MAX_DELTA;
        if converged || no_progress {
            return Balanced {
                weights: w,
                relaxation: relax,
                converged: true,
                iterations: iter + 1,
                delta,
                max_gamma_dif,
            };
        }
    }
    Balanced {
        weights: w,
        relaxation: relax,
        converged: false,
        iterations: p.max_iterations,
        delta,
        max_gamma_dif,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        incidence: &[Vec<(u32, u16)>],
        targets: &[f64],
        importance: &[f64],
        initial: &[f64],
    ) -> Balanced {
        let n = initial.len();
        balance(&Problem {
            incidence,
            targets,
            importance,
            master: Some(0),
            initial,
            lower: &vec![0.0; n],
            upper: &vec![1e9; n],
            max_iterations: DEFAULT_MAX_ITERATIONS,
        })
    }

    fn totals(inc: &[Vec<(u32, u16)>], w: &[f64]) -> Vec<f64> {
        inc.iter()
            .map(|col| col.iter().map(|&(i, a)| w[i as usize] * a as f64).sum())
            .collect()
    }

    #[test]
    fn meets_consistent_controls() {
        // Four households: sizes 1, 2, 2, 3; persons aged 0-17 counts 0, 1, 0, 2.
        let inc = vec![
            vec![(0, 1), (1, 1), (2, 1), (3, 1)], // households
            vec![(0, 1)],                         // size 1
            vec![(1, 1), (2, 1)],                 // size 2
            vec![(3, 1)],                         // size 3
            vec![(1, 1), (3, 2)],                 // children
        ];
        // Targets consistent with weights 10, 20, 30, 40.
        let targets = [100.0, 10.0, 50.0, 40.0, 100.0];
        let imp = [1e7, 1e5, 1e5, 1e5, 1e5];
        let b = run(&inc, &targets, &imp, &[25.0, 25.0, 25.0, 25.0]);
        assert!(b.converged, "{b:?}");
        let t = totals(&inc, &b.weights);
        for (got, want) in t.iter().zip(targets) {
            assert!((got - want).abs() < 1e-3 * want, "{t:?}");
        }
        assert!(
            b.relaxation.iter().all(|r| (r - 1.0).abs() < 1e-3),
            "{:?}",
            b.relaxation
        );
    }

    #[test]
    fn relaxes_inconsistent_controls_by_importance() {
        // Size controls add to 120 against a total of 100: the important
        // total wins and the size controls relax.
        let inc = vec![vec![(0, 1), (1, 1)], vec![(0, 1)], vec![(1, 1)]];
        let b = run(&inc, &[100.0, 60.0, 60.0], &[1e7, 1e3, 1e3], &[50.0, 50.0]);
        let t = totals(&inc, &b.weights);
        assert!((t[0] - 100.0).abs() < 0.01, "{t:?}");
        assert!(
            (t[1] - 50.0).abs() < 0.5 && (t[2] - 50.0).abs() < 0.5,
            "{t:?}"
        );
        assert!(b.relaxation[1] < 1.0 && b.relaxation[2] < 1.0);
        // A control no unit can contribute to leaves weights alone.
        let inc = vec![vec![(0, 1), (1, 1)], vec![]];
        let b = run(&inc, &[10.0, 5.0], &[1e7, 1e5], &[5.0, 5.0]);
        assert!((b.weights[0] - 5.0).abs() < 1e-9 && b.converged);
    }

    #[test]
    fn respects_bounds_and_is_repeatable() {
        let inc = vec![vec![(0, 1), (1, 1)], vec![(0, 1)]];
        let p = Problem {
            incidence: &inc,
            targets: &[100.0, 90.0],
            importance: &[1e7, 1e5],
            master: Some(0),
            initial: &[50.0, 50.0],
            lower: &[0.0, 30.0],
            upper: &[60.0, 1e9],
            max_iterations: 500,
        };
        let a = balance(&p);
        assert!(a.weights[0] <= 60.0 && a.weights[1] >= 30.0, "{a:?}");
        let b = balance(&p);
        assert_eq!(a, b);
        assert_eq!(ipow(1.5, 3), 1.5 * 1.5 * 1.5);
        assert_eq!(ipow(0.5, 0), 1.0);
    }
}

//! Synthetic gravity application and calibration. See gravity_application.py
//! lines 134-188 and 217-297, gravity_calibration.py lines 114-267, and
//! matrix/aequilibrae_matrix.py lines 992-1052 in AequilibraE 1.7.2.

use super::{
    DistributionError as Error, IpfOptions, IpfResult, check_shape, fit_ipf, ipf::targets,
};
use crate::numsum::np_sum;
use tm_core::math::{exp, pow};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Deterrence {
    Exponential { beta: f64 },
    Power { alpha: f64 },
    Gamma { alpha: f64, beta: f64 },
}

impl Deterrence {
    fn valid(self) -> bool {
        match self {
            Self::Exponential { beta } => beta.is_finite(),
            Self::Power { alpha } => alpha.is_finite(),
            Self::Gamma { alpha, beta } => alpha.is_finite() && beta.is_finite(),
        }
    }

    fn weight(self, cost: f64) -> f64 {
        match self {
            Self::Exponential { beta } => exp(-beta * cost),
            Self::Power { alpha } => pow(cost, -alpha),
            Self::Gamma { alpha, beta } => pow(cost, alpha) * exp(-beta * cost),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GravityOptions {
    /// Both calibration and its internal IPF use this iteration limit.
    pub ipf: IpfOptions,
    /// In 1.7.2 this tests seed flows during application. During calibration
    /// the same setting also limits the cost used for the observed mean.
    pub max_trip_length: Option<f64>,
    pub max_error: f64,
}

impl Default for GravityOptions {
    fn default() -> Self {
        Self {
            ipf: IpfOptions {
                max_iterations: 100,
                ..IpfOptions::default()
            },
            max_trip_length: None,
            max_error: 0.0001,
        }
    }
}

impl GravityOptions {
    fn validate(self) -> Result<(), Error> {
        self.ipf.check()?;
        if self
            .max_trip_length
            .is_some_and(|x| !x.is_finite() || x <= 0.)
            || !self.max_error.is_finite()
            || self.max_error < 0.
        {
            return Err(Error::InvalidSettings);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct GravityResult {
    /// The normalized seed actually passed to IPF.
    pub scaled_seed: Vec<f64>,
    pub fit: IpfResult<f64>,
    pub total_flow: f64,
    pub intrazonal_flow: f64,
}

/// Apply one deterrence function to a square cost matrix. Vector and
/// matrix positions must identify the same zones. The caller's data are
/// never modified. A missing or infinite weight contributes zero.
pub fn apply_gravity(
    costs: &[f64],
    productions: &[f64],
    attractions: &[f64],
    model: Deterrence,
    opts: GravityOptions,
) -> Result<GravityResult, Error> {
    run(costs, productions, &mut attractions.to_vec(), model, opts)
}

fn run(
    costs: &[f64],
    rows: &[f64],
    cols: &mut [f64],
    model: Deterrence,
    opts: GravityOptions,
) -> Result<GravityResult, Error> {
    opts.validate()?;
    if !model.valid() {
        return Err(Error::InvalidSettings);
    }
    let n = rows.len();
    check_shape(costs.len(), n, n)?;
    if cols.len() != n {
        return Err(Error::Shape);
    }
    if costs.iter().any(|&x| x < 0.) {
        return Err(Error::InvalidCost);
    }
    let (produced, attracted, balanced) = targets(rows, cols, opts.ipf)?;
    if !balanced {
        return Err(Error::UnequalTotals);
    }
    if produced == 0. || attracted == 0. {
        return Err(Error::EmptySupport);
    }
    // The application rescales its vector before computing the seed, then
    // the public IPF wrapper independently checks and rescales it again.
    let ratio = produced / attracted;
    for value in cols.iter_mut() {
        *value *= ratio;
    }

    let mut seed = Vec::with_capacity(costs.len());
    for (&p, row) in rows.iter().zip(costs.chunks_exact(n)) {
        for (&a, &cost) in cols.iter().zip(row) {
            let flow = model.weight(cost) * p * a;
            let keep = flow.is_finite() && opts.max_trip_length.is_none_or(|limit| flow < limit);
            seed.push(if keep { flow } else { 0. });
        }
    }
    let total = np_sum(&seed);
    if total == 0. {
        return Err(Error::EmptySupport);
    }
    if !total.is_finite() {
        return Err(Error::NonFiniteResult);
    }
    let scale = produced / total;
    for x in &mut seed {
        *x *= scale;
    }
    let fit = fit_ipf(&seed, rows, cols, opts.ipf)?;
    let total_flow = np_sum(&fit.matrix);
    let diagonal = fit
        .matrix
        .iter()
        .step_by(n + 1)
        .copied()
        .collect::<Vec<_>>();
    let intrazonal_flow = np_sum(&diagonal);
    Ok(GravityResult {
        scaled_seed: seed,
        fit,
        total_flow,
        intrazonal_flow,
    })
}

/// Only these two forms have a calibration equation in the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Exponential,
    Power,
}

impl Family {
    fn model(self, coefficient: f64) -> Deterrence {
        match self {
            Self::Exponential => Deterrence::Exponential { beta: coefficient },
            Self::Power => Deterrence::Power { alpha: coefficient },
        }
    }
}

#[derive(Clone, Debug)]
pub struct CalibrationTrial {
    pub coefficient: f64,
    pub mean_cost: f64,
    pub ipf_last_iteration: usize,
    pub ipf_gap: f64,
}

#[derive(Clone, Debug)]
pub struct Calibration {
    pub model: Deterrence,
    pub trials: Vec<CalibrationTrial>,
    pub result: GravityResult,
    pub target_mean_cost: f64,
    /// Signed difference in cost units, modeled minus observed.
    pub mean_cost_residual: f64,
    /// The upstream coefficient gap. Infinite until trial three, NaN when
    /// two identical mean costs leave the update undefined.
    pub gap: f64,
    /// This reproduces the reference report. It is not a test of fit.
    pub reported_converged: bool,
}

fn mean_cost(costs: &[f64], trips: &[f64], cutoff: Option<f64>) -> Result<f64, Error> {
    let mut terms = Vec::with_capacity(trips.len());
    for (&cost, &flow) in costs.iter().zip(trips) {
        terms.push(if cutoff.is_none_or(|x| cost < x) {
            flow
        } else {
            0.
        });
    }
    let count = np_sum(&terms);
    if count == 0. {
        return Err(Error::EmptySupport);
    }
    for (v, &cost) in terms.iter_mut().zip(costs) {
        *v *= cost;
    }
    let mean = np_sum(&terms) / count;
    if !mean.is_finite() {
        return Err(Error::NonFiniteResult);
    }
    Ok(mean)
}

/// Reproduce the 1.7.2 calibration sequence on square finite matrices.
/// The source can declare convergence with a material mean cost residual.
/// Review the residual and fitted margins independently before using a model.
pub fn calibrate_gravity(
    costs: &[f64],
    observed: &[f64],
    zones: usize,
    family: Family,
    opts: GravityOptions,
) -> Result<Calibration, Error> {
    opts.validate()?;
    if opts.ipf.max_iterations < 2 {
        return Err(Error::InvalidSettings);
    }
    check_shape(costs.len(), zones, zones)?;
    check_shape(observed.len(), zones, zones)?;
    if costs.iter().any(|x| !x.is_finite() || *x < 0.) || np_sum(costs) == 0. {
        return Err(Error::InvalidCost);
    }
    if observed.iter().any(|x| !x.is_finite() || *x < 0.) || np_sum(observed) == 0. {
        return Err(Error::InvalidObservation);
    }
    let target = mean_cost(costs, observed, opts.max_trip_length)?;
    if target <= 0. {
        return Err(Error::InvalidCost);
    }

    // AequilibraeMatrix.rows() sums axis 0, columns() sums axis 1.
    // An asymmetric trip table distinguishes these from the reverse order.
    let mut rows = vec![0.; zones];
    let mut cols = Vec::with_capacity(zones);
    for row in observed.chunks_exact(zones) {
        for (sum, x) in rows.iter_mut().zip(row) {
            *sum += x;
        }
        cols.push(np_sum(row));
    }
    let mut trials = Vec::new();
    let mut evaluate = |coefficient: f64| -> Result<(f64, GravityResult), Error> {
        let result = run(costs, &rows, &mut cols, family.model(coefficient), opts)?;
        let mean_cost = mean_cost(costs, &result.fit.matrix, None)?;
        trials.push(CalibrationTrial {
            coefficient,
            mean_cost,
            ipf_last_iteration: result.fit.last_iteration,
            ipf_gap: result.fit.gap,
        });
        Ok((mean_cost, result))
    };

    let initial = 1. / target;
    let (mut prior_mean, _) = evaluate(initial)?;
    let mut applied = initial * prior_mean / target;
    let (mut current_mean, mut result) = evaluate(applied)?;
    let mut candidate = applied;
    let mut gap = f64::INFINITY;
    let mut count = 2;
    while count < opts.ipf.max_iterations && gap > opts.max_error {
        // gravity_calibration.py:174 uses bm in both terms. Line 178
        // evaluates the PREVIOUS coefficient, including on the third pass.
        applied = candidate;
        candidate = ((target - prior_mean) * applied - (target - current_mean) * applied)
            / (current_mean - prior_mean);
        prior_mean = current_mean;
        (current_mean, result) = evaluate(applied)?;
        gap = (candidate / applied - 1.).abs();
        count += 1;
    }
    Ok(Calibration {
        model: family.model(applied),
        trials,
        result,
        target_mean_cost: target,
        mean_cost_residual: current_mean - target,
        gap,
        reported_converged: count != opts.ipf.max_iterations,
    })
}

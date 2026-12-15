//! One-thread IPF. See distribution/cython/ipf_core.pyx:81-235 and
//! distribution/ipf.py:101-204 in the pinned AequilibraE source.

use super::{DistributionError as Error, check_shape};
use crate::numsum::np_sum;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IpfOptions {
    pub max_iterations: usize,
    pub convergence: f64,
    pub balancing_tolerance: f64,
}

impl Default for IpfOptions {
    /// Defaults of the public Ipf class in parameters.yml.
    fn default() -> Self {
        Self {
            max_iterations: 5000,
            convergence: 0.0001,
            balancing_tolerance: 0.001,
        }
    }
}

impl IpfOptions {
    pub(super) fn check(self) -> Result<(), Error> {
        if self.max_iterations == 0
            || self.max_iterations > i32::MAX as usize
            || !self.convergence.is_finite()
            || self.convergence < 0.
            || !self.balancing_tolerance.is_finite()
            || self.balancing_tolerance < 0.
        {
            return Err(Error::InvalidSettings);
        }
        Ok(())
    }
}

mod sealed {
    pub trait Precision {}
    impl Precision for f32 {}
    impl Precision for f64 {}
}

/// AequilibraE stores each scaled cell at the precision of its input seed.
/// Factors and totals use double precision for both kinds of input.
pub trait IpfCell: Copy + Into<f64> + sealed::Precision {
    fn store(value: f64) -> Self;
}

impl IpfCell for f32 {
    fn store(value: f64) -> Self {
        value as f32
    }
}
impl IpfCell for f64 {
    fn store(value: f64) -> Self {
        value
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MarginCheck {
    /// The signed difference, fitted minus requested, in trips.
    pub residuals: Vec<f64>,
    /// Zero-based positions with a positive target and no fitted trips.
    pub unserved: Vec<usize>,
}

impl MarginCheck {
    fn new(totals: &[f64], targets: &[f64]) -> Self {
        Self {
            residuals: totals.iter().zip(targets).map(|(x, t)| x - t).collect(),
            unserved: totals
                .iter()
                .zip(targets)
                .enumerate()
                .filter_map(|(i, (&x, &t))| (x == 0. && t > 0.).then_some(i))
                .collect(),
        }
    }

    pub fn max_abs_residual(&self) -> f64 {
        self.residuals.iter().fold(0_f64, |a, x| a.max(x.abs()))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IpfResult<T> {
    pub matrix: Vec<T>,
    /// Zero-based index returned by ipf_core. The pass count is this plus one.
    pub last_iteration: usize,
    pub gap: f64,
    /// The reference stopping test, which ignores zero scaling factors.
    pub stopped_on_gap: bool,
    /// False corresponds to the wrapper's "Vectors are not balanced" error.
    /// The reference still fits the unscaled vectors in this case.
    pub balanced_targets: bool,
    pub productions: MarginCheck,
    pub attractions: MarginCheck,
}

pub(super) fn targets(
    rows: &[f64],
    cols: &[f64],
    opts: IpfOptions,
) -> Result<(f64, f64, bool), Error> {
    opts.check()?;
    if rows.iter().chain(cols).any(|x| !x.is_finite() || *x < 0.) {
        return Err(Error::InvalidTargets);
    }
    let sr = np_sum(rows);
    let sc = np_sum(cols);
    if !sr.is_finite() || !sc.is_finite() {
        return Err(Error::InvalidTargets);
    }
    Ok((sr, sc, (sr - sc).abs() <= opts.balancing_tolerance))
}

/// Fit a square matrix like Ipf.fit with nan_as_zero enabled. The caller
/// supplies zone-aligned, double-precision vectors. The input stays unchanged.
/// Marginal differences refer to the original totals before balancing.
/// AequilibraeMatrix.copy creates a new float64 matrix even for a float32
/// input. Only ipf_core called directly preserves a float32 seed.
pub fn fit_ipf<T: IpfCell>(
    seed: &[T],
    productions: &[f64],
    attractions: &[f64],
    opts: IpfOptions,
) -> Result<IpfResult<f64>, Error> {
    check_shape(seed.len(), productions.len(), attractions.len())?;
    if productions.len() != attractions.len() {
        return Err(Error::Shape);
    }
    let (rows, cols, balanced) = targets(productions, attractions, opts)?;
    let scaled;
    let effective = if balanced {
        if cols == 0. {
            return Err(Error::EmptySupport);
        }
        let factor = rows / cols;
        scaled = attractions.iter().map(|&x| x * factor).collect::<Vec<_>>();
        &scaled[..]
    } else {
        attractions
    };
    let flows = seed
        .iter()
        .map(|&x| {
            let x = x.into();
            if x.is_nan() { 0. } else { x }
        })
        .collect();
    fit(flows, productions, effective, attractions, opts, balanced)
}

/// Apply ipf_core directly to a rectangular seed. No vector rescaling or
/// missing-value substitution is performed. Like the source, a zero production
/// excludes that row from scaling, but leaves its cells with positive target
/// columns intact. Inspect the residuals before using the result.
pub fn ipf_core<T: IpfCell>(
    seed: &[T],
    productions: &[f64],
    attractions: &[f64],
    opts: IpfOptions,
) -> Result<IpfResult<T>, Error> {
    check_shape(seed.len(), productions.len(), attractions.len())?;
    let (_, _, balanced) = targets(productions, attractions, opts)?;
    fit(
        seed.to_vec(),
        productions,
        attractions,
        attractions,
        opts,
        balanced,
    )
}

fn factor(target: f64, total: f64) -> Result<f64, Error> {
    if !total.is_finite() {
        return Err(Error::NonFiniteResult);
    }
    if target == 0. || total == 0. {
        return Ok(0.);
    }
    let value = target / total;
    if !value.is_finite() {
        return Err(Error::NonFiniteResult);
    }
    Ok(value)
}

fn fit<T: IpfCell>(
    mut flows: Vec<T>,
    rows: &[f64],
    cols: &[f64],
    original_cols: &[f64],
    opts: IpfOptions,
    balanced: bool,
) -> Result<IpfResult<T>, Error> {
    let width = cols.len();
    for (&target, row) in rows.iter().zip(flows.chunks_exact_mut(width)) {
        for (&col, x) in cols.iter().zip(row) {
            let v = (*x).into();
            if !v.is_finite() || v < 0. {
                return Err(Error::InvalidSeed);
            }
            if target + col == 0. {
                *x = T::store(0.);
            }
        }
    }
    let mut row_factors = vec![0.; rows.len()];
    let mut col_factors = vec![0.; width];
    let mut totals = vec![0.; width];
    let mut gap = f64::INFINITY;
    let mut last_iteration = 0;
    for pass in 0..opts.max_iterations {
        last_iteration = pass;
        totals.fill(0.);
        // Summations in the Cython kernel are sequential with one core.
        // Round a cell to its stored precision before adding to its column.
        for (i, row) in flows.chunks_exact_mut(width).enumerate() {
            if rows[i] == 0. {
                continue;
            }
            let total = row.iter().fold(0., |s, &v| s + v.into());
            let f = factor(rows[i], total)?;
            row_factors[i] = f;
            for (x, sum) in row.iter_mut().zip(&mut totals) {
                *x = T::store((*x).into() * f);
                *sum += (*x).into();
            }
        }
        for j in 0..width {
            col_factors[j] = factor(cols[j], totals[j])?;
        }
        for (&target, row) in rows.iter().zip(flows.chunks_exact_mut(width)) {
            if target > 0. {
                for (x, &f) in row.iter_mut().zip(&col_factors) {
                    *x = T::store((*x).into() * f);
                }
            }
        }
        let mut worst = 1_f64;
        for &scale in row_factors.iter().chain(&col_factors) {
            if scale > 0. {
                worst = worst.max(1. / scale).max(scale);
            }
        }
        gap = worst - 1.;
        if gap < opts.convergence {
            break;
        }
    }

    // Recompute actual margins, including any rows skipped by the source.
    totals.fill(0.);
    let mut row_totals = vec![0.; rows.len()];
    for (i, row) in flows.chunks_exact(width).enumerate() {
        for (&x, sum) in row.iter().zip(&mut totals) {
            *sum += x.into();
            row_totals[i] += x.into();
        }
    }
    if !gap.is_finite()
        || row_totals
            .iter()
            .chain(&totals)
            .any(|v| !f64::is_finite(*v))
    {
        return Err(Error::NonFiniteResult);
    }
    Ok(IpfResult {
        matrix: flows,
        last_iteration,
        gap,
        stopped_on_gap: gap < opts.convergence,
        balanced_targets: balanced,
        productions: MarginCheck::new(&row_totals, rows),
        attractions: MarginCheck::new(&totals, original_cols),
    })
}

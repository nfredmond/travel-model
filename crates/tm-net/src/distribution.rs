//! Matrix methods from AequilibraE 1.7.2, separate from activity-based
//! destination choice. All inputs are in a common zone order, row major.
//! A production is a row target and an attraction is a column target.
//!
//! Compare the returned margins with the requested targets. The stopping
//! rule in the reference program measures changes in scaling factors. It
//! can report a zero gap when a positive target has no supporting cells.
//!
//! Source: aequilibrae/distribution at 2fe3537715f9e5ae191112a98915cec620c707a5.
//! See THIRD-PARTY-NOTICES.md for the AequilibraE license.

mod gravity;
mod ipf;
#[cfg(test)]
mod tests;

pub use gravity::{
    Calibration, CalibrationTrial, Deterrence, Family, GravityOptions, GravityResult,
    apply_gravity, calibrate_gravity,
};
pub use ipf::{IpfCell, IpfOptions, IpfResult, MarginCheck, fit_ipf, ipf_core};

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DistributionError {
    Shape,
    InvalidSettings,
    InvalidTargets,
    InvalidSeed,
    UnequalTotals,
    EmptySupport,
    InvalidCost,
    InvalidObservation,
    NonFiniteResult,
}

impl fmt::Display for DistributionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Shape => "matrix dimensions do not match the requested margins",
            Self::InvalidSettings => "invalid distribution settings or coefficient",
            Self::InvalidTargets => "trip targets must be finite and nonnegative",
            Self::InvalidSeed => "seed trips must be finite and nonnegative",
            Self::UnequalTotals => "trip production and attraction totals differ beyond tolerance",
            Self::EmptySupport => "no trips can be distributed on the supplied support",
            Self::InvalidCost => {
                "travel costs must be nonnegative with positive observed mean cost for calibration"
            }
            Self::InvalidObservation => {
                "calibration needs finite nonnegative trips with a positive total"
            }
            Self::NonFiniteResult => "distribution produced a nonfinite value",
        })
    }
}

impl std::error::Error for DistributionError {}

fn check_shape(cells: usize, rows: usize, cols: usize) -> Result<(), DistributionError> {
    if rows == 0 || cols == 0 || rows.checked_mul(cols) != Some(cells) {
        return Err(DistributionError::Shape);
    }
    Ok(())
}

//! How well the synthetic population matches each control.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// Fit to one control, over the zones (or tracts) it is stated for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlFit {
    pub name: String,
    pub label: String,
    /// "block group" or "tract".
    pub level: String,
    pub source: String,
    /// Zones (or tracts) compared.
    pub areas: usize,
    /// Sum of the targets over the region.
    pub region_target: f64,
    /// Sum of the synthetic population over the region.
    pub region_result: f64,
    /// `region_result - region_target`.
    pub region_difference: f64,
    /// Difference as a percent of the target (0 when the target is 0).
    pub region_percent: f64,
    /// Mean absolute difference per area.
    pub mean_absolute_error: f64,
    /// Root mean square difference per area.
    pub rmse: f64,
    /// RMSE as a percent of the mean target per area.
    pub percent_rmse: f64,
    /// Largest absolute difference in one area, and that area's GEOID.
    pub max_absolute_error: f64,
    pub max_error_area: String,
    /// Areas where the result equals the target rounded to a whole number.
    pub areas_exact: usize,
}

impl ControlFit {
    /// Compares results with targets area by area (same order).
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        name: &str,
        label: &str,
        level: &str,
        source: &str,
        areas: &[&str],
        targets: &[f64],
        results: &[f64],
    ) -> Self {
        let n = targets.len();
        let (mut t_sum, mut r_sum, mut abs_sum, mut sq_sum) = (0.0, 0.0, 0.0, 0.0);
        let (mut max_e, mut max_area, mut exact) = (0.0, String::new(), 0usize);
        for i in 0..n {
            let d = results[i] - targets[i];
            t_sum += targets[i];
            r_sum += results[i];
            abs_sum += d.abs();
            sq_sum += d * d;
            if d.abs() > max_e {
                max_e = d.abs();
                max_area = areas[i].to_string();
            }
            if (results[i] - targets[i].round()).abs() < 1e-9 {
                exact += 1;
            }
        }
        let nf = n.max(1) as f64;
        let rmse = (sq_sum / nf).sqrt();
        let mean_t = t_sum / nf;
        ControlFit {
            name: name.into(),
            label: label.into(),
            level: level.into(),
            source: source.into(),
            areas: n,
            region_target: t_sum,
            region_result: r_sum,
            region_difference: r_sum - t_sum,
            region_percent: if t_sum != 0.0 {
                (r_sum - t_sum) / t_sum * 100.0
            } else {
                0.0
            },
            mean_absolute_error: abs_sum / nf,
            rmse,
            percent_rmse: if mean_t > 0.0 {
                rmse / mean_t * 100.0
            } else {
                0.0
            },
            max_absolute_error: max_e,
            max_error_area: max_area,
            areas_exact: exact,
        }
    }
}

/// Convergence of the balancing runs at one level.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BalanceSummary {
    /// "PUMA", "tract", or "block group".
    pub level: String,
    pub runs: usize,
    pub converged: usize,
    pub max_iterations: usize,
    pub mean_iterations: f64,
}

/// The fit report.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FitReport {
    pub controls: Vec<ControlFit>,
    pub balancing: Vec<BalanceSummary>,
    /// Integerization: sum over zones of the fit error after systematic
    /// selection and after swaps, and the number of swaps.
    pub integerization_error_selected: f64,
    pub integerization_error_final: f64,
    pub integerization_swaps: usize,
}

impl FitReport {
    pub fn control(&self, name: &str) -> Option<&ControlFit> {
        self.controls.iter().find(|c| c.name == name)
    }

    /// A plain-text table for logs and reports.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "{:<20} {:>11} {:>9} {:>11} {:>11} {:>8} {:>7} {:>8} {:>7} {:>9}",
            "control",
            "level",
            "areas",
            "target",
            "result",
            "diff %",
            "MAE",
            "RMSE",
            "%RMSE",
            "exact"
        );
        for c in &self.controls {
            let _ = writeln!(
                s,
                "{:<20} {:>11} {:>9} {:>11.1} {:>11.1} {:>8.2} {:>7.2} {:>8.2} {:>7.1} {:>4}/{:<4}",
                c.name,
                c.level,
                c.areas,
                c.region_target,
                c.region_result,
                c.region_percent,
                c.mean_absolute_error,
                c.rmse,
                c.percent_rmse,
                c.areas_exact,
                c.areas
            );
        }
        for b in &self.balancing {
            let _ = writeln!(
                s,
                "balancing at {} level: {} runs, {} converged, mean {:.0} and most {} passes",
                b.level, b.runs, b.converged, b.mean_iterations, b.max_iterations
            );
        }
        let _ = writeln!(
            s,
            "integerization: {} swaps; fit error {:.2} after selection, {:.2} after swaps",
            self.integerization_swaps,
            self.integerization_error_selected,
            self.integerization_error_final
        );
        s
    }

    /// CSV with one row per control.
    pub fn to_csv(&self) -> String {
        let mut s = String::from(
            "control,label,level,source,areas,region_target,region_result,region_difference,region_percent,\
             mean_absolute_error,rmse,percent_rmse,max_absolute_error,max_error_area,areas_exact\n",
        );
        for c in &self.controls {
            let _ = writeln!(
                s,
                "{},\"{}\",{},\"{}\",{},{:.3},{:.3},{:.3},{:.4},{:.4},{:.4},{:.3},{:.3},{},{}",
                c.name,
                c.label,
                c.level,
                c.source,
                c.areas,
                c.region_target,
                c.region_result,
                c.region_difference,
                c.region_percent,
                c.mean_absolute_error,
                c.rmse,
                c.percent_rmse,
                c.max_absolute_error,
                c.max_error_area,
                c.areas_exact
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statistics() {
        let f = ControlFit::compute(
            "hh",
            "Households",
            "block group",
            "src",
            &["a", "b", "c"],
            &[10.0, 20.0, 0.0],
            &[10.0, 23.0, 1.0],
        );
        assert_eq!(f.region_target, 30.0);
        assert_eq!(f.region_result, 34.0);
        assert!((f.region_percent - 13.333333).abs() < 1e-4);
        assert!((f.mean_absolute_error - 4.0 / 3.0).abs() < 1e-12);
        assert!((f.rmse - (10.0f64 / 3.0).sqrt()).abs() < 1e-12);
        assert_eq!(f.max_absolute_error, 3.0);
        assert_eq!(f.max_error_area, "b");
        assert_eq!(f.areas_exact, 1);
        let r = FitReport {
            controls: vec![f],
            ..Default::default()
        };
        assert!(r.to_text().contains("hh"));
        assert_eq!(r.to_csv().lines().count(), 2);
    }
}

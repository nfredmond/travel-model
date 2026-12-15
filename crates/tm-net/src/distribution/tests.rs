use super::*;

#[test]
fn the_factor_gap_can_hide_unserved_margins() {
    let seed = [9., 0., 0., 0.];
    let targets = [9., 18.];
    let report = ipf_core(&seed, &targets, &targets, IpfOptions::default()).unwrap();
    assert!(report.stopped_on_gap);
    assert_eq!(report.gap, 0.);
    assert_eq!(report.productions.unserved, [1]);
    assert_eq!(report.attractions.unserved, [1]);
    assert_eq!(report.productions.residuals, [0., -18.]);
    assert_eq!(report.attractions.max_abs_residual(), 18.);
}

#[test]
fn margin_check_includes_flows_in_skipped_rows() {
    let result = ipf_core(
        &[2., 9., 5., 7.],
        &[0., 9.],
        &[0., 9.],
        IpfOptions::default(),
    )
    .unwrap();
    assert_eq!(result.matrix, [0., 9., 0., 9.]);
    assert_eq!(result.productions.residuals, [9., 0.]);
    assert_eq!(result.attractions.residuals, [0., 9.]);
}

#[test]
fn wrapper_keeps_a_copy_and_reports_the_requested_margins() {
    let seed = [1.25_f32, 3.5, 4.75, 2.];
    let target = [22., 23.0001];
    let opts = IpfOptions {
        convergence: 1e-11,
        ..IpfOptions::default()
    };
    let result = fit_ipf(&seed, &[20., 25.], &target, opts).unwrap();
    assert!(result.balanced_targets && result.stopped_on_gap);
    assert_eq!(seed, [1.25, 3.5, 4.75, 2.]);
    assert_eq!(target, [22., 23.0001]);
    let sum = result.attractions.residuals.iter().sum::<f64>();
    assert!((sum + 0.0001).abs() < 1e-12, "delta {sum}");
    assert!(result.productions.max_abs_residual() < 1e-9);
}

#[test]
fn cost_and_seed_cutoffs_are_distinct() {
    let costs = [1., 98., 65., 4.];
    let result = apply_gravity(
        &costs,
        &[1., 2.],
        &[1., 2.],
        Deterrence::Exponential { beta: 0. },
        GravityOptions {
            max_trip_length: Some(4.),
            ..GravityOptions::default()
        },
    )
    .unwrap();
    // The unscaled seed is [1,2,2,4]. The cell at the limit is excluded.
    assert_eq!(result.scaled_seed, [0.6, 1.2, 1.2, 0.]);
    assert_eq!(result.intrazonal_flow, result.fit.matrix[0]);
    assert!((result.total_flow - 3.).abs() < 1e-12);
    assert!(!result.fit.stopped_on_gap);
}

#[test]
fn convergence_and_actual_mean_cost_are_reported_separately() {
    let costs = [1., 6., 7., 5., 2., 1., 11., 4., 3.];
    let observed = [3., 6., 2., 2., 8., 3., 9., 2., 7.];
    let fit = calibrate_gravity(
        &costs,
        &observed,
        3,
        Family::Exponential,
        GravityOptions::default(),
    )
    .unwrap();
    let average = |trips: &[f64]| {
        trips.iter().zip(costs).map(|(v, c)| v * c).sum::<f64>() / trips.iter().sum::<f64>()
    };
    assert_eq!(fit.trials.len(), 3);
    assert!(fit.reported_converged);
    assert!(fit.gap < 1e-10);
    assert!((fit.target_mean_cost - average(&observed)).abs() < 1e-12);
    let residual = average(&fit.result.fit.matrix) - average(&observed);
    assert!(residual.abs() > 0.1);
    assert!((fit.mean_cost_residual - residual).abs() < 1e-12);
    // The source uses column totals as productions, also on an asymmetric matrix.
    let rows = fit
        .result
        .fit
        .matrix
        .as_chunks::<3>()
        .0
        .iter()
        .map(|r| r.iter().sum::<f64>());
    for (actual, target) in rows.zip([14., 16., 12.]) {
        assert!((actual - target).abs() < 0.01);
    }
}

#[test]
fn invalid_or_degenerate_inputs_do_not_return_misleading_matrices() {
    let o = IpfOptions::default();
    let g = GravityOptions::default();
    let f = Deterrence::Exponential { beta: 1. };
    let e = DistributionError::Shape;
    assert_eq!(ipf_core::<f64>(&[], &[], &[], o).unwrap_err(), e);
    assert_eq!(fit_ipf(&[1., 2.], &[1.], &[1., 1.], o).unwrap_err(), e);
    assert_eq!(apply_gravity(&[1.], &[1., 2.], &[1.], f, g).unwrap_err(), e);
    assert_eq!(
        calibrate_gravity(&[1.], &[1.], usize::MAX, Family::Power, g).unwrap_err(),
        e
    );
    assert_eq!(
        ipf_core(&[-1.], &[1.], &[1.], o).unwrap_err(),
        DistributionError::InvalidSeed
    );
    assert_eq!(
        ipf_core(&[1.], &[f64::NAN], &[1.], o).unwrap_err(),
        DistributionError::InvalidTargets
    );
    assert_eq!(
        ipf_core(
            &[1.],
            &[1.],
            &[1.],
            IpfOptions {
                max_iterations: 0,
                ..o
            }
        )
        .unwrap_err(),
        DistributionError::InvalidSettings
    );
    assert_eq!(
        fit_ipf(&[1.], &[0.], &[0.], o).unwrap_err(),
        DistributionError::EmptySupport
    );
    assert_eq!(
        apply_gravity(&[1e10], &[1.], &[1.], f, g).unwrap_err(),
        DistributionError::EmptySupport
    );
    assert_eq!(
        apply_gravity(
            &[1.],
            &[1.],
            &[1.],
            Deterrence::Power { alpha: f64::NAN },
            g
        )
        .unwrap_err(),
        DistributionError::InvalidSettings
    );
    assert_eq!(
        calibrate_gravity(&[0., 1., 1., 0.], &[2., 0., 0., 1.], 2, Family::Power, g).unwrap_err(),
        DistributionError::InvalidCost
    );
}

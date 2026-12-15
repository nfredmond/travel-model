//! The Python builder calls the pinned AequilibraE methods, including its
//! compiled IPF kernel. Floats in the fixture are unsigned bit patterns.
use std::collections::BTreeSet;
use tm_net::distribution::{
    Deterrence, DistributionError, Family, GravityOptions, IpfOptions, IpfResult, apply_gravity,
    calibrate_gravity, fit_ipf, ipf_core,
};
use tm_parity::{
    Comparison, compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger,
    tolerances::GRAVITY,
};

const SOURCE: &str = "AequilibraE 1.7.2";

fn check(name: &str, piece: &str, cmp: Comparison) {
    ledger::check(
        SOURCE,
        piece,
        name,
        &cmp,
        "One core. The gap is the source program's stopping measure. Review the actual margins and mean trip cost separately.",
    );
}

fn ipf_cells<T: Into<f64> + Copy>(fit: &IpfResult<T>) -> Vec<f64> {
    fit.matrix.iter().map(|&x| x.into()).collect()
}

fn verify_distribution(group: &str, expected_count: usize) {
    let fixture = fixtures::read_json("distribution/cases.json");
    assert_eq!(
        fixture["upstream"],
        "2fe3537715f9e5ae191112a98915cec620c707a5"
    );
    assert_eq!(fixture["version"], "1.7.2");
    assert_eq!(fixture["cores"], 1);
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 68);
    let mut seen = BTreeSet::new();
    let mut count = 0;
    for c in cases {
        let name = c["name"].as_str().unwrap();
        assert!(!name.is_empty() && seen.insert(name));
        let kind = c["kind"].as_str().unwrap();
        let reject = c.get("rejection").and_then(|v| v.as_str());
        if group != if reject.is_some() { "reject" } else { kind } {
            continue;
        }
        count += 1;
        let nums = |field: &str| {
            c[field]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| f64::from_bits(b.as_u64().unwrap()))
                .collect::<Vec<_>>()
        };
        let settings = nums("settings");
        let ipf = IpfOptions {
            max_iterations: c["limit"].as_u64().unwrap() as usize,
            convergence: settings[0],
            balancing_tolerance: settings[1],
        };
        let opts = GravityOptions {
            ipf,
            max_trip_length: (settings[2] > 0.).then_some(settings[2]),
            max_error: settings[3],
        };
        let seed = nums("values");
        let rows = nums("rows");
        let cols = nums("cols");
        let n = c["n"].as_u64().unwrap() as usize;
        let trips = nums("observed");
        let params = nums("parameters");
        let function = c["function"].as_str().unwrap_or("");
        let application = || {
            let model = match function {
                "EXPO" => Deterrence::Exponential { beta: params[0] },
                "POWER" => Deterrence::Power { alpha: params[0] },
                "GAMMA" => Deterrence::Gamma {
                    alpha: params[0],
                    beta: params[1],
                },
                _ => panic!("unknown deterrence {name}"),
            };
            apply_gravity(&seed, &rows, &cols, model, opts)
        };
        let calibration = || {
            let family = match function {
                "EXPO" => Family::Exponential,
                "POWER" => Family::Power,
                _ => panic!("unknown calibration {name}"),
            };
            calibrate_gravity(&seed, &trips, n, family, opts)
        };
        if let Some(reason) = reject {
            let expected = match reason {
                "Vectors are not balanced" => DistributionError::UnequalTotals,
                "Observed matrix has only zero values" | "Observed matrix has negative values" => {
                    DistributionError::InvalidObservation
                }
                "Impedance matrix has only zero values"
                | "Impedance matrix has negative values" => DistributionError::InvalidCost,
                _ => panic!("unexpected upstream error {reason}"),
            };
            let actual = match kind {
                "apply" => application().err(),
                "calibrate" => calibration().err(),
                _ => panic!("unexpected rejection {kind}"),
            };
            check(
                name,
                "Gravity input rejection",
                compare_exact(&[actual], &[Some(expected)]),
            );
            continue;
        }

        let mut cells = nums("result");
        let expected_step = c["last"].as_u64().unwrap() as usize;
        let expected_gap = nums("gap")[0];
        let expected_state = [expected_step, (expected_gap < ipf.convergence) as usize];
        if kind == "core" || kind == "fit" {
            let narrow = seed.iter().map(|&x| x as f32).collect::<Vec<_>>();
            let (mut actual, step, gap, stopped) = match (kind, c["precision"].as_str().unwrap()) {
                ("core", "float32") => {
                    let a = ipf_core(&narrow, &rows, &cols, ipf).unwrap();
                    (ipf_cells(&a), a.last_iteration, a.gap, a.stopped_on_gap)
                }
                ("core", "float64") => {
                    let a = ipf_core(&seed, &rows, &cols, ipf).unwrap();
                    (a.matrix, a.last_iteration, a.gap, a.stopped_on_gap)
                }
                ("fit", dtype) => {
                    let a = match dtype {
                        "float32" => fit_ipf(&narrow, &rows, &cols, ipf),
                        "float64" => fit_ipf(&seed, &rows, &cols, ipf),
                        _ => panic!("unexpected precision {dtype}"),
                    }
                    .unwrap();
                    check(
                        name,
                        "IPF wrapper balance warning",
                        compare_exact(&[a.balanced_targets], &[c["balanced"].as_bool().unwrap()]),
                    );
                    (a.matrix, a.last_iteration, a.gap, a.stopped_on_gap)
                }
                _ => panic!("unknown fixture {name}"),
            };
            actual.push(gap);
            cells.push(expected_gap);
            check(
                name,
                "IPF cells and gap",
                compare_f64_bitwise(&actual, &cells),
            );
            check(
                name,
                "IPF iteration and stopping decision",
                compare_exact(&[step, stopped as usize], &expected_state),
            );
            continue;
        }
        let result = match kind {
            "apply" => application().unwrap(),
            "calibrate" => {
                let a = calibration().unwrap();
                let mut values = Vec::new();
                let mut expected = Vec::new();
                let reference = c["trials"].as_array().unwrap();
                let mut decisions = vec![a.reported_converged as usize, a.trials.len()];
                let mut expected_decisions =
                    vec![c["converged"].as_bool().unwrap() as usize, reference.len()];
                for trial in &a.trials {
                    values.extend([trial.coefficient, trial.mean_cost, trial.ipf_gap]);
                    decisions.push(trial.ipf_last_iteration);
                }
                for trial in reference {
                    expected.extend(
                        trial["values"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| f64::from_bits(v.as_u64().unwrap())),
                    );
                    expected_decisions.push(trial["last"].as_u64().unwrap() as usize);
                }
                check(
                    name,
                    "Gravity trial counts and stopping decision",
                    compare_exact(&decisions, &expected_decisions),
                );
                let coefficient = match a.model {
                    Deterrence::Power { alpha } => alpha,
                    Deterrence::Exponential { beta } => beta,
                    _ => panic!("unexpected gamma"),
                };
                values.extend([coefficient, a.gap]);
                expected.extend(nums("final"));
                check(
                    name,
                    "Gravity calibration coefficients, costs and gaps",
                    compare_f64(&values, &expected, GRAVITY),
                );
                a.result
            }
            _ => panic!("unexpected method {kind}"),
        };
        let expected_seed = nums("seed");
        let mask = |s: &[f64], x: &[f64]| s.iter().chain(x).map(|&v| v == 0.).collect::<Vec<_>>();
        check(
            name,
            "Gravity seed and fitted support",
            compare_exact(
                &mask(&result.scaled_seed, &result.fit.matrix),
                &mask(&expected_seed, &cells),
            ),
        );
        check(
            name,
            "Gravity IPF iteration and stopping decision",
            compare_exact(
                &[
                    result.fit.last_iteration,
                    result.fit.stopped_on_gap as usize,
                ],
                &expected_state,
            ),
        );
        check(
            name,
            "Gravity normalized seed",
            compare_f64(&result.scaled_seed, &expected_seed, GRAVITY),
        );
        let mut actual = result.fit.matrix;
        actual.push(result.fit.gap);
        cells.push(expected_gap);
        check(
            name,
            "Gravity fitted cells and gap",
            compare_f64(&actual, &cells, GRAVITY),
        );
    }
    assert_eq!(count, expected_count, "{group}");
}

#[test]
fn compiled_ipf_kernel_both_precisions() {
    verify_distribution("core", 28);
}
#[test]
fn public_ipf_wrapper() {
    verify_distribution("fit", 5);
}
#[test]
fn gravity_applications() {
    verify_distribution("apply", 18);
}
#[test]
fn gravity_calibration_trials() {
    verify_distribution("calibrate", 12);
}
#[test]
fn actual_upstream_rejections() {
    verify_distribution("reject", 5);
}

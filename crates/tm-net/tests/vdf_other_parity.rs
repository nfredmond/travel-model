//! BPR2, conical, INRETS, and Akcelik against AequilibraE 1.7.2.
//!
//! 1. Values and derivatives on a grid of parameter sets, capacities,
//!    free-flow times, and volume-to-capacity ratios from zero to 10, written
//!    by `export_vdf_other` in `reference/aequilibrae/build_fixtures.py`.
//!    Criterion: `tolerances::VDF_OTHER`.
//! 2. Sioux Falls single-class assignment with each function, written by
//!    `export_vdf_assignment`: MSA, Frank-Wolfe, and BFW, flows at 13
//!    iteration stops (each its own run with an unreachable gap target) and
//!    the convergence report of the 30-iteration run. Criteria: `tolerances::MSA`
//!    for MSA and `tolerances::LINE_SEARCH_LEVEL_A` for Frank-Wolfe and BFW.

mod common;

use common::{
    SF, SOURCE, check_parts, concat_f64, demand, explain, graph, report_parts, result_parts,
};
use tm_net::{
    Algorithm, AssignmentResults, AssignmentSpec, Graph, TrafficClass, VdfFunction, VdfParameter,
    assign,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, compare_f64, tolerances};

const STOPS: [usize; 13] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 15, 20, 30];
const UNREACHABLE_RGAP: f64 = 1e-300;

fn title(f: VdfFunction) -> &'static str {
    match f {
        VdfFunction::Bpr => "BPR",
        VdfFunction::Bpr2 => "BPR2",
        VdfFunction::Conical => "Conical",
        VdfFunction::Inrets => "INRETS",
        VdfFunction::Akcelik => "Akcelik",
    }
}

fn grid(f: VdfFunction) {
    let name = f.name();
    let t = Table::read(&format!("{SF}/vdf/{name}_grid.csv"));
    let params: Vec<Vec<f64>> = f
        .parameter_bounds()
        .iter()
        .map(|(p, _, _)| t.f64(p))
        .collect();
    let (cap, t0, flow) = (t.f64("capacity"), t.f64("fftime"), t.f64("flow"));
    let n = t.len();
    let mut time = vec![0.0; n];
    let mut deriv = vec![0.0; n];
    f.apply(&mut time, &flow, &cap, &t0, &params);
    f.apply_derivative(&mut deriv, &flow, &cap, &t0, &params);
    let zero = flow.iter().filter(|&&v| v == 0.0).count();
    let over = flow.iter().zip(&cap).filter(|(v, c)| v > c).count();
    assert!(
        zero > 0 && over > 0,
        "the grid must reach zero flow and over capacity"
    );
    let sets = n / (3 * 3 * 16);
    assert_eq!(sets * 3 * 3 * 16, n, "grid shape");

    let parts = vec![
        ("time".to_string(), time, t.f64("time")),
        ("derivative".to_string(), deriv, t.f64("derivative")),
    ];
    let (a, e) = concat_f64(&parts);
    let cmp = compare_f64(&a, &e, tolerances::VDF_OTHER);
    if !cmp.passed() {
        explain(&parts, tolerances::VDF_OTHER);
    }
    let pnames: Vec<&str> = f.parameter_bounds().iter().map(|(p, _, _)| *p).collect();
    check(
        SOURCE,
        &format!("{} values and derivatives", title(f)),
        &format!(
            "Grid: {sets} ({}) sets x 3 capacities x 3 free-flow times x 16 v/c ratios",
            pnames.join(", ")
        ),
        &cmp,
        &format!(
            "{n} time and {n} derivative values; {zero} zero-flow rows, {over} rows above capacity"
        ),
    );
}

#[test]
fn bpr2_grid() {
    grid(VdfFunction::Bpr2);
}

#[test]
fn conical_grid() {
    grid(VdfFunction::Conical);
}

#[test]
fn inrets_grid() {
    grid(VdfFunction::Inrets);
}

#[test]
fn akcelik_grid() {
    grid(VdfFunction::Akcelik);
}

/// The parameters `VDF_ASSIGNMENT_PARAMS` in the fixture builder sets.
fn spec_for(f: VdfFunction, algorithm: Algorithm, max_iter: usize) -> AssignmentSpec {
    let mut spec = AssignmentSpec::new(algorithm, max_iter, UNREACHABLE_RGAP).with_vdf(f);
    match f {
        VdfFunction::Bpr | VdfFunction::Bpr2 => {
            spec.alpha = VdfParameter::Field("b".into());
            spec.beta = VdfParameter::Field("power".into());
        }
        VdfFunction::Conical => {
            spec.alpha = VdfParameter::Value(4.0);
            spec.beta = VdfParameter::Value(7.0 / 6.0);
        }
        VdfFunction::Inrets => {
            spec.alpha = VdfParameter::Value(0.9);
        }
        VdfFunction::Akcelik => {
            // Alpha left at upstream's default, 0.25, through `with_vdf`.
            spec.tau = Some(VdfParameter::Value(800.0));
            spec.length = Some(VdfParameter::Field("free_flow_time".into()));
        }
    }
    spec
}

fn run(g: &Graph, d: &[f64], f: VdfFunction, algorithm: Algorithm, k: usize) -> AssignmentResults {
    let classes = vec![TrafficClass {
        name: "car".into(),
        graph: g,
        demand: d.to_vec(),
        demand_name: "matrix".into(),
        pce: 1.0,
        skim_fields: vec!["free_flow_time".into(), "distance".into()],
        fixed_cost: None,
    }];
    assign(&spec_for(f, algorithm, k), &classes).expect("assignment runs")
}

fn equilibrium(f: VdfFunction, algorithm: Algorithm) {
    let (dir, piece, tol, level): (&str, &str, Tolerance, &str) = match algorithm {
        Algorithm::Msa => ("msa", "MSA assignment", tolerances::MSA, ""),
        Algorithm::FrankWolfe => (
            "frank-wolfe",
            "Frank-Wolfe assignment",
            tolerances::LINE_SEARCH_LEVEL_A,
            "Level A. ",
        ),
        Algorithm::BiconjugateFrankWolfe => (
            "bfw",
            "Biconjugate Frank-Wolfe assignment",
            tolerances::LINE_SEARCH_LEVEL_A,
            "Level A. ",
        ),
        _ => unreachable!(),
    };
    let piece = format!("{piece}, {} curve", title(f));
    let base = format!("{SF}/vdf_assignment/{}/{dir}", f.name());
    let g = graph("c");
    let d = demand("demand.csv", "matrix");

    let mut parts = Vec::new();
    let mut last = None;
    for &k in &STOPS {
        let res = run(&g, &d, f, algorithm, k);
        assert_eq!(res.iterations, k);
        let t = Table::read(&format!("{base}/iter_{k:04}_results.csv"));
        parts.extend(result_parts(&format!("iter {k}"), &["matrix"], &res, &t));
        last = Some(res);
    }
    check_parts(
        &piece,
        "Sioux Falls single class, flows at 13 iteration stops (1 to 10, 15, 20, 30)",
        &parts,
        tol,
        &format!(
            "{level}Class flows and link columns (congested time, delay factor, VOC, PCE flow) after each stop"
        ),
    );

    let res30 = last.expect("ran");
    let t = Table::read(&format!("{base}/report.csv"));
    let (mut rparts, it_a, it_e) = report_parts(&res30, &t);
    let skims = Table::read(&format!("{base}/skims.csv"));
    let m = res30.classes[0]
        .final_skims
        .as_ref()
        .expect("skims")
        .field_matrix(0);
    rparts.push(("car_time_final".into(), m, skims.f64("car_time_final")));
    let what = if t.has("beta0") {
        "rgap, alpha (step size), beta0, beta1, beta2"
    } else {
        "rgap, alpha (step size)"
    };
    check_parts(
        &piece,
        "Sioux Falls single class, report iterations 1 to 30 and last congested time skim",
        &rparts,
        tol,
        &format!("{level}{what}; congested time skim of the 30th all-or-nothing"),
    );
    check(
        SOURCE,
        &piece,
        "Sioux Falls single class, report iteration numbers and warning flags 1 to 30",
        &compare_exact(&it_a, &it_e),
        "Iteration column, and whether each iteration logged a warning",
    );
}

#[test]
fn bpr2_assignment() {
    for a in [
        Algorithm::Msa,
        Algorithm::FrankWolfe,
        Algorithm::BiconjugateFrankWolfe,
    ] {
        equilibrium(VdfFunction::Bpr2, a);
    }
}

#[test]
fn conical_assignment() {
    for a in [
        Algorithm::Msa,
        Algorithm::FrankWolfe,
        Algorithm::BiconjugateFrankWolfe,
    ] {
        equilibrium(VdfFunction::Conical, a);
    }
}

#[test]
fn inrets_assignment() {
    for a in [
        Algorithm::Msa,
        Algorithm::FrankWolfe,
        Algorithm::BiconjugateFrankWolfe,
    ] {
        equilibrium(VdfFunction::Inrets, a);
    }
}

#[test]
fn akcelik_assignment() {
    for a in [
        Algorithm::Msa,
        Algorithm::FrankWolfe,
        Algorithm::BiconjugateFrankWolfe,
    ] {
        equilibrium(VdfFunction::Akcelik, a);
    }
}

/// Upstream's parameter checks (`traffic_assignment.py:416-445`), which the
/// fixtures cannot show because upstream raises before assigning.
#[test]
fn parameter_checks() {
    let g = graph("c");
    let d = demand("demand.csv", "matrix");
    let classes = vec![TrafficClass {
        name: "car".into(),
        graph: &g,
        demand: d,
        demand_name: "matrix".into(),
        pce: 1.0,
        skim_fields: vec![],
        fixed_cost: None,
    }];
    let base = || AssignmentSpec::new(Algorithm::Msa, 2, 1e-4);
    let err = |s: AssignmentSpec| assign(&s, &classes).unwrap_err().to_string();

    let mut s = base().with_vdf(VdfFunction::Inrets);
    s.alpha = VdfParameter::Value(1.5);
    assert_eq!(err(s), "At least one alpha is greater than 1");

    let s = base().with_vdf(VdfFunction::Akcelik);
    assert_eq!(err(s), "tau should exist in the set of parameters provided");

    let mut s = base().with_vdf(VdfFunction::Conical);
    s.beta = VdfParameter::Value(0.5);
    assert_eq!(err(s), "At least one beta is less than 1");

    let s = base().with_vdf(VdfFunction::Akcelik);
    assert_eq!(s.alpha, VdfParameter::Value(0.25));
}

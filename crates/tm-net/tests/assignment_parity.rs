//! Traffic assignment against AequilibraE 1.7.2 on Sioux Falls, single class
//! (car) and three classes (car, truck, motorcycle with PCE 1, 2.5, 0.2).
//!
//! Runs mirror `reference/aequilibrae/build_fixtures.py`: BPR with alpha from
//! field `b` and beta from field `power`, capacity `capacity`, time
//! `free_flow_time`, skims of `free_flow_time` and `distance`, no centroid
//! blocking, one core. Each iteration stop is its own run with
//! `max_iter = k` and an unreachable gap target, as in the fixtures.

mod common;

use std::collections::HashMap;

use common::{SF, SOURCE, check_parts, demand, graph, report_parts, result_parts};
use tm_net::{
    Algorithm, AssignmentResults, AssignmentSpec, Graph, TrafficClass, VdfParameter, assign,
};
use tm_parity::fixtures::{Table, read_json};
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, tolerances};

const ITERATION_STOPS: [usize; 12] = [1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50];
const UNREACHABLE_RGAP: f64 = 1e-300;
const CONVERGED_RGAP: f64 = 1e-5;
const CONVERGED_MAX_ITER: usize = 2000;

struct ClassSpec {
    name: &'static str,
    mode: &'static str,
    file: &'static str,
    core: &'static str,
    pce: f64,
}

const SINGLE: [ClassSpec; 1] = [ClassSpec {
    name: "car",
    mode: "c",
    file: "demand.csv",
    core: "matrix",
    pce: 1.0,
}];
const MULTI: [ClassSpec; 3] = [
    ClassSpec {
        name: "car",
        mode: "c",
        file: "demand_mc.csv",
        core: "car",
        pce: 1.0,
    },
    ClassSpec {
        name: "truck",
        mode: "T",
        file: "demand_mc.csv",
        core: "trucks",
        pce: 2.5,
    },
    ClassSpec {
        name: "motorcycle",
        mode: "M",
        file: "demand_mc.csv",
        core: "motorcycle",
        pce: 0.2,
    },
];

struct Case {
    label: &'static str,
    title: &'static str,
    specs: &'static [ClassSpec],
    graphs: HashMap<&'static str, Graph>,
    demands: Vec<Vec<f64>>,
}

impl Case {
    fn new(label: &'static str, title: &'static str, specs: &'static [ClassSpec]) -> Case {
        let graphs = specs.iter().map(|s| (s.mode, graph(s.mode))).collect();
        let demands = specs.iter().map(|s| demand(s.file, s.core)).collect();
        Case {
            label,
            title,
            specs,
            graphs,
            demands,
        }
    }

    fn cores(&self) -> Vec<&'static str> {
        self.specs.iter().map(|s| s.core).collect()
    }

    fn run(&self, algorithm: Algorithm, max_iter: usize, rgap: f64) -> AssignmentResults {
        let classes: Vec<TrafficClass> = self
            .specs
            .iter()
            .zip(&self.demands)
            .map(|(s, d)| TrafficClass {
                name: s.name.into(),
                graph: &self.graphs[s.mode],
                demand: d.clone(),
                demand_name: s.core.into(),
                pce: s.pce,
                skim_fields: vec!["free_flow_time".into(), "distance".into()],
                fixed_cost: None,
            })
            .collect();
        let mut spec = AssignmentSpec::new(algorithm, max_iter, rgap);
        spec.alpha = VdfParameter::Field("b".into());
        spec.beta = VdfParameter::Field("power".into());
        assign(&spec, &classes).expect("assignment runs")
    }
}

fn algorithm_dir(a: Algorithm) -> &'static str {
    match a {
        Algorithm::AllOrNothing => "aon",
        Algorithm::Msa => "msa",
        Algorithm::FrankWolfe => "frank-wolfe",
        Algorithm::ConjugateFrankWolfe => "cfw",
        Algorithm::BiconjugateFrankWolfe => "bfw",
    }
}

fn piece_name(a: Algorithm) -> &'static str {
    match a {
        Algorithm::AllOrNothing => "All-or-nothing loads",
        Algorithm::Msa => "MSA assignment",
        Algorithm::FrankWolfe => "Frank-Wolfe assignment",
        Algorithm::ConjugateFrankWolfe => "Conjugate Frank-Wolfe assignment",
        Algorithm::BiconjugateFrankWolfe => "Biconjugate Frank-Wolfe assignment",
    }
}

fn all_or_nothing(case: &Case) {
    let res = case.run(Algorithm::AllOrNothing, 1, UNREACHABLE_RGAP);
    let t = Table::read(&format!("{SF}/assignment/{}/aon_results.csv", case.label));
    let parts = result_parts("aon", &case.cores(), &res, &t);
    assert!(
        res.report.is_empty(),
        "upstream writes no report row for all-or-nothing"
    );
    check_parts(
        "All-or-nothing loads",
        &format!("Sioux Falls {}", case.title),
        &parts,
        tolerances::AON,
        "Class flows (AB, BA, total) and link columns: congested time, delay factor, VOC, PCE flow",
    );
}

fn equilibrium(case: &Case, algorithm: Algorithm, tol: Tolerance, level: &str) {
    let dir = algorithm_dir(algorithm);
    let piece = piece_name(algorithm);
    let base = format!("{SF}/assignment/{}/{dir}", case.label);

    // Every iteration stop, each its own run.
    let mut parts = Vec::new();
    let mut last = None;
    for &k in &ITERATION_STOPS {
        let res = case.run(algorithm, k, UNREACHABLE_RGAP);
        assert_eq!(res.iterations, k);
        let t = Table::read(&format!("{base}/iter_{k:04}_results.csv"));
        parts.extend(result_parts(&format!("iter {k}"), &case.cores(), &res, &t));
        last = Some(res);
    }
    check_parts(
        piece,
        &format!(
            "Sioux Falls {}, flows at 12 iteration stops (1 to 50)",
            case.title
        ),
        &parts,
        tol,
        &format!(
            "{level}Class flows and link columns (congested time, delay factor, VOC, PCE flow) after 1, 2, 3, 4, 5, 6, 8, 10, 15, 20, 30, 50 iterations"
        ),
    );

    // Convergence report of the 50-iteration run.
    let res50 = last.expect("ran");
    let t = Table::read(&format!("{base}/report_first_iterations.csv"));
    let (rparts, it_a, it_e) = report_parts(&res50, &t);
    let what = if t.has("beta0") {
        "rgap, alpha (step size), beta0, beta1, beta2"
    } else {
        "rgap, alpha (step size)"
    };
    check_parts(
        piece,
        &format!("Sioux Falls {}, report iterations 1 to 50", case.title),
        &rparts,
        tol,
        &format!("{level}{what}"),
    );
    check(
        SOURCE,
        piece,
        &format!(
            "Sioux Falls {}, report iteration numbers and warning flags 1 to 50",
            case.title
        ),
        &compare_exact(&it_a, &it_e),
        "Iteration column, and whether each iteration logged a warning",
    );

    // Converged run: rgap 1e-5 or 2,000 iterations, whichever comes first.
    let res = case.run(algorithm, CONVERGED_MAX_ITER, CONVERGED_RGAP);
    let manifest = read_json(&format!("{SF}/manifest.json"));
    let expected_iters = manifest["summary"][case.label][dir]["converged_iterations"]
        .as_i64()
        .expect("summary");
    let report = Table::read(&format!("{base}/converged_report.csv"));
    check(
        SOURCE,
        piece,
        &format!("Sioux Falls {}, converged run iteration count", case.title),
        &compare_exact(
            &[res.iterations as i64, res.report.len() as i64],
            &[expected_iters, report.len() as i64],
        ),
        "Iterations to reach rgap 1e-5 (cap 2,000), and report length",
    );
    let t = Table::read(&format!("{base}/converged_results.csv"));
    let mut parts = result_parts("converged", &case.cores(), &res, &t);
    let skims = Table::read(&format!("{base}/converged_skims.csv"));
    for (s, c) in case.specs.iter().zip(&res.classes) {
        let col = format!("{}_time_final", s.name);
        let m = c.final_skims.as_ref().expect("skims").field_matrix(0);
        parts.push((format!("converged {col}"), m, skims.f64(&col)));
    }
    let last_row = res.report.last().expect("report");
    parts.push((
        "converged final rgap".into(),
        vec![last_row.rgap],
        vec![*report.f64("rgap").last().unwrap()],
    ));
    check_parts(
        piece,
        &format!("Sioux Falls {}, converged run", case.title),
        &parts,
        tol,
        &format!(
            "{level}Final class flows, link columns, last-iteration congested time skims, final rgap"
        ),
    );
}

fn single() -> Case {
    Case::new("single_class", "single class", &SINGLE)
}

fn multi() -> Case {
    Case::new("multi_class", "three classes", &MULTI)
}

#[test]
fn aon_single_class() {
    all_or_nothing(&single());
}

#[test]
fn aon_multi_class() {
    all_or_nothing(&multi());
}

#[test]
fn msa_single_class() {
    equilibrium(&single(), Algorithm::Msa, tolerances::MSA, "");
}

#[test]
fn msa_multi_class() {
    equilibrium(&multi(), Algorithm::Msa, tolerances::MSA, "");
}

#[test]
fn frank_wolfe_single_class() {
    equilibrium(
        &single(),
        Algorithm::FrankWolfe,
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. ",
    );
}

#[test]
fn frank_wolfe_multi_class() {
    equilibrium(
        &multi(),
        Algorithm::FrankWolfe,
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. ",
    );
}

#[test]
fn cfw_single_class() {
    equilibrium(
        &single(),
        Algorithm::ConjugateFrankWolfe,
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. ",
    );
}

#[test]
fn cfw_multi_class() {
    equilibrium(
        &multi(),
        Algorithm::ConjugateFrankWolfe,
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. ",
    );
}

#[test]
fn bfw_single_class() {
    equilibrium(
        &single(),
        Algorithm::BiconjugateFrankWolfe,
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. ",
    );
}

#[test]
fn bfw_multi_class() {
    equilibrium(
        &multi(),
        Algorithm::BiconjugateFrankWolfe,
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. ",
    );
}

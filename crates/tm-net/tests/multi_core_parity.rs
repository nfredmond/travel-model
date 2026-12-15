//! Several demand cores in one traffic class against AequilibraE 1.7.2, from
//! the fixtures `export_multi_core` in `reference/aequilibrae/build_fixtures.py`
//! writes: the car, truck, and motorcycle cores of `demand_mc` assigned as
//! one class on the car graph (PCE 1), with all-or-nothing, MSA, Frank-Wolfe,
//! conjugate, and biconjugate Frank-Wolfe.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port: each core's
//! flows, the link columns, the last-iteration skims, and the report under
//! the criterion of the algorithm run (`MULTI_CORE_AON` for all-or-nothing,
//! `MSA`, `LINE_SEARCH_LEVEL_A`).

mod common;

use common::{Part, SF, SOURCE, check_parts, demand, graph, report_parts};
use tm_net::{
    Algorithm, AssignmentResults, AssignmentSpec, MultiCoreClass, TrafficClass, VdfParameter,
    assign, assign_cores,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, tolerances};

const CORES: [&str; 3] = ["car", "trucks", "motorcycle"];
const CASE: &str = "Sioux Falls, one class with three demand cores (car, trucks, motorcycle)";

fn run(algorithm: Algorithm, k: usize) -> AssignmentResults {
    let g = graph("c");
    let class = MultiCoreClass {
        name: "all".into(),
        graph: &g,
        cores: CORES
            .iter()
            .map(|c| ((*c).to_string(), demand("demand_mc.csv", c)))
            .collect(),
        pce: 1.0,
        skim_fields: vec!["free_flow_time".into(), "distance".into()],
        fixed_cost: None,
    };
    let mut spec = AssignmentSpec::new(algorithm, k, 1e-300);
    spec.alpha = VdfParameter::Field("b".into());
    spec.beta = VdfParameter::Field("power".into());
    assign_cores(&spec, &[class]).expect("assignment runs")
}

fn parts(prefix: &str, res: &AssignmentResults, t: &Table) -> Vec<Part> {
    assert_eq!(t.i64("link_id"), res.links.link_id);
    let mut parts = Vec::new();
    let c = &res.classes[0];
    assert_eq!(c.cores.len(), 3);
    for core in &c.cores {
        for (suffix, values) in [
            ("ab", &core.flow_ab),
            ("ba", &core.flow_ba),
            ("tot", &core.flow_tot),
        ] {
            let col = format!("{}_{suffix}", core.name);
            parts.push((format!("{prefix} {col}"), values.clone(), t.f64(&col)));
        }
    }
    let l = &res.links;
    for (col, values) in [
        ("Congested_Time_AB", &l.congested_time_ab),
        ("Congested_Time_Max", &l.congested_time_max),
        ("Delay_factor_AB", &l.delay_factor_ab),
        ("VOC_AB", &l.voc_ab),
        ("PCE_AB", &l.pce_ab),
        ("PCE_tot", &l.pce_tot),
    ] {
        parts.push((format!("{prefix} {col}"), values.clone(), t.f64(col)));
    }
    parts
}

fn stops(algorithm: Algorithm, dir: &str, ks: &[usize], piece: &str, tol: Tolerance, level: &str) {
    let mut all = Vec::new();
    let mut iters = (Vec::new(), Vec::new());
    for &k in ks {
        let res = run(algorithm, k);
        let base = format!("{SF}/multi_core/{dir}");
        let t = Table::read(&format!("{base}/iter_{k:04}_results.csv"));
        all.extend(parts(&format!("iter {k}"), &res, &t));
        let skims = Table::read(&format!("{base}/iter_{k:04}_skims.csv"));
        all.push((
            format!("iter {k} all_time_final"),
            res.classes[0].final_skims.as_ref().unwrap().field_matrix(0),
            skims.f64("all_time_final"),
        ));
        if algorithm != Algorithm::AllOrNothing {
            let report = Table::read(&format!("{base}/iter_{k:04}_report.csv"));
            let (rparts, a, e) = report_parts(&res, &report);
            all.extend(rparts);
            iters.0.extend(a);
            iters.1.extend(e);
        }
    }
    let list: Vec<String> = ks.iter().map(|k| k.to_string()).collect();
    let case = format!("{CASE}, stops {}", list.join(", "));
    check_parts(
        piece,
        &case,
        &all,
        tol,
        &format!("{level}Each core's flows, link columns, last-iteration time skims, and report"),
    );
    if algorithm != Algorithm::AllOrNothing {
        check(
            SOURCE,
            piece,
            &format!("{case}, report iteration numbers and warning flags"),
            &compare_exact(&iters.0, &iters.1),
            "Iteration column, and whether each iteration logged a warning",
        );
    }
}

#[test]
fn multi_core_all_or_nothing() {
    stops(
        Algorithm::AllOrNothing,
        "aon",
        &[1],
        "All-or-nothing loads, several demand cores",
        tolerances::MULTI_CORE_AON,
        "",
    );
}

#[test]
fn multi_core_msa() {
    stops(
        Algorithm::Msa,
        "msa",
        &[10],
        "MSA assignment, several demand cores",
        tolerances::MSA,
        "",
    );
}

#[test]
fn multi_core_frank_wolfe_family() {
    for (a, dir, ks, piece) in [
        (
            Algorithm::FrankWolfe,
            "frank-wolfe",
            &[10][..],
            "Frank-Wolfe assignment, several demand cores",
        ),
        (
            Algorithm::ConjugateFrankWolfe,
            "cfw",
            &[10][..],
            "Conjugate Frank-Wolfe assignment, several demand cores",
        ),
        (
            Algorithm::BiconjugateFrankWolfe,
            "bfw",
            &[2, 3, 5, 20][..],
            "Biconjugate Frank-Wolfe assignment, several demand cores",
        ),
    ] {
        stops(
            a,
            dir,
            ks,
            piece,
            tolerances::LINE_SEARCH_LEVEL_A,
            "Level A. ",
        );
    }
}

/// A one-core class through `assign_cores` equals `assign` bit for bit, and
/// select links on a class with several cores are refused.
#[test]
fn one_core_equals_assign_and_refusal() {
    let g = graph("c");
    let tc = TrafficClass {
        name: "car".into(),
        graph: &g,
        demand: demand("demand.csv", "matrix"),
        demand_name: "matrix".into(),
        pce: 1.0,
        skim_fields: vec!["free_flow_time".into()],
        fixed_cost: None,
    };
    let mut spec = AssignmentSpec::new(Algorithm::BiconjugateFrankWolfe, 5, 1e-300);
    spec.alpha = VdfParameter::Field("b".into());
    spec.beta = VdfParameter::Field("power".into());
    let a = assign(&spec, std::slice::from_ref(&tc)).unwrap();
    let b = assign_cores(&spec, &[MultiCoreClass::from(&tc)]).unwrap();
    assert_eq!(a, b);

    let mut two = MultiCoreClass::from(&tc);
    two.cores.push(("copy".into(), tc.demand.clone()));
    spec.select_links = vec![tm_net::ClassSelectLinks {
        class: "car".into(),
        sets: vec![tm_net::SelectLinkSet {
            name: "s".into(),
            links: vec![(9, 1)],
        }],
    }];
    let e = assign_cores(&spec, &[two]).unwrap_err();
    assert!(e.to_string().contains("not ported"), "{e}");
}

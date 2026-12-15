//! Preload against AequilibraE 1.7.2, from the fixtures `export_preload` in
//! `reference/aequilibrae/build_fixtures.py` writes: two named preloads
//! (`add_preload`) on Sioux Falls with every algorithm at several iteration
//! stops, and on the variant network (two-way and reversed links, spurs),
//! where `__supernet_id__` order differs from graph order.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port: the
//! preload columns exact (`PRELOAD_COLUMNS`); flows, link columns, and the
//! report under the criterion of the same run without preload (`AON`,
//! `MSA`, `LINE_SEARCH_LEVEL_A`).

mod common;

use common::{SF, SOURCE, check_parts, demand, graph, report_parts, result_parts, variant_graph};
use tm_net::{
    Algorithm, AssignmentResults, AssignmentSpec, Graph, Preload, TrafficClass, VdfParameter,
    assign,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, compare_f64, tolerances};

fn preloads(base: &str) -> Vec<Preload> {
    ["trucks_through", "buses"]
        .iter()
        .map(|name| {
            let t = Table::read(&format!("{base}/preload_{name}.csv"));
            let loads = t
                .i64("link_id")
                .into_iter()
                .zip(t.i64("direction"))
                .zip(t.f64("preload"))
                .map(|((l, d), p)| (l, d as i8, p))
                .collect();
            Preload {
                name: (*name).into(),
                loads,
            }
        })
        .collect()
}

fn run(g: &Graph, base: &str, algorithm: Algorithm, k: usize) -> AssignmentResults {
    let classes = vec![TrafficClass {
        name: "car".into(),
        graph: g,
        demand: demand("demand.csv", "matrix"),
        demand_name: "matrix".into(),
        pce: 1.0,
        skim_fields: vec!["free_flow_time".into(), "distance".into()],
        fixed_cost: None,
    }];
    let mut spec = AssignmentSpec::new(algorithm, k, 1e-300);
    spec.alpha = VdfParameter::Field("b".into());
    spec.beta = VdfParameter::Field("power".into());
    spec.preloads = preloads(base);
    assign(&spec, &classes).expect("assignment runs")
}

struct Stop {
    algorithm: Algorithm,
    dir: &'static str,
    stops: &'static [usize],
    piece: &'static str,
    tol: Tolerance,
}

fn stops_parity(g: &Graph, base: &str, label: &str, stops: &[Stop]) {
    let mut preload_a = Vec::new();
    let mut preload_e = Vec::new();
    for s in stops {
        let mut parts = Vec::new();
        let mut iters = (Vec::new(), Vec::new());
        for &k in s.stops {
            let res = run(g, base, s.algorithm, k);
            let t = Table::read(&format!("{base}/{}/iter_{k:04}_results.csv", s.dir));
            parts.extend(result_parts(&format!("iter {k}"), &["matrix"], &res, &t));
            let l = &res.links;
            for (col, v) in [
                ("Preload_AB", &l.preload_ab),
                ("Preload_BA", &l.preload_ba),
                ("Preload_tot", &l.preload_tot),
            ] {
                preload_a.extend(v);
                preload_e.extend(t.f64(col));
            }
            if s.algorithm != Algorithm::AllOrNothing && k == *s.stops.last().unwrap() {
                let report = Table::read(&format!("{base}/{}/report.csv", s.dir));
                let (rparts, it_a, it_e) = report_parts(&res, &report);
                parts.extend(rparts);
                iters = (it_a, it_e);
            }
        }
        let list: Vec<String> = s.stops.iter().map(|k| k.to_string()).collect();
        let case = format!("{label}, two preloads, stops {}", list.join(", "));
        let level = if s.tol == tolerances::LINE_SEARCH_LEVEL_A {
            "Level A. "
        } else {
            ""
        };
        check_parts(
            s.piece,
            &case,
            &parts,
            s.tol,
            &format!(
                "{level}Flows and link columns (PCE flow includes the preload) at each stop; report at the last"
            ),
        );
        if s.algorithm != Algorithm::AllOrNothing {
            check(
                SOURCE,
                s.piece,
                &format!("{case}, report iteration numbers and warning flags"),
                &compare_exact(&iters.0, &iters.1),
                "Iteration column, and whether each iteration logged a warning",
            );
        }
    }
    let nonzero = preload_e.iter().filter(|&&x| x != 0.0).count();
    assert!(nonzero > 0);
    check(
        SOURCE,
        "Preload",
        &format!("{label}, preload result columns"),
        &compare_f64(&preload_a, &preload_e, tolerances::PRELOAD_COLUMNS),
        &format!("Preload_AB, Preload_BA, Preload_tot at every stop ({nonzero} non-zero values)"),
    );
}

#[test]
fn preload_sioux_falls() {
    let g = graph("c");
    let base = format!("{SF}/preload/sioux_falls");
    stops_parity(
        &g,
        &base,
        "Sioux Falls single class",
        &[
            Stop {
                algorithm: Algorithm::AllOrNothing,
                dir: "aon",
                stops: &[1],
                piece: "All-or-nothing loads with preload",
                tol: tolerances::AON,
            },
            Stop {
                algorithm: Algorithm::Msa,
                dir: "msa",
                stops: &[1, 2, 5, 10],
                piece: "MSA assignment with preload",
                tol: tolerances::MSA,
            },
            Stop {
                algorithm: Algorithm::FrankWolfe,
                dir: "frank-wolfe",
                stops: &[1, 2, 5, 10],
                piece: "Frank-Wolfe assignment with preload",
                tol: tolerances::LINE_SEARCH_LEVEL_A,
            },
            Stop {
                algorithm: Algorithm::ConjugateFrankWolfe,
                dir: "cfw",
                stops: &[2, 3, 5, 10],
                piece: "Conjugate Frank-Wolfe assignment with preload",
                tol: tolerances::LINE_SEARCH_LEVEL_A,
            },
            Stop {
                algorithm: Algorithm::BiconjugateFrankWolfe,
                dir: "bfw",
                stops: &[1, 2, 3, 5, 10, 20],
                piece: "Biconjugate Frank-Wolfe assignment with preload",
                tol: tolerances::LINE_SEARCH_LEVEL_A,
            },
        ],
    );
}

#[test]
fn preload_variant_network() {
    let g = variant_graph(false);
    let base = format!("{SF}/preload/variant");
    stops_parity(
        &g,
        &base,
        "Sioux Falls variant (two-way links, spurs)",
        &[
            Stop {
                algorithm: Algorithm::AllOrNothing,
                dir: "aon",
                stops: &[1],
                piece: "All-or-nothing loads with preload",
                tol: tolerances::AON,
            },
            Stop {
                algorithm: Algorithm::BiconjugateFrankWolfe,
                dir: "bfw",
                stops: &[5],
                piece: "Biconjugate Frank-Wolfe assignment with preload",
                tol: tolerances::LINE_SEARCH_LEVEL_A,
            },
        ],
    );
}

/// Upstream's refusals (`traffic_assignment.py:551-560`).
#[test]
fn preload_refusals() {
    let g = graph("c");
    let classes = vec![TrafficClass {
        name: "car".into(),
        graph: &g,
        demand: demand("demand.csv", "matrix"),
        demand_name: "matrix".into(),
        pce: 1.0,
        skim_fields: vec![],
        fixed_cost: None,
    }];
    let mut spec = AssignmentSpec::new(Algorithm::AllOrNothing, 1, 1e-300);
    spec.preloads = vec![Preload {
        name: "p".into(),
        loads: vec![],
    }];
    let e = assign(&spec, &classes).unwrap_err();
    assert_eq!(e.to_string(), "Cannot set empty preload!");
}

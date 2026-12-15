//! `Graph.exclude_links` against AequilibraE 1.7.2 on Sioux Falls, from the
//! fixtures `export_exclude_links` in `reference/aequilibrae/build_fixtures.py`
//! writes: links 10, 27, and 46 excluded from the car graph (and 999, which
//! is not in the network), then the graph, free-flow skims, an
//! all-or-nothing assignment, and 10 biconjugate Frank-Wolfe iterations.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `EXCLUDE_LINKS_GRAPH` (identical graph, exact), `SKIMS`, `AON`, and
//! `LINE_SEARCH_LEVEL_A`.

mod common;

use common::{
    SF, SOURCE, centroids, check_graph, check_parts, check_skims, demand, network, report_parts,
    result_parts,
};
use tm_net::{Algorithm, AssignmentSpec, Graph, GraphOptions, TrafficClass, VdfParameter, assign};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_exact, tolerances};

const BASE: &str = "sioux_falls/exclude_links";
const CASE: &str = "Sioux Falls car graph, links 10, 27, 46 excluded";
const FIELDS: [&str; 5] = ["distance", "capacity", "free_flow_time", "b", "power"];

fn graph() -> Graph {
    let (net, missing) = network().for_mode("c").exclude_links(&[10, 27, 46, 999]);
    assert_eq!(missing, vec![999], "upstream warns about the missing link");
    let opts = GraphOptions {
        block_centroid_flows: false,
        ..GraphOptions::default()
    };
    Graph::build(&net, &centroids(), opts).expect("graph builds")
}

#[test]
fn excluded_graph_and_skims() {
    let g = graph();
    assert_eq!(BASE, format!("{SF}/exclude_links"));
    check_graph(&g, BASE, "mode_c", CASE, &FIELDS);
    assert_eq!(tolerances::EXCLUDE_LINKS_GRAPH, tm_parity::Tolerance::EXACT);
    check_skims(
        &g,
        BASE,
        "free_flow_time",
        &["free_flow_time", "distance"],
        CASE,
    );
}

fn run(g: &Graph, algorithm: Algorithm, k: usize) -> tm_net::AssignmentResults {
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
    assign(&spec, &classes).expect("assignment runs")
}

#[test]
fn excluded_assignments() {
    let g = graph();
    let res = run(&g, Algorithm::AllOrNothing, 1);
    let t = Table::read(&format!("{BASE}/aon_results.csv"));
    let parts = result_parts("aon", &["matrix"], &res, &t);
    // The excluded links carry nothing.
    for (i, id) in res.links.link_id.iter().enumerate() {
        if [10, 27, 46].contains(id) {
            assert_eq!(res.classes[0].flow_tot[i], 0.0);
        }
    }
    check_parts(
        "All-or-nothing loads",
        CASE,
        &parts,
        tolerances::AON,
        "Flows and link columns with three links excluded",
    );

    let res = run(&g, Algorithm::BiconjugateFrankWolfe, 10);
    let t = Table::read(&format!("{BASE}/bfw/iter_0010_results.csv"));
    let mut parts = result_parts("iter 10", &["matrix"], &res, &t);
    let report = Table::read(&format!("{BASE}/bfw/report.csv"));
    let (rparts, it_a, it_e) = report_parts(&res, &report);
    parts.extend(rparts);
    check_parts(
        "Biconjugate Frank-Wolfe assignment",
        &format!("{CASE}, 10 iterations"),
        &parts,
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. Flows, link columns, and report after 10 iterations",
    );
    check(
        SOURCE,
        "Biconjugate Frank-Wolfe assignment",
        &format!("{CASE}, report iteration numbers and warning flags"),
        &compare_exact(&it_a, &it_e),
        "Iteration column, and whether each iteration logged a warning",
    );
}

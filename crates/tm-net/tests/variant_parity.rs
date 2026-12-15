//! The Sioux Falls variant against AequilibraE 1.7.2: the same zones and
//! demand, with opposing link pairs merged into two-way links (direction 0),
//! some links stored backwards (direction -1), and two spurs that dead-end
//! removal deletes. It covers what the original network cannot: reverse
//! edges, `(link_id, direction)` tie order, BA result columns, dead-end
//! removal, and centroid blocking. See `variant_network()` in
//! `reference/aequilibrae/build_fixtures.py`.

mod common;

use common::{
    SOURCE, VARIANT, check_graph, check_parts, check_skims, check_trees, demand, report_parts,
    result_parts, variant_graph,
};
use tm_net::{
    Algorithm, AssignmentResults, AssignmentSpec, Graph, TrafficClass, VdfParameter, assign,
};
use tm_parity::fixtures::Table;
use tm_parity::fixtures::read_json;
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, tolerances};

const CASE: &str = "Sioux Falls variant (two-way links, spurs)";
const FIELDS: [&str; 5] = ["distance", "capacity", "free_flow_time", "b", "power"];

#[test]
fn variant_graph_build() {
    let g = variant_graph(true);
    check_graph(
        &g,
        VARIANT,
        "variant",
        &format!("{CASE}, blocking on"),
        &FIELDS,
    );
    let mut dead: Vec<i64> = g.dead_end_links.clone();
    dead.sort_unstable();
    let j = read_json(&format!("{VARIANT}/graph/variant_dead_end_links.json"));
    let expected: Vec<i64> = j
        .as_array()
        .expect("list")
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect();
    assert!(
        !expected.is_empty(),
        "the variant must exercise dead-end removal"
    );
    check(
        SOURCE,
        "Graph build",
        &format!("{CASE}, dead-end links removed"),
        &compare_exact(&dead, &expected),
        "graph.dead_end_links, sorted (one entry per removed edge)",
    );
}

#[test]
fn variant_trees_and_skims_with_blocking() {
    let g = variant_graph(true);
    let case = format!("{CASE}, blocking on");
    check_trees(&g, VARIANT, "free_flow_time", &case);
    check_skims(
        &g,
        VARIANT,
        "free_flow_time",
        &["free_flow_time", "distance"],
        &case,
    );
}

fn run(g: &Graph, algorithm: Algorithm, max_iter: usize) -> AssignmentResults {
    let classes = vec![TrafficClass {
        name: "car".into(),
        graph: g,
        demand: demand("demand.csv", "matrix"),
        demand_name: "matrix".into(),
        pce: 1.0,
        skim_fields: vec!["free_flow_time".into(), "distance".into()],
        fixed_cost: None,
    }];
    let mut spec = AssignmentSpec::new(algorithm, max_iter, 1e-300);
    spec.alpha = VdfParameter::Field("b".into());
    spec.beta = VdfParameter::Field("power".into());
    assign(&spec, &classes).expect("assignment runs")
}

#[test]
fn variant_all_or_nothing_with_blocking() {
    let g = variant_graph(true);
    let res = run(&g, Algorithm::AllOrNothing, 1);
    let t = Table::read(&format!("{VARIANT}/assignment/aon_results.csv"));
    let parts = result_parts("aon", &["matrix"], &res, &t);
    check_parts(
        "All-or-nothing loads",
        &format!("{CASE}, blocking on"),
        &parts,
        tolerances::AON,
        "Flows AB, BA, total and link columns on two-way and reversed links",
    );
}

fn equilibrium(
    algorithm: Algorithm,
    dir: &str,
    k: usize,
    piece: &str,
    tol: Tolerance,
    level: &str,
) {
    let g = variant_graph(false);
    let res = run(&g, algorithm, k);
    assert_eq!(res.iterations, k);
    let base = format!("{VARIANT}/assignment/{dir}");
    let t = Table::read(&format!("{base}/iter_{k:04}_results.csv"));
    let mut parts = result_parts(&format!("iter {k}"), &["matrix"], &res, &t);
    let skims = Table::read(&format!("{base}/iter_{k:04}_skims.csv"));
    parts.push((
        "car_time_final".into(),
        res.classes[0].final_skims.as_ref().unwrap().field_matrix(0),
        skims.f64("car_time_final"),
    ));
    let report = Table::read(&format!("{base}/iter_{k:04}_report.csv"));
    let (rparts, it_a, it_e) = report_parts(&res, &report);
    parts.extend(rparts);
    check_parts(
        piece,
        &format!("{CASE}, {k} iterations"),
        &parts,
        tol,
        &format!(
            "{level}Flows, link columns, last-iteration time skims, and report after {k} iterations"
        ),
    );
    check(
        SOURCE,
        piece,
        &format!("{CASE}, report iteration numbers and warning flags"),
        &compare_exact(&it_a, &it_e),
        "Iteration column, and whether each iteration logged a warning",
    );
}

#[test]
fn variant_msa() {
    equilibrium(
        Algorithm::Msa,
        "msa",
        10,
        "MSA assignment",
        tolerances::MSA,
        "",
    );
}

#[test]
fn variant_bfw() {
    equilibrium(
        Algorithm::BiconjugateFrankWolfe,
        "bfw",
        20,
        "Biconjugate Frank-Wolfe assignment",
        tolerances::LINE_SEARCH_LEVEL_A,
        "Level A. ",
    );
}

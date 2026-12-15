//! Select-link sets inside route choice against AequilibraE 1.7.2 on Sioux
//! Falls, from the fixtures `export_route_choice_sl` in
//! `reference/aequilibrae/build_fixtures.py` writes: six sets (one link, two
//! links OR'd, two links AND'd, an OR of a link and an AND set, an AND set no
//! route can satisfy, and a link given with direction 0), with link
//! penalisation and with BFS-LE, link loading on.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `ROUTE_CHOICE_SL_ENTRIES` (which OD entries of each set's matrix are
//! non-zero, exact) and `ROUTE_CHOICE_SL` (matrix values and select-link
//! loads within 1e-9 relative).

mod common;

use std::collections::BTreeMap;

use common::{SF, SOURCE, centroids, check_parts, network};
use tm_net::{
    ChoiceSetMethod, Graph, GraphOptions, RouteChoiceResults, RouteChoiceSpec, RouteSelectLinkSet,
    route_choice_select_links,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_exact, tolerances};

/// `ROUTE_CHOICE_SL_SETS` in the fixture builder.
fn sets() -> Vec<RouteSelectLinkSet> {
    let s = |name: &str, and_sets: Vec<Vec<(i64, i8)>>| RouteSelectLinkSet {
        name: name.into(),
        and_sets,
    };
    vec![
        s("single_9", vec![vec![(9, 1)]]),
        s("or_9_35", vec![vec![(9, 1)], vec![(35, 1)]]),
        s("and_27_34", vec![vec![(27, 1), (34, 1)]]),
        s("or_9_and_27_34", vec![vec![(9, 1)], vec![(27, 1), (34, 1)]]),
        s("and_never_1_3", vec![vec![(1, 1), (3, 1)]]),
        s("dir0_25", vec![vec![(25, 0)]]),
    ]
}

fn graph() -> Graph {
    let opts = GraphOptions {
        block_centroid_flows: false,
        ..GraphOptions::default()
    };
    Graph::build(&network().for_mode("c"), &centroids(), opts).expect("graph builds")
}

/// The two `ROUTE_CHOICE_RUNS` entries the builder reuses.
fn spec(tag: &str) -> (RouteChoiceSpec, &'static str) {
    match tag {
        "lp" => {
            let mut s = RouteChoiceSpec::new(ChoiceSetMethod::LinkPenalisation);
            s.max_routes = 5;
            s.penalty = 1.1;
            (s, "link penalisation, 5 routes, penalty 1.1")
        }
        "bfsle_depth" => {
            let mut s = RouteChoiceSpec::new(ChoiceSetMethod::Bfsle);
            s.max_depth = 3;
            (s, "BFS-LE, depth 3")
        }
        _ => unreachable!(),
    }
}

fn execute(tag: &str) -> (RouteChoiceResults, usize, &'static str) {
    let ods = Table::read(&format!("{SF}/route_choice_sl/{tag}/ods.csv"));
    let demand: Vec<(i64, i64, f64)> = ods
        .i64("origin")
        .into_iter()
        .zip(ods.i64("destination"))
        .zip(ods.f64("demand"))
        .map(|((o, d), q)| (o, d, q))
        .collect();
    let (s, words) = spec(tag);
    let res = route_choice_select_links(&graph(), &s, &demand, &sets(), true).expect("runs");
    (res, demand.len(), words)
}

fn parity(tag: &str) {
    let (res, n_ods, words) = execute(tag);
    let case = format!("Sioux Falls, free-flow time, {n_ods} OD pairs, {words}, 6 sets");
    let t = Table::read(&format!("{SF}/route_choice_sl/{tag}/sl_od.csv"));
    let mut expected: BTreeMap<String, f64> = BTreeMap::new();
    let (set, o, d, v) = (
        t.text("set"),
        t.i64("origin_index"),
        t.i64("destination_index"),
        t.f64("value"),
    );
    for i in 0..t.len() {
        let prev = expected.insert(format!("{} {} {}", set[i], o[i], d[i]), v[i]);
        assert!(prev.is_none(), "todok() leaves one entry per key");
    }
    let mut actual: BTreeMap<String, f64> = BTreeMap::new();
    for r in &res.select_links {
        for ((oi, di), val) in r.od_summed() {
            actual.insert(format!("{} {oi} {di}", r.name), val);
        }
    }
    let ka: Vec<&String> = actual.keys().collect();
    let ke: Vec<&String> = expected.keys().collect();
    let cmp = compare_exact(&ka, &ke);
    check(
        SOURCE,
        "Route choice select-link OD entries",
        &case,
        &cmp,
        &format!(
            "{} non-zero (set, origin, destination) entries over 6 sets, one of which no route satisfies",
            ke.len()
        ),
    );
    assert_eq!(
        tolerances::ROUTE_CHOICE_SL_ENTRIES,
        tm_parity::Tolerance::EXACT
    );

    let (va, ve): (Vec<f64>, Vec<f64>) = expected
        .iter()
        .map(|(k, &e)| (actual.get(k).copied().unwrap_or(f64::NAN), e))
        .unzip();
    let lt = Table::read(&format!("{SF}/route_choice_sl/{tag}/sl_loads.csv"));
    let mut parts = vec![("od".to_string(), va, ve)];
    for r in &res.select_links {
        let loads = r.loads.as_ref().expect("link loading on");
        assert_eq!(lt.i64("link_id"), loads.link_id);
        for (dir, a) in [("ab", &loads.ab), ("ba", &loads.ba), ("tot", &loads.tot)] {
            let col = format!("matrix_{}_{dir}", r.name);
            parts.push((col.clone(), a.clone(), lt.f64(&col)));
        }
    }
    check_parts(
        "Route choice select-link matrices and loads",
        &case,
        &parts,
        tolerances::ROUTE_CHOICE_SL,
        "Each set's OD matrix (duplicates summed) and its link loads, AB, BA, and total",
    );
}

#[test]
fn select_links_with_link_penalisation() {
    parity("lp");
}

#[test]
fn select_links_with_bfsle() {
    parity("bfsle_depth");
}

/// Upstream's refusals (`route_choice.py:573-583`).
#[test]
fn select_link_refusals() {
    let g = graph();
    let (s, _) = spec("lp");
    let bad = |and_sets: Vec<Vec<(i64, i8)>>| {
        let set = RouteSelectLinkSet {
            name: "x".into(),
            and_sets,
        };
        route_choice_select_links(&g, &s, &[(1, 2, 1.0)], &[set], false)
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        bad(vec![vec![(999, 1)]]),
        "link_id or direction (999, 1) is not present within graph."
    );
    // Sioux Falls links are all one-way, direction 1.
    assert_eq!(
        bad(vec![vec![(9, -1)]]),
        "link_id or direction (9, -1) is not present within graph."
    );
}

//! Route choice against AequilibraE 1.7.2 on Sioux Falls, from the fixtures
//! `export_route_choice` in `reference/aequilibrae/build_fixtures.py` writes:
//! choice sets by link penalisation and by BFS-LE (with and without its own
//! link penalty, and with a route limit that makes it shuffle its queue),
//! path-size logit results, and link loads of the demand matrix.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `ROUTE_CHOICE_SETS` (each OD pair's routes equal as a set; upstream lists
//! them in hash-table order), `ROUTE_CHOICE_COST` (cost, path overlap, and
//! mask exact), `ROUTE_CHOICE_PROBABILITY` (1e-12 relative), and
//! `ROUTE_CHOICE_LOADS` (1e-9 relative).

mod common;

use std::collections::BTreeMap;

use common::{SF, SOURCE, centroids, check_parts, network};
use tm_net::{
    ChoiceSetMethod, Graph, GraphOptions, RouteChoiceResults, RouteChoiceSpec, StlShuffle,
    route_choice,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_exact, tolerances};

struct Run {
    tag: &'static str,
    method: ChoiceSetMethod,
    block: bool,
    max_routes: u32,
    max_depth: u32,
    penalty: Option<f64>,
    beta: f64,
    cutoff_prob: f64,
    words: &'static str,
}

/// `ROUTE_CHOICE_RUNS` in the fixture builder.
const RUNS: [Run; 6] = [
    Run {
        tag: "lp",
        method: ChoiceSetMethod::LinkPenalisation,
        block: false,
        max_routes: 5,
        max_depth: 0,
        penalty: Some(1.1),
        beta: 1.0,
        cutoff_prob: 0.0,
        words: "link penalisation, 5 routes, penalty 1.1",
    },
    Run {
        tag: "lp_psl",
        method: ChoiceSetMethod::LinkPenalisation,
        block: false,
        max_routes: 8,
        max_depth: 12,
        penalty: Some(1.05),
        beta: 2.0,
        cutoff_prob: 0.5,
        words: "link penalisation, 8 routes, depth 12, penalty 1.05, beta 2, cut-off 0.5",
    },
    Run {
        tag: "bfsle_depth",
        method: ChoiceSetMethod::Bfsle,
        block: false,
        max_routes: 0,
        max_depth: 3,
        penalty: None,
        beta: 1.0,
        cutoff_prob: 0.0,
        words: "BFS-LE, depth 3",
    },
    Run {
        tag: "bfsle_lp_depth",
        method: ChoiceSetMethod::Bfsle,
        block: false,
        max_routes: 0,
        max_depth: 3,
        penalty: Some(1.1),
        beta: 1.0,
        cutoff_prob: 0.0,
        words: "BFS-LE with penalty 1.1, depth 3",
    },
    Run {
        tag: "bfsle_routes",
        method: ChoiceSetMethod::Bfsle,
        block: false,
        max_routes: 5,
        max_depth: 0,
        penalty: None,
        beta: 1.0,
        cutoff_prob: 0.0,
        words: "BFS-LE, 5 routes, seed 0 (queue shuffled)",
    },
    Run {
        tag: "lp_blocked",
        method: ChoiceSetMethod::LinkPenalisation,
        block: true,
        max_routes: 3,
        max_depth: 0,
        penalty: Some(1.1),
        beta: 1.0,
        cutoff_prob: 0.0,
        words: "link penalisation, 3 routes, penalty 1.1, centroid flows blocked",
    },
];

fn graph(block: bool) -> Graph {
    let opts = GraphOptions {
        block_centroid_flows: block,
        ..GraphOptions::default()
    };
    Graph::build(&network().for_mode("c"), &centroids(), opts).expect("graph builds")
}

fn spec(r: &Run, shuffle: StlShuffle) -> RouteChoiceSpec {
    let mut s = RouteChoiceSpec::new(r.method);
    s.max_routes = r.max_routes;
    s.max_depth = r.max_depth;
    if let Some(p) = r.penalty {
        s.penalty = p;
    }
    s.beta = r.beta;
    s.cutoff_prob = r.cutoff_prob;
    s.shuffle = shuffle;
    s
}

fn execute(r: &Run, shuffle: StlShuffle) -> (RouteChoiceResults, Vec<(i64, i64, f64)>) {
    let ods = Table::read(&format!("{SF}/route_choice/{}/ods.csv", r.tag));
    let demand: Vec<(i64, i64, f64)> = ods
        .i64("origin")
        .into_iter()
        .zip(ods.i64("destination"))
        .zip(ods.f64("demand"))
        .map(|((o, d), q)| (o, d, q))
        .collect();
    let res = route_choice(&graph(r.block), &spec(r, shuffle), &demand, true).expect("runs");
    (res, demand)
}

/// Upstream's routes: key `(origin, destination, links)` to row index.
type Expected = BTreeMap<(i64, i64, String), usize>;

fn expected(t: &Table) -> Expected {
    let (o, d, l) = (t.i64("origin"), t.i64("destination"), t.text("links"));
    (0..t.len())
        .map(|i| ((o[i], d[i], l[i].clone()), i))
        .collect()
}

fn key(r: &tm_net::Route) -> String {
    r.links
        .iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Each OD pair's routes as a sorted list, both sides, for an exact set comparison.
fn set_lists(res: &RouteChoiceResults, t: &Table) -> (Vec<String>, Vec<String>) {
    let mut a: Vec<String> = res
        .ods
        .iter()
        .flat_map(|od| {
            od.routes
                .iter()
                .map(move |r| format!("{} {}: {}", od.origin, od.destination, key(r)))
        })
        .collect();
    let (o, d, l) = (t.i64("origin"), t.i64("destination"), t.text("links"));
    let mut e: Vec<String> = (0..t.len())
        .map(|i| format!("{} {}: {}", o[i], d[i], l[i]))
        .collect();
    a.sort();
    e.sort();
    (a, e)
}

fn first_set_difference(a: &[String], e: &[String]) -> String {
    let only_a: Vec<&String> = a.iter().filter(|x| e.binary_search(x).is_err()).collect();
    let only_e: Vec<&String> = e.iter().filter(|x| a.binary_search(x).is_err()).collect();
    format!(
        "{} routes only here (first {:?}), {} only upstream (first {:?})",
        only_a.len(),
        only_a.first(),
        only_e.len(),
        only_e.first()
    )
}

fn parity(r: &Run) {
    let t = Table::read(&format!("{SF}/route_choice/{}/routes.csv", r.tag));
    let (res, demand) = execute(r, StlShuffle::MsvcLemire);
    let case = format!(
        "Sioux Falls, free-flow time, {} OD pairs, {}",
        demand.len(),
        r.words
    );

    let (a, e) = set_lists(&res, &t);
    let routes = e.len();
    let cmp = if a.len() == e.len() {
        compare_exact(&a, &e)
    } else {
        panic!(
            "{}: {} routes here, {} upstream; {}",
            r.tag,
            a.len(),
            e.len(),
            first_set_difference(&a, &e)
        )
    };
    if !cmp.passed() {
        eprintln!("{}: {}", r.tag, first_set_difference(&a, &e));
    }
    let shuffled = if r.tag == "bfsle_routes" {
        "; the queue is shuffled with minstd_rand and Microsoft's std::shuffle (Lemire's method)"
    } else {
        "; no random draw is made"
    };
    check(
        SOURCE,
        "Route choice sets",
        &case,
        &cmp,
        &format!(
            "{routes} routes; each OD pair's routes compared as a set, because upstream lists them in hash-table order{shuffled}"
        ),
    );
    assert_eq!(tolerances::ROUTE_CHOICE_SETS, tm_parity::Tolerance::EXACT);

    // Match each route to upstream's row and compare its numbers.
    let ex = expected(&t);
    let (mut cost_a, mut cost_e, mut prob_a, mut prob_e) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut po_a, mut po_e, mut mask_a, mut mask_e) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (tc, tp, tpo, tm) = (
        t.f64("cost"),
        t.f64("probability"),
        t.f64("path_overlap"),
        t.f64("mask"),
    );
    for od in &res.ods {
        for route in &od.routes {
            let i = ex[&(od.origin, od.destination, key(route))];
            cost_a.push(route.cost);
            cost_e.push(tc[i]);
            po_a.push(route.path_overlap);
            po_e.push(tpo[i]);
            mask_a.push(f64::from(u8::from(route.mask)));
            mask_e.push(tm[i]);
            prob_a.push(route.probability);
            prob_e.push(tp[i]);
        }
    }
    let masked = mask_e.iter().filter(|&&m| m == 0.0).count();
    check_parts(
        "Route choice path-size logit inputs",
        &case,
        &[
            ("cost".into(), cost_a, cost_e),
            ("path_overlap".into(), po_a, po_e),
            ("mask".into(), mask_a, mask_e),
        ],
        tolerances::ROUTE_CHOICE_COST,
        &format!(
            "Route cost, path overlap, and logit mask of {routes} routes; {masked} masked out"
        ),
    );
    check_parts(
        "Route choice probabilities",
        &case,
        &[("probability".into(), prob_a, prob_e)],
        tolerances::ROUTE_CHOICE_PROBABILITY,
        &format!("Path-size logit, beta {}, {routes} routes", r.beta),
    );

    let lt = Table::read(&format!("{SF}/route_choice/{}/loads.csv", r.tag));
    let loads = res.loads.as_ref().expect("loads");
    assert_eq!(lt.i64("link_id"), loads.link_id);
    check_parts(
        "Route choice link loads",
        &case,
        &[
            ("matrix_ab".into(), loads.ab.clone(), lt.f64("matrix_ab")),
            ("matrix_ba".into(), loads.ba.clone(), lt.f64("matrix_ba")),
            ("matrix_tot".into(), loads.tot.clone(), lt.f64("matrix_tot")),
        ],
        tolerances::ROUTE_CHOICE_LOADS,
        "Demand matrix loaded on each set by its probabilities",
    );
}

#[test]
fn link_penalisation() {
    parity(&RUNS[0]);
}

#[test]
fn link_penalisation_with_cutoff_and_beta() {
    parity(&RUNS[1]);
}

#[test]
fn bfsle_by_depth() {
    parity(&RUNS[2]);
}

#[test]
fn bfsle_with_link_penalty() {
    parity(&RUNS[3]);
}

#[test]
fn bfsle_with_route_limit_and_shuffle() {
    parity(&RUNS[4]);
}

#[test]
fn link_penalisation_blocked_centroids() {
    parity(&RUNS[5]);
}

/// Upstream's refusals (`route_choice_set.pyx:209-225`).
#[test]
fn refusals() {
    let g = graph(false);
    let s = RouteChoiceSpec::new(ChoiceSetMethod::Bfsle);
    let e = route_choice(&g, &s, &[(1, 2, 1.0)], false).unwrap_err();
    assert_eq!(
        e.to_string(),
        "Either `max_routes` or `max_depth` must be > 0"
    );
    let mut s = RouteChoiceSpec::new(ChoiceSetMethod::Bfsle);
    s.max_depth = 2;
    let e = route_choice(&g, &s, &[(1, 99, 1.0)], false).unwrap_err();
    assert_eq!(
        e.to_string(),
        "Node 99 is not present within the compact graph"
    );
}

/// The route-limited BFS-LE case depends on the shuffle: Microsoft's older
/// rejection shuffle changes the sets of many OD pairs, so the exact match
/// above shows the port reproduces the shuffle AequilibraE's Windows build
/// runs, Lemire's method.
#[test]
fn the_shuffle_decides_the_route_limited_bfsle_sets() {
    let r = &RUNS[4];
    let t = Table::read(&format!("{SF}/route_choice/{}/routes.csv", r.tag));
    let (o, d, l) = (t.i64("origin"), t.i64("destination"), t.text("links"));
    let differing = |kind: StlShuffle| {
        let (res, _) = execute(r, kind);
        res.ods
            .iter()
            .filter(|od| {
                let mut x: Vec<String> = od.routes.iter().map(key).collect();
                x.sort();
                let mut y: Vec<String> = (0..t.len())
                    .filter(|&i| o[i] == od.origin && d[i] == od.destination)
                    .map(|i| l[i].clone())
                    .collect();
                y.sort();
                x != y
            })
            .count()
    };
    let lemire = differing(StlShuffle::MsvcLemire);
    let rejection = differing(StlShuffle::MsvcRejection);
    println!("OD pairs whose set differs from upstream: Lemire {lemire}, rejection {rejection}");
    assert_eq!(lemire, 0);
    assert!(rejection > 100, "{rejection}");
}

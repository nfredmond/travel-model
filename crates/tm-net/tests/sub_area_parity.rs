//! Sub-area analysis against AequilibraE 1.7.2 on Sioux Falls, from the
//! fixtures `export_sub_area` in `reference/aequilibrae/build_fixtures.py`
//! writes:
//!
//! - **Geometry.** Three polygons and Shapely's answers: which links cross the
//!   boundary and which nodes intersect the polygon. "downtown" has a node on
//!   a ring vertex (links that end there only touch the boundary) and a notch
//!   that touches link 16-17 at one point between its ends (which Shapely
//!   counts as crossing); "overlap" runs an edge along link 22-23 (not
//!   crossing); "hole" has a hole around node 15.
//! - **Runs.** `SubAreaAnalysis` on the downtown polygon with link
//!   penalisation (AequilibraE's example settings) and with BFS-LE: the
//!   gateway edges, every select-link set's OD matrix (12 single edges and
//!   132 ordered pairs), and `post_process` with and without
//!   `keep_original_ods`.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `SUB_AREA_GEOMETRY` (identical ID lists), `ROUTE_CHOICE_SL_ENTRIES` and
//! `ROUTE_CHOICE_SL` for the set matrices, `SUB_AREA_KEYS` (row keys in
//! upstream's order, exact), and `SUB_AREA_DEMAND` (values within 1e-9
//! relative).

mod common;

use std::collections::BTreeMap;

use common::{SF, SOURCE, centroids, check_parts, network};
use tm_net::geometry::Point;
use tm_net::{
    ChoiceSetMethod, Graph, GraphOptions, RouteChoiceSpec, SubArea, SubAreaFlow, polygon_selection,
    route_choice_select_links,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_exact, tolerances};

fn graph() -> Graph {
    let opts = GraphOptions {
        block_centroid_flows: false,
        ..GraphOptions::default()
    };
    Graph::build(&network().for_mode("c"), &centroids(), opts).expect("graph builds")
}

fn parse_points(text: &str) -> Vec<Point> {
    text.split(';')
        .map(|xy| {
            let (x, y) = xy.split_once(',').expect("x,y");
            (x.parse().expect("x"), y.parse().expect("y"))
        })
        .collect()
}

/// Link geometries and node points, as the fixture lists them.
type Geometry = (Vec<(i64, Vec<Point>)>, Vec<(i64, Point)>);

fn geometry() -> Geometry {
    let lt = Table::read(&format!("{SF}/sub_area/geometry/links.csv"));
    let links = lt
        .i64("link_id")
        .into_iter()
        .zip(lt.text("coords"))
        .map(|(id, c)| (id, parse_points(c)))
        .collect();
    let nt = Table::read(&format!("{SF}/sub_area/geometry/nodes.csv"));
    let nodes = nt
        .i64("node_id")
        .into_iter()
        .zip(nt.f64("x").into_iter().zip(nt.f64("y")))
        .collect();
    (links, nodes)
}

fn rings(polygon: &str) -> Vec<Vec<Point>> {
    let t = Table::read(&format!("{SF}/sub_area/geometry/{polygon}/rings.csv"));
    t.text("coords").iter().map(|c| parse_points(c)).collect()
}

fn geometry_parity(polygon: &str, words: &str) {
    let (links, nodes) = geometry();
    let (gateways, interior) = polygon_selection(&links, &nodes, &rings(polygon));
    let base = format!("{SF}/sub_area/geometry/{polygon}");
    let eg = Table::read(&format!("{base}/gateway_links.csv")).i64("link_id");
    let en = Table::read(&format!("{base}/interior_nodes.csv")).i64("node_id");
    let mut a = vec![gateways.len() as i64];
    a.extend(&gateways);
    a.push(interior.len() as i64);
    a.extend(&interior);
    let mut e = vec![eg.len() as i64];
    e.extend(&eg);
    e.push(en.len() as i64);
    e.extend(&en);
    let cmp = compare_exact(&a, &e);
    check(
        SOURCE,
        "Sub-area geometry",
        &format!("Sioux Falls, {polygon} polygon"),
        &cmp,
        &format!(
            "Links that cross the boundary (Shapely crosses, {} links) and nodes that intersect the polygon (sjoin, {} nodes), as counted lists; {words}",
            eg.len(),
            en.len()
        ),
    );
    assert_eq!(tolerances::SUB_AREA_GEOMETRY, tm_parity::Tolerance::EXACT);
}

#[test]
fn geometry_downtown_with_boundary_node_and_tangent_notch() {
    geometry_parity(
        "downtown",
        "node 15 is a ring vertex, so links ending there only touch; link 16-17 touches a notch tip between its ends and counts as crossing",
    );
}

#[test]
fn geometry_edge_along_a_link() {
    geometry_parity(
        "overlap",
        "an edge runs along link 22-23 (not crossing) while 14-15 crosses twice",
    );
}

#[test]
fn geometry_polygon_with_hole() {
    geometry_parity(
        "hole",
        "a hole around node 15; its links cross the hole's ring",
    );
}

struct Case {
    tag: &'static str,
    words: &'static str,
}

const CASES: [Case; 2] = [
    Case {
        tag: "lp",
        words: "link penalisation, 3 routes, penalty 1.02",
    },
    Case {
        tag: "bfsle",
        words: "BFS-LE, depth 2",
    },
];

fn spec(tag: &str) -> RouteChoiceSpec {
    match tag {
        "lp" => {
            let mut s = RouteChoiceSpec::new(ChoiceSetMethod::LinkPenalisation);
            s.max_routes = 3;
            s.penalty = 1.02;
            s
        }
        "bfsle" => {
            let mut s = RouteChoiceSpec::new(ChoiceSetMethod::Bfsle);
            s.max_depth = 2;
            s
        }
        _ => unreachable!(),
    }
}

fn demand(tag: &str) -> Vec<(i64, i64, f64)> {
    let t = Table::read(&format!("{SF}/sub_area/{tag}/ods.csv"));
    t.i64("origin")
        .into_iter()
        .zip(t.i64("destination"))
        .zip(t.f64("demand"))
        .map(|((o, d), q)| (o, d, q))
        .collect()
}

fn downtown(g: &Graph) -> SubArea {
    let (links, nodes) = geometry();
    SubArea::from_polygon(g, &links, &nodes, &rings("downtown")).expect("sub-area")
}

fn run_parity(c: &Case) {
    let g = graph();
    let sa = downtown(&g);
    let dem = demand(c.tag);
    let run = sa.run(&g, &spec(c.tag), &dem).expect("runs");
    let case = format!(
        "Sioux Falls, downtown polygon, {} OD pairs, {}",
        dem.len(),
        c.words
    );
    let base = format!("{SF}/sub_area/{}", c.tag);

    // Gateway edges against upstream's interior_graph.
    let ig = Table::read(&format!("{base}/interior_graph.csv"));
    let a: Vec<i64> = sa
        .gateways()
        .iter()
        .flat_map(|e| {
            [
                e.link_id,
                i64::from(e.direction),
                g.edges.a_node[e.edge],
                g.edges.b_node[e.edge],
            ]
        })
        .collect();
    let e: Vec<i64> = (0..ig.len())
        .flat_map(|i| {
            [
                ig.i64("link_id")[i],
                ig.i64("direction")[i],
                ig.i64("a_node")[i],
                ig.i64("b_node")[i],
            ]
        })
        .collect();
    let n = sa.gateways().len();
    check(
        SOURCE,
        "Sub-area gateway edges",
        &case,
        &compare_exact(&a, &e),
        &format!("{n} gateway edges in upstream's order: link, direction, A and B node index"),
    );

    // Every set's OD matrix: singles, then ordered pairs in permutations order.
    let t = Table::read(&format!("{base}/sl_od.csv"));
    let (si, o, d, v) = (
        t.i64("set_index"),
        t.i64("origin_index"),
        t.i64("destination_index"),
        t.f64("value"),
    );
    let expected: BTreeMap<(usize, usize, usize), f64> = (0..t.len())
        .map(|i| ((si[i] as usize, o[i] as usize, d[i] as usize), v[i]))
        .collect();
    let mut actual: BTreeMap<(usize, usize, usize), f64> = BTreeMap::new();
    for (k, m) in run.single.iter().enumerate() {
        for (&(oi, di), &val) in m {
            actual.insert((k, oi, di), val);
        }
    }
    for (&(k1, k2), m) in &run.pairs {
        let k = n + k1 * (n - 1) + if k2 > k1 { k2 - 1 } else { k2 };
        for (&(oi, di), &val) in m {
            actual.insert((k, oi, di), val);
        }
    }
    let ka: Vec<_> = actual.keys().collect();
    let ke: Vec<_> = expected.keys().collect();
    check(
        SOURCE,
        "Sub-area select-link OD entries",
        &case,
        &compare_exact(&ka, &ke),
        &format!(
            "Non-zero entries of the {} sets ({n} gateway edges and their ordered pairs): {} entries",
            n * n,
            ke.len()
        ),
    );
    let (va, ve): (Vec<f64>, Vec<f64>) = expected
        .iter()
        .map(|(k, &x)| (actual.get(k).copied().unwrap_or(f64::NAN), x))
        .unzip();
    check_parts(
        "Sub-area select-link OD values",
        &case,
        &[("sl_od".into(), va, ve)],
        tolerances::ROUTE_CHOICE_SL,
        "Each set's OD matrix with duplicates summed",
    );

    // post_process, both ways.
    for keep in [false, true] {
        let rows = sa.post_process(&g, &run, &dem, keep);
        let t = Table::read(&format!("{base}/demand_keep_{keep}.csv"));
        let key = |o: i64, d: i64, orig: Option<(i64, i64)>| match orig {
            Some((x, y)) => format!("{o} {d} {x} {y}"),
            None => format!("{o} {d}"),
        };
        let ka: Vec<String> = rows
            .iter()
            .map(|r| key(r.origin, r.destination, r.original))
            .collect();
        let (eo, ed) = (t.i64("origin"), t.i64("destination"));
        let ke: Vec<String> = (0..t.len())
            .map(|i| {
                let orig = keep.then(|| {
                    (
                        t.i64("original_origin")[i],
                        t.i64("original_destination")[i],
                    )
                });
                key(eo[i], ed[i], orig)
            })
            .collect();
        let count = |f: SubAreaFlow| rows.iter().filter(|r| r.flow == f).count();
        let kept = if keep {
            "with keep_original_ods"
        } else {
            "without keep_original_ods"
        };
        let case_k = format!("{case}, {kept}");
        let cmp = compare_exact(&ka, &ke);
        if !cmp.passed() {
            let first = (0..ka.len().min(ke.len())).find(|&i| ka[i] != ke[i]);
            eprintln!(
                "{} rows here, {} upstream; first differing row {first:?}",
                ka.len(),
                ke.len()
            );
        }
        check(
            SOURCE,
            "Sub-area demand matrix rows",
            &case_k,
            &cmp,
            &format!(
                "{} rows in upstream's sorted order: {} entered, {} exited, {} through, {} interior",
                ke.len(),
                count(SubAreaFlow::Entered),
                count(SubAreaFlow::Exited),
                count(SubAreaFlow::Through),
                count(SubAreaFlow::Interior)
            ),
        );
        assert_eq!(tolerances::SUB_AREA_KEYS, tm_parity::Tolerance::EXACT);
        let va: Vec<f64> = rows.iter().map(|r| r.demand).collect();
        check_parts(
            "Sub-area demand matrix values",
            &case_k,
            &[("demand".into(), va, t.f64("demand"))],
            tolerances::SUB_AREA_DEMAND,
            "Demand of each row, rows with equal keys in the order entered, exited, through, interior",
        );
    }
}

#[test]
fn sub_area_with_link_penalisation() {
    run_parity(&CASES[0]);
}

#[test]
fn sub_area_with_bfsle() {
    run_parity(&CASES[1]);
}

/// The direct computation in `SubArea::run` equals the general select-link
/// path over the sets `SubArea::select_link_sets` lists, bit for bit.
#[test]
fn direct_sets_equal_general_select_link_run() {
    let g = graph();
    let sa = downtown(&g);
    let dem = demand("lp");
    let s = spec("lp");
    let run = sa.run(&g, &s, &dem).expect("runs");
    let sets = sa.select_link_sets();
    let n = sa.gateways().len();
    assert_eq!(sets.len(), n * n);
    let general = route_choice_select_links(&g, &s, &dem, &sets, false).expect("runs");
    let mut compared = 0;
    for (k, r) in general.select_links.iter().enumerate() {
        let direct: Vec<((usize, usize), f64)> = if k < n {
            run.single[k].iter().map(|(&key, &v)| (key, v)).collect()
        } else {
            let p = k - n;
            let (k1, j) = (p / (n - 1), p % (n - 1));
            let k2 = if j >= k1 { j + 1 } else { j };
            run.pairs
                .get(&(k1, k2))
                .map(|m| m.iter().map(|(&key, &v)| (key, v)).collect())
                .unwrap_or_default()
        };
        let summed = r.od_summed();
        assert_eq!(summed.len(), direct.len(), "set {}", r.name);
        for (x, y) in summed.iter().zip(&direct) {
            assert_eq!(x.0, y.0, "set {}", r.name);
            assert_eq!(x.1.to_bits(), y.1.to_bits(), "set {}", r.name);
            compared += 1;
        }
    }
    assert!(compared > 1000, "{compared}");
}

//! Independent ordered-method tests. Legacy fixtures and code are untouched.
use std::collections::BTreeMap;
use tm_net::geometry::Point;

use tm_net::sub_area::ordered::{
    Balance, Endpoint, Extraction, Gate, Issue, Location, OrderedSubArea, Side, Trace,
};
use tm_net::{
    ChoiceSetMethod, Contraction, Graph, GraphOptions, Network, OdRoutes, Route, RouteChoiceSpec,
    SubAreaFlow,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_exact, compare_f64, compare_f64_bitwise, tolerances};

fn graph_from_rows(rows: &[(i64, i64, i64, f64)], centroids: &[i64]) -> Graph {
    let n = rows.len();
    let network = Network::from_columns(
        rows.iter().map(|r| r.0).collect(),
        rows.iter().map(|r| r.1).collect(),
        rows.iter().map(|r| r.2).collect(),
        vec![0; n],
        vec!["c".into(); n],
        vec![("cost".into(), rows.iter().map(|r| r.3).collect())],
    )
    .unwrap();
    Graph::build(
        &network.for_mode("c"),
        centroids,
        GraphOptions {
            remove_dead_ends: false,
            block_centroid_flows: false,
            contraction: Contraction::Skip,
        },
    )
    .unwrap()
}

type Inputs = (Graph, Vec<(i64, Location)>, Vec<(i64, Trace)>);

fn hand_inputs() -> Inputs {
    use Location::{Boundary as B, Exterior as O, Interior as I};
    let rows = [
        (1, 10, 20, 1.0),
        (2, 20, 30, 1.1),
        (3, 30, 40, 1.2),
        (4, 40, 50, 1.3),
        (5, 50, 60, 1.4),
        (6, 30, 40, 3.1),
        (7, 10, 60, 6.4),
        (8, 20, 50, 5.0),
        (9, 10, 70, 2.1),
        (10, 70, 60, 2.2),
    ];
    let nodes = vec![
        (10, O),
        (20, B),
        (30, I),
        (40, I),
        (50, B),
        (60, O),
        (70, O),
    ];
    let graph = graph_from_rows(&rows, &[60, 30, 10, 50, 20, 70, 40]);
    let mut traces = Vec::new();
    for (id, sides) in [
        (1, "O"),
        (2, "I"),
        (3, "I"),
        (4, "I"),
        (5, "O"),
        (6, "IOI"),
        (7, "OIO"),
        (9, "O"),
        (10, "O"),
    ] {
        let sides: Vec<Side> = sides
            .chars()
            .map(|s| {
                if s == 'I' {
                    Side::Interior
                } else {
                    Side::Exterior
                }
            })
            .collect();
        traces.push((id, Trace::Known(sides.clone())));
        traces.push((-id, Trace::Known(sides.into_iter().rev().collect())));
    }
    for id in [8, -8] {
        traces.push((
            id,
            Trace::Unrepresented("positive-length boundary overlap".into()),
        ));
    }
    (graph, nodes, traces)
}

fn hand() -> OrderedSubArea {
    let (g, nodes, traces) = hand_inputs();
    OrderedSubArea::new(&g, &nodes, &traces).unwrap()
}

fn route(links: &[i64], probability: f64) -> Route {
    Route {
        compact_links: vec![],
        links: links.to_vec(),
        cost: 1.0,
        mask: true,
        path_overlap: 1.0,
        probability,
    }
}

fn od(o: i64, d: i64, q: f64, links: &[i64]) -> OdRoutes {
    OdRoutes {
        origin: o,
        destination: d,
        demand: q,
        routes: vec![route(links, 1.0)],
    }
}

fn endpoint(e: &Endpoint) -> String {
    match e {
        Endpoint::Node(n) => format!("n:{n}"),
        Endpoint::Gate(Gate::BoundaryNode(n)) => format!("b:{n}"),
        Endpoint::Gate(Gate::Edge {
            signed_link,
            crossing,
        }) => format!("e:{signed_link}:{crossing}"),
    }
}

fn keys(out: &Extraction) -> Vec<(String, String, SubAreaFlow)> {
    out.visits
        .iter()
        .map(|v| (endpoint(&v.origin), endpoint(&v.destination), v.flow))
        .collect()
}

fn expected(rows: &[(&str, &str, SubAreaFlow)]) -> Vec<(String, String, SubAreaFlow)> {
    rows.iter()
        .map(|&(a, b, f)| (a.into(), b.into(), f))
        .collect()
}

fn conserved(b: &Balance) {
    let accounted = b.represented + b.outside + b.unresolved + b.unassigned + b.roundoff;
    assert!(
        (accounted - b.input).abs() <= 1e-12 * b.input.max(1.0),
        "{b:?}"
    );
}

#[test]
fn hand_cases_cover_order_boundary_endpoints_and_reentry() {
    use SubAreaFlow::{Entered, Exited, Interior, Through};
    let cases = [
        (
            od(10, 60, 8.0, &[1, 2, 3, 4, 5]),
            expected(&[("b:20", "b:50", Through)]),
        ),
        (
            od(60, 10, 8.0, &[-5, -4, -3, -2, -1]),
            expected(&[("b:50", "b:20", Through)]),
        ),
        (
            od(10, 40, 8.0, &[1, 2, 3]),
            expected(&[("b:20", "n:40", Entered)]),
        ),
        (
            od(30, 60, 8.0, &[3, 4, 5]),
            expected(&[("n:30", "b:50", Exited)]),
        ),
        (
            od(30, 40, 8.0, &[3]),
            expected(&[("n:30", "n:40", Interior)]),
        ),
        // The same interior OD via a different edge leaves and returns.
        (
            od(30, 40, 8.0, &[6]),
            expected(&[("n:30", "e:6:0", Exited), ("e:6:1", "n:40", Entered)]),
        ),
        (
            od(10, 60, 8.0, &[7]),
            expected(&[("e:7:0", "e:7:1", Through)]),
        ),
        (
            od(60, 10, 8.0, &[-7]),
            expected(&[("e:-7:0", "e:-7:1", Through)]),
        ),
        // Touching a boundary node from outside does not enter.
        (od(10, 10, 8.0, &[1, -1]), vec![]),
        (
            od(30, 30, 8.0, &[-2, 2]),
            expected(&[("n:30", "n:30", Interior)]),
        ),
        // Boundary OD endpoints count only if adjoining travel is interior.
        (
            od(20, 40, 8.0, &[2, 3]),
            expected(&[("n:20", "n:40", Interior)]),
        ),
        (
            od(30, 50, 8.0, &[3, 4]),
            expected(&[("n:30", "n:50", Interior)]),
        ),
        (od(20, 60, 8.0, &[-1, 9, 10]), vec![]),
        // Original OD membership does not override the order of visits.
        (
            od(10, 40, 8.0, &[1, 2, 3, 4, 5, -5, -4]),
            expected(&[("b:20", "b:50", Through), ("b:50", "n:40", Entered)]),
        ),
        (
            od(30, 10, 8.0, &[3, 4, 5, -5, -4, -3, -2, -1]),
            expected(&[("n:30", "b:50", Exited), ("b:50", "b:20", Through)]),
        ),
        // Each occurrence counts, including repeated use of the same gate.
        (
            od(
                10,
                60,
                8.0,
                &[1, 2, 3, 4, 5, -5, -4, -3, -2, -1, 1, 2, 3, 4, 5],
            ),
            expected(&[
                ("b:20", "b:50", Through),
                ("b:50", "b:20", Through),
                ("b:20", "b:50", Through),
            ]),
        ),
        (
            od(10, 60, 8.0, &[1, 2, 3, 4, 5, -10, -9, 1, 2, 3, 4, 5]),
            expected(&[("b:20", "b:50", Through), ("b:20", "b:50", Through)]),
        ),
    ];
    for (input, want) in cases {
        let out = hand().extract(std::slice::from_ref(&input)).unwrap();
        assert_eq!(keys(&out), want, "{input:?}");
        assert!(out.diagnostics.is_empty(), "{out:?}");
        assert_eq!(
            out.balances[0].represented,
            if want.is_empty() { 0.0 } else { 8.0 }
        );
        assert_eq!(out.balances[0].visit_demand, 8.0 * want.len() as f64);
        for (vi, v) in out.visits.iter().enumerate() {
            assert_eq!(v.visit_index, vi);
            assert_eq!(v.original, (input.origin, input.destination));
            assert_eq!(v.demand, 8.0);
        }
        conserved(&out.balances[0]);
    }
}

#[test]
fn stationary_duplicate_od_and_fractional_loads_conserve_original_units() {
    let mut a = od(10, 60, 12.5, &[1, 2, 3, 4, 5]);
    a.routes[0].probability = 0.25;
    a.routes.push(route(&[9, 10], 0.5));
    let mut stationary = od(30, 30, 7.0, &[]);
    stationary.routes.clear();
    let mut boundary = od(20, 20, 3.0, &[]);
    boundary.routes.clear();
    let out = hand()
        .extract(&[a.clone(), a, stationary, boundary])
        .unwrap();
    assert_eq!(out.visits.len(), 3);
    assert_eq!(out.visits[0].od_index, 0);
    assert_eq!(out.visits[1].od_index, 1);
    assert_eq!(out.visits[2].route_index, None);
    assert_eq!(out.balances[0].represented, 3.125);
    assert_eq!(out.balances[0].outside, 6.25);
    assert_eq!(out.balances[0].unassigned, 3.125);
    assert_eq!(out.balances[2].represented, 7.0);
    assert_eq!(out.balances[3].outside, 3.0);
    assert_eq!(out.diagnostics.len(), 2);
    assert!(
        out.diagnostics
            .iter()
            .all(|d| d.issue == Issue::MissingProbability)
    );
    for b in &out.balances {
        conserved(b);
    }
}

#[test]
fn matrix_sums_visits_with_optional_original_ids_without_merging_flows() {
    let out = hand()
        .extract(&[
            od(10, 60, 3.25, &[1, 2, 3, 4, 5, -10, -9, 1, 2, 3, 4, 5]),
            od(70, 60, 2.5, &[-9, 1, 2, 3, 4, 5]),
        ])
        .unwrap();
    let matrix = out.demand_matrix(false).unwrap();
    assert_eq!(matrix.len(), 1);
    assert_eq!(matrix[0].demand, 9.0);
    assert_eq!(matrix[0].original, None);
    assert_eq!(matrix[0].flow, SubAreaFlow::Through);
    let matrix = out.demand_matrix(true).unwrap();
    assert_eq!(matrix.len(), 2);
    assert_eq!(matrix[0].original, Some((10, 60)));
    assert_eq!(matrix[0].demand, 6.5);
    assert_eq!(matrix[1].original, Some((70, 60)));
    assert_eq!(matrix[1].demand, 2.5);
    for b in &out.balances {
        conserved(b);
    }
}

#[test]
fn malformed_or_unrepresented_routes_reject_the_whole_route_load() {
    let mut unreachable = od(10, 60, 9.0, &[]);
    unreachable.routes.clear();
    let cases = [
        unreachable,
        od(10, 60, 9.0, &[]),
        od(10, 60, 9.0, &[999]),
        od(10, 60, 9.0, &[1, 3, 5]),
        od(10, 60, 9.0, &[1, 2]),
        // A valid first visit must be discarded if the later trace is absent.
        od(10, 10, 9.0, &[7, -5, -8, -1]),
        od(999, 60, 9.0, &[7]),
    ];
    for input in cases {
        let out = hand().extract(&[input]).unwrap();
        assert!(out.visits.is_empty());
        assert_eq!(out.diagnostics.len(), 1);
        assert_eq!(out.balances[0].unresolved, 9.0);
        conserved(&out.balances[0]);
    }
    let (g, nodes, mut traces) = hand_inputs();
    traces.retain(|&(id, _)| id != 5);
    let out = OrderedSubArea::new(&g, &nodes, &traces)
        .unwrap()
        .extract(&[od(10, 60, 9.0, &[1, 2, 3, 4, 5])])
        .unwrap();
    assert!(matches!(
        &out.diagnostics[0].issue,
        Issue::UnrepresentedLink { signed_link: 5, .. }
    ));
    assert!(out.visits.is_empty());
    for invalid in [
        vec![],
        vec![Side::Exterior],
        vec![Side::Interior, Side::Interior],
    ] {
        let mut bad = traces.clone();
        bad.retain(|&(id, _)| id != 3);
        bad.push((3, Trace::Known(invalid)));
        let out = OrderedSubArea::new(&g, &nodes, &bad)
            .unwrap()
            .extract(&[od(30, 40, 9.0, &[3])])
            .unwrap();
        assert_eq!(out.diagnostics[0].issue, Issue::AmbiguousTrace(3));
        assert!(out.visits.is_empty());
        conserved(&out.balances[0]);
    }
}

#[test]
fn invalid_probabilities_and_demands_are_not_normalized_or_loaded() {
    for p in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
        let mut a = od(10, 60, 5.0, &[7]);
        a.routes[0].probability = p;
        let out = hand().extract(&[a]).unwrap();
        assert!(out.visits.is_empty());
        assert_eq!(out.diagnostics[0].issue, Issue::InvalidProbabilities);
        conserved(&out.balances[0]);
    }
    let mut a = od(10, 60, 5.0, &[7]);
    a.routes[0].mask = false;
    let out = hand().extract(&[a]).unwrap();
    assert_eq!(out.diagnostics[0].issue, Issue::InvalidProbabilities);
    let mut a = od(10, 60, 5.0, &[7]);
    a.routes.push(route(&[1, 2, 3, 4, 5], 0.5));
    assert_eq!(
        hand().extract(&[a]).unwrap().diagnostics[0].issue,
        Issue::InvalidProbabilities
    );
    for q in [f64::NAN, f64::INFINITY, -1.0] {
        assert!(hand().extract(&[od(10, 60, q, &[7])]).is_err());
    }
    let mut masked = od(10, 60, 5.0, &[999]);
    masked.routes[0].mask = false;
    masked.routes[0].probability = 0.0;
    let out = hand().extract(&[masked]).unwrap();
    assert_eq!(out.balances[0].unassigned, 5.0);
    assert_eq!(out.diagnostics[0].issue, Issue::MissingProbability);
    assert!(out.visits.is_empty());
}

#[test]
fn zero_demand_roundoff_and_overflow_are_explicit() {
    let out = hand().extract(&[od(10, 60, 0.0, &[7])]).unwrap();
    assert!(out.visits.is_empty());
    assert_eq!(out.balances[0], Balance::default());
    // A one-ULP excess is allowed as arithmetic roundoff and never rescaled.
    let mut a = od(10, 60, 10.0, &[7]);
    a.routes[0].probability = 0.5;
    a.routes.push(route(&[1, 2, 3, 4, 5], 0.5000000000000002));
    let out = hand().extract(&[a]).unwrap();
    assert!(out.balances[0].roundoff < 0.0);
    assert_eq!(out.balances[0].unassigned, 0.0);
    assert_eq!(out.visits[1].demand, 10.0 * 0.5000000000000002);
    conserved(&out.balances[0]);
    assert!(
        hand()
            .extract(&[od(
                10,
                60,
                f64::MAX,
                &[1, 2, 3, 4, 5, -10, -9, 1, 2, 3, 4, 5]
            )])
            .is_err()
    );
}

#[test]
fn setup_rejects_unknown_duplicates_and_missing_node_classifications() {
    let (g, nodes, traces) = hand_inputs();
    let mut bad = nodes.clone();
    bad.push(nodes[0]);
    assert!(OrderedSubArea::new(&g, &bad, &traces).is_err());
    assert!(OrderedSubArea::new(&g, &nodes[1..], &traces).is_err());
    let mut bad = nodes.clone();
    bad[0].0 = 999;
    assert!(OrderedSubArea::new(&g, &bad, &traces).is_err());
    let mut bad = traces.clone();
    bad.push(traces[0].clone());
    assert!(OrderedSubArea::new(&g, &nodes, &bad).is_err());
    assert!(OrderedSubArea::new(&g, &nodes, &[(999, Trace::Known(vec![Side::Exterior]))]).is_err());
    let mut spec = RouteChoiceSpec::new(ChoiceSetMethod::Bfsle);
    spec.cost_field = "cost".into();
    spec.max_depth = 1;
    assert!(hand().run(&g, &spec, &[(10, 60, -1.0)]).is_err());
    let other = graph_from_rows(&[(1, 10, 60, 1.0)], &[60, 10]);
    assert!(hand().run(&other, &spec, &[(10, 60, 1.0)]).is_err());
}

fn single_geometry(
    line: &[Point],
    rings: &[Vec<Point>],
) -> Result<OrderedSubArea, tm_net::sub_area::ordered::OrderedError> {
    let g = graph_from_rows(&[(7, 101, 909, 1.0)], &[909, 101]);
    OrderedSubArea::from_polygon(
        &g,
        &[(7, line.to_vec())],
        &[(101, line[0]), (909, *line.last().unwrap())],
        rings,
    )
}

#[test]
fn native_polygon_hand_cases_include_holes_vertices_touches_and_reversed_rings() {
    use SubAreaFlow::{Interior, Through};
    let outer = vec![(0.0, -2.0), (4.0, -2.0), (4.0, 2.0), (0.0, 2.0)];
    let hole = vec![(1.0, -1.0), (3.0, -1.0), (3.0, 1.0), (1.0, 1.0)];
    let line = [(-1.0, 0.0), (5.0, 0.0)];
    let area = single_geometry(&line, &[outer.clone(), hole.clone()]).unwrap();
    let out = area.extract(&[od(101, 909, 4.0, &[7])]).unwrap();
    assert_eq!(
        keys(&out),
        expected(&[("e:7:0", "e:7:1", Through), ("e:7:2", "e:7:3", Through)])
    );
    assert_eq!(out.balances[0].represented, 4.0);
    assert_eq!(out.balances[0].visit_demand, 8.0);
    conserved(&out.balances[0]);
    let reverse = area.extract(&[od(909, 101, 4.0, &[-7])]).unwrap();
    assert_eq!(
        keys(&reverse),
        expected(&[("e:-7:0", "e:-7:1", Through), ("e:-7:2", "e:-7:3", Through)])
    );
    let mut reversed = vec![outer.clone(), hole];
    for r in &mut reversed {
        r.reverse();
        r.push(r[0]);
    }
    assert_eq!(single_geometry(&line, &reversed).unwrap(), area);
    let square = vec![(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)];
    for line in [
        vec![(-1.0, -1.0), (5.0, 5.0)],
        vec![(-1.0, -1.0), (0.0, 0.0), (5.0, 5.0)],
    ] {
        let out = single_geometry(&line, std::slice::from_ref(&square))
            .unwrap()
            .extract(&[od(101, 909, 4.0, &[7])])
            .unwrap();
        assert_eq!(keys(&out), expected(&[("e:7:0", "e:7:1", Through)]));
    }
    let out = single_geometry(&[(-1.0, 1.0), (1.0, -1.0)], std::slice::from_ref(&square))
        .unwrap()
        .extract(&[od(101, 909, 4.0, &[7])])
        .unwrap();
    assert!(
        out.visits.is_empty(),
        "corner tangency is not an interior visit"
    );
    let out = single_geometry(&[(0.0, 1.0), (4.0, 1.0)], &[square])
        .unwrap()
        .extract(&[od(101, 909, 4.0, &[7])])
        .unwrap();
    assert_eq!(keys(&out), expected(&[("n:101", "n:909", Interior)]));
    // Touch the bottom tip of a diamond hole without entering it.
    let diamond = vec![(2.0, 0.0), (3.0, 1.0), (2.0, 1.5), (1.0, 1.0)];
    let out = single_geometry(&line, &[outer, diamond])
        .unwrap()
        .extract(&[od(101, 909, 4.0, &[7])])
        .unwrap();
    assert_eq!(keys(&out), expected(&[("e:7:0", "e:7:1", Through)]));
}

#[test]
fn native_polygon_rejects_boundary_overlap_invalid_rings_and_unresolved_inputs() {
    use tm_net::sub_area::ordered::OrderedError;
    let square = vec![(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)];
    let line = [(-1.0, 2.0), (5.0, 2.0)];
    for invalid in [
        vec![],
        vec![vec![]],
        vec![vec![(0.0, 0.0), (1.0, 0.0), (2.0, 0.0)]],
        vec![vec![(0.0, 0.0), (4.0, 4.0), (0.0, 4.0), (4.0, 0.0)]],
        vec![square.clone(), vec![(6.0, 1.0), (7.0, 1.0), (7.0, 2.0)]],
        vec![square.clone(), vec![(0.0, 1.0), (1.0, 1.0), (1.0, 2.0)]],
        vec![
            square.clone(),
            vec![(1.0, 1.0), (3.0, 1.0), (3.0, 3.0), (1.0, 3.0)],
            vec![(1.5, 1.5), (2.0, 1.5), (2.0, 2.0)],
        ],
    ] {
        assert!(matches!(
            single_geometry(&line, &invalid),
            Err(OrderedError::Geometry { .. })
        ));
    }
    let err =
        single_geometry(&[(-1.0, 0.0), (5.0, 0.0)], std::slice::from_ref(&square)).unwrap_err();
    assert!(
        matches!(err,OrderedError::Geometry {link_id:Some(7),reason} if reason.contains("boundary overlap"))
    );
    let thin = f64::from_bits(1.0f64.to_bits() + 1);
    let narrow_hole = vec![(1.0, 1.0), (thin, 1.0), (thin, 3.0), (1.0, 3.0)];
    assert!(
        matches!(single_geometry(&line,&[square.clone(),narrow_hole]),
        Err(OrderedError::Geometry {link_id:Some(7),reason}) if reason.contains("precision"))
    );
    // The exact route enters at (0,0) and exits at (3,1). Its computed
    // midpoint rounds outside this narrow diamond. Reject the unresolved
    // interval instead of silently discarding a real positive-length visit.
    let diamond = vec![
        (0.0, 0.0),
        (1.5, 0.5 + 1e-15),
        (3.0, 1.0),
        (1.5, 0.5 - 1e-15),
    ];
    assert!(
        matches!(single_geometry(&[(-63.0,-21.0),(48.0,16.0)],&[diamond]),
        Err(OrderedError::Geometry {link_id:Some(7),reason}) if reason.contains("precision"))
    );
    for invalid in [
        vec![(f64::NAN, 2.0), (5.0, 2.0)],
        vec![(0.0, 2.0), (0.0, 2.0)],
        vec![(1e101, 2.0), (5.0, 2.0)],
        vec![(1e-120, 2.0), (5.0, 2.0)],
    ] {
        assert!(single_geometry(&invalid, std::slice::from_ref(&square)).is_err());
    }
    let g = graph_from_rows(&[(7, 101, 909, 1.0)], &[909, 101]);
    let nodes = [(101, line[0]), (909, line[1])];
    assert!(
        OrderedSubArea::from_polygon(
            &g,
            &[(7, vec![(0.0, 2.0), (5.0, 2.0)])],
            &nodes,
            std::slice::from_ref(&square)
        )
        .is_err()
    );
    assert!(
        OrderedSubArea::from_polygon(
            &g,
            &[(7, line.to_vec()), (7, line.to_vec())],
            &nodes,
            std::slice::from_ref(&square)
        )
        .is_err()
    );
    assert!(
        OrderedSubArea::from_polygon(
            &g,
            &[(8, line.to_vec())],
            &nodes,
            std::slice::from_ref(&square)
        )
        .is_err()
    );
    let no_geometry = OrderedSubArea::from_polygon(&g, &[], &nodes, &[square])
        .unwrap()
        .extract(&[od(101, 909, 4.0, &[7])])
        .unwrap();
    assert!(matches!(
        no_geometry.diagnostics[0].issue,
        Issue::UnrepresentedLink { signed_link: 7, .. }
    ));
    assert_eq!(no_geometry.balances[0].unresolved, 4.0);
}

fn fixture_case(case: &str) -> (Graph, OrderedSubArea, Vec<OdRoutes>) {
    let base = if case.is_empty() {
        "ordered_subarea".into()
    } else {
        format!("ordered_subarea/{case}")
    };
    let links = Table::read(&format!("{base}/links.csv"));
    let rows = (0..links.len())
        .map(|i| {
            (
                links.i64("link_id")[i],
                links.i64("a_node")[i],
                links.i64("b_node")[i],
                links.f64("cost")[i],
            )
        })
        .collect::<Vec<_>>();
    let g = graph_from_rows(
        &rows,
        &Table::read(&format!("{base}/centroids.csv")).i64("node_id"),
    );
    let nodes = Table::read(&format!("{base}/nodes.csv"));
    let locations = nodes
        .i64("node_id")
        .into_iter()
        .zip(nodes.text("location").iter().map(|s| match s.as_str() {
            "I" => Location::Interior,
            "O" => Location::Exterior,
            "B" => Location::Boundary,
            _ => panic!("bad location"),
        }))
        .collect::<Vec<_>>();
    let traces_table = Table::read(&format!("{base}/traces.csv"));
    let traces = &traces_table;
    let traces = traces
        .i64("signed_link")
        .into_iter()
        .zip(traces.text("sides").iter().map(|s| {
            Trace::Known(
                s.split_whitespace()
                    .map(|p| match p {
                        "I" => Side::Interior,
                        "O" => Side::Exterior,
                        _ => panic!("bad side"),
                    })
                    .collect(),
            )
        }))
        .collect::<Vec<_>>();
    let explicit = OrderedSubArea::new(&g, &locations, &traces).unwrap();
    let parse = |s: &str| -> Vec<Point> {
        s.split(';')
            .map(|p| {
                let (x, y) = p.split_once(',').unwrap();
                (x.parse().unwrap(), y.parse().unwrap())
            })
            .collect()
    };
    let geometries = (0..traces_table.len())
        .filter(|&i| traces_table.i64("signed_link")[i] > 0)
        .map(|i| {
            (
                traces_table.i64("signed_link")[i],
                parse(&traces_table.text("coords")[i]),
            )
        })
        .collect::<Vec<_>>();
    let coords = (0..nodes.len())
        .map(|i| {
            (
                nodes.i64("node_id")[i],
                (nodes.f64("x")[i], nodes.f64("y")[i]),
            )
        })
        .collect::<Vec<_>>();
    let rings = Table::read(&format!("{base}/polygon.csv"))
        .text("coords")
        .iter()
        .map(|s| parse(s))
        .collect::<Vec<_>>();
    let area = OrderedSubArea::from_polygon(&g, &geometries, &coords, &rings).unwrap();
    assert_eq!(
        area, explicit,
        "native polygon traces differ from Shapely midpoint/cut traces: {case}"
    );
    let t = Table::read(&format!("{base}/ods.csv"));
    let mut ods = (0..t.len())
        .map(|i| OdRoutes {
            origin: t.i64("origin")[i],
            destination: t.i64("destination")[i],
            demand: t.f64("demand")[i],
            routes: vec![],
        })
        .collect::<Vec<_>>();
    let t = Table::read(&format!("{base}/routes.csv"));
    for i in 0..t.len() {
        let oi = t.i64("od_index")[i] as usize;
        assert_eq!(t.i64("route_index")[i] as usize, ods[oi].routes.len());
        assert_eq!(
            (t.i64("origin")[i], t.i64("destination")[i]),
            (ods[oi].origin, ods[oi].destination)
        );
        ods[oi].routes.push(Route {
            links: t.text("links")[i]
                .split_whitespace()
                .map(|s| s.parse().unwrap())
                .collect(),
            compact_links: vec![],
            cost: t.f64("cost")[i],
            mask: t.i64("mask")[i] != 0,
            path_overlap: t.f64("path_overlap")[i],
            probability: t.f64("probability")[i],
        });
    }
    (g, area, ods)
}

fn fixture() -> (Graph, OrderedSubArea, Vec<OdRoutes>) {
    fixture_case("")
}

fn visit_key(oi: usize, ri: Option<usize>, vi: usize, a: &str, b: &str, flow: &str) -> String {
    format!("{oi}|{}|{vi}|{a}|{b}|{flow}", ri.map_or(-1, |r| r as i64))
}

#[test]
fn actual_upstream_routes_match_independent_geometric_reconstruction() {
    reconstruction_parity("");
}

#[test]
fn native_holes_and_tangencies_match_independent_geometric_reconstruction() {
    for case in ["hole", "tangent"] {
        reconstruction_parity(case);
    }
}

fn reconstruction_parity(case: &str) {
    let (_, area, ods) = fixture_case(case);
    let out = area.extract(&ods).unwrap();
    let mut actual = BTreeMap::new();
    for v in &out.visits {
        assert_eq!(
            v.original,
            (ods[v.od_index].origin, ods[v.od_index].destination)
        );
        let k = visit_key(
            v.od_index,
            v.route_index,
            v.visit_index,
            &endpoint(&v.origin),
            &endpoint(&v.destination),
            &format!("{:?}", v.flow),
        );
        assert!(actual.insert(k, v.demand).is_none());
    }
    let path = if case.is_empty() {
        "ordered_subarea/visits.csv".into()
    } else {
        format!("ordered_subarea/{case}/visits.csv")
    };
    let t = Table::read(&path);
    let mut expected = BTreeMap::new();
    for i in 0..t.len() {
        let ri = t.i64("route_index")[i];
        let k = visit_key(
            t.i64("od_index")[i] as usize,
            if ri < 0 { None } else { Some(ri as usize) },
            t.i64("visit_index")[i] as usize,
            &t.text("origin")[i],
            &t.text("destination")[i],
            &t.text("flow")[i],
        );
        assert!(expected.insert(k, t.f64("demand")[i]).is_none());
    }
    assert!(!actual.is_empty());
    check(
        "Independent Shapely route clipping",
        "Ordered subarea visits",
        &format!("Actual upstream routes, {case} visit keys"),
        &compare_exact(
            &actual.keys().collect::<Vec<_>>(),
            &expected.keys().collect::<Vec<_>>(),
        ),
        "Independent correction, not parity with buggy AequilibraE SubAreaAnalysis; positive-length clipped intervals",
    );
    check(
        "Independent Shapely route clipping",
        "Ordered subarea visits",
        &format!("Actual upstream routes, {case} visit demand"),
        &compare_f64(
            &actual.values().copied().collect::<Vec<_>>(),
            &expected.values().copied().collect::<Vec<_>>(),
            tolerances::SUB_AREA_DEMAND,
        ),
        "Unchanged 1e-9 demand tolerance; each visit carries full route load in vehicle trips",
    );
    let mut unresolved = 0;
    for (od, b) in ods.iter().zip(&out.balances) {
        conserved(b);
        if od.origin != od.destination && od.routes.is_empty() {
            unresolved += 1;
            assert_eq!(b.unresolved, od.demand);
        } else {
            assert_eq!(b.unresolved, 0.0);
        }
    }
    assert_eq!(unresolved, 32);
    assert!(
        out.diagnostics
            .iter()
            .all(|d| matches!(d.issue, Issue::Unrouteable | Issue::MissingProbability))
    );
}

#[test]
fn native_route_choice_matches_actual_upstream_on_identical_inputs() {
    let (g, area, ods) = fixture();
    let demand = ods
        .iter()
        .map(|od| (od.origin, od.destination, od.demand))
        .collect::<Vec<_>>();
    let mut spec = RouteChoiceSpec::new(ChoiceSetMethod::Bfsle);
    spec.cost_field = "cost".into();
    spec.max_depth = 2;
    let native = area.run(&g, &spec, &demand).unwrap();
    type RouteKey = (i64, i64, Vec<i64>);
    type RouteMeasures = (f64, f64, bool, f64);
    let routes = |ods: &[OdRoutes]| -> BTreeMap<RouteKey, RouteMeasures> {
        let mut out = BTreeMap::new();
        for od in ods {
            for r in &od.routes {
                assert!(
                    out.insert(
                        (od.origin, od.destination, r.links.clone()),
                        (r.cost, r.path_overlap, r.mask, r.probability)
                    )
                    .is_none()
                );
            }
        }
        out
    };
    let a = routes(&native.route_choice.ods);
    let e = routes(&ods);
    check(
        "AequilibraE 1.7.2",
        "Ordered subarea route inputs",
        "Signed route sets",
        &compare_exact(&a.keys().collect::<Vec<_>>(), &e.keys().collect::<Vec<_>>()),
        "Identical graph, 100 OD rows, scrambled centroids, cost, BFS-LE depth 2, no centroid blocking, one core",
    );
    let exact = |m: &BTreeMap<_, (f64, f64, bool, f64)>| {
        m.values()
            .flat_map(|r| [r.0, r.1, if r.2 { 1.0 } else { 0.0 }])
            .collect::<Vec<_>>()
    };
    check(
        "AequilibraE 1.7.2",
        "Ordered subarea route inputs",
        "Cost overlap mask",
        &compare_f64_bitwise(&exact(&a), &exact(&e)),
        "Existing exact route-choice cost criterion",
    );
    check(
        "AequilibraE 1.7.2",
        "Ordered subarea route inputs",
        "Probabilities",
        &compare_f64(
            &a.values().map(|r| r.3).collect::<Vec<_>>(),
            &e.values().map(|r| r.3).collect::<Vec<_>>(),
            tolerances::ROUTE_CHOICE_PROBABILITY,
        ),
        "Existing 1e-12 relative route-choice probability tolerance; extraction is an independent correction",
    );
    // Route-set enumeration order is upstream-dependent. Match visit keys by
    // signed route contents instead of assuming the route indices coincide.
    let canonical = |out: &Extraction, ods: &[OdRoutes]| {
        let mut map = BTreeMap::new();
        for v in &out.visits {
            let links = v
                .route_index
                .map(|ri| ods[v.od_index].routes[ri].links.clone());
            assert!(
                map.insert(
                    (
                        v.original,
                        links,
                        v.visit_index,
                        endpoint(&v.origin),
                        endpoint(&v.destination),
                        v.flow
                    ),
                    v.demand
                )
                .is_none()
            );
        }
        map
    };
    let a = canonical(&native.extraction, &native.route_choice.ods);
    let e = canonical(&area.extract(&ods).unwrap(), &ods);
    assert_eq!(a.keys().collect::<Vec<_>>(), e.keys().collect::<Vec<_>>());
    assert!(
        compare_f64(
            &a.values().copied().collect::<Vec<_>>(),
            &e.values().copied().collect::<Vec<_>>(),
            tolerances::SUB_AREA_DEMAND
        )
        .passed()
    );
    for b in &native.extraction.balances {
        conserved(b);
    }
}

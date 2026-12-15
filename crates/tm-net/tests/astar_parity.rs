//! Acceptance declared before this port: IDs, reachability, labels and path
//! choices exact; cumulative distance/travel costs within 1e-12 relative.
//! Source: pinned AequilibraE 1.7.2, identical graph inputs and coordinates,
//! `reference/aequilibrae/astar_fixtures.py`. Missing fixtures fail this test.

mod common;

use common::{SOURCE, network_from};
use tm_net::paths::{AStarError, AStarHeuristic};
use tm_net::{Contraction, Graph, GraphError, GraphOptions};
use tm_parity::fixtures::{Table, read_json};
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, compare_f64};

const ROOT: &str = "sioux_falls/astar";
// Inline acceptance for the new port. No tolerance was relaxed.
const ASTAR_IDS: Tolerance = Tolerance::EXACT;
const ASTAR_COSTS: Tolerance = Tolerance::rel(1e-12);

fn load(name: &str, blocked: bool) -> (Graph, Vec<[f64; 2]>) {
    let base = format!("{ROOT}/{name}");
    let centroids = Table::read(&format!("{base}/centroids.csv")).i64("node_id");
    let graph = Graph::build(
        &network_from(&format!("{base}/links.csv")),
        &centroids,
        GraphOptions {
            remove_dead_ends: false,
            block_centroid_flows: blocked,
            contraction: Contraction::Skip,
        },
    )
    .expect("fixture graph");
    let nodes = Table::read(&format!("{base}/nodes.csv"));
    assert_eq!(
        graph.all_nodes,
        nodes.i64("node_id"),
        "coordinate node order"
    );
    let coords = nodes
        .f64("lat")
        .into_iter()
        .zip(nodes.f64("lon"))
        .map(|(lat, lon)| [lat, lon])
        .collect();
    (graph, coords)
}

fn join(values: &[i64]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn astar_matches_pinned_source() {
    let manifest = read_json(&format!("{ROOT}/manifest.json"));
    assert_eq!(manifest["source"], SOURCE);
    assert_eq!(
        manifest["commit"],
        "2fe3537715f9e5ae191112a98915cec620c707a5"
    );
    assert_eq!(ASTAR_IDS, Tolerance::EXACT);
    for name in ["local", "ties", "reopen", "antimeridian"] {
        let base = format!("{ROOT}/{name}");
        let paths = Table::read(&format!("{base}/paths.csv"));
        let labels = Table::read(&format!("{base}/labels.csv"));
        let origins = paths.i64("origin");
        let destinations = paths.i64("destination");
        let blocked = paths.i64("blocked");
        let expected_reachable = paths.i64("reachable");
        let pred = labels.i64("predecessor");
        let conn = labels.i64("connector");
        for blocking in [false, true] {
            let (graph, coordinates) = load(name, blocking);
            let m = graph.num_nodes + 1;
            assert!(!paths.is_empty());
            assert_eq!(labels.len(), paths.len() * m);
            assert_eq!(
                manifest["cases"][name]["queries"].as_u64().unwrap() as usize,
                paths.len()
            );
            for heuristic in ["haversine", "equirectangular"] {
                let (mut ids_a, mut ids_e) = (Vec::new(), Vec::new());
                let (mut paths_a, mut paths_e) = (Vec::new(), Vec::new());
                let (mut costs_a, mut costs_e) = (Vec::new(), Vec::new());
                for k in 0..paths.len() {
                    if blocked[k] != i64::from(blocking) || paths.text("heuristic")[k] != heuristic
                    {
                        continue;
                    }
                    let result = graph
                        .shortest_path_a_star(
                            origins[k],
                            destinations[k],
                            "distance",
                            &coordinates,
                            AStarHeuristic::try_from(heuristic).unwrap(),
                        )
                        .expect("A* route");
                    ids_a.extend(&result.predecessors);
                    ids_a.extend(&result.connectors);
                    ids_a.push(i64::from(result.path.is_some()));
                    ids_e.extend(&pred[k * m..(k + 1) * m]);
                    ids_e.extend(&conn[k * m..(k + 1) * m]);
                    ids_e.push(expected_reachable[k]);
                    let path = result.path;
                    let actual = path
                        .as_ref()
                        .map(|p| {
                            format!(
                                "{}|{}|{}",
                                join(&p.links),
                                join(
                                    &p.directions
                                        .iter()
                                        .map(|&d| i64::from(d))
                                        .collect::<Vec<_>>()
                                ),
                                join(&p.nodes)
                            )
                        })
                        .unwrap_or_else(|| "||".to_owned());
                    paths_a.push(actual);
                    paths_e.push(format!(
                        "{}|{}|{}",
                        paths.text("links")[k],
                        paths.text("directions")[k],
                        paths.text("nodes")[k]
                    ));
                    if let Some(p) = path {
                        costs_a.extend(p.mileposts);
                    }
                    costs_e.extend(
                        paths.text("mileposts")[k]
                            .split(';')
                            .filter(|s| !s.is_empty())
                            .map(|s| s.parse::<f64>().expect("milepost")),
                    );
                }
                assert!(!ids_a.is_empty() && !costs_a.is_empty());
                let case = format!("{name}, {heuristic}, centroid blocking {blocking}");
                check(
                    SOURCE,
                    "A* point-to-point labels",
                    &case,
                    &compare_exact(&ids_a, &ids_e),
                    "Exact predecessors, connectors, sentinel slots, reachability; includes tentative labels at exit",
                );
                check(
                    SOURCE,
                    "A* point-to-point choices",
                    &case,
                    &compare_exact(&paths_a, &paths_e),
                    "Exact path links, directions and node IDs; includes self paths and disconnected pairs",
                );
                check(
                    SOURCE,
                    "A* point-to-point costs",
                    &case,
                    &compare_f64(&costs_a, &costs_e, ASTAR_COSTS),
                    "Every cumulative distance in metres, within 1e-12 relative; no skims",
                );
            }
        }
    }
}

#[test]
fn astar_reopening_and_upstream_limitations() {
    let (graph, coords) = load("reopen", false);
    for heuristic in [AStarHeuristic::Haversine, AStarHeuristic::Equirectangular] {
        let result = graph
            .shortest_path_a_star(10, 40, "distance", &coords, heuristic)
            .unwrap();
        assert_eq!(result.path.as_ref().unwrap().links, [2, 4, 3]);
        assert_eq!(
            *result.path.as_ref().unwrap().mileposts.last().unwrap(),
            10002.0
        );
        assert_eq!(
            result,
            graph
                .shortest_path_a_star(10, 40, "distance", &coords, heuristic)
                .unwrap()
        );
    }
    let (graph, coords) = load("antimeridian", false);
    let hav = graph
        .shortest_path_a_star(10, 40, "distance", &coords, AStarHeuristic::Haversine)
        .unwrap()
        .path
        .unwrap();
    let eq = graph
        .shortest_path_a_star(10, 40, "distance", &coords, AStarHeuristic::Equirectangular)
        .unwrap()
        .path
        .unwrap();
    assert_eq!(hav.links, [1, 2]);
    assert_eq!(eq.links, [3, 4]);
    let tree = graph.shortest_path_tree(10, "distance", &[]).unwrap();
    let dijkstra = graph.path_in_tree(&tree, 40, "distance").unwrap().unwrap();
    assert_eq!(hav.mileposts.last(), dijkstra.mileposts.last());
    assert!(eq.mileposts.last().unwrap() > dijkstra.mileposts.last().unwrap());
    let (graph, coords) = load("local", false);
    assert!(
        graph
            .shortest_path_a_star(10, 200, "distance", &coords, AStarHeuristic::Haversine)
            .unwrap()
            .path
            .is_none()
    );
    assert!(
        graph
            .shortest_path_a_star(10, 10, "distance", &coords, AStarHeuristic::Haversine)
            .unwrap()
            .path
            .is_none()
    );
}

#[test]
fn astar_rejects_invalid_inputs_and_allows_closed_edges() {
    let (graph, coords) = load("local", false);
    let h = AStarHeuristic::default();
    assert_eq!(h, AStarHeuristic::Equirectangular);
    assert_eq!(
        AStarHeuristic::try_from("invalid"),
        Err(AStarError::UnknownHeuristic("invalid".into()))
    );
    assert_eq!(
        graph.shortest_path_a_star(-1, 90, "distance", &coords, h),
        Err(AStarError::Graph(GraphError::UnknownNode(-1)))
    );
    assert_eq!(
        graph.shortest_path_a_star(10, -1, "distance", &coords, h),
        Err(AStarError::Graph(GraphError::UnknownNode(-1)))
    );
    assert_eq!(
        graph.shortest_path_a_star(10, 90, "missing", &coords, h),
        Err(AStarError::Graph(GraphError::UnknownField(
            "missing".into()
        )))
    );
    assert!(matches!(
        graph.shortest_path_a_star(10, 90, "distance", &coords[..1], h),
        Err(AStarError::CoordinateCount { .. })
    ));
    for bad in [
        [f64::NAN, 0.0],
        [0.0, f64::INFINITY],
        [91.0, 0.0],
        [0.0, -181.0],
    ] {
        let mut invalid = coords.clone();
        invalid[0] = bad;
        assert_eq!(
            graph.shortest_path_a_star(10, 90, "distance", &invalid, h),
            Err(AStarError::InvalidCoordinate {
                node_id: graph.all_nodes[0]
            })
        );
    }
    let network = network_from(&format!("{ROOT}/local/links.csv"));
    let distance_column = network.fields.iter().position(|f| f == "distance").unwrap();
    for bad in [f64::NAN, -1.0, f64::NEG_INFINITY] {
        let mut invalid = network.clone();
        invalid.links[0].ab[distance_column] = bad;
        invalid.links[0].ba[distance_column] = bad;
        let g = Graph::build(
            &invalid,
            &graph.centroids,
            GraphOptions {
                remove_dead_ends: false,
                block_centroid_flows: false,
                contraction: Contraction::Skip,
            },
        )
        .unwrap();
        assert!(matches!(
            g.shortest_path_a_star(10, 90, "distance", &coords, h),
            Err(AStarError::InvalidCost { .. })
        ));
    }
    let mut closed = network;
    for link in &mut closed.links {
        link.ab[distance_column] = f64::INFINITY;
        link.ba[distance_column] = f64::INFINITY;
    }
    let g = Graph::build(
        &closed,
        &graph.centroids,
        GraphOptions {
            remove_dead_ends: false,
            block_centroid_flows: false,
            contraction: Contraction::Skip,
        },
    )
    .unwrap();
    assert!(
        g.shortest_path_a_star(10, 90, "distance", &coords, h)
            .unwrap()
            .path
            .is_none()
    );
}

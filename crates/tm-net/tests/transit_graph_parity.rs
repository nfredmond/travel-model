//! Transit graph builder (`TransitGraphBuilder`) and `to_transit_graph`
//! against AequilibraE 1.7.2 on its Coquimbo example, from the fixtures
//! `export_graph_cases` in `reference/aequilibrae/transit_fixtures.py`
//! writes: five builder settings on the example as shipped (`base`) and on a
//! copy with parent stations, a loop line, a single-trip line, and repeated
//! and out-of-order trip times (`stations`), whole day and a morning window.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `TRANSIT_GRAPH_STRUCTURE` (everything but measured times and zone
//! centroids, exact), `TRANSIT_GRAPH_COORDINATES` (zone centroids within
//! 1e-12 relative), `TRANSIT_GRAPH_WALK_TIMES` (connector, walking, and
//! outer-transfer times within 1e-6 + 1e-9 x reference), and
//! `TRANSIT_GRAPH_PREPARED` (the prepared graph, exact).

mod transit_common;

use tm_net::transit::LinkType;
use tm_net::transit::assignment::TransitGraph;
use tm_net::transit::builder::{TransitGraphBuild, TransitGraphBuilder};
use tm_parity::fixtures::{Table, read_json};
use tm_parity::ledger::check;
use tm_parity::{compare_exact, compare_f64, tolerances};
use transit_common::{
    CASES, CQ, SOURCE, case_info, merge, reference_centroids, reference_edges, reference_od,
    tables, zones,
};

fn build(case: &str) -> TransitGraphBuild {
    let info = case_info(case);
    let t = tables(&info.project);
    let z = zones(&info.project);
    TransitGraphBuilder::new(&t, &z, info.options)
        .build()
        .unwrap_or_else(|e| panic!("{case}: {e}"))
}

fn measured(t: LinkType) -> bool {
    matches!(
        t,
        LinkType::AccessConnector
            | LinkType::EgressConnector
            | LinkType::Walking
            | LinkType::OuterTransfer
    )
}

#[test]
fn graph_builder_matches() {
    for case in CASES {
        let g = build(case);
        let dir = format!("{CQ}/cases/{case}");

        // Line segments.
        let ls = Table::read(&format!("{dir}/line_segments.csv"));
        let seg_a: Vec<String> = g
            .line_segments
            .iter()
            .map(|s| {
                format!(
                    "{}|{}|{}|{}|{}",
                    s.pattern_id, s.seq, s.from_stop, s.to_stop, s.line_id
                )
            })
            .collect();
        let (p, sq) = (ls.i64("pattern_id"), ls.i64("seq"));
        let seg_e: Vec<String> = (0..ls.len())
            .map(|i| {
                format!(
                    "{}|{}|{}|{}|{}",
                    p[i],
                    sq[i],
                    ls.text("from_stop")[i],
                    ls.text("to_stop")[i],
                    ls.text("line_id")[i]
                )
            })
            .collect();
        let seg_f = |f: fn(&tm_net::transit::builder::LineSegment) -> f64| -> Vec<f64> {
            g.line_segments.iter().map(f).collect()
        };
        let segments = vec![
            ("segment keys", compare_exact(&seg_a, &seg_e)),
            (
                "segment trav_time",
                compare_f64(
                    &seg_f(|s| s.trav_time),
                    &ls.f64("trav_time"),
                    tolerances::TRANSIT_GRAPH_STRUCTURE,
                ),
            ),
            (
                "segment headway",
                compare_f64(
                    &seg_f(|s| s.headway),
                    &ls.f64("headway"),
                    tolerances::TRANSIT_GRAPH_STRUCTURE,
                ),
            ),
            (
                "segment freq",
                compare_f64(
                    &seg_f(|s| s.freq),
                    &ls.f64("freq"),
                    tolerances::TRANSIT_GRAPH_STRUCTURE,
                ),
            ),
        ];

        // Vertices.
        let vt = Table::read(&format!("{dir}/vertices.csv"));
        let v_a: Vec<String> = g
            .vertices
            .iter()
            .map(|v| {
                format!(
                    "{}|{}|{}|{}|{}|{}",
                    v.node_id,
                    v.node_type.as_str(),
                    v.stop_id,
                    v.line_id,
                    v.line_seg_idx,
                    v.taz_id
                )
            })
            .collect();
        let (nid, seg, taz) = (vt.i64("node_id"), vt.i64("line_seg_idx"), vt.i64("taz_id"));
        let v_e: Vec<String> = (0..vt.len())
            .map(|i| {
                format!(
                    "{}|{}|{}|{}|{}|{}",
                    nid[i],
                    vt.text("node_type")[i],
                    vt.text("stop_id")[i],
                    vt.text("line_id")[i],
                    seg[i],
                    taz[i]
                )
            })
            .collect();
        let (lon_e, lat_e) = (vt.f64("lon"), vt.f64("lat"));
        let n_zone = g.vertices.iter().filter(|v| v.taz_id != -1).count();
        let split = |xs: Vec<f64>| -> (Vec<f64>, Vec<f64>) {
            let (z, s): (Vec<_>, Vec<_>) = xs.iter().enumerate().partition(|(i, _)| *i < n_zone);
            (
                z.into_iter().map(|(_, x)| *x).collect(),
                s.into_iter().map(|(_, x)| *x).collect(),
            )
        };
        let (zlon_a, slon_a) = split(g.vertices.iter().map(|v| v.lon).collect());
        let (zlat_a, slat_a) = split(g.vertices.iter().map(|v| v.lat).collect());
        let (zlon_e, slon_e) = split(lon_e);
        let (zlat_e, slat_e) = split(lat_e);

        // Edges.
        let et = Table::read(&format!("{dir}/edges.csv"));
        let ref_edges = reference_edges(case);
        let key = |e: &tm_net::transit::builder::Edge| {
            format!(
                "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
                e.link_id,
                e.link_type,
                e.line_id,
                e.stop_id,
                e.line_seg_idx,
                e.b_node,
                e.a_node,
                e.o_line_id,
                e.d_line_id,
                e.direction
            )
        };
        let e_a: Vec<String> = g.edges.iter().map(key).collect();
        let e_e: Vec<String> = ref_edges.iter().map(key).collect();
        let (mut t_fixed_a, mut t_fixed_e, mut t_meas_a, mut t_meas_e) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        if g.edges.len() == ref_edges.len() {
            for (a, e) in g.edges.iter().zip(&ref_edges) {
                if measured(e.link_type) {
                    t_meas_a.push(a.trav_time);
                    t_meas_e.push(e.trav_time);
                } else {
                    t_fixed_a.push(a.trav_time);
                    t_fixed_e.push(e.trav_time);
                }
            }
        }
        let freq_a: Vec<f64> = g.edges.iter().map(|e| e.freq).collect();
        let freq_e = et.f64("freq");
        assert_eq!(g.edges.len(), ref_edges.len(), "{case}: edge count differs");

        // Zone-to-node table.
        let od_a: Vec<(i64, i64, i64)> = g
            .od_node_mapping
            .iter()
            .map(|m| (m.taz_id, m.o_node_id, m.d_node_id))
            .collect();
        let od_e: Vec<(i64, i64, i64)> = reference_od(case)
            .iter()
            .map(|m| (m.taz_id, m.o_node_id, m.d_node_id))
            .collect();

        let mut parts = segments;
        parts.extend([
            ("vertex keys", compare_exact(&v_a, &v_e)),
            (
                "stop coordinates (lon)",
                compare_f64(&slon_a, &slon_e, tolerances::TRANSIT_GRAPH_STRUCTURE),
            ),
            (
                "stop coordinates (lat)",
                compare_f64(&slat_a, &slat_e, tolerances::TRANSIT_GRAPH_STRUCTURE),
            ),
            ("edge keys", compare_exact(&e_a, &e_e)),
            (
                "edge freq",
                compare_f64(&freq_a, &freq_e, tolerances::TRANSIT_GRAPH_STRUCTURE),
            ),
            (
                "fixed edge times",
                compare_f64(&t_fixed_a, &t_fixed_e, tolerances::TRANSIT_GRAPH_STRUCTURE),
            ),
            ("zone-to-node table", compare_exact(&od_a, &od_e)),
        ]);
        check(
            SOURCE,
            "Transit graph builder",
            &format!("Coquimbo {case}: segments, vertices, edges"),
            &merge(parts),
            &format!(
                "{} segments, {} vertices, {} edges",
                g.line_segments.len(),
                g.vertices.len(),
                g.edges.len()
            ),
        );
        let mut zlonlat_a = zlon_a;
        zlonlat_a.extend(zlat_a);
        let mut zlonlat_e = zlon_e;
        zlonlat_e.extend(zlat_e);
        check(
            SOURCE,
            "Transit graph builder",
            &format!("Coquimbo {case}: zone centroids"),
            &compare_f64(
                &zlonlat_a,
                &zlonlat_e,
                tolerances::TRANSIT_GRAPH_COORDINATES,
            ),
            "longitude and latitude of each zone vertex, through EPSG:3857 and back",
        );
        check(
            SOURCE,
            "Transit graph builder",
            &format!("Coquimbo {case}: measured times"),
            &compare_f64(&t_meas_a, &t_meas_e, tolerances::TRANSIT_GRAPH_WALK_TIMES),
            "access and egress connectors, walking edges, transfers between stops",
        );
    }
}

#[test]
fn prepared_graph_matches() {
    for case in CASES {
        let dir = format!("{CQ}/cases/{case}");
        let info = case_info(case);
        // Prepared from the reference's own edges, so this row isolates the
        // graph preparation from the builder.
        let tg = TransitGraph::from_edges(
            &reference_edges(case),
            &reference_centroids(case),
            reference_od(case),
            info.options.blocking_centroid_flows,
        )
        .expect("prepared");
        let pt = Table::read(&format!("{dir}/prepared_graph.csv"));
        let j = read_json(&format!("{dir}/prepared_arrays.json"));
        let arr = |k: &str| -> Vec<i64> {
            j[k].as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect()
        };
        let g = &tg.graph;
        let rows = |link: &[i64], a: &[i64], b: &[i64], d: &[i64], id: &[i64], s: &[i64]| {
            (0..link.len())
                .map(|i| format!("{}|{}|{}|{}|{}|{}", link[i], a[i], b[i], d[i], id[i], s[i]))
                .collect::<Vec<String>>()
        };
        let dir_a: Vec<i64> = g.edges.direction.iter().map(|&d| i64::from(d)).collect();
        let r_a = rows(
            &g.edges.link_id,
            &g.edges.a_node,
            &g.edges.b_node,
            &dir_a,
            &g.edges.id,
            &g.edges.supernet_id,
        );
        let r_e = rows(
            &pt.i64("link_id"),
            &pt.i64("a_node"),
            &pt.i64("b_node"),
            &pt.i64("direction"),
            &pt.i64("id"),
            &pt.i64("__supernet_id__"),
        );
        let parts = vec![
            ("graph rows", compare_exact(&r_a, &r_e)),
            (
                "trav_time",
                compare_f64(
                    g.field("trav_time").unwrap(),
                    &pt.f64("trav_time"),
                    tolerances::TRANSIT_GRAPH_PREPARED,
                ),
            ),
            (
                "freq",
                compare_f64(
                    g.field("freq").unwrap(),
                    &pt.f64("freq"),
                    tolerances::TRANSIT_GRAPH_PREPARED,
                ),
            ),
            ("all_nodes", compare_exact(&g.all_nodes, &arr("all_nodes"))),
            (
                "nodes_to_indices",
                compare_exact(&g.nodes_to_indices, &arr("nodes_to_indices")),
            ),
            ("centroids", compare_exact(&g.centroids, &arr("centroids"))),
        ];
        check(
            SOURCE,
            "Transit graph preparation (to_transit_graph)",
            &format!("Coquimbo {case}"),
            &merge(parts),
            "from the reference's own edges; the compact graph is not built (Contraction::Skip) and not used",
        );
        // The graph built here prepares to the same rows.
        let ours = TransitGraph::prepare(&build(case)).expect("prepared");
        assert_eq!(ours.graph.edges.link_id, g.edges.link_id, "{case}");
        assert_eq!(ours.graph.edges.a_node, g.edges.a_node, "{case}");
        assert_eq!(ours.graph.nodes_to_indices, g.nodes_to_indices, "{case}");
    }
}

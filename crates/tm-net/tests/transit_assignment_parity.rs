//! Optimal-strategies transit assignment (`TransitAssignment` with
//! `OptimalStrategies`) against AequilibraE 1.7.2 on its Coquimbo example,
//! from the fixtures `export_graph_cases` and `export_strategies` in
//! `reference/aequilibrae/transit_fixtures.py` write.
//!
//! Three kinds of rows:
//!
//! * Assignment on the reference's own graph: edge volumes and all 15
//!   skims, per case.
//! * Strategy: for every destination, the edges that carry flow when every
//!   origin sends one trip there, and the labels (expected time to the
//!   destination) of every vertex from a single-pair run.
//! * End to end: the graph built here, then assigned here.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `HYPERPATH_VOLUMES` (1e-9 relative), `HYPERPATH_LABELS` (1e-12
//! relative), `HYPERPATH_STRATEGY` (exact), `TRANSIT_END_TO_END_VOLUMES`
//! (1e-9 relative), `TRANSIT_END_TO_END_SKIMS` (1e-6 + 1e-9 x reference).

mod transit_common;

use std::collections::BTreeSet;

use tm_net::transit::assignment::{DemandMatrix, TransitGraph, TransitResults, optimal_strategies};
use tm_net::transit::builder::TransitGraphBuilder;
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{Comparison, Tolerance, compare_exact, compare_f64, tolerances};
use transit_common::{
    CASES, CQ, SOURCE, STRATEGY_CASES, case_info, demand, merge, reference_centroids,
    reference_edges, reference_od, tables, zones,
};

fn reference_graph(case: &str) -> TransitGraph {
    TransitGraph::from_edges(
        &reference_edges(case),
        &reference_centroids(case),
        reference_od(case),
        case_info(case).options.blocking_centroid_flows,
    )
    .expect("prepared")
}

fn run(case: &str, g: &TransitGraph) -> TransitResults {
    let info = case_info(case);
    let index: Vec<i64> = g.od_node_mapping.iter().map(|m| m.taz_id).collect();
    let values = demand(&info.demand, index.len());
    let skims: Vec<&str> = info.skims.iter().map(String::as_str).collect();
    optimal_strategies(g, &DemandMatrix { index, values }, &skims).expect("assigned")
}

fn compare_run(
    case: &str,
    r: &TransitResults,
    vol_tol: Tolerance,
    skim_tol: Tolerance,
) -> (Comparison, Option<Comparison>) {
    let dir = format!("{CQ}/cases/{case}");
    let vt = Table::read(&format!("{dir}/volumes.csv"));
    let ids = compare_exact(&r.link_id, &vt.i64("link_id"));
    let vols = compare_f64(&r.volume, &vt.f64("volume"), vol_tol);
    let vol = merge(vec![("link order", ids), ("volume", vols)]);
    let skims = r.skims.as_ref().map(|s| {
        let st = Table::read(&format!("{dir}/skims.csv"));
        let n = s.index.len();
        let origin = st.i64("origin");
        let idx: Vec<i64> = (0..n).map(|k| origin[k * n]).collect();
        let mut parts = vec![("skim index", compare_exact(&s.index, &idx))];
        let mut names: Vec<String> = st
            .headers
            .iter()
            .filter(|h| *h != "origin" && *h != "destination")
            .cloned()
            .collect();
        names.sort();
        let mut ours = s.names.clone();
        ours.sort();
        assert_eq!(ours, names, "{case}: skim cores");
        let leaked: Vec<(String, Comparison)> = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    compare_f64(s.core(name).unwrap(), &st.f64(name), skim_tol),
                )
            })
            .collect();
        for (name, c) in &leaked {
            parts.push((name.as_str(), c.clone()));
        }
        merge(parts)
    });
    (vol, skims)
}

#[test]
fn assignment_on_reference_graph() {
    for case in CASES {
        let g = reference_graph(case);
        let r = run(case, &g);
        let (vol, skims) = compare_run(
            case,
            &r,
            tolerances::HYPERPATH_VOLUMES,
            tolerances::HYPERPATH_LABELS,
        );
        let info = case_info(case);
        check(
            SOURCE,
            "Optimal strategies edge volumes",
            &format!("Coquimbo {case}, demand '{}'", info.demand),
            &vol,
            "on the reference's graph; one core upstream",
        );
        if let Some(sk) = skims {
            check(
                SOURCE,
                "Optimal strategies skims",
                &format!("Coquimbo {case}, 15 skims"),
                &sk,
                "on the reference's graph; every predefined skim, waiting time, and freq",
            );
        }
    }
}

#[test]
fn strategies_and_labels() {
    for case in STRATEGY_CASES {
        let g = reference_graph(case);
        let hp = g.hyperpath(&[]).unwrap();
        let o: Vec<i64> = g.od_node_mapping.iter().map(|m| m.o_node_id).collect();
        let dir = format!("{CQ}/cases/{case}");
        let ft = Table::read(&format!("{dir}/strategy_flows.csv"));
        let lt = Table::read(&format!("{dir}/labels.csv"));
        let (f_dest, f_edge, f_vol) = (ft.i64("destination"), ft.i64("edge"), ft.f64("volume"));
        let (l_dest, l_u) = (lt.i64("destination"), lt.f64("u"));

        let mut set_a: Vec<String> = Vec::new();
        let mut set_e: Vec<String> = Vec::new();
        let (mut vol_a, mut vol_e) = (Vec::new(), Vec::new());
        let (mut lab_a, mut lab_e) = (Vec::new(), Vec::new());
        let mut no_vertex = 0usize;
        for m in &g.od_node_mapping {
            let r = hp
                .assign(&o, &vec![m.d_node_id; o.len()], &vec![1.0; o.len()])
                .unwrap();
            let ours: BTreeSet<usize> =
                (0..r.volume.len()).filter(|&e| r.volume[e] > 0.0).collect();
            let theirs: BTreeSet<usize> = (0..ft.len())
                .filter(|&k| f_dest[k] == m.taz_id)
                .map(|k| f_edge[k] as usize)
                .collect();
            set_a.push(format!("{}:{:?}", m.taz_id, ours));
            set_e.push(format!("{}:{:?}", m.taz_id, theirs));
            if ours == theirs {
                for k in (0..ft.len()).filter(|&k| f_dest[k] == m.taz_id) {
                    vol_a.push(r.volume[f_edge[k] as usize]);
                    vol_e.push(f_vol[k]);
                }
            }
            let origin = if o[0] != m.d_node_id { o[0] } else { o[1] };
            let single = hp.assign(&[origin], &[m.d_node_id], &[1.0]).unwrap();
            match single.labels {
                Some(u) => {
                    lab_a.extend(u);
                    lab_e.extend(
                        (0..lt.len())
                            .filter(|&k| l_dest[k] == m.taz_id)
                            .map(|k| l_u[k]),
                    );
                }
                None => {
                    // The destination has no vertex in this graph. Upstream
                    // skips it and returns a buffer it never wrote
                    // (`hyperpath.pyx:238,279-280,356-358`), so there is no
                    // reference value.
                    let n2i = &g.graph.nodes_to_indices;
                    let d = m.d_node_id as usize;
                    assert!(d >= n2i.len() || n2i[d] == -1, "{case}: labels missing");
                    no_vertex += 1;
                }
            }
        }
        let dests = g.od_node_mapping.len();
        check(
            SOURCE,
            "Hyperpath strategy",
            &format!("Coquimbo {case}, every destination"),
            &compare_exact(&set_a, &set_e),
            &format!(
                "edges with flow when all {dests} origins send one trip; one set per destination"
            ),
        );
        check(
            SOURCE,
            "Hyperpath edge volumes",
            &format!("Coquimbo {case}, every destination from all origins"),
            &compare_f64(&vol_a, &vol_e, tolerances::HYPERPATH_VOLUMES),
            "",
        );
        check(
            SOURCE,
            "Hyperpath labels and skims",
            &format!("Coquimbo {case}, labels for every destination"),
            &compare_f64(&lab_a, &lab_e, tolerances::HYPERPATH_LABELS),
            &format!(
                "u_i of every vertex from a single-pair run per destination; {no_vertex} of {dests} destinations have no vertex in this graph (no stop is nearest to the zone), and upstream returns unwritten memory for them, so they are not compared"
            ),
        );
    }
}

#[test]
fn end_to_end() {
    for case in CASES {
        let info = case_info(case);
        let t = tables(&info.project);
        let z = zones(&info.project);
        let built = TransitGraphBuilder::new(&t, &z, info.options.clone())
            .build()
            .expect("built");
        let g = TransitGraph::prepare(&built).expect("prepared");
        let r = run(case, &g);
        let (vol, skims) = compare_run(
            case,
            &r,
            tolerances::TRANSIT_END_TO_END_VOLUMES,
            tolerances::TRANSIT_END_TO_END_SKIMS,
        );
        check(
            SOURCE,
            "Transit assignment end to end",
            &format!("Coquimbo {case}: edge volumes"),
            &vol,
            "graph built here from the same tables, then assigned here",
        );
        if let Some(sk) = skims {
            check(
                SOURCE,
                "Transit assignment end to end",
                &format!("Coquimbo {case}: skims"),
                &sk,
                "graph built here from the same tables, then assigned here",
            );
        }
    }
}

//! Early-exit single paths against AequilibraE 1.7.2 on Sioux Falls, from
//! the fixtures `export_early_exit` in `reference/aequilibrae/build_fixtures.py`
//! writes: `PathResults.compute_path(origin, destination, early_exit=True)`
//! by free-flow time from each of the 24 centroids to the centroid 11 places
//! on, with free-flow time and distance skims.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `EARLY_EXIT_TREE` (predecessors, connectors, reached-first order, and the
//! path's links, directions, and nodes exact) and `SKIMS` (skims and
//! mileposts within 1e-12 relative).

mod common;

use common::{SF, SOURCE, check_parts, graph};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_exact, tolerances};

#[test]
fn early_exit_paths() {
    let g = graph("c");
    let t = Table::read(&format!("{SF}/early_exit/trees.csv"));
    let p = Table::read(&format!("{SF}/early_exit/paths.csv"));
    let n = g.num_nodes;
    let (orig, dest) = (p.i64("origin"), p.i64("destination"));
    let (pred, conn, reached) = (
        t.i64("predecessor"),
        t.i64("connector"),
        t.i64("reached_first"),
    );
    let (fft, dist) = (t.f64("free_flow_time"), t.f64("distance"));
    let mut ints_a: Vec<i64> = Vec::new();
    let mut ints_e: Vec<i64> = Vec::new();
    let mut paths_a: Vec<String> = Vec::new();
    let mut paths_e: Vec<String> = Vec::new();
    let (mut sk_a, mut sk_e, mut mp_a, mut mp_e) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut unscanned = 0;
    for k in 0..p.len() {
        let tree = g
            .shortest_path_early_exit(
                orig[k],
                dest[k],
                "free_flow_time",
                &["free_flow_time", "distance"],
            )
            .expect("path");
        let rows = k * n..(k + 1) * n;
        ints_a.extend(&tree.predecessors[..n]);
        ints_a.extend(&tree.connectors[..n]);
        ints_a.extend(&tree.reached_first[..n]);
        ints_e.extend(&pred[rows.clone()]);
        ints_e.extend(&conn[rows.clone()]);
        ints_e.extend(&reached[rows.clone()]);
        unscanned += reached[rows.clone()].iter().filter(|&&r| r < 0).count();
        for i in 0..n {
            // res.skims is indexed by node ID; the tree by node index.
            sk_a.push(tree.skim(i, 0));
            sk_a.push(tree.skim(i, 1));
        }
        for r in rows {
            sk_e.push(fft[r]);
            sk_e.push(dist[r]);
        }
        let path = g
            .path_in_tree(&tree, dest[k], "free_flow_time")
            .expect("path walk")
            .expect("reachable");
        let join = |v: &[i64]| {
            v.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let dirs: Vec<i64> = path.directions.iter().map(|&d| i64::from(d)).collect();
        paths_a.push(format!(
            "{}|{}|{}",
            join(&path.links),
            join(&dirs),
            join(&path.nodes)
        ));
        paths_e.push(format!(
            "{}|{}|{}",
            p.text("links")[k],
            p.text("directions")[k],
            p.text("nodes")[k]
        ));
        mp_a.extend(path.mileposts);
        mp_e.extend(
            p.text("mileposts")[k]
                .split(';')
                .map(|x| x.parse::<f64>().expect("milepost")),
        );
    }
    assert!(unscanned > 0, "early exit must leave some nodes unscanned");
    let case = format!(
        "Sioux Falls car graph, free-flow time, {} origin-destination pairs",
        p.len()
    );
    check(
        SOURCE,
        "Early-exit single paths",
        &case,
        &compare_exact(&ints_a, &ints_e),
        &format!(
            "Predecessors, connectors, and reached-first order of each stopped tree ({unscanned} node slots unscanned)"
        ),
    );
    assert_eq!(tolerances::EARLY_EXIT_TREE, tm_parity::Tolerance::EXACT);
    check(
        SOURCE,
        "Early-exit single paths",
        &format!("{case}, path links, directions, and nodes"),
        &compare_exact(&paths_a, &paths_e),
        "PathResults.path, path_link_directions, path_nodes",
    );
    check_parts(
        "Early-exit single paths",
        &format!("{case}, skims and mileposts"),
        &[
            ("skims".into(), sk_a, sk_e),
            ("mileposts".into(), mp_a, mp_e),
        ],
        tolerances::SKIMS,
        "Free-flow time and distance skims of every node (infinite where unscanned), and path mileposts",
    );
}

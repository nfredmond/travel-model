//! Connectivity analysis against AequilibraE 1.7.2: the disconnected centroid
//! pairs of three networks, each with centroid blocking off and on, written by
//! `export_connectivity` in `reference/aequilibrae/build_fixtures.py`.
//!
//! - Sioux Falls (car graph): fully connected, so blocking off finds no pair;
//!   every node is a centroid, so blocking on leaves only direct links.
//! - Sioux Falls with every link out of node 7 and into node 20 removed.
//! - The variant network (two-way and reversed links, dead-end spurs).
//!
//! Criterion: exact, the same pairs in the same order.

mod common;

use common::{SF, SOURCE, centroids, network, network_from, variant_graph};
use tm_net::{Graph, GraphOptions, disconnected_pairs};
use tm_parity::compare_exact;
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;

fn build(net: &tm_net::Network, block_centroid_flows: bool) -> Graph {
    let opts = GraphOptions {
        block_centroid_flows,
        ..GraphOptions::default()
    };
    Graph::build(net, &centroids(), opts).expect("graph builds")
}

fn compare(g: &Graph, tag: &str, case: &str, note: &str, min_pairs: usize) {
    let t = Table::read(&format!("{SF}/connectivity/{tag}.csv"));
    let (eo, ed) = if t.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        (t.i64("origin"), t.i64("destination"))
    };
    let pairs = disconnected_pairs(g);
    assert!(
        eo.len() >= min_pairs,
        "{tag}: the reference must have at least {min_pairs} pairs"
    );
    // Lengths first, then every origin and destination; an empty pair of
    // lists compares as one count so that the ledger row is never empty.
    let mut actual = vec![pairs.len() as i64];
    let mut expected = vec![eo.len() as i64];
    if pairs.len() == eo.len() {
        actual.extend(pairs.iter().flat_map(|&(o, d)| [o, d]));
        expected.extend(eo.iter().zip(&ed).flat_map(|(&o, &d)| [o, d]));
    }
    check(
        SOURCE,
        "Connectivity analysis",
        case,
        &compare_exact(&actual, &expected),
        note,
    );
}

#[test]
fn sioux_falls() {
    let net = network().for_mode("c");
    compare(
        &build(&net, false),
        "sioux_falls_open",
        "Sioux Falls car graph, blocking off",
        "Count of disconnected pairs (0), exact",
        0,
    );
    compare(
        &build(&net, true),
        "sioux_falls_blocked",
        "Sioux Falls car graph, blocking on",
        "Count, then each (origin, destination) pair in sorted order, exact",
        1,
    );
}

#[test]
fn cut_network() {
    let net = network_from(&format!("{SF}/connectivity/cut_links.csv"));
    compare(
        &build(&net, false),
        "cut_open",
        "Sioux Falls without links out of node 7 or into node 20, blocking off",
        "Count, then each (origin, destination) pair in sorted order, exact",
        45,
    );
    compare(
        &build(&net, true),
        "cut_blocked",
        "Sioux Falls without links out of node 7 or into node 20, blocking on",
        "Count, then each (origin, destination) pair in sorted order, exact",
        1,
    );
}

#[test]
fn variant_network() {
    compare(
        &variant_graph(false),
        "variant_open",
        "Sioux Falls variant (two-way links, spurs), blocking off",
        "Count of disconnected pairs (0), exact",
        0,
    );
    compare(
        &variant_graph(true),
        "variant_blocked",
        "Sioux Falls variant (two-way links, spurs), blocking on",
        "Count, then each (origin, destination) pair in sorted order, exact",
        1,
    );
}

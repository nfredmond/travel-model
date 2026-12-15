//! Shortest-path trees and skims against AequilibraE 1.7.2 on Sioux Falls (mode c).
//! Trees: predecessors, connectors, and scan order exact; tree costs within
//! `tolerances::SKIMS`. Skim matrices: `tolerances::SKIMS`.

mod common;

use common::{SF, check_skims, check_trees, graph};

const CASE: &str = "Sioux Falls mode c";

#[test]
fn trees_free_flow_time() {
    check_trees(&graph("c"), SF, "free_flow_time", CASE);
}

#[test]
fn trees_distance() {
    check_trees(&graph("c"), SF, "distance", CASE);
}

#[test]
fn skims_by_free_flow_time() {
    check_skims(
        &graph("c"),
        SF,
        "free_flow_time",
        &["free_flow_time", "distance"],
        CASE,
    );
}

#[test]
fn skims_by_distance() {
    check_skims(
        &graph("c"),
        SF,
        "distance",
        &["distance", "free_flow_time"],
        CASE,
    );
}

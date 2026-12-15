//! Graph build against AequilibraE 1.7.2 on Sioux Falls, modes c, T, and M.
//! Criterion (docs/plan.md): identical node and edge order, so every array is exact.

mod common;

use common::{SF, check_graph, graph};

/// Numeric graph fields compared against the graph CSV.
const FIELDS: [&str; 10] = [
    "distance",
    "lanes",
    "capacity",
    "speed",
    "b",
    "free_flow_time",
    "power",
    "toll",
    "alpha",
    "beta",
];

fn run_mode(mode: &str) {
    check_graph(
        &graph(mode),
        SF,
        &format!("mode_{mode}"),
        &format!("Sioux Falls mode {mode}"),
        &FIELDS,
    );
}

#[test]
fn graph_mode_c() {
    run_mode("c");
}

#[test]
fn graph_mode_truck() {
    run_mode("T");
}

#[test]
fn graph_mode_motorcycle() {
    run_mode("M");
}

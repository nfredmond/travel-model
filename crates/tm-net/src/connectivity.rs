//! Connectivity analysis, ported from AequilibraE 1.7.2
//! `paths/connectivity_analysis.py`, `paths/cython/connectivity.pyx`, and the
//! `dfs` kernel in `paths/cython/basic_path_finding.pyx`.
//!
//! For every centroid, a depth-first search over the compact graph marks the
//! nodes it reaches; every other centroid it does not reach is a disconnected
//! pair. Link costs play no part. With centroid blocking on, paths may not
//! pass through another centroid, as in assignment.
//!
//! Upstream quirks reproduced:
//!
//! - `ConnectivityAnalysis(graph, origins=...)` keeps `origins` but never uses
//!   it; every centroid is an origin (`connectivity.pyx:24`). This port takes
//!   no origins argument.
//! - The origin's own predecessor is set to 0, not -1 (`basic_path_finding.pyx:372`),
//!   so a centroid is never reported as disconnected from itself.

use crate::graph::{Graph, edge_range};
use crate::paths::blocking_centroid_flows;

/// `dfs` (`basic_path_finding.pyx:358-388`): marks in `pred` every node
/// reachable from `origin` over the edges `csr_indices` (b-nodes) in forward
/// star `graph_fs`; unreached nodes keep -1. The visiting order follows
/// upstream's stack, though only reachability is used.
pub(crate) fn dfs(origin: usize, csr_indices: &[i64], graph_fs: &[i64], pred: &mut [i64]) {
    pred.iter_mut().for_each(|p| *p = -1);
    pred[origin] = 0;
    let mut visited = vec![origin];
    while let Some(tail) = visited.pop() {
        for idx in edge_range(graph_fs, tail) {
            let head = csr_indices[idx] as usize;
            if pred[head] < 0 {
                pred[head] = tail as i64;
                visited.push(head);
            }
        }
    }
}

/// Disconnected centroid pairs `(origin, destination)` by node ID, sorted by
/// origin then destination (`ConnectivityAnalysis.execute`,
/// `connectivity_analysis.py:52-56`; `connectivity_multi_threaded`,
/// `connectivity.pyx:11-39`).
pub fn disconnected_pairs(graph: &Graph) -> Vec<(i64, i64)> {
    let c = &graph.compact;
    let zones = graph.num_zones;
    // MultiThreadedPaths.prepare_ with compact_num_nodes + 1 (`connectivity.pyx:17`).
    let mut pred = vec![-1i64; c.num_nodes + 1];
    let mut b_nodes = c.b_node.clone();
    let mut out = Vec::new();
    for &orig in &graph.centroids {
        let origin = c.nodes_to_indices[orig as usize] as usize;
        if graph.block_centroid_flows {
            // connectivity.pyx:69-76
            blocking_centroid_flows(0, origin, zones, &c.fs, &mut b_nodes, &c.b_node);
        }
        dfs(origin, &b_nodes, &c.fs, &mut pred);
        if graph.block_centroid_flows {
            // connectivity.pyx:83-90
            blocking_centroid_flows(1, origin, zones, &c.fs, &mut b_nodes, &c.b_node);
        }
        // connectivity.pyx:92-97, with destinations mapped to IDs as at :35.
        for (i, &p) in pred.iter().enumerate().take(zones) {
            if p < 0 {
                out.push((orig, graph.centroids[i]));
            }
        }
    }
    out.sort_unstable();
    out
}

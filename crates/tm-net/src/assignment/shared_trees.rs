//! Reuse a stopped Dijkstra tree across classes with identical routing costs.
//!
//! A search to the union of destinations follows the same heap operations as
//! each class's search, through that class's last active destination. Thus its
//! positive-demand destinations have identical predecessors and connectors.
//! Mask centroid predecessors beyond each class's own stopping point before
//! loading. This also preserves the original zero-demand path walks. Keep
//! `network_loading` unchanged: origin, destination, path and core additions
//! retain their original order within each class. No demand or PCE is combined.

use super::{ClassState, aggregate_link_costs, sum_cores};
use crate::paths::{blocking_centroid_flows, network_loading, path_finding};

pub(super) fn eligible(classes: &[ClassState<'_>]) -> bool {
    let Some(first) = classes.first() else {
        return false;
    };
    classes.len() > 1
        && classes.iter().all(|c| {
            std::ptr::eq(c.graph, first.graph)
                && c.nskims == 0
                && c.sl.is_none()
                && c.paths.is_none()
                && c.demand.iter().all(|v| v.is_finite() && *v >= 0.0)
                && c.fixed_cost
                    .iter()
                    .zip(&first.fixed_cost)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
        })
}

/// Returns false before loading anything if this iteration's costs are outside
/// the supported domain. The caller then runs the unchanged class loop.
pub(super) fn all_or_nothing(classes: &mut [ClassState<'_>], congested_time: &[f64]) -> bool {
    let first = &mut classes[0];
    let g = first.graph;
    let rows = g.compact.num_links + 1;
    // Same addition and compact aggregation as ClassState::all_or_nothing.
    let cost: Vec<f64> = first
        .fixed_cost
        .iter()
        .zip(congested_time)
        .map(|(f, c)| f + c)
        .collect();
    aggregate_link_costs(&cost, &mut first.compact_cost, rows, 1, 0, &first.crosswalk);
    if first
        .compact_cost
        .iter()
        .any(|v| !v.is_finite() || *v < 0.0)
    {
        return false;
    }
    let (first, rest) = classes.split_first_mut().expect("eligible classes");
    for c in rest {
        c.compact_cost.copy_from_slice(&first.compact_cost);
    }

    let zones = g.num_zones;
    let nodes = g.compact.num_nodes;
    let mut loads: Vec<Vec<f64>> = classes.iter().map(|c| vec![0.0; rows * c.ncores]).collect();
    let mut active = vec![false; classes.len()];
    let mut class_destinations = vec![Vec::new(); classes.len()];
    let mut temp_b_nodes = g.compact.b_node.clone();
    let mut pred = vec![0; nodes];
    let mut conn = vec![0; nodes];
    let mut reached = vec![0; nodes];
    let mut scan_order = vec![usize::MAX; nodes];
    let mut centroid_pred = vec![0; zones];
    let mut destinations = vec![false; nodes];
    for &orig in &g.centroids {
        let i = g.nodes_to_indices[orig as usize] as usize;
        if g.fs[i] == g.fs[i + 1] {
            continue;
        }
        let origin_index = g.compact.nodes_to_indices[orig as usize] as usize;
        destinations.fill(false);
        let mut nnz = 0;
        let mut full_tree = false;
        for ((c, active), targets) in classes.iter().zip(&mut active).zip(&mut class_destinations) {
            targets.clear();
            let k = c.ncores;
            let row = &c.demand[i * zones * k..(i + 1) * zones * k];
            let nansum: f64 = row.iter().filter(|v| !v.is_nan()).sum();
            *active = nansum > 0.0;
            if !*active {
                continue;
            }
            let demand = &c.demand[origin_index * zones * k..(origin_index + 1) * zones * k];
            for j in 0..zones {
                if sum_cores(j, k, |p| demand[p]) != 0.0 {
                    targets.push(j);
                    if !destinations[j] {
                        destinations[j] = true;
                        nnz += 1;
                    }
                }
            }
            // Preserve upstream's nnz == 0 -> destination_count = -1 rule,
            // including graphs with different full and compact origin indices.
            full_tree |= targets.is_empty();
        }
        if !active.iter().any(|&v| v) {
            continue;
        }
        if g.block_centroid_flows {
            blocking_centroid_flows(
                0,
                origin_index,
                zones,
                &g.compact.fs,
                &mut temp_b_nodes,
                &g.compact.b_node,
            );
        }
        let found = path_finding(
            origin_index,
            &mut destinations,
            if full_tree { -1 } else { nnz },
            &classes[0].compact_cost,
            &temp_b_nodes,
            &g.compact.fs,
            &mut pred,
            &g.compact.id,
            &mut conn,
            &mut reached,
        );
        #[cfg(test)]
        super::shared_trees_tests::record_tree();
        scan_order.fill(usize::MAX);
        for (rank, &node) in reached.iter().take((found + 1) as usize).enumerate() {
            scan_order[node as usize] = rank;
        }
        centroid_pred.copy_from_slice(&pred[..zones]);
        if g.block_centroid_flows {
            blocking_centroid_flows(
                1,
                origin_index,
                zones,
                &g.compact.fs,
                &mut temp_b_nodes,
                &g.compact.b_node,
            );
        }
        for (((c, load), &active), targets) in classes
            .iter()
            .zip(&mut loads)
            .zip(&active)
            .zip(&class_destinations)
        {
            if active {
                // An unreachable target (rank MAX) exhausts the reachable graph,
                // just as an empty target list disables the original early exit.
                let stop = targets
                    .iter()
                    .map(|&j| scan_order[j])
                    .max()
                    .unwrap_or(usize::MAX);
                for j in 0..zones {
                    pred[j] = if scan_order[j] <= stop {
                        centroid_pred[j]
                    } else {
                        -1
                    };
                }
                let k = c.ncores;
                let demand = &c.demand[origin_index * zones * k..(origin_index + 1) * zones * k];
                #[cfg(test)]
                super::shared_trees_tests::check_loading_tree(c, origin_index, &pred, &conn);
                network_loading(k, demand, zones, &pred, &conn, load);
            }
        }
    }
    for (c, load) in classes.iter_mut().zip(loads) {
        for (s, &key) in c.crosswalk.iter().enumerate() {
            for j in 0..c.ncores {
                c.aon.link_loads[s * c.ncores + j] = 0.0 + load[key as usize * c.ncores + j];
            }
        }
    }
    true
}

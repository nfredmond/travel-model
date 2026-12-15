//! Shortest-path trees, skims, and all-or-nothing loading, ported from
//! AequilibraE 1.7.2 `paths/cython/basic_path_finding.pyx` and `paths/cython/AoN.pyx`.
//!
//! The Dijkstra kernel ([`path_finding`]) derives from code by François Pacull
//! (MIT, 2022); the full notice is in `heap.rs`. Upstream's header:
//! "Original Algorithm for Shortest path (Dijkstra with a 4-ary heap) was
//! written by François Pacull <francois.pacull@architecture-performance.fr>
//! under license: MIT, (C) 2022".

use crate::graph::{Graph, GraphError, edge_range};
use crate::heap::{ElementState, PriorityQueue};

/// Dijkstra with a 4-ary heap (`path_finding`, `basic_path_finding.pyx:276-352`).
///
/// `pred`, `connectors`, and `reached_first` have the same length M, which is
/// also the heap length. A node's label is replaced only on strict improvement
/// (`:346`). `destination_count < 0` disables early exit. Returns the number
/// of nodes scanned minus one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn path_finding(
    origin: usize,
    destinations: &mut [bool],
    mut destination_count: i64,
    graph_costs: &[f64],
    csr_indices: &[i64],
    graph_fs: &[i64],
    pred: &mut [i64],
    ids: &[i64],
    connectors: &mut [i64],
    reached_first: &mut [i64],
) -> i64 {
    let m = pred.len();
    let mut found: i64 = 0;
    for i in 0..m {
        pred[i] = -1;
        connectors[i] = -1;
        reached_first[i] = -1;
    }
    let mut pq = PriorityQueue::new(m);
    pq.insert(origin, 0.0);

    while pq.size > 0 {
        let tail = pq.extract_min();
        reached_first[found as usize] = tail as i64;
        found += 1;

        if destination_count < 0 {
            // early exit is disabled
        } else if destination_count > 0 && destinations[tail] {
            destinations[tail] = false;
            destination_count -= 1;
        }
        if destination_count == 0 {
            // Unscanned nodes still in the heap are marked unreachable (:323-330).
            for idx in 0..pq.length {
                if pq.elements[idx].state == ElementState::InHeap {
                    pred[idx] = -1;
                    connectors[idx] = -1;
                }
            }
            break;
        }

        let tail_val = pq.elements[tail].key;
        for idx in edge_range(graph_fs, tail) {
            let head = csr_indices[idx] as usize;
            let state = pq.elements[head].state;
            if state != ElementState::Scanned {
                let head_val = tail_val + graph_costs[idx];
                if head_val == f64::INFINITY {
                    continue;
                } else if state == ElementState::NotInHeap {
                    pq.insert(head, head_val);
                    pred[head] = tail as i64;
                    connectors[head] = ids[idx];
                } else if pq.elements[head].key > head_val {
                    pq.decrease_key(head, head_val);
                    pred[head] = tail as i64;
                    connectors[head] = ids[idx];
                }
            }
        }
    }
    found - 1
}

/// `blocking_centroid_flows` (`basic_path_finding.pyx:169-185`). Action 0
/// points every edge leaving a centroid back at the origin, then restores the
/// origin's own edges; action 1 restores all centroid edges.
pub(crate) fn blocking_centroid_flows(
    action: i32,
    orig: usize,
    centroids: usize,
    fs: &[i64],
    temp_b_nodes: &mut [i64],
    real_b_nodes: &[i64],
) {
    let end = fs[centroids].max(0) as usize;
    if action == 1 {
        temp_b_nodes[..end].copy_from_slice(&real_b_nodes[..end]);
    } else {
        for b in temp_b_nodes[..end].iter_mut() {
            *b = orig as i64;
        }
        for i in edge_range(fs, orig) {
            temp_b_nodes[i] = real_b_nodes[i];
        }
    }
}

/// `skim_single_path` / the accumulation part of `skim_multiple_fields`
/// (`basic_path_finding.pyx:191-221`, `:226-261`). Skims are accumulated in
/// the order nodes were scanned. `node_skims` has `nskims` columns;
/// `graph_costs` has `gstride` columns.
#[allow(clippy::too_many_arguments)]
pub(crate) fn skim_single_path(
    origin: usize,
    nodes: usize,
    nskims: usize,
    node_skims: &mut [f64],
    pred: &[i64],
    conn: &[i64],
    graph_costs: &[f64],
    gstride: usize,
    reached_first: &[i64],
    found: i64,
) {
    for i in 0..nodes {
        for j in 0..nskims {
            node_skims[i * nskims + j] = f64::INFINITY;
        }
    }
    for j in 0..nskims {
        node_skims[origin * nskims + j] = 0.0;
    }
    for i in 1..=found.max(0) as usize {
        let node = reached_first[i] as usize;
        let predecessor = pred[node] as usize;
        let connector = conn[node] as usize;
        for j in 0..nskims {
            node_skims[node * nskims + j] =
                node_skims[predecessor * nskims + j] + graph_costs[connector * gstride + j];
        }
    }
}

/// `network_loading` (`basic_path_finding.pyx:23-44`): for each destination
/// in index order, walk the tree back to the origin adding the demand of
/// every class. `demand` is `zones x classes`; `link_loads` is `links x classes`.
pub(crate) fn network_loading(
    classes: usize,
    demand: &[f64],
    zones: usize,
    pred: &[i64],
    conn: &[i64],
    link_loads: &mut [f64],
) {
    for i in 0..zones {
        let mut predecessor = pred[i];
        let mut connector = conn[i];
        while predecessor >= 0 {
            for j in 0..classes {
                link_loads[connector as usize * classes + j] += demand[i * classes + j];
            }
            connector = conn[predecessor as usize];
            predecessor = pred[predecessor as usize];
        }
    }
}

/// `sl_network_loading` (`basic_path_finding.pyx:72-142`) for one class:
/// regular loading plus select-link loading in one pass.
///
/// For each destination in index order, the path is walked once to add the
/// demand to `link_loads` and mark every link it uses (`:104-115`). Then, for
/// each set that has any marked link (`:117-133`), the destination's demand
/// is written to the set's OD matrix in row `origin_index` (`:134-135`) and
/// added along the path to the set's loading (`:136-142`). `demand` holds
/// `zones` values for this origin; `sl_od` is `zones x zones` per set and
/// `sl_link_loading` one value per compact link per set.
///
/// Upstream ends a set at the first -1 placeholder; sets here have no
/// placeholders. A link ID outside the mask (an edge outside the compact
/// graph) is never marked, where upstream reads past the end of the mask.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sl_network_loading(
    selected_links: &[Vec<i64>],
    demand: &[f64],
    zones: usize,
    pred: &[i64],
    conn: &[i64],
    link_loads: &mut [f64],
    sl_od: &mut [Vec<f64>],
    origin_index: usize,
    sl_link_loading: &mut [Vec<f64>],
    has_flow_mask: &mut [bool],
) {
    for j in 0..zones {
        has_flow_mask.iter_mut().for_each(|m| *m = false);
        let mut connection = conn[j];
        let mut predecessor = pred[j];
        while predecessor >= 0 {
            link_loads[connection as usize] += demand[j];
            has_flow_mask[connection as usize] = true;
            connection = conn[predecessor as usize];
            predecessor = pred[predecessor as usize];
        }
        for (i, set) in selected_links.iter().enumerate() {
            let found = set.iter().any(|&l| {
                l >= 0 && (l as usize) < has_flow_mask.len() && has_flow_mask[l as usize]
            });
            if !found {
                continue;
            }
            sl_od[i][origin_index * zones + j] = demand[j];
            let mut connection = conn[j];
            let mut predecessor = pred[j];
            while predecessor >= 0 {
                sl_link_loading[i][connection as usize] += demand[j];
                connection = conn[predecessor as usize];
                predecessor = pred[predecessor as usize];
            }
        }
    }
}

/// A shortest-path tree from one origin on the full (uncompressed) graph,
/// as `PathResults.compute_path` leaves it with `early_exit=False`.
#[derive(Clone, Debug, PartialEq)]
pub struct PathTree {
    pub origin: i64,
    pub origin_index: usize,
    /// Predecessor node index for each node index (`num_nodes + 1` entries), -1 if none.
    pub predecessors: Vec<i64>,
    /// Edge `id` used to reach each node index, -1 if none.
    pub connectors: Vec<i64>,
    /// Node indices in the order they were scanned, then -1.
    pub reached_first: Vec<i64>,
    pub skim_fields: Vec<String>,
    /// Skim values by node index, `skims[node * skim_fields.len() + field]`;
    /// infinity where unreachable.
    pub skims: Vec<f64>,
}

impl PathTree {
    /// Skim value of field `field` at node index `node`.
    pub fn skim(&self, node: usize, field: usize) -> f64 {
        self.skims[node * self.skim_fields.len() + field]
    }
}

/// Skim matrices between centroids (`NetworkSkimming` results).
#[derive(Clone, Debug, PartialEq)]
pub struct SkimMatrix {
    /// Centroid IDs, the row and column index.
    pub index: Vec<i64>,
    pub fields: Vec<String>,
    /// `values[(origin * zones + destination) * fields.len() + field]`.
    pub values: Vec<f64>,
}

impl SkimMatrix {
    pub fn zones(&self) -> usize {
        self.index.len()
    }

    /// Value by matrix positions.
    pub fn get(&self, field: usize, origin: usize, destination: usize) -> f64 {
        self.values[(origin * self.zones() + destination) * self.fields.len() + field]
    }

    /// One field as a row-major `zones x zones` matrix.
    pub fn field_matrix(&self, field: usize) -> Vec<f64> {
        let nf = self.fields.len();
        self.values
            .iter()
            .skip(field)
            .step_by(nf)
            .copied()
            .collect()
    }
}

/// Field columns gathered into a `rows x stride` matrix with zero padding.
fn stack_columns(columns: &[&[f64]], rows: usize, stride: usize) -> Vec<f64> {
    let mut out = vec![0.0; rows * stride];
    for (j, col) in columns.iter().enumerate() {
        for i in 0..rows.min(col.len()) {
            out[i * stride + j] = col[i];
        }
    }
    out
}

/// One path from a tree (`PathResults.path`, `path_nodes`,
/// `path_link_directions`, and `milepost`, `AoN.pyx:322-342`), origin to
/// destination.
#[derive(Clone, Debug, PartialEq)]
pub struct SinglePath {
    pub links: Vec<i64>,
    pub directions: Vec<i8>,
    /// Node IDs, origin first.
    pub nodes: Vec<i64>,
    /// Cumulative cost at each node, from 0 at the origin (`np.cumsum`).
    pub mileposts: Vec<f64>,
}

/// AequilibraE 1.7.2's distance heuristics (`basic_path_finding.pyx:392-456`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AStarHeuristic {
    Haversine,
    /// Upstream's default. This approximation is not admissible over long
    /// distances, so A* can return a path longer than Dijkstra's.
    #[default]
    Equirectangular,
}

impl TryFrom<&str> for AStarHeuristic {
    type Error = AStarError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "haversine" => Ok(Self::Haversine),
            "equirectangular" => Ok(Self::Equirectangular),
            _ => Err(AStarError::UnknownHeuristic(value.to_owned())),
        }
    }
}

/// Input validation for point-to-point A*. Positive infinite edge costs are
/// allowed, representing closed links. NaN and negative costs are rejected.
#[derive(Clone, Debug, PartialEq)]
pub enum AStarError {
    Graph(GraphError),
    CoordinateCount { expected: usize, actual: usize },
    InvalidCoordinate { node_id: i64 },
    InvalidCost { edge_id: usize },
    UnknownHeuristic(String),
}

impl std::fmt::Display for AStarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Graph(e) => e.fmt(f),
            Self::CoordinateCount { expected, actual } => {
                write!(f, "A* needs {expected} node coordinates, received {actual}")
            }
            Self::InvalidCoordinate { node_id } => {
                write!(
                    f,
                    "node {node_id} needs finite latitude/longitude in degrees within [-90, 90] and [-180, 180]"
                )
            }
            Self::InvalidCost { edge_id } => {
                write!(f, "edge {edge_id} has a NaN or negative A* distance cost")
            }
            Self::UnknownHeuristic(name) => write!(f, "unknown A* heuristic {name:?}"),
        }
    }
}

impl std::error::Error for AStarError {}

impl From<GraphError> for AStarError {
    fn from(value: GraphError) -> Self {
        Self::Graph(value)
    }
}

/// Point-to-point A* output. Labels include tentative nodes still in the
/// heap at destination exit, just as upstream does. These arrays are not a
/// complete shortest-path tree. No skims or reached-first order are computed.
#[derive(Clone, Debug, PartialEq)]
pub struct AStarResults {
    /// Node-index predecessors, including upstream's extra sentinel slot.
    pub predecessors: Vec<i64>,
    /// Directed edge IDs, including upstream's extra sentinel slot.
    pub connectors: Vec<i64>,
    /// None for an unreachable destination or origin equal to destination.
    pub path: Option<SinglePath>,
}

// Ported from AequilibraE 1.7.2, basic_path_finding.pyx:401-456.
// Copyright (c) 2014-, AequilibraE Developers. MIT with added clause;
// full notice: licenses/AequilibraE-MIT-with-clause.txt. The shared heap
// retains François Pacull's MIT notice in heap.rs.
impl AStarHeuristic {
    fn distance(self, destination: [f64; 2], node: [f64; 2]) -> f64 {
        use tm_core::math::{cos, sin, sqrt};
        let deg2rad = std::f64::consts::PI / 180.0;
        let [lat1, lon1] = destination.map(|v| v * deg2rad);
        let [lat2, lon2] = node.map(|v| v * deg2rad);
        match self {
            Self::Haversine => {
                let sin_dlat = sin((lat2 - lat1) / 2.0);
                let sin_dlon = sin((lon2 - lon1) / 2.0);
                let a = sin_dlat * sin_dlat + cos(lat1) * cos(lat2) * sin_dlon * sin_dlon;
                // No clipping or speed scaling upstream. asin uses the same
                // existing software libm dependency as the transit kernels.
                2.0 * 6_371_000.0 * libm::asin(sqrt(a))
            }
            Self::Equirectangular => {
                let x = (lon2 - lon1) * cos((lat1 + lat2) / 2.0);
                let y = lat2 - lat1;
                6_371_000.0 * sqrt(x * x + y * y)
            }
        }
    }
}

impl Graph {
    /// Point-to-point A* matching AequilibraE 1.7.2 `PathResults.compute_path`
    /// with `a_star=True` (`AoN.pyx:244-281`, `basic_path_finding.pyx:458-545`).
    ///
    /// `coordinates[i]` is `[latitude, longitude]` in degrees for node
    /// `self.all_nodes[i]`, not a node-ID-indexed array. `distance_field`
    /// must hold distances in metres. Heuristics are not scaled for travel
    /// time or generalized cost. Units and heuristic admissibility cannot
    /// be inferred or validated from a field name. Equirectangular, including
    /// paths across the antimeridian, need not be optimal. Haversine needs
    /// edge costs at least as large as the corresponding spherical distances.
    ///
    /// Uses the full directed graph and respects centroid blocking. Strict
    /// cost improvement and the upstream 4-ary heap determine ties. Scanned
    /// nodes can reopen. No skims are computed. The origin's own path is None,
    /// matching a freshly prepared upstream PathResults object.
    pub fn shortest_path_a_star(
        &self,
        origin: i64,
        destination: i64,
        distance_field: &str,
        coordinates: &[[f64; 2]],
        heuristic: AStarHeuristic,
    ) -> Result<AStarResults, AStarError> {
        let origin_index = self
            .node_index(origin)
            .ok_or(GraphError::UnknownNode(origin))?;
        let destination_index = self
            .node_index(destination)
            .ok_or(GraphError::UnknownNode(destination))?;
        let costs = self.field(distance_field)?;
        if coordinates.len() != self.num_nodes {
            return Err(AStarError::CoordinateCount {
                expected: self.num_nodes,
                actual: coordinates.len(),
            });
        }
        for (i, &[lat, lon]) in coordinates.iter().enumerate() {
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                return Err(AStarError::InvalidCoordinate {
                    node_id: self.all_nodes[i],
                });
            }
        }
        for (edge_id, &cost) in costs.iter().enumerate() {
            if cost.is_nan() || cost < 0.0 {
                return Err(AStarError::InvalidCost { edge_id });
            }
        }
        let m = self.num_nodes + 1;
        let mut predecessors = vec![-1; m];
        let mut connectors = vec![-1; m];
        let mut scores = vec![f64::INFINITY; m];
        let mut pq = PriorityQueue::new(m);
        let mut heads = self.edges.b_node.clone();
        if self.block_centroid_flows {
            blocking_centroid_flows(
                0,
                origin_index,
                self.num_zones,
                &self.fs,
                &mut heads,
                &self.edges.b_node,
            );
        }
        // Upstream inserts the origin with key zero, without a heuristic (:514).
        pq.insert(origin_index, 0.0);
        scores[origin_index] = 0.0;
        while pq.size > 0 {
            let current = pq.extract_min();
            if current == destination_index {
                break;
            }
            for edge in edge_range(&self.fs, current) {
                let neighbour = heads[edge] as usize;
                let tentative = scores[current] + costs[edge];
                // Strict improvement retains the first connector on ties (:529).
                if tentative < scores[neighbour] {
                    predecessors[neighbour] = current as i64;
                    connectors[neighbour] = self.edges.id[edge];
                    scores[neighbour] = tentative;
                    let key = tentative
                        + heuristic
                            .distance(coordinates[destination_index], coordinates[neighbour]);
                    // Reopen scanned nodes, unlike Dijkstra (:536-540).
                    if pq.elements[neighbour].state != ElementState::InHeap {
                        pq.insert(neighbour, key);
                    } else {
                        pq.decrease_key(neighbour, key);
                    }
                }
            }
        }
        let tree = PathTree {
            origin,
            origin_index,
            predecessors,
            connectors,
            reached_first: Vec::new(),
            skim_fields: Vec::new(),
            skims: Vec::new(),
        };
        let path = self.path_in_tree(&tree, destination, distance_field)?;
        Ok(AStarResults {
            predecessors: tree.predecessors,
            connectors: tree.connectors,
            path,
        })
    }

    /// Shortest-path tree from `origin` (a node ID) minimizing `cost_field`,
    /// with `skim_fields` accumulated along the tree. Mirrors
    /// `PathResults.compute_path(origin, dest)` without early exit or A*
    /// (`AoN.pyx:194-316`), including centroid blocking when the graph has it on.
    pub fn shortest_path_tree(
        &self,
        origin: i64,
        cost_field: &str,
        skim_fields: &[&str],
    ) -> Result<PathTree, GraphError> {
        self.path_tree(origin, None, cost_field, skim_fields)
    }

    /// `PathResults.compute_path(origin, destination, early_exit=True)` with
    /// Dijkstra (`AoN.pyx:254-297`): the tree stops growing once
    /// `destination` is scanned, and nodes still in the heap then are marked
    /// unreachable. Labels of scanned nodes, and the destination's path,
    /// equal the full tree's. For distance-based A*, see
    /// [`Graph::shortest_path_a_star`].
    pub fn shortest_path_early_exit(
        &self,
        origin: i64,
        destination: i64,
        cost_field: &str,
        skim_fields: &[&str],
    ) -> Result<PathTree, GraphError> {
        let d = self
            .node_index(destination)
            .ok_or(GraphError::UnknownNode(destination))?;
        self.path_tree(origin, Some(d), cost_field, skim_fields)
    }

    /// The path to `destination` in `tree` (`AoN.pyx:322-347`), or `None`
    /// when the tree does not reach it. Mileposts use `cost_field`.
    pub fn path_in_tree(
        &self,
        tree: &PathTree,
        destination: i64,
        cost_field: &str,
    ) -> Result<Option<SinglePath>, GraphError> {
        let cost = self.field(cost_field)?;
        let mut d = self
            .node_index(destination)
            .ok_or(GraphError::UnknownNode(destination))?;
        if tree.predecessors[d] < 0 {
            // Upstream leaves the origin's own path unset as well (:325-326).
            return Ok(None);
        }
        let (mut links, mut dirs, mut nodes, mut miles) =
            (Vec::new(), Vec::new(), vec![d], Vec::new());
        while d != tree.origin_index {
            let p = tree.predecessors[d] as usize;
            let c = tree.connectors[d] as usize;
            links.push(self.edges.link_id[c]);
            dirs.push(self.edges.direction[c]);
            miles.push(cost[c]);
            nodes.push(p);
            d = p;
        }
        links.reverse();
        dirs.reverse();
        miles.push(0.0);
        miles.reverse();
        let mut acc = 0.0;
        let mileposts = miles
            .iter()
            .map(|&m| {
                acc += m;
                acc
            })
            .collect();
        Ok(Some(SinglePath {
            links,
            directions: dirs,
            nodes: nodes.iter().rev().map(|&i| self.all_nodes[i]).collect(),
            mileposts,
        }))
    }

    fn path_tree(
        &self,
        origin: i64,
        early_exit_to: Option<usize>,
        cost_field: &str,
        skim_fields: &[&str],
    ) -> Result<PathTree, GraphError> {
        let origin_index = self
            .node_index(origin)
            .ok_or(GraphError::UnknownNode(origin))?;
        let cost = self.field(cost_field)?;
        let skim_cols: Vec<&[f64]> = skim_fields
            .iter()
            .map(|f| self.field(f))
            .collect::<Result<_, _>>()?;
        let nskims = skim_cols.len();
        // graph.skims has len(skim_fields) + 1 columns (graph.py:474).
        let gstride = nskims + 1;
        let graph_skims = stack_columns(&skim_cols, self.num_links, gstride);

        // PathResults arrays have num_nodes + 1 entries (path_results.py prepare).
        let m = self.num_nodes + 1;
        let mut pred = vec![-1i64; m];
        let mut conn = vec![-1i64; m];
        let mut reached = vec![-1i64; m];
        let mut b_nodes = self.edges.b_node.clone();
        // AoN.pyx:254-258: a destination mask only for early exit without A*.
        let mut destinations = match early_exit_to {
            Some(d) => {
                let mut m = vec![false; self.num_nodes];
                m[d] = true;
                m
            }
            None => vec![false; 1],
        };

        if self.block_centroid_flows {
            blocking_centroid_flows(
                0,
                origin_index,
                self.num_zones,
                &self.fs,
                &mut b_nodes,
                &self.edges.b_node,
            );
        }
        let w = path_finding(
            origin_index,
            &mut destinations,
            if early_exit_to.is_some() { 1 } else { -1 },
            cost,
            &b_nodes,
            &self.fs,
            &mut pred,
            &self.edges.id,
            &mut conn,
            &mut reached,
        );
        let mut node_skims = vec![f64::INFINITY; m * nskims];
        if nskims > 0 {
            // Connectors hold edge ids, and upstream indexes graph.skims rows by them (AoN.pyx:299-307).
            skim_single_path(
                origin_index,
                self.num_nodes,
                nskims,
                &mut node_skims,
                &pred,
                &conn,
                &graph_skims,
                gstride,
                &reached,
                w,
            );
            // path_results.py:202-205 (`__skim_path`): any skim above twice the
            // graph's total cost is set to infinity, whatever the skim's unit.
            let graph_sum = 2.0 * crate::numsum::np_sum(cost);
            for v in node_skims.iter_mut() {
                if *v > graph_sum {
                    *v = f64::INFINITY;
                }
            }
        }
        if self.block_centroid_flows {
            blocking_centroid_flows(
                1,
                origin_index,
                self.num_zones,
                &self.fs,
                &mut b_nodes,
                &self.edges.b_node,
            );
        }
        Ok(PathTree {
            origin,
            origin_index,
            predecessors: pred,
            connectors: conn,
            reached_first: reached,
            skim_fields: skim_fields.iter().map(|s| s.to_lowercase()).collect(),
            skims: node_skims,
        })
    }

    /// Skim matrices between all centroids on the compact graph, minimizing
    /// `cost_field` (`NetworkSkimming.execute`, `network_skimming.py:68-90`,
    /// and `skimming_single_origin`, `AoN.pyx:409-502`). Rows of centroids
    /// that upstream skips (not connected) stay NaN, as AequilibraE matrices
    /// start filled with NaN.
    pub fn skim(&self, cost_field: &str, skim_fields: &[&str]) -> Result<SkimMatrix, GraphError> {
        let compact_cost = self.compact_field(cost_field)?;
        let skim_cols: Vec<Vec<f64>> = skim_fields
            .iter()
            .map(|f| self.compact_field(f))
            .collect::<Result<_, _>>()?;
        let names = skim_fields.iter().map(|s| s.to_lowercase()).collect();
        Ok(self.skim_compact(&compact_cost, &skim_cols, names))
    }

    /// The skimming loop of [`Graph::skim`] on a given compact cost and
    /// compact skim columns (each `compact.num_links + 1` long).
    pub(crate) fn skim_compact(
        &self,
        compact_cost: &[f64],
        skim_cols: &[Vec<f64>],
        names: Vec<String>,
    ) -> SkimMatrix {
        let nskims = skim_cols.len();
        let gstride = nskims + 1;
        let refs: Vec<&[f64]> = skim_cols.iter().map(Vec::as_slice).collect();
        let compact_skims = stack_columns(&refs, self.compact.num_links + 1, gstride);
        let zones = self.num_zones;
        let mut values = vec![f64::NAN; zones * zones * nskims];

        let nodes = self.compact.num_nodes + 1;
        let mut pred = vec![0i64; nodes];
        let mut conn = vec![0i64; nodes];
        let mut reached = vec![0i64; nodes];
        let mut b_nodes = self.compact.b_node.clone();
        let mut node_skims = vec![0.0f64; nodes * nskims];
        let mut destinations: Vec<bool> = Vec::new();

        for &orig in &self.centroids {
            let i = self.nodes_to_indices[orig as usize];
            if i < 0
                || i as usize >= self.nodes_to_indices.len()
                || self.fs[i as usize] == self.fs[i as usize + 1]
            {
                continue;
            }
            let origin_index = self.compact.nodes_to_indices[orig as usize];
            if origin_index < 0
                || self.compact.fs[origin_index as usize]
                    == self.compact.fs[origin_index as usize + 1]
            {
                // Upstream raises inside a worker thread and the row stays untouched.
                continue;
            }
            let origin_index = origin_index as usize;
            if self.block_centroid_flows {
                blocking_centroid_flows(
                    0,
                    origin_index,
                    zones,
                    &self.compact.fs,
                    &mut b_nodes,
                    &self.compact.b_node,
                );
            }
            let w = path_finding(
                origin_index,
                &mut destinations,
                -1,
                compact_cost,
                &b_nodes,
                &self.compact.fs,
                &mut pred,
                &self.compact.id,
                &mut conn,
                &mut reached,
            );
            skim_single_path(
                origin_index,
                nodes,
                nskims,
                &mut node_skims,
                &pred,
                &conn,
                &compact_skims,
                gstride,
                &reached,
                w,
            );
            let base = origin_index * zones * nskims;
            values[base..base + zones * nskims].copy_from_slice(&node_skims[..zones * nskims]);
            if self.block_centroid_flows {
                blocking_centroid_flows(
                    1,
                    origin_index,
                    zones,
                    &self.compact.fs,
                    &mut b_nodes,
                    &self.compact.b_node,
                );
            }
        }
        SkimMatrix {
            index: self.centroids.clone(),
            fields: names,
            values,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{GraphOptions, LinkRecord, Network};

    /// Square 1-2-4 and 1-3-4 with equal costs, plus 3 -> 2.
    fn diamond(block: bool) -> Graph {
        let links = [
            (1, 1, 2, 1.0),
            (2, 1, 3, 1.0),
            (3, 2, 4, 1.0),
            (4, 3, 4, 1.0),
            (5, 3, 2, 0.5),
        ];
        let net = Network {
            fields: vec!["t".into()],
            links: links
                .iter()
                .map(|&(id, a, b, t)| LinkRecord {
                    link_id: id,
                    a_node: a,
                    b_node: b,
                    direction: 1,
                    modes: "c".into(),
                    ab: vec![t],
                    ba: vec![t],
                })
                .collect(),
        };
        let opts = GraphOptions {
            block_centroid_flows: block,
            ..Default::default()
        };
        Graph::build(&net, &[1, 2, 3, 4], opts).unwrap()
    }

    #[test]
    fn ties_keep_the_first_label() {
        let g = diamond(false);
        let t = g.shortest_path_tree(1, "t", &["t"]).unwrap();
        // Node 4 (index 3) is reached at cost 2 via 2 and via 3; the first
        // label (from node 2, scanned first) is kept because 2 + 1 is not < 2.
        assert_eq!(t.predecessors[3], 1);
        assert_eq!(t.skim(3, 0), 2.0);
        assert_eq!(t.reached_first[0], 0);
    }

    #[test]
    fn centroid_blocking_stops_paths_through_other_centroids() {
        let g = diamond(true);
        let t = g.shortest_path_tree(1, "t", &["t"]).unwrap();
        // Nodes 2 and 3 are centroids, so nothing passes through them to node 4.
        assert_eq!(t.predecessors[3], -1);
        assert_eq!(t.skim(3, 0), f64::INFINITY);
        let s = g.skim("t", &["t"]).unwrap();
        assert_eq!(s.get(0, 0, 3), f64::INFINITY);
        assert_eq!(s.get(0, 2, 3), 1.0);
    }
}

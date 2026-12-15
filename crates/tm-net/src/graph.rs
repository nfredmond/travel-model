//! Graph build, ported from AequilibraE 1.7.2 `paths/graph.py`,
//! `paths/cython/graph_building.pyx`, and `project/network/network.py:296-356`.
//!
//! A [`Network`] is the links table: one record per link, with numeric
//! attributes for the AB and BA directions. [`Network::for_mode`] makes the
//! per-mode copy upstream builds (links that do not allow the mode become
//! self-loops). [`Graph::build`] turns a network and a centroid list into the
//! directed graph, the forward star, `__supernet_id__`, and the compact graph
//! with its crosswalk (`__compressed_id__`).
//!
//! Compression status: dead-end removal (`_remove_dead_ends`) is ported in
//! full. Degree-two link contraction (`_build_compressed_graph`) is **not**
//! ported. [`Graph::build`] detects when upstream would contract links and
//! then either returns [`GraphError::ContractionNotImplemented`] or, with
//! [`Contraction::Skip`], builds a compact graph without contraction (paths
//! and loads are the same, but compact arrays differ from upstream's). Sioux
//! Falls has no contractible links because every node is a centroid.

use std::collections::{HashMap, VecDeque};
use std::fmt;

/// Fields every network must have (`graph.py:65`).
const REQUIRED_FIELDS: [&str; 5] = ["link_id", "a_node", "b_node", "direction", "id"];

/// Errors from building a network or a graph.
#[derive(Clone, Debug, PartialEq)]
pub enum GraphError {
    /// `"link_id" field not unique` (`graph.py:583-584`).
    DuplicateLinkId(i64),
    /// Link IDs must be positive: the compact-graph crosswalk keys links by
    /// `link_id * direction` (`graph_building.pyx:381-397`).
    NonPositiveLinkId(i64),
    /// Node IDs index arrays upstream and must be non-negative.
    NegativeNodeId(i64),
    /// `"direction" field not limited to (-1,0,1) values` (`graph.py:587-588`).
    BadDirection { link_id: i64, direction: i8 },
    /// A field with `_ab` and no `_ba` partner, or the reverse (`graph.py:371-380`).
    UnpairedDirectionalField(String),
    /// Column lengths differ.
    ColumnLength(String),
    /// This port requires at least one centroid (upstream builds no compact graph without them).
    NoCentroids,
    /// `Centroid IDs need to be positive` (`graph.py:180-181`).
    NonPositiveCentroid(i64),
    /// `Centroid IDs are not unique` (`graph.py:182-183`).
    DuplicateCentroid(i64),
    /// A field name that the graph does not have.
    UnknownField(String),
    /// A node ID that is not in the graph.
    UnknownNode(i64),
    /// Upstream would contract degree-two links here, which this port does not do yet.
    ContractionNotImplemented { candidate_links: usize },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::DuplicateLinkId(id) => write!(f, "link_id {id} is not unique"),
            GraphError::NonPositiveLinkId(id) => write!(f, "link_id {id} must be positive"),
            GraphError::NegativeNodeId(id) => write!(f, "node ID {id} must not be negative"),
            GraphError::BadDirection { link_id, direction } => {
                write!(
                    f,
                    "link {link_id} has direction {direction}; direction must be -1, 0, or 1"
                )
            }
            GraphError::UnpairedDirectionalField(name) => {
                write!(f, "field {name} has no partner for the other direction")
            }
            GraphError::ColumnLength(name) => write!(f, "column {name} has the wrong length"),
            GraphError::NoCentroids => write!(f, "at least one centroid is required"),
            GraphError::NonPositiveCentroid(id) => write!(f, "centroid ID {id} must be positive"),
            GraphError::DuplicateCentroid(id) => write!(f, "centroid ID {id} is repeated"),
            GraphError::UnknownField(name) => write!(f, "the graph has no field {name}"),
            GraphError::UnknownNode(id) => write!(f, "node {id} is not in the graph"),
            GraphError::ContractionNotImplemented { candidate_links } => write!(
                f,
                "AequilibraE would contract {candidate_links} links at degree-two nodes; that compression is not ported yet \
                 (use Contraction::Skip to build without it)"
            ),
        }
    }
}

impl std::error::Error for GraphError {}

/// One row of the links table.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkRecord {
    pub link_id: i64,
    pub a_node: i64,
    pub b_node: i64,
    /// 1 for A to B only, -1 for B to A only, 0 for both.
    pub direction: i8,
    /// Mode IDs allowed on the link, for example `"cMT"`.
    pub modes: String,
    /// Attribute values for travel from A to B, in [`Network::fields`] order.
    pub ab: Vec<f64>,
    /// Attribute values for travel from B to A, in [`Network::fields`] order.
    pub ba: Vec<f64>,
}

/// The links table: numeric fields shared by every link, and the links in
/// table order (the order upstream reads them from the project database).
#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub fields: Vec<String>,
    pub links: Vec<LinkRecord>,
}

impl Network {
    /// Build a network from table columns. Numeric `columns` follow
    /// upstream's naming rules (`graph.py:367-384`): a column `x_ab` must have
    /// a partner `x_ba` and becomes the directional field `x`; any other
    /// column applies to both directions. Names are lowercased, as upstream
    /// does when a network is assigned (`graph.py:660-663`).
    pub fn from_columns(
        link_id: Vec<i64>,
        a_node: Vec<i64>,
        b_node: Vec<i64>,
        direction: Vec<i8>,
        modes: Vec<String>,
        columns: Vec<(String, Vec<f64>)>,
    ) -> Result<Network, GraphError> {
        let n = link_id.len();
        for (name, len) in [
            ("a_node", a_node.len()),
            ("b_node", b_node.len()),
            ("direction", direction.len()),
            ("modes", modes.len()),
        ] {
            if len != n {
                return Err(GraphError::ColumnLength(name.to_string()));
            }
        }
        let columns: Vec<(String, Vec<f64>)> = columns
            .into_iter()
            .map(|(k, v)| (k.to_lowercase(), v))
            .collect();
        let by_name: HashMap<&str, usize> = columns
            .iter()
            .enumerate()
            .map(|(i, (k, _))| (k.as_str(), i))
            .collect();
        // (field name, ab column, ba column)
        let mut spec: Vec<(String, usize, usize)> = Vec::new();
        for (i, (name, values)) in columns.iter().enumerate() {
            if values.len() != n {
                return Err(GraphError::ColumnLength(name.clone()));
            }
            let stem = if name.len() >= 3 {
                &name[..name.len() - 3]
            } else {
                ""
            };
            if REQUIRED_FIELDS.contains(&name.as_str()) || REQUIRED_FIELDS.contains(&stem) {
                continue;
            }
            if name.ends_with("_ab") {
                match by_name.get(format!("{stem}_ba").as_str()) {
                    Some(&j) => spec.push((stem.to_string(), i, j)),
                    None => return Err(GraphError::UnpairedDirectionalField(name.clone())),
                }
            } else if name.ends_with("_ba") {
                if !by_name.contains_key(format!("{stem}_ab").as_str()) {
                    return Err(GraphError::UnpairedDirectionalField(name.clone()));
                }
            } else {
                spec.push((name.clone(), i, i));
            }
        }
        let links = (0..n)
            .map(|r| LinkRecord {
                link_id: link_id[r],
                a_node: a_node[r],
                b_node: b_node[r],
                direction: direction[r],
                modes: modes[r].clone(),
                ab: spec.iter().map(|&(_, i, _)| columns[i].1[r]).collect(),
                ba: spec.iter().map(|&(_, _, j)| columns[j].1[r]).collect(),
            })
            .collect();
        Ok(Network {
            fields: spec.into_iter().map(|(name, _, _)| name).collect(),
            links,
        })
    }

    /// The per-mode copy of the network: every link whose `modes` does not
    /// contain `mode` gets `b_node = a_node` (`network.py:340-343`). Those
    /// links stay in the graph as self-loops.
    pub fn for_mode(&self, mode: &str) -> Network {
        let mut out = self.clone();
        for link in &mut out.links {
            if !link.modes.contains(mode) {
                link.b_node = link.a_node;
            }
        }
        out
    }

    /// `Graph.exclude_links` (`graph.py:348-364`): the network with each listed
    /// link's B node set to its A node, so no path can use it, and the listed
    /// IDs that are not in the network (upstream logs a warning when there
    /// are any). Upstream then prepares the graph again with the same
    /// centroids and centroid blocking; here the caller does that by passing
    /// the result to [`Graph::build`].
    pub fn exclude_links(&self, links: &[i64]) -> (Network, Vec<i64>) {
        let wanted: std::collections::BTreeSet<i64> = links.iter().copied().collect();
        let mut out = self.clone();
        let mut found = std::collections::BTreeSet::new();
        for link in &mut out.links {
            if wanted.contains(&link.link_id) {
                link.b_node = link.a_node;
                found.insert(link.link_id);
            }
        }
        let missing = wanted.difference(&found).copied().collect();
        (out, missing)
    }

    /// `__network_error_checking__` (`graph.py:573-591`), plus the ID sign
    /// rules this port relies on.
    fn check(&self) -> Result<(), GraphError> {
        let mut seen = std::collections::HashSet::new();
        for link in &self.links {
            if !seen.insert(link.link_id) {
                return Err(GraphError::DuplicateLinkId(link.link_id));
            }
            if link.link_id <= 0 {
                return Err(GraphError::NonPositiveLinkId(link.link_id));
            }
            if !(-1..=1).contains(&link.direction) {
                return Err(GraphError::BadDirection {
                    link_id: link.link_id,
                    direction: link.direction,
                });
            }
            for node in [link.a_node, link.b_node] {
                if node < 0 {
                    return Err(GraphError::NegativeNodeId(node));
                }
            }
        }
        Ok(())
    }
}

/// What to do when upstream would contract degree-two links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contraction {
    /// Match upstream; return [`GraphError::ContractionNotImplemented`] when
    /// contraction would change the compact graph.
    Upstream,
    /// Build the compact graph without contraction. Paths, skims, and loads
    /// are unchanged, but compact arrays and `__compressed_id__` differ from
    /// upstream's on networks with contractible links.
    Skip,
}

/// Options for [`Graph::build`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphOptions {
    /// `prepare_graph(remove_dead_ends=...)`, default true (`graph.py:153`).
    pub remove_dead_ends: bool,
    /// `set_blocked_centroid_flows(...)`. Upstream's network builder sets it
    /// to true (`network.py:347`).
    pub block_centroid_flows: bool,
    pub contraction: Contraction,
}

impl Default for GraphOptions {
    fn default() -> Self {
        GraphOptions {
            remove_dead_ends: true,
            block_centroid_flows: true,
            contraction: Contraction::Upstream,
        }
    }
}

/// The directed graph's edges (upstream `graph.graph`), in upstream row order:
/// sorted by `(a_node, b_node)`, ties by `(link_id, direction)`.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeTable {
    pub link_id: Vec<i64>,
    /// Tail node index.
    pub a_node: Vec<i64>,
    /// Head node index.
    pub b_node: Vec<i64>,
    /// 1 for an edge in the link's A to B direction, -1 for B to A.
    pub direction: Vec<i8>,
    /// `id`: position after the first `(a_node, b_node)` sort (`graph.py:279`).
    pub id: Vec<i64>,
    /// `__supernet_id__`: rank by `(link_id, direction)`, the same across modes (`graph.py:201-202`).
    pub supernet_id: Vec<i64>,
    /// `__compressed_id__`: the compact edge each edge maps to, or
    /// `compact.num_links` for edges dropped from the compact graph.
    pub compressed_id: Vec<i64>,
    /// Numeric attributes, one vector per field in [`Graph::field_names`] order.
    pub fields: Vec<Vec<f64>>,
}

/// The compact graph used for skimming and assignment (upstream `compact_*`).
#[derive(Clone, Debug, PartialEq)]
pub struct CompactGraph {
    pub num_nodes: usize,
    pub num_links: usize,
    pub all_nodes: Vec<i64>,
    pub nodes_to_indices: Vec<i64>,
    pub fs: Vec<i64>,
    pub link_id: Vec<i64>,
    pub a_node: Vec<i64>,
    pub b_node: Vec<i64>,
    pub direction: Vec<i8>,
    pub id: Vec<i64>,
}

/// A directed graph prepared for a set of centroids (upstream `Graph` after
/// `prepare_graph`).
#[derive(Clone, Debug, PartialEq)]
pub struct Graph {
    pub field_names: Vec<String>,
    pub num_nodes: usize,
    pub num_links: usize,
    pub num_zones: usize,
    /// Centroid node IDs, in the order given; they take node indices `0..num_zones`.
    pub centroids: Vec<i64>,
    /// Node ID for each node index.
    pub all_nodes: Vec<i64>,
    /// Node index for each node ID, -1 where absent.
    pub nodes_to_indices: Vec<i64>,
    /// Forward star: edges leaving node index `i` are rows `fs[i]..fs[i + 1]`.
    /// Upstream never back-fills `fs[0]`, so it is -1 when the first centroid
    /// has no outgoing edge (`graph.py:285-287`); kernels treat that as empty.
    pub fs: Vec<i64>,
    pub edges: EdgeTable,
    pub compact: CompactGraph,
    /// Link IDs of edges removed as dead ends, in edge order (may repeat).
    pub dead_end_links: Vec<i64>,
    pub block_centroid_flows: bool,
}

/// One directed row before field values are attached.
#[derive(Clone, Copy, Debug)]
struct Row {
    link_id: i64,
    a: i64,
    b: i64,
    dir: i8,
    /// Index of the source link in the input table.
    src: usize,
    id: i64,
}

struct Directed {
    all_nodes: Vec<i64>,
    nodes_to_indices: Vec<i64>,
    fs: Vec<i64>,
    rows: Vec<Row>,
}

/// `_build_directed_graph` (`graph.py:223-298`) on `(link_id, a, b, direction)` tuples.
fn build_directed(links: &[(i64, i64, i64, i8)], centroids: &[i64]) -> Directed {
    let mut rows: Vec<Row> = Vec::with_capacity(2 * links.len());
    // Rows for direction != -1 keep their nodes and get direction 1 (graph.py:247-255).
    for (k, &(link_id, a, b, dir)) in links.iter().enumerate() {
        if dir != -1 {
            rows.push(Row {
                link_id,
                a,
                b,
                dir: 1,
                src: k,
                id: 0,
            });
        }
    }
    // Rows for direction != 1 swap nodes and get direction -1 (graph.py:236-244).
    for (k, &(link_id, a, b, dir)) in links.iter().enumerate() {
        if dir != 1 {
            rows.push(Row {
                link_id,
                a: b,
                b: a,
                dir: -1,
                src: k,
                id: 0,
            });
        }
    }

    // Centroids first, then the remaining nodes in ascending ID order (graph.py:260-267).
    let mut nodes: Vec<i64> = rows.iter().flat_map(|r| [r.a, r.b]).collect();
    nodes.sort_unstable();
    nodes.dedup();
    let centroid_set: std::collections::HashSet<i64> = centroids.iter().copied().collect();
    let mut all_nodes: Vec<i64> = centroids.to_vec();
    all_nodes.extend(nodes.into_iter().filter(|n| !centroid_set.contains(n)));
    let num_nodes = all_nodes.len();

    let max_node = all_nodes.iter().copied().max().unwrap_or(0);
    let mut nodes_to_indices = vec![-1i64; max_node as usize + 1];
    for (i, &n) in all_nodes.iter().enumerate() {
        nodes_to_indices[n as usize] = i as i64;
    }
    for r in &mut rows {
        r.a = nodes_to_indices[r.a as usize];
        r.b = nodes_to_indices[r.b as usize];
    }
    // pandas sorts on two columns with np.lexsort, which is stable (graph.py:277).
    rows.sort_by_key(|r| (r.a, r.b));
    for (i, r) in rows.iter_mut().enumerate() {
        r.id = i as i64;
    }

    // Forward star from the first occurrence of each tail node (graph.py:280-287).
    let mut fs = vec![-1i64; num_nodes + 1];
    for (p, r) in rows.iter().enumerate() {
        let a = r.a as usize;
        if fs[a] == -1 {
            fs[a] = p as i64;
        }
    }
    fs[num_nodes] = rows.len() as i64;
    // Upstream loops i = num_nodes down to 2, so fs[0] is never back-filled.
    for i in (2..=num_nodes).rev() {
        if fs[i - 1] == -1 {
            fs[i - 1] = fs[i];
        }
    }
    Directed {
        all_nodes,
        nodes_to_indices,
        fs,
        rows,
    }
}

/// Edge range of a node in a forward star. Upstream casts both ends to
/// `size_t` (`basic_path_finding.pyx:335`), so a -1 start gives an empty range.
#[inline]
pub(crate) fn edge_range(fs: &[i64], node: usize) -> std::ops::Range<usize> {
    let start = fs[node];
    let end = fs[node + 1];
    if start < 0 || end < start {
        0..0
    } else {
        start as usize..end as usize
    }
}

/// `_remove_dead_ends` (`graph_building.pyx:13-127`), ported in full.
fn remove_dead_ends(
    fs: &[i64],
    num_nodes: usize,
    b_nodes: &[i64],
    in_degree: &mut [i64],
    out_degree: &mut [i64],
    burnt_links: &mut [bool],
) {
    let mut q: VecDeque<usize> = VecDeque::new();
    for starting_node_idx in 0..num_nodes {
        q.push_back(starting_node_idx);
        while let Some(node_idx) = q.pop_front() {
            // Skip centroids (marked with negative degrees), isolated nodes, and
            // nodes with only incoming edges (graph_building.pyx:47-56).
            if in_degree[node_idx] < 0
                || out_degree[node_idx] < 0
                || (in_degree[node_idx] == 0 && out_degree[node_idx] == 0)
                || (in_degree[node_idx] > 0 && out_degree[node_idx] == 0)
            {
                continue;
            }

            // Expansion
            if in_degree[node_idx] == 0 && out_degree[node_idx] > 0 {
                for link_idx in edge_range(fs, node_idx) {
                    if !burnt_links[link_idx] {
                        burnt_links[link_idx] = true;
                        in_degree[b_nodes[link_idx] as usize] -= 1;
                        out_degree[node_idx] -= 1;
                        q.push_back(b_nodes[link_idx] as usize);
                    }
                }
                continue;
            }

            // Propagation: are all unburnt outgoing edges to the same node?
            let mut b_node: i64 = -1;
            let mut all_same = true;
            for link_idx in edge_range(fs, node_idx) {
                if burnt_links[link_idx] {
                    continue;
                }
                if b_node == -1 {
                    b_node = b_nodes[link_idx];
                } else if b_node != b_nodes[link_idx] {
                    all_same = false;
                    break;
                }
            }
            if !all_same {
                continue;
            }
            // `for ... else` with every outgoing edge burnt leaves b_node = -1;
            // upstream would then read graph_fs[-1] (no wraparound check). That
            // cannot happen here because out_degree > 0 implies an unburnt edge.
            let bn = b_node as usize;
            let mut incoming = in_degree[node_idx];
            for link_idx in edge_range(fs, bn) {
                if !burnt_links[link_idx] && b_nodes[link_idx] == node_idx as i64 {
                    incoming -= 1;
                }
            }
            if incoming != 0 {
                continue;
            }
            for link_idx in edge_range(fs, node_idx) {
                if !burnt_links[link_idx] {
                    burnt_links[link_idx] = true;
                    in_degree[bn] -= 1;
                    out_degree[node_idx] -= 1;
                }
            }
            for link_idx in edge_range(fs, bn) {
                if !burnt_links[link_idx] && b_nodes[link_idx] == node_idx as i64 {
                    burnt_links[link_idx] = true;
                    in_degree[node_idx] -= 1;
                    out_degree[bn] -= 1;
                }
            }
            q.push_back(bn);
        }
    }
}

impl Graph {
    /// `Graph.prepare_graph(centroids, remove_dead_ends)` followed by
    /// `set_blocked_centroid_flows` (`graph.py:153-221`, `graph_building.pyx:229-405`).
    pub fn build(
        network: &Network,
        centroids: &[i64],
        options: GraphOptions,
    ) -> Result<Graph, GraphError> {
        network.check()?;
        if centroids.is_empty() {
            return Err(GraphError::NoCentroids);
        }
        let mut seen = std::collections::HashSet::new();
        for &c in centroids {
            if c <= 0 {
                return Err(GraphError::NonPositiveCentroid(c));
            }
            if !seen.insert(c) {
                return Err(GraphError::DuplicateCentroid(c));
            }
        }

        let tuples: Vec<(i64, i64, i64, i8)> = network
            .links
            .iter()
            .map(|l| (l.link_id, l.a_node, l.b_node, l.direction))
            .collect();
        let directed = build_directed(&tuples, centroids);
        let num_nodes = directed.all_nodes.len();

        // __supernet_id__: rank by (link_id, direction), stable (graph.py:201-202);
        // then back to (a_node, b_node), stable (graph.py:203).
        let mut rows = directed.rows;
        rows.sort_by_key(|r| (r.link_id, r.dir));
        let mut supernet = Vec::with_capacity(rows.len());
        for (i, r) in rows.iter().enumerate() {
            supernet.push((*r, i as i64));
        }
        supernet.sort_by_key(|(r, _)| (r.a, r.b));

        let nfields = network.fields.len();
        let mut fields = vec![Vec::with_capacity(supernet.len()); nfields];
        for (r, _) in &supernet {
            let link = &network.links[r.src];
            let values = if r.dir == 1 { &link.ab } else { &link.ba };
            for (f, col) in fields.iter_mut().enumerate() {
                col.push(values[f]);
            }
        }
        let mut edges = EdgeTable {
            link_id: supernet.iter().map(|(r, _)| r.link_id).collect(),
            a_node: supernet.iter().map(|(r, _)| r.a).collect(),
            b_node: supernet.iter().map(|(r, _)| r.b).collect(),
            direction: supernet.iter().map(|(r, _)| r.dir).collect(),
            id: supernet.iter().map(|(r, _)| r.id).collect(),
            supernet_id: supernet.iter().map(|&(_, s)| s).collect(),
            compressed_id: Vec::new(),
            fields,
        };
        let num_links = edges.link_id.len();

        // Dead-end removal (graph_building.pyx:240-269).
        let mut dead_end_links = Vec::new();
        if options.remove_dead_ends {
            let mut in_degree = vec![0i64; num_nodes];
            let mut out_degree = vec![0i64; num_nodes];
            for i in 0..num_links {
                in_degree[edges.b_node[i] as usize] += 1;
                out_degree[edges.a_node[i] as usize] += 1;
            }
            for &c in centroids {
                let idx = directed.nodes_to_indices[c as usize] as usize;
                in_degree[idx] = -1;
                out_degree[idx] = -1;
            }
            let mut burnt = vec![false; num_links];
            remove_dead_ends(
                &directed.fs,
                num_nodes,
                &edges.b_node,
                &mut in_degree,
                &mut out_degree,
                &mut burnt,
            );
            dead_end_links = (0..num_links)
                .filter(|&i| burnt[i])
                .map(|i| edges.link_id[i])
                .collect();
        }
        // Upstream drops every link with a burnt edge, both directions (graph_building.pyx:266-267).
        let dead: std::collections::HashSet<i64> = dead_end_links.iter().copied().collect();
        let kept: Vec<(i64, i64, i64, i8)> = tuples
            .iter()
            .copied()
            .filter(|t| !dead.contains(&t.0))
            .collect();

        // Degree-two contraction candidates (graph_building.pyx:280-309).
        let max_node = kept.iter().map(|t| t.1.max(t.2)).max().unwrap_or(0);
        let mut counts = vec![
            0i64;
            (max_node as usize + 1)
                .max(centroids.iter().copied().max().unwrap_or(0) as usize + 1)
        ];
        for &(_, a, b, _) in &kept {
            counts[a as usize] += 1;
            counts[b as usize] += 1;
        }
        for &c in centroids {
            counts[c as usize] = 999;
        }
        let degree_two = |n: i64| u8::from(counts[n as usize] == 2);
        let candidate_links = kept
            .iter()
            .filter(|t| degree_two(t.1) + degree_two(t.2) == 1)
            .count();
        if candidate_links > 0 && options.contraction == Contraction::Upstream {
            return Err(GraphError::ContractionNotImplemented { candidate_links });
        }

        // Compact graph from the kept links, no contraction (graph_building.pyx:355-362).
        let compact_directed = build_directed(&kept, centroids);
        let compact = CompactGraph {
            num_nodes: compact_directed.all_nodes.len(),
            num_links: compact_directed.rows.len(),
            all_nodes: compact_directed.all_nodes,
            nodes_to_indices: compact_directed.nodes_to_indices,
            fs: compact_directed.fs,
            link_id: compact_directed.rows.iter().map(|r| r.link_id).collect(),
            a_node: compact_directed.rows.iter().map(|r| r.a).collect(),
            b_node: compact_directed.rows.iter().map(|r| r.b).collect(),
            direction: compact_directed.rows.iter().map(|r| r.dir).collect(),
            id: compact_directed.rows.iter().map(|r| r.id).collect(),
        };

        // __compressed_id__ through the key link_id * direction; unmatched edges
        // point one past the last compact edge (graph_building.pyx:384-405).
        let key_to_compact: HashMap<i64, i64> = (0..compact.num_links)
            .map(|i| {
                (
                    compact.link_id[i] * i64::from(compact.direction[i]),
                    compact.id[i],
                )
            })
            .collect();
        let missing = compact.id.iter().copied().max().map_or(0, |m| m + 1);
        edges.compressed_id = (0..num_links)
            .map(|i| {
                *key_to_compact
                    .get(&(edges.link_id[i] * i64::from(edges.direction[i])))
                    .unwrap_or(&missing)
            })
            .collect();

        Ok(Graph {
            field_names: network.fields.clone(),
            num_nodes,
            num_links,
            num_zones: centroids.len(),
            centroids: centroids.to_vec(),
            all_nodes: directed.all_nodes,
            nodes_to_indices: directed.nodes_to_indices,
            fs: directed.fs,
            edges,
            compact,
            dead_end_links,
            block_centroid_flows: options.block_centroid_flows,
        })
    }

    /// Values of a field for every edge, in edge order (`graph.graph[field]`).
    pub fn field(&self, name: &str) -> Result<&[f64], GraphError> {
        let lname = name.to_lowercase();
        self.field_names
            .iter()
            .position(|f| *f == lname)
            .map(|i| self.edges.fields[i].as_slice())
            .ok_or_else(|| GraphError::UnknownField(name.to_string()))
    }

    /// Node index of a node ID.
    pub fn node_index(&self, node_id: i64) -> Option<usize> {
        if node_id < 0 {
            return None;
        }
        self.nodes_to_indices
            .get(node_id as usize)
            .copied()
            .filter(|&i| i >= 0)
            .map(|i| i as usize)
    }

    /// A field summed onto compact edges: `groupby("__compressed_id__").sum()`
    /// placed by group rank into a zero array of length `compact.num_links + 1`
    /// (`graph.py:425-428`, `graph.py:462-472`). pandas sums groups with Kahan
    /// compensation in edge order and skips NaN.
    pub fn compact_field(&self, name: &str) -> Result<Vec<f64>, GraphError> {
        let values = self.field(name)?;
        Ok(self.aggregate_to_compact(values))
    }

    pub(crate) fn aggregate_to_compact(&self, values: &[f64]) -> Vec<f64> {
        let mut keys: Vec<i64> = self.edges.compressed_id.clone();
        keys.sort_unstable();
        keys.dedup();
        let rank: HashMap<i64, usize> = keys.iter().enumerate().map(|(i, &k)| (k, i)).collect();
        let mut sum = vec![0.0f64; keys.len()];
        let mut comp = vec![0.0f64; keys.len()];
        for (i, &v) in values.iter().enumerate() {
            if v.is_nan() {
                continue;
            }
            let g = rank[&self.edges.compressed_id[i]];
            let y = v - comp[g];
            let t = sum[g] + y;
            comp[g] = t - sum[g] - y;
            if comp[g].is_nan() {
                comp[g] = 0.0;
            }
            sum[g] = t;
        }
        let mut out = vec![0.0f64; self.compact.num_links + 1];
        for (g, s) in sum.into_iter().enumerate() {
            if g < out.len() {
                out[g] = s;
            }
        }
        out
    }

    /// `crosswalk[__supernet_id__] = __compressed_id__` (`assignment_results.py:141-144`).
    pub fn supernet_crosswalk(&self) -> Vec<i64> {
        let mut cw = vec![0i64; self.num_links];
        for i in 0..self.num_links {
            cw[self.edges.supernet_id[i] as usize] = self.edges.compressed_id[i];
        }
        cw
    }

    /// A field rearranged by `__supernet_id__`
    /// (`array[graph.__supernet_id__] = graph[field]`, `traffic_assignment.py:164-165`).
    pub fn supernet_field(&self, name: &str) -> Result<Vec<f64>, GraphError> {
        let values = self.field(name)?;
        let mut out = vec![0.0f64; self.num_links];
        for i in 0..self.num_links {
            out[self.edges.supernet_id[i] as usize] = values[i];
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(links: &[(i64, i64, i64, i8)]) -> Network {
        Network {
            fields: vec!["cost".into()],
            links: links
                .iter()
                .map(|&(id, a, b, d)| LinkRecord {
                    link_id: id,
                    a_node: a,
                    b_node: b,
                    direction: d,
                    modes: "c".into(),
                    ab: vec![1.0],
                    ba: vec![2.0],
                })
                .collect(),
        }
    }

    #[test]
    fn two_way_links_make_two_edges_and_centroids_come_first() {
        let n = net(&[(1, 5, 2, 0), (2, 2, 7, 1)]);
        let opts = GraphOptions {
            remove_dead_ends: false,
            contraction: Contraction::Skip,
            ..Default::default()
        };
        let g = Graph::build(&n, &[7], opts).unwrap();
        assert_eq!(g.all_nodes, vec![7, 2, 5]);
        assert_eq!(g.num_links, 3);
        // edges sorted by (a, b): 2->7 (link 2), 2->5 (link 1 reverse), 5->2 (link 1)
        assert_eq!(g.edges.a_node, vec![1, 1, 2]);
        assert_eq!(g.edges.b_node, vec![0, 2, 1]);
        assert_eq!(g.edges.link_id, vec![2, 1, 1]);
        assert_eq!(g.edges.direction, vec![1, -1, 1]);
        assert_eq!(g.field("cost").unwrap(), &[1.0, 2.0, 1.0]);
        // supernet ranks (link_id, direction): (1,-1)=0, (1,1)=1, (2,1)=2
        assert_eq!(g.edges.supernet_id, vec![2, 0, 1]);
        // node 7 has no outgoing edge, and fs[0] is not back-filled upstream
        assert_eq!(g.fs, vec![-1, 0, 2, 3]);
    }

    #[test]
    fn dead_end_removal_drops_a_spur() {
        // Centroids 1 and 2 linked through 3; node 4 hangs off 3 by a two-way link.
        let n = net(&[(1, 1, 3, 0), (2, 3, 2, 0), (3, 3, 4, 0)]);
        let opts = GraphOptions {
            contraction: Contraction::Skip,
            ..Default::default()
        };
        let g = Graph::build(&n, &[1, 2], opts).unwrap();
        assert!(g.dead_end_links.contains(&3));
        assert_eq!(g.compact.num_links, 4);
        // Both edges of link 3 point past the last compact edge.
        for i in 0..g.num_links {
            if g.edges.link_id[i] == 3 {
                assert_eq!(g.edges.compressed_id[i], 4);
            }
        }
    }

    #[test]
    fn contraction_is_reported_not_silently_skipped() {
        // Node 3 has degree two and is not a centroid.
        let n = net(&[(1, 1, 3, 0), (2, 3, 2, 0)]);
        let err = Graph::build(&n, &[1, 2], GraphOptions::default()).unwrap_err();
        assert!(matches!(err, GraphError::ContractionNotImplemented { .. }));
    }

    #[test]
    fn mode_without_access_becomes_self_loop() {
        let mut n = net(&[(1, 1, 2, 1), (2, 2, 1, 1)]);
        n.links[1].modes = "T".into();
        let m = n.for_mode("c");
        assert_eq!(m.links[1].b_node, 2);
        assert_eq!(m.links[0].b_node, 2);
    }
}

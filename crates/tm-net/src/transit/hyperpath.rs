//! Spiess and Florian's hyperpath algorithm (optimal strategies), ported from
//! AequilibraE 1.7.2: the kernel in `paths/cython/hyperpath.pyx` and the
//! `HyperpathGenerating` class in `paths/cython/public_transport.pyx`.
//!
//! Reference: Spiess, H. and Florian, M. (1989). Optimal strategies: a new
//! assignment model for transit networks. Transportation Research Part B
//! 23(2), 83-102.
//!
//! For each destination the first pass labels every vertex with the expected
//! travel time to the destination, `u_i`, scanning edges backward from the
//! destination with the 4-ary heap of [`crate::heap`]. An edge joins the
//! strategy when it lowers its tail's label; the tail's combined frequency
//! `f_i` grows by the edge's frequency. The second pass loads the demand in
//! decreasing order of `u_j + c_a`, splitting each vertex's volume among its
//! strategy edges in proportion to their frequencies.
//!
//! One deliberate difference: upstream orders the strategy's edges with the C
//! library's `qsort` (`hyperpath.pyx:500`), which is not stable, so edges
//! with equal keys come out in an order the C library decides. This port
//! sorts stably, equal keys in edge order. Volumes can then differ in the
//! last bits where several equal-key edges feed one vertex; the parity
//! criterion (`HYPERPATH_VOLUMES`, 1e-9 relative) allows that and nothing
//! more.
//!
//! Everything runs on one thread, destinations in ascending node ID, so the
//! result does not depend on the machine.

use std::collections::BTreeSet;
use std::fmt;

use crate::heap::{ElementState, PriorityQueue};

use super::LinkType;

/// Largest finite double, upstream's infinity (`hyperpath.pyx:19`).
pub const DATATYPE_INF: f64 = f64::MAX;
/// Numerical infinite frequency (`hyperpath.pyx:25`).
pub const INF_FREQ: f64 = 1.0e20;
/// Smallest frequency (`hyperpath.pyx:32`).
pub const MIN_FREQ: f64 = 1.0 / INF_FREQ;
/// Smallest travel time (`hyperpath.pyx:37`).
pub const A_VERY_SMALL_TIME_INTERVAL: f64 = 1.0e8 * MIN_FREQ;

/// Skims upstream derives from the edge type: 1 on edges of the type, 0
/// elsewhere (`public_transport.pyx:143-149`).
const DISCRETE_SKIMS: [(&str, &[LinkType]); 5] = [
    ("boardings", &[LinkType::Boarding]),
    ("alightings", &[LinkType::Alighting]),
    ("inner_transfers", &[LinkType::InnerTransfer]),
    ("outer_transfers", &[LinkType::OuterTransfer]),
    (
        "transfers",
        &[LinkType::InnerTransfer, LinkType::OuterTransfer],
    ),
];

/// Skims upstream derives from the edge type: the edge's travel time on edges
/// of the type, 0 elsewhere (`public_transport.pyx:151-159`).
const CONTINUOUS_SKIMS: [(&str, &[LinkType]); 7] = [
    ("on_board_trav_time", &[LinkType::OnBoard]),
    ("dwelling_time", &[LinkType::Dwell]),
    ("egress_trav_time", &[LinkType::EgressConnector]),
    ("access_trav_time", &[LinkType::AccessConnector]),
    ("walking_trav_time", &[LinkType::Walking]),
    (
        "transfer_time",
        &[LinkType::InnerTransfer, LinkType::OuterTransfer],
    ),
    (
        "in_vehicle_trav_time",
        &[LinkType::OnBoard, LinkType::Dwell],
    ),
];

/// Name of the travel time column; a skim of this name is the label `u_i`.
pub const TRAV_TIME: &str = "trav_time";
/// Name of the frequency column.
pub const FREQ: &str = "freq";
/// Derived skim: travel time less in-vehicle, egress, and access time.
pub const WAITING_TIME: &str = "waiting_time";

/// The edges of a hyperpath graph, by vertex index.
#[derive(Clone, Debug, Default)]
pub struct HyperpathEdges {
    /// Tail vertex index of each edge (travel goes tail to head).
    pub tail: Vec<u32>,
    /// Head vertex index of each edge.
    pub head: Vec<u32>,
    /// Travel time, seconds.
    pub trav_time: Vec<f64>,
    /// Frequency, 1 per second; infinite where there is no wait.
    pub freq: Vec<f64>,
    /// Edge types, needed for the predefined skims.
    pub link_type: Option<Vec<LinkType>>,
    /// Other numeric edge columns, skimmed by name.
    pub columns: Vec<(String, Vec<f64>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HyperpathError {
    /// A column's length differs from the number of edges.
    ColumnLength(String),
    /// A travel time or frequency is NaN. Upstream would carry the NaN
    /// through every label it touches; this port refuses it.
    NotANumber { column: String, edge: usize },
    /// A predefined skim was asked for without edge types
    /// (`public_transport.pyx:161-164`).
    NoLinkType(String),
    /// A skim names a column the edges do not have.
    UnknownSkim(String),
    /// A node ID outside the node-to-index table.
    NodeOutOfRange(i64),
    /// Origin, destination, and demand arrays of different lengths.
    DemandLength,
    /// A destination that is neither an origin nor a destination vertex of
    /// the zone table, so it has no skim column.
    UnmappedDestination(i64),
}

impl fmt::Display for HyperpathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HyperpathError::ColumnLength(c) => write!(f, "edge column '{c}' has the wrong length"),
            HyperpathError::NotANumber { column, edge } => {
                write!(f, "edge {edge} has NaN in '{column}'")
            }
            HyperpathError::NoLinkType(s) => write!(
                f,
                "predefined skim '{s}' needs edge types, and the edges have none"
            ),
            HyperpathError::UnknownSkim(s) => write!(f, "no edge column for skim '{s}'"),
            HyperpathError::NodeOutOfRange(n) => {
                write!(f, "node {n} is outside the node-to-index table")
            }
            HyperpathError::DemandLength => {
                write!(f, "origin, destination, and demand differ in length")
            }
            HyperpathError::UnmappedDestination(n) => {
                write!(f, "destination node {n} is not in the zone table")
            }
        }
    }
}

impl std::error::Error for HyperpathError {}

/// Skims, one square matrix per core over the zone list.
#[derive(Clone, Debug, PartialEq)]
pub struct HyperpathSkims {
    /// Core names: `trav_time` first when asked for, the other cores in the
    /// order asked (each once), and `waiting_time` last when asked for.
    /// Upstream orders cores by Python set iteration, which varies by run.
    pub names: Vec<String>,
    /// Origin vertex IDs in zone order (`o_vert_ids`), the matrix index.
    pub index: Vec<i64>,
    /// `values[core][o * n + d]`.
    pub values: Vec<Vec<f64>>,
}

impl HyperpathSkims {
    pub fn core(&self, name: &str) -> Option<&[f64]> {
        self.names
            .iter()
            .position(|n| n == name)
            .map(|i| self.values[i].as_slice())
    }
}

/// Result of [`HyperpathGenerating::assign`].
#[derive(Clone, Debug, PartialEq)]
pub struct HyperpathResult {
    /// Volume on each edge, in edge order.
    pub volume: Vec<f64>,
    pub skims: Option<HyperpathSkims>,
    /// Labels `u_i` of every vertex, returned when the demand has exactly one
    /// entry, as upstream returns them (`hyperpath.pyx:356-358`): the labels
    /// of the last destination run.
    pub labels: Option<Vec<f64>>,
}

/// First-pass result for one destination.
#[derive(Clone, Debug, PartialEq)]
pub struct Strategy {
    /// Expected travel time to the destination from each vertex,
    /// [`DATATYPE_INF`] where unreachable.
    pub u: Vec<f64>,
    /// Combined frequency of each vertex's strategy edges.
    pub f: Vec<f64>,
    /// Whether each edge is in the strategy.
    pub in_strategy: Vec<bool>,
    /// `u_j + c_a` of each edge as last set in the heap.
    pub u_j_c_a: Vec<f64>,
}

#[derive(Clone, Debug)]
struct SkimSetup {
    /// Whether `trav_time` was asked for (it is the label, not a column).
    is_travel_time: bool,
    /// Edge-column skims, in output order.
    names: Vec<String>,
    /// `values[edge * names.len() + j]`, as upstream's C-ordered `_skim_cols`.
    values: Vec<f64>,
    /// Whether `waiting_time` is derived at the end.
    waiting: bool,
}

/// Port of `HyperpathGenerating` (`public_transport.pyx:20-136`).
#[derive(Clone, Debug)]
pub struct HyperpathGenerating {
    vertex_count: usize,
    /// Edges entering each vertex: `edge_idx[indptr[v]..indptr[v + 1]]`.
    indptr: Vec<u32>,
    edge_idx: Vec<u32>,
    trav_time: Vec<f64>,
    freq: Vec<f64>,
    tail: Vec<u32>,
    head: Vec<u32>,
    skim: Option<SkimSetup>,
    o_vert_ids: Vec<i64>,
    d_vert_ids: Vec<i64>,
    nodes_to_indices: Vec<i64>,
    /// Origin vertex indices of the zones connected at both ends.
    o_indices: Vec<u32>,
    /// Zone position of each origin and destination vertex index, -1 elsewhere.
    od_index_to_taz_index: Vec<i64>,
}

fn lookup(n2i: &[i64], node: i64) -> Result<i64, HyperpathError> {
    usize::try_from(node)
        .ok()
        .and_then(|i| n2i.get(i).copied())
        .ok_or(HyperpathError::NodeOutOfRange(node))
}

impl HyperpathGenerating {
    /// Prepare the graph (`public_transport.pyx:39-136`).
    ///
    /// `skim_cols` names the skims: `trav_time`, the predefined names of
    /// `compute_skim_cols`, `waiting_time`, or any numeric column of
    /// `edges.columns` (or `freq`). An empty list turns skimming off.
    /// `o_vert_ids` and `d_vert_ids` are the origin and destination node IDs
    /// of each zone, in zone order; `nodes_to_indices` maps node ID to vertex
    /// index (-1 where absent).
    pub fn new(
        edges: &HyperpathEdges,
        skim_cols: &[&str],
        o_vert_ids: &[i64],
        d_vert_ids: &[i64],
        nodes_to_indices: &[i64],
    ) -> Result<Self, HyperpathError> {
        let m = edges.tail.len();
        for (name, len) in [
            ("head", edges.head.len()),
            (TRAV_TIME, edges.trav_time.len()),
            (FREQ, edges.freq.len()),
        ] {
            if len != m {
                return Err(HyperpathError::ColumnLength(name.to_string()));
            }
        }
        if let Some(t) = &edges.link_type
            && t.len() != m
        {
            return Err(HyperpathError::ColumnLength("link_type".to_string()));
        }
        for (name, col) in &edges.columns {
            if col.len() != m {
                return Err(HyperpathError::ColumnLength(name.clone()));
            }
        }
        for (name, col) in [(TRAV_TIME, &edges.trav_time), (FREQ, &edges.freq)] {
            if let Some(edge) = col.iter().position(|v| v.is_nan()) {
                return Err(HyperpathError::NotANumber {
                    column: name.to_string(),
                    edge,
                });
            }
        }

        // Clip infinite and tiny values (`public_transport.pyx:63-73`).
        let trav_time: Vec<f64> = edges
            .trav_time
            .iter()
            .map(|&t| {
                let t = if t > DATATYPE_INF { DATATYPE_INF } else { t };
                if t < A_VERY_SMALL_TIME_INTERVAL {
                    A_VERY_SMALL_TIME_INTERVAL
                } else {
                    t
                }
            })
            .collect();
        let freq: Vec<f64> = edges
            .freq
            .iter()
            .map(|&f| {
                let f = if f > INF_FREQ { INF_FREQ } else { f };
                if f < MIN_FREQ { MIN_FREQ } else { f }
            })
            .collect();

        let skim = Self::skim_setup(edges, skim_cols, &freq)?;

        // `vertex_count = max(tail, head) + 1` (`public_transport.pyx:81`).
        let vertex_count = edges
            .tail
            .iter()
            .chain(&edges.head)
            .map(|&v| v as usize + 1)
            .max()
            .unwrap_or(0);
        let (indptr, edge_idx) = coo_to_csc(&edges.tail, &edges.head, vertex_count);

        // Zone masks (`public_transport.pyx:97-118`).
        let o_all: Vec<i64> = o_vert_ids
            .iter()
            .map(|&n| lookup(nodes_to_indices, n))
            .collect::<Result<_, _>>()?;
        let d_all: Vec<i64> = d_vert_ids
            .iter()
            .map(|&n| lookup(nodes_to_indices, n))
            .collect::<Result<_, _>>()?;
        let mut o_indices = Vec::new();
        let mut d_indices = Vec::new();
        let mut taz = Vec::new();
        for (k, (&o, &d)) in o_all.iter().zip(&d_all).enumerate() {
            if o != -1 && d != -1 {
                o_indices.push(o as u32);
                d_indices.push(d);
                taz.push(k as i64);
            }
        }
        let size = o_indices
            .iter()
            .map(|&o| i64::from(o))
            .chain(d_indices.iter().copied())
            .max()
            .map_or(0, |m| m as usize + 1);
        let mut od_index_to_taz_index = vec![-1i64; size];
        for (k, &o) in o_indices.iter().enumerate() {
            od_index_to_taz_index[o as usize] = taz[k];
        }
        for (k, &d) in d_indices.iter().enumerate() {
            od_index_to_taz_index[d as usize] = taz[k];
        }

        Ok(HyperpathGenerating {
            vertex_count,
            indptr,
            edge_idx,
            trav_time,
            freq,
            tail: edges.tail.clone(),
            head: edges.head.clone(),
            skim,
            o_vert_ids: o_vert_ids.to_vec(),
            d_vert_ids: d_vert_ids.to_vec(),
            nodes_to_indices: nodes_to_indices.to_vec(),
            o_indices,
            od_index_to_taz_index,
        })
    }

    /// `compute_skim_cols` and the skim part of `__init__`
    /// (`public_transport.pyx:53-56,120-136,138-190`).
    fn skim_setup(
        edges: &HyperpathEdges,
        skim_cols: &[&str],
        clipped_freq: &[f64],
    ) -> Result<Option<SkimSetup>, HyperpathError> {
        if skim_cols.is_empty() {
            return Ok(None);
        }
        let has_column = |name: &str| edges.columns.iter().any(|(n, _)| n == name);
        let mut wanted: Vec<String> = Vec::new();
        for &s in skim_cols {
            if !wanted.iter().any(|w| w == s) {
                wanted.push(s.to_string());
            }
        }
        let predefined = |name: &str| {
            DISCRETE_SKIMS.iter().any(|(n, _)| *n == name)
                || CONTINUOUS_SKIMS.iter().any(|(n, _)| *n == name)
        };
        if let Some(p) = wanted.iter().find(|w| predefined(w))
            && edges.link_type.is_none()
        {
            return Err(HyperpathError::NoLinkType(p.clone()));
        }
        let mut waiting = false;
        if wanted.iter().any(|w| w == WAITING_TIME) && !has_column(WAITING_TIME) {
            wanted.retain(|w| w != WAITING_TIME);
            for extra in [
                TRAV_TIME,
                "in_vehicle_trav_time",
                "egress_trav_time",
                "access_trav_time",
            ] {
                if !wanted.iter().any(|w| w == extra) {
                    wanted.push(extra.to_string());
                }
            }
            waiting = true;
        }
        let is_travel_time = wanted.iter().any(|w| w == TRAV_TIME);
        wanted.retain(|w| w != TRAV_TIME);

        let m = edges.tail.len();
        let mut cols: Vec<Vec<f64>> = Vec::with_capacity(wanted.len());
        for name in &wanted {
            let col: Vec<f64> = if let Some((_, c)) = edges.columns.iter().find(|(n, _)| n == name)
            {
                c.clone()
            } else if name == FREQ {
                // Taken after clipping (`public_transport.pyx:72-73,127`).
                clipped_freq.to_vec()
            } else if let Some((_, types)) = DISCRETE_SKIMS.iter().find(|(n, _)| n == name) {
                let lt = edges.link_type.as_ref().expect("checked above");
                lt.iter()
                    .map(|t| if types.contains(t) { 1.0 } else { 0.0 })
                    .collect()
            } else if let Some((_, types)) = CONTINUOUS_SKIMS.iter().find(|(n, _)| n == name) {
                // From the travel time before clipping (`public_transport.pyx:180-185`).
                let lt = edges.link_type.as_ref().expect("checked above");
                lt.iter()
                    .zip(&edges.trav_time)
                    .map(|(t, &c)| if types.contains(t) { c } else { 0.0 })
                    .collect()
            } else {
                return Err(HyperpathError::UnknownSkim(name.clone()));
            };
            cols.push(col);
        }
        let k = wanted.len();
        let mut values = vec![0.0; m * k];
        for (j, col) in cols.iter().enumerate() {
            for (e, &v) in col.iter().enumerate() {
                values[e * k + j] = v;
            }
        }
        Ok(Some(SkimSetup {
            is_travel_time,
            names: wanted,
            values,
            waiting,
        }))
    }

    pub fn vertex_count(&self) -> usize {
        self.vertex_count
    }

    pub fn edge_count(&self) -> usize {
        self.tail.len()
    }

    fn n_skim_cols(&self) -> usize {
        self.skim.as_ref().map_or(0, |s| s.names.len())
    }

    /// Assign demand given as parallel arrays of origin node IDs, destination
    /// node IDs, and volumes (`public_transport.pyx:251-385`,
    /// `hyperpath.pyx:187-362`, on one thread).
    pub fn assign(
        &self,
        origins: &[i64],
        destinations: &[i64],
        demand: &[f64],
    ) -> Result<HyperpathResult, HyperpathError> {
        if origins.len() != destinations.len() || origins.len() != demand.len() {
            return Err(HyperpathError::DemandLength);
        }
        // Upstream casts the columns to uint32 (`public_transport.pyx:282-283`).
        let origins: Vec<i64> = origins.iter().map(|&o| i64::from(o as u32)).collect();
        let destinations: Vec<i64> = destinations.iter().map(|&d| i64::from(d as u32)).collect();

        // Stable sort by destination (`public_transport.pyx:293-296`).
        let mut order: Vec<usize> = (0..destinations.len()).collect();
        order.sort_by_key(|&i| destinations[i]);
        let o_col: Vec<i64> = order.iter().map(|&i| origins[i]).collect();
        let d_col: Vec<i64> = order.iter().map(|&i| destinations[i]).collect();
        let v_col: Vec<f64> = order.iter().map(|&i| demand[i]).collect();

        // Distinct destinations and the start of each one's slice
        // (`public_transport.pyx:309-310`).
        let mut dests: Vec<i64> = Vec::new();
        let mut indptr: Vec<usize> = Vec::new();
        for (i, &d) in d_col.iter().enumerate() {
            if dests.last() != Some(&d) {
                dests.push(d);
                indptr.push(i);
            }
        }
        indptr.push(d_col.len());
        let rest: Vec<i64> = if self.skim.is_some() {
            let present: BTreeSet<i64> = dests.iter().copied().collect();
            self.d_vert_ids
                .iter()
                .map(|&d| i64::from(d as u32))
                .filter(|d| !present.contains(d))
                .collect()
        } else {
            Vec::new()
        };

        let n_zones = self.o_vert_ids.len();
        let k = self.n_skim_cols();
        let is_tt = self.skim.as_ref().is_some_and(|s| s.is_travel_time);
        let n_cores = k + usize::from(is_tt);
        let mut cube = vec![0.0f64; n_zones * n_zones * n_cores];

        let mut volume = vec![0.0f64; self.edge_count()];
        let mut last_labels: Option<Vec<f64>> = None;
        for i in 0..dests.len() + rest.len() {
            let dest = if i < dests.len() {
                dests[i]
            } else {
                rest[i - dests.len()]
            };
            let dest_index = lookup(&self.nodes_to_indices, dest)?;
            if dest_index == -1 {
                continue; // `hyperpath.pyx:279-280`
            }
            let mut demand_origins: Vec<u32> = Vec::new();
            let mut demand_values: Vec<f64> = Vec::new();
            if i < dests.len() {
                for j in indptr[i]..indptr[i + 1] {
                    let o = lookup(&self.nodes_to_indices, o_col[j])?;
                    if o == -1 {
                        continue;
                    }
                    demand_origins.push(o as u32);
                    demand_values.push(v_col[j]);
                }
            } else {
                for &oj in &o_col {
                    let o = lookup(&self.nodes_to_indices, oj)?;
                    if o == -1 {
                        continue;
                    }
                    demand_origins.push(o as u32);
                    demand_values.push(0.0);
                }
            }
            let dest_vert = dest_index as usize;
            let (strategy, skim_i) = self.first_pass(dest_vert);

            if self.skim.is_some() {
                let zone = *self
                    .od_index_to_taz_index
                    .get(dest_vert)
                    .filter(|&&z| z >= 0)
                    .ok_or(HyperpathError::UnmappedDestination(dest))?
                    as usize;
                let v = self.vertex_count;
                let mut put = |o: u32, core: usize, value: f64| {
                    let row = self.od_index_to_taz_index[o as usize] as usize;
                    cube[(core * n_zones + row) * n_zones + zone] = value;
                };
                // `hyperpath.pyx:445-460`.
                if is_tt {
                    for &o in &self.o_indices {
                        put(o, 0, strategy.u[o as usize]);
                    }
                }
                for j in 0..k {
                    for &o in &self.o_indices {
                        put(o, j + usize::from(is_tt), skim_i[o as usize + j * v]);
                    }
                }
            }

            self.second_pass(&strategy, &demand_origins, &demand_values, &mut volume);
            last_labels = Some(strategy.u);
        }

        let labels = if destinations.len() == 1 {
            last_labels
        } else {
            None
        };
        let skims = self.skim.as_ref().map(|s| {
            let mut names: Vec<String> = Vec::new();
            if s.is_travel_time {
                names.push(TRAV_TIME.to_string());
            }
            names.extend(s.names.iter().cloned());
            let nn = n_zones * n_zones;
            let mut values: Vec<Vec<f64>> = (0..n_cores)
                .map(|c| {
                    cube[c * nn..(c + 1) * nn]
                        .iter()
                        .map(|&x| if x == DATATYPE_INF { 0.0 } else { x })
                        .collect()
                })
                .collect();
            if s.waiting {
                // `public_transport.pyx:361-372`.
                let get = |name: &str| names.iter().position(|n| n == name).expect("added");
                let (t, iv, eg, ac) = (
                    get(TRAV_TIME),
                    get("in_vehicle_trav_time"),
                    get("egress_trav_time"),
                    get("access_trav_time"),
                );
                let w: Vec<f64> = (0..nn)
                    .map(|c| values[t][c] - values[iv][c] - values[eg][c] - values[ac][c])
                    .collect();
                values.push(w);
                names.push(WAITING_TIME.to_string());
            }
            HyperpathSkims {
                names,
                index: self.o_vert_ids.clone(),
                values,
            }
        });
        Ok(HyperpathResult {
            volume,
            skims,
            labels,
        })
    }

    /// The first pass alone, for one destination vertex index: labels,
    /// frequencies, and the strategy's edges.
    pub fn strategy(&self, dest_vert: usize) -> Strategy {
        self.first_pass(dest_vert).0
    }

    /// Initialization and `_SF_in_first_pass_full` (`hyperpath.pyx:410-443,523-649`).
    fn first_pass(&self, dest: usize) -> (Strategy, Vec<f64>) {
        let v_count = self.vertex_count;
        let e_count = self.edge_count();
        let k = self.n_skim_cols();
        let skim_col = |e: usize, j: usize| -> f64 {
            self.skim
                .as_ref()
                .map_or(0.0, |s| s.values[e * s.names.len() + j])
        };
        let mut u = vec![DATATYPE_INF; v_count];
        let mut f = vec![0.0f64; v_count];
        u[dest] = 0.0;
        let mut skim_i = vec![0.0f64; v_count * k];
        let mut skim_j = vec![0.0f64; e_count * k];
        let mut u_j_c_a = vec![DATATYPE_INF; e_count];
        let mut h_a = vec![false; e_count];
        let mut skim_i_new = vec![0.0f64; k];
        let mut skim_j_new = vec![0.0f64; k];

        let mut pq = PriorityQueue::new(e_count);
        // Only the edges entering the destination start in the heap (`hyperpath.pyx:557-564`).
        for p in self.indptr[dest] as usize..self.indptr[dest + 1] as usize {
            let e = self.edge_idx[p] as usize;
            pq.insert(e, self.trav_time[e]);
            u_j_c_a[e] = self.trav_time[e];
            for j in 0..k {
                skim_j[e + j * e_count] = skim_col(e, j);
            }
        }

        while pq.size > 0 {
            let e = pq.extract_min();
            let key = pq.elements[e].key;
            let t = self.tail[e] as usize;
            let u_i = u[t];
            let u_i_new;
            if u_i >= key {
                let f_i = f[t];
                // `hyperpath.pyx:579-583`.
                let open = (u_i < DATATYPE_INF) | (f_i > 0.0);
                let beta = if open { f_i * u_i } else { 1.0 };
                let f_a = self.freq[e];
                u_i_new = (beta + f_a * key) / (f_i + f_a);
                u[t] = u_i_new;
                for j in 0..k {
                    let si = skim_i[t + j * v_count];
                    let sj = skim_j[e + j * e_count];
                    let beta_skim = if open { f_i * si } else { 0.0 };
                    let s_new = (beta_skim + f_a * sj) / (f_i + f_a);
                    skim_i[t + j * v_count] = s_new;
                    skim_i_new[j] = s_new;
                }
                f[t] = f_i + f_a;
                h_a[e] = true;
            } else {
                u_i_new = u_i;
                for j in 0..k {
                    skim_i_new[j] = skim_i[t + j * v_count];
                }
            }

            // Edges entering the tail (`hyperpath.pyx:620-645`).
            for p in self.indptr[t] as usize..self.indptr[t + 1] as usize {
                let e2 = self.edge_idx[p] as usize;
                let state = pq.elements[e2].state;
                if state == ElementState::Scanned {
                    continue;
                }
                let cand = u_i_new + self.trav_time[e2];
                for j in 0..k {
                    skim_j_new[j] = skim_i_new[j] + skim_col(e2, j);
                }
                if state == ElementState::NotInHeap {
                    pq.insert(e2, cand);
                } else if pq.elements[e2].key > cand {
                    pq.decrease_key(e2, cand);
                } else {
                    continue;
                }
                u_j_c_a[e2] = cand;
                for j in 0..k {
                    skim_j[e2 + j * e_count] = skim_j_new[j];
                }
            }
        }
        (
            Strategy {
                u,
                f,
                in_strategy: h_a,
                u_j_c_a,
            },
            skim_i,
        )
    }

    /// Demand loading and `_SF_in_second_pass` (`hyperpath.pyx:465-515,657-684`).
    fn second_pass(&self, s: &Strategy, origins: &[u32], values: &[f64], volume: &mut [f64]) {
        let mut v = vec![0.0f64; self.vertex_count];
        let mut u_r = DATATYPE_INF;
        for (&o, &x) in origins.iter().zip(values) {
            v[o as usize] = x;
            let u_i = s.u[o as usize];
            if u_i < u_r {
                u_r = u_i;
            }
        }
        if u_r >= DATATYPE_INF {
            return;
        }
        let f: Vec<f64> =
            s.f.iter()
                .map(|&x| if x < MIN_FREQ { MIN_FREQ } else { x })
                .collect();
        // Strategy edges by decreasing u_j + c_a: ascending on the negated key.
        let mut order: Vec<(f64, usize)> = s
            .in_strategy
            .iter()
            .enumerate()
            .filter(|(_, in_s)| **in_s)
            .map(|(e, _)| (-s.u_j_c_a[e], e))
            .collect();
        order.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        for (_, e) in order {
            let t = self.tail[e] as usize;
            let v_a_new = v[t] * self.freq[e] / f[t];
            volume[e] += v_a_new;
            v[self.head[e] as usize] += v_a_new;
        }
    }
}

/// `_coo_tocsc_uint32` (`hyperpath.pyx:65-101`): edges grouped by head vertex,
/// each group in edge order.
fn coo_to_csc(tail: &[u32], head: &[u32], vertex_count: usize) -> (Vec<u32>, Vec<u32>) {
    let mut indptr = vec![0u32; vertex_count + 1];
    for &h in head {
        indptr[h as usize] += 1;
    }
    let mut cumsum = 0u32;
    for p in indptr.iter_mut().take(vertex_count) {
        let tmp = *p;
        *p = cumsum;
        cumsum += tmp;
    }
    indptr[vertex_count] = tail.len() as u32;
    let mut next = indptr.clone();
    let mut edge_idx = vec![0u32; tail.len()];
    for (e, &h) in head.iter().enumerate() {
        let slot = &mut next[h as usize];
        edge_idx[*slot as usize] = e as u32;
        *slot += 1;
    }
    (indptr, edge_idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_upstream_expressions() {
        assert_eq!(MIN_FREQ, 1.0 / 1.0e20);
        assert_eq!(A_VERY_SMALL_TIME_INTERVAL, 1.0e8 * (1.0 / 1.0e20));
    }

    #[test]
    fn csc_groups_by_head_in_edge_order() {
        let (indptr, idx) = coo_to_csc(&[0, 1, 2, 0], &[2, 2, 0, 1], 3);
        assert_eq!(indptr, vec![0, 1, 2, 4]);
        assert_eq!(idx, vec![2, 3, 0, 1]);
    }

    /// Two lines from A to B: a fast one every 20 minutes and a slow one
    /// every 10. Both are attractive, and the split follows frequency.
    #[test]
    fn two_line_split_follows_frequency() {
        // Vertices: 0 = A, 1 = B.
        let edges = HyperpathEdges {
            tail: vec![0, 0],
            head: vec![1, 1],
            trav_time: vec![600.0, 900.0],
            freq: vec![1.0 / 1200.0, 1.0 / 600.0],
            ..Default::default()
        };
        let hp = HyperpathGenerating::new(&edges, &[], &[0, 1], &[0, 1], &[0, 1]).unwrap();
        let r = hp.assign(&[0], &[1], &[3.0]).unwrap();
        // f = 1/1200 + 1/600 = 1/400; shares 1/3 and 2/3.
        assert!((r.volume[0] - 1.0).abs() < 1e-12);
        assert!((r.volume[1] - 2.0).abs() < 1e-12);
        // u = (1 + f1*600 + f2*900) / f = 400 + 200 + 600 = 1200 s.
        let u = r.labels.unwrap();
        assert!((u[0] - 1200.0).abs() < 1e-9);
    }
}

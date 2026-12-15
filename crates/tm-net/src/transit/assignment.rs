//! Optimal-strategies transit assignment, ported from AequilibraE 1.7.2:
//! `TransitGraphBuilder.to_transit_graph` (`transit/transit_graph_builder.py:1504-1540`),
//! `TransitGraph` (`paths/graph.py:671-680`), `TransitClass`
//! (`paths/traffic_class.py:233-252`), `TransitAssignment`
//! (`paths/traffic_assignment.py:1006-1179`), `TransitAssignmentResults`
//! (`paths/results/assignment_results.py:299-345`), and `OptimalStrategies`
//! (`paths/optimal_strategies.py`).
//!
//! Upstream's assignment object holds classes, a time field, a frequency
//! field, skim fields, and a core count, then runs each class. Here one call
//! of [`optimal_strategies`] runs one class: the graph, its demand matrix,
//! and the skims wanted. The time and frequency fields are the builder's
//! `trav_time` and `freq`. Everything runs on one thread.

use std::collections::HashMap;
use std::fmt;

use crate::graph::{Contraction, Graph, GraphError, GraphOptions, Network};

use super::LinkType;
use super::builder::{Edge, OdNode, TransitGraphBuild};
use super::hyperpath::{HyperpathEdges, HyperpathError, HyperpathGenerating, HyperpathSkims};

#[derive(Debug)]
pub enum TransitError {
    Graph(GraphError),
    Hyperpath(HyperpathError),
    /// The demand matrix is not square over its index.
    DemandShape,
    /// A demand zone missing from the zone-to-node table.
    UnknownZone(i64),
}

impl fmt::Display for TransitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransitError::Graph(e) => write!(f, "transit graph: {e:?}"),
            TransitError::Hyperpath(e) => write!(f, "optimal strategies: {e}"),
            TransitError::DemandShape => write!(f, "demand matrix is not square over its index"),
            TransitError::UnknownZone(z) => {
                write!(f, "demand zone {z} is not in the transit graph")
            }
        }
    }
}

impl std::error::Error for TransitError {}

impl From<GraphError> for TransitError {
    fn from(e: GraphError) -> Self {
        TransitError::Graph(e)
    }
}

impl From<HyperpathError> for TransitError {
    fn from(e: HyperpathError) -> Self {
        TransitError::Hyperpath(e)
    }
}

/// The prepared transit graph (upstream `TransitGraph` after
/// `prepare_graph(centroids, remove_dead_ends=False)`).
#[derive(Clone, Debug)]
pub struct TransitGraph {
    /// Rows in upstream's `graph.graph` order; `a_node` and `b_node` are
    /// vertex indices, in upstream's naming, where travel runs from
    /// `b_node` to `a_node`. Fields: `trav_time`, `freq`.
    pub graph: Graph,
    /// Edge type of each row.
    pub link_type: Vec<LinkType>,
    pub od_node_mapping: Vec<OdNode>,
    pub blocking_centroid_flows: bool,
}

impl TransitGraph {
    /// `to_transit_graph` on a built graph.
    pub fn prepare(build: &TransitGraphBuild) -> Result<Self, TransitError> {
        Self::from_edges(
            &build.edges,
            &build.centroids(),
            build.od_node_mapping.clone(),
            build.options.blocking_centroid_flows,
        )
    }

    /// `to_transit_graph` on edges and centroids from elsewhere (for example
    /// a graph saved by upstream).
    pub fn from_edges(
        edges: &[Edge],
        centroids: &[i64],
        od_node_mapping: Vec<OdNode>,
        blocking_centroid_flows: bool,
    ) -> Result<Self, TransitError> {
        let network = Network::from_columns(
            edges.iter().map(|e| e.link_id).collect(),
            edges.iter().map(|e| e.a_node).collect(),
            edges.iter().map(|e| e.b_node).collect(),
            edges.iter().map(|e| e.direction).collect(),
            vec!["t".to_string(); edges.len()],
            vec![
                (
                    "trav_time".to_string(),
                    edges.iter().map(|e| e.trav_time).collect(),
                ),
                ("freq".to_string(), edges.iter().map(|e| e.freq).collect()),
            ],
        )?;
        // The compact graph is not used by the hyperpath kernel, so degree-two
        // contraction is skipped; `graph.graph` rows and node indices are
        // unaffected.
        let graph = Graph::build(
            &network,
            centroids,
            GraphOptions {
                remove_dead_ends: false,
                block_centroid_flows: true,
                contraction: Contraction::Skip,
            },
        )?;
        let type_of: HashMap<i64, LinkType> =
            edges.iter().map(|e| (e.link_id, e.link_type)).collect();
        let link_type = graph.edges.link_id.iter().map(|id| type_of[id]).collect();
        Ok(TransitGraph {
            graph,
            link_type,
            od_node_mapping,
            blocking_centroid_flows,
        })
    }

    /// The kernel's edges: tail `b_node`, head `a_node`
    /// (`optimal_strategies.py:58-68`).
    pub fn hyperpath_edges(&self) -> HyperpathEdges {
        let g = &self.graph;
        HyperpathEdges {
            tail: g.edges.b_node.iter().map(|&v| v as u32).collect(),
            head: g.edges.a_node.iter().map(|&v| v as u32).collect(),
            trav_time: g.field("trav_time").expect("built with trav_time").to_vec(),
            freq: g.field("freq").expect("built with freq").to_vec(),
            link_type: Some(self.link_type.clone()),
            columns: Vec::new(),
        }
    }

    /// The kernel for this graph with the skims asked for, zones in
    /// zone-to-node table order.
    pub fn hyperpath(&self, skim_fields: &[&str]) -> Result<HyperpathGenerating, TransitError> {
        let o: Vec<i64> = self.od_node_mapping.iter().map(|m| m.o_node_id).collect();
        let d: Vec<i64> = self.od_node_mapping.iter().map(|m| m.d_node_id).collect();
        Ok(HyperpathGenerating::new(
            &self.hyperpath_edges(),
            skim_fields,
            &o,
            &d,
            &self.graph.nodes_to_indices,
        )?)
    }
}

/// A square demand matrix over zone IDs (upstream's `AequilibraeMatrix`
/// view of one core).
#[derive(Clone, Debug, PartialEq)]
pub struct DemandMatrix {
    /// Zone IDs of rows and columns.
    pub index: Vec<i64>,
    /// `values[row * n + col]`.
    pub values: Vec<f64>,
}

/// Results of one transit class (`TransitAssignmentResults`).
#[derive(Clone, Debug, PartialEq)]
pub struct TransitResults {
    /// Link ID of each graph row, in graph order (`lids`).
    pub link_id: Vec<i64>,
    /// Volume of each graph row (`link_loads`).
    pub volume: Vec<f64>,
    /// Skims over the zones, indexed by origin node ID (the zone ID).
    pub skims: Option<HyperpathSkims>,
}

impl TransitResults {
    /// Volume by link ID.
    pub fn volume_by_link(&self) -> HashMap<i64, f64> {
        self.link_id
            .iter()
            .copied()
            .zip(self.volume.iter().copied())
            .collect()
    }
}

/// `OptimalStrategies.execute` for one class (`optimal_strategies.py:11-80`).
pub fn optimal_strategies(
    graph: &TransitGraph,
    demand: &DemandMatrix,
    skim_fields: &[&str],
) -> Result<TransitResults, TransitError> {
    let n = demand.index.len();
    if demand.values.len() != n * n {
        return Err(TransitError::DemandShape);
    }
    let by_taz: HashMap<i64, &OdNode> = graph
        .od_node_mapping
        .iter()
        .map(|m| (m.taz_id, m))
        .collect();
    // COO of the dense matrix: nonzero cells in row-major order.
    let (mut o, mut d, mut v) = (Vec::new(), Vec::new(), Vec::new());
    for r in 0..n {
        for c in 0..n {
            let x = demand.values[r * n + c];
            if x != 0.0 {
                let (tr, tc) = (demand.index[r], demand.index[c]);
                let mo = by_taz.get(&tr).ok_or(TransitError::UnknownZone(tr))?;
                let md = by_taz.get(&tc).ok_or(TransitError::UnknownZone(tc))?;
                o.push(mo.o_node_id);
                d.push(md.d_node_id);
                v.push(x);
            }
        }
    }
    let hp = graph.hyperpath(skim_fields)?;
    let r = hp.assign(&o, &d, &v)?;
    Ok(TransitResults {
        link_id: graph.graph.edges.link_id.clone(),
        volume: r.volume,
        skims: r.skims,
    })
}

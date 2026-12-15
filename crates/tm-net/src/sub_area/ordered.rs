//! Ordered subarea visits, independent of AequilibraE's legacy post-processing.
//!
//! The native polygon constructor builds directed-link traces from polylines
//! and polygon rings. Callers can also supply explicit positive-length
//! interior/exterior intervals. A tangent contact has
//! no side change. A boundary node is neutral: exterior-boundary-exterior is
//! not a visit, whereas exterior-boundary-interior enters at that node. Travel
//! along the boundary has no unique open side; mark its trace `Unrepresented`.
//! Boundary endpoints count only when adjacent travel is interior. A stationary
//! boundary OD has no strict-interior visit. Missing traces and crossings
//! within links are never guessed from endpoint membership.
//!
//! A visit ends at the next exit, even for interior ODs that leave and return.
//! Gate IDs are typed separately from node IDs and retain directed-link crossing
//! order. Repeated traversals remain separate occurrences. Each visit carries
//! the route's full demand times probability, in the input demand's units.
//! Visit demand therefore measures visits, not unique original trips. The OD
//! balance counts each route load once and exposes unavailable probability and
//! signed floating-point roundoff separately. Probabilities are never rescaled.
//!
//! Only route choice is borrowed: `route_choice_set_results.pyx:557-563` defines
//! signed network-link order. This module does not claim corrected extraction
//! agrees with `sub_area.py:92-153`, whose unordered pairs and index bug the
//! legacy module intentionally reproduces.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::SubAreaFlow;
use crate::graph::Graph;
use crate::route_choice::{
    OdRoutes, RouteChoiceError, RouteChoiceResults, RouteChoiceSpec, route_choice,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Interior,
    Exterior,
    Boundary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Interior,
    Exterior,
}

/// Geometric intervals in travel order, or an explicit gap in representation.
/// Adjacent intervals must have different sides. Coordinates and intervals
/// along a polygon boundary must be resolved before constructing this input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trace {
    Known(Vec<Side>),
    Unrepresented(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum OrderedError {
    Setup(String),
    Geometry {
        link_id: Option<i64>,
        reason: String,
    },
    RouteChoice(RouteChoiceError),
}

impl fmt::Display for OrderedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Setup(s) => write!(f, "{s}"),
            Self::Geometry { link_id, reason } => {
                write!(f, "polygon geometry, link {link_id:?}: {reason}")
            }
            Self::RouteChoice(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for OrderedError {}

/// Gate identity never shares the node-ID namespace. Crossing numbers are
/// zero-based side transitions along the directed link, not matrix positions.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Gate {
    BoundaryNode(i64),
    Edge { signed_link: i64, crossing: usize },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Endpoint {
    Node(i64),
    Gate(Gate),
}

/// One contiguous interior visit. Rows are deliberately not aggregated, so
/// original OD, route index, and repeated visit occurrences remain auditable.
#[derive(Clone, Debug, PartialEq)]
pub struct Visit {
    pub od_index: usize,
    /// None for a stationary intrazonal movement, which needs no route.
    pub route_index: Option<usize>,
    pub visit_index: usize,
    pub original: (i64, i64),
    pub origin: Endpoint,
    pub destination: Endpoint,
    pub flow: SubAreaFlow,
    pub demand: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Issue {
    UnknownNode(i64),
    Unrouteable,
    InvalidProbabilities,
    MissingProbability,
    UnknownLink(i64),
    DiscontinuousRoute,
    UnrepresentedLink { signed_link: i64, reason: String },
    AmbiguousTrace(i64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub od_index: usize,
    pub route_index: Option<usize>,
    pub original: (i64, i64),
    /// Unresolved original-trip demand, not visit demand.
    pub demand: f64,
    pub issue: Issue,
}

/// All values have the input demand's units. `represented + outside +
/// unresolved + unassigned + roundoff = input` up to floating-point summation.
/// `visit_demand` is reported separately and may exceed `represented`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Balance {
    pub input: f64,
    pub represented: f64,
    pub outside: f64,
    pub unresolved: f64,
    pub unassigned: f64,
    pub roundoff: f64,
    pub visit_demand: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extraction {
    pub visits: Vec<Visit>,
    pub diagnostics: Vec<Diagnostic>,
    /// One balance per input OD row, in input order, including duplicate ODs.
    pub balances: Vec<Balance>,
}

/// A deterministically summed subarea matrix row, in visit-demand units.
#[derive(Clone, Debug, PartialEq)]
pub struct DemandRow {
    pub origin: Endpoint,
    pub destination: Endpoint,
    pub original: Option<(i64, i64)>,
    pub flow: SubAreaFlow,
    pub demand: f64,
}

impl Extraction {
    /// Sum visit rows in OD, route, and visit order. A trip that visits twice
    /// contributes twice, just as it traverses the subarea twice. The original
    /// trip conservation accounting remains in `balances`, never in this sum.
    pub fn demand_matrix(&self, keep_original_ods: bool) -> Result<Vec<DemandRow>, OrderedError> {
        let mut rows = BTreeMap::new();
        for v in &self.visits {
            let key = (
                v.origin.clone(),
                v.destination.clone(),
                keep_original_ods.then_some(v.original),
                v.flow,
            );
            let sum = rows.entry(key).or_insert(0.0);
            *sum += v.demand;
            if !sum.is_finite() {
                return Err(OrderedError::Setup("demand matrix overflow".into()));
            }
        }
        Ok(rows
            .into_iter()
            .map(
                |((origin, destination, original, flow), demand)| DemandRow {
                    origin,
                    destination,
                    original,
                    flow,
                    demand,
                },
            )
            .collect())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderedRun {
    pub route_choice: RouteChoiceResults,
    pub extraction: Extraction,
}

#[derive(Clone, Debug, PartialEq)]
struct Edge {
    a: i64,
    b: i64,
    trace: Option<Trace>,
}

/// Native ordered method. Callers explicitly opt in through this module.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderedSubArea {
    nodes: BTreeMap<i64, Location>,
    edges: BTreeMap<i64, Edge>,
}

impl OrderedSubArea {
    /// Bind explicit geometry traces to the graph's original directed edges.
    /// Every graph node needs a location. Missing edge traces remain reportable
    /// gaps, rather than being inferred from node locations. An invalid known
    /// trace is reported per route, so unaffected movements can still be used.
    pub fn new(
        graph: &Graph,
        nodes: &[(i64, Location)],
        traces: &[(i64, Trace)],
    ) -> Result<Self, OrderedError> {
        let graph_nodes: BTreeSet<i64> =
            graph.all_nodes[..graph.num_nodes].iter().copied().collect();
        let mut locations = BTreeMap::new();
        for &(id, location) in nodes {
            if !graph_nodes.contains(&id) || locations.insert(id, location).is_some() {
                return Err(OrderedError::Setup(format!(
                    "unknown or duplicate node {id}"
                )));
            }
        }
        if locations.len() != graph.num_nodes {
            return Err(OrderedError::Setup(
                "each graph node needs a location".into(),
            ));
        }
        let mut edges = BTreeMap::new();
        for i in 0..graph.num_links {
            edges.insert(
                graph.edges.link_id[i] * i64::from(graph.edges.direction[i]),
                Edge {
                    a: graph.all_nodes[graph.edges.a_node[i] as usize],
                    b: graph.all_nodes[graph.edges.b_node[i] as usize],
                    trace: None,
                },
            );
        }
        for (signed, trace) in traces {
            let edge = edges.get_mut(signed).ok_or_else(|| {
                OrderedError::Setup(format!("trace for unknown directed link {signed}"))
            })?;
            if edge.trace.replace(trace.clone()).is_some() {
                return Err(OrderedError::Setup(format!("duplicate trace {signed}")));
            }
        }
        Ok(Self {
            nodes: locations,
            edges,
        })
    }

    /// Run the existing, separately proven route-choice engine on identical
    /// inputs, then extract visits using original signed network-link order.
    pub fn run(
        &self,
        graph: &Graph,
        spec: &RouteChoiceSpec,
        demand: &[(i64, i64, f64)],
    ) -> Result<OrderedRun, OrderedError> {
        validate_demands(demand.iter().map(|&(_, _, q)| q))?;
        // Reject an accidental graph substitution, including changed directions.
        if graph.num_nodes != self.nodes.len()
            || graph.all_nodes[..graph.num_nodes]
                .iter()
                .any(|n| !self.nodes.contains_key(n))
            || graph.num_links != self.edges.len()
            || (0..graph.num_links).any(|i| {
                let signed = graph.edges.link_id[i] * i64::from(graph.edges.direction[i]);
                self.edges.get(&signed).is_none_or(|e| {
                    e.a != graph.all_nodes[graph.edges.a_node[i] as usize]
                        || e.b != graph.all_nodes[graph.edges.b_node[i] as usize]
                })
            })
        {
            return Err(OrderedError::Setup(
                "graph topology differs from trace graph".into(),
            ));
        }
        let route_choice =
            route_choice(graph, spec, demand, true).map_err(OrderedError::RouteChoice)?;
        let extraction = self.extract(&route_choice.ods)?;
        Ok(OrderedRun {
            route_choice,
            extraction,
        })
    }

    /// Also accepts actual upstream route outputs. `origin` and `destination`
    /// must be node IDs, never matrix positions. Invalid positive-load routes
    /// are rejected atomically; a partial prefix never becomes demand.
    pub fn extract(&self, ods: &[OdRoutes]) -> Result<Extraction, OrderedError> {
        validate_demands(ods.iter().map(|od| od.demand))?;
        let mut out = Extraction::default();
        for (oi, od) in ods.iter().enumerate() {
            let mut b = Balance {
                input: od.demand,
                ..Balance::default()
            };
            let diagnostic = |ri, demand, issue| Diagnostic {
                od_index: oi,
                route_index: ri,
                original: (od.origin, od.destination),
                demand,
                issue,
            };
            let unknown = [od.origin, od.destination]
                .into_iter()
                .find(|n| !self.nodes.contains_key(n));
            if let Some(n) = unknown {
                b.unresolved = od.demand;
                out.diagnostics
                    .push(diagnostic(None, od.demand, Issue::UnknownNode(n)));
            } else if od.origin == od.destination && od.routes.is_empty() {
                // Upstream emits no route for a diagonal OD. This explicit
                // stationary rule preserves its interior demand without loading
                // links or inventing a path for any distinct-node OD.
                if self.nodes[&od.origin] == Location::Interior {
                    b.represented = od.demand;
                    b.visit_demand = od.demand;
                    if od.demand > 0.0 {
                        out.visits.push(visit(
                            oi,
                            None,
                            0,
                            od,
                            Endpoint::Node(od.origin),
                            Endpoint::Node(od.destination),
                            od.demand,
                        ));
                    }
                } else {
                    b.outside = od.demand;
                }
            } else if od.routes.is_empty() {
                b.unresolved = od.demand;
                out.diagnostics
                    .push(diagnostic(None, od.demand, Issue::Unrouteable));
            } else {
                let sum: f64 = od.routes.iter().map(|r| r.probability).sum();
                if !sum.is_finite()
                    || sum > 1.0 + 1e-12
                    || od.routes.iter().any(|r| {
                        !r.probability.is_finite()
                            || !(0.0..=1.0).contains(&r.probability)
                            || (!r.mask && r.probability != 0.0)
                    })
                {
                    b.unresolved = od.demand;
                    out.diagnostics
                        .push(diagnostic(None, od.demand, Issue::InvalidProbabilities));
                } else {
                    let mut assigned = 0.0;
                    for (ri, r) in od.routes.iter().enumerate() {
                        let load = od.demand * r.probability;
                        assigned += load;
                        if load == 0.0 {
                            continue;
                        }
                        match self.segments(od, &r.links) {
                            Ok(segments) => {
                                if segments.is_empty() {
                                    b.outside += load;
                                } else {
                                    b.represented += load;
                                }
                                for (vi, (o, d)) in segments.into_iter().enumerate() {
                                    b.visit_demand += load;
                                    out.visits.push(visit(oi, Some(ri), vi, od, o, d, load));
                                }
                            }
                            Err(issue) => {
                                b.unresolved += load;
                                out.diagnostics.push(diagnostic(Some(ri), load, issue));
                            }
                        }
                    }
                    let remainder = od.demand - assigned;
                    if remainder >= 0.0 {
                        b.unassigned = remainder;
                        if remainder > 0.0 {
                            out.diagnostics.push(diagnostic(
                                None,
                                remainder,
                                Issue::MissingProbability,
                            ));
                        }
                    } else {
                        b.roundoff = remainder;
                    }
                }
            }
            if [
                b.represented,
                b.outside,
                b.unresolved,
                b.unassigned,
                b.roundoff,
                b.visit_demand,
            ]
            .iter()
            .any(|v| !v.is_finite())
            {
                return Err(OrderedError::Setup("demand accounting overflow".into()));
            }
            out.balances.push(b);
        }
        Ok(out)
    }

    fn segments(&self, od: &OdRoutes, links: &[i64]) -> Result<Vec<(Endpoint, Endpoint)>, Issue> {
        if links.is_empty() {
            return Err(Issue::Unrouteable);
        }
        let mut node = od.origin;
        let mut previous: Option<Side> = None;
        let mut start: Option<Endpoint> = None;
        let mut segments = Vec::new();
        for &signed in links {
            let edge = self.edges.get(&signed).ok_or(Issue::UnknownLink(signed))?;
            if edge.a != node {
                return Err(Issue::DiscontinuousRoute);
            }
            let sides = match &edge.trace {
                Some(Trace::Known(s)) => s,
                Some(Trace::Unrepresented(reason)) => {
                    return Err(Issue::UnrepresentedLink {
                        signed_link: signed,
                        reason: reason.clone(),
                    });
                }
                None => {
                    return Err(Issue::UnrepresentedLink {
                        signed_link: signed,
                        reason: "missing directed-link trace".into(),
                    });
                }
            };
            let fits = |node, side| match self.nodes[&node] {
                Location::Interior => side == Side::Interior,
                Location::Exterior => side == Side::Exterior,
                Location::Boundary => true,
            };
            if sides.is_empty()
                || sides.windows(2).any(|s| s[0] == s[1])
                || !fits(edge.a, sides[0])
                || !fits(edge.b, *sides.last().unwrap())
            {
                return Err(Issue::AmbiguousTrace(signed));
            }
            let first = sides[0];
            if let Some(prev) = previous {
                if prev != first {
                    if self.nodes[&node] != Location::Boundary {
                        return Err(Issue::AmbiguousTrace(signed));
                    }
                    transition(
                        first,
                        Endpoint::Gate(Gate::BoundaryNode(node)),
                        &mut start,
                        &mut segments,
                    );
                }
            } else if first == Side::Interior {
                start = Some(Endpoint::Node(od.origin));
            }
            for (crossing, pair) in sides.windows(2).enumerate() {
                transition(
                    pair[1],
                    Endpoint::Gate(Gate::Edge {
                        signed_link: signed,
                        crossing,
                    }),
                    &mut start,
                    &mut segments,
                );
            }
            previous = sides.last().copied();
            node = edge.b;
        }
        if node != od.destination {
            return Err(Issue::DiscontinuousRoute);
        }
        if let Some(o) = start {
            segments.push((o, Endpoint::Node(od.destination)));
        }
        Ok(segments)
    }
}

fn validate_demands(demands: impl Iterator<Item = f64>) -> Result<(), OrderedError> {
    if demands.into_iter().any(|q| !q.is_finite() || q < 0.0) {
        Err(OrderedError::Setup(
            "demand must be finite and nonnegative".into(),
        ))
    } else {
        Ok(())
    }
}

fn transition(
    next: Side,
    gate: Endpoint,
    start: &mut Option<Endpoint>,
    segments: &mut Vec<(Endpoint, Endpoint)>,
) {
    match next {
        Side::Interior => *start = Some(gate),
        Side::Exterior => {
            // Alternating interval sides guarantee a matching entry.
            if let Some(o) = start.take() {
                segments.push((o, gate));
            }
        }
    }
}

fn visit(
    oi: usize,
    ri: Option<usize>,
    vi: usize,
    od: &OdRoutes,
    origin: Endpoint,
    destination: Endpoint,
    demand: f64,
) -> Visit {
    let flow = match (&origin, &destination) {
        (Endpoint::Node(_), Endpoint::Node(_)) => SubAreaFlow::Interior,
        (Endpoint::Node(_), Endpoint::Gate(_)) => SubAreaFlow::Exited,
        (Endpoint::Gate(_), Endpoint::Node(_)) => SubAreaFlow::Entered,
        (Endpoint::Gate(_), Endpoint::Gate(_)) => SubAreaFlow::Through,
    };
    Visit {
        od_index: oi,
        route_index: ri,
        visit_index: vi,
        original: (od.origin, od.destination),
        origin,
        destination,
        flow,
        demand,
    }
}

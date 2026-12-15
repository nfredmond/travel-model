//! Sub-area analysis, ported from AequilibraE 1.7.2 `paths/sub_area.py`
//! (`SubAreaAnalysis`): the demand matrix of a sub-area, with the links that
//! cross its boundary as external gateways, built from a route choice run.
//!
//! The method, as upstream runs it:
//!
//! 1. **Gateways and interior** (`sub_area.py:46-59`). The links that cross
//!    the sub-area's boundary are the gateways, and the nodes inside it or on
//!    its boundary are the interior nodes. [`SubArea::from_polygon`] finds
//!    both with the tests in [`crate::geometry`]; [`SubArea::new`] takes them
//!    as lists. Each gateway link contributes its graph edges, in the order
//!    upstream's `interior_graph` lists them; dead-end links are dropped.
//! 2. **Route choice with select links** (`sub_area.py:61-67`). Every gateway
//!    edge is a select-link set, and so is every ordered pair of gateway
//!    edges (both edges on the route, in any order). With `g` gateway edges
//!    that is `g + g (g - 1)` sets, which upstream warns grows quadratically.
//!    [`SubArea::run`] computes the same OD matrices from each route's
//!    gateway edges directly, so a run costs the route choice plus a pass
//!    over the routes; [`SubArea::select_link_sets`] lists the sets for a run
//!    through [`crate::route_choice_select_links`] instead.
//! 3. **Post-processing** (`sub_area.py:69-155`), [`SubArea::post_process`].
//!    For each gateway edge, trips from inside to outside become trips from
//!    their origin to the gateway's outer node (its B node), and trips from
//!    outside to inside become trips from the gateway's outer node (its A
//!    node) to their destination. For each ordered pair of gateway edges,
//!    trips from outside to outside become trips from the first edge's A node
//!    to the second edge's B node. Demand between two interior nodes is
//!    copied as it is.
//!
//! **Upstream behaviour this port reproduces, which a planner should know.**
//!
//! - In the through-trip step, upstream tests the origin and destination
//!   *matrix indices* against the interior *node IDs* (`sub_area.py:122-123`;
//!   the entering and exiting steps map indices to IDs first, `:96-97`). On a
//!   network whose centroids are numbered 1, 2, 3, ..., the test therefore
//!   asks about the node numbered one lower. With `keep_original_ods`, the
//!   original pair kept for through trips is that pair of indices too.
//! - Both orders of a pair are tested, so a trip that enters by edge 1 and
//!   leaves by edge 2 also counts for the pair (edge 2, edge 1), giving a row
//!   from edge 2's A node (inside) to edge 1's B node (inside).
//! - A trip that crosses the boundary several times counts once for each
//!   gateway edge it uses.
//! - A link that only ends on the boundary is not a gateway (see
//!   [`crate::geometry`]), so trips through a boundary node are missed.
//!
//! The port keeps all of these, because the parity test compares with
//! AequilibraE; they are listed here so the results are read with them in mind.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Independent, opt-in extraction using ordered route traversals.
/// The pinned legacy implementation below remains source-equivalent.
pub mod ordered;
mod ordered_geometry;

use crate::geometry::{Point, line_crosses_rings, point_intersects_polygon};
use crate::graph::Graph;
use crate::route_choice::{
    RouteChoiceError, RouteChoiceResults, RouteChoiceSpec, RouteSelectLinkSet, route_choice,
};

/// One graph edge of a gateway link (a row of upstream's `interior_graph`).
#[derive(Clone, Debug, PartialEq)]
pub struct GatewayEdge {
    pub link_id: i64,
    pub direction: i8,
    /// Row in the graph's edge table.
    pub edge: usize,
    /// Node IDs of the edge's tail and head.
    pub a_node: i64,
    pub b_node: i64,
    /// Compressed link ID the edge belongs to.
    pub compact_link: i64,
}

/// Errors from setting up a sub-area analysis.
#[derive(Clone, Debug, PartialEq)]
pub enum SubAreaError {
    /// A gateway link is not in the graph (`.loc` raises `KeyError`).
    UnknownLink(i64),
    /// A gateway edge is not in the compressed graph
    /// (`set_select_links` raises, `route_choice.py:579-583`).
    NotInCompactGraph {
        link_id: i64,
        direction: i8,
    },
    RouteChoice(RouteChoiceError),
}

impl fmt::Display for SubAreaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SubAreaError::UnknownLink(l) => write!(f, "link {l} is not in the graph"),
            SubAreaError::NotInCompactGraph { link_id, direction } => write!(
                f,
                "link ID {link_id} and direction {direction} is not present in compressed graph. \
                 It may have been removed during dead-end removal."
            ),
            SubAreaError::RouteChoice(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SubAreaError {}

impl From<RouteChoiceError> for SubAreaError {
    fn from(e: RouteChoiceError) -> Self {
        SubAreaError::RouteChoice(e)
    }
}

/// How a row of the sub-area demand matrix arose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SubAreaFlow {
    /// From outside to an interior destination, starting at a gateway.
    Entered,
    /// From an interior origin to outside, ending at a gateway.
    Exited,
    /// From outside to outside, between two gateways.
    Through,
    /// Between two interior nodes, copied from the demand.
    Interior,
}

/// One row of the sub-area demand matrix.
#[derive(Clone, Debug, PartialEq)]
pub struct SubAreaDemand {
    pub origin: i64,
    pub destination: i64,
    /// The original origin and destination (`keep_original_ods`).
    pub original: Option<(i64, i64)>,
    pub demand: f64,
    pub flow: SubAreaFlow,
}

/// The select-link OD matrices of a sub-area run, summed by OD pair.
#[derive(Clone, Debug, PartialEq)]
pub struct SubAreaRun {
    pub route_choice: RouteChoiceResults,
    /// For each gateway edge, `(origin index, destination index) -> load` in
    /// compact node indices.
    pub single: Vec<BTreeMap<(usize, usize), f64>>,
    /// For each ordered pair of gateway edges with any load, the same.
    pub pairs: BTreeMap<(usize, usize), BTreeMap<(usize, usize), f64>>,
}

/// A sub-area: its gateway edges and interior nodes.
#[derive(Clone, Debug, PartialEq)]
pub struct SubArea {
    gateways: Vec<GatewayEdge>,
    interior: BTreeSet<i64>,
}

impl SubArea {
    /// The sub-area of a polygon (`sub_area.py:46-50`). `links` are the
    /// network's link geometries in the order of its links table (which sets
    /// the gateway order), `nodes` the node points, and `rings` the polygon's
    /// exterior then holes.
    pub fn from_polygon(
        graph: &Graph,
        links: &[(i64, Vec<Point>)],
        nodes: &[(i64, Point)],
        rings: &[Vec<Point>],
    ) -> Result<SubArea, SubAreaError> {
        let (gateway_links, interior_nodes) = polygon_selection(links, nodes, rings);
        SubArea::new(graph, &gateway_links, &interior_nodes)
    }

    /// The sub-area with these gateway links, in order, and interior nodes
    /// (`sub_area.py:52-59`).
    pub fn new(
        graph: &Graph,
        gateway_links: &[i64],
        interior_nodes: &[i64],
    ) -> Result<SubArea, SubAreaError> {
        let g = graph;
        let dead: BTreeSet<i64> = g.dead_end_links.iter().copied().collect();
        let max_id = g.compact.id.iter().copied().max().map_or(0, |m| m + 1);
        let mut gateways = Vec::new();
        for &link in gateway_links {
            // .set_index("link_id").loc[ids]: every edge of the link, in graph order.
            let rows: Vec<usize> = (0..g.num_links)
                .filter(|&i| g.edges.link_id[i] == link)
                .collect();
            if rows.is_empty() {
                return Err(SubAreaError::UnknownLink(link));
            }
            // .drop(self.graph.dead_end_links, errors="ignore")
            if dead.contains(&link) {
                continue;
            }
            for i in rows {
                let compact_link = g.edges.compressed_id[i];
                if compact_link == max_id {
                    return Err(SubAreaError::NotInCompactGraph {
                        link_id: link,
                        direction: g.edges.direction[i],
                    });
                }
                gateways.push(GatewayEdge {
                    link_id: link,
                    direction: g.edges.direction[i],
                    edge: i,
                    a_node: g.all_nodes[g.edges.a_node[i] as usize],
                    b_node: g.all_nodes[g.edges.b_node[i] as usize],
                    compact_link,
                });
            }
        }
        Ok(SubArea {
            gateways,
            interior: interior_nodes.iter().copied().collect(),
        })
    }

    pub fn gateways(&self) -> &[GatewayEdge] {
        &self.gateways
    }

    /// Interior node IDs, ascending.
    pub fn interior_nodes(&self) -> Vec<i64> {
        self.interior.iter().copied().collect()
    }

    /// The select-link sets upstream builds (`sub_area.py:61-62`): one per
    /// gateway edge, then one per ordered pair of gateway edges, in
    /// `itertools.permutations` order. Names are `link:direction` and
    /// `link:direction|link:direction`.
    pub fn select_link_sets(&self) -> Vec<RouteSelectLinkSet> {
        let name = |e: &GatewayEdge| format!("{}:{}", e.link_id, e.direction);
        let mut sets: Vec<RouteSelectLinkSet> = self
            .gateways
            .iter()
            .map(|e| RouteSelectLinkSet {
                name: name(e),
                and_sets: vec![vec![(e.link_id, e.direction)]],
            })
            .collect();
        for e1 in &self.gateways {
            for e2 in &self.gateways {
                if std::ptr::eq(e1, e2) {
                    continue;
                }
                sets.push(RouteSelectLinkSet {
                    name: format!("{}|{}", name(e1), name(e2)),
                    and_sets: vec![vec![(e1.link_id, e1.direction), (e2.link_id, e2.direction)]],
                });
            }
        }
        sets
    }

    /// Run route choice with probabilities and loads, and collect each
    /// gateway set's OD matrix (`sub_area.py:64-67` and the user's
    /// `rc.execute(perform_assignment=True)`). `demand` is `(origin,
    /// destination, demand)` by node ID, in upstream's demand order.
    ///
    /// Each route's load is added to the set of every gateway edge it uses
    /// and of every ordered pair of them. A route satisfies upstream's AND set
    /// of two edges when it uses both (`is_in_select_link_set`); routes here
    /// never repeat a link, so the two agree.
    pub fn run(
        &self,
        graph: &Graph,
        spec: &RouteChoiceSpec,
        demand: &[(i64, i64, f64)],
    ) -> Result<SubAreaRun, SubAreaError> {
        let g = graph;
        let rc = route_choice(g, spec, demand, true)?;
        let mut by_compact: HashMap<i64, Vec<usize>> = HashMap::new();
        for (k, e) in self.gateways.iter().enumerate() {
            by_compact.entry(e.compact_link).or_default().push(k);
        }
        let mut single: Vec<BTreeMap<(usize, usize), f64>> =
            vec![BTreeMap::new(); self.gateways.len()];
        let mut pairs: BTreeMap<(usize, usize), BTreeMap<(usize, usize), f64>> = BTreeMap::new();
        for od in &rc.ods {
            let oi = g.compact.nodes_to_indices[od.origin as usize] as usize;
            let di = g.compact.nodes_to_indices[od.destination as usize] as usize;
            for r in &od.routes {
                let load = r.probability * od.demand;
                if load == 0.0 {
                    continue;
                }
                let mut used: BTreeSet<usize> = BTreeSet::new();
                for l in &r.compact_links {
                    if let Some(ks) = by_compact.get(l) {
                        used.extend(ks.iter().copied());
                    }
                }
                for &k in &used {
                    *single[k].entry((oi, di)).or_insert(0.0) += load;
                }
                for &k1 in &used {
                    for &k2 in &used {
                        if k1 != k2 {
                            *pairs
                                .entry((k1, k2))
                                .or_default()
                                .entry((oi, di))
                                .or_insert(0.0) += load;
                        }
                    }
                }
            }
        }
        Ok(SubAreaRun {
            route_choice: rc,
            single,
            pairs,
        })
    }

    /// `SubAreaAnalysis.post_process(keep_original_ods)` (`sub_area.py:69-155`)
    /// for one demand column: rows sorted by origin, destination, and the
    /// original pair when kept (rows with equal keys keep the order entered,
    /// exited, through, interior). `demand` is the list given to [`Self::run`].
    pub fn post_process(
        &self,
        graph: &Graph,
        run: &SubAreaRun,
        demand: &[(i64, i64, f64)],
        keep_original_ods: bool,
    ) -> Vec<SubAreaDemand> {
        let g = graph;
        let inside = |n: i64| self.interior.contains(&n);
        let original = |o: i64, d: i64| keep_original_ods.then_some((o, d));
        let mut entered = Accumulator::default();
        let mut exited = Accumulator::default();
        // :92-106
        for (k, gw) in self.gateways.iter().enumerate() {
            for (&(oi, di), &load) in &run.single[k] {
                let o = g.all_nodes[oi];
                let d = g.all_nodes[di];
                let (o_in, d_in) = (inside(o), inside(d));
                if o_in && !d_in {
                    exited.add((o, gw.b_node, original(o, d)), load);
                } else if !o_in && d_in {
                    entered.add((gw.a_node, d, original(o, d)), load);
                }
            }
        }
        // :108-122: the indices are tested as they are, without mapping to node IDs.
        let mut through = Accumulator::default();
        for (&(k1, k2), m) in &run.pairs {
            let (l1, l2) = (&self.gateways[k1], &self.gateways[k2]);
            for (&(oi, di), &load) in m {
                let (o, d) = (oi as i64, di as i64);
                if !inside(o) && !inside(d) {
                    through.add((l1.a_node, l2.b_node, original(o, d)), load);
                }
            }
        }
        let mut rows: Vec<SubAreaDemand> = Vec::new();
        for (acc, flow) in [
            (entered, SubAreaFlow::Entered),
            (exited, SubAreaFlow::Exited),
            (through, SubAreaFlow::Through),
        ] {
            rows.extend(
                acc.keys
                    .into_iter()
                    .zip(acc.values)
                    .map(|((o, d, orig), v)| SubAreaDemand {
                        origin: o,
                        destination: d,
                        original: orig,
                        demand: v,
                        flow,
                    }),
            );
        }
        // :140-153
        for &(o, d, q) in demand {
            if inside(o) && inside(d) {
                rows.push(SubAreaDemand {
                    origin: o,
                    destination: d,
                    original: original(o, d),
                    demand: q,
                    flow: SubAreaFlow::Interior,
                });
            }
        }
        // .sort_index(): stable, by every level of the index.
        rows.sort_by_key(|r| (r.origin, r.destination, r.original));
        rows
    }
}

/// The gateway links and interior nodes of a polygon (`sub_area.py:46-50`):
/// links whose geometry crosses the boundary, in the order given, and nodes
/// that intersect the polygon, ascending.
pub fn polygon_selection(
    links: &[(i64, Vec<Point>)],
    nodes: &[(i64, Point)],
    rings: &[Vec<Point>],
) -> (Vec<i64>, Vec<i64>) {
    let gateway_links = links
        .iter()
        .filter(|(_, line)| line_crosses_rings(line, rings))
        .map(|(id, _)| *id)
        .collect();
    let mut interior: Vec<i64> = nodes
        .iter()
        .filter(|(_, p)| point_intersects_polygon(*p, rings))
        .map(|(id, _)| *id)
        .collect();
    interior.sort_unstable();
    (gateway_links, interior)
}

type Key = (i64, i64, Option<(i64, i64)>);

/// A Python `defaultdict(float)`: sums by key, keys in first-insertion order.
#[derive(Default)]
struct Accumulator {
    keys: Vec<Key>,
    values: Vec<f64>,
    index: HashMap<Key, usize>,
}

impl Accumulator {
    fn add(&mut self, key: Key, v: f64) {
        match self.index.get(&key) {
            Some(&i) => self.values[i] += v,
            None => {
                self.index.insert(key, self.keys.len());
                self.keys.push(key);
                // 0.0 + v, as `defaultdict(float)[k] += v` computes it.
                self.values.push(0.0 + v);
            }
        }
    }
}

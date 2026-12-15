//! Zone connectors, and the `tm-net` graphs that skims and assignment run on.
//!
//! Each zone gets one to four connectors from its centroid to network nodes:
//!
//! - Connectors attach only to nodes in the largest strongly connected
//!   network of their mode ([`crate::build::RoadNode::core`]), so every zone
//!   can reach every other.
//! - **Car** connectors attach only at nodes that touch an arterial,
//!   collector, or local street, never at a node served only by freeways,
//!   expressways, or ramps. They run at the free-flow speed this network
//!   gives a local street with no posted speed in the zone's area type
//!   ([`RoadNetwork::default_free_flow_mph`]: the region's typical local
//!   speed) and never congest.
//! - **Walk** and **bicycle** connectors attach at any node of that mode's
//!   network.
//! - No connector attaches to a node split at a barrier (a bollard for cars,
//!   a fence for walkers): the copies on its two sides share one location,
//!   and a zone could attach to the wrong side.
//! - **How many.** A zone smaller than 2 square kilometers gets one
//!   connector, to the nearest eligible node. A zone of 2 to 10 square
//!   kilometers gets a second one, to the nearest eligible node in the
//!   opposite half of the zone. A zone of 10 square kilometers or more gets
//!   up to four, the nearest eligible node in each quarter around the
//!   centroid (northeast, northwest, southwest, southeast). Candidates must
//!   lie inside the zone polygon; a zone with no eligible node inside, or no
//!   polygon, connects to the nearest eligible node anywhere. These sizes are
//!   this builder's judgment: large rural zones load the network at several
//!   points, as their trips do, and small urban zones are not spread across
//!   neighbors' streets.
//!
//! Connector length is the straight-line distance from centroid to node.
//!
//! **Length limit.** A connector stands in for the short trip from a zone's
//! doorsteps to its streets. One longer than [`MAX_CONNECTOR_MILES`] is not
//! that: the zone is usually cut off from the main network (an island, a
//! ferry-only area, a part of the county reached only through roads beyond
//! the buffer) or has no road cars may use. When a zone has a closer node,
//! connectors over the limit are dropped. When it has none, its shortest
//! connector is kept, so the model still runs, and the zone is listed in
//! [`ZoneModel::connector_issues`] and named in a warning with its distance.
//! A zone with no usable node inside its polygon is listed the same way. The
//! caller decides whether to stop.

use serde::{Deserialize, Serialize};
use tm_net::{Contraction, Graph, GraphError, GraphOptions, LinkRecord, Network, VdfFunction};

/// Car graph fields added when any link carries MTC's Akcelik curve: the
/// function code ([`VdfFunction::code`]), the alpha of that function, the
/// Akcelik delay parameter (hours squared), and tau, filled per period.
pub const PER_LINK_VDF_FIELDS: [&str; 4] = ["vdf", "vdf_alpha", "akcelik_delay_h2", "tau"];

use crate::build::{ModeNetwork, PathLink, RoadNetwork, RoadNode};
use crate::defaults::{self, AreaType, FacilityClass, METERS_PER_MILE};
use crate::geom::{LonLat, Polygon, haversine_m, planar_d2};
use crate::sources::{Notice, SourceId};
use crate::tags::Mode;

/// A zone to connect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZoneInput {
    /// The zone's ID in the model's zone system.
    pub id: i64,
    pub centroid: LonLat,
    pub polygon: Option<Polygon>,
}

/// An external station: a centroid at the region's edge, joined to the car
/// network at the nodes where a road leaves the region (for a divided road,
/// the ends of both carriageways). Stations are centroids of the car graph
/// only; the walk and bicycle graphs number them but give them no
/// connector, so walking and cycling to a station has no path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StationInput {
    /// The station's ID, which must differ from every zone's.
    pub id: i64,
    /// Where the road crosses the region's outline.
    pub location: LonLat,
    /// Car network node IDs the station connects to.
    pub nodes: Vec<i64>,
}

/// Settings for connectors.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnectorOptions {
    /// Zones smaller than this get one connector, square kilometers.
    pub two_connectors_from_km2: f64,
    /// Zones at least this large get up to four, square kilometers.
    pub four_connectors_from_km2: f64,
}

impl Default for ConnectorOptions {
    fn default() -> Self {
        ConnectorOptions {
            two_connectors_from_km2: 2.0,
            four_connectors_from_km2: 10.0,
        }
    }
}

/// One connector.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Connector {
    pub mode: Mode,
    pub zone_id: i64,
    /// Network node ID in that mode's network.
    pub node_id: i64,
    pub length_mi: f64,
    /// Car connectors only: free-flow time, minutes, and speed, mph.
    pub time_min: Option<f64>,
    pub speed_mph: Option<f64>,
    /// True when no eligible node lay inside the zone polygon (or the zone
    /// has none) and the nearest node anywhere was used.
    pub outside_zone: bool,
}

/// Longest connector accepted without a warning, miles. This builder's
/// judgment: at local-street speed it is about 10 minutes, more than a trip
/// from a doorstep to the nearest street should take.
pub const MAX_CONNECTOR_MILES: f64 = 5.0;

/// A zone whose connection to a mode's network needs the planner's eye.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnectorIssue {
    pub mode: Mode,
    pub zone_id: i64,
    /// Length of the zone's longest connector for the mode, miles.
    pub length_mi: f64,
    /// True when the zone has a polygon and no usable node of the mode's
    /// network lies inside it, so it connects to the nearest one outside.
    pub outside_zone: bool,
    /// True when even the zone's shortest connector is longer than
    /// [`MAX_CONNECTOR_MILES`].
    pub over_limit: bool,
}

/// One mode's graph, prepared for the zones.
#[derive(Clone, Debug)]
pub struct ModeGraph {
    pub mode: Mode,
    /// The `tm-net` graph. Centroids are nodes 1 to Z in zone order; network
    /// node `n` is `Z + n`. Gated stations add private nodes after these.
    /// Most network links keep their IDs; a gated two-way link has a new BA
    /// graph ID. Use `edge_link` for physical road identity and direction.
    pub graph: Graph,
    /// Network links in the mode's network. Synthetic edges are numbered after.
    pub road_links: usize,
    /// For each graph edge: index of the road link (or `None` for a
    /// connector or gate transfer) and whether it runs from physical A to B.
    pub edge_link: Vec<(Option<usize>, bool)>,
    /// Graph edge row for each edge `id` value.
    pub row_of_id: Vec<usize>,
}

/// Reachability between zones for one mode.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reachability {
    pub mode: Mode,
    pub zones: usize,
    /// Ordered pairs of different zones.
    pub pairs: u64,
    pub reachable_pairs: u64,
    /// Zones that cannot reach every other zone, or be reached from it.
    pub zones_with_gaps: Vec<i64>,
}

impl Reachability {
    pub fn share(&self) -> f64 {
        if self.pairs == 0 {
            1.0
        } else {
            self.reachable_pairs as f64 / self.pairs as f64
        }
    }
}

/// Zones connected to the car, walk, and bicycle networks, ready for skims
/// and assignment.
#[derive(Clone, Debug)]
pub struct ZoneModel {
    pub zones: Vec<ZoneInput>,
    pub connectors: Vec<Connector>,
    pub car: ModeGraph,
    /// Separate routing rules for trips that begin or end at a station.
    /// The car graphs use the same physical road capacities and travel times.
    pub terminal: Option<crate::skims::TerminalRouting>,
    pub walk: ModeGraph,
    pub bike: ModeGraph,
    /// Car free-flow time per road link and direction, minutes (BA is NaN on
    /// one-way links), as built.
    pub free_flow_ab: Vec<f64>,
    pub free_flow_ba: Vec<f64>,
    pub notices: Vec<Notice>,
    /// External stations at the end of [`ZoneModel::zones`] (see
    /// [`connect_zones_with_stations`]); 0 for zones alone.
    pub stations: usize,
    /// Zones connected by a connector over [`MAX_CONNECTOR_MILES`] or to a
    /// node outside their polygon, by mode. Empty when every zone connects
    /// normally. The run can stop on these or show them to the planner.
    pub connector_issues: Vec<ConnectorIssue>,
}

/// Errors from connecting zones.
#[derive(Debug, Clone, PartialEq)]
pub enum ZoneError {
    NoZones,
    DuplicateZone(i64),
    /// A mode's network has no node to connect to.
    EmptyNetwork(Mode),
    /// A mode's network has nodes, but none a zone connector may use (for
    /// cars: a connected node on an arterial, collector, or local street).
    NoEligibleNode(Mode),
    /// Explicit station gate evidence is missing, inconsistent, or ambiguous.
    InvalidStationGate {
        station_id: i64,
        reason: String,
    },
    Graph(GraphError),
}

impl std::fmt::Display for ZoneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZoneError::NoZones => write!(f, "no zones were given"),
            ZoneError::DuplicateZone(id) => write!(f, "zone {id} appears more than once"),
            ZoneError::EmptyNetwork(m) => write!(f, "the {} network has no nodes", m.label()),
            ZoneError::NoEligibleNode(m) => write!(
                f,
                "the {} network has no node a zone connector may use, so no zone can be \
                 connected to it",
                m.label()
            ),
            ZoneError::Graph(e) => write!(f, "{e}"),
            ZoneError::InvalidStationGate { station_id, reason } => {
                write!(f, "station {station_id} has an invalid gate: {reason}")
            }
        }
    }
}

impl std::error::Error for ZoneError {}

impl From<GraphError> for ZoneError {
    fn from(e: GraphError) -> Self {
        ZoneError::Graph(e)
    }
}

/// Smallest link time allowed in a graph, minutes. The assignment refuses
/// zero times; a link of zero length (two OpenStreetMap nodes at the same
/// spot) gets this instead.
pub const MIN_LINK_TIME_MIN: f64 = 1e-5;

/// Picks connector nodes for one zone among `eligible` (indexes into
/// `nodes`). Returns (node index, outside zone).
fn pick_nodes(
    z: &ZoneInput,
    nodes: &[RoadNode],
    eligible: &[usize],
    opts: &ConnectorOptions,
) -> Vec<(usize, bool)> {
    let c = z.centroid;
    let pt = |i: usize| LonLat {
        lon: nodes[i].lon,
        lat: nodes[i].lat,
    };
    let rank = |i: usize| (planar_d2(c, pt(i)), nodes[i].id);
    let nearest = |cands: &mut dyn Iterator<Item = usize>| -> Option<usize> {
        cands.min_by(|&x, &y| {
            let (a, b) = (rank(x), rank(y));
            a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))
        })
    };
    let inside: Vec<usize> = match &z.polygon {
        Some(p) => eligible
            .iter()
            .copied()
            .filter(|&i| p.contains(pt(i)))
            .collect(),
        None => Vec::new(),
    };
    if inside.is_empty() {
        return nearest(&mut eligible.iter().copied())
            .map(|i| vec![(i, true)])
            .unwrap_or_default();
    }
    let km2 = z.polygon.as_ref().map_or(0.0, |p| p.area_m2() / 1e6);
    let first = nearest(&mut inside.iter().copied()).expect("inside is not empty");
    let dx = |i: usize| (nodes[i].lon - c.lon) * libm::cos(c.lat.to_radians());
    let dy = |i: usize| nodes[i].lat - c.lat;
    if km2 < opts.two_connectors_from_km2 {
        return vec![(first, false)];
    }
    if km2 < opts.four_connectors_from_km2 {
        let (fx, fy) = (dx(first), dy(first));
        let second = nearest(
            &mut inside
                .iter()
                .copied()
                .filter(|&i| i != first && dx(i) * fx + dy(i) * fy < 0.0),
        );
        let mut v = vec![(first, false)];
        v.extend(second.map(|s| (s, false)));
        return v;
    }
    let mut v = Vec::new();
    for q in 0..4 {
        let in_q = |i: usize| {
            let (x, y) = (dx(i), dy(i));
            match q {
                0 => x >= 0.0 && y >= 0.0,
                1 => x < 0.0 && y >= 0.0,
                2 => x < 0.0 && y < 0.0,
                _ => x >= 0.0 && y < 0.0,
            }
        };
        if let Some(n) = nearest(&mut inside.iter().copied().filter(|&i| in_q(i))) {
            v.push((n, false));
        }
    }
    v.sort_by_key(|&(i, _)| nodes[i].id);
    v.dedup();
    v
}

/// Connector nodes for a zone with their straight-line lengths in miles,
/// after the length limit (see the module notes). Records an issue when the
/// zone connects over the limit or outside its polygon.
fn measured_picks(
    mode: Mode,
    zone: &ZoneInput,
    nodes: &[RoadNode],
    eligible: &[usize],
    opts: &ConnectorOptions,
    issues: &mut Vec<ConnectorIssue>,
) -> Vec<(usize, f64, bool)> {
    let mut v: Vec<(usize, f64, bool)> = pick_nodes(zone, nodes, eligible, opts)
        .into_iter()
        .map(|(ni, outside)| {
            let n = &nodes[ni];
            let d = haversine_m(
                zone.centroid,
                LonLat {
                    lon: n.lon,
                    lat: n.lat,
                },
            ) / METERS_PER_MILE;
            (ni, d, outside)
        })
        .collect();
    if v.is_empty() {
        return v;
    }
    let over_limit = v.iter().all(|x| x.1 > MAX_CONNECTOR_MILES);
    if over_limit {
        let nearest = v
            .iter()
            .copied()
            .min_by(|a, b| a.1.total_cmp(&b.1).then(nodes[a.0].id.cmp(&nodes[b.0].id)))
            .expect("the list is not empty");
        v = vec![nearest];
    } else {
        v.retain(|x| x.1 <= MAX_CONNECTOR_MILES);
    }
    let outside_zone = zone.polygon.is_some() && v.iter().any(|x| x.2);
    if over_limit || outside_zone {
        issues.push(ConnectorIssue {
            mode,
            zone_id: zone.id,
            length_mi: v.iter().map(|x| x.1).fold(0.0, f64::max),
            outside_zone,
            over_limit,
        });
    }
    v
}

/// The zones of a list of issues with their distances, for a notice: the
/// first 20 by zone order, then a count of the rest.
fn zone_list(issues: &[&ConnectorIssue]) -> String {
    let mut s: Vec<String> = issues
        .iter()
        .take(20)
        .map(|i| format!("zone {} ({:.1} miles)", i.zone_id, i.length_mi))
        .collect();
    if issues.len() > 20 {
        s.push(format!("and {} more", issues.len() - 20));
    }
    s.join(", ")
}

/// One link for a `tm-net` network: (id, a, b, direction, ab values, ba values).
pub(crate) type GLink = (i64, i64, i64, i8, Vec<f64>, Vec<f64>);

fn make_graph(
    mode: Mode,
    fields: &[&str],
    links: Vec<GLink>,
    zones: usize,
    road_links: usize,
) -> Result<ModeGraph, ZoneError> {
    let network = Network {
        fields: fields.iter().map(|s| s.to_string()).collect(),
        links: links
            .into_iter()
            .map(|(id, a, b, d, ab, ba)| LinkRecord {
                link_id: id,
                a_node: a,
                b_node: b,
                direction: d,
                modes: "x".into(),
                ab,
                ba,
            })
            .collect(),
    };
    let centroids: Vec<i64> = (1..=zones as i64).collect();
    let graph = Graph::build(
        &network,
        &centroids,
        GraphOptions {
            remove_dead_ends: true,
            block_centroid_flows: true,
            contraction: Contraction::Skip,
        },
    )?;
    let edge_link: Vec<(Option<usize>, bool)> = (0..graph.num_links)
        .map(|i| {
            let id = graph.edges.link_id[i] as usize;
            let road = (id <= road_links).then(|| id - 1);
            (road, graph.edges.direction[i] > 0)
        })
        .collect();
    let mut row_of_id = vec![0usize; graph.num_links];
    for i in 0..graph.num_links {
        row_of_id[graph.edges.id[i] as usize] = i;
    }
    Ok(ModeGraph {
        mode,
        graph,
        road_links,
        edge_link,
        row_of_id,
    })
}

fn path_graph(
    net: &ModeNetwork<PathLink>,
    zones: &[ZoneInput],
    stations: usize,
    opts: &ConnectorOptions,
    connectors: &mut Vec<Connector>,
    issues: &mut Vec<ConnectorIssue>,
) -> Result<ModeGraph, ZoneError> {
    if net.nodes.is_empty() {
        return Err(ZoneError::EmptyNetwork(net.mode));
    }
    let z = (zones.len() + stations) as i64;
    let eligible: Vec<usize> = (0..net.nodes.len())
        .filter(|&i| net.nodes[i].core && !net.nodes[i].barrier_split)
        .collect();
    if eligible.is_empty() {
        return Err(ZoneError::NoEligibleNode(net.mode));
    }
    let mut links: Vec<GLink> = net
        .links
        .iter()
        .map(|l| {
            let d = l.length_mi;
            (
                l.id,
                z + l.a_node,
                z + l.b_node,
                if l.two_way { 0 } else { 1 },
                vec![d.max(MIN_LINK_TIME_MIN), d],
                vec![d.max(MIN_LINK_TIME_MIN), d],
            )
        })
        .collect();
    let mut next = net.links.len() as i64;
    for (zi, zone) in zones.iter().enumerate() {
        for (ni, d, outside) in measured_picks(net.mode, zone, &net.nodes, &eligible, opts, issues)
        {
            let n = &net.nodes[ni];
            next += 1;
            links.push((
                next,
                zi as i64 + 1,
                z + n.id,
                0,
                vec![d.max(MIN_LINK_TIME_MIN), d],
                vec![d.max(MIN_LINK_TIME_MIN), d],
            ));
            connectors.push(Connector {
                mode: net.mode,
                zone_id: zone.id,
                node_id: n.id,
                length_mi: d,
                time_min: None,
                speed_mph: None,
                outside_zone: outside,
            });
        }
    }
    make_graph(
        net.mode,
        &["cost", "distance"],
        links,
        zones.len() + stations,
        net.links.len(),
    )
}

/// Connects zones to the car, walk, and bicycle networks and prepares the
/// graphs for skims and assignment.
pub fn connect_zones(
    net: &RoadNetwork,
    zones: &[ZoneInput],
    opts: &ConnectorOptions,
) -> Result<ZoneModel, ZoneError> {
    connect(net, zones, &[], &[], false, opts)
}

/// [`connect_zones`] with external stations after the zones: centroids
/// `Z + 1` to `Z + S` of every graph, in the order given, listed after the
/// zones in [`ZoneModel::zones`] (with no polygon). Each station's car
/// connectors run from its location to each of its nodes, two ways, at the
/// free-flow speed of the fastest link at the node, and never congest. The
/// zones' own connectors are the ones [`connect_zones`] makes, so skims
/// between zones are unchanged: paths never pass through a centroid.
pub fn connect_zones_with_stations(
    net: &RoadNetwork,
    zones: &[ZoneInput],
    stations: &[StationInput],
    opts: &ConnectorOptions,
) -> Result<ZoneModel, ZoneError> {
    connect(net, zones, stations, &[], false, opts)
}

/// Connects stations with optional, evidenced gate constraints. Stations absent
/// from `gates` keep the ordinary bidirectional connector behavior. Construct
/// each constraint with [`crate::StationGate::from_crossings`].
///
/// A constrained station must traverse an inbound crossing first and an
/// outbound crossing last, even when its outer nodes have buffer bypasses.
/// Road costs, distances and directional volumes retain their physical link
/// identity. Private gate nodes use fixed, zero-distance transfer edges with
/// the smallest positive normal time (`f64::MIN_POSITIVE`), required by the
/// assignment kernel. That time is below the precision of the road-time floor.
/// No reachability or corridor-through share is inferred from this constraint.
pub fn connect_zones_with_station_gates(
    net: &RoadNetwork,
    zones: &[ZoneInput],
    stations: &[StationInput],
    gates: &[crate::StationGate],
    opts: &ConnectorOptions,
) -> Result<ZoneModel, ZoneError> {
    connect(net, zones, stations, gates, false, opts)
}

/// Each verified station acts as an endpoint for travel across the boundary.
/// A trip with a station end cannot use any verified gate as an intermediate
/// link. This rules out entering the region just to turn back out through
/// the same crossing. Trips between two internal zones retain buffer routes.
/// Both sets of trips share physical road capacity at equilibrium.
///
/// Skims report infinity for inaccessible station pairs. Give the assignment
/// positive station trips only on reachable off-diagonal cells.
pub fn connect_zones_with_terminal_stations(
    net: &RoadNetwork,
    zones: &[ZoneInput],
    stations: &[StationInput],
    gates: &[crate::StationGate],
    opts: &ConnectorOptions,
) -> Result<ZoneModel, ZoneError> {
    connect(net, zones, stations, gates, true, opts)
}

fn connect(
    net: &RoadNetwork,
    zones: &[ZoneInput],
    stations: &[StationInput],
    gates: &[crate::StationGate],
    terminal_stations: bool,
    opts: &ConnectorOptions,
) -> Result<ZoneModel, ZoneError> {
    if zones.is_empty() {
        return Err(ZoneError::NoZones);
    }
    let mut ids: Vec<i64> = zones
        .iter()
        .map(|z| z.id)
        .chain(stations.iter().map(|s| s.id))
        .collect();
    ids.sort_unstable();
    for w in ids.windows(2) {
        if w[0] == w[1] {
            return Err(ZoneError::DuplicateZone(w[0]));
        }
    }
    let car = &net.car;
    if car.nodes.is_empty() {
        return Err(ZoneError::EmptyNetwork(Mode::Car));
    }
    let z = (zones.len() + stations.len()) as i64;
    // Car connector nodes: those touching an arterial, collector, or local street.
    let mut ok = vec![false; car.nodes.len()];
    for l in &car.links {
        if matches!(
            l.class,
            FacilityClass::Arterial | FacilityClass::Collector | FacilityClass::Local
        ) {
            ok[(l.a_node - 1) as usize] = true;
            ok[(l.b_node - 1) as usize] = true;
        }
    }
    let eligible: Vec<usize> = (0..car.nodes.len())
        .filter(|&i| ok[i] && car.nodes[i].core && !car.nodes[i].barrier_split)
        .collect();
    if eligible.is_empty() {
        return Err(ZoneError::NoEligibleNode(Mode::Car));
    }
    let mut floored = 0u64;
    let floor = |t: f64, n: &mut u64| {
        if t < MIN_LINK_TIME_MIN {
            *n += 1;
            MIN_LINK_TIME_MIN
        } else {
            t
        }
    };
    // With MTC's Akcelik curve on any link, every edge also carries its
    // function code, its alpha for that function, the Akcelik delay
    // parameter, and a tau column the assignment fills for the period's
    // capacity (see `skims::assign_period`). A default network's graph is
    // unchanged.
    let per_link = net.uses_akcelik();
    let extra = |alpha: f64, ak: Option<&crate::build::AkcelikCurve>| -> Vec<f64> {
        match ak {
            Some(a) => vec![
                f64::from(VdfFunction::Akcelik.code()),
                defaults::MTC_AKCELIK_ALPHA_MIN,
                a.delay_h2,
                0.0,
            ],
            None => vec![f64::from(VdfFunction::Bpr.code()), alpha, 0.0, 0.0],
        }
    };
    let mut links: Vec<GLink> = Vec::with_capacity(car.links.len() + 4 * zones.len());
    for l in &car.links {
        let ab = &l.ab;
        let ba = l.ba.as_ref().unwrap_or(ab);
        let vals = |d: &crate::build::DirAttrs, n: &mut u64| {
            let mut v = vec![
                floor(d.time_min, n),
                l.length_mi,
                d.capacity_vph,
                d.bpr_alpha,
                d.bpr_beta,
            ];
            if per_link {
                v.extend(extra(d.bpr_alpha, d.akcelik.as_ref()));
            }
            v
        };
        let va = vals(ab, &mut floored);
        let vb = if l.ba.is_some() {
            vals(ba, &mut floored)
        } else {
            va.clone()
        };
        links.push((
            l.id,
            z + l.a_node,
            z + l.b_node,
            if l.two_way() { 0 } else { 1 },
            va,
            vb,
        ));
    }
    let mut next = car.links.len() as i64;
    let gate_plan =
        crate::station_gates::prepare(net, stations, gates, z, &mut links, &mut next, per_link)?;
    let mut connectors = Vec::new();
    let mut issues: Vec<ConnectorIssue> = Vec::new();
    for (zi, zone) in zones.iter().enumerate() {
        let area = net.area_type_at(zone.centroid);
        let (speed, _) = net.default_free_flow_mph(FacilityClass::Local, area);
        let picks = measured_picks(Mode::Car, zone, &car.nodes, &eligible, opts, &mut issues);
        for (ni, d, outside) in picks {
            let n = &car.nodes[ni];
            let t = (d / speed * 60.0).max(MIN_LINK_TIME_MIN);
            let (alpha, beta) = defaults::bpr_parameters(FacilityClass::Connector, area);
            next += 1;
            let mut v = vec![t, d, defaults::CONNECTOR_CAPACITY_VPH, alpha, beta];
            if per_link {
                v.extend(extra(alpha, None));
            }
            links.push((next, zi as i64 + 1, z + n.id, 0, v.clone(), v));
            connectors.push(Connector {
                mode: Mode::Car,
                zone_id: zone.id,
                node_id: n.id,
                length_mi: d,
                time_min: Some(t),
                speed_mph: Some(speed),
                outside_zone: outside,
            });
        }
    }
    // Station connectors: to each node, at the free-flow speed of the
    // fastest link that touches it.
    let mut fastest = vec![0.0f64; car.nodes.len()];
    for l in &car.links {
        let mph =
            l.ab.free_flow_mph
                .max(l.ba.as_ref().map_or(0.0, |d| d.free_flow_mph));
        for n in [l.a_node, l.b_node] {
            let k = (n - 1) as usize;
            fastest[k] = fastest[k].max(mph);
        }
    }
    for (si, st) in stations.iter().enumerate() {
        let centroid = zones.len() as i64 + si as i64 + 1;
        for (node, graph_node, direction) in gate_plan.attachments(st, z) {
            if node < 1 || node as usize > car.nodes.len() {
                return Err(ZoneError::Graph(GraphError::UnknownNode(node)));
            }
            let n = car.node(node);
            let d = haversine_m(
                st.location,
                LonLat {
                    lon: n.lon,
                    lat: n.lat,
                },
            ) / METERS_PER_MILE;
            let mph = if fastest[(node - 1) as usize] > 0.0 {
                fastest[(node - 1) as usize]
            } else {
                30.0
            };
            let t = (d / mph * 60.0).max(MIN_LINK_TIME_MIN);
            let area = net.area_type_at(st.location);
            let (alpha, beta) = defaults::bpr_parameters(FacilityClass::Connector, area);
            next += 1;
            let mut v = vec![t, d, defaults::CONNECTOR_CAPACITY_VPH, alpha, beta];
            if per_link {
                v.extend(extra(alpha, None));
            }
            links.push((next, centroid, graph_node, direction, v.clone(), v));
            connectors.push(Connector {
                mode: Mode::Car,
                zone_id: st.id,
                node_id: node,
                length_mi: d,
                time_min: Some(t),
                speed_mph: Some(mph),
                outside_zone: false,
            });
        }
    }
    let mut fields = vec!["time", "distance", "capacity", "alpha", "beta"];
    if per_link {
        fields.extend(PER_LINK_VDF_FIELDS);
    }
    let terminal = if terminal_stations && !gates.is_empty() {
        let mut graph = make_graph(
            Mode::Car,
            &fields,
            gate_plan.terminal_links(&links),
            zones.len() + stations.len(),
            car.links.len(),
        )?;
        gate_plan.map_edges(&mut graph);
        let ids = zones
            .iter()
            .map(|z| z.id)
            .chain(stations.iter().map(|s| s.id))
            .collect();
        Some(crate::skims::TerminalRouting::new(graph, ids, zones.len())?)
    } else {
        None
    };
    let mut car_graph = make_graph(
        Mode::Car,
        &fields,
        links,
        zones.len() + stations.len(),
        car.links.len(),
    )?;
    gate_plan.map_edges(&mut car_graph);
    let walk = path_graph(
        &net.walk,
        zones,
        stations.len(),
        opts,
        &mut connectors,
        &mut issues,
    )?;
    let bike = path_graph(
        &net.bike,
        zones,
        stations.len(),
        opts,
        &mut connectors,
        &mut issues,
    )?;

    let how_many = if opts.four_connectors_from_km2 <= 0.0 {
        "up to four per zone of any size (one per quarter around the centroid)".to_string()
    } else {
        format!(
            "one per zone under {:.0} square kilometers, two from {:.0} to {:.0}, and up to \
             four (one per quarter around the centroid) at {:.0} or more",
            opts.two_connectors_from_km2,
            opts.two_connectors_from_km2,
            opts.four_connectors_from_km2,
            opts.four_connectors_from_km2
        )
    };
    let mut notices = vec![Notice::info(
        "connectors",
        format!(
            "Zone connectors: {how_many}; car \
             connectors attach only where an arterial, collector, or local street meets the \
             node, never at freeways, expressways, or ramps. Car connectors run over the \
             straight-line distance at the free-flow speed this network gives a local street \
             with no posted speed in the zone's area type ({}), and never congest. A straight \
             line at that speed understates the time to leave a zone with winding or unpaved \
             local roads. Connectors longer than {} miles are dropped when the zone has a closer \
             one. {} car, {} walk, and {} bicycle connectors were made.",
            {
                let mut speeds: Vec<String> = Vec::new();
                for area in AreaType::ALL {
                    if zones.iter().any(|z| net.area_type_at(z.centroid) == area) {
                        let (mph, regional) = net.default_free_flow_mph(FacilityClass::Local, area);
                        speeds.push(format!(
                            "{mph:.1} mph in {} zones, from {}",
                            area.label(),
                            if regional {
                                "the region's typical posted speed for local streets"
                            } else {
                                "MTC's table"
                            }
                        ));
                    }
                }
                speeds.join("; ")
            },
            MAX_CONNECTOR_MILES,
            connectors.iter().filter(|c| c.mode == Mode::Car).count(),
            connectors.iter().filter(|c| c.mode == Mode::Walk).count(),
            connectors.iter().filter(|c| c.mode == Mode::Bike).count(),
        ),
        Some(SourceId::BuilderJudgment),
    )];
    for mode in Mode::ALL {
        let over: Vec<&ConnectorIssue> = issues
            .iter()
            .filter(|i| i.mode == mode && i.over_limit)
            .collect();
        if !over.is_empty() {
            notices.push(Notice::warning(
                "connectors",
                format!(
                    "{} zone(s) reach the {} network only by a connector longer than {} miles: \
                     {}. No closer usable node exists. Their travel times rest on a straight \
                     line, not on roads. Check whether each is cut off from the main network: an \
                     island, an area served only by ferry, or a part of the county reached only \
                     through roads beyond the buffer.",
                    over.len(),
                    mode.label(),
                    MAX_CONNECTOR_MILES,
                    zone_list(&over)
                ),
                Some(SourceId::BuilderJudgment),
            ));
        }
        let outside: Vec<&ConnectorIssue> = issues
            .iter()
            .filter(|i| i.mode == mode && i.outside_zone && !i.over_limit)
            .collect();
        if !outside.is_empty() {
            notices.push(Notice::warning(
                "connectors",
                format!(
                    "{} zone(s) have no usable {} network node inside their polygon and connect \
                     to the nearest one outside: {}. Roads inside such a zone, if any, are closed \
                     to this mode or not connected to the main network.",
                    outside.len(),
                    mode.label(),
                    zone_list(&outside)
                ),
                Some(SourceId::BuilderJudgment),
            ));
        }
    }
    if floored > 0 {
        notices.push(Notice::info(
            "network",
            format!(
                "{floored} link direction(s) have zero length (OpenStreetMap nodes at the same \
                 spot) and were given a time of {MIN_LINK_TIME_MIN} minutes."
            ),
            None,
        ));
    }
    notices.push(Notice::info(
        "skims",
        "Intrazonal values: a zone's time and distance to itself are half the time and distance \
         to its nearest neighbor zone (nearest by the skimmed cost: time for car, distance for \
         walking and cycling).",
        Some(SourceId::BuilderJudgment),
    ));

    let free_flow_ab = car.links.iter().map(|l| l.ab.time_min).collect();
    let free_flow_ba = car
        .links
        .iter()
        .map(|l| l.ba.as_ref().map_or(f64::NAN, |d| d.time_min))
        .collect();
    let mut all_zones = zones.to_vec();
    all_zones.extend(stations.iter().map(|s| ZoneInput {
        id: s.id,
        centroid: s.location,
        polygon: None,
    }));
    Ok(ZoneModel {
        stations: stations.len(),
        zones: all_zones,
        connectors,
        car: car_graph,
        terminal,
        walk,
        bike,
        free_flow_ab,
        free_flow_ba,
        notices,
        connector_issues: issues,
    })
}

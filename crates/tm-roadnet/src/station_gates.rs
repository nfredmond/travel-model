//! Explicit regional station gates. No direction is inferred from proximity.

use std::collections::{BTreeMap, BTreeSet};

use crate::build::RoadNetwork;
use crate::defaults;
use crate::zones::{GLink, ModeGraph, StationInput, ZoneError};

/// Travel direction on the original physical road link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkDirection {
    Ab,
    Ba,
}

/// Travel across the region's boundary, established by crossing endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StationMovement {
    Inbound,
    Outbound,
}

/// One verified direction of a selected boundary-crossing link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectedStationCrossing {
    pub link_id: i64,
    pub direction: LinkDirection,
    pub movement: StationMovement,
    pub outer_node: i64,
    pub inner_node: i64,
}

/// An opt-in gate, bound to a station and explicit physical crossing links.
/// Its private fields prevent construction without validation. Both directions
/// must be established. A two-way crossing supplies both on the same outer node.
#[derive(Clone, Debug, PartialEq)]
pub struct StationGate {
    station: StationInput,
    crossings: Vec<DirectedStationCrossing>,
}

fn invalid(station_id: i64, reason: impl Into<String>) -> ZoneError {
    ZoneError::InvalidStationGate {
        station_id,
        reason: reason.into(),
    }
}

impl StationGate {
    /// Select exact IDs from `net.boundary_crossings`. Each selected record
    /// must uniquely identify a road link and its inner and outer endpoints.
    /// The selected outer nodes must cover exactly `station.nodes`; at least
    /// one inbound and one outbound direction must exist. Unknown or ambiguous
    /// crossings and one-direction-only stations return an error. Callers may
    /// then deliberately keep such a station unconstrained.
    ///
    /// This uses saved boundary evidence, not road names, nearest-node guesses,
    /// or largest-component membership. Rebuild the gate after network edits.
    pub fn from_crossings(
        net: &RoadNetwork,
        station: &StationInput,
        link_ids: &[i64],
    ) -> Result<Self, ZoneError> {
        let fail = |s: String| invalid(station.id, s);
        let mut selected = BTreeSet::new();
        let mut outer_nodes = BTreeSet::new();
        let mut crossings = Vec::new();
        for &id in link_ids {
            if !selected.insert(id) {
                return Err(fail(format!("crossing link {id} is selected twice")));
            }
            let road = id
                .checked_sub(1)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| net.car.links.get(i))
                .filter(|l| l.id == id)
                .ok_or_else(|| fail(format!("unknown crossing link {id}")))?;
            let mut matches = net.boundary_crossings.iter().filter(|c| c.link_id == id);
            let c = matches
                .next()
                .ok_or_else(|| fail(format!("link {id} has no boundary-crossing evidence")))?;
            if matches.next().is_some() {
                return Err(fail(format!("link {id} has ambiguous boundary crossings")));
            }
            let inward_ab = road.a_node == c.outer_node && road.b_node == c.inner_node;
            let outward_ab = road.b_node == c.outer_node && road.a_node == c.inner_node;
            if c.outer_node == c.inner_node
                || !(inward_ab || outward_ab)
                || [c.outer_node, c.inner_node]
                    .iter()
                    .any(|&n| n < 1 || n as usize > net.car.nodes.len())
                || c.outward
                    != if road.two_way() {
                        None
                    } else {
                        Some(outward_ab)
                    }
            {
                return Err(fail(format!(
                    "link {id} has inconsistent crossing endpoints or direction"
                )));
            }
            outer_nodes.insert(c.outer_node);
            for direction in [LinkDirection::Ab, LinkDirection::Ba] {
                if direction == LinkDirection::Ba && !road.two_way() {
                    continue;
                }
                let inbound = inward_ab == (direction == LinkDirection::Ab);
                crossings.push(DirectedStationCrossing {
                    link_id: id,
                    direction,
                    movement: if inbound {
                        StationMovement::Inbound
                    } else {
                        StationMovement::Outbound
                    },
                    outer_node: c.outer_node,
                    inner_node: c.inner_node,
                });
            }
        }
        let station_nodes: BTreeSet<_> = station.nodes.iter().copied().collect();
        if station_nodes.len() != station.nodes.len() || station_nodes != outer_nodes {
            return Err(fail(
                "selected crossings must cover every station node exactly".into(),
            ));
        }
        if !crossings
            .iter()
            .any(|c| c.movement == StationMovement::Inbound)
            || !crossings
                .iter()
                .any(|c| c.movement == StationMovement::Outbound)
        {
            return Err(fail(
                "at least one inbound and one outbound crossing are required".into(),
            ));
        }
        Ok(Self {
            station: station.clone(),
            crossings,
        })
    }

    pub fn station_id(&self) -> i64 {
        self.station.id
    }

    pub fn crossings(&self) -> &[DirectedStationCrossing] {
        &self.crossings
    }
}

pub(crate) struct GatePlan {
    // (physical outer node, private graph node, station connector direction).
    attachments: BTreeMap<i64, Vec<(i64, i64, i8)>>,
    // A split BA edge keeps the physical BA attributes but needs a new graph ID.
    reverse_links: BTreeMap<i64, usize>,
    /// Rows of synthetic transitions between private ports and the buffer.
    transfers: Vec<usize>,
}

impl GatePlan {
    pub fn attachments(&self, station: &StationInput, offset: i64) -> Vec<(i64, i64, i8)> {
        self.attachments
            .get(&station.id)
            .cloned()
            .unwrap_or_else(|| station.nodes.iter().map(|&n| (n, offset + n, 0)).collect())
    }

    /// Disable access to the buffer via a verified station, preserving every
    /// edge ID and direction in both graphs. As in Network::exclude_links,
    /// turning a positive-cost transfer into a self-loop removes it from paths.
    /// A station connector stays attached to its own side of the private port.
    pub fn terminal_links(&self, links: &[GLink]) -> Vec<GLink> {
        let mut out = links.to_vec();
        for &row in &self.transfers {
            out[row].2 = out[row].1;
        }
        out
    }

    pub fn map_edges(&self, graph: &mut ModeGraph) {
        for (row, &id) in graph.graph.edges.link_id.iter().enumerate() {
            if let Some(&physical) = self.reverse_links.get(&id) {
                graph.edge_link[row] = (Some(physical), false);
            }
        }
    }
}

pub(crate) fn prepare(
    net: &RoadNetwork,
    stations: &[StationInput],
    gates: &[StationGate],
    offset: i64,
    links: &mut Vec<GLink>,
    next_link: &mut i64,
    per_link_vdf: bool,
) -> Result<GatePlan, ZoneError> {
    let mut plan = GatePlan {
        attachments: BTreeMap::new(),
        reverse_links: BTreeMap::new(),
        transfers: Vec::new(),
    };
    let mut claimed = BTreeSet::new();
    // Revalidate before graph edits, including stale gates from another network.
    for gate in gates {
        let id = gate.station_id();
        if !stations.iter().any(|s| s == &gate.station) {
            return Err(invalid(id, "the gate does not match a supplied station"));
        }
        if plan.attachments.insert(id, Vec::new()).is_some() {
            return Err(invalid(
                id,
                "more than one gate is supplied for this station",
            ));
        }
        let ids: BTreeSet<_> = gate.crossings.iter().map(|c| c.link_id).collect();
        let current =
            StationGate::from_crossings(net, &gate.station, &ids.into_iter().collect::<Vec<_>>())?;
        let mut expected = gate.crossings.clone();
        expected.sort_by_key(|c| (c.link_id, c.direction == LinkDirection::Ba));
        if expected != current.crossings {
            return Err(invalid(id, "the network's crossing evidence has changed"));
        }
        for c in &gate.crossings {
            if !claimed.insert((c.link_id, c.direction == LinkDirection::Ab)) {
                return Err(invalid(
                    id,
                    "a directed crossing is claimed by multiple stations",
                ));
            }
        }
    }
    let mut next_node = offset + net.car.nodes.len() as i64;
    let mut reverse_rows = BTreeMap::new();
    for gate in gates {
        for c in &gate.crossings {
            let physical = (c.link_id - 1) as usize;
            if links[physical].3 == 0 {
                let mut reverse = links[physical].clone();
                *next_link += 1;
                reverse.0 = *next_link;
                reverse.3 = -1;
                links[physical].3 = 1;
                reverse_rows.insert(c.link_id, links.len());
                plan.reverse_links.insert(*next_link, physical);
                links.push(reverse);
            }
            let row = if c.direction == LinkDirection::Ba {
                reverse_rows[&c.link_id]
            } else {
                physical
            };
            next_node += 1;
            let port = next_node;
            // The outer endpoint is the tail inbound and the head outbound.
            let edge = &mut links[row];
            if edge.1 == offset + c.outer_node {
                edge.1 = port;
            } else {
                edge.2 = port;
            }
            let inbound = c.movement == StationMovement::Inbound;
            let (a, b) = if inbound {
                (offset + c.outer_node, port)
            } else {
                (port, offset + c.outer_node)
            };
            // Positive normal time satisfies tm-net's assignment validation.
            // Alpha zero keeps this topology-only transfer fixed at every flow.
            let mut v = vec![
                f64::MIN_POSITIVE,
                0.0,
                defaults::CONNECTOR_CAPACITY_VPH,
                0.0,
                1.0,
            ];
            if per_link_vdf {
                v.extend([0.0, 0.0, 0.0, 0.0]);
            }
            *next_link += 1;
            plan.transfers.push(links.len());
            links.push((*next_link, a, b, 1, v.clone(), v));
            plan.attachments
                .get_mut(&gate.station_id())
                .expect("validated gate")
                .push((c.outer_node, port, if inbound { 1 } else { -1 }));
        }
    }
    Ok(plan)
}

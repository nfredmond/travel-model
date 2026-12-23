//! A conditional conservation check for a limited-access highway that
//! crosses the boundary twice. It uses only the two carriageways of one
//! numbered motorway and its own access counts. An unresolved branch,
//! ambiguous count or incompatible station total prevents an adjustment.
//! This is a model assumption, not a measured origin-destination table.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tm_check::traffic::{HpmsLayer, InputCount, SectionMatch, count_sections};
use tm_data::hpms::HpmsRegion;
use tm_roadnet::RoadNetwork;

use super::factors::StationClass;
use super::stations::Station;
use super::through::{ThroughTrips, balance_seeded};

pub const METHOD: &str = "For a divided freeway crossing the boundary twice, the model checks each carriageway and every mapped entrance and exit between the crossings. When both station counts and every ramp count come from one HPMS release, it estimates the minimum direct through traffic as half the difference between the sum of the two boundary counts and the sum of ramp counts, with a lower limit of zero. Each trip crossing just one end must use at least one counted ramp. This assumes no other access, no U-turns between carriageways and comparable annual traffic counts. An isolated loop returning to the same carriageway adds no trips. HPMS estimates can reflect different collection dates. The result is a conditional estimate for a modeled weekday, not a measured trip table. The model splits it equally by direction and leaves room for commuting and both truck counts at each end.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ramp {
    pub link_id: i64,
    pub entering: bool,
    pub route_id: String,
    pub aadt: i64,
    /// One source route can have adjacent sections carrying a single count.
    pub objectids: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Corridor {
    pub road: String,
    pub station_ids: [i64; 2],
    pub layer: HpmsLayer,
    pub gate_aadt: [i64; 2],
    pub gate_links: [Vec<i64>; 2],
    pub ramps: Vec<Ramp>,
    pub return_loop_links: Vec<i64>,
    pub ramp_aadt: i64,
    pub conditional_minimum: f64,
    pub feasible_maximum: f64,
    pub initial_targets: [f64; 2],
    pub applied: bool,
    pub reason: String,
    /// Two-way totals for through cars, single-unit and combination trucks.
    pub vehicles: [f64; 3],
}

impl Corridor {
    pub fn inputs(&self) -> impl Iterator<Item = InputCount> + '_ {
        self.ramps
            .iter()
            .filter(move |_| self.applied)
            .flat_map(move |r| {
                r.objectids.iter().map(move |&objectid| InputCount {
                    layer: self.layer.clone(),
                    objectid,
                    route_id: r.route_id.clone(),
                    aadt: r.aadt,
                })
            })
    }
}

/// Restrict eligibility to paired, counted motorway stations. Median
/// substitutions or differing releases do not establish a balance.
pub fn identify(
    stations: &[Station],
    net: &RoadNetwork,
    hpms: &HpmsRegion,
    matches: &[SectionMatch],
) -> Inventory {
    let mut refs: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for s in stations {
        if let Some(key) = &s.road_key
            && s.class == StationClass::Freeway
            && key.chars().any(|c| c.is_ascii_digit())
        {
            refs.entry(key).or_default().push(s);
        }
    }
    let mut inventory = Inventory::default();
    let mut graph = None;
    for (key, group) in refs {
        let [a, b] = group.as_slice() else {
            continue;
        };
        let skip = |reason: &str| format!("{} (stations {} and {}): {reason}", a.road, a.id, b.id);
        let (Some(low), Some(high)) = (&a.count, &b.count) else {
            inventory
                .skipped
                .push(skip("at least one station has no direct HPMS count"));
            continue;
        };
        if low.layer != high.layer
            || low.layer.year == 0
            || low.layer.state_fips.is_empty()
            || low.objectid == high.objectid
            || low.route_id.is_empty()
            || low.route_id != high.route_id
            || [low, high]
                .iter()
                .any(|c| c.aadt <= 0 || c.facility_type != 2 || !matches!(c.f_system, 1 | 2))
            || [a, b].iter().any(|s| s.links.len() != 2)
        {
            inventory.skipped.push(skip("the two gates lack separate two-way counts for the same highway and release or lack two crossings each"));
            continue;
        }
        let graph = graph.get_or_insert_with(|| Topology::from_network(net, hpms, matches));
        let (ramps, return_loop_links) = match graph.inventory([a, b], key, &low.layer) {
            Ok(inv) => inv,
            Err(message) => {
                inventory.skipped.push(skip(&message));
                continue;
            }
        };
        let ramp_aadt = ramps.iter().map(|r| r.aadt).sum::<i64>();
        let lower = ((low.aadt as f64 + high.aadt as f64 - ramp_aadt as f64) * 0.5).max(0.0);
        inventory.corridors.push(Corridor {
            road: a.road.clone(),
            station_ids: [a.id, b.id],
            layer: low.layer.clone(),
            gate_aadt: [low.aadt, high.aadt],
            gate_links: [a.links.clone(), b.links.clone()],
            ramps,
            return_loop_links,
            ramp_aadt,
            conditional_minimum: lower,
            feasible_maximum: 0.0,
            initial_targets: [0.0; 2],
            applied: false,
            reason: String::new(),
            vehicles: [0.0; 3],
        });
    }
    inventory
}

/// Retain room for each station's own commuting demand. A through
/// truck consumes the same truck class at both ends. Start with mean
/// proportions and raise truck demand only as far as necessary to keep
/// the residual car demand within both counts. Never exceed a class cap.
fn vehicle_mix(stations: [&Station; 2], commute: [f64; 2], trips: f64) -> (f64, Option<[f64; 3]>) {
    let [a, b] = stations;
    if !trips.is_finite()
        || trips < 0.0
        || commute.iter().any(|v| !v.is_finite() || *v < 0.0)
        || stations.iter().any(|s| {
            [s.aadt, s.single_unit, s.combination]
                .iter()
                .any(|v| !v.is_finite() || *v < 0.0)
                || s.aadt < s.single_unit + s.combination
        })
    {
        return (0.0, None);
    }
    let room = |s: &Station, work: f64| s.aadt - s.single_unit - s.combination - work;
    let cars = room(a, commute[0]).min(room(b, commute[1]));
    let cap = [
        a.single_unit.min(b.single_unit),
        a.combination.min(b.combination),
    ];
    let max = (cars + cap[0] + cap[1]).max(0.0);
    if cars < 0.0 || trips > max || a.aadt <= 0.0 || b.aadt <= 0.0 {
        return (if cars < 0.0 { 0.0 } else { max }, None);
    }
    let mean = |m: f64, n: f64| trips * 0.5 * (m / a.aadt + n / b.aadt);
    let single = mean(a.single_unit, b.single_unit).min(cap[0]);
    let combo = mean(a.combination, b.combination).min(cap[1]);
    let extra = (trips - cars - single - combo).max(0.0);
    let available = (cap[0] - single) + (cap[1] - combo);
    let first = if available > 0.0 {
        extra * (cap[0] - single) / available
    } else {
        0.0
    };
    let split = [
        (trips - single - combo - extra).max(0.0),
        single + first,
        combo + (extra - first),
    ];
    (max, Some(split))
}

/// Reserve only corridors whose conditional minimum exceeds both prior
/// targets. These gates have no remaining through target to distribute.
/// Rebalance the original seed over the other stations once, preserving
/// their margins and each reserved corridor's direct OD in both directions.
pub fn constrain(
    corridors: &mut [Corridor],
    stations: &[Station],
    commute: &[f64],
    base: ThroughTrips,
    seed: &dyn Fn(usize, usize) -> f64,
) -> ThroughTrips {
    let n = stations.len();
    let ids: BTreeMap<_, _> = stations
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let mut target = base.target.clone();
    let mut keep = Vec::new();
    for c in corridors {
        let [i, j] = c.station_ids.map(|id| ids[&id]);
        c.initial_targets = [base.target[i], base.target[j]];
        let t = c.conditional_minimum;
        let (max, split) = vehicle_mix([&stations[i], &stations[j]], [commute[i], commute[j]], t);
        c.feasible_maximum = max;
        c.applied = false;
        c.vehicles = [0.0; 3];
        if t <= base.target[i].max(base.target[j]) {
            c.reason =
                "The conditional minimum does not exceed both population-based targets.".into();
        } else if [seed(i, j), seed(j, i)]
            .iter()
            .any(|v| !v.is_finite() || *v <= 0.0)
        {
            c.reason = "The two gates lack eligible paths in both directions.".into();
        } else if let Some(mix) = split {
            c.vehicles = mix;
            c.applied = true;
            c.reason = "The conditional minimum exceeds both original targets and fits both counts after commuting.".into();
            target[i] = 0.0;
            target[j] = 0.0;
            keep.push((i, j, t, mix));
        } else {
            c.reason = "The counts cannot accommodate this estimate, truck classes and the modeled commuters together. The model retains the population-based estimate.".into();
        }
    }
    if keep.is_empty() {
        return base;
    }
    let mut result = balance_seeded(&target, seed);
    for (i, j, t, mix) in keep {
        for (o, d) in [(i, j), (j, i)] {
            result.target[o] = t;
            result.achieved[o] = t;
            result.trips[o * n + d] = t * 0.5;
            result.corridor_mix.push((o * n + d, mix.map(|v| v * 0.5)));
        }
    }
    result
}

#[cfg(test)]
mod tests;

#[derive(Debug, Default)]
pub struct Inventory {
    pub corridors: Vec<Corridor>,
    pub skipped: Vec<String>,
}

#[derive(Clone, Debug)]
struct Link<'a> {
    from: i64,
    to: i64,
    one_way: bool,
    inside: bool,
    highway: &'a str,
    route: &'a str,
}

impl Link<'_> {
    fn mainline(&self, key: &str) -> bool {
        self.highway == "motorway" && self.route.trim().eq_ignore_ascii_case(key) && self.one_way
    }
}

/// Only traversed when a pair has the same road reference, two physical
/// crossings at each end and compatible HPMS mainline counts.
#[derive(Default)]
struct Topology<'a> {
    links: BTreeMap<i64, Link<'a>>,
    incident: BTreeMap<i64, Vec<i64>>,
    /// Direction at a boundary, true for outbound.
    gates: BTreeMap<i64, bool>,
    /// One match per independently counted movement, after grouping.
    counts: BTreeMap<i64, Vec<(HpmsLayer, Ramp)>>,
}

impl<'a> Topology<'a> {
    fn from_network(net: &'a RoadNetwork, hpms: &HpmsRegion, matches: &[SectionMatch]) -> Self {
        let mut graph = Self::default();
        // A road that leaves the counties and comes back stays in the study
        // area the whole way.
        let outside: BTreeSet<i64> = net.outside_roads.links.iter().copied().collect();
        for edge in &net.car.links {
            graph.add(
                edge.id,
                Link {
                    from: edge.a_node,
                    to: edge.b_node,
                    one_way: !edge.two_way(),
                    inside: outside.contains(&edge.id)
                        || (edge.inside_region && !edge.crosses_boundary),
                    highway: &edge.highway,
                    route: edge.route_ref.as_deref().unwrap_or(""),
                },
            );
        }
        for c in &net.boundary_crossings {
            if let Some(out) = c.outward {
                graph.gates.insert(c.link_id, out);
            }
        }
        let rows: BTreeMap<_, _> = matches
            .iter()
            .map(|m| ((&m.layer, m.objectid), m))
            .collect();
        for group in count_sections(matches, hpms) {
            if group.facility_type != 4 || !group.compared() || group.sections.is_empty() {
                continue;
            }
            let sections: Option<Vec<_>> = group
                .sections
                .iter()
                .map(|&id| rows.get(&(&group.layer, id)).copied())
                .collect();
            let Some(sections) = sections else { continue };
            let first = sections[0];
            let Some(link_id) = first.main_link else {
                continue;
            };
            // Do not extrapolate a point from an adjacent branch. Every
            // segment in this count group must select this same ramp link.
            if first.aadt <= 0
                || group.route_id.trim().is_empty()
                || sections.iter().any(|s| {
                    s.main_link != Some(link_id)
                        || s.unmatched.is_some()
                        || s.class_fits == Some(false)
                        || s.points == 0
                        || s.matched_points != s.points
                        || s.aadt != first.aadt
                })
            {
                continue;
            }
            graph.counts.entry(link_id).or_default().push((
                group.layer,
                Ramp {
                    link_id,
                    entering: false,
                    route_id: group.route_id,
                    aadt: first.aadt,
                    objectids: group.sections,
                },
            ));
        }
        graph
    }

    fn add(&mut self, id: i64, link: Link<'a>) {
        self.incident.entry(link.from).or_default().push(id);
        self.incident.entry(link.to).or_default().push(id);
        self.links.insert(id, link);
    }

    fn gate(&self, station: &Station, out: bool, key: &str) -> Result<i64, String> {
        let mut sides = station
            .links
            .iter()
            .copied()
            .filter(|id| self.gates.get(id) == Some(&out));
        if let Some(id) = sides.next()
            && sides.next().is_none()
            && self.links.get(&id).is_some_and(|edge| edge.mainline(key))
        {
            return Ok(id);
        }
        Err(format!(
            "station {} lacks a unique crossing for each direction",
            station.id
        ))
    }

    /// Follow the unique continuous reference, retaining all side links for
    /// a separate audit. No angle or straight-line distance substitutes for
    /// connected roads.
    fn chain(&self, start: i64, end: i64, key: &str) -> Result<Vec<i64>, String> {
        let mut previous = start;
        let mut path = Vec::new();
        let mut seen = BTreeSet::new();
        loop {
            let node = self.links[&previous].to;
            if !seen.insert(node) {
                return Err(format!("the mainline loops at node {node}"));
            }
            path.push(node);
            let mut next = self.incident[&node]
                .iter()
                .copied()
                .filter(|&id| id != previous && self.links[&id].mainline(key));
            let Some(id) = next.next() else {
                return Err(format!("the mainline reference ends at node {node}"));
            };
            if next.next().is_some() || self.links[&id].from != node {
                return Err(format!("ambiguous carriageway at node {node}"));
            }
            if id == end {
                return Ok(path);
            }
            if !self.links[&id].inside {
                return Err(format!("the road crosses another boundary on link {id}"));
            }
            previous = id;
        }
    }

    /// The only exception to a counted ramp is a continuous, closed
    /// off-and-back loop with no other junction or connection, no
    /// count and a downstream return to the same carriageway.
    fn return_loop(&self, id: i64, nodes: &BTreeMap<i64, (usize, usize)>) -> Option<Vec<i64>> {
        let start = nodes.get(&self.links[&id].from)?;
        let mut seen = BTreeSet::new();
        let mut step = id;
        loop {
            let edge = &self.links[&step];
            if !seen.insert(step)
                || !edge.inside
                || !edge.one_way
                || edge.highway != "motorway_link"
                || self.counts.contains_key(&step)
            {
                return None;
            }
            if let Some(end) = nodes.get(&edge.to) {
                return (start.0 == end.0 && start.1 < end.1).then(|| seen.into_iter().collect());
            }
            let [first, second] = self.incident.get(&edge.to)?.as_slice() else {
                return None;
            };
            step = if *first == step { *second } else { *first };
            if self.links[&step].from != edge.to {
                return None;
            }
        }
    }

    fn inventory(
        &self,
        endpoints: [&Station; 2],
        key: &str,
        layer: &HpmsLayer,
    ) -> Result<(Vec<Ramp>, Vec<i64>), String> {
        let [a, b] = endpoints;
        let mut nodes = BTreeMap::new();
        let mut access = BTreeSet::new();
        for (direction, (s, t)) in [(a, b), (b, a)].into_iter().enumerate() {
            let chain = self.chain(self.gate(s, false, key)?, self.gate(t, true, key)?, key)?;
            for (order, node) in chain.into_iter().enumerate() {
                if nodes.insert(node, (direction, order)).is_some() {
                    return Err(format!("carriageways share node {node}"));
                }
                for &id in &self.incident[&node] {
                    if !self.links[&id].mainline(key) {
                        access.insert(id);
                    }
                }
            }
        }
        let loops: BTreeSet<_> = access
            .iter()
            .filter_map(|&id| self.return_loop(id, &nodes))
            .flatten()
            .collect();
        let mut ramps = Vec::new();
        let mut counts = BTreeSet::new();
        for &id in access.difference(&loops) {
            let e = &self.links[&id];
            if !e.inside
                || !e.one_way
                || e.highway != "motorway_link"
                || nodes.contains_key(&e.to) == nodes.contains_key(&e.from)
            {
                return Err(format!("unresolved access at link {id}"));
            }
            let [(l, r)] = self.counts.get(&id).map_or(&[][..], Vec::as_slice) else {
                return Err(format!(
                    "no unique, fully matched HPMS ramp count on link {id}"
                ));
            };
            if l != layer || r.objectids.iter().any(|v| !counts.insert(*v)) {
                return Err(format!(
                    "count on link {id} belongs to another source or repeats"
                ));
            }
            let mut r = r.clone();
            r.entering = nodes.contains_key(&e.to);
            ramps.push(r);
        }
        // An empty set is not evidence that all local access has been
        // counted. Unmapped access is especially plausible on sparse data.
        if !ramps.iter().any(|r| r.entering) || !ramps.iter().any(|r| !r.entering) {
            return Err("the inventory lacks counted entrances or exits".into());
        }
        Ok((ramps, loops.into_iter().collect()))
    }
}

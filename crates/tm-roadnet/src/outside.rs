//! Finds where traffic leaves the study area when roads cross the counties'
//! outline more than once.
//!
//! A road that leaves and comes back carries the same traffic at both
//! crossings, so neither is a way out. A road can also leave, return and
//! then leave for good, or meet a main road outside that leads away. The
//! outline alone cannot tell these apart, so each crossing is judged by
//! where its own road goes.
//!
//! **Following a road.** From each crossing the road is followed outside, a
//! one-way road in its direction of travel, or against it from a crossing
//! that leads in. A two-way road is judged by its way out, and the roadway
//! that brings its traffic back in is part of it. Where only one other road meets it, that road is the
//! continuation, whatever its name. At a junction the continuation is the
//! straightest road that shares a route number, or a name if there is none.
//! Two numbered roads are never one road by name alone. A roundabout is one
//! junction. Freeway and expressway ramps are never followed. A road with no continuation ends there,
//! unless local streets with its own number or name bring it back to the
//! counties. Maps often class the outside part of a road lower.
//!
//! **Judging a crossing.** It is no way out when its road
//!
//! - comes back to the counties under the same number or name, or under
//!   another within [`RENAMED_RETURN_M`], or
//! - ends on a road that does, and no minor road and no road with a gateway
//!   of its own at the county line leads away from there.
//!
//! Every other crossing is a gateway, at the county line. A road can change
//! its name many times and come back far away, through towns that are places
//! in their own right.
//!
//! **Two sides of one road.** The directions of a divided road can join
//! beyond the counties. One-way crossings within [`SAME_PLACE_M`] count as a
//! return only when the path between them is short for the gap
//! ([`DETOUR`]). A longer path is a turnaround on a road that leads away.
//!
//! **Ways out from a returning road.** A main road (a freeway, expressway or
//! principal arterial) that meets a returning road outside and leads away is
//! a gateway where the two meet, unless it has its own at the county line.
//! So is another branch of the returning road itself, by its number or name.
//! An interchange joins the roads its ramps join, and a main road that leads
//! from one returning road to another is a gateway only past the last one.
//! Minor roads met outside are not gateways. The
//! model gives through traffic only to the main classes, so a gateway on a
//! minor road that never enters the counties would send all of its counted
//! traffic into the study area.
//!
//! Every road is followed on the unchanged network, and the result does not
//! depend on the order or numbering of links. Distances and limits are this
//! program's judgment.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::build::NodeKey;
use crate::defaults::{FacilityClass, METERS_PER_MILE};
use crate::geom::{LonLat, haversine_m};

/// One-way crossings this close can be the two sides of one road, meters.
/// The same distance joins carriageways into one station (`tm-run`).
pub const SAME_PLACE_M: f64 = 300.0;

/// A path between one-way crossings within [`SAME_PLACE_M`] is a return when
/// it is at most this many times the gap. A half circle is 1.6 times its
/// gap.
pub const DETOUR: f64 = 3.0;

/// Longest outside stretch of a road that comes back under another number or
/// name, meters.
pub const RENAMED_RETURN_M: f64 = 2_000.0;

/// Cosine of 45 degrees: how straight ahead a differently named road must
/// lie to count as the way on.
pub const STRAIGHT_COS: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// Distance along a road over which its direction at a node is measured,
/// meters.
const HEADING_M: f64 = 30.0;

/// A road that leaves the counties and returns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutsideStretch {
    /// Route number, name, or "unnamed" and its class, where it leaves.
    pub road: String,
    /// Where it leaves the study area and where it returns.
    pub from: LonLat,
    pub to: LonLat,
    /// Length of the road between them, miles.
    pub length_mi: f64,
}

/// The roads that leave the counties and come back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OutsideRoads {
    /// One entry per returning path, each direction of travel separately,
    /// ordered by road and place.
    pub stretches: Vec<OutsideStretch>,
    /// Roads that leave the counties and end on one of those. A main road
    /// that leads away from there has its own gateway. Each runs from where it leaves to that junction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ending: Vec<OutsideStretch>,
    /// Car links on those stretches or between them, the ramps that join them
    /// to other roads included, and links that cross the county line and back
    /// between two junctions, in link order. No gateway is among them.
    pub links: Vec<i64>,
}

impl OutsideRoads {
    pub fn is_empty(&self) -> bool {
        self.stretches.is_empty() && self.ending.is_empty() && self.links.is_empty()
    }
}

/// Whether external stations take roads of a class.
pub fn takes_station(class: FacilityClass) -> bool {
    matches!(
        class,
        FacilityClass::Freeway
            | FacilityClass::Expressway
            | FacilityClass::Arterial
            | FacilityClass::Collector
    )
}

/// What this module reads of a road link. Travel from `a` to `b` is always
/// open, and from `b` to `a` when `two_way`.
pub(crate) struct Road<'a> {
    pub a: NodeKey,
    pub b: NodeKey,
    pub two_way: bool,
    pub class: FacilityClass,
    pub highway: &'a str,
    pub name: Option<&'a str>,
    pub route_ref: Option<&'a str>,
    /// Part of a roundabout.
    pub ring: bool,
    pub len_m: f64,
    pub pts: &'a [LonLat],
}

/// Every route number and the name of a road, to tell whether two links are
/// the same road. Empty for a road with neither.
pub fn road_ids(route_ref: Option<&str>, name: Option<&str>) -> BTreeSet<String> {
    let clean = |s: &str| s.trim().to_ascii_lowercase();
    route_ref
        .into_iter()
        .flat_map(|r| r.split(';'))
        .map(|r| format!("ref {}", clean(r)))
        .chain(name.map(|n| format!("name {}", clean(n))))
        .filter(|s| s != "ref " && s != "name ")
        .collect()
}

/// Whether two sets of [`road_ids`] are of one road. Two numbered roads need
/// a number in common. They can share a street name and still be two roads.
fn one_road(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    if numbered(a) && numbered(b) {
        share_number(a, b)
    } else {
        !a.is_disjoint(b)
    }
}

fn numbered(ids: &BTreeSet<String>) -> bool {
    ids.iter().any(|s| s.starts_with("ref "))
}

fn share_number(a: &BTreeSet<String>, b: &BTreeSet<String>) -> bool {
    a.intersection(b).any(|s| s.starts_with("ref "))
}

impl Road<'_> {
    fn other(&self, n: NodeKey) -> NodeKey {
        if self.a == n { self.b } else { self.a }
    }
    fn open_from(&self, n: NodeKey) -> bool {
        self.a == n || (self.two_way && self.b == n)
    }
    /// A road of a class that external stations take.
    fn followed(&self) -> bool {
        takes_station(self.class) && !self.ring
    }
    /// A class that can carry through traffic.
    fn main(&self) -> bool {
        match self.class {
            FacilityClass::Freeway | FacilityClass::Expressway => true,
            FacilityClass::Arterial => matches!(self.highway, "trunk" | "primary"),
            _ => false,
        }
    }
    /// Every route number, or the name of a road without one. Empty for a
    /// road with neither.
    fn number(&self) -> BTreeSet<String> {
        let refs = road_ids(self.route_ref, None);
        if refs.is_empty() {
            road_ids(None, self.name)
        } else {
            refs
        }
    }
    /// A ramp or slip road of any class.
    fn ramp(&self) -> bool {
        self.class == FacilityClass::Ramp || self.highway.ends_with("_link")
    }
    /// Every route number and the name, or the class of an unnamed road.
    fn ids(&self) -> BTreeSet<String> {
        let mut out = road_ids(self.route_ref, self.name);
        if out.is_empty() {
            out.insert(format!("unnamed {}", self.class.label()));
        }
        out
    }
    fn label(&self) -> String {
        self.route_ref
            .or(self.name)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("unnamed {}", self.class.label()), str::to_string)
    }
    /// East and north meters from node `n` to a point up to [`HEADING_M`]
    /// along the road.
    fn leaving(&self, n: NodeKey) -> (f64, f64) {
        let ends: [&LonLat; 2] = match self.pts {
            [first, .., last] => [first, last],
            _ => return (0.0, 0.0),
        };
        let forward = self.a == n;
        let start = *if forward { ends[0] } else { ends[1] };
        let mut far = start;
        let mut run = 0.0;
        for k in 1..self.pts.len() {
            let p = self.pts[if forward { k } else { self.pts.len() - 1 - k }];
            run += haversine_m(far, p);
            far = p;
            if run >= HEADING_M {
                break;
            }
        }
        // Axis distances through the crate's software math, so the result
        // is the same on every operating system.
        let east = haversine_m(
            start,
            LonLat {
                lon: far.lon,
                lat: start.lat,
            },
        );
        let north = haversine_m(
            start,
            LonLat {
                lon: start.lon,
                lat: far.lat,
            },
        );
        (
            if far.lon < start.lon { -east } else { east },
            if far.lat < start.lat { -north } else { north },
        )
    }
}

/// Cosine of the turn from the road just driven, whose direction back from
/// the node is `back`, onto one that leaves the node along `out`.
fn straightness(back: (f64, f64), out: (f64, f64)) -> f64 {
    let n = ((back.0 * back.0 + back.1 * back.1) * (out.0 * out.0 + out.1 * out.1)).sqrt();
    if n > 0.0 {
        -(back.0 * out.0 + back.1 * out.1) / n
    } else {
        1.0
    }
}

/// The study area's edge.
#[derive(Default)]
pub(crate) struct Edge {
    /// Links by which a road leaves the study area, by position, and the end
    /// of each that is in it.
    pub gateways: BTreeMap<usize, NodeKey>,
    /// Nodes of the returning roads outside the counties, with the ramps
    /// that join them to other roads.
    pub nodes: BTreeSet<NodeKey>,
    pub stretches: Vec<OutsideStretch>,
    pub ending: Vec<OutsideStretch>,
}

/// Where a followed road goes.
#[derive(Clone)]
enum End {
    /// Back to the counties, at this node.
    Returns(NodeKey),
    /// It ends here. The roads of another name straight ahead, each with
    /// its node at the junction.
    Stops(NodeKey, Vec<(usize, NodeKey)>),
    /// Neither comes back nor ends within the mapped roads.
    Leaves,
}

#[derive(Clone)]
struct Trace {
    links: Vec<usize>,
    /// Nodes passed outside the counties.
    nodes: Vec<NodeKey>,
    /// How many of `links` lead to each of `nodes`.
    links_to: Vec<usize>,
    end: End,
}

impl Trace {
    /// The first of `nodes` it passes, and how many links lead there.
    fn meets(&self, nodes: &BTreeSet<NodeKey>) -> Option<(NodeKey, usize)> {
        let k = self.nodes.iter().position(|n| nodes.contains(n))?;
        Some((self.nodes[k], self.links_to[k]))
    }
}

/// A road that crosses the county line and does not come back.
struct Crossing {
    link: usize,
    /// Its end in the counties.
    from: NodeKey,
    trace: Trace,
    /// The way in along a two-way road, followed against traffic. The two
    /// ways differ where the road divides outside.
    inbound: Option<Trace>,
}

struct Tracer<'a, 'b> {
    roads: &'a [Road<'b>],
    at: BTreeMap<NodeKey, Vec<usize>>,
    /// The nodes of each roundabout, by each of its nodes.
    rings: BTreeMap<NodeKey, Vec<NodeKey>>,
    in_counties: &'a dyn Fn(NodeKey) -> bool,
    contains: &'a dyn Fn(LonLat) -> bool,
}

impl Tracer<'_, '_> {
    /// The nodes of the junction at `n`: its roundabout, or the node alone.
    fn junction<'c>(&'c self, n: &'c NodeKey) -> &'c [NodeKey] {
        self.rings
            .get(n)
            .map_or(std::slice::from_ref(n), Vec::as_slice)
    }

    /// Whether a node is in the counties. A roundabout on the line is.
    fn home(&self, n: NodeKey) -> bool {
        self.junction(&n).iter().any(|&m| (self.in_counties)(m))
    }

    /// The followed roads at the junction at `n`, each with its node there.
    fn roads_at(&self, n: NodeKey) -> Vec<(usize, NodeKey)> {
        self.junction(&n)
            .iter()
            .flat_map(|m| self.at[m].iter().map(move |&k| (k, *m)))
            .filter(|&(k, _)| self.roads[k].followed())
            .collect()
    }

    /// The straightest local street that goes on from road `i` at `n` with one
    /// of the numbers or names `ids`, and how straight ahead it is.
    fn local_street(
        &self,
        i: usize,
        n: NodeKey,
        ids: &BTreeSet<String>,
        open: &dyn Fn(usize, NodeKey) -> bool,
    ) -> Option<(f64, usize, NodeKey)> {
        let back = self.roads[i].leaving(n);
        self.junction(&n)
            .iter()
            .flat_map(|m| self.at[m].iter().map(move |&k| (k, *m)))
            .filter(|&(k, m)| {
                let r = &self.roads[k];
                k != i
                    && r.class == FacilityClass::Local
                    && !r.ring
                    && open(k, m)
                    && one_road(&r.ids(), ids)
            })
            .map(|(k, m)| {
                let out = self.roads[k].leaving(m);
                (straightness(back, out), out, k, m)
            })
            .min_by(|x, y| {
                y.0.total_cmp(&x.0)
                    .then(x.1.0.total_cmp(&y.1.0))
                    .then(x.1.1.total_cmp(&y.1.1))
            })
            .map(|x| (x.0, x.2, x.3))
    }

    /// Whether road `i` or `k`, the only two that meet at `n`, goes on from
    /// there as a local street. Then this is a junction.
    fn local_junction(&self, i: usize, k: usize, n: NodeKey, m: NodeKey) -> bool {
        let any = |_: usize, _: NodeKey| true;
        self.local_street(i, n, &self.roads[i].ids(), &any)
            .is_some()
            || self
                .local_street(k, m, &self.roads[k].ids(), &any)
                .is_some()
    }

    /// Follows road `start` away from its end `from`, against its direction
    /// of travel when it only leads to `from`.
    fn follow(&self, start: usize, from: NodeKey) -> Trace {
        self.follow_way(start, from, self.roads[start].open_from(from))
    }

    /// [`Tracer::follow`] with traffic, or against it.
    fn follow_way(&self, start: usize, from: NodeKey, with_traffic: bool) -> Trace {
        let mut stopped = None;
        let t = self.follow_on(start, from, with_traffic, &mut stopped);
        match stopped {
            Some(s) if !matches!(t.end, End::Returns(_)) => s,
            _ => t,
        }
    }

    /// [`Tracer::follow_way`], going on along local streets of the same number
    /// or name. The trace up to the first of them goes to `stopped`.
    fn follow_on(
        &self,
        start: usize,
        from: NodeKey,
        with_traffic: bool,
        stopped: &mut Option<Trace>,
    ) -> Trace {
        let mut ids = self.roads[start].ids();
        let mut used = BTreeSet::from([start]);
        let mut t = Trace {
            links: vec![start],
            nodes: Vec::new(),
            links_to: Vec::new(),
            end: End::Leaves,
        };
        let (mut i, mut n) = (start, self.roads[start].other(from));
        loop {
            if self.home(n) {
                t.end = End::Returns(n);
                return t;
            }
            t.nodes.extend_from_slice(self.junction(&n));
            t.links_to.resize(t.nodes.len(), t.links.len());
            let open = |k: usize, m: NodeKey| {
                let r = &self.roads[k];
                r.open_from(if with_traffic { m } else { r.other(m) })
            };
            let others: Vec<(usize, NodeKey)> = self
                .roads_at(n)
                .into_iter()
                .filter(|&(k, _)| k != i)
                .collect();
            let next = match others.as_slice() {
                [] => {
                    t.end = End::Stops(n, Vec::new());
                    None
                }
                &[only] if !self.local_junction(i, only.0, n, only.1) => {
                    Some(only).filter(|&(k, m)| open(k, m))
                }
                _ => {
                    // A tie needs two roads on top of each other. The lowest
                    // direction breaks it.
                    let back = self.roads[i].leaving(n);
                    let mut ahead: Vec<_> = others
                        .iter()
                        .filter(|&&(k, m)| open(k, m))
                        .map(|&(k, m)| {
                            let out = self.roads[k].leaving(m);
                            (straightness(back, out), out, k, m)
                        })
                        .collect();
                    ahead.sort_by(|x, y| {
                        y.0.total_cmp(&x.0)
                            .then(x.1.0.total_cmp(&y.1.0))
                            .then(x.1.1.total_cmp(&y.1.1))
                    });
                    let same = |k: usize| one_road(&self.roads[k].ids(), &ids);
                    // The other side of a divided road is not its way on. A
                    // shared number outranks a shared name.
                    let on = ahead
                        .iter()
                        .filter(|x| same(x.2) && (x.0 >= -STRAIGHT_COS || self.roads[x.2].two_way))
                        .min_by_key(|x| !share_number(&self.roads[x.2].ids(), &ids));
                    if on.is_none() {
                        let straight = ahead
                            .iter()
                            .filter(|x| !same(x.2) && x.0 >= STRAIGHT_COS)
                            .map(|x| (x.2, x.3))
                            .collect();
                        t.end = End::Stops(n, straight);
                    }
                    on.map(|x| (x.2, x.3))
                }
            };
            let next = if let End::Stops(_, straight) = &t.end {
                // Unless a road of another name lies straighter ahead.
                let back = self.roads[i].leaving(n);
                let ahead =
                    |&(k, m): &(usize, NodeKey)| straightness(back, self.roads[k].leaving(m));
                let local = self
                    .local_street(i, n, &ids, &open)
                    .filter(|x| straight.iter().all(|s| ahead(s) <= x.0));
                if local.is_some() {
                    stopped.get_or_insert_with(|| t.clone());
                    t.end = End::Leaves;
                }
                local.map(|x| (x.1, x.2))
            } else {
                next
            };
            let Some((k, m)) = next.filter(|x| used.insert(x.0)) else {
                return t;
            };
            t.links.push(k);
            let of_next = self.roads[k].ids();
            // A stretch without a number does not end the road's number.
            let keeps = !numbered(&of_next);
            ids = if one_road(&ids, &of_next) {
                ids.into_iter()
                    .filter(|s| of_next.contains(s) || (keeps && s.starts_with("ref ")))
                    .collect()
            } else {
                of_next
            };
            n = self.roads[k].other(m);
            i = k;
        }
    }

    /// Where road `i` crosses the county line from its end `inner`, and how
    /// far along the road that is.
    fn crossing(&self, i: usize, inner: NodeKey) -> (LonLat, f64) {
        let r = &self.roads[i];
        let along: Vec<LonLat> = if r.a == inner {
            r.pts.to_vec()
        } else {
            r.pts.iter().rev().copied().collect()
        };
        let mut run = 0.0;
        for w in along.windows(2) {
            if (self.contains)(w[1]) {
                run += haversine_m(w[0], w[1]);
                continue;
            }
            let (mut p, mut q) = (w[0], w[1]);
            // To well under a meter on any one segment.
            for _ in 0..30 {
                let m = LonLat {
                    lon: 0.5 * (p.lon + q.lon),
                    lat: 0.5 * (p.lat + q.lat),
                };
                if (self.contains)(m) {
                    p = m;
                } else {
                    q = m;
                }
            }
            return (q, run + haversine_m(w[0], q));
        }
        (along[0], 0.0)
    }

    /// The outside stretch of a road that comes back. Nothing when the two
    /// crossings are the two sides of one road, or two roads far apart.
    fn stretch(&self, t: &Trace, from: NodeKey, to: NodeKey) -> Option<OutsideStretch> {
        let (first, last) = (t.links[0], t.links[t.links.len() - 1]);
        let ((out, before), (back, after)) = (self.crossing(first, from), self.crossing(last, to));
        let meters: f64 = t.links.iter().map(|&k| self.roads[k].len_m).sum();
        let outside = meters - before - after;
        let gap = haversine_m(out, back);
        let turnaround = !self.roads[first].two_way
            && !self.roads[last].two_way
            && gap <= SAME_PLACE_M
            && outside > DETOUR * gap;
        let renamed = !one_road(&self.roads[first].ids(), &self.roads[last].ids())
            && outside > RENAMED_RETURN_M;
        (!turnaround && !renamed).then(|| OutsideStretch {
            road: self.roads[first].label(),
            from: out,
            to: back,
            length_mi: outside.max(0.0) / METERS_PER_MILE,
        })
    }

    /// The outside part of a road that ends at a junction.
    fn ending(&self, t: &Trace, from: NodeKey) -> Option<OutsideStretch> {
        let End::Stops(n, _) = t.end else { return None };
        let (first, last) = (t.links[0], t.links[t.links.len() - 1]);
        let (out, before) = self.crossing(first, from);
        let pts = self.roads[last].pts;
        let to = if self.roads[last].a == n {
            pts.first()
        } else {
            pts.last()
        };
        let meters: f64 = t.links.iter().map(|&k| self.roads[k].len_m).sum();
        Some(OutsideStretch {
            road: self.roads[first].label(),
            from: out,
            to: *to?,
            length_mi: (meters - before).max(0.0) / METERS_PER_MILE,
        })
    }

    /// Whether a road ends at one of `nodes`, with no road straight ahead
    /// that leads away from them without a gateway of its own there.
    fn ends_on(&self, t: &Trace, nodes: &BTreeSet<NodeKey>, returning: &BTreeSet<usize>) -> bool {
        match &t.end {
            End::Stops(n, straight) => {
                self.junction(n).iter().any(|m| nodes.contains(m))
                    && straight.iter().all(|&(k, m)| {
                        let on = self.follow(k, m);
                        matches!(on.end, End::Returns(_))
                            || on.meets(nodes).is_some()
                            || self.gets_gateway(k, m, returning)
                    })
            }
            _ => false,
        }
    }

    /// The followed roads that leave `nodes` at `n` and lead away without
    /// passing another of them.
    fn ways_out(&self, n: NodeKey, nodes: &BTreeSet<NodeKey>) -> Vec<usize> {
        self.at[&n]
            .iter()
            .copied()
            .filter(|&k| {
                let far = self.roads[k].other(n);
                self.roads[k].followed() && !nodes.contains(&far) && !self.home(far)
            })
            .filter(|&k| {
                let t = self.follow(k, n);
                !matches!(t.end, End::Returns(_)) && t.meets(nodes).is_none()
            })
            .collect()
    }

    /// Adds the roads that would be gateways but lead from one of the
    /// returning roads' nodes to another, such as the bridge between the two
    /// sides of an interchange. Whether there were any.
    fn add_links_between(
        &self,
        nodes: &mut BTreeSet<NodeKey>,
        returning: &mut BTreeSet<usize>,
        served: &BTreeSet<usize>,
    ) -> bool {
        let mut found: Vec<(Trace, usize)> = Vec::new();
        for &n in nodes.iter() {
            for &k in &self.at[&n] {
                let far = self.roads[k].other(n);
                if self.roads[k].followed()
                    && !returning.contains(&k)
                    && !served.contains(&k)
                    && !self.home(far)
                    && self.gets_gateway(k, n, returning)
                {
                    let t = self.follow(k, n);
                    if let Some((_, links)) = t.meets(nodes) {
                        found.push((t, links));
                    }
                }
            }
        }
        // All at once, so the order they are found in does not matter.
        for (t, links) in &found {
            returning.extend(&t.links[..*links]);
            let passed = t.nodes.iter().zip(&t.links_to);
            nodes.extend(passed.filter(|x| x.1 <= links).map(|x| *x.0));
        }
        !found.is_empty()
    }

    /// Whether a road that leads away from the returning road at `n` is a
    /// gateway there: a main road, or a branch of the returning road.
    fn gets_gateway(&self, k: usize, n: NodeKey, returning: &BTreeSet<usize>) -> bool {
        self.roads[k].main() || {
            let number = self.roads[k].number();
            self.roads_at(n)
                .iter()
                .any(|x| returning.contains(&x.0) && !self.roads[x.0].number().is_disjoint(&number))
        }
    }

    /// Whether a road that ends on the returning roads can still lead away
    /// from there without passing another gateway outside: by a minor road,
    /// or by a road with a gateway of its own at the county line. `nodes`
    /// are those of all returning roads. Only the ones joined to where this
    /// road ends count.
    fn leads_on(
        &self,
        t: &Trace,
        nodes: &BTreeSet<NodeKey>,
        returning: &BTreeSet<usize>,
        served: &BTreeSet<usize>,
    ) -> bool {
        let own: BTreeSet<usize> = t.links.iter().copied().collect();
        let mut all = nodes.clone();
        all.extend(&t.nodes);
        let mut seen: BTreeSet<NodeKey> = t.nodes.iter().copied().collect();
        let mut stack = t.nodes.clone();
        while let Some(n) = stack.pop() {
            for k in self.ways_out(n, &all) {
                if !own.contains(&k) && (served.contains(&k) || !self.gets_gateway(k, n, returning))
                {
                    return true;
                }
            }
            for &k in &self.at[&n] {
                let m = self.roads[k].other(n);
                let next = if all.contains(&m) {
                    Some(m)
                } else if self.roads[k].followed() && !self.home(m) {
                    self.follow(k, n).meets(&all).map(|x| x.0)
                } else {
                    None
                };
                if let Some(m) = next.filter(|&m| seen.insert(m)) {
                    stack.push(m);
                }
            }
        }
        false
    }

    /// Adds the ramps that join `nodes` to other roads, up to those roads.
    /// Local streets on the way are not the roads they join.
    fn add_ramps(&self, nodes: &mut BTreeSet<NodeKey>) {
        let ramp = |k: usize| self.roads[k].ramp();
        let mut stack: Vec<NodeKey> = nodes.iter().copied().collect();
        while let Some(n) = stack.pop() {
            for &k in &self.at[&n] {
                let m = self.roads[k].other(n);
                if ramp(k) && !self.home(m) && nodes.insert(m) {
                    let junction = self.junction(&m);
                    nodes.extend(junction);
                    if self.roads_at(m).iter().all(|x| ramp(x.0)) {
                        stack.extend(junction);
                    }
                }
            }
        }
    }
}

/// Nodes joined by roundabout links, by each node.
fn find_rings(roads: &[Road<'_>]) -> BTreeMap<NodeKey, Vec<NodeKey>> {
    let mut next: BTreeMap<NodeKey, Vec<NodeKey>> = BTreeMap::new();
    for r in roads.iter().filter(|r| r.ring) {
        next.entry(r.a).or_default().push(r.b);
        next.entry(r.b).or_default().push(r.a);
    }
    let mut rings: BTreeMap<NodeKey, Vec<NodeKey>> = BTreeMap::new();
    for &start in next.keys() {
        if rings.contains_key(&start) {
            continue;
        }
        let mut seen = BTreeSet::from([start]);
        let mut stack = vec![start];
        while let Some(n) = stack.pop() {
            stack.extend(next[&n].iter().copied().filter(|&m| seen.insert(m)));
        }
        for &n in &seen {
            rings.insert(n, seen.iter().copied().collect());
        }
    }
    rings
}

/// Finds the study area's edge. `in_counties` and `contains` say whether a
/// node or a point lies in the counties.
pub(crate) fn find_edge(
    roads: &[Road<'_>],
    in_counties: &dyn Fn(NodeKey) -> bool,
    contains: &dyn Fn(LonLat) -> bool,
) -> Edge {
    let mut at: BTreeMap<NodeKey, Vec<usize>> = BTreeMap::new();
    for (i, r) in roads.iter().enumerate() {
        at.entry(r.a).or_default().push(i);
        at.entry(r.b).or_default().push(i);
    }
    let t = Tracer {
        roads,
        at,
        rings: find_rings(roads),
        in_counties,
        contains,
    };
    let mut edge = Edge::default();
    // Links of the returning roads.
    let mut returning: BTreeSet<usize> = BTreeSet::new();
    let mut open: Vec<Crossing> = Vec::new();
    for (i, r) in roads.iter().enumerate().filter(|(_, r)| r.followed()) {
        let from = match (t.home(r.a), t.home(r.b)) {
            (true, false) => r.a,
            (false, true) => r.b,
            _ => continue,
        };
        let trace = t.follow(i, from);
        let stretch = match trace.end {
            End::Returns(to) => t.stretch(&trace, from, to),
            _ => None,
        };
        if let Some(s) = stretch {
            edge.stretches.push(s);
            edge.nodes.extend(&trace.nodes);
            returning.extend(&trace.links);
        } else {
            let inbound = r
                .two_way
                .then(|| t.follow_way(i, from, false))
                .filter(|x| !matches!(x.end, End::Returns(_)));
            open.push(Crossing {
                link: i,
                from,
                trace,
                inbound,
            });
        }
    }
    // Roads that end on a returning road, or on one of these.
    let mut served;
    loop {
        // Links that already lead to a gateway at the county line.
        served = open
            .iter()
            .flat_map(|x| [Some(&x.trace), x.inbound.as_ref()])
            .flatten()
            .flat_map(|x| x.links.iter().copied())
            .collect::<BTreeSet<usize>>();
        t.add_ramps(&mut edge.nodes);
        while t.add_links_between(&mut edge.nodes, &mut returning, &served) {
            t.add_ramps(&mut edge.nodes);
        }
        let (ending, rest): (Vec<_>, Vec<_>) = open.into_iter().partition(|x| {
            t.ends_on(&x.trace, &edge.nodes, &returning)
                && !t.leads_on(&x.trace, &edge.nodes, &returning, &served)
        });
        open = rest;
        if ending.is_empty() {
            break;
        }
        for x in ending {
            edge.ending.extend(t.ending(&x.trace, x.from));
            edge.nodes.extend(&x.trace.nodes);
            returning.extend(&x.trace.links);
        }
    }
    edge.gateways = open.iter().map(|x| (x.link, x.from)).collect();
    for &n in &edge.nodes {
        for k in t.ways_out(n, &edge.nodes) {
            if !served.contains(&k) && t.gets_gateway(k, n, &returning) {
                edge.gateways.insert(k, n);
            }
        }
    }
    for list in [&mut edge.stretches, &mut edge.ending] {
        list.sort_by(|x, y| {
            x.road
                .cmp(&y.road)
                .then(x.from.lon.total_cmp(&y.from.lon))
                .then(x.from.lat.total_cmp(&y.from.lat))
                .then(x.to.lon.total_cmp(&y.to.lon))
                .then(x.to.lat.total_cmp(&y.to.lat))
        });
    }
    edge
}

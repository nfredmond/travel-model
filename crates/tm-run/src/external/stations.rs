//! External stations: where the region's roads cross its outline, joined
//! into one station per road, with a daily volume from the HPMS count there
//! or a stated default.
//!
//! **Which crossings.** The network builder keeps and lists every car link
//! by which a road leaves the study area (`tm_roadnet::BoundaryCrossing`). A
//! road that leaves the counties and only comes back is not a way out, and a
//! main road that such a road meets outside can be (`tm_roadnet::outside`).
//! A crossing becomes part of a station
//! when its road is a freeway, expressway, arterial, or collector in
//! OpenStreetMap terms. Ramps are left out (the mainline beside them is a
//! station), and so are local roads, which HPMS does not count and which
//! carry little traffic across a county line; the run counts both.
//!
//! **One station per road.** Crossings of one road (same route number, or
//! same name when there is no route number) within
//! [`SAME_ROAD_JOIN_M`] of each other are one station: the two carriageways
//! of a divided highway, or both ways out along a main road that crosses an
//! outside stretch.
//! The two directions of a divided road can leave farther apart, where one of
//! them weaves over the line. A group that only leads out and one of the same
//! road that only leads in are one station within [`OPPOSITE_JOIN_M`]. A
//! crossing that leads out and one that leads in join only when they face the
//! same way. Facing opposite ways, they are where one roadway enters and
//! leaves the region. Two
//! directions are the same road when they share a route number, or a name
//! when either has no number. One can carry a second number that the other
//! does not.
//! Freeway or expressway crossings within [`CARRIAGEWAY_JOIN_M`] are one
//! station whatever their names, and so are unnamed crossings of one class.
//! The station sits at the mean of its crossing points (of the group nearer
//! the region's center, when two directions join) and connects to the outer
//! node of each of its links.
//!
//! **Volume.** The HPMS count section nearest the station, within
//! [`COUNT_SEARCH_M`], on the station's road (its matched model link is one
//! of the station's links, or the link the road continues on inside the
//! line whatever its name (see [`road_links`]), or has the route number or
//! name of one of those), sets
//! the station's daily volume and its single-unit and combination trucks.
//! A two-way section's AADT counts both directions; a one-way section's
//! AADT counts one, and is doubled. A station with no count takes the
//! median AADT, and the median truck shares, of the region's HPMS count
//! sections of its class outside urban areas (all of the class when fewer
//! than five are rural), and says so.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tm_check::traffic::SectionMatch;
use tm_data::hpms::{HpmsRegion, HpmsSection};
use tm_roadnet::geom::haversine_m;
use tm_roadnet::{FacilityClass, LonLat, OutsideStretch, RoadNetwork, road_ids, takes_station};

use super::factors::{
    CARRIAGEWAY_JOIN_M, COUNT_SEARCH_M, COUNT_SPREAD, OPPOSITE_JOIN_M, SAME_ROAD_JOIN_M,
    StationClass,
};

/// The HPMS count a station's volume comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StationCount {
    #[serde(default)]
    pub layer: tm_check::traffic::HpmsLayer,
    pub objectid: i64,
    pub route_id: String,
    pub f_system: u8,
    pub facility_type: u8,
    pub aadt: i64,
    pub single_unit: Option<i64>,
    pub combination: Option<i64>,
    /// From the station to the section's line, meters.
    pub distance_m: f64,
    /// The lowest and highest AADT on the same route within
    /// [`COUNT_SEARCH_M`], when they differ by [`COUNT_SPREAD`] or more. The
    /// station still takes the nearest count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_range: Option<(i64, i64)>,
}

/// One external station.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Station {
    /// Zone ID in the assignment: the zone count plus the station's place.
    pub id: i64,
    /// The road: route number, name, or "unnamed" and its class.
    pub road: String,
    /// The edge of the region the station is on: north, northeast, ...
    pub side: String,
    pub class: StationClass,
    /// Where the class came from.
    pub class_from: String,
    pub location: LonLat,
    /// The crossing links and their outer nodes.
    pub links: Vec<i64>,
    pub nodes: Vec<i64>,
    /// East and north offsets from the region's center, meters (for the
    /// angle between two stations).
    pub offset_m: (f64, f64),
    pub count: Option<StationCount>,
    /// Daily vehicles, both directions, and of them single-unit and
    /// combination trucks.
    pub aadt: f64,
    pub single_unit: f64,
    pub combination: f64,
    pub volume_source: String,
    /// The road's route number or name, lowercased, when it has one.
    #[serde(default)]
    pub road_key: Option<String>,
    /// The direction the road leads out of the region at the station: the
    /// sum of its crossing links' unit vectors from inner to outer node
    /// (east, north). Where those point different ways (a main road that
    /// leaves in both directions), the direction from the region's center.
    #[serde(default)]
    pub heading: (f64, f64),
    /// True when the road leaves from an outside stretch of another road.
    /// The counties' counts end at the county line, so the station can have
    /// a typical volume, or none, where the road itself is counted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_outside_stretch: bool,
    /// True when the road passes through a small part of the counties and
    /// its two ends are this one station: two of its crossings lead out more
    /// than 60 degrees apart.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub both_ends: bool,
}

impl Station {
    pub fn label(&self) -> String {
        format!("{} ({} edge)", self.road, self.side)
    }
}

/// East and north meters from `c` to `p` (equirectangular, good to well
/// under a percent across a county).
pub fn offset_m(c: LonLat, p: LonLat) -> (f64, f64) {
    const M_PER_DEG: f64 = 111_195.0;
    let k = libm_cos(c.lat);
    ((p.lon - c.lon) * M_PER_DEG * k, (p.lat - c.lat) * M_PER_DEG)
}

/// Cosine of a latitude in degrees through the geometry crate's software
/// math, so offsets are the same on every operating system.
fn libm_cos(lat_deg: f64) -> f64 {
    // haversine of a degree of longitude at this latitude, over a degree at
    // the equator, is the cosine (to the precision this needs).
    let a = LonLat {
        lon: 0.0,
        lat: lat_deg,
    };
    let b = LonLat {
        lon: 0.01,
        lat: lat_deg,
    };
    let e = LonLat { lon: 0.0, lat: 0.0 };
    let f = LonLat {
        lon: 0.01,
        lat: 0.0,
    };
    haversine_m(a, b) / haversine_m(e, f)
}

/// Compass side from an east and north offset, without trigonometry:
/// eight sectors split at tan(22.5 degrees) = 0.41421356.
pub fn side_of(east: f64, north: f64) -> &'static str {
    const T: f64 = 0.414_213_562_373_095;
    let (ax, ay) = (east.abs(), north.abs());
    if ax <= T * ay {
        if north >= 0.0 { "north" } else { "south" }
    } else if ay <= T * ax {
        if east >= 0.0 { "east" } else { "west" }
    } else {
        match (north >= 0.0, east >= 0.0) {
            (true, true) => "northeast",
            (true, false) => "northwest",
            (false, true) => "southeast",
            (false, false) => "southwest",
        }
    }
}

/// Cosine of the angle between two offsets from the center.
pub fn cos_between(a: (f64, f64), b: (f64, f64)) -> f64 {
    let na = (a.0 * a.0 + a.1 * a.1).sqrt();
    let nb = (b.0 * b.0 + b.1 * b.1).sqrt();
    if na == 0.0 || nb == 0.0 {
        return 1.0;
    }
    (a.0 * b.0 + a.1 * b.1) / (na * nb)
}

fn road_key(route_ref: &Option<String>, name: &Option<String>) -> Option<String> {
    route_ref
        .as_ref()
        .or(name.as_ref())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

/// The station class OpenStreetMap implies for a link.
fn osm_class(class: FacilityClass, highway: &str) -> Option<StationClass> {
    match class {
        FacilityClass::Freeway | FacilityClass::Expressway => Some(StationClass::Freeway),
        FacilityClass::Arterial => match highway {
            "trunk" | "primary" => Some(StationClass::PrincipalArterial),
            _ => Some(StationClass::MinorArterial),
        },
        FacilityClass::Collector => Some(StationClass::Collector),
        _ => None,
    }
}

/// What was left out, by OpenStreetMap class: (class, crossings).
pub type Skipped = BTreeMap<String, usize>;

/// Joins the network's boundary crossings into stations, numbered from
/// `first_id` in the order of their first crossing link. `center` is the
/// region's center, for the side and the angle between stations.
pub fn group_crossings(
    net: &RoadNetwork,
    first_id: i64,
    center: LonLat,
) -> (Vec<Station>, Skipped) {
    let mut skipped = Skipped::new();
    struct Cand {
        link: i64,
        node: i64,
        heading: (f64, f64),
        point: LonLat,
        class: StationClass,
        highway: String,
        key: Option<String>,
        numbers: BTreeSet<String>,
        names: BTreeSet<String>,
        label: String,
        outward: Option<bool>,
        from_outside: bool,
    }
    let mut cands: Vec<Cand> = Vec::new();
    for c in &net.boundary_crossings {
        let l = &net.car.links[(c.link_id - 1) as usize];
        // A turn lane or slip road has its road beside it.
        let class = osm_class(l.class, &l.highway).filter(|_| !l.highway.ends_with("_link"));
        match class {
            Some(class) => cands.push(Cand {
                link: l.id,
                node: c.outer_node,
                heading: {
                    let (i, o) = (net.car.node(c.inner_node), net.car.node(c.outer_node));
                    let v = offset_m(
                        LonLat {
                            lon: i.lon,
                            lat: i.lat,
                        },
                        LonLat {
                            lon: o.lon,
                            lat: o.lat,
                        },
                    );
                    let len = (v.0 * v.0 + v.1 * v.1).sqrt();
                    if len > 0.0 {
                        (v.0 / len, v.1 / len)
                    } else {
                        (0.0, 0.0)
                    }
                },
                point: c.point,
                outward: c.outward,
                from_outside: c.from_outside_stretch,
                class,
                highway: l.highway.clone(),
                key: road_key(&l.route_ref, &l.name),
                numbers: road_ids(l.route_ref.as_deref(), None),
                names: road_ids(None, l.name.as_deref()),
                label: l
                    .route_ref
                    .clone()
                    .or(l.name.clone())
                    .unwrap_or_else(|| format!("unnamed {}", class.label())),
            }),
            None if takes_station(l.class) => *skipped.entry("slip road".into()).or_default() += 1,
            None => *skipped.entry(l.class.label().to_string()).or_default() += 1,
        }
    }
    // Union-find over candidates in link order.
    let n = cands.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let dot = |x: (f64, f64), y: (f64, f64)| x.0 * y.0 + x.1 * y.1;
    // Whether the two directions are of one road.
    let one_road = |a: &Cand, b: &Cand| {
        if a.numbers.is_empty() || b.numbers.is_empty() {
            !a.names.is_disjoint(&b.names)
        } else {
            !a.numbers.is_disjoint(&b.numbers)
        }
    };
    for i in 0..n {
        for j in (i + 1)..n {
            let (a, b) = (&cands[i], &cands[j]);
            let directions = a.outward.is_some() && b.outward.is_some() && a.outward != b.outward;
            if directions && dot(a.heading, b.heading) <= 0.0 {
                continue;
            }
            let d = haversine_m(a.point, b.point);
            let join = match (&a.key, &b.key) {
                (Some(x), Some(y)) if x == y || (directions && one_road(a, b)) => {
                    d <= SAME_ROAD_JOIN_M
                }
                (None, None) if a.class == b.class => d <= CARRIAGEWAY_JOIN_M,
                _ => false,
            } || (a.class == StationClass::Freeway
                && b.class == StationClass::Freeway
                && d <= CARRIAGEWAY_JOIN_M);
            if join {
                let (ra, rb) = (root(&mut parent, i), root(&mut parent, j));
                if ra != rb {
                    let (lo, hi) = (ra.min(rb), ra.max(rb));
                    parent[hi] = lo;
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let r = root(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    let mean = |members: &[usize]| {
        let (mut lon, mut lat) = (0.0, 0.0);
        for &m in members {
            lon += cands[m].point.lon;
            lat += cands[m].point.lat;
        }
        LonLat {
            lon: lon / members.len() as f64,
            lat: lat / members.len() as f64,
        }
    };
    // The two directions of one road that leave apart from each other, the
    // nearest pairs first.
    let all = |members: &[usize], out: bool| members.iter().all(|&m| cands[m].outward == Some(out));
    let same_road = |x: &[usize], y: &[usize]| {
        x.iter()
            .any(|&i| y.iter().any(|&j| one_road(&cands[i], &cands[j])))
    };
    let facing = |members: &[usize]| {
        members.iter().fold((0.0, 0.0), |v, &m| {
            (v.0 + cands[m].heading.0, v.1 + cands[m].heading.1)
        })
    };
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (&a, x) in groups.iter().filter(|g| all(g.1, true)) {
        for (&b, y) in groups.iter().filter(|g| all(g.1, false)) {
            let d = haversine_m(mean(x), mean(y));
            if same_road(x, y) && d <= OPPOSITE_JOIN_M && dot(facing(x), facing(y)) > 0.0 {
                pairs.push((d, a, b));
            }
        }
    }
    let mut places: BTreeMap<usize, LonLat> = groups
        .iter()
        .map(|(&k, members)| (k, mean(members)))
        .collect();
    // Equal distances go by place, not by the order of the links.
    let west_first = |p: LonLat, q: LonLat| p.lon.total_cmp(&q.lon).then(p.lat.total_cmp(&q.lat));
    pairs.sort_by(|x, y| {
        x.0.total_cmp(&y.0)
            .then_with(|| west_first(places[&x.1], places[&y.1]))
            .then_with(|| west_first(places[&x.2], places[&y.2]))
    });
    for (_, a, b) in pairs {
        if !(groups.contains_key(&a.min(b)) && places.contains_key(&a.max(b)))
            || !all(&groups[&a], true)
            || !all(&groups[&b], false)
        {
            continue;
        }
        let (keep, drop) = (a.min(b), a.max(b));
        let joined = groups.remove(&drop).expect("an unpaired group");
        let place = places.remove(&drop).expect("a place for each group");
        let nearer = haversine_m(center, place)
            .total_cmp(&haversine_m(center, places[&keep]))
            .then_with(|| west_first(place, places[&keep]));
        if nearer.is_lt() {
            places.insert(keep, place);
        }
        groups
            .get_mut(&keep)
            .expect("an unpaired group")
            .extend(joined);
    }
    let mut out = Vec::new();
    for (k, (root, members)) in groups.into_iter().enumerate() {
        let location = places[&root];
        // The road of the highest class, a numbered or named one first, then
        // in alphabetical order.
        let rank = |m: usize| {
            let c = &cands[m];
            (c.class, c.key.is_none(), &c.key, &c.label, &c.highway)
        };
        let best = members
            .iter()
            .copied()
            .min_by(|&x, &y| rank(x).cmp(&rank(y)))
            .expect("a group has a member");
        let mut links: Vec<i64> = members.iter().map(|&m| cands[m].link).collect();
        links.sort_unstable();
        let mut nodes: Vec<i64> = members.iter().map(|&m| cands[m].node).collect();
        nodes.sort_unstable();
        nodes.dedup();
        let offset = offset_m(center, location);
        let (mut hx, mut hy) = (0.0, 0.0);
        for &m in &members {
            hx += cands[m].heading.0;
            hy += cands[m].heading.1;
        }
        // Under half the length of parallel vectors: no one direction.
        if (hx * hx + hy * hy).sqrt() < 0.5 * members.len() as f64 {
            (hx, hy) = offset;
        }
        out.push(Station {
            id: first_id + k as i64,
            road: cands[best].label.clone(),
            side: side_of(offset.0, offset.1).to_string(),
            class: cands[best].class,
            class_from: format!("OpenStreetMap highway={}", cands[best].highway),
            location,
            links,
            nodes,
            offset_m: offset,
            count: None,
            aadt: 0.0,
            single_unit: 0.0,
            combination: 0.0,
            volume_source: String::new(),
            road_key: cands[best].key.clone(),
            heading: (hx, hy),
            from_outside_stretch: members.iter().any(|&m| cands[m].from_outside),
            both_ends: members.iter().any(|&x| {
                members.iter().any(|&y| {
                    let (a, b) = (&cands[x], &cands[y]);
                    !a.from_outside && !b.from_outside && dot(a.heading, b.heading) < 0.5
                })
            }),
        });
    }
    (out, skipped)
}

/// Outside stretches (`tm_roadnet::OutsideRoads`), one label for each road
/// and edge, with the length of the longest path.
pub fn list_stretches(stretches: &[OutsideStretch], center: LonLat) -> Vec<String> {
    let mut longest: BTreeMap<String, f64> = BTreeMap::new();
    for s in stretches {
        let at = offset_m(
            center,
            LonLat {
                lon: 0.5 * (s.from.lon + s.to.lon),
                lat: 0.5 * (s.from.lat + s.to.lat),
            },
        );
        let label = format!("{} ({} edge", s.road, side_of(at.0, at.1));
        let l = longest.entry(label).or_default();
        *l = l.max(s.length_mi);
    }
    longest
        .into_iter()
        .map(|(label, mi)| format!("{label}, {mi:.1} mi)"))
        .collect()
}

/// Distance from a point to a polyline, meters (planar, near the point).
fn distance_to_path(p: LonLat, path: &[LonLat]) -> f64 {
    let xy = |q: LonLat| offset_m(p, q);
    let mut best = f64::INFINITY;
    for w in path.windows(2) {
        let (a, b) = (xy(w[0]), xy(w[1]));
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 0.0 {
            (-(a.0 * dx + a.1 * dy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (x, y) = (a.0 + t * dx, a.1 + t * dy);
        best = best.min((x * x + y * y).sqrt());
    }
    if path.len() == 1 {
        let a = xy(path[0]);
        best = (a.0 * a.0 + a.1 * a.1).sqrt();
    }
    best
}

/// A default volume and truck shares for a class.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClassDefault {
    pub class: StationClass,
    pub aadt: f64,
    pub single_unit_share: f64,
    pub combination_share: f64,
    /// Count sections the median is taken over, and whether they are the
    /// rural ones.
    pub sections: usize,
    pub rural_only: bool,
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        0.5 * (v[n / 2 - 1] + v[n / 2])
    })
}

/// HPMS marks a rural section with no urban code or the code 99999.
fn is_rural(s: &HpmsSection) -> bool {
    s.urban_id.is_none_or(|u| u == 99_999)
}

/// Median AADT and truck shares of the region's HPMS count sections of a
/// class (see the module notes).
pub fn class_default(hpms: &HpmsRegion, class: StationClass) -> Option<ClassDefault> {
    let of_class: Vec<&HpmsSection> = hpms
        .states
        .iter()
        .flat_map(|s| s.counted())
        .filter(|s| {
            s.facility_type != Some(4)
                && s.aadt.is_some_and(|a| a > 0)
                && s.f_system.is_some_and(|f| class.f_systems().contains(&f))
        })
        .collect();
    let rural: Vec<&HpmsSection> = of_class.iter().copied().filter(|s| is_rural(s)).collect();
    let (use_, rural_only) = if rural.len() >= 5 {
        (rural, true)
    } else {
        (of_class, false)
    };
    let aadt = |s: &HpmsSection| {
        let a = s.aadt.unwrap_or(0) as f64;
        if s.facility_type == Some(1) {
            2.0 * a
        } else {
            a
        }
    };
    let a = median(use_.iter().map(|s| aadt(s)).collect())?;
    let trucked: Vec<&&HpmsSection> = use_
        .iter()
        .filter(|s| s.aadt_single_unit.is_some() && s.aadt_combination.is_some())
        .collect();
    let su = median(
        trucked
            .iter()
            .map(|s| s.aadt_single_unit.unwrap_or(0) as f64 / s.aadt.unwrap_or(1).max(1) as f64)
            .collect(),
    )
    .unwrap_or(0.0);
    let cu = median(
        trucked
            .iter()
            .map(|s| s.aadt_combination.unwrap_or(0) as f64 / s.aadt.unwrap_or(1).max(1) as f64)
            .collect(),
    )
    .unwrap_or(0.0);
    Some(ClassDefault {
        class,
        aadt: a,
        single_unit_share: su,
        combination_share: cu,
        sections: use_.len(),
        rural_only,
    })
}

/// The links that are a station's road for finding its count: its crossing
/// links and, at each crossing's inside end, the link the road continues
/// on. A road often changes its name or number at a state or town line (RI
/// 101 becomes CT 101, High Street becomes Gore Road), so the continuation
/// is found by the network, not by the name: the one link at the inside end
/// of a class that stations take (freeway, expressway, arterial, or
/// collector), other than the station's own links. Where two or more such
/// links meet the crossing there, none is taken (a junction at the line),
/// and the station keeps to its own road's name. A road that leaves from an
/// outside stretch starts at a junction, so none is taken there either. `at_node` lists the links
/// at each node.
pub fn road_links(st: &Station, net: &RoadNetwork, at_node: &BTreeMap<i64, Vec<i64>>) -> Vec<i64> {
    let mut out = st.links.clone();
    for c in net
        .boundary_crossings
        .iter()
        .filter(|c| st.links.contains(&c.link_id) && !c.from_outside_stretch)
    {
        let next: Vec<i64> = at_node
            .get(&c.inner_node)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
            .iter()
            .copied()
            .filter(|&id| !st.links.contains(&id))
            .filter(|&id| {
                let l = &net.car.links[(id - 1) as usize];
                osm_class(l.class, &l.highway).is_some()
            })
            .collect();
        if let [one] = next.as_slice()
            && !out.contains(one)
        {
            out.push(*one);
        }
    }
    out
}

/// Sets each station's count, class, and volume from HPMS (see the module
/// notes). `matches` are the HPMS sections matched to the network.
pub fn size_stations(
    stations: &mut [Station],
    net: &RoadNetwork,
    matches: &[SectionMatch],
    hpms: &HpmsRegion,
) -> Vec<ClassDefault> {
    let sections: BTreeMap<_, &HpmsSection> = hpms
        .states
        .iter()
        .flat_map(|state| {
            let layer = tm_check::traffic::HpmsLayer::from(state);
            state
                .sections
                .iter()
                .map(move |s| ((layer.clone(), s.objectid), s))
        })
        .collect();
    let link_key = |id: i64| {
        let l = &net.car.links[(id - 1) as usize];
        road_key(&l.route_ref, &l.name)
    };
    let defaults: Vec<ClassDefault> = [
        StationClass::Freeway,
        StationClass::PrincipalArterial,
        StationClass::MinorArterial,
        StationClass::Collector,
    ]
    .into_iter()
    .filter_map(|c| class_default(hpms, c))
    .collect();
    let mut at_node: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for l in &net.car.links {
        at_node.entry(l.a_node).or_default().push(l.id);
        at_node.entry(l.b_node).or_default().push(l.id);
    }
    for st in stations.iter_mut() {
        let road = road_links(st, net, &at_node);
        let keys: Vec<Option<String>> = road.iter().map(|&l| link_key(l)).collect();
        let mut best: Option<(f64, &SectionMatch)> = None;
        for m in matches {
            let Some(ml) = m.main_link else { continue };
            if m.facility_type == 4 || m.aadt <= 0 {
                continue;
            }
            let same_road = road.contains(&ml)
                || link_key(ml).is_some_and(|k| keys.iter().any(|x| x.as_ref() == Some(&k)));
            if !same_road {
                continue;
            }
            let Some(sec) = sections.get(&(m.layer.clone(), m.objectid)) else {
                continue;
            };
            let d = sec
                .paths
                .iter()
                .map(|p| distance_to_path(st.location, p))
                .fold(f64::INFINITY, f64::min);
            if d > COUNT_SEARCH_M {
                continue;
            }
            if best.is_none_or(|(bd, bm)| d < bd || (d == bd && m.objectid < bm.objectid)) {
                best = Some((d, m));
            }
        }
        if let Some((d, m)) = best {
            let sec = sections[&(m.layer.clone(), m.objectid)];
            let factor = if m.facility_type == 1 { 2.0 } else { 1.0 };
            let (lo, hi) = sections
                .iter()
                .filter(|((layer, _), s)| {
                    *layer == m.layer
                        && !m.route_id.trim().is_empty()
                        && s.route_id == m.route_id
                        && s.facility_type == Some(m.facility_type)
                        && s.paths
                            .iter()
                            .any(|p| distance_to_path(st.location, p) <= COUNT_SEARCH_M)
                })
                .filter_map(|(_, s)| s.aadt.filter(|&a| a > 0))
                .fold((m.aadt, m.aadt), |(lo, hi), a| (lo.min(a), hi.max(a)));
            let route_range = (hi as f64 >= COUNT_SPREAD * lo as f64).then_some((lo, hi));
            st.count = Some(StationCount {
                layer: m.layer.clone(),
                objectid: m.objectid,
                route_id: m.route_id.clone(),
                f_system: m.f_system,
                facility_type: m.facility_type,
                aadt: m.aadt,
                single_unit: sec.aadt_single_unit,
                combination: sec.aadt_combination,
                distance_m: d,
                route_range,
            });
            if let Some(c) = StationClass::from_f_system(m.f_system) {
                st.class = c;
                st.class_from = format!("HPMS functional system {}", m.f_system);
            }
            st.aadt = factor * m.aadt as f64;
            let dflt = defaults.iter().find(|x| x.class == st.class);
            match (sec.aadt_single_unit, sec.aadt_combination) {
                (Some(su), Some(cu)) => {
                    st.single_unit = factor * su as f64;
                    st.combination = factor * cu as f64;
                }
                _ => {
                    st.single_unit = st.aadt * dflt.map_or(0.0, |x| x.single_unit_share);
                    st.combination = st.aadt * dflt.map_or(0.0, |x| x.combination_share);
                }
            }
            st.volume_source = format!(
                "HPMS count section {} (route {}, AADT {}{}), {:.0} m from the crossing{}{}",
                m.objectid,
                m.route_id,
                m.aadt,
                if factor > 1.0 {
                    ", one direction, doubled"
                } else {
                    ""
                },
                d,
                if sec.aadt_single_unit.is_some() && sec.aadt_combination.is_some() {
                    "; trucks as HPMS reports them"
                } else {
                    "; no truck count there, so the class's median truck shares"
                },
                route_range.map_or(String::new(), |(lo, hi)| format!(
                    "; counts on this route within {COUNT_SEARCH_M:.0} m run from {lo} to {hi}, so check which applies"
                ))
            );
        } else if let Some(x) = defaults.iter().find(|x| x.class == st.class) {
            st.aadt = x.aadt;
            st.single_unit = x.aadt * x.single_unit_share;
            st.combination = x.aadt * x.combination_share;
            st.volume_source = format!(
                "no HPMS count matched to this road within {COUNT_SEARCH_M:.0} m: the median of {} {}HPMS count sections of the class in the region",
                x.sections,
                if x.rural_only { "rural " } else { "" }
            );
        } else {
            st.aadt = 0.0;
            st.volume_source =
                "no HPMS count matched to this road and none of its class in the region: no volume"
                    .into();
        }
    }
    defaults
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_split_the_compass_into_eight() {
        assert_eq!(side_of(0.0, 10.0), "north");
        assert_eq!(side_of(10.0, 1.0), "east");
        assert_eq!(side_of(-10.0, -10.0), "southwest");
        assert_eq!(side_of(3.0, -10.0), "south");
        assert_eq!(side_of(5.0, 10.0), "northeast");
        assert!((cos_between((1.0, 0.0), (0.0, 2.0))).abs() < 1e-15);
        assert!((cos_between((1.0, 1.0), (2.0, 2.0)) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn offsets_are_meters() {
        let c = LonLat {
            lon: -73.0,
            lat: 44.5,
        };
        let p = LonLat {
            lon: -73.0,
            lat: 44.51,
        };
        let (e, n) = offset_m(c, p);
        assert!(e.abs() < 1e-9);
        assert!((n - 1111.95).abs() < 0.01, "{n}");
        let q = LonLat {
            lon: -72.99,
            lat: 44.5,
        };
        let (e, _) = offset_m(c, q);
        // 0.01 degree of longitude at 44.5 degrees north: 1111.95 * cos.
        assert!((e - 1111.95 * 0.713_250_449).abs() < 0.05, "{e}");
        let path = [
            LonLat {
                lon: -73.01,
                lat: 44.51,
            },
            LonLat {
                lon: -72.99,
                lat: 44.51,
            },
        ];
        assert!((distance_to_path(c, &path) - 1111.95).abs() < 0.01);
    }

    #[test]
    fn medians() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(vec![]), None);
    }
}

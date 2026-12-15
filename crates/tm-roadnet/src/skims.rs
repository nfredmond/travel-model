//! Zone-to-zone skims and traffic assignment on the proven `tm-net`
//! kernels: Dijkstra skims (`Graph::skim`) and equilibrium assignment
//! (`tm_net::assign`). Nothing here re-implements a path search or an
//! assignment step.
//!
//! Units: times in minutes, distances in miles, as the model's period skims
//! use. Matrices are row-major by origin, in the zone order given to
//! [`crate::zones::connect_zones`].
//!
//! **Intrazonal rule.** A zone's value to itself is half its value to the
//! nearest other zone, by the skimmed cost (time for car; distance for walk
//! and bicycle). For car, the time and distance come from the same
//! neighbor. A zone that reaches no other zone keeps an infinite value.

use serde::{Deserialize, Serialize};
use tm_net::{
    Algorithm, AssignmentError, AssignmentSpec, GraphError, LinkVdf, TrafficClass, VdfFunction,
    VdfParameter,
};

use crate::build::RoadNetwork;
use crate::defaults;
use crate::tags::Mode;
use crate::zones::{MIN_LINK_TIME_MIN, ModeGraph, Reachability, ZoneModel};

/// Car time and distance between zones along the shortest-time path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CarSkims {
    pub zone_ids: Vec<i64>,
    /// Minutes, `zones x zones`, row-major by origin. Infinite where no path.
    pub time_min: Vec<f64>,
    /// Miles along the same paths.
    pub distance_mi: Vec<f64>,
}

impl CarSkims {
    pub fn zones(&self) -> usize {
        self.zone_ids.len()
    }
    pub fn time(&self, o: usize, d: usize) -> f64 {
        self.time_min[o * self.zones() + d]
    }
    pub fn distance(&self, o: usize, d: usize) -> f64 {
        self.distance_mi[o * self.zones() + d]
    }
}

/// Walk or bicycle distance between zones along the shortest path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DistanceSkim {
    pub mode: Mode,
    pub zone_ids: Vec<i64>,
    /// Miles, `zones x zones`, row-major by origin. Infinite where no path.
    pub distance_mi: Vec<f64>,
}

/// Car link times to skim with, minutes, indexed by link ID minus one. BA
/// values on one-way links are ignored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkTimes {
    pub ab_min: Vec<f64>,
    pub ba_min: Vec<f64>,
}

/// Errors from skims and assignment.
#[derive(Debug, Clone, PartialEq)]
pub enum SkimError {
    Graph(GraphError),
    Assignment(AssignmentError),
    /// A vector has the wrong length.
    Size {
        what: String,
        expected: usize,
        found: usize,
    },
    /// A value is negative, zero where it must be positive, or not finite.
    BadValue(String),
}

impl std::fmt::Display for SkimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkimError::Graph(e) => write!(f, "{e}"),
            SkimError::Assignment(e) => write!(f, "{e}"),
            SkimError::Size {
                what,
                expected,
                found,
            } => write!(f, "{what} has {found} values; expected {expected}"),
            SkimError::BadValue(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for SkimError {}

impl From<GraphError> for SkimError {
    fn from(e: GraphError) -> Self {
        SkimError::Graph(e)
    }
}

impl From<AssignmentError> for SkimError {
    fn from(e: AssignmentError) -> Self {
        SkimError::Assignment(e)
    }
}

/// NaN (a row `tm-net` skipped) becomes infinity: no path.
fn no_path_is_inf(v: &mut [f64]) {
    for x in v.iter_mut() {
        if x.is_nan() {
            *x = f64::INFINITY;
        }
    }
}

/// Applies the intrazonal rule to `primary` (the cost ranked on) and the
/// matching `others`, for a `z` by `z` matrix whose first `zones` rows and
/// columns are zones and the rest external stations. The nearest neighbor is
/// always a zone, so stations never change a zone's intrazonal value.
fn intrazonal(z: usize, zones: usize, primary: &mut [f64], others: &mut [&mut [f64]]) {
    for i in 0..z {
        let mut best: Option<usize> = None;
        for j in 0..zones.min(z) {
            if j == i || !primary[i * z + j].is_finite() {
                continue;
            }
            if best.is_none_or(|b| primary[i * z + j] < primary[i * z + b]) {
                best = Some(j);
            }
        }
        let k = i * z + i;
        match best {
            Some(b) => {
                primary[k] = 0.5 * primary[i * z + b];
                for o in others.iter_mut() {
                    o[k] = 0.5 * o[i * z + b];
                }
            }
            None => {
                primary[k] = f64::INFINITY;
                for o in others.iter_mut() {
                    o[k] = f64::INFINITY;
                }
            }
        }
    }
}

fn set_field(g: &mut tm_net::Graph, name: &str, values: Vec<f64>) {
    let i = g
        .field_names
        .iter()
        .position(|f| f == name)
        .expect("field exists in the mode graph");
    g.edges.fields[i] = values;
}

/// Field values per graph edge: road links from the given AB and BA
/// vectors, connectors kept.
fn edge_values(mg: &ModeGraph, field: &str, ab: &[f64], ba: &[f64]) -> Result<Vec<f64>, SkimError> {
    let cur = mg.graph.field(field)?;
    Ok((0..mg.graph.num_links)
        .map(|i| match mg.edge_link[i] {
            (Some(l), true) => ab[l],
            (Some(l), false) => ba[l],
            (None, _) => cur[i],
        })
        .collect())
}

fn check_times(t: &LinkTimes, links: usize) -> Result<(), SkimError> {
    for (what, v) in [("ab_min", &t.ab_min), ("ba_min", &t.ba_min)] {
        if v.len() != links {
            return Err(SkimError::Size {
                what: what.into(),
                expected: links,
                found: v.len(),
            });
        }
    }
    Ok(())
}

/// Endpoint-restricted road graph and its free-flow reachability. ZoneModel
/// builds it in parallel with the ordinary graph, before assigning traffic.
#[derive(Clone, Debug)]
pub struct TerminalRouting {
    car: ModeGraph,
    free: CarSkims,
}

impl TerminalRouting {
    pub(crate) fn new(car: ModeGraph, ids: Vec<i64>, zones: usize) -> Result<Self, GraphError> {
        let free = skim_car(&car.graph, ids, zones)?;
        Ok(Self { car, free })
    }
}

fn replace_station_cells(open: &mut CarSkims, restricted: &CarSkims, internal: usize) {
    let n = open.zones();
    debug_assert_eq!(open.zone_ids, restricted.zone_ids);
    for i in 0..n {
        let start = i * n + if i < internal { internal } else { 0 };
        let end = (i + 1) * n;
        open.time_min[start..end].copy_from_slice(&restricted.time_min[start..end]);
        open.distance_mi[start..end].copy_from_slice(&restricted.distance_mi[start..end]);
    }
}

impl ZoneModel {
    pub fn zone_ids(&self) -> Vec<i64> {
        self.zones.iter().map(|z| z.id).collect()
    }

    /// Zones that are not external stations: the first entries of
    /// [`ZoneModel::zones`].
    pub fn internal_zones(&self) -> usize {
        self.zones.len() - self.stations
    }

    /// Checks link times and returns them ready for the graph. A time that
    /// is not a number, infinite, or negative is refused, before any floor
    /// is applied (`f64::max` would turn NaN and negatives into the floor).
    /// Zero is raised to [`MIN_LINK_TIME_MIN`], as zero-length links are when
    /// the graph is built. B to A values on one-way links are ignored.
    fn checked_times(&self, times: &LinkTimes) -> Result<(Vec<f64>, Vec<f64>), SkimError> {
        check_times(times, self.car.road_links)?;
        let bad = |dir: &str, l: usize, t: f64| {
            SkimError::BadValue(format!(
                "link {} has {dir} time {t}; link times must be finite and not negative",
                l + 1
            ))
        };
        let mut ab = Vec::with_capacity(times.ab_min.len());
        for (l, &t) in times.ab_min.iter().enumerate() {
            if !t.is_finite() || t < 0.0 {
                return Err(bad("A to B", l, t));
            }
            ab.push(t.max(MIN_LINK_TIME_MIN));
        }
        let mut ba = Vec::with_capacity(times.ba_min.len());
        for (l, &t) in times.ba_min.iter().enumerate() {
            if self.free_flow_ba[l].is_finite() {
                if !t.is_finite() || t < 0.0 {
                    return Err(bad("B to A", l, t));
                }
                ba.push(t.max(MIN_LINK_TIME_MIN));
            } else {
                ba.push(ab[l]);
            }
        }
        Ok((ab, ba))
    }

    /// Car skims at free-flow times.
    pub fn free_flow_skims(&self) -> Result<CarSkims, SkimError> {
        let z = self.internal_zones();
        let mut out = skim_car(&self.car.graph, self.zone_ids(), z)?;
        if let Some(t) = &self.terminal {
            replace_station_cells(&mut out, &t.free, z);
        }
        Ok(out)
    }

    /// Car skims at the given link times (for example congested times from
    /// an assignment, or averaged times in the feedback loop). Distance is
    /// measured along the shortest-time path.
    pub fn car_skims(&self, times: &LinkTimes) -> Result<CarSkims, SkimError> {
        let (ab, ba) = self.checked_times(times)?;
        let z = self.internal_zones();
        let skim = |car: &ModeGraph| -> Result<CarSkims, SkimError> {
            let mut g = car.graph.clone();
            let v = edge_values(car, "time", &ab, &ba)?;
            set_field(&mut g, "time", v);
            Ok(skim_car(&g, self.zone_ids(), z)?)
        };
        let mut out = skim(&self.car)?;
        if let Some(t) = &self.terminal {
            replace_station_cells(&mut out, &skim(&t.car)?, z);
        }
        Ok(out)
    }

    /// Walking distance between zones, miles.
    pub fn walk_distance(&self) -> Result<DistanceSkim, SkimError> {
        skim_distance(&self.walk, self.zone_ids(), self.internal_zones())
    }

    /// Bicycle distance between zones, miles.
    pub fn bike_distance(&self) -> Result<DistanceSkim, SkimError> {
        skim_distance(&self.bike, self.zone_ids(), self.internal_zones())
    }

    /// Which zone pairs each mode connects, from free-flow car skims and the
    /// walk and bicycle distance skims.
    pub fn reachability(&self) -> Result<[Reachability; 3], SkimError> {
        let ids = self.zone_ids();
        let car = self.free_flow_skims()?;
        let walk = self.walk_distance()?;
        let bike = self.bike_distance()?;
        Ok([
            reach(Mode::Car, &ids, &car.time_min),
            reach(Mode::Walk, &ids, &walk.distance_mi),
            reach(Mode::Bike, &ids, &bike.distance_mi),
        ])
    }

    /// The road links on the car path from one zone to another (by position
    /// in the zone list), at free-flow times or the given times: (link ID,
    /// true when traveled from A to B). Connectors are left out.
    pub fn car_path(
        &self,
        from: usize,
        to: usize,
        times: Option<&LinkTimes>,
    ) -> Result<Vec<(i64, bool)>, SkimError> {
        let car = match &self.terminal {
            Some(t) if from.max(to) >= self.internal_zones() => &t.car,
            _ => &self.car,
        };
        let mut g = car.graph.clone();
        if let Some(t) = times {
            let (ab, ba) = self.checked_times(t)?;
            let v = edge_values(car, "time", &ab, &ba)?;
            set_field(&mut g, "time", v);
        }
        let tree = g.shortest_path_tree(from as i64 + 1, "time", &[])?;
        let mut node = to;
        let mut out = Vec::new();
        while tree.predecessors[node] >= 0 {
            let row = car.row_of_id[tree.connectors[node] as usize];
            if let (Some(l), fwd) = car.edge_link[row] {
                out.push((l as i64 + 1, fwd));
            }
            node = tree.predecessors[node] as usize;
        }
        out.reverse();
        Ok(out)
    }

    /// Runs a traffic assignment for one period.
    pub fn assign(&self, input: &PeriodAssignmentInput) -> Result<PeriodAssignment, SkimError> {
        assign_period(self, input)
    }
}

fn skim_car(g: &tm_net::Graph, zone_ids: Vec<i64>, zones: usize) -> Result<CarSkims, GraphError> {
    let s = g.skim("time", &["time", "distance"])?;
    let mut time = s.field_matrix(0);
    let mut dist = s.field_matrix(1);
    no_path_is_inf(&mut time);
    no_path_is_inf(&mut dist);
    intrazonal(zone_ids.len(), zones, &mut time, &mut [&mut dist]);
    Ok(CarSkims {
        zone_ids,
        time_min: time,
        distance_mi: dist,
    })
}

fn skim_distance(
    mg: &ModeGraph,
    zone_ids: Vec<i64>,
    zones: usize,
) -> Result<DistanceSkim, SkimError> {
    let s = mg.graph.skim("cost", &["distance"])?;
    let mut d = s.field_matrix(0);
    no_path_is_inf(&mut d);
    intrazonal(zone_ids.len(), zones, &mut d, &mut []);
    Ok(DistanceSkim {
        mode: mg.mode,
        zone_ids,
        distance_mi: d,
    })
}

fn reach(mode: Mode, ids: &[i64], m: &[f64]) -> Reachability {
    let z = ids.len();
    let mut ok = 0u64;
    let mut gaps = Vec::new();
    for i in 0..z {
        let mut zone_ok = true;
        for j in 0..z {
            if i == j {
                continue;
            }
            if m[i * z + j].is_finite() {
                ok += 1;
            } else {
                zone_ok = false;
            }
            if !m[j * z + i].is_finite() {
                zone_ok = false;
            }
        }
        if !zone_ok {
            gaps.push(ids[i]);
        }
    }
    Reachability {
        mode,
        zones: z,
        pairs: (z * z.saturating_sub(1)) as u64,
        reachable_pairs: ok,
        zones_with_gaps: gaps,
    }
}

/// One vehicle class for assignment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VehicleClass {
    pub name: String,
    /// Passenger car equivalents per vehicle.
    pub pce: f64,
    /// Vehicle trips in the period, `zones x zones`, row-major by origin.
    pub trips: Vec<f64>,
}

/// One period's assignment.
#[derive(Clone, Debug, PartialEq)]
pub struct PeriodAssignmentInput {
    /// Period label, for example `AM`.
    pub period: String,
    pub classes: Vec<VehicleClass>,
    /// Multiplies hourly capacity to give the period's capacity: the number
    /// of hours of capacity the period's trips are spread over. The run uses
    /// the period's length in hours, as the donor model does. A period whose
    /// peak hour carries share `s` of its trips would use `1 / s` instead.
    pub capacity_factor: f64,
    pub algorithm: Algorithm,
    pub max_iterations: usize,
    /// Stop when the relative gap falls below this.
    pub relative_gap: f64,
}

impl PeriodAssignmentInput {
    /// Biconjugate Frank-Wolfe to a relative gap of 1e-4 or 100 iterations.
    pub fn new(period: &str, classes: Vec<VehicleClass>, capacity_factor: f64) -> Self {
        PeriodAssignmentInput {
            period: period.into(),
            classes,
            capacity_factor,
            algorithm: Algorithm::BiconjugateFrankWolfe,
            max_iterations: 100,
            relative_gap: 1e-4,
        }
    }
}

/// Assigned volumes and times on one road link.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkVolume {
    pub link_id: i64,
    /// Vehicles by class (in class order), A to B and B to A.
    pub ab_by_class: Vec<f64>,
    pub ba_by_class: Vec<f64>,
    /// Passenger car equivalents.
    pub ab_pce: f64,
    pub ba_pce: f64,
    /// Congested time, minutes (BA is NaN on one-way links).
    pub ab_time_min: f64,
    pub ba_time_min: f64,
    /// Volume (PCE) over the period's capacity.
    pub ab_voc: f64,
    pub ba_voc: f64,
}

/// What an assignment returns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeriodAssignment {
    pub period: String,
    pub algorithm: String,
    pub iterations: usize,
    /// (iteration, relative gap). The first iteration's gap is infinite.
    pub gap_by_iteration: Vec<(usize, f64)>,
    pub final_gap: f64,
    pub converged: bool,
    pub class_names: Vec<String>,
    /// One per road link, in link ID order.
    pub links: Vec<LinkVolume>,
    /// Car skims at the congested link times.
    pub congested_skims: CarSkims,
}

impl PeriodAssignment {
    /// Congested times in the form [`ZoneModel::car_skims`] takes.
    pub fn link_times(&self) -> LinkTimes {
        LinkTimes {
            ab_min: self.links.iter().map(|l| l.ab_time_min).collect(),
            ba_min: self.links.iter().map(|l| l.ba_time_min).collect(),
        }
    }
}

fn period_graph(car: &ModeGraph, factor: f64) -> Result<tm_net::Graph, SkimError> {
    let mut g = car.graph.clone();
    let cap: Vec<f64> = g.field("capacity")?.iter().map(|&c| c * factor).collect();
    // MTC's Akcelik tau scales with the period's capacity (`16 C J D^2`).
    let per_link = g.field_names.iter().any(|f| f == "vdf");
    if per_link {
        let delay = g.field("akcelik_delay_h2")?;
        let tau: Vec<f64> = cap
            .iter()
            .zip(delay)
            .map(|(&c, &j)| defaults::mtc_akcelik_tau(c, j))
            .collect();
        set_field(&mut g, "tau", tau);
    }
    set_field(&mut g, "capacity", cap);
    Ok(g)
}

/// Split only classes with both kinds of trips. The two routing graphs
/// have identical (link ID, direction) keys. The kernel adds PCE volumes
/// before updating costs, so vehicles using different routes compete for
/// the same road space. Keep the original class slot for reporting.
fn route_classes<'g>(
    m: &ZoneModel,
    input: &PeriodAssignmentInput,
    open: &'g tm_net::Graph,
    terminal: Option<&'g tm_net::Graph>,
) -> Result<(Vec<TrafficClass<'g>>, Vec<usize>), SkimError> {
    let n = m.zones.len();
    let internal = m.internal_zones();
    let mut ordinary = Vec::new();
    let mut restricted = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for (index, c) in input.classes.iter().enumerate() {
        if !names.insert(&c.name) {
            return Err(AssignmentError::DuplicateClass(c.name.clone()).into());
        }
        let part = |graph, trips, name| {
            (
                index,
                TrafficClass {
                    name,
                    graph,
                    demand: trips,
                    demand_name: c.name.clone(),
                    pce: c.pce,
                    skim_fields: Vec::new(),
                    fixed_cost: None,
                },
            )
        };
        let (Some(g), Some(t)) = (terminal, &m.terminal) else {
            ordinary.push(part(open, c.trips.clone(), c.name.clone()));
            continue;
        };
        let mut local = false;
        let mut boundary = false;
        for (k, &v) in c.trips.iter().enumerate().filter(|(_, v)| **v > 0.0) {
            let (o, d) = (k / n, k % n);
            if o.max(d) < internal {
                local = true;
            } else if o == d || !t.free.time_min[k].is_finite() {
                return Err(SkimError::BadValue(format!(
                    "class {} has {v} trips from {} to {} without a permitted station path",
                    c.name, m.zones[o].id, m.zones[d].id,
                )));
            } else {
                boundary = true;
            }
        }
        if !boundary {
            ordinary.push(part(open, c.trips.clone(), format!("z{index}")));
        } else if !local {
            restricted.push(part(g, c.trips.clone(), format!("s{index}")));
        } else {
            let mut within = vec![0.; n * n];
            let mut outside = c.trips.clone();
            for i in 0..internal {
                let cells = (i * n)..(i * n + internal);
                within[cells.clone()].copy_from_slice(&outside[cells.clone()]);
                outside[cells].fill(0.);
            }
            ordinary.push(part(open, within, format!("z{index}")));
            restricted.push(part(g, outside, format!("s{index}")));
        }
    }
    let (slots, classes) = ordinary.into_iter().chain(restricted).unzip();
    Ok((classes, slots))
}

fn assign_period(
    m: &ZoneModel,
    input: &PeriodAssignmentInput,
) -> Result<PeriodAssignment, SkimError> {
    let z = m.zones.len();
    if !(input.capacity_factor > 0.0 && input.capacity_factor.is_finite()) {
        return Err(SkimError::BadValue(format!(
            "the capacity factor is {}; it must be positive",
            input.capacity_factor
        )));
    }
    for c in &input.classes {
        if c.trips.len() != z * z {
            return Err(SkimError::Size {
                what: format!("trips for class {}", c.name),
                expected: z * z,
                found: c.trips.len(),
            });
        }
        if c.trips
            .iter()
            .any(|&t| t.is_nan() || t < 0.0 || !t.is_finite())
        {
            return Err(SkimError::BadValue(format!(
                "class {} has a negative or non-finite trip count",
                c.name
            )));
        }
        if !c.pce.is_finite() || c.pce <= 0.0 {
            return Err(SkimError::BadValue(format!(
                "class {} has PCE {}; it must be positive",
                c.name, c.pce
            )));
        }
    }
    let g = period_graph(&m.car, input.capacity_factor)?;
    let terminal = m
        .terminal
        .as_ref()
        .map(|t| period_graph(&t.car, input.capacity_factor))
        .transpose()?;
    let (classes, slots) = route_classes(m, input, &g, terminal.as_ref())?;
    let per_link = g.field_names.iter().any(|f| f == "vdf");
    let mut spec = AssignmentSpec::new(input.algorithm, input.max_iterations, input.relative_gap);
    spec.time_field = "time".into();
    spec.capacity_field = "capacity".into();
    spec.alpha = VdfParameter::Field("alpha".into());
    spec.beta = VdfParameter::Field("beta".into());
    if per_link {
        // Each link's own curve: BPR or MTC's Akcelik. Not an AequilibraE
        // feature; see `tm_net::LinkVdf`.
        spec.vdf_field = Some("vdf".into());
        spec.alpha = VdfParameter::Field("vdf_alpha".into());
        spec.tau = Some(VdfParameter::Field("tau".into()));
        spec.length = Some(VdfParameter::Value(1.0));
    }
    let r = tm_net::assign(&spec, &classes)?;

    let nroad = m.car.road_links;
    // A gated two-way road has separate graph IDs for AB and BA. Resolve
    // assignment rows through the physical crosswalk, also used by feedback
    // skims and car_path, rather than assuming graph IDs are physical IDs.
    let mut sources = vec![[None; 2]; nroad];
    for (row, &(physical, forward)) in m.car.edge_link.iter().enumerate() {
        if let Some(physical) = physical {
            let graph_id = m.car.graph.edges.link_id[row];
            if let Ok(position) = r.links.link_id.binary_search(&graph_id) {
                sources[physical][usize::from(!forward)] =
                    Some((position, m.car.graph.edges.direction[row] > 0));
            }
        }
    }
    let value = |source: Option<(usize, bool)>, ab: &[f64], ba: &[f64], missing: f64| {
        source.map_or(missing, |(p, forward)| if forward { ab[p] } else { ba[p] })
    };
    let mut links = Vec::with_capacity(nroad);
    for l in 0..nroad {
        let id = l as i64 + 1;
        let two_way = m.free_flow_ba[l].is_finite();
        let mut ab_c = vec![0.0; input.classes.len()];
        let mut ba_c = vec![0.0; input.classes.len()];
        for (c, &slot) in r.classes.iter().zip(&slots) {
            ab_c[slot] += value(sources[l][0], &c.flow_ab, &c.flow_ba, 0.0);
            ba_c[slot] += value(sources[l][1], &c.flow_ab, &c.flow_ba, 0.0);
        }
        let ab_t = value(
            sources[l][0],
            &r.links.congested_time_ab,
            &r.links.congested_time_ba,
            m.free_flow_ab[l],
        );
        let ba_t = value(
            sources[l][1],
            &r.links.congested_time_ab,
            &r.links.congested_time_ba,
            m.free_flow_ba[l],
        );
        let ab_pce = value(sources[l][0], &r.links.pce_ab, &r.links.pce_ba, 0.0);
        let ba_pce = value(sources[l][1], &r.links.pce_ab, &r.links.pce_ba, 0.0);
        let ab_voc = value(sources[l][0], &r.links.voc_ab, &r.links.voc_ba, 0.0);
        let ba_voc = value(sources[l][1], &r.links.voc_ab, &r.links.voc_ba, 0.0);
        links.push(LinkVolume {
            link_id: id,
            ab_by_class: ab_c,
            ba_by_class: ba_c,
            ab_pce,
            ba_pce,
            ab_time_min: ab_t,
            ba_time_min: if two_way { ba_t } else { f64::NAN },
            ab_voc,
            ba_voc,
        });
    }
    let times = LinkTimes {
        ab_min: links.iter().map(|l| l.ab_time_min).collect(),
        ba_min: links.iter().map(|l| l.ba_time_min).collect(),
    };
    let congested_skims = m.car_skims(&times)?;
    let gap_by_iteration: Vec<(usize, f64)> = r
        .report
        .iter()
        .map(|row| (row.iteration, row.rgap))
        .collect();
    Ok(PeriodAssignment {
        period: input.period.clone(),
        algorithm: format!("{:?}", input.algorithm),
        iterations: r.iterations,
        converged: r.rgap <= input.relative_gap,
        final_gap: r.rgap,
        gap_by_iteration,
        class_names: input.classes.iter().map(|c| c.name.clone()).collect(),
        links,
        congested_skims,
    })
}

/// Congested time of every road link and direction, minutes, from volumes
/// in passenger car equivalents, through each link's own curve at the
/// period's capacity (hourly capacity times `capacity_factor`): the curves
/// [`ZoneModel::assign`] uses. Free-flow times are floored at
/// [`MIN_LINK_TIME_MIN`] as in the assignment graph. A one-way link's BA
/// entry is computed from its AB attributes and `ba_pce`.
///
/// On a network without MTC's Akcelik curve this is `tm_net::vdf::bpr` on
/// every link, the same expressions `tm-run`'s `assign::link_times` uses
/// today; with it, Akcelik links use the Akcelik kernel with alpha
/// [`defaults::MTC_AKCELIK_ALPHA_MIN`], length 1, and
/// `tau = 16 x capacity x delay` ([`defaults::mtc_akcelik_tau`]), and the
/// rest BPR, through `tm_net::LinkVdf`.
pub fn congested_link_times(
    net: &RoadNetwork,
    ab_pce: &[f64],
    ba_pce: &[f64],
    capacity_factor: f64,
) -> Result<LinkTimes, SkimError> {
    let n = net.car.links.len();
    for (what, v) in [("ab_pce", ab_pce), ("ba_pce", ba_pce)] {
        if v.len() != n {
            return Err(SkimError::Size {
                what: what.into(),
                expected: n,
                found: v.len(),
            });
        }
    }
    let per_link = net.uses_akcelik();
    let mut out = LinkTimes {
        ab_min: vec![0.0; n],
        ba_min: vec![0.0; n],
    };
    for (dir, target) in [(0usize, &mut out.ab_min), (1, &mut out.ba_min)] {
        let (mut t0, mut c, mut a, mut b) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        let (mut f, mut tau) = (Vec::new(), Vec::new());
        for link in &net.car.links {
            let d = if dir == 0 {
                &link.ab
            } else {
                link.ba.as_ref().unwrap_or(&link.ab)
            };
            let cap = d.capacity_vph * capacity_factor;
            t0.push(d.time_min.max(MIN_LINK_TIME_MIN));
            c.push(cap);
            b.push(d.bpr_beta);
            if per_link {
                match &d.akcelik {
                    Some(k) => {
                        f.push(VdfFunction::Akcelik);
                        a.push(defaults::MTC_AKCELIK_ALPHA_MIN);
                        tau.push(defaults::mtc_akcelik_tau(cap, k.delay_h2));
                    }
                    None => {
                        f.push(VdfFunction::Bpr);
                        a.push(d.bpr_alpha);
                        tau.push(0.0);
                    }
                }
            } else {
                a.push(d.bpr_alpha);
            }
        }
        let v = if dir == 0 { ab_pce } else { ba_pce };
        if per_link {
            let lv = LinkVdf::new(f, &a, &b, &tau, &vec![1.0; n]).map_err(SkimError::BadValue)?;
            lv.apply(target, v, &c, &t0);
        } else {
            tm_net::vdf::bpr(target, v, &c, &t0, &a, &b);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intrazonal_is_half_the_nearest_neighbor() {
        let inf = f64::INFINITY;
        let mut t = vec![0.0, 10.0, 4.0, 6.0, 0.0, inf, inf, inf, 0.0];
        let mut d = vec![0.0, 5.0, 3.0, 2.0, 0.0, 1.0, 9.0, 9.0, 0.0];
        intrazonal(3, 3, &mut t, &mut [&mut d]);
        assert_eq!(t[0], 2.0);
        assert_eq!(d[0], 1.5);
        assert_eq!(t[4], 3.0);
        assert_eq!(d[4], 1.0);
        assert_eq!(t[8], inf);
        assert_eq!(d[8], inf);
    }
}

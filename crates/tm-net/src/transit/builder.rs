//! The transit graph builder, ported from AequilibraE 1.7.2
//! `transit/transit_graph_builder.py` (class `TransitGraphBuilder`).
//!
//! Upstream reads AequilibraE's `public_transport.sqlite` with SQL and builds
//! the graph with pandas. This port takes the same tables as plain rows and
//! reproduces the order each step produces, because row order sets the node
//! and link IDs:
//!
//! * SQL without `ORDER BY` returns rows in SQLite's scan order. The stop
//!   queries scan `stops` in rowid order. The route-link query
//!   (`transit_graph_builder.py:257-267`) is planned by SQLite 3.53 as a scan
//!   of `trips_schedule` in rowid order, a primary-key lookup in `trips`, and
//!   a lookup in `route_links` through its `(pattern_id, transit_link)`
//!   index, with `DISTINCT` keeping first occurrences. So patterns come in
//!   the order of their first qualifying stop time, and each pattern's links
//!   in `transit_link` order. Rows passed here must be in rowid order.
//! * `pd.merge` keeps the left rows in order and, for each, the matching
//!   right rows in their order; `how="inner"` drops left rows without a
//!   match. [`left_join`] and [`inner_join`] do the same.
//! * `groupby().mean()` sums with Kahan compensation in row order
//!   ([`kahan_mean`]).
//!
//! Upstream rules reproduced on purpose, even where they look unintended:
//!
//! * The headway loop compares the stop sequence where it means to compare
//!   the pattern (`transit_graph_builder.py:417`, `pattern_id = row.seq`), so
//!   the trip index restarts only when the stop sequence changes.
//! * A pattern's headway is the smallest gap between consecutive arrivals at
//!   any of its stops, taken in trip ID order, not time order
//!   (`transit_graph_builder.py:444-448`). A zero or negative smallest gap
//!   leaves the line's frequency infinite (no wait).
//! * Connectors from overlapping regions carry no stop ID; nearest-neighbour
//!   connectors do (`transit_graph_builder.py:807-845`).
//!
//! Where upstream fails, this port returns an error instead of a graph:
//! `max_connectors_per_zone` above zero (pandas 3 drops the grouping column
//! in `groupby().apply`, and the build fails with `IntCastingNaNError`), a
//! route link whose stop is not in the stop table, a dwell edge without the
//! previous segment's alighting vertex, a nearest-neighbour connector with
//! no zone within `distance_upper_bound`, a route without a short name, and
//! the assertion in the headway loop. Stop times of trips missing from the
//! trip table are left out, which is what upstream's results come to.
//!
//! Not ported: saving to and loading from the database
//! (`save`, `from_db`), and edge geometry (`create_line_geometry`),
//! including the "connector project match" method that re-times connectors
//! along the road network.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;

use super::LinkType;
use super::geo::{
    Xy, centroid, dist, from_web_mercator, haversine, nearest, second_nearest_distances,
    to_web_mercator, within,
};

/// A row of the `stops` table.
#[derive(Clone, Debug, PartialEq)]
pub struct StopRow {
    pub stop_id: String,
    /// Empty when the stop has no parent station.
    pub parent_station: String,
    pub lon: f64,
    pub lat: f64,
}

/// A row of the `routes` table: one pattern.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteRow {
    pub pattern_id: i64,
    /// `None` for SQL NULL, which upstream turns into a missing line ID.
    pub shortname: Option<String>,
}

/// A row of the `route_links` table: one segment of a pattern.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteLinkRow {
    pub pattern_id: i64,
    pub transit_link: i64,
    pub seq: i64,
    pub from_stop: String,
    pub to_stop: String,
}

/// A row of the `trips` table.
#[derive(Clone, Debug, PartialEq)]
pub struct TripRow {
    pub trip_id: i64,
    pub pattern_id: i64,
}

/// A row of the `trips_schedule` table: one stop time, in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct ScheduleRow {
    pub trip_id: i64,
    /// Stop sequence index within the trip, from 0.
    pub seq: i64,
    pub arrival: i64,
    pub departure: i64,
}

/// The public transport tables, each in rowid order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PublicTransportTables {
    pub stops: Vec<StopRow>,
    pub routes: Vec<RouteRow>,
    pub route_links: Vec<RouteLinkRow>,
    pub trips: Vec<TripRow>,
    pub trips_schedule: Vec<ScheduleRow>,
}

/// A zone: ID and polygons in longitude and latitude. Each polygon is a
/// shell and its holes; each ring is closed.
#[derive(Clone, Debug, PartialEq)]
pub struct ZoneInput {
    pub zone_id: i64,
    pub polygons: Vec<Vec<Vec<(f64, f64)>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectorMethod {
    /// Every stop to its nearest zone.
    NearestNeighbour,
    /// Every zone to each stop within the distance to the zone's nearest
    /// other zone.
    OverlappingRegions,
}

/// Builder settings, with upstream's defaults (`transit_graph_builder.py:93-191`).
#[derive(Clone, Debug, PartialEq)]
pub struct BuilderOptions {
    /// Start of the time window, seconds after midnight, already less any margin.
    pub start: i64,
    /// End of the time window, already plus any margin.
    pub end: i64,
    pub with_inner_stop_transfers: bool,
    pub with_outer_stop_transfers: bool,
    pub with_walking_edges: bool,
    pub distance_upper_bound: f64,
    pub blocking_centroid_flows: bool,
    pub connector_method: ConnectorMethod,
    pub max_connectors_per_zone: i64,
    pub uniform_dwell_time: f64,
    pub alighting_penalty: f64,
    pub a_tiny_time_duration: f64,
    pub wait_time_factor: f64,
    pub walk_time_factor: f64,
    pub walking_speed: f64,
    pub access_time_factor: f64,
    pub egress_time_factor: f64,
}

impl BuilderOptions {
    /// Upstream's defaults for a period `[start, end]` widened by `time_margin`.
    pub fn for_period(period_start: i64, period_end: i64, time_margin: i64) -> Self {
        BuilderOptions {
            start: period_start - time_margin,
            end: period_end + time_margin,
            with_inner_stop_transfers: false,
            with_outer_stop_transfers: false,
            with_walking_edges: true,
            distance_upper_bound: f64::INFINITY,
            blocking_centroid_flows: true,
            connector_method: ConnectorMethod::NearestNeighbour,
            max_connectors_per_zone: -1,
            uniform_dwell_time: 30.0,
            alighting_penalty: 480.0,
            a_tiny_time_duration: 1.0e-06,
            wait_time_factor: 1.0,
            walk_time_factor: 1.0,
            walking_speed: 1.0,
            access_time_factor: 1.0,
            egress_time_factor: 1.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum BuildError {
    /// One of stops, routes, route links, trips, or stop times is empty
    /// (`transit_graph_builder.py:1184-1193`).
    NoTimetable,
    /// A zone ID of zero or less (`transit_graph_builder.py:211-212`).
    BadZoneId(i64),
    /// A zone with no coordinates.
    EmptyZone(i64),
    /// A pattern with no route row or a NULL short name; upstream's line ID
    /// would be missing.
    NoShortName(i64),
    /// A route link names a stop missing from the stop table.
    UnknownStop(String),
    /// A segment's boarding stop is not the previous segment's alighting stop.
    BrokenPattern { line_id: String, seq: i64 },
    /// Upstream's headway loop asserts that a trip's consecutive rows have
    /// consecutive stop sequences (`transit_graph_builder.py:420`).
    HeadwayAssertion { trip_id: i64, seq: i64 },
    /// `max_connectors_per_zone` above zero fails upstream under pandas 3.
    MaxConnectorsUnsupported,
    /// A stop with no zone within `distance_upper_bound`
    /// (nearest-neighbour connectors).
    NoZoneWithinBound(String),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::NoTimetable => {
                write!(f, "cannot build a transit graph without a timetable")
            }
            BuildError::BadZoneId(z) => write!(f, "zone ID {z} is not greater than 0"),
            BuildError::EmptyZone(z) => write!(f, "zone {z} has no geometry"),
            BuildError::NoShortName(p) => write!(f, "pattern {p} has no route short name"),
            BuildError::UnknownStop(s) => {
                write!(f, "route link uses stop '{s}', not in the stop table")
            }
            BuildError::BrokenPattern { line_id, seq } => write!(
                f,
                "line {line_id}: segment {seq} does not start where segment {} ends",
                seq - 1
            ),
            BuildError::HeadwayAssertion { trip_id, seq } => write!(
                f,
                "trip {trip_id}: stop times out of sequence at {seq} (upstream's headway assertion)"
            ),
            BuildError::MaxConnectorsUnsupported => write!(
                f,
                "max_connectors_per_zone fails in AequilibraE 1.7.2 with pandas 3 and is not supported"
            ),
            BuildError::NoZoneWithinBound(s) => {
                write!(f, "stop '{s}' has no zone within the distance upper bound")
            }
        }
    }
}

impl std::error::Error for BuildError {}

/// One line segment: two successive stops of a pattern
/// (`transit_graph_builder.py:239-301`).
#[derive(Clone, Debug, PartialEq)]
pub struct LineSegment {
    pub pattern_id: i64,
    pub seq: i64,
    pub from_stop: String,
    pub to_stop: String,
    /// Route short name, `_`, pattern ID.
    pub line_id: String,
    /// Mean travel time over the window, seconds.
    pub trav_time: f64,
    /// Pattern headway, seconds; NaN when none was found.
    pub headway: f64,
    /// 1 / headway, infinite when the headway is not positive.
    pub freq: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeType {
    /// Zone vertex used both ways (no centroid blocking).
    Od,
    Origin,
    Destination,
    Stop,
    Boarding,
    Alighting,
}

impl NodeType {
    pub fn as_str(self) -> &'static str {
        match self {
            NodeType::Od => "od",
            NodeType::Origin => "origin",
            NodeType::Destination => "destination",
            NodeType::Stop => "stop",
            NodeType::Boarding => "boarding",
            NodeType::Alighting => "alighting",
        }
    }
}

/// A graph vertex (`SF_VERTEX_COLS`).
#[derive(Clone, Debug, PartialEq)]
pub struct Vertex {
    pub node_id: i64,
    pub node_type: NodeType,
    /// Empty for zone vertices.
    pub stop_id: String,
    /// Empty except for boarding and alighting vertices.
    pub line_id: String,
    /// -1 except for boarding and alighting vertices.
    pub line_seg_idx: i64,
    /// -1 except for zone vertices.
    pub taz_id: i64,
    pub lon: f64,
    pub lat: f64,
}

/// A graph edge (`SF_EDGE_COLS`). Travel runs from `b_node` (tail) to
/// `a_node` (head), upstream's convention.
#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub link_id: i64,
    pub link_type: LinkType,
    pub line_id: String,
    pub stop_id: String,
    pub line_seg_idx: i64,
    pub b_node: i64,
    pub a_node: i64,
    pub trav_time: f64,
    pub freq: f64,
    pub o_line_id: String,
    pub d_line_id: String,
    pub direction: i8,
}

/// Zone to vertex table (`create_od_node_mapping`).
#[derive(Clone, Debug, PartialEq)]
pub struct OdNode {
    pub taz_id: i64,
    /// Origin vertex (the `od` vertex without centroid blocking).
    pub o_node_id: i64,
    /// Destination vertex (the `od` vertex without centroid blocking).
    pub d_node_id: i64,
}

/// The built graph.
#[derive(Clone, Debug, PartialEq)]
pub struct TransitGraphBuild {
    pub options: BuilderOptions,
    pub line_segments: Vec<LineSegment>,
    pub vertices: Vec<Vertex>,
    pub edges: Vec<Edge>,
    pub od_node_mapping: Vec<OdNode>,
}

impl TransitGraphBuild {
    /// Node IDs of the origin vertices (`od` without blocking), in vertex
    /// order: the centroids `to_transit_graph` prepares the graph with
    /// (`transit_graph_builder.py:1525-1533`).
    pub fn centroids(&self) -> Vec<i64> {
        let want = if self.options.blocking_centroid_flows {
            NodeType::Origin
        } else {
            NodeType::Od
        };
        self.vertices
            .iter()
            .filter(|v| v.node_type == want)
            .map(|v| v.node_id)
            .collect()
    }
}

/// `pd.merge(how="left")` row pairs: every left row in order, with each
/// matching right row in order, or `None`.
pub fn left_join<K: Hash + Eq>(left: &[K], right: &[K]) -> Vec<(usize, Option<usize>)> {
    let mut idx: HashMap<&K, Vec<usize>> = HashMap::new();
    for (j, k) in right.iter().enumerate() {
        idx.entry(k).or_default().push(j);
    }
    let mut out = Vec::with_capacity(left.len());
    for (i, k) in left.iter().enumerate() {
        match idx.get(k) {
            Some(js) => out.extend(js.iter().map(|&j| (i, Some(j)))),
            None => out.push((i, None)),
        }
    }
    out
}

/// `pd.merge(how="inner")` row pairs, left order first.
pub fn inner_join<K: Hash + Eq>(left: &[K], right: &[K]) -> Vec<(usize, usize)> {
    left_join(left, right)
        .into_iter()
        .filter_map(|(i, j)| j.map(|j| (i, j)))
        .collect()
}

/// Mean by pandas' `group_mean`: Kahan-compensated sum in row order.
pub fn kahan_mean(values: &[f64]) -> f64 {
    let (mut sum, mut comp, mut n) = (0.0f64, 0.0f64, 0usize);
    for &v in values {
        if v.is_nan() {
            continue;
        }
        n += 1;
        let y = v - comp;
        let t = sum + y;
        comp = t - sum - y;
        if comp.is_nan() {
            comp = 0.0;
        }
        sum = t;
    }
    if n == 0 { f64::NAN } else { sum / n as f64 }
}

/// Builds the graph. Construct with [`TransitGraphBuilder::new`], then call
/// [`TransitGraphBuilder::build`].
pub struct TransitGraphBuilder<'a> {
    tables: &'a PublicTransportTables,
    zones: &'a [ZoneInput],
    opts: BuilderOptions,
}

/// A zone's centroid, as upstream stores it (longitude, latitude after the
/// round trip through EPSG:3857).
#[derive(Clone, Copy, Debug)]
struct ZoneCentroid {
    zone_id: i64,
    lon: f64,
    lat: f64,
}

impl<'a> TransitGraphBuilder<'a> {
    pub fn new(
        tables: &'a PublicTransportTables,
        zones: &'a [ZoneInput],
        options: BuilderOptions,
    ) -> Self {
        TransitGraphBuilder {
            tables,
            zones,
            opts: options,
        }
    }

    /// `create_graph` (`transit_graph_builder.py:1180-1195`).
    pub fn build(&self) -> Result<TransitGraphBuild, BuildError> {
        let t = self.tables;
        if t.stops.is_empty()
            || t.routes.is_empty()
            || t.route_links.is_empty()
            || t.trips.is_empty()
            || t.trips_schedule.is_empty()
        {
            return Err(BuildError::NoTimetable);
        }
        if self.opts.max_connectors_per_zone > 0 {
            return Err(BuildError::MaxConnectorsUnsupported);
        }
        let segments = self.line_segments()?;
        let zones = self.zone_centroids()?;
        let vertices = self.vertices(&segments, &zones)?;
        let od = od_node_mapping(&vertices, self.opts.blocking_centroid_flows);
        let edges = self.edges(&segments, &vertices, &od)?;
        Ok(TransitGraphBuild {
            options: self.opts.clone(),
            line_segments: segments,
            vertices,
            edges,
            od_node_mapping: od,
        })
    }

    fn in_window(&self, s: &ScheduleRow) -> bool {
        s.departure >= self.opts.start && s.arrival <= self.opts.end
    }

    /// `_create_line_segments` (`transit_graph_builder.py:239-301`).
    fn line_segments(&self) -> Result<Vec<LineSegment>, BuildError> {
        let t = self.tables;
        let trip_pattern: HashMap<i64, i64> =
            t.trips.iter().map(|r| (r.trip_id, r.pattern_id)).collect();
        // route_links through the (pattern_id, transit_link) index.
        let mut links_of: HashMap<i64, Vec<&RouteLinkRow>> = HashMap::new();
        for rl in &t.route_links {
            links_of.entry(rl.pattern_id).or_default().push(rl);
        }
        for v in links_of.values_mut() {
            v.sort_by_key(|rl| rl.transit_link);
        }
        let mut done: HashSet<i64> = HashSet::new();
        let mut seen: HashSet<(i64, i64, &str, &str)> = HashSet::new();
        let mut rows: Vec<&RouteLinkRow> = Vec::new();
        for s in &t.trips_schedule {
            if !self.in_window(s) {
                continue;
            }
            let Some(&p) = trip_pattern.get(&s.trip_id) else {
                continue;
            };
            if !done.insert(p) {
                continue; // every later row of this pattern repeats the same links
            }
            for rl in links_of.get(&p).map(Vec::as_slice).unwrap_or(&[]) {
                if seen.insert((p, rl.seq, rl.from_stop.as_str(), rl.to_stop.as_str())) {
                    rows.push(rl);
                }
            }
        }

        // line_id = shortname + "_" + pattern_id (`transit_graph_builder.py:279-283`).
        let route_keys: Vec<i64> = t.routes.iter().map(|r| r.pattern_id).collect();
        let row_keys: Vec<i64> = rows.iter().map(|r| r.pattern_id).collect();
        let mut segments = Vec::new();
        for (i, j) in left_join(&row_keys, &route_keys) {
            let rl = rows[i];
            let short = j
                .and_then(|j| t.routes[j].shortname.as_ref())
                .ok_or(BuildError::NoShortName(rl.pattern_id))?;
            segments.push(LineSegment {
                pattern_id: rl.pattern_id,
                seq: rl.seq,
                from_stop: rl.from_stop.clone(),
                to_stop: rl.to_stop.clone(),
                line_id: format!("{short}_{}", rl.pattern_id),
                trav_time: f64::NAN,
                headway: f64::NAN,
                freq: f64::INFINITY,
            });
        }

        // Mean segment travel time in the window, then over the whole day,
        // then the window length (`transit_graph_builder.py:350-365`).
        let tt = self.segment_travel_times(true, &trip_pattern);
        let tt_full = self.segment_travel_times(false, &trip_pattern);
        let span = (self.opts.end - self.opts.start) as f64;
        for s in &mut segments {
            let key = (s.pattern_id, s.seq);
            let a = tt.get(&key).copied().unwrap_or(f64::NAN);
            let b = tt_full.get(&key).copied().unwrap_or(f64::NAN);
            s.trav_time = if !a.is_nan() {
                a
            } else if !b.is_nan() {
                b
            } else {
                span
            };
        }

        let headways = self.pattern_headways(&trip_pattern)?;
        for s in &mut segments {
            s.headway = headways.get(&s.pattern_id).copied().unwrap_or(f64::NAN);
            if s.headway > 0.0 {
                s.freq = 1.0 / s.headway;
            }
        }
        Ok(segments)
    }

    /// `_compute_segment_travel_time` (`transit_graph_builder.py:303-348`):
    /// mean of arrival less the previous stop's departure, by pattern and
    /// segment.
    fn segment_travel_times(
        &self,
        time_filter: bool,
        trip_pattern: &HashMap<i64, i64>,
    ) -> HashMap<(i64, i64), f64> {
        let mut rows: Vec<(i64, i64, i64, i64, i64)> = self
            .tables
            .trips_schedule
            .iter()
            .filter(|s| !time_filter || self.in_window(s))
            .filter_map(|s| {
                trip_pattern
                    .get(&s.trip_id)
                    .map(|&p| (p, s.trip_id, s.seq, s.arrival, s.departure))
            })
            .collect();
        rows.sort_by_key(|r| (r.0, r.1, r.2));
        let mut groups: Vec<((i64, i64), Vec<f64>)> = Vec::new();
        let mut where_: HashMap<(i64, i64), usize> = HashMap::new();
        for w in rows.windows(2) {
            let (prev, cur) = (w[0], w[1]);
            if prev.0 != cur.0 || prev.1 != cur.1 || cur.2 <= 0 {
                continue;
            }
            let tt = cur.3 as f64 - prev.4 as f64;
            let key = (cur.0, cur.2 - 1);
            let g = *where_.entry(key).or_insert_with(|| {
                groups.push((key, Vec::new()));
                groups.len() - 1
            });
            groups[g].1.push(tt);
        }
        groups
            .into_iter()
            .map(|(k, v)| (k, kahan_mean(&v)))
            .collect()
    }

    /// `_add_mean_headway_to_segments` (`transit_graph_builder.py:367-450`).
    fn pattern_headways(
        &self,
        trip_pattern: &HashMap<i64, i64>,
    ) -> Result<HashMap<i64, f64>, BuildError> {
        // (pattern, seq, trip, arrival)
        let mut mh: Vec<(i64, i64, i64, i64)> = self
            .tables
            .trips_schedule
            .iter()
            .filter(|s| self.in_window(s))
            .filter_map(|s| {
                trip_pattern
                    .get(&s.trip_id)
                    .map(|&p| (p, s.seq, s.trip_id, s.arrival))
            })
            .collect();
        mh.sort();
        let n = mh.len();
        let mut headway: Vec<f64> = (0..n)
            .map(|i| {
                if i == 0 {
                    f64::NAN
                } else {
                    mh[i].3 as f64 - mh[i - 1].3 as f64
                }
            })
            .collect();
        let mut count: HashMap<(i64, i64), usize> = HashMap::new();
        for r in &mh {
            *count.entry((r.0, r.1)).or_default() += 1;
        }
        // The trip index loop, with upstream's `pattern_id = row.seq`.
        let (mut trip_last, mut seq_last, mut pid_last) = (-1i64, -1i64, -1i64);
        let mut trip_idx = 0usize;
        let mut idx = vec![0usize; n];
        for (i, r) in mh.iter().enumerate() {
            let (seq, trip) = (r.1, r.2);
            let pid = seq;
            if !((trip != trip_last) | (seq == seq_last + 1)) {
                return Err(BuildError::HeadwayAssertion { trip_id: trip, seq });
            }
            if seq != seq_last {
                trip_idx = 0;
            }
            if pid != pid_last {
                trip_idx = 0;
            }
            trip_last = trip;
            seq_last = seq;
            pid_last = pid;
            idx[i] = trip_idx;
            trip_idx += 1;
        }
        let largest = (self.opts.end - self.opts.start) as f64;
        for i in 0..n {
            let c = count[&(mh[i].0, mh[i].1)];
            if c == 1 {
                headway[i] = largest;
            } else if idx[i] == 0 {
                headway[i] = f64::NAN;
            }
        }
        // bfill
        let mut next = f64::NAN;
        for h in headway.iter_mut().rev() {
            if h.is_nan() {
                *h = next;
            } else {
                next = *h;
            }
        }
        // Smallest headway of each pattern, NaN skipped.
        let mut out: HashMap<i64, f64> = HashMap::new();
        for (i, r) in mh.iter().enumerate() {
            let e = out.entry(r.0).or_insert(f64::NAN);
            let h = headway[i];
            if !h.is_nan() && (e.is_nan() || h < *e) {
                *e = h;
            }
        }
        Ok(out)
    }

    /// Zone centroids as `add_zones` stores them (`transit_graph_builder.py:195-237`):
    /// polygons projected to EPSG:3857, centroid there, back to EPSG:4326.
    fn zone_centroids(&self) -> Result<Vec<ZoneCentroid>, BuildError> {
        self.zones
            .iter()
            .map(|z| {
                if z.zone_id <= 0 {
                    return Err(BuildError::BadZoneId(z.zone_id));
                }
                let projected: Vec<Vec<Vec<Xy>>> = z
                    .polygons
                    .iter()
                    .map(|poly| {
                        poly.iter()
                            .map(|ring| {
                                ring.iter()
                                    .map(|&(lon, lat)| to_web_mercator(lon, lat))
                                    .collect()
                            })
                            .collect()
                    })
                    .collect();
                let c = centroid(&projected).ok_or(BuildError::EmptyZone(z.zone_id))?;
                let (lon, lat) = from_web_mercator(c);
                Ok(ZoneCentroid {
                    zone_id: z.zone_id,
                    lon,
                    lat,
                })
            })
            .collect()
    }

    /// `_create_vertices` (`transit_graph_builder.py:542-589`).
    fn vertices(
        &self,
        segments: &[LineSegment],
        zones: &[ZoneCentroid],
    ) -> Result<Vec<Vertex>, BuildError> {
        let used: HashSet<&str> = segments
            .iter()
            .flat_map(|s| [s.from_stop.as_str(), s.to_stop.as_str()])
            .collect();
        let stops: Vec<&StopRow> = self
            .tables
            .stops
            .iter()
            .filter(|s| used.contains(s.stop_id.as_str()))
            .collect();
        let stop_keys: Vec<&str> = stops.iter().map(|s| s.stop_id.as_str()).collect();

        let mut od: Vec<Vertex> = Vec::new();
        let zone_vertex = |z: &ZoneCentroid, node_type| Vertex {
            node_id: 0,
            node_type,
            stop_id: String::new(),
            line_id: String::new(),
            line_seg_idx: -1,
            taz_id: z.zone_id,
            lon: z.lon,
            lat: z.lat,
        };
        if self.opts.blocking_centroid_flows {
            od.extend(zones.iter().map(|z| zone_vertex(z, NodeType::Origin)));
            od.extend(zones.iter().map(|z| zone_vertex(z, NodeType::Destination)));
        } else {
            od.extend(zones.iter().map(|z| zone_vertex(z, NodeType::Od)));
        }
        let mut out = od;
        for s in &stops {
            out.push(Vertex {
                node_id: 0,
                node_type: NodeType::Stop,
                stop_id: s.stop_id.clone(),
                line_id: String::new(),
                line_seg_idx: -1,
                taz_id: -1,
                lon: s.lon,
                lat: s.lat,
            });
        }
        for (node_type, from) in [(NodeType::Boarding, true), (NodeType::Alighting, false)] {
            let keys: Vec<&str> = segments
                .iter()
                .map(|s| {
                    if from {
                        s.from_stop.as_str()
                    } else {
                        s.to_stop.as_str()
                    }
                })
                .collect();
            for (i, j) in left_join(&keys, &stop_keys) {
                let (lon, lat) = j.map_or((f64::NAN, f64::NAN), |j| (stops[j].lon, stops[j].lat));
                out.push(Vertex {
                    node_id: 0,
                    node_type,
                    stop_id: keys[i].to_string(),
                    line_id: segments[i].line_id.clone(),
                    line_seg_idx: segments[i].seq,
                    taz_id: -1,
                    lon,
                    lat,
                });
            }
        }
        // Origin (or od) vertices take their zone ID; the rest follow on from
        // the largest zone ID (`transit_graph_builder.py:575-582`).
        let n_o = zones.len();
        let next = zones.iter().map(|z| z.zone_id).max().unwrap_or(0) + 1;
        for (k, v) in out.iter_mut().enumerate() {
            v.node_id = if k < n_o {
                v.taz_id
            } else {
                next + (k - n_o) as i64
            };
        }
        Ok(out)
    }

    /// `_create_edges` (`transit_graph_builder.py:1110-1178`).
    fn edges(
        &self,
        segments: &[LineSegment],
        vertices: &[Vertex],
        od: &[OdNode],
    ) -> Result<Vec<Edge>, BuildError> {
        let o = &self.opts;
        let of_type = |t: NodeType| -> Vec<&Vertex> {
            vertices.iter().filter(|v| v.node_type == t).collect()
        };
        let stop_v = of_type(NodeType::Stop);
        let board_v = of_type(NodeType::Boarding);
        let alight_v = of_type(NodeType::Alighting);
        let stop_keys: Vec<&str> = stop_v.iter().map(|v| v.stop_id.as_str()).collect();
        let line_seg = |vs: &[&Vertex]| -> Vec<(String, i64)> {
            vs.iter()
                .map(|v| (v.line_id.clone(), v.line_seg_idx))
                .collect()
        };
        let board_ls = line_seg(&board_v);
        let alight_ls = line_seg(&alight_v);
        let seg_ls: Vec<(String, i64)> = segments
            .iter()
            .map(|s| (s.line_id.clone(), s.seq))
            .collect();
        let blank = |link_type, b_node, a_node, trav_time, freq| Edge {
            link_id: 0,
            link_type,
            line_id: String::new(),
            stop_id: String::new(),
            line_seg_idx: -1,
            b_node,
            a_node,
            trav_time,
            freq,
            o_line_id: String::new(),
            d_line_id: String::new(),
            direction: 1,
        };

        // On-board (`transit_graph_builder.py:591-622`).
        let mut on_board = Vec::new();
        for (i, jb) in left_join(&seg_ls, &board_ls) {
            let s = &segments[i];
            let key = [seg_ls[i].clone()];
            for (_, ja) in left_join(&key, &alight_ls) {
                let (b, a) = match (jb, ja) {
                    (Some(b), Some(a)) => (board_v[b].node_id, alight_v[a].node_id),
                    _ => return Err(BuildError::UnknownStop(s.from_stop.clone())),
                };
                let mut e = blank(LinkType::OnBoard, b, a, s.trav_time, f64::INFINITY);
                e.line_id = s.line_id.clone();
                e.line_seg_idx = s.seq;
                on_board.push(e);
            }
        }

        // Boarding (`transit_graph_builder.py:624-656`).
        let wtf_inv = 1.0 / o.wait_time_factor;
        let from_keys: Vec<&str> = segments.iter().map(|s| s.from_stop.as_str()).collect();
        let mut boarding = Vec::new();
        for (i, js) in left_join(&from_keys, &stop_keys) {
            let s = &segments[i];
            let key = [seg_ls[i].clone()];
            for (_, jb) in left_join(&key, &board_ls) {
                let (b, a) = match (js, jb) {
                    (Some(js), Some(jb)) => (stop_v[js].node_id, board_v[jb].node_id),
                    _ => return Err(BuildError::UnknownStop(s.from_stop.clone())),
                };
                let mut e = blank(
                    LinkType::Boarding,
                    b,
                    a,
                    0.5 * o.uniform_dwell_time + o.a_tiny_time_duration,
                    s.freq * wtf_inv,
                );
                e.line_id = s.line_id.clone();
                e.stop_id = s.from_stop.clone();
                e.line_seg_idx = s.seq;
                boarding.push(e);
            }
        }

        // Alighting (`transit_graph_builder.py:658-690`).
        let to_keys: Vec<&str> = segments.iter().map(|s| s.to_stop.as_str()).collect();
        let mut alighting = Vec::new();
        for (i, ja) in left_join(&seg_ls, &alight_ls) {
            let s = &segments[i];
            let key = [to_keys[i]];
            for (_, js) in left_join(&key, &stop_keys) {
                let (b, a) = match (ja, js) {
                    (Some(ja), Some(js)) => (alight_v[ja].node_id, stop_v[js].node_id),
                    _ => return Err(BuildError::UnknownStop(s.to_stop.clone())),
                };
                let mut e = blank(
                    LinkType::Alighting,
                    b,
                    a,
                    0.5 * o.uniform_dwell_time + o.alighting_penalty + o.a_tiny_time_duration,
                    f64::INFINITY,
                );
                e.line_id = s.line_id.clone();
                e.stop_id = s.to_stop.clone();
                e.line_seg_idx = s.seq;
                alighting.push(e);
            }
        }

        // Dwell (`transit_graph_builder.py:692-737`).
        let board_lsi: Vec<(&str, &str, i64)> = board_v
            .iter()
            .map(|v| (v.line_id.as_str(), v.stop_id.as_str(), v.line_seg_idx))
            .collect();
        let alight_lsi: Vec<(&str, &str, i64)> = alight_v
            .iter()
            .map(|v| (v.line_id.as_str(), v.stop_id.as_str(), v.line_seg_idx))
            .collect();
        let dwell_src: Vec<&LineSegment> = segments.iter().filter(|s| s.seq != 0).collect();
        let dwell_keys: Vec<(&str, &str, i64)> = dwell_src
            .iter()
            .map(|s| (s.line_id.as_str(), s.from_stop.as_str(), s.seq))
            .collect();
        let mut dwell = Vec::new();
        for (i, jb) in left_join(&dwell_keys, &board_lsi) {
            let s = dwell_src[i];
            let prev = [(s.line_id.as_str(), s.from_stop.as_str(), s.seq - 1)];
            for (_, ja) in left_join(&prev, &alight_lsi) {
                let (b, a) = match (ja, jb) {
                    (Some(ja), Some(jb)) => (alight_v[ja].node_id, board_v[jb].node_id),
                    _ => {
                        return Err(BuildError::BrokenPattern {
                            line_id: s.line_id.clone(),
                            seq: s.seq,
                        });
                    }
                };
                let mut e = blank(LinkType::Dwell, b, a, o.uniform_dwell_time, f64::INFINITY);
                e.line_id = s.line_id.clone();
                e.stop_id = s.from_stop.clone();
                dwell.push(e);
            }
        }

        let connectors = self.connectors(vertices, od)?;

        let inner = if o.with_inner_stop_transfers {
            inner_transfers(segments, &board_v, &alight_v, o)
        } else {
            Vec::new()
        };
        let outer = if o.with_outer_stop_transfers {
            self.outer_transfers(segments, &board_v, &alight_v)
        } else {
            Vec::new()
        };
        let walking = if o.with_walking_edges {
            self.walking_edges(&stop_v)
        } else {
            Vec::new()
        };

        let mut edges: Vec<Edge> = Vec::new();
        for part in [
            on_board, boarding, alighting, dwell, connectors, inner, outer, walking,
        ] {
            edges.extend(part);
        }
        for (k, e) in edges.iter_mut().enumerate() {
            e.link_id = k as i64 + 1;
        }
        Ok(edges)
    }

    /// `_create_connector_edges` (`transit_graph_builder.py:739-919`).
    fn connectors(&self, vertices: &[Vertex], od: &[OdNode]) -> Result<Vec<Edge>, BuildError> {
        let o = &self.opts;
        let zone_type = if o.blocking_centroid_flows {
            NodeType::Origin
        } else {
            NodeType::Od
        };
        let od_v: Vec<&Vertex> = vertices
            .iter()
            .filter(|v| v.node_type == zone_type)
            .collect();
        let od_xy: Vec<Xy> = od_v.iter().map(|v| to_web_mercator(v.lon, v.lat)).collect();
        let stop_v: Vec<&Vertex> = vertices
            .iter()
            .filter(|v| v.node_type == NodeType::Stop)
            .collect();
        let stop_xy: Vec<Xy> = stop_v
            .iter()
            .map(|v| to_web_mercator(v.lon, v.lat))
            .collect();

        // (stop vertex, zone vertex, time, stop ID or empty)
        let mut access: Vec<(i64, i64, f64, String)> = Vec::new();
        match o.connector_method {
            ConnectorMethod::NearestNeighbour => {
                for (k, &q) in stop_xy.iter().enumerate() {
                    let (i, d) = nearest(&od_xy, q, o.distance_upper_bound)
                        .ok_or_else(|| BuildError::NoZoneWithinBound(stop_v[k].stop_id.clone()))?;
                    access.push((
                        stop_v[k].node_id,
                        od_v[i].node_id,
                        d / o.walking_speed,
                        stop_v[k].stop_id.clone(),
                    ));
                }
            }
            ConnectorMethod::OverlappingRegions => {
                let radius = second_nearest_distances(&od_xy, o.distance_upper_bound);
                for (i, &c) in od_xy.iter().enumerate() {
                    for k in within(&stop_xy, c, radius[i]) {
                        // minkowski_distance(od, stop) (`transit_graph_builder.py:850`).
                        let d = dist(stop_xy[k], c);
                        access.push((
                            stop_v[k].node_id,
                            od_v[i].node_id,
                            d / o.walking_speed,
                            String::new(),
                        ));
                    }
                }
            }
        }
        let d_of: HashMap<i64, i64> = od.iter().map(|m| (m.o_node_id, m.d_node_id)).collect();
        let mut out = Vec::with_capacity(2 * access.len());
        for (stop, zone, t, sid) in &access {
            out.push(Edge {
                link_id: 0,
                link_type: LinkType::AccessConnector,
                line_id: String::new(),
                stop_id: sid.clone(),
                line_seg_idx: -1,
                b_node: *zone,
                a_node: *stop,
                trav_time: t * o.access_time_factor,
                freq: f64::INFINITY,
                o_line_id: String::new(),
                d_line_id: String::new(),
                direction: 1,
            });
        }
        for (stop, zone, t, sid) in &access {
            let head = if o.blocking_centroid_flows {
                d_of[zone]
            } else {
                *zone
            };
            out.push(Edge {
                link_id: 0,
                link_type: LinkType::EgressConnector,
                line_id: String::new(),
                stop_id: sid.clone(),
                line_seg_idx: -1,
                b_node: *stop,
                a_node: head,
                trav_time: t * o.egress_time_factor,
                freq: f64::INFINITY,
                o_line_id: String::new(),
                d_line_id: String::new(),
                direction: 1,
            });
        }
        Ok(out)
    }

    /// Stops with a parent station, in rowid order, kept only for stations
    /// of two or more stops (`transit_graph_builder.py:971-983,1048-1066`).
    fn station_stops(&self) -> Vec<(&str, &str)> {
        let stops: Vec<(&str, &str)> = self
            .tables
            .stops
            .iter()
            .filter(|s| !s.parent_station.is_empty())
            .map(|s| (s.stop_id.as_str(), s.parent_station.as_str()))
            .collect();
        let mut seen = HashSet::new();
        let unique: Vec<(&str, &str)> = stops.into_iter().filter(|p| seen.insert(*p)).collect();
        let mut count: HashMap<&str, usize> = HashMap::new();
        for (_, p) in &unique {
            *count.entry(p).or_default() += 1;
        }
        unique.into_iter().filter(|(_, p)| count[p] > 1).collect()
    }

    /// `_create_outer_stop_transfer_edges` (`transit_graph_builder.py:965-1043`).
    fn outer_transfers(
        &self,
        segments: &[LineSegment],
        board_v: &[&Vertex],
        alight_v: &[&Vertex],
    ) -> Vec<Edge> {
        let o = &self.opts;
        let stations = self.station_stops();
        let st_keys: Vec<&str> = stations.iter().map(|s| s.0).collect();
        // (vertex, parent station)
        let with_station = |vs: &[&Vertex]| -> Vec<(usize, usize)> {
            let keys: Vec<&str> = vs.iter().map(|v| v.stop_id.as_str()).collect();
            inner_join(&keys, &st_keys)
        };
        let al = with_station(alight_v);
        let bo = with_station(board_v);
        let al_p: Vec<&str> = al.iter().map(|&(_, j)| stations[j].1).collect();
        let bo_p: Vec<&str> = bo.iter().map(|&(_, j)| stations[j].1).collect();
        let seg_keys: Vec<(&str, &str)> = segments
            .iter()
            .map(|s| (s.from_stop.as_str(), s.line_id.as_str()))
            .collect();
        let mut rows: Vec<Edge> = Vec::new();
        for (x, y) in inner_join(&al_p, &bo_p) {
            let a = alight_v[al[x].0];
            let b = board_v[bo[y].0];
            if a.stop_id == b.stop_id || a.line_id == b.line_id {
                continue;
            }
            let key = [(b.stop_id.as_str(), b.line_id.as_str())];
            for (_, j) in left_join(&key, &seg_keys) {
                let freq = j.map_or(f64::NAN, |j| segments[j].freq) * (1.0 / o.wait_time_factor);
                let d = haversine(a.lon, a.lat, b.lon, b.lat);
                let mut t = d / o.walking_speed;
                t *= o.walk_time_factor;
                t += o.alighting_penalty;
                rows.push(Edge {
                    link_id: 0,
                    link_type: LinkType::OuterTransfer,
                    line_id: String::new(),
                    stop_id: String::new(),
                    line_seg_idx: -1,
                    b_node: a.node_id,
                    a_node: b.node_id,
                    trav_time: t,
                    freq,
                    o_line_id: a.line_id.clone(),
                    d_line_id: b.line_id.clone(),
                    direction: 1,
                });
            }
        }
        dedup(rows)
    }

    /// `_create_walking_edges` (`transit_graph_builder.py:1045-1108`).
    fn walking_edges(&self, stop_v: &[&Vertex]) -> Vec<Edge> {
        let o = &self.opts;
        if self
            .tables
            .stops
            .iter()
            .all(|s| s.parent_station.is_empty())
        {
            return Vec::new();
        }
        let stations = self.station_stops();
        let st_keys: Vec<&str> = stations.iter().map(|s| s.0).collect();
        let keys: Vec<&str> = stop_v.iter().map(|v| v.stop_id.as_str()).collect();
        let pairs = inner_join(&keys, &st_keys);
        let parent: Vec<&str> = pairs.iter().map(|&(_, j)| stations[j].1).collect();
        let mut out = Vec::new();
        for (x, y) in inner_join(&parent, &parent) {
            let a = stop_v[pairs[x].0];
            let b = stop_v[pairs[y].0];
            if a.stop_id == b.stop_id {
                continue;
            }
            let d = haversine(a.lon, a.lat, b.lon, b.lat);
            let mut t = d / o.walking_speed;
            t *= o.walk_time_factor;
            if t < o.a_tiny_time_duration {
                t = o.a_tiny_time_duration;
            }
            out.push(Edge {
                link_id: 0,
                link_type: LinkType::Walking,
                line_id: String::new(),
                stop_id: String::new(),
                line_seg_idx: -1,
                b_node: a.node_id,
                a_node: b.node_id,
                trav_time: t,
                freq: f64::INFINITY,
                o_line_id: String::new(),
                d_line_id: String::new(),
                direction: 1,
            });
        }
        out
    }
}

/// `_create_inner_stop_transfer_edges` (`transit_graph_builder.py:921-963`).
fn inner_transfers(
    segments: &[LineSegment],
    board_v: &[&Vertex],
    alight_v: &[&Vertex],
    o: &BuilderOptions,
) -> Vec<Edge> {
    let a_keys: Vec<&str> = alight_v.iter().map(|v| v.stop_id.as_str()).collect();
    let b_keys: Vec<&str> = board_v.iter().map(|v| v.stop_id.as_str()).collect();
    let seg_keys: Vec<(&str, &str)> = segments
        .iter()
        .map(|s| (s.from_stop.as_str(), s.line_id.as_str()))
        .collect();
    let mut rows = Vec::new();
    for (x, y) in inner_join(&a_keys, &b_keys) {
        let (a, b) = (alight_v[x], board_v[y]);
        if a.line_id == b.line_id {
            continue;
        }
        let key = [(a.stop_id.as_str(), b.line_id.as_str())];
        for (_, j) in left_join(&key, &seg_keys) {
            let freq = j.map_or(f64::NAN, |j| segments[j].freq) * (1.0 / o.wait_time_factor);
            rows.push(Edge {
                link_id: 0,
                link_type: LinkType::InnerTransfer,
                line_id: String::new(),
                stop_id: a.stop_id.clone(),
                line_seg_idx: -1,
                b_node: a.node_id,
                a_node: b.node_id,
                trav_time: o.uniform_dwell_time + o.alighting_penalty,
                freq,
                o_line_id: a.line_id.clone(),
                d_line_id: b.line_id.clone(),
                direction: 1,
            });
        }
    }
    dedup(rows)
}

/// `drop_duplicates()`: first occurrence of each row kept, NaN equal to NaN.
fn dedup(rows: Vec<Edge>) -> Vec<Edge> {
    let bits = |x: f64| if x.is_nan() { u64::MAX } else { x.to_bits() };
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter(|e| {
            seen.insert((
                e.link_type,
                e.stop_id.clone(),
                e.line_seg_idx,
                e.b_node,
                e.a_node,
                bits(e.trav_time),
                bits(e.freq),
                e.o_line_id.clone(),
                e.d_line_id.clone(),
            ))
        })
        .collect()
}

/// `create_od_node_mapping` (`transit_graph_builder.py:520-540`).
fn od_node_mapping(vertices: &[Vertex], blocking: bool) -> Vec<OdNode> {
    if blocking {
        let origins: Vec<&Vertex> = vertices
            .iter()
            .filter(|v| v.node_type == NodeType::Origin)
            .collect();
        let dests: Vec<&Vertex> = vertices
            .iter()
            .filter(|v| v.node_type == NodeType::Destination)
            .collect();
        let ok: Vec<i64> = origins.iter().map(|v| v.taz_id).collect();
        let dk: Vec<i64> = dests.iter().map(|v| v.taz_id).collect();
        left_join(&ok, &dk)
            .into_iter()
            .map(|(i, j)| OdNode {
                taz_id: origins[i].taz_id,
                o_node_id: origins[i].node_id,
                d_node_id: j.map_or(-1, |j| dests[j].node_id),
            })
            .collect()
    } else {
        vertices
            .iter()
            .filter(|v| v.node_type == NodeType::Od)
            .map(|v| OdNode {
                taz_id: v.taz_id,
                o_node_id: v.node_id,
                d_node_id: v.node_id,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_follow_pandas_order() {
        let l = [2, 1, 2, 3, 1];
        let r = [1, 2, 1, 2, 9];
        let lj = left_join(&l, &r);
        let expect: Vec<(usize, Option<usize>)> = vec![
            (0, Some(1)),
            (0, Some(3)),
            (1, Some(0)),
            (1, Some(2)),
            (2, Some(1)),
            (2, Some(3)),
            (3, None),
            (4, Some(0)),
            (4, Some(2)),
        ];
        assert_eq!(lj, expect);
        assert_eq!(inner_join(&l, &r).len(), 8);
    }

    #[test]
    fn kahan_mean_of_integers_is_exact() {
        assert_eq!(kahan_mean(&[90.0, 120.0, 150.0]), 120.0);
        assert!(kahan_mean(&[f64::NAN]).is_nan());
        assert_eq!(kahan_mean(&[1.0, f64::NAN, 3.0]), 2.0);
    }

    fn tiny_tables() -> PublicTransportTables {
        let stop = |id: &str, lon: f64| StopRow {
            stop_id: id.to_string(),
            parent_station: String::new(),
            lon,
            lat: -30.0,
        };
        let mut sched = Vec::new();
        // Trips 1 and 2 on pattern 10 (A, B, C), 600 s apart; trip 3 alone on pattern 20.
        for (trip, t0) in [(1, 1000), (2, 1600)] {
            for (seq, dt) in [(0, 0), (1, 100), (2, 220)] {
                sched.push(ScheduleRow {
                    trip_id: trip,
                    seq,
                    arrival: t0 + dt,
                    departure: t0 + dt,
                });
            }
        }
        for (seq, dt) in [(0, 0), (1, 300)] {
            sched.push(ScheduleRow {
                trip_id: 3,
                seq,
                arrival: 5000 + dt,
                departure: 5000 + dt,
            });
        }
        let link = |p, tl, seq, a: &str, b: &str| RouteLinkRow {
            pattern_id: p,
            transit_link: tl,
            seq,
            from_stop: a.to_string(),
            to_stop: b.to_string(),
        };
        PublicTransportTables {
            stops: vec![stop("A", -71.0), stop("B", -71.01), stop("C", -71.02)],
            routes: vec![
                RouteRow {
                    pattern_id: 10,
                    shortname: Some("R".into()),
                },
                RouteRow {
                    pattern_id: 20,
                    shortname: Some("S".into()),
                },
            ],
            route_links: vec![
                link(10, 2, 1, "B", "C"),
                link(10, 1, 0, "A", "B"),
                link(20, 3, 0, "C", "A"),
            ],
            trips: vec![
                TripRow {
                    trip_id: 1,
                    pattern_id: 10,
                },
                TripRow {
                    trip_id: 2,
                    pattern_id: 10,
                },
                TripRow {
                    trip_id: 3,
                    pattern_id: 20,
                },
            ],
            trips_schedule: sched,
        }
    }

    fn square_zone(id: i64, lon: f64) -> ZoneInput {
        let (x0, x1, y0, y1) = (lon - 0.002, lon + 0.002, -30.002, -29.998);
        ZoneInput {
            zone_id: id,
            polygons: vec![vec![vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]]],
        }
    }

    #[test]
    fn tiny_network_segments_vertices_and_edges() {
        let t = tiny_tables();
        let zones = [square_zone(1, -71.0), square_zone(2, -71.02)];
        let opts = BuilderOptions::for_period(0, 86400, 0);
        let g = TransitGraphBuilder::new(&t, &zones, opts).build().unwrap();
        // Pattern 10 first (its stop time comes first), links in transit_link order.
        let ids: Vec<(&str, i64)> = g
            .line_segments
            .iter()
            .map(|s| (s.line_id.as_str(), s.seq))
            .collect();
        assert_eq!(ids, vec![("R_10", 0), ("R_10", 1), ("S_20", 0)]);
        assert_eq!(g.line_segments[0].trav_time, 100.0);
        assert_eq!(g.line_segments[1].trav_time, 120.0);
        assert_eq!(g.line_segments[0].headway, 600.0);
        // One trip: the headway is the window length.
        assert_eq!(g.line_segments[2].headway, 86400.0);
        // Origins 1 and 2 keep the zone IDs; the rest number on from 3.
        assert_eq!(g.vertices[0].node_id, 1);
        assert_eq!(g.vertices[2].node_id, 3);
        assert_eq!(g.vertices[2].node_type, NodeType::Destination);
        let count = |t: LinkType| g.edges.iter().filter(|e| e.link_type == t).count();
        assert_eq!(count(LinkType::OnBoard), 3);
        assert_eq!(count(LinkType::Dwell), 1);
        assert_eq!(count(LinkType::AccessConnector), 3);
        assert_eq!(count(LinkType::EgressConnector), 3);
        assert_eq!(g.edges.last().unwrap().link_id, g.edges.len() as i64);
        // Egress connectors end at destination vertices under centroid blocking.
        let dest_ids: HashSet<i64> = g.od_node_mapping.iter().map(|m| m.d_node_id).collect();
        assert!(
            g.edges
                .iter()
                .filter(|e| e.link_type == LinkType::EgressConnector)
                .all(|e| dest_ids.contains(&e.a_node))
        );
    }

    #[test]
    fn headway_rules_follow_upstream() {
        let mut t = tiny_tables();
        // A third trip on pattern 10 with a lower ID than trip 2's gap
        // implies, out of time order: trip 0 at 1300.
        t.trips.push(TripRow {
            trip_id: 0,
            pattern_id: 10,
        });
        for (seq, dt) in [(0, 0), (1, 100), (2, 220)] {
            t.trips_schedule.push(ScheduleRow {
                trip_id: 0,
                seq,
                arrival: 1300 + dt,
                departure: 1300 + dt,
            });
        }
        let zones = [square_zone(1, -71.0)];
        let g = TransitGraphBuilder::new(&t, &zones, BuilderOptions::for_period(0, 86400, 0))
            .build()
            .unwrap();
        // In trip ID order 0, 1, 2 the arrivals are 1300, 1000, 1600: gaps
        // -300 and 600, so the smallest is negative and the line never waits.
        assert_eq!(g.line_segments[0].headway, -300.0);
        assert_eq!(g.line_segments[0].freq, f64::INFINITY);
    }

    #[test]
    fn upstream_failures_are_errors() {
        let t = tiny_tables();
        let zones = [square_zone(1, -71.0)];
        let mut o = BuilderOptions::for_period(0, 86400, 0);
        o.max_connectors_per_zone = 2;
        assert_eq!(
            TransitGraphBuilder::new(&t, &zones, o).build(),
            Err(BuildError::MaxConnectorsUnsupported)
        );
        let mut t2 = t.clone();
        t2.routes[0].shortname = None;
        assert_eq!(
            TransitGraphBuilder::new(&t2, &zones, BuilderOptions::for_period(0, 86400, 0)).build(),
            Err(BuildError::NoShortName(10))
        );
        let mut o = BuilderOptions::for_period(0, 86400, 0);
        o.distance_upper_bound = 1.0;
        assert!(matches!(
            TransitGraphBuilder::new(&t, &zones, o).build(),
            Err(BuildError::NoZoneWithinBound(_))
        ));
        let bad = [ZoneInput {
            zone_id: 0,
            polygons: vec![],
        }];
        assert_eq!(
            TransitGraphBuilder::new(&t, &bad, BuilderOptions::for_period(0, 86400, 0)).build(),
            Err(BuildError::BadZoneId(0))
        );
    }
}

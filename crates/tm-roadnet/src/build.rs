//! Builds the car, walk, and bicycle networks from OpenStreetMap ways.
//!
//! Steps, in order:
//!
//! 1. **Split.** Every way with a `highway` tag is cut into segments at each
//!    node another way also uses (an intersection), at its ends, and at any
//!    node that blocks a mode (a bollard, a fence). Segments with neither end
//!    in the buffered region `tm-data` extracted are dropped, so a long way
//!    that leaves the region is kept only up to its first intersection
//!    outside.
//! 2. **Classify.** Each mode keeps the segments it may use
//!    ([`crate::tags`]) and, for cars, gets speeds, lanes, capacities, and
//!    volume-delay parameters ([`crate::defaults`]).
//! 3. **Merge.** Chains of segments joined at nodes where nothing else
//!    meets are merged into one link when their attributes match, keeping the
//!    geometry and the list of OpenStreetMap way IDs. (`tm-net` does not
//!    contract such chains; see decision 29.)
//! 4. **Clean.** Only the largest strongly connected part of each mode's
//!    network is kept: every node in it can reach every other. What was
//!    dropped is reported by class.
//! 5. **Prune.** Dead-end spurs outside the counties are removed: with no
//!    zone outside the counties, no trip can use them. Roads outside the
//!    counties that connect two parts of the region (inside the 5 km buffer
//!    `tm-data` extracts by default) stay, so a path may leave the county and
//!    return, as drivers do. Links outside are flagged `inside_region =
//!    false` so summaries can leave them out. Before pruning, the build finds
//!    which roads leave and come back and which lead away
//!    ([`crate::outside`]).
//!
//! The result does not depend on thread count or map iteration order: every
//! loop runs over sorted vectors in a fixed order.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use tm_data::geo::RegionShape;
use tm_data::osm::OsmNetworkData;

use crate::defaults::{
    self, AreaType, CapacityBasis, FacilityClass, LaneDefault, METERS_PER_MILE, Terrain,
};
use crate::geom::{LonLat, Polygon, midpoint, polyline_m};
use crate::outside::{Edge, OutsideRoads, Road, find_edge, takes_station};
use crate::sources::{Notice, Source, SourceId, source};
use crate::speeds::{self, SpeedSample, TypicalSpeed, signal_clusters};
use crate::tags::{self, Excluded, Mode, Passable, SignalDir, tag};

/// A polygon with an area type, for example a zone with its area type code.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AreaTypeZone {
    pub polygon: Polygon,
    pub area_type: AreaType,
    /// Terrain for rural capacities; the build default when `None`.
    pub terrain: Option<Terrain>,
}

/// Settings for [`build_network`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildOptions {
    /// Polygons with area types (the model's zones). A link takes the area
    /// type of the first polygon that contains its midpoint. A link in no
    /// polygon (a road in the buffer outside the counties) takes the area
    /// type of the nearest polygon, and is flagged
    /// [`CarLink::area_type_from_nearest_zone`].
    pub area_types: Vec<AreaTypeZone>,
    /// Area type for every link when no polygons are given. Suburban by
    /// default.
    pub default_area_type: AreaType,
    /// Terrain for rural capacities where no polygon gives one. Level by
    /// default (the FHWA base condition); terrain from elevation data is
    /// deferred in the plan.
    pub default_terrain: Terrain,
    /// Merge chains of links between intersections (default true).
    pub merge_chains: bool,
    /// Remove dead-end spurs outside the counties (default true).
    pub prune_outside_spurs: bool,
    /// Keep every car link that crosses the counties' outline when pruning
    /// spurs (default false). A road that leaves the region then keeps the
    /// link across the county line, so the run can place an external
    /// station at its outer end ([`RoadNetwork::boundary_crossings`]). Also
    /// finds the roads that leave and come back
    /// ([`RoadNetwork::outside_roads`]).
    #[serde(default)]
    pub keep_boundary_crossings: bool,
    /// Which volume-delay curves car links get (default
    /// [`VolumeDelayCurves::Bpr`], the curves of decision 102). Left out of
    /// the saved options when it is the default, so a default network
    /// serializes as before.
    #[serde(default, skip_serializing_if = "VolumeDelayCurves::is_bpr")]
    pub volume_delay: VolumeDelayCurves,
}

/// The volume-delay curves of the car links.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeDelayCurves {
    /// BPR on every link: MTC's freeway curve on freeways, the standard BPR
    /// curve (0.15, 4) on other roads, and no delay on zone connectors
    /// ([`defaults::bpr_parameters`]).
    #[default]
    Bpr,
    /// MTC Travel Model One's curves by facility type
    /// ([`defaults::mtc_curve_for`]): MTC's freeway BPR curve on freeways,
    /// its Akcelik curve on expressways, ramps, arterials, collectors, and
    /// local streets, and fixed time on zone connectors. Akcelik links carry
    /// [`DirAttrs::akcelik`]; the assignment then picks each link's function
    /// separately, which AequilibraE does not do (see `tm_net::LinkVdf`).
    Mtc,
}

impl VolumeDelayCurves {
    pub fn is_bpr(&self) -> bool {
        *self == VolumeDelayCurves::Bpr
    }
}

/// MTC's Akcelik curve on one link direction (`SpeedFlowCurve.block` lines
/// 11 to 27, `FreeFlowSpeed.block` lines 5 to 85). With `V/C` the volume over
/// the period's capacity `C`, the congested time in minutes is
/// `t0 + 15 (z + sqrt(z^2 + 16 delay_h2 (V/C)))`, `z = V/C - 1`, where `t0`
/// is the direction's free-flow time; in AequilibraE's Akcelik kernel that
/// is alpha 15, length 1, and `tau = 16 C delay_h2`
/// ([`defaults::mtc_akcelik_tau`]).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AkcelikCurve {
    /// MTC's `CAPCLASS`: 10 x MTC area type + MTC facility type.
    pub capclass: u32,
    /// MTC's critical speed for the `CAPCLASS`, mph.
    pub critical_speed_mph: f64,
    /// `(D/CritSpd - D/FFS)^2`, hours squared, from the link's length and
    /// this direction's free-flow speed ([`defaults::mtc_akcelik_delay_h2`]).
    pub delay_h2: f64,
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            area_types: Vec::new(),
            default_area_type: AreaType::Suburban,
            default_terrain: Terrain::Level,
            merge_chains: true,
            prune_outside_spurs: true,
            keep_boundary_crossings: false,
            volume_delay: VolumeDelayCurves::Bpr,
        }
    }
}

/// How a direction's free-flow speed was set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SpeedSource {
    /// Posted speed (`maxspeed` tag) through FHWA's unsignalized equation.
    Posted,
    /// Posted speed through FHWA's signalized equation: mid-block speed plus
    /// a delay for each mapped traffic signal.
    PostedSignalized,
    /// No longer produced (kept so older saved networks still load): the
    /// FHWA example table by facility class and area type.
    FhwaTable,
    /// No longer produced (kept so older saved networks still load): OSRM's
    /// speed for a `*_link` ramp or turn slip.
    OsrmLink,
    /// No posted speed: the typical posted speed of the region's tagged
    /// links of the same class ([`crate::speeds`]) through FHWA's
    /// unsignalized equation.
    TypicalPosted,
    /// No posted speed: the typical posted speed through FHWA's signalized
    /// equation, with a delay for each signalized intersection.
    TypicalPostedSignalized,
    /// No posted speed and no regional sample (and every ramp with no posted
    /// speed): MTC's free-flow speed by facility and area type.
    MtcTable,
    /// OSRM's default speed for a highway value outside its table: a track
    /// tagged open to motor vehicles, with no posted speed.
    OsrmDefault,
    /// Zone connector: FHWA local-street speed for the zone's area type.
    Connector,
}

impl SpeedSource {
    pub fn is_tagged(self) -> bool {
        matches!(self, SpeedSource::Posted | SpeedSource::PostedSignalized)
    }

    pub fn label(self) -> &'static str {
        match self {
            SpeedSource::Posted => "posted speed, FHWA equation",
            SpeedSource::PostedSignalized => "posted speed and mapped signals, FHWA equation",
            SpeedSource::FhwaTable => "FHWA table by class and area type",
            SpeedSource::OsrmLink => "OSRM ramp speed",
            SpeedSource::TypicalPosted => "typical posted speed of the region, FHWA equation",
            SpeedSource::TypicalPostedSignalized => {
                "typical posted speed of the region and mapped signals, FHWA equation"
            }
            SpeedSource::MtcTable => "MTC table by facility and area type",
            SpeedSource::OsrmDefault => "OSRM default speed for a track open to motor vehicles",
            SpeedSource::Connector => "connector",
        }
    }
}

/// Attributes of one direction of travel on a car link.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DirAttrs {
    /// Free-flow travel time in minutes, including signal delay where used.
    pub time_min: f64,
    /// Length divided by free-flow time, mph.
    pub free_flow_mph: f64,
    pub speed_source: SpeedSource,
    /// Posted speed in mph when the way carries one.
    pub posted_mph: Option<f64>,
    /// The typical posted speed assumed for this link, mph, when the way
    /// carries none and the region's tagged links of its class gave one.
    #[serde(default)]
    pub assumed_posted_mph: Option<f64>,
    /// Signalized intersections that delay travel in this direction. Signal
    /// nodes within [`defaults::SIGNAL_CLUSTER_M`] of one another count once.
    pub signals: u32,
    /// Through lanes in this direction.
    pub lanes: f64,
    pub lanes_tagged: bool,
    /// Where an untagged lane count came from.
    pub lane_default: Option<LaneDefault>,
    pub capacity_per_lane_vph: f64,
    /// Hourly capacity in this direction (per lane times lanes).
    pub capacity_vph: f64,
    pub capacity_basis: CapacityBasis,
    pub capacity_row: defaults::CapacityRow,
    pub bpr_alpha: f64,
    pub bpr_beta: f64,
    /// MTC's Akcelik curve, set only when the network uses
    /// [`VolumeDelayCurves::Mtc`] and the link's class takes that curve.
    /// When set, the assignment uses it instead of `bpr_alpha` and
    /// `bpr_beta`, which then describe the default curve only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub akcelik: Option<AkcelikCurve>,
}

impl DirAttrs {
    /// True when everything but time, speed, and signal count matches, so
    /// two consecutive segments can form one link. The free-flow speed is
    /// not compared: it follows from the speed source, the posted or assumed
    /// speed, and the class, highway value, and area type the link compares,
    /// and a speed worked back from length and time differs in its last
    /// digit from one segment to the next.
    fn same_kind(&self, o: &DirAttrs) -> bool {
        self.speed_source == o.speed_source
            && self.posted_mph == o.posted_mph
            && self.assumed_posted_mph == o.assumed_posted_mph
            && self.lanes == o.lanes
            && self.lanes_tagged == o.lanes_tagged
            && self.lane_default == o.lane_default
            && self.capacity_per_lane_vph == o.capacity_per_lane_vph
            && self.capacity_vph == o.capacity_vph
            && self.capacity_basis == o.capacity_basis
            && self.bpr_alpha == o.bpr_alpha
            && self.bpr_beta == o.bpr_beta
            && self.akcelik == o.akcelik
    }
}

/// A car link. Travel from `a_node` to `b_node` uses `ab`; a two-way link
/// also has `ba`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CarLink {
    /// Link ID, 1 to the number of links.
    pub id: i64,
    pub a_node: i64,
    pub b_node: i64,
    pub length_mi: f64,
    pub class: FacilityClass,
    /// OpenStreetMap `highway` value.
    pub highway: String,
    pub name: Option<String>,
    /// Route number (`ref` tag), for example `US 7`.
    pub route_ref: Option<String>,
    pub area_type: AreaType,
    /// True when no area type polygons were given and the default area type
    /// was used.
    pub area_type_defaulted: bool,
    /// True when the link lies in no area type polygon and took the area
    /// type of the nearest one (roads in the buffer outside the counties).
    #[serde(default)]
    pub area_type_from_nearest_zone: bool,
    pub terrain: Terrain,
    /// True when the link's midpoint lies inside the region's counties.
    pub inside_region: bool,
    /// True when the link is in the largest strongly connected network, so
    /// trips between zones can use it. A link outside the core is a stub at
    /// the edge of the extract (for example a freeway carriageway between
    /// the last interchange and the edge), kept for the map and for external
    /// stations.
    pub core: bool,
    pub ab: DirAttrs,
    pub ba: Option<DirAttrs>,
    /// OpenStreetMap way IDs, in order along the link.
    pub osm_way_ids: Vec<i64>,
    /// Longitude and latitude from A to B (WGS84, as OpenStreetMap).
    pub geometry: Vec<LonLat>,
    /// True for a one-lane section where traffic alternates under signal
    /// control (`oneway=alternating`): open both ways, at
    /// [`tags::ALTERNATING_SPEED_FACTOR`] times the road's speed.
    #[serde(default)]
    pub alternating: bool,
    /// True when the link, or a segment merged into it, runs from inside
    /// the counties to outside them (by the positions of the OpenStreetMap
    /// nodes at its segment ends), or a road leaves the region by it from an
    /// outside stretch ([`RoadNetwork::outside_roads`]).
    #[serde(default)]
    pub crosses_boundary: bool,
}

/// A car link by which a road leaves the region: across the counties'
/// outline, or from a road that crosses it and comes back
/// ([`RoadNetwork::outside_roads`]). Roads that only leave and return are not
/// listed. Built only when the network is built with a region outline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoundaryCrossing {
    pub link_id: i64,
    /// The link's node inside the study area.
    pub inner_node: i64,
    /// The link's node outside the study area.
    pub outer_node: i64,
    /// Where the link's line crosses the outline: the midpoint of the first
    /// pair of geometry points on opposite sides. For a road that leaves
    /// from an outside stretch, the node where it leaves.
    pub point: LonLat,
    /// True when the road leaves from an outside stretch, not from the
    /// counties. The counties' own traffic counts may not cover it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_outside_stretch: bool,
    /// For a one-way link, true when it carries traffic out of the region
    /// and false when it carries traffic in; `None` for a two-way link.
    pub outward: Option<bool>,
}

impl CarLink {
    pub fn two_way(&self) -> bool {
        self.ba.is_some()
    }

    /// True when either direction's speed came from a posted speed.
    pub fn speed_tagged(&self) -> bool {
        self.ab.speed_source.is_tagged()
            || self.ba.as_ref().is_some_and(|d| d.speed_source.is_tagged())
    }

    /// True when either direction's lane count came from a tag.
    pub fn lanes_tagged(&self) -> bool {
        self.ab.lanes_tagged || self.ba.as_ref().is_some_and(|d| d.lanes_tagged)
    }

    /// Lanes in both directions.
    pub fn total_lanes(&self) -> f64 {
        self.ab.lanes + self.ba.as_ref().map_or(0.0, |d| d.lanes)
    }
}

/// A walk or bicycle link. Only length matters for distance skims.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PathLink {
    pub id: i64,
    pub a_node: i64,
    pub b_node: i64,
    /// False when the mode may travel only from A to B.
    pub two_way: bool,
    pub length_mi: f64,
    /// OpenStreetMap `highway` values along the link, in order, without repeats.
    pub highways: Vec<String>,
    pub inside_region: bool,
    /// See [`CarLink::core`].
    pub core: bool,
    pub osm_way_ids: Vec<i64>,
    pub geometry: Vec<LonLat>,
}

/// A network node. IDs run from 1 to the number of nodes in each mode's
/// network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoadNode {
    pub id: i64,
    pub osm_node_id: i64,
    pub lon: f64,
    pub lat: f64,
    /// True when the OpenStreetMap node blocks this mode and was split so
    /// that nothing passes through it.
    pub barrier_split: bool,
    /// True when the node is in the largest strongly connected network;
    /// zone connectors attach only to such nodes.
    pub core: bool,
}

/// Ways a mode does not use, by reason and highway value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExcludedWays {
    pub reason: Excluded,
    pub highway: String,
    pub ways: u64,
    /// Length of the parts in the extract, miles.
    pub length_mi: f64,
}

/// Why links were dropped during cleaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DropStage {
    /// Both ends outside the buffered region `tm-data` extracted.
    OutsideBuffer,
    /// A loop that starts and ends at the same node with nothing else on it.
    SelfLoop,
    /// Not in the largest strongly connected part of the network.
    NotConnected,
    /// A dead-end spur outside the counties.
    OutsideSpur,
}

impl DropStage {
    pub fn label(self) -> &'static str {
        match self {
            DropStage::OutsideBuffer => "outside the buffered region",
            DropStage::SelfLoop => "closed loop with no connection",
            DropStage::NotConnected => "not in the largest connected network",
            DropStage::OutsideSpur => "dead-end spur outside the counties",
        }
    }
}

/// Links dropped at one stage, for one class (car) or highway value (walk
/// and bicycle).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DroppedLinks {
    pub stage: DropStage,
    pub class: String,
    pub links: u64,
    pub length_mi: f64,
    /// Of that length, miles inside the counties.
    pub length_inside_mi: f64,
}

/// What cleaning did to one mode's network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CleaningReport {
    pub mode: Mode,
    pub excluded_ways: Vec<ExcludedWays>,
    pub dropped: Vec<DroppedLinks>,
    /// Segments between intersections the mode may use.
    pub segments: u64,
    /// Links after merging chains, before cleaning.
    pub links_before_cleaning: u64,
    pub final_links: u64,
    pub final_nodes: u64,
    /// Strongly connected parts found before cleaning.
    pub components: u64,
    /// Nodes in the largest one.
    pub largest_component_nodes: u64,
    /// OpenStreetMap nodes that block this mode.
    pub blocking_nodes: u64,
    /// Links kept outside the core (stubs at the edge of the extract that
    /// trips between zones cannot use), their miles, and miles inside the
    /// counties.
    pub edge_links: u64,
    pub edge_length_mi: f64,
    pub edge_length_inside_mi: f64,
}

/// One mode's network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModeNetwork<L> {
    pub mode: Mode,
    pub nodes: Vec<RoadNode>,
    pub links: Vec<L>,
    pub cleaning: CleaningReport,
}

impl<L> ModeNetwork<L> {
    /// The node with this ID (IDs are 1-based and dense).
    pub fn node(&self, id: i64) -> &RoadNode {
        &self.nodes[(id - 1) as usize]
    }
}

/// How often tags could not be read, for the notices.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TagIssues {
    /// Car ways with a `maxspeed` value this builder cannot read (a zone code
    /// such as `US:urban`, `none`, `signals`, or a malformed number).
    pub maxspeed_unreadable_ways: u64,
    /// Car ways whose `maxspeed` lists several values; the first is used.
    pub maxspeed_list_ways: u64,
    /// Car ways whose `lanes` value could not be read.
    pub lanes_unreadable_ways: u64,
    /// Car ways tagged one-way by an implied rule (motorway, roundabout).
    pub implied_oneway_ways: u64,
    /// Ramps (`motorway_link`, `trunk_link`) with no one-way tag; OSRM
    /// treats them as two-way, and so does this builder.
    pub untagged_ramps: u64,
    /// Car ways whose `maxspeed` is a bare number, read as km/h as the
    /// OpenStreetMap wiki defines it. In the United States a bare number is
    /// sometimes a speed in mph entered without its unit.
    pub maxspeed_bare_number_ways: u64,
    /// Two-way car ways tagged `lanes=1`. Each direction gets one lane, so a
    /// single-lane road is given the capacity of a two-lane road.
    pub single_lane_two_way_ways: u64,
    /// Traffic signal nodes in the extract.
    pub signal_nodes: u64,
    /// Intersections those nodes form once nodes within
    /// [`defaults::SIGNAL_CLUSTER_M`] of one another are grouped.
    pub signal_intersections: u64,
    /// Signal nodes whose direction comes from the `direction` key because
    /// `traffic_signals:direction` is absent.
    pub signal_direction_key_nodes: u64,
}

/// The road, walk, and bicycle networks for a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoadNetwork {
    pub region_name: String,
    pub car: ModeNetwork<CarLink>,
    pub walk: ModeNetwork<PathLink>,
    pub bike: ModeNetwork<PathLink>,
    pub tag_issues: TagIssues,
    /// Defaults, assumptions, and gaps the planner should see.
    pub notices: Vec<Notice>,
    /// Every published source a value came from.
    pub sources: Vec<Source>,
    /// The OpenStreetMap data timestamp (vintage) of the extract.
    pub osm_data_timestamp: String,
    pub osm_attribution: String,
    pub osm_license: String,
    /// Settings the network was built with.
    pub options: BuildOptions,
    /// Typical posted speeds of the region's tagged links by facility class
    /// and area group: what links with no posted speed were given.
    #[serde(default)]
    pub typical_speeds: Vec<TypicalSpeed>,
    /// Car links by which roads leave the region ([`crate::outside`]), in link
    /// order. Listed only when the network was built with
    /// [`BuildOptions::keep_boundary_crossings`] and a region outline.
    #[serde(default)]
    pub boundary_crossings: Vec<BoundaryCrossing>,
    /// Roads that leave the counties and come back ([`crate::outside`]).
    #[serde(default, skip_serializing_if = "OutsideRoads::is_empty")]
    pub outside_roads: OutsideRoads,
}

impl RoadNetwork {
    /// Sets the volume-delay curves of every car link, after the build or
    /// on a saved network: [`VolumeDelayCurves::Mtc`] gives each Akcelik
    /// link and direction its [`AkcelikCurve`] from its class, area type,
    /// length, and free-flow speed, and adds a notice;
    /// [`VolumeDelayCurves::Bpr`] clears them and the notice. Nothing else
    /// about a link changes.
    pub fn set_volume_delay_curves(&mut self, curves: VolumeDelayCurves) {
        self.options.volume_delay = curves;
        for l in &mut self.car.links {
            let mtc = curves == VolumeDelayCurves::Mtc
                && defaults::mtc_curve_for(l.class) == defaults::MtcCurve::Akcelik;
            let (capclass, crit) = match (
                defaults::mtc_capclass(l.class, l.area_type),
                defaults::mtc_critical_speed_mph(l.class, l.area_type),
            ) {
                (Some(c), Some(s)) if mtc => (c, s),
                _ => (0, 0.0),
            };
            let len = l.length_mi;
            for d in std::iter::once(&mut l.ab).chain(l.ba.as_mut()) {
                d.akcelik = mtc.then(|| AkcelikCurve {
                    capclass: capclass as u32,
                    critical_speed_mph: crit,
                    delay_h2: defaults::mtc_akcelik_delay_h2(len, d.free_flow_mph, crit),
                });
            }
        }
        self.notices.retain(|n| n.topic != MTC_CURVES_TOPIC);
        if curves == VolumeDelayCurves::Mtc {
            self.notices.push(mtc_curves_notice(&self.car.links));
        }
    }

    /// True when any car link carries MTC's Akcelik curve.
    pub fn uses_akcelik(&self) -> bool {
        self.car
            .links
            .iter()
            .any(|l| l.ab.akcelik.is_some() || l.ba.as_ref().is_some_and(|d| d.akcelik.is_some()))
    }

    /// Free-flow speed, mph, this network gives an unsignalized link of the
    /// class and area type with no posted speed, and whether the region's
    /// own tagged links set it (false: MTC's table). Zone connectors use the
    /// local-street value.
    pub fn default_free_flow_mph(&self, class: FacilityClass, area: AreaType) -> (f64, bool) {
        speeds::default_free_flow_mph(&self.typical_speeds, class, area)
    }

    /// Area type at a point: the polygon that contains it, else the nearest
    /// polygon, else the default when no polygons were given.
    pub fn area_type_at(&self, p: LonLat) -> AreaType {
        area_of(&self.options, p).0
    }
}

// --------------------------------------------------------------- internals

/// Where a link's area type came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AreaFrom {
    /// The polygon that contains the link's midpoint.
    Zone,
    /// The nearest polygon: the midpoint lies in none.
    NearestZone,
    /// The default: no polygons were given.
    Default,
}

/// How a direction's free-flow speed is set.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SpeedBasis {
    /// The posted speed tagged on the way, mph.
    Posted(f64),
    /// The region's typical posted speed for the class, mph.
    Typical(f64),
    /// A free-flow speed from a table, mph.
    Table(f64, SpeedSource),
}

/// A node in a mode's graph before numbering: the OpenStreetMap node's index
/// in `osm.nodes`, and 0, or a unique number when the node blocks the mode
/// and each segment end gets its own copy.
pub(crate) type NodeKey = (u32, u32);

struct Segment {
    way: usize,
    /// Positions in the way's resolved node list.
    from: usize,
    to: usize,
    len_m: f64,
    mid: LonLat,
    inside: bool,
    in_buffer: bool,
    /// One end inside the counties and the other outside.
    crosses: bool,
}

/// What every mode's link type needs for merging and cleaning.
trait DraftLink: Clone {
    fn ends(&self) -> (NodeKey, NodeKey);
    fn two_way(&self) -> bool;
    fn inside(&self) -> bool;
    /// Whether the link runs across the counties' outline; such a link is
    /// kept when spurs are pruned with `keep_crossings`.
    fn crosses(&self) -> bool {
        false
    }
    fn len_m(&self) -> f64;
    fn group(&self) -> String;
    fn same_kind(&self, o: &Self) -> bool;
    /// The link drawn the other way (two-way links only).
    fn reversed(&self) -> Self;
    /// Extends this link by `next`, which starts where this one ends.
    fn append(&mut self, next: &Self);
}

#[derive(Clone)]
struct CarDraft {
    a: NodeKey,
    b: NodeKey,
    len_m: f64,
    class: FacilityClass,
    highway: String,
    name: Option<String>,
    route_ref: Option<String>,
    area: AreaType,
    area_from: AreaFrom,
    terrain: Terrain,
    inside: bool,
    crosses: bool,
    /// For a link by which a road leaves the study area, its end inside.
    gateway: Option<NodeKey>,
    alternating: bool,
    ab: DirAttrs,
    ba: Option<DirAttrs>,
    ways: Vec<i64>,
    pts: Vec<LonLat>,
}

fn join_points(pts: &mut Vec<LonLat>, next: &[LonLat]) {
    let skip = usize::from(pts.last().is_some_and(|p| next.first() == Some(p)));
    pts.extend_from_slice(&next[skip..]);
}

fn join_ways(ways: &mut Vec<i64>, next: &[i64]) {
    for &w in next {
        if ways.last() != Some(&w) {
            ways.push(w);
        }
    }
}

fn add_time(d: &mut DirAttrs, o: &DirAttrs) {
    d.time_min += o.time_min;
    d.signals += o.signals;
}

impl DraftLink for CarDraft {
    fn ends(&self) -> (NodeKey, NodeKey) {
        (self.a, self.b)
    }
    fn two_way(&self) -> bool {
        self.ba.is_some()
    }
    fn inside(&self) -> bool {
        self.inside
    }
    fn crosses(&self) -> bool {
        self.crosses
    }
    fn len_m(&self) -> f64 {
        self.len_m
    }
    fn group(&self) -> String {
        self.class.label().to_string()
    }
    fn same_kind(&self, o: &Self) -> bool {
        self.class == o.class
            && self.highway == o.highway
            && self.name == o.name
            && self.route_ref == o.route_ref
            && self.area == o.area
            && self.area_from == o.area_from
            && self.terrain == o.terrain
            && self.inside == o.inside
            && self.crosses == o.crosses
            && self.gateway.is_none()
            && o.gateway.is_none()
            && self.alternating == o.alternating
            && self.ab.same_kind(&o.ab)
            && match (&self.ba, &o.ba) {
                (None, None) => true,
                (Some(x), Some(y)) => x.same_kind(y),
                _ => false,
            }
    }
    fn reversed(&self) -> Self {
        let mut r = self.clone();
        r.a = self.b;
        r.b = self.a;
        r.pts.reverse();
        r.ways.reverse();
        let ba = self.ba.clone().expect("only two-way links are reversed");
        r.ba = Some(self.ab.clone());
        r.ab = ba;
        r
    }
    fn append(&mut self, next: &Self) {
        self.b = next.b;
        self.len_m += next.len_m;
        self.crosses |= next.crosses;
        add_time(&mut self.ab, &next.ab);
        if let (Some(x), Some(y)) = (&mut self.ba, &next.ba) {
            add_time(x, y);
        }
        join_points(&mut self.pts, &next.pts);
        join_ways(&mut self.ways, &next.ways);
    }
}

#[derive(Clone)]
struct PathDraft {
    a: NodeKey,
    b: NodeKey,
    two_way: bool,
    len_m: f64,
    inside: bool,
    highways: Vec<String>,
    ways: Vec<i64>,
    pts: Vec<LonLat>,
}

impl DraftLink for PathDraft {
    fn ends(&self) -> (NodeKey, NodeKey) {
        (self.a, self.b)
    }
    fn two_way(&self) -> bool {
        self.two_way
    }
    fn inside(&self) -> bool {
        self.inside
    }
    fn len_m(&self) -> f64 {
        self.len_m
    }
    fn group(&self) -> String {
        self.highways.first().cloned().unwrap_or_default()
    }
    fn same_kind(&self, o: &Self) -> bool {
        self.two_way == o.two_way && self.inside == o.inside
    }
    fn reversed(&self) -> Self {
        let mut r = self.clone();
        r.a = self.b;
        r.b = self.a;
        r.pts.reverse();
        r.ways.reverse();
        r.highways.reverse();
        r
    }
    fn append(&mut self, next: &Self) {
        self.b = next.b;
        self.len_m += next.len_m;
        join_points(&mut self.pts, &next.pts);
        join_ways(&mut self.ways, &next.ways);
        for h in &next.highways {
            if self.highways.last() != Some(h) {
                self.highways.push(h.clone());
            }
        }
    }
}

/// Resolved way: node indexes into `osm.nodes` (missing nodes skipped).
struct Ways {
    nodes: Vec<Vec<u32>>,
}

fn resolve_ways(osm: &OsmNetworkData) -> Ways {
    let nodes = osm
        .ways
        .iter()
        .map(|w| {
            w.node_ids
                .iter()
                .filter_map(|id| {
                    osm.nodes
                        .binary_search_by_key(id, |n| n.id)
                        .ok()
                        .map(|i| i as u32)
                })
                .collect()
        })
        .collect();
    Ways { nodes }
}

fn lonlat(osm: &OsmNetworkData, idx: u32) -> LonLat {
    osm.nodes[idx as usize].lonlat()
}

/// Splits ways into segments at intersections, way ends, and blocking nodes.
fn split_segments(
    osm: &OsmNetworkData,
    ways: &Ways,
    region: Option<&RegionShape>,
    blocks_any: &[bool],
) -> Vec<Segment> {
    let mut usage = vec![0u32; osm.nodes.len()];
    for list in &ways.nodes {
        let closed = list.len() > 1 && list.first() == list.last();
        let n = if closed { list.len() - 1 } else { list.len() };
        for &i in &list[..n] {
            usage[i as usize] += 1;
        }
    }
    let mut segs = Vec::new();
    let push = |segs: &mut Vec<Segment>,
                wi: usize,
                list: &[u32],
                from: usize,
                to: usize,
                crosses: bool| {
        let pts: Vec<LonLat> = list[from..=to].iter().map(|&k| lonlat(osm, k)).collect();
        let mid = midpoint(&pts);
        segs.push(Segment {
            way: wi,
            from,
            to,
            len_m: polyline_m(&pts),
            mid,
            inside: region.is_none_or(|r| r.in_polygon(mid)),
            in_buffer: osm.nodes[list[from] as usize].in_region
                || osm.nodes[list[to] as usize].in_region,
            crosses,
        });
    };
    for (wi, list) in ways.nodes.iter().enumerate() {
        if list.len() < 2 {
            continue;
        }
        // Inside-the-counties status of each node, so a way is also cut
        // where it crosses the county line (on the nodes either side).
        let inside: Vec<bool> = match region {
            Some(r) => list.iter().map(|&k| r.in_polygon(lonlat(osm, k))).collect(),
            None => vec![true; list.len()],
        };
        let last = list.len() - 1;
        let mut start = 0;
        for p in 1..=last {
            let i = list[p] as usize;
            let crosses = inside[p] != inside[p - 1] || (p < last && inside[p] != inside[p + 1]);
            if p == last || usage[i] >= 2 || blocks_any[i] || crosses {
                if list[start] == list[p] {
                    // A loop back to its start (a loop street joined to the
                    // network at one node): cut it in the middle so it is two
                    // links, not one link from a node to itself.
                    if p - start >= 2 {
                        let mid = (start + p) / 2;
                        push(
                            &mut segs,
                            wi,
                            list,
                            start,
                            mid,
                            inside[start] != inside[mid],
                        );
                        push(&mut segs, wi, list, mid, p, inside[mid] != inside[p]);
                    }
                } else {
                    push(&mut segs, wi, list, start, p, inside[start] != inside[p]);
                }
                start = p;
            }
        }
    }
    segs
}

/// Area type and terrain at a point: from the first polygon that contains
/// it; else from the nearest polygon (lowest position on a tie); else the
/// defaults, when no polygons were given.
fn area_of(opts: &BuildOptions, p: LonLat) -> (AreaType, Terrain, AreaFrom) {
    for z in &opts.area_types {
        if z.polygon.contains(p) {
            return (
                z.area_type,
                z.terrain.unwrap_or(opts.default_terrain),
                AreaFrom::Zone,
            );
        }
    }
    let mut best: Option<(f64, usize)> = None;
    for (i, z) in opts.area_types.iter().enumerate() {
        if z.polygon.is_empty() {
            continue;
        }
        // The bounding box is never farther than the polygon itself.
        if best.is_some_and(|b| z.polygon.bbox_distance_m2(p) >= b.0) {
            continue;
        }
        let d = z.polygon.distance_m2(p);
        if best.is_none_or(|b| d < b.0) {
            best = Some((d, i));
        }
    }
    match best {
        Some((_, i)) => {
            let z = &opts.area_types[i];
            (
                z.area_type,
                z.terrain.unwrap_or(opts.default_terrain),
                AreaFrom::NearestZone,
            )
        }
        None => (
            opts.default_area_type,
            opts.default_terrain,
            AreaFrom::Default,
        ),
    }
}

/// The speed basis of a direction with no posted speed: OSRM's default for
/// a track; MTC's ramp speed for a ramp; else the region's typical posted
/// speed for the class; else MTC's table.
fn default_basis(
    highway: &str,
    class: FacilityClass,
    area: AreaType,
    typical: &[TypicalSpeed],
) -> SpeedBasis {
    if highway == "track" {
        return SpeedBasis::Table(defaults::osrm_default_speed_mph(), SpeedSource::OsrmDefault);
    }
    if class != FacilityClass::Ramp
        && let Some((p, _)) = speeds::typical_posted(typical, class, area)
    {
        return SpeedBasis::Typical(p);
    }
    SpeedBasis::Table(
        defaults::mtc_free_flow_mph(class, area).expect("every road class is in the MTC table"),
        SpeedSource::MtcTable,
    )
}

/// Car attributes for one direction of a segment.
///
/// Speed. A posted speed, tagged or typical, goes through FHWA's equations:
/// with no signalized intersection on the link, the unsignalized equation;
/// with one or more, the mid-block speed plus the delay for each. A table
/// speed is used as it is.
#[allow(clippy::too_many_arguments)]
fn car_dir(
    class: FacilityClass,
    highway: &str,
    area: AreaType,
    terrain: Terrain,
    oneway: bool,
    len_m: f64,
    basis: SpeedBasis,
    signals: u32,
    lanes_tag: Option<f64>,
    alternating: bool,
) -> DirAttrs {
    let len_mi = len_m / METERS_PER_MILE;
    let (speed_source, ffs, mut time_h) = match basis {
        SpeedBasis::Posted(sp) | SpeedBasis::Typical(sp) => {
            let tagged = matches!(basis, SpeedBasis::Posted(_));
            if signals > 0 {
                let smb = defaults::midblock_free_flow_mph(sp);
                let t = len_mi / smb + f64::from(signals) * defaults::signal_delay_s() / 3600.0;
                let source = if tagged {
                    SpeedSource::PostedSignalized
                } else {
                    SpeedSource::TypicalPostedSignalized
                };
                (source, smb, t)
            } else {
                let v = defaults::free_flow_from_posted_mph(sp);
                let source = if tagged {
                    SpeedSource::Posted
                } else {
                    SpeedSource::TypicalPosted
                };
                (source, v, len_mi / v)
            }
        }
        SpeedBasis::Table(v, source) => (source, v, len_mi / v),
    };
    if alternating {
        // Traffic takes turns: OSRM's factor for the wait and the restart.
        time_h /= tags::ALTERNATING_SPEED_FACTOR;
    }
    let (lanes, lanes_tagged, lane_default) = match lanes_tag {
        Some(l) => (l, true, None),
        None => {
            let (l, d) = defaults::default_lanes_per_direction(highway, oneway);
            (l, false, Some(d))
        }
    };
    let (cpl, row, basis_cap) = defaults::capacity_per_lane(class, area, terrain, lanes, oneway);
    let (alpha, beta) = defaults::bpr_parameters(class, area);
    let time_min = time_h * 60.0;
    DirAttrs {
        time_min,
        free_flow_mph: if time_h > 0.0 { len_mi / time_h } else { ffs },
        speed_source,
        posted_mph: match basis {
            SpeedBasis::Posted(sp) => Some(sp),
            _ => None,
        },
        assumed_posted_mph: match basis {
            SpeedBasis::Typical(sp) => Some(sp),
            _ => None,
        },
        signals,
        lanes,
        lanes_tagged,
        lane_default,
        capacity_per_lane_vph: cpl,
        capacity_vph: cpl * lanes,
        capacity_basis: basis_cap,
        capacity_row: row,
        bpr_alpha: alpha,
        bpr_beta: beta,
        akcelik: None,
    }
}

/// Signalized intersections that delay travel forward and backward along
/// a segment.
///
/// A signal node counts for the directions its `traffic_signals:direction`
/// (or `direction`) tag allows. The node at the far end counts for travel
/// toward it; the node at the near end does not, because the link before
/// paid for it. Signal nodes of one intersection (`cluster`, from
/// [`signal_clusters`]) count once: a node is skipped when an earlier node of
/// the way in the direction of travel belongs to the same intersection and
/// applies to that direction. The whole way is searched, not the segment
/// alone, so the count does not depend on where other ways happen to split
/// this one.
fn segment_signals(
    osm: &OsmNetworkData,
    list: &[u32],
    from: usize,
    to: usize,
    cluster: &[u32],
) -> (u32, u32) {
    let sig = |p: usize| tags::signal(&osm.nodes[list[p] as usize].tags);
    let group = |p: usize| cluster[list[p] as usize];
    let applies = |d: SignalDir, forward: bool| match d {
        SignalDir::Both => true,
        SignalDir::Forward => forward,
        SignalDir::Backward => !forward,
    };
    let counts = |p: usize, forward: bool| sig(p).is_some_and(|d| applies(d, forward));
    let (mut f, mut b) = (0, 0);
    for p in from + 1..=to {
        if counts(p, true) && !(0..p).any(|q| group(q) == group(p) && counts(q, true)) {
            f += 1;
        }
    }
    for p in (from..to).rev() {
        if counts(p, false)
            && !(p + 1..list.len()).any(|q| group(q) == group(p) && counts(q, false))
        {
            b += 1;
        }
    }
    (f, b)
}

/// Node key for a segment end: blocking nodes get a fresh copy per end.
fn key_for(idx: u32, blocks: &[bool], counter: &mut u32) -> NodeKey {
    if blocks[idx as usize] {
        *counter += 1;
        (idx, *counter)
    } else {
        (idx, 0)
    }
}

/// Excluded-way tally keyed by (reason, highway).
type ExcludedTally = BTreeMap<(Excluded, String), (u64, f64)>;

fn tally_excluded(
    tally: &mut ExcludedTally,
    seen: &mut [bool],
    reason: Excluded,
    hw: &str,
    way: usize,
    len_m: f64,
) {
    let e = tally.entry((reason, hw.to_string())).or_insert((0, 0.0));
    if !seen[way] {
        seen[way] = true;
        e.0 += 1;
    }
    e.1 += len_m;
}

fn excluded_list(tally: ExcludedTally) -> Vec<ExcludedWays> {
    tally
        .into_iter()
        .map(|((reason, highway), (ways, m))| ExcludedWays {
            reason,
            highway,
            ways,
            length_mi: m / METERS_PER_MILE,
        })
        .collect()
}

/// Dropped-link tally keyed by (stage, group).
type DropTally = BTreeMap<(DropStage, String), (u64, f64, f64)>;

fn tally_drop(t: &mut DropTally, stage: DropStage, group: String, len_m: f64, inside: bool) {
    let e = t.entry((stage, group)).or_insert((0, 0.0, 0.0));
    e.0 += 1;
    e.1 += len_m;
    if inside {
        e.2 += len_m;
    }
}

/// Merges chains of links joined at nodes where exactly two compatible
/// links meet. One-way links must already run from `a` to `b`.
fn merge_chains<L: DraftLink>(links: Vec<L>) -> Vec<L> {
    let n = links.len();
    // (node, link, end) with end 0 = a, 1 = b.
    let mut inc: Vec<(NodeKey, u32, u8)> = Vec::with_capacity(2 * n);
    for (i, l) in links.iter().enumerate() {
        let (a, b) = l.ends();
        inc.push((a, i as u32, 0));
        inc.push((b, i as u32, 1));
    }
    inc.sort_unstable();
    // For each node with exactly two ends on two distinct, compatible links,
    // the pair; else none.
    let mut pair: BTreeMap<NodeKey, [(u32, u8); 2]> = BTreeMap::new();
    let mut s = 0;
    while s < inc.len() {
        let mut e = s;
        while e < inc.len() && inc[e].0 == inc[s].0 {
            e += 1;
        }
        if e - s == 2 && inc[s].1 != inc[s + 1].1 {
            let (x, y) = ((inc[s].1, inc[s].2), (inc[s + 1].1, inc[s + 1].2));
            let (lx, ly) = (&links[x.0 as usize], &links[y.0 as usize]);
            let ok = if lx.two_way() {
                // Two links drawn toward the node (or both away from it) run
                // in opposite senses along the road, so one is turned around
                // before its directions are compared with the other's.
                ly.two_way()
                    && if x.1 == y.1 {
                        lx.same_kind(&ly.reversed())
                    } else {
                        lx.same_kind(ly)
                    }
            } else {
                // One-way: one link must enter and the other leave.
                !ly.two_way() && x.1 != y.1 && lx.same_kind(ly)
            };
            if ok {
                pair.insert(inc[s].0, [x, y]);
            }
        }
        s = e;
    }
    let other = |node: NodeKey, link: u32| -> Option<(u32, u8)> {
        let p = pair.get(&node)?;
        if p[0].0 == link {
            Some(p[1])
        } else {
            Some(p[0])
        }
    };
    let mut used = vec![false; n];
    let mut out = Vec::with_capacity(n);
    for start in 0..n {
        if used[start] {
            continue;
        }
        // Walk back to the head of the chain. Orientation `rev` means the
        // link is traversed from b to a.
        let (mut cur, mut rev) = (start as u32, false);
        loop {
            let l = &links[cur as usize];
            let back = if rev { l.ends().1 } else { l.ends().0 };
            let Some((nl, ne)) = other(back, cur) else {
                break;
            };
            if nl as usize == start || used[nl as usize] {
                break;
            }
            // Reaching `back` at end `ne` of the previous link: it is
            // traversed toward that end.
            cur = nl;
            rev = ne == 0;
        }
        let head = (cur, rev);
        // Walk forward collecting.
        let orient = |i: u32, r: bool| -> L {
            if r {
                links[i as usize].reversed()
            } else {
                links[i as usize].clone()
            }
        };
        let (mut cur, mut rev) = head;
        used[cur as usize] = true;
        let mut merged = orient(cur, rev);
        loop {
            let l = &links[cur as usize];
            let fwd_end = if rev { l.ends().0 } else { l.ends().1 };
            let Some((nl, ne)) = other(fwd_end, cur) else {
                break;
            };
            if used[nl as usize] {
                break;
            }
            let next = orient(nl, ne == 1);
            // Never close a chain into a loop from a node to itself: the
            // last link of a loop street stays a link of its own.
            if next.ends().1 == merged.ends().0 {
                break;
            }
            cur = nl;
            rev = ne == 1;
            used[cur as usize] = true;
            merged.append(&next);
        }
        out.push(merged);
    }
    out
}

/// Strongly connected components (iterative Tarjan). Returns a component
/// number per node.
fn scc(n: usize, start: &[usize], adj: &[usize]) -> Vec<u32> {
    const NONE: u32 = u32::MAX;
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on = vec![false; n];
    let mut comp = vec![NONE; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut call: Vec<(usize, usize)> = Vec::new();
    let mut next_index = 0u32;
    let mut next_comp = 0u32;
    for root in 0..n {
        if index[root] != NONE {
            continue;
        }
        call.push((root, start[root]));
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root);
        on[root] = true;
        while let Some(&mut (v, ref mut pos)) = call.last_mut() {
            if *pos < start[v + 1] {
                let w = adj[*pos];
                *pos += 1;
                if index[w] == NONE {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(w);
                    on[w] = true;
                    call.push((w, start[w]));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                call.pop();
                if let Some(&(u, _)) = call.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == index[v] {
                    loop {
                        let w = stack.pop().expect("Tarjan stack holds v");
                        on[w] = false;
                        comp[w] = next_comp;
                        if w == v {
                            break;
                        }
                    }
                    next_comp += 1;
                }
            }
        }
    }
    comp
}

struct Cleaned<L> {
    links: Vec<L>,
    /// Nodes of the largest strongly connected part, sorted.
    core: Vec<NodeKey>,
    components: u64,
    largest: u64,
    before: u64,
}

/// Strongly connected components of the links' graph. With `outside`, a
/// virtual node joins every node it selects in both directions, standing in
/// for the road network beyond the extract. Returns the component of each
/// key and the component with the most real nodes (ties to the one holding
/// the lowest key).
fn components<L: DraftLink>(
    links: &[L],
    keys: &[NodeKey],
    outside: Option<&dyn Fn(NodeKey) -> bool>,
) -> (Vec<u32>, u32, u64) {
    let ix = |k: NodeKey| keys.binary_search(&k).expect("node key is listed");
    let n = keys.len();
    let v = n; // the virtual node, when used
    let total = n + usize::from(outside.is_some());
    let mut edges: Vec<(usize, usize)> = Vec::with_capacity(2 * links.len());
    for l in links {
        let (a, b) = l.ends();
        let (ia, ib) = (ix(a), ix(b));
        edges.push((ia, ib));
        if l.two_way() {
            edges.push((ib, ia));
        }
    }
    if let Some(out) = outside {
        for (i, &k) in keys.iter().enumerate() {
            if out(k) {
                edges.push((i, v));
                edges.push((v, i));
            }
        }
    }
    // Sorted edges give a fixed search order.
    edges.sort_unstable();
    let mut start = vec![0usize; total + 1];
    for &(a, _) in &edges {
        start[a + 1] += 1;
    }
    for i in 0..total {
        start[i + 1] += start[i];
    }
    let adj: Vec<usize> = edges.iter().map(|&(_, b)| b).collect();
    let comp = scc(total, &start, &adj);
    let ncomp = comp.iter().copied().max().map_or(0, |m| m + 1) as usize;
    let mut size = vec![0u64; ncomp];
    let mut first = vec![usize::MAX; ncomp];
    for (i, &c) in comp.iter().enumerate().take(n) {
        size[c as usize] += 1;
        first[c as usize] = first[c as usize].min(i);
    }
    let best = (0..ncomp)
        .max_by(|&x, &y| size[x].cmp(&size[y]).then(first[y].cmp(&first[x])))
        .unwrap_or(0);
    let real_comps = comp[..n]
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<u32>>()
        .len();
    (comp, best as u32, real_comps as u64)
}

/// Keeps the largest strongly connected part and prunes outside spurs.
///
/// The core is the largest strongly connected part of the links as they
/// are. Links outside the core are kept only when they join it through a
/// virtual node standing for the roads beyond the extract, which is joined
/// to every node outside the buffered region (`outside`). Without that, a
/// one-way freeway carriageway that runs off the edge of the extract could
/// never return, and the freeway between the last interchange and the edge
/// would be dropped although it lies in the county. Links kept only through
/// the virtual node are not in the core: zone connectors never attach to
/// them, and no trip between zones can use them.
///
/// When the core has no node outside the buffer (an island), nothing joins
/// it through the virtual node and only the core is kept. Parts that reach
/// the edge of the buffer never displace the core, however many nodes they
/// hold between them.
///
/// `before_prune` sees the kept links while the roads that lead away are
/// still there; pruning removes them.
fn clean<L: DraftLink>(
    links: Vec<L>,
    prune: bool,
    merge: bool,
    keep_crossings: bool,
    outside: &dyn Fn(NodeKey) -> bool,
    before_prune: &mut dyn FnMut(&mut Vec<L>),
    drops: &mut DropTally,
) -> Cleaned<L> {
    // Drop self-loops first.
    let mut kept = Vec::with_capacity(links.len());
    for l in links {
        let (a, b) = l.ends();
        if a == b {
            tally_drop(drops, DropStage::SelfLoop, l.group(), l.len_m(), l.inside());
        } else {
            kept.push(l);
        }
    }
    let before = kept.len() as u64;
    let mut keys: Vec<NodeKey> = kept.iter().flat_map(|l| [l.ends().0, l.ends().1]).collect();
    keys.sort_unstable();
    keys.dedup();
    let (comp_v, _, _) = components(&kept, &keys, Some(outside));
    let (comp_c, best_c, ncomp) = components(&kept, &keys, None);
    let ix = |k: NodeKey| keys.binary_search(&k).expect("node key is listed");
    let core: Vec<NodeKey> = keys
        .iter()
        .copied()
        .filter(|&k| comp_c[ix(k)] == best_c)
        .collect();
    let largest = core.len() as u64;
    // The part to keep is the one that holds the core in the graph with the
    // virtual node: the core alone, or the core and what joins it beyond the
    // extract. (`u32::MAX` matches no part when there are no links.)
    let best_v = core.first().map_or(u32::MAX, |&k| comp_v[ix(k)]);
    let mut in_big = Vec::with_capacity(kept.len());
    for l in kept {
        let (a, b) = l.ends();
        if comp_v[ix(a)] == best_v && comp_v[ix(b)] == best_v {
            in_big.push(l);
        } else {
            tally_drop(
                drops,
                DropStage::NotConnected,
                l.group(),
                l.len_m(),
                l.inside(),
            );
        }
    }
    let mut links = in_big;
    before_prune(&mut links);
    if prune {
        links = prune_spurs(links, drops, keep_crossings);
        if merge {
            links = merge_chains(links);
        }
    }
    Cleaned {
        links,
        core,
        components: ncomp,
        largest,
        before,
    }
}

/// Removes dead ends outside the counties, repeatedly: an outside link with
/// an end that no other link touches (a two-way spur, or a one-way link
/// that only leaves or only enters). With `keep_crossings`, a link that
/// crosses the study area's edge is never removed, so a road that leaves the
/// region keeps the link across it.
fn prune_spurs<L: DraftLink>(links: Vec<L>, drops: &mut DropTally, keep_crossings: bool) -> Vec<L> {
    let mut by_node: BTreeMap<NodeKey, Vec<usize>> = BTreeMap::new();
    for (i, l) in links.iter().enumerate() {
        let (a, b) = l.ends();
        by_node.entry(a).or_default().push(i);
        by_node.entry(b).or_default().push(i);
    }
    let mut alive = vec![true; links.len()];
    let mut queue: Vec<NodeKey> = by_node.keys().copied().collect();
    queue.reverse();
    while let Some(node) = queue.pop() {
        let live: Vec<usize> = by_node[&node]
            .iter()
            .copied()
            .filter(|&i| alive[i])
            .collect();
        if live.len() != 1 {
            continue;
        }
        let i = live[0];
        let l = &links[i];
        if l.inside() || (keep_crossings && l.crosses()) {
            continue;
        }
        alive[i] = false;
        tally_drop(drops, DropStage::OutsideSpur, l.group(), l.len_m(), false);
        let (a, b) = l.ends();
        queue.push(if a == node { b } else { a });
    }
    links
        .into_iter()
        .zip(alive)
        .filter_map(|(l, ok)| ok.then_some(l))
        .collect()
}

/// Numbers the nodes the links use (1-based, in key order).
fn number_nodes<L: DraftLink>(
    osm: &OsmNetworkData,
    links: &[L],
    core: &[NodeKey],
) -> (Vec<RoadNode>, BTreeMap<NodeKey, i64>) {
    let mut keys: Vec<NodeKey> = links
        .iter()
        .flat_map(|l| [l.ends().0, l.ends().1])
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let mut ids = BTreeMap::new();
    let nodes = keys
        .iter()
        .enumerate()
        .map(|(i, &(idx, split))| {
            let n = &osm.nodes[idx as usize];
            ids.insert((idx, split), i as i64 + 1);
            RoadNode {
                id: i as i64 + 1,
                osm_node_id: n.id,
                lon: n.lonlat().lon,
                lat: n.lonlat().lat,
                barrier_split: split != 0,
                core: core.binary_search(&(idx, split)).is_ok(),
            }
        })
        .collect();
    (nodes, ids)
}

/// Links kept outside the core: (count, miles, miles inside the counties).
fn edge_tally<L: DraftLink>(links: &[L], core: &[NodeKey]) -> (u64, f64, f64) {
    let mut t = (0u64, 0.0, 0.0);
    for l in links {
        let (a, b) = l.ends();
        if core.binary_search(&a).is_err() || core.binary_search(&b).is_err() {
            t.0 += 1;
            t.1 += l.len_m() / METERS_PER_MILE;
            if l.inside() {
                t.2 += l.len_m() / METERS_PER_MILE;
            }
        }
    }
    t
}

fn drop_list(t: DropTally) -> Vec<DroppedLinks> {
    t.into_iter()
        .map(|((stage, class), (links, m, mi))| DroppedLinks {
            stage,
            class,
            links,
            length_mi: m / METERS_PER_MILE,
            length_inside_mi: mi / METERS_PER_MILE,
        })
        .collect()
}

/// Builds the car, walk, and bicycle networks. `region` is the counties'
/// polygon with no buffer (`RegionShape::from_boundaries(&counties, 0.0)`);
/// without it every link counts as inside the region and no spur is pruned.
pub fn build_network(
    osm: &OsmNetworkData,
    region: Option<&RegionShape>,
    opts: &BuildOptions,
) -> RoadNetwork {
    let ways = resolve_ways(osm);
    let blocks: Vec<[bool; 3]> = osm
        .nodes
        .iter()
        .map(|n| Mode::ALL.map(|m| tags::node_blocks(&n.tags, m)))
        .collect();
    let blocks_any: Vec<bool> = blocks.iter().map(|b| b.iter().any(|&x| x)).collect();
    let segs = split_segments(osm, &ways, region, &blocks_any);
    let prune = opts.prune_outside_spurs && region.is_some();

    // Passability per way and mode, computed once.
    let pass: Vec<[Result<Passable, Excluded>; 3]> = osm
        .ways
        .iter()
        .map(|w| Mode::ALL.map(|m| tags::passable(&w.tags, m)))
        .collect();

    let mut issues = TagIssues::default();
    for (w, p) in osm.ways.iter().zip(&pass) {
        if p[0].is_err() {
            continue;
        }
        let (_, _, bad, list) = tags::posted_speeds(&w.tags);
        issues.maxspeed_unreadable_ways += u64::from(bad);
        issues.maxspeed_list_ways += u64::from(list);
        if let Some(raw) = tag(&w.tags, "maxspeed") {
            let first = raw.split(';').next().unwrap_or("").trim();
            let bare = !first.is_empty() && first.chars().all(|c| c.is_ascii_digit() || c == '.');
            if bare && matches!(tags::parse_maxspeed(raw), tags::MaxSpeed::Mph(_)) {
                issues.maxspeed_bare_number_ways += 1;
            }
        }
        if let Ok(pw) = &p[0]
            && pw.forward
            && pw.backward
            && tag(&w.tags, "lanes").map(str::trim) == Some("1")
        {
            issues.single_lane_two_way_ways += 1;
        }
        if tag(&w.tags, "lanes").is_some()
            && tags::tagged_lanes(&w.tags, false, false) == (None, None)
        {
            issues.lanes_unreadable_ways += 1;
        }
        let hw = tag(&w.tags, "highway").unwrap_or("");
        let explicit = tag(&w.tags, "oneway").is_some();
        let implied =
            hw == "motorway" || matches!(tag(&w.tags, "junction"), Some("roundabout" | "circular"));
        issues.implied_oneway_ways += u64::from(implied && !explicit);
        issues.untagged_ramps +=
            u64::from(matches!(hw, "motorway_link" | "trunk_link") && !explicit);
    }

    // ---- car
    let mut car_excl = ExcludedTally::new();
    let mut car_drops = DropTally::new();
    let mut seen = vec![false; osm.ways.len()];
    let mut counter = 0u32;
    let car_block: Vec<bool> = blocks.iter().map(|b| b[0]).collect();
    let (sig_cluster, sig_nodes, sig_groups) = signal_clusters(osm);
    issues.signal_nodes = sig_nodes;
    issues.signal_intersections = sig_groups;
    issues.signal_direction_key_nodes = osm
        .nodes
        .iter()
        .filter(|n| {
            tags::signal(&n.tags).is_some()
                && tag(&n.tags, "traffic_signals:direction").is_none()
                && matches!(tag(&n.tags, "direction"), Some("forward" | "backward"))
        })
        .count() as u64;

    // Pass 1: the segments cars use, with their class and area type, and
    // the posted speeds tagged inside the region, from which the typical
    // speed of each class is taken.
    struct CarSeg {
        seg: usize,
        class: FacilityClass,
        area: AreaType,
        terrain: Terrain,
        area_from: AreaFrom,
        pass: Passable,
        posted: (Option<f64>, Option<f64>),
    }
    let mut car_segs: Vec<CarSeg> = Vec::new();
    let mut samples: Vec<SpeedSample> = Vec::new();
    for (si, s) in segs.iter().enumerate() {
        let w = &osm.ways[s.way];
        let hw = tag(&w.tags, "highway").unwrap_or("");
        let p = match pass[s.way][0] {
            Ok(p) => p,
            Err(reason) => {
                tally_excluded(&mut car_excl, &mut seen, reason, hw, s.way, s.len_m);
                continue;
            }
        };
        let class = FacilityClass::for_car_way(hw, tag(&w.tags, "expressway") == Some("yes"))
            .expect("car_passable admits only classed highway values");
        if !s.in_buffer {
            tally_drop(
                &mut car_drops,
                DropStage::OutsideBuffer,
                class.label().into(),
                s.len_m,
                s.inside,
            );
            continue;
        }
        let (area, terrain, area_from) = area_of(opts, s.mid);
        let (sp_f, sp_b, _, _) = tags::posted_speeds(&w.tags);
        let primary = if p.forward { sp_f } else { sp_b };
        if let Some(mph) = primary
            && s.inside
            && class != FacilityClass::Ramp
            && hw != "track"
        {
            samples.push(SpeedSample {
                class,
                rural: area == AreaType::Rural,
                posted_mph: mph,
                meters: s.len_m,
                way: w.id,
            });
        }
        car_segs.push(CarSeg {
            seg: si,
            class,
            area,
            terrain,
            area_from,
            pass: p,
            posted: (sp_f, sp_b),
        });
    }
    let car_segments = car_segs.len() as u64;
    let typical = speeds::typical_speeds(&samples);

    // Pass 2: a draft link for each segment.
    let mut car_drafts = Vec::with_capacity(car_segs.len());
    for cs in &car_segs {
        let s = &segs[cs.seg];
        let w = &osm.ways[s.way];
        let hw = tag(&w.tags, "highway").unwrap_or("");
        let (p, class) = (cs.pass, cs.class);
        let alternating = tags::is_alternating(&w.tags);
        let list = &ways.nodes[s.way];
        let (sig_f, sig_b) = segment_signals(osm, list, s.from, s.to, &sig_cluster);
        let (sp_f, sp_b) = cs.posted;
        let oneway = !(p.forward && p.backward);
        let (ln_f, ln_b) =
            tags::tagged_lanes(&w.tags, p.forward && !p.backward, p.backward && !p.forward);
        let dir = |posted: Option<f64>, signals, lanes| {
            let basis = match posted {
                Some(v) => SpeedBasis::Posted(v),
                None => default_basis(hw, class, cs.area, &typical),
            };
            car_dir(
                class,
                hw,
                cs.area,
                cs.terrain,
                oneway,
                s.len_m,
                basis,
                signals,
                lanes,
                alternating,
            )
        };
        let fwd = p.forward.then(|| dir(sp_f, sig_f, ln_f));
        let bwd = p.backward.then(|| dir(sp_b, sig_b, ln_b));
        let mut pts: Vec<LonLat> = list[s.from..=s.to]
            .iter()
            .map(|&k| lonlat(osm, k))
            .collect();
        let mut a = key_for(list[s.from], &car_block, &mut counter);
        let mut b = key_for(list[s.to], &car_block, &mut counter);
        let (ab, ba) = match (fwd, bwd) {
            (Some(f), bw) => (f, bw),
            (None, Some(bw)) => {
                // Backward only: draw the link in its direction of travel.
                pts.reverse();
                std::mem::swap(&mut a, &mut b);
                (bw, None)
            }
            (None, None) => unreachable!("car_passable rejects ways closed both ways"),
        };
        car_drafts.push(CarDraft {
            a,
            b,
            len_m: s.len_m,
            class,
            highway: hw.to_string(),
            name: tag(&w.tags, "name").map(str::to_string),
            route_ref: tag(&w.tags, "ref").map(str::to_string),
            area: cs.area,
            area_from: cs.area_from,
            terrain: cs.terrain,
            inside: s.inside,
            // Only with the option, so a network built without it is the
            // same link for link as before the option existed.
            crosses: s.crosses && opts.keep_boundary_crossings,
            gateway: None,
            alternating,
            ab,
            ba,
            ways: vec![w.id],
            pts,
        });
    }
    let car_blocking = car_block.iter().filter(|&&b| b).count() as u64;
    let car_drafts = if opts.merge_chains {
        merge_chains(car_drafts)
    } else {
        car_drafts
    };
    let outside = |k: NodeKey| !osm.nodes[k.0 as usize].in_region;
    // Where roads leave the study area ([`crate::outside`]). Pruning keeps
    // those links.
    let mut edge = Edge::default();
    let mut find_outside_roads = |links: &mut Vec<CarDraft>| {
        let Some(r) = region.filter(|_| opts.keep_boundary_crossings) else {
            return;
        };
        let contains = |p: LonLat| r.in_polygon(p);
        let in_counties = |k: NodeKey| contains(lonlat(osm, k.0));
        let rings: BTreeSet<i64> = osm
            .ways
            .iter()
            .filter(|w| matches!(tag(&w.tags, "junction"), Some("roundabout" | "circular")))
            .map(|w| w.id)
            .collect();
        let roads: Vec<Road<'_>> = links
            .iter()
            .map(|l| Road {
                a: l.a,
                b: l.b,
                two_way: l.ba.is_some(),
                class: l.class,
                highway: &l.highway,
                name: l.name.as_deref(),
                route_ref: l.route_ref.as_deref(),
                ring: l.ways.iter().all(|w| rings.contains(w)),
                len_m: l.len_m,
                pts: &l.pts,
            })
            .collect();
        edge = find_edge(&roads, &in_counties, &contains);
        for (&i, &inner) in &edge.gateways {
            links[i].crosses = true;
            links[i].gateway = Some(inner);
        }
    };
    let cleaned = clean(
        car_drafts,
        prune,
        opts.merge_chains,
        opts.keep_boundary_crossings,
        &outside,
        &mut find_outside_roads,
        &mut car_drops,
    );
    let (car_nodes, ids) = number_nodes(osm, &cleaned.links, &cleaned.core);
    let car_edge = edge_tally(&cleaned.links, &cleaned.core);
    let core = &cleaned.core;
    let is_core =
        |a: NodeKey, b: NodeKey| core.binary_search(&a).is_ok() && core.binary_search(&b).is_ok();
    let car_links: Vec<CarLink> = cleaned
        .links
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, d)| {
            let len_mi = d.len_m / METERS_PER_MILE;
            let fix = |mut x: DirAttrs| {
                if x.time_min > 0.0 {
                    x.free_flow_mph = len_mi / (x.time_min / 60.0);
                }
                x
            };
            CarLink {
                id: i as i64 + 1,
                a_node: ids[&d.a],
                b_node: ids[&d.b],
                length_mi: len_mi,
                class: d.class,
                highway: d.highway,
                name: d.name,
                route_ref: d.route_ref,
                area_type: d.area,
                area_type_defaulted: d.area_from == AreaFrom::Default,
                area_type_from_nearest_zone: d.area_from == AreaFrom::NearestZone,
                terrain: d.terrain,
                inside_region: d.inside,
                core: is_core(d.a, d.b),
                ab: fix(d.ab),
                ba: d.ba.map(fix),
                osm_way_ids: d.ways,
                geometry: d.pts,
                alternating: d.alternating,
                crosses_boundary: d.crosses,
            }
        })
        .collect();
    let car = ModeNetwork {
        mode: Mode::Car,
        cleaning: CleaningReport {
            mode: Mode::Car,
            excluded_ways: excluded_list(car_excl),
            dropped: drop_list(car_drops),
            segments: car_segments,
            links_before_cleaning: cleaned.before,
            final_links: car_links.len() as u64,
            final_nodes: car_nodes.len() as u64,
            components: cleaned.components,
            largest_component_nodes: cleaned.largest,
            blocking_nodes: car_blocking,
            edge_links: car_edge.0,
            edge_length_mi: car_edge.1,
            edge_length_inside_mi: car_edge.2,
        },
        nodes: car_nodes,
        links: car_links,
    };

    let walk = build_path_mode(osm, &ways, &segs, &pass, &blocks, Mode::Walk, opts, prune);
    let bike = build_path_mode(osm, &ways, &segs, &pass, &blocks, Mode::Bike, opts, prune);

    let mut net = RoadNetwork {
        region_name: osm.region_name.clone(),
        car,
        walk,
        bike,
        tag_issues: issues,
        notices: Vec::new(),
        sources: [
            SourceId::FhwaSampleMethodologies,
            SourceId::MtcTravelModelOne,
            SourceId::OsrmProfiles,
            SourceId::OsmWikiLanes,
            SourceId::OsmWikiUsHighways,
            SourceId::BuilderJudgment,
        ]
        .into_iter()
        .map(source)
        .collect(),
        osm_data_timestamp: osm.source.data_timestamp_utc.clone(),
        osm_attribution: osm.attribution.clone(),
        osm_license: osm.license.clone(),
        options: opts.clone(),
        typical_speeds: typical,
        boundary_crossings: Vec::new(),
        outside_roads: OutsideRoads::default(),
    };
    if let Some(r) = region {
        let gateways: Vec<Option<i64>> = cleaned
            .links
            .iter()
            .map(|l| l.gateway.map(|k| ids[&k]))
            .collect();
        let outside: BTreeSet<i64> = edge
            .nodes
            .iter()
            .filter_map(|k| ids.get(k).copied())
            .collect();
        net.boundary_crossings = boundary_crossings(&net.car, r, &gateways, &outside);
        let of_area = |n: i64| outside.contains(&n) || r.in_polygon(node_point(&net.car, n));
        net.outside_roads = OutsideRoads {
            links: net
                .car
                .links
                .iter()
                .zip(&gateways)
                .filter(|(l, g)| {
                    // A link can touch the outside at one point only and
                    // have both ends in the counties.
                    g.is_none()
                        && (outside.contains(&l.a_node)
                            || outside.contains(&l.b_node)
                            || (l.crosses_boundary && takes_station(l.class)))
                        && of_area(l.a_node)
                        && of_area(l.b_node)
                })
                .map(|(l, _)| l.id)
                .collect(),
            stretches: edge.stretches,
            ending: edge.ending,
        };
    }
    net.notices = crate::report::build_notices(&net, region.is_some());
    if opts.volume_delay != VolumeDelayCurves::Bpr {
        net.set_volume_delay_curves(opts.volume_delay);
    }
    net
}

/// Notice topic of [`VolumeDelayCurves::Mtc`].
pub const MTC_CURVES_TOPIC: &str = "volume-delay curves";

fn mtc_curves_notice(links: &[CarLink]) -> Notice {
    let (mut ak, mut bpr) = (0usize, 0usize);
    for l in links {
        if l.ab.akcelik.is_some() {
            ak += 1;
        } else {
            bpr += 1;
        }
    }
    Notice::info(
        MTC_CURVES_TOPIC,
        format!(
            "Road links use Travel Model One's volume-delay curves by facility type              (SpeedFlowCurve.block and FreeFlowSpeed.block, commit 69217ac3): freeways              take its freeway BPR curve, 1 + 0.20 x ((V/C)/0.75)^6, and expressways,              ramps, arterials, collectors, and local streets its Akcelik curve with its              critical speeds by area type and facility type; zone connectors keep their              free-flow time. {ak} links take the Akcelik curve and {bpr} the freeway              curve. Local streets use MTC's collector values, because MTC has no local              street class. The assignment picks each link's curve separately, which              AequilibraE, the source of the assignment code, does not do: each curve              is AequilibraE's, proven against it, but a network that mixes them has no              reference run to compare with. Results remain uncalibrated."
        ),
        Some(SourceId::MtcTravelModelOne),
    )
}

fn node_point(car: &ModeNetwork<CarLink>, id: i64) -> LonLat {
    let n = car.node(id);
    LonLat {
        lon: n.lon,
        lat: n.lat,
    }
}

/// The car links by which roads leave the study area ([`BoundaryCrossing`]),
/// in link order. `gateways` gives the inner end of each link of a class that
/// external stations take ([`crate::outside`]). Ramps and local streets are
/// listed where they cross the counties' outline. A link merged from segments
/// that leave and come back has both ends on one side and is not listed.
fn boundary_crossings(
    car: &ModeNetwork<CarLink>,
    region: &RegionShape,
    gateways: &[Option<i64>],
    outside: &BTreeSet<i64>,
) -> Vec<BoundaryCrossing> {
    let mut out = Vec::new();
    for (l, gateway) in car.links.iter().zip(gateways) {
        if !l.crosses_boundary || l.geometry.len() < 2 {
            continue;
        }
        let a_in = region.in_polygon(node_point(car, l.a_node));
        let across = a_in != region.in_polygon(node_point(car, l.b_node));
        let from_a = match gateway {
            Some(n) => *n == l.a_node,
            None if across && !takes_station(l.class) => a_in,
            None => continue,
        };
        let (inner, outer) = if from_a {
            (l.a_node, l.b_node)
        } else {
            (l.b_node, l.a_node)
        };
        let point = if across && a_in == from_a {
            let side: Vec<bool> = l.geometry.iter().map(|p| region.in_polygon(*p)).collect();
            let k = (1..side.len())
                .find(|&k| side[k] != side[k - 1])
                .unwrap_or(1);
            let (p, q) = (l.geometry[k - 1], l.geometry[k]);
            LonLat {
                lon: 0.5 * (p.lon + q.lon),
                lat: 0.5 * (p.lat + q.lat),
            }
        } else {
            node_point(car, inner)
        };
        out.push(BoundaryCrossing {
            link_id: l.id,
            inner_node: inner,
            outer_node: outer,
            point,
            from_outside_stretch: outside.contains(&inner),
            outward: (!l.two_way()).then_some(from_a),
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_path_mode(
    osm: &OsmNetworkData,
    ways: &Ways,
    segs: &[Segment],
    pass: &[[Result<Passable, Excluded>; 3]],
    blocks: &[[bool; 3]],
    mode: Mode,
    opts: &BuildOptions,
    prune: bool,
) -> ModeNetwork<PathLink> {
    let mi = match mode {
        Mode::Car => 0,
        Mode::Walk => 1,
        Mode::Bike => 2,
    };
    let block: Vec<bool> = blocks.iter().map(|b| b[mi]).collect();
    let mut excl = ExcludedTally::new();
    let mut drops = DropTally::new();
    let mut seen = vec![false; osm.ways.len()];
    let mut counter = 0u32;
    let mut drafts = Vec::new();
    let mut nseg = 0u64;
    for s in segs {
        let w = &osm.ways[s.way];
        let hw = tag(&w.tags, "highway").unwrap_or("");
        let p = match pass[s.way][mi] {
            Ok(p) => p,
            Err(reason) => {
                tally_excluded(&mut excl, &mut seen, reason, hw, s.way, s.len_m);
                continue;
            }
        };
        if !s.in_buffer {
            tally_drop(
                &mut drops,
                DropStage::OutsideBuffer,
                hw.to_string(),
                s.len_m,
                s.inside,
            );
            continue;
        }
        nseg += 1;
        let list = &ways.nodes[s.way];
        let mut pts: Vec<LonLat> = list[s.from..=s.to]
            .iter()
            .map(|&k| lonlat(osm, k))
            .collect();
        let mut a = key_for(list[s.from], &block, &mut counter);
        let mut b = key_for(list[s.to], &block, &mut counter);
        if !p.forward {
            pts.reverse();
            std::mem::swap(&mut a, &mut b);
        }
        drafts.push(PathDraft {
            a,
            b,
            two_way: p.forward && p.backward,
            len_m: s.len_m,
            inside: s.inside,
            highways: vec![hw.to_string()],
            ways: vec![w.id],
            pts,
        });
    }
    let drafts = if opts.merge_chains {
        merge_chains(drafts)
    } else {
        drafts
    };
    let outside = |k: NodeKey| !osm.nodes[k.0 as usize].in_region;
    let cleaned = clean(
        drafts,
        prune,
        opts.merge_chains,
        false,
        &outside,
        &mut |_| {},
        &mut drops,
    );
    let (nodes, ids) = number_nodes(osm, &cleaned.links, &cleaned.core);
    let edge = edge_tally(&cleaned.links, &cleaned.core);
    let core = &cleaned.core;
    let is_core =
        |a: NodeKey, b: NodeKey| core.binary_search(&a).is_ok() && core.binary_search(&b).is_ok();
    let links: Vec<PathLink> = cleaned
        .links
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, d)| PathLink {
            id: i as i64 + 1,
            a_node: ids[&d.a],
            b_node: ids[&d.b],
            two_way: d.two_way,
            length_mi: d.len_m / METERS_PER_MILE,
            highways: d.highways,
            inside_region: d.inside,
            core: is_core(d.a, d.b),
            osm_way_ids: d.ways,
            geometry: d.pts,
        })
        .collect();
    ModeNetwork {
        mode,
        cleaning: CleaningReport {
            mode,
            excluded_ways: excluded_list(excl),
            dropped: drop_list(drops),
            segments: nseg,
            links_before_cleaning: cleaned.before,
            final_links: links.len() as u64,
            final_nodes: nodes.len() as u64,
            components: cleaned.components,
            largest_component_nodes: cleaned.largest,
            blocking_nodes: block.iter().filter(|&&b| b).count() as u64,
            edge_links: edge.0,
            edge_length_mi: edge.1,
            edge_length_inside_mi: edge.2,
        },
        nodes,
        links,
    }
}

/// Lets tests and callers build a network from a few ways without a data
/// session.
pub fn tags_of(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tarjan_finds_components() {
        // 0 <-> 1 -> 2 <-> 3, and 4 alone.
        let edges = [(0, 1), (1, 0), (1, 2), (2, 3), (3, 2)];
        let n = 5;
        let mut deg = vec![0; n + 1];
        for &(a, _) in &edges {
            deg[a] += 1;
        }
        let mut start = vec![0; n + 1];
        for i in 0..n {
            start[i + 1] = start[i] + deg[i];
        }
        let mut fill = start.clone();
        let mut adj = vec![0; edges.len()];
        for &(a, b) in &edges {
            adj[fill[a]] = b;
            fill[a] += 1;
        }
        let c = scc(n, &start, &adj);
        assert_eq!(c[0], c[1]);
        assert_eq!(c[2], c[3]);
        assert_ne!(c[0], c[2]);
        assert_ne!(c[4], c[0]);
        assert_ne!(c[4], c[2]);
    }
}

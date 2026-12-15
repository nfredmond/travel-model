//! What the app shows about a network: the coverage report (how much of
//! each class rests on tagged values and how much on defaults), the notices,
//! a link table that volumes join to, and GeoJSON for the map.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::build::{CarLink, DirAttrs, DropStage, RoadNetwork};
use crate::defaults::{self, AreaType, CapacityBasis, FacilityClass, LaneDefault, Terrain};
use crate::sources::{Notice, SourceId};
use crate::tags::Mode;

/// Coverage figures for one facility class (or the whole network).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClassCoverage {
    /// Facility class label, or "all".
    pub class: String,
    pub links: u64,
    pub length_mi: f64,
    /// Length times lanes in both directions.
    pub lane_mi: f64,
    /// Share of length whose speed comes from a posted speed tag.
    pub speed_tagged_share: f64,
    /// Share of length whose lane count comes from a lanes tag.
    pub lanes_tagged_share: f64,
    /// Share of length with the default area type (in no area type polygon).
    pub area_type_default_share: f64,
    /// Share of length whose capacity has no published default (`[VERIFY]`).
    pub capacity_unverified_share: f64,
}

/// Coverage report for the car network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoverageReport {
    /// True when only links inside the counties are counted.
    pub inside_region_only: bool,
    pub by_class: Vec<ClassCoverage>,
    pub total: ClassCoverage,
}

#[derive(Default)]
struct Acc {
    links: u64,
    len: f64,
    lane: f64,
    speed: f64,
    lanes: f64,
    area: f64,
    unver: f64,
}

impl Acc {
    fn add(&mut self, l: &CarLink) {
        let m = l.length_mi;
        self.links += 1;
        self.len += m;
        self.lane += m * l.total_lanes();
        if l.speed_tagged() {
            self.speed += m;
        }
        if l.lanes_tagged() {
            self.lanes += m;
        }
        if l.area_type_defaulted {
            self.area += m;
        }
        if l.ab.capacity_basis.needs_verification() {
            self.unver += m;
        }
    }

    fn finish(&self, class: &str) -> ClassCoverage {
        let share = |x: f64| if self.len > 0.0 { x / self.len } else { 0.0 };
        ClassCoverage {
            class: class.into(),
            links: self.links,
            length_mi: self.len,
            lane_mi: self.lane,
            speed_tagged_share: share(self.speed),
            lanes_tagged_share: share(self.lanes),
            area_type_default_share: share(self.area),
            capacity_unverified_share: share(self.unver),
        }
    }
}

/// Coverage of the car network by facility class. Sums run in link order.
pub fn coverage(net: &RoadNetwork, inside_region_only: bool) -> CoverageReport {
    let mut by: BTreeMap<FacilityClass, Acc> = BTreeMap::new();
    let mut all = Acc::default();
    for l in &net.car.links {
        if inside_region_only && !l.inside_region {
            continue;
        }
        by.entry(l.class).or_default().add(l);
        all.add(l);
    }
    CoverageReport {
        inside_region_only,
        by_class: by.iter().map(|(c, a)| a.finish(c.label())).collect(),
        total: all.finish("all"),
    }
}

fn pct(x: f64) -> String {
    format!("{:.1} percent", 100.0 * x)
}

/// The notices for a built network.
pub(crate) fn build_notices(net: &RoadNetwork, has_region: bool) -> Vec<Notice> {
    let mut v = Vec::new();
    let cov = coverage(net, has_region);
    let t = &cov.total;
    let opts = &net.options;
    let scope = if has_region {
        "inside the counties"
    } else {
        "in the network"
    };

    v.push(Notice::info(
        "data",
        format!(
            "Roads, paths, and their tags come from OpenStreetMap as of {} ({}). {}",
            net.osm_data_timestamp, net.osm_attribution, net.osm_license
        ),
        None,
    ));

    // Miles of car links inside the region (or in the network) that meet a test.
    let miles = |f: &dyn Fn(&CarLink) -> bool| -> f64 {
        net.car
            .links
            .iter()
            .filter(|l| (!has_region || l.inside_region) && f(l))
            .map(|l| l.length_mi)
            .sum()
    };

    // Speeds.
    let posted_share = t.speed_tagged_share;
    let typical_mi = miles(&|l| {
        matches!(
            l.ab.speed_source,
            crate::build::SpeedSource::TypicalPosted
                | crate::build::SpeedSource::TypicalPostedSignalized
        )
    });
    let table_mi = miles(&|l| l.ab.speed_source == crate::build::SpeedSource::MtcTable);
    v.push(Notice::warning(
        "speed",
        format!(
            "Free-flow speeds: {} of car network length {scope} has a posted speed in \
             OpenStreetMap, converted with FHWA's free-flow speed equations (0.88 x posted + 14 \
             mph above 50 mph posted, 0.79 x posted + 12 mph at or below). A link with no posted \
             speed is assumed to have the typical posted speed of this region's own tagged \
             links of the same facility class, and goes through the same equations ({typical_mi:.1} \
             miles {scope}). Where the region has too few tagged links of a class, and on every \
             ramp with no posted speed, the link takes MTC Travel Model One's free-flow speed \
             for its facility and area type ({table_mi:.1} miles {scope}). These assumed speeds \
             are estimates, not measurements.",
            pct(posted_share),
        ),
        Some(SourceId::FhwaSampleMethodologies),
    ));
    {
        let mut used = String::new();
        let mut unused = String::new();
        for ts in &net.typical_speeds {
            match ts.posted_mph {
                Some(p) => {
                    let _ = write!(
                        used,
                        " {}: {p:.0} mph posted, {:.1} mph free-flow (from {:.1} tagged miles on {} ways);",
                        ts.group_label(),
                        defaults::free_flow_from_posted_mph(p),
                        ts.tagged_miles,
                        ts.tagged_ways
                    );
                }
                None if ts.rural.is_none() => {
                    let _ = write!(
                        unused,
                        " {} ({:.1} tagged miles on {} ways);",
                        ts.class.label(),
                        ts.tagged_miles,
                        ts.tagged_ways
                    );
                }
                None => {}
            }
        }
        v.push(Notice::info(
            "speed",
            format!(
                "Typical posted speeds used for links with no posted speed. Each is the median \
                 posted speed, weighted by length, of the tagged links of that class {scope}. \
                 Links in rural zones and in other zones are taken separately when each group has \
                 at least {} tagged miles on {} ways, else the class as a whole is used.{} {} \
                 In a hold-out test on Chittenden County, Vermont, and Nevada County, California \
                 (2026-11-15), this rule missed the free-flow speed of tagged links by 3.2 and \
                 4.2 mph on average, against 8.5 and 10.3 mph for FHWA's example table and 5.9 \
                 and 9.1 mph for MTC's table. The test cannot score roads with no tag, which may \
                 be slower than tagged roads of the same class.",
                defaults::TYPICAL_SPEED_MIN_MILES,
                defaults::TYPICAL_SPEED_MIN_WAYS,
                if used.is_empty() {
                    " No class had enough tagged links.".to_string()
                } else {
                    used.trim_end_matches(';').to_string() + "."
                },
                if unused.is_empty() {
                    String::new()
                } else {
                    format!(
                        "Classes with too few tagged links, which use MTC's table instead:{}.",
                        unused.trim_end_matches(';')
                    )
                },
            ),
            Some(SourceId::BuilderJudgment),
        ));
        v.push(Notice::info(
            "speed",
            "MTC Travel Model One free-flow speeds used where the region has no typical speed: \
             freeway 65 mph in suburban and rural areas, 60 urban, 55 CBD; expressway 55 rural, \
             50 suburban, 45 urban, 40 CBD; arterial (MTC's major arterial) 40 rural, 35 \
             suburban, 30 urban, 25 CBD; collector and local street (MTC's collector, its lowest \
             class) 35 rural, 30 suburban, 25 urban, 15 CBD. Ramps with no posted speed always \
             use MTC's ramp speed (40 mph rural and suburban, 35 urban, 30 CBD), because speeds \
             tagged on ramps often repeat the freeway's limit.",
            Some(SourceId::MtcTravelModelOne),
        ));
    }
    let ti0 = &net.tag_issues;
    v.push(Notice::info(
        "speed",
        format!(
            "Signal delay: each signalized intersection on a link adds {:.1} seconds in the \
             direction it controls (FHWA defaults: 120-second cycle, green ratio 0.45, \
             uncoordinated actuated signals, delay factor 0.9), on top of a mid-block speed of \
             0.79 x posted + 12 mph. The same rule applies whether the posted speed is tagged or \
             typical; links on MTC's table speed get no signal term. OpenStreetMap maps many \
             intersections with several signal nodes, so signal nodes within {:.0} meters of one \
             another are treated as one intersection and delay a trip once: the extract's {} \
             signal nodes form {} intersections. The distance is this builder's judgment. {} \
             signal node(s) give their direction in the direction key, which is read when \
             traffic_signals:direction is absent, as OSRM does.",
            defaults::signal_delay_s(),
            defaults::SIGNAL_CLUSTER_M,
            ti0.signal_nodes,
            ti0.signal_intersections,
            ti0.signal_direction_key_nodes
        ),
        Some(SourceId::FhwaSampleMethodologies),
    ));

    // Lanes.
    v.push(Notice::warning(
        "lanes",
        format!(
            "Lane counts: {} of car network length {scope} has a lanes tag. The rest uses the \
             OpenStreetMap wiki's assumed counts: one lane each way on two-way primary, \
             secondary, tertiary, and residential roads, one lane on one-way ones, and two lanes \
             on one-way motorway and trunk carriageways.",
            pct(t.lanes_tagged_share)
        ),
        Some(SourceId::OsmWikiLanes),
    ));
    let lane_assumed = |d: LaneDefault| {
        net.car.links.iter().any(|l| {
            l.ab.lane_default == Some(d) || l.ba.as_ref().is_some_and(|b| b.lane_default == Some(d))
        })
    };
    let lane_assumed_mi = |d: LaneDefault| miles(&|l| l.ab.lane_default == Some(d));
    if lane_assumed(LaneDefault::OneEachWayWhereWikiAssumesOne) {
        v.push(Notice::info(
            "lanes",
            format!(
                "Assumption: a two-way unclassified road or track with no lanes tag has one lane \
                 each way ({:.1} miles {scope}). The wiki assumes a single lane shared by both \
                 directions; this builder departs from it because an unclassified road in the \
                 United States is usually an ordinary two-lane minor road.",
                lane_assumed_mi(LaneDefault::OneEachWayWhereWikiAssumesOne)
            ),
            Some(SourceId::BuilderJudgment),
        ));
    }
    if lane_assumed(LaneDefault::TwoWayTrunkOrMotorway) {
        v.push(Notice::info(
            "lanes",
            "Assumption: a two-way trunk road with no lanes tag has one lane each way, like the \
             wiki's primary row, because US trunk roads include ordinary two-lane highways (the \
             wiki's 2021 US guidance shows US 7 in Charlotte, Vermont, as its example). A \
             two-way motorway has two each way.",
            Some(SourceId::BuilderJudgment),
        ));
    }
    if lane_assumed(LaneDefault::NotInWikiTable) {
        v.push(Notice::info(
            "lanes",
            "Assumption: ramps, turn slips, and living streets with no lanes tag have one lane \
             in each direction they allow; the wiki's table does not list them.",
            Some(SourceId::BuilderJudgment),
        ));
    }
    v.push(Notice::info(
        "lanes",
        "Assumption: an odd total lane count on a two-way road with no direction tags counts a \
         center turn lane plus an even split (lanes=3 is one through lane each way, lanes=5 two), \
         because FHWA's capacity equations count through lanes only.",
        Some(SourceId::BuilderJudgment),
    ));
    if ti0.single_lane_two_way_ways > 0 {
        v.push(Notice::warning(
            "lanes",
            format!(
                "{} two-way car way(s) are tagged lanes=1 (single-lane roads and bridges). Each \
                 direction is given one full lane, so their capacity is overstated.",
                ti0.single_lane_two_way_ways
            ),
            Some(SourceId::BuilderJudgment),
        ));
    }

    // Area type and terrain.
    if opts.area_types.is_empty() {
        v.push(Notice::warning(
            "area type",
            format!(
                "No zone area types were supplied, so every link uses the default area type, \
                 {}. Area type sets default capacities and which typical speed a link takes.",
                opts.default_area_type.label()
            ),
            Some(SourceId::BuilderJudgment),
        ));
    } else {
        let nearest: f64 = net
            .car
            .links
            .iter()
            .filter(|l| l.area_type_from_nearest_zone)
            .map(|l| l.length_mi)
            .sum();
        if nearest > 0.0 {
            v.push(Notice::info(
                "area type",
                format!(
                    "{nearest:.1} miles of car links lie in no zone (roads in the buffer outside \
                     the counties, kept so a path may leave and come back). Each takes the area \
                     type of the nearest zone."
                ),
                Some(SourceId::BuilderJudgment),
            ));
        }
    }
    let level_rural = miles(&|l| l.area_type == AreaType::Rural && l.terrain == Terrain::Level);
    let rural_mi = miles(&|l| l.area_type == AreaType::Rural);
    if rural_mi > 0.0 && opts.default_terrain == Terrain::Level {
        v.push(Notice::warning(
            "capacity",
            format!(
                "Terrain: {level_rural:.1} of {rural_mi:.1} rural miles {scope} are treated as \
                 level terrain, the default; terrain is not read from elevation data yet. Under \
                 FHWA's table a rural two-lane road carries 1,100 vehicles per lane per hour on \
                 level terrain, 900 on rolling, and 500 on mountainous, so capacities in hilly \
                 country are overstated.",
            ),
            Some(SourceId::FhwaSampleMethodologies),
        ));
    }

    // Capacity.
    v.push(Notice::info(
        "capacity",
        "Capacities per lane come from FHWA's example table of default capacities by functional \
         class, area type, and terrain (for example 750 vehicles per lane per hour on a suburban \
         two-way arterial, 2,000 on a freeway). Rural roads use the two-lane or multilane highway \
         row by lanes per direction. Elsewhere FHWA's divided and undivided arterial rows differ \
         by a left-turn bay factor; the table does not say how to tell them apart on a map, so \
         by this builder's judgment a one-way carriageway uses the divided row and a two-way \
         road the undivided row.",
        Some(SourceId::FhwaSampleMethodologies),
    ));
    let has_basis = |b: CapacityBasis| {
        net.car.links.iter().any(|l| {
            l.ab.capacity_basis == b || l.ba.as_ref().is_some_and(|d| d.capacity_basis == b)
        })
    };
    if has_basis(CapacityBasis::FhwaFreewayUrbanRowOutsideRural) {
        v.push(Notice::info(
            "capacity",
            "Assumption: suburban and CBD freeways use FHWA's urban freeway capacity (2,000 \
             vehicles per lane per hour); the table gives freeways for rural and urban areas only.",
            Some(SourceId::BuilderJudgment),
        ));
    }
    if has_basis(CapacityBasis::FhwaUrbanCollectorOutsideUrban) {
        v.push(Notice::info(
            "capacity",
            "Assumption: suburban and CBD collectors use FHWA's urban collector capacity (550 \
             vehicles per lane per hour); the table gives collectors for urban areas only.",
            Some(SourceId::BuilderJudgment),
        ));
    }
    if has_basis(CapacityBasis::FhwaRuralHighwayRowForMinorRoad) {
        v.push(Notice::info(
            "capacity",
            "Assumption: rural collectors and local roads use FHWA's rural two-lane or multilane \
             highway capacity, because those equations depend on lanes and terrain, not on \
             functional class.",
            Some(SourceId::BuilderJudgment),
        ));
    }
    let basis_mi = |b: CapacityBasis| miles(&|l| l.ab.capacity_basis == b);
    let local_mi = basis_mi(CapacityBasis::MtcCollectorHeldToCollector);
    if local_mi > 0.0 {
        v.push(Notice::info(
            "capacity",
            format!(
                "Local streets outside rural areas ({local_mi:.1} miles {scope}): neither FHWA's \
                 table nor MTC's has a local-street class. MTC's lowest class, collector, carries \
                 650 vehicles per lane per hour in a CBD, 700 in urban areas, and 900 in suburban \
                 areas; this network's collectors use FHWA's 550. A local street takes the lower \
                 value, {:.0}, so it never carries more than a collector.",
                defaults::local_street_capacity_per_lane(AreaType::Suburban)
            ),
            Some(SourceId::MtcTravelModelOne),
        ));
    }
    let ramp_mi = basis_mi(CapacityBasis::MtcRamp);
    if ramp_mi > 0.0 {
        v.push(Notice::info(
            "capacity",
            format!(
                "Ramps ({ramp_mi:.1} miles {scope}) use MTC Travel Model One's freeway ramp \
                 capacity: 1,550 vehicles per lane per hour (1,500 in a CBD). FHWA's table gives \
                 no ramp capacity."
            ),
            Some(SourceId::MtcTravelModelOne),
        ));
    }
    for (b, what) in [
        (
            CapacityBasis::UnverifiedLocalStreet,
            "non-rural local streets",
        ),
        (CapacityBasis::UnverifiedRamp, "ramps"),
    ] {
        let mi = basis_mi(b);
        if mi > 0.0 {
            v.push(Notice::warning(
                "capacity",
                format!(
                    "[VERIFY: capacity of {what}] {mi:.1} miles {scope} carry a capacity with no \
                     published source, from a network saved by an earlier version. Rebuild the \
                     network."
                ),
                None,
            ));
        }
    }

    // Volume-delay.
    v.push(Notice::info(
        "volume-delay",
        format!(
            "Volume-delay: freeways use MTC Travel Model One's own freeway curve, t = t0 x (1 + \
             {} x ((v/c) / {})^{}), the donor model's. Every other road uses the standard BPR \
             curve, t = t0 x (1 + {} x (v/c)^{}). MTC gives expressways, ramps, arterials, and \
             collectors an Akcelik curve, which the assignment kernel cannot evaluate, so the \
             standard curve stands in. The standard curve was defined for practical capacity \
             (about level of service C); the capacities here are higher, so it gives less delay \
             near capacity than its original definition. FHWA's updated curve (exponent 10) is \
             no longer used: at twice capacity it multiplies travel time by 52 to 206.",
            defaults::MTC_FREEWAY_ALPHA,
            defaults::MTC_FREEWAY_CAPACITY_SHARE,
            defaults::MTC_FREEWAY_BETA,
            defaults::BPR_STANDARD_ALPHA,
            defaults::BPR_STANDARD_BETA
        ),
        Some(SourceId::MtcTravelModelOne),
    ));

    // Classes.
    let trunk_arterial_mi =
        miles(&|l| l.highway == "trunk" && l.class == FacilityClass::Arterial) + 0.0;
    // + 0.0: an empty sum is -0.0, which would print as "-0.0 miles".
    let expressway_mi = miles(&|l| l.class == FacilityClass::Expressway) + 0.0;
    v.push(Notice::info(
        "class",
        format!(
            "Facility classes are this builder's judgment; OpenStreetMap ranks roads by \
             importance, not by functional class. Motorway is a freeway; primary and secondary \
             are arterials; tertiary is a collector; unclassified, residential, and living \
             streets are local streets; freeway and trunk ramps are ramps. Trunk is an arterial \
             unless tagged expressway=yes, because the OpenStreetMap wiki's 2021 US guidance uses \
             trunk for important two-lane rural highways: {trunk_arterial_mi:.1} miles of trunk \
             road {scope} are arterials and {expressway_mi:.1} miles are expressways. A divided, \
             access-controlled trunk road with no expressway tag gets an arterial's capacity, \
             which is too low."
        ),
        Some(SourceId::BuilderJudgment),
    ));

    // What is not modeled, with the miles left out.
    let left_out = |reason: crate::tags::Excluded, highway: Option<&str>| -> (u64, f64) {
        net.car
            .cleaning
            .excluded_ways
            .iter()
            .filter(|e| e.reason == reason && highway.is_none_or(|h| e.highway == h))
            .fold((0, 0.0), |a, e| (a.0 + e.ways, a.1 + e.length_mi))
    };
    let service = left_out(crate::tags::Excluded::HighwayValue, Some("service"));
    let track = left_out(crate::tags::Excluded::HighwayValue, Some("track"));
    let closed = left_out(crate::tags::Excluded::Access, None);
    let reversible = left_out(crate::tags::Excluded::Reversible, None);
    let open_tracks: Vec<&CarLink> = net
        .car
        .links
        .iter()
        .filter(|l| l.highway == "track")
        .collect();
    v.push(Notice::warning(
        "not modeled",
        format!(
            "Not in the car network (miles are for the whole OpenStreetMap extract, buffer \
             included): service roads such as driveways, parking aisles, and alleys ({} ways, \
             {:.1} miles; zone connectors stand in for local access); roads closed by an access \
             tag such as private ({} ways, {:.1} miles); tracks with no tag that opens them to \
             motor vehicles ({} ways, {:.1} miles); paths; and reversible lanes ({} ways, {:.1} \
             miles). Tracks tagged open to motor vehicles are in the network as local roads at \
             OSRM's default speed of {} km/h ({:.1} mph) unless they carry a posted speed: {} \
             link(s), {:.1} miles. Not modeled: turn restrictions (OpenStreetMap relations are \
             not extracted yet), ferries, gate delays, toll and HOV rules, vehicle height, width, \
             and weight limits, and limits on through traffic (roads tagged destination-only \
             carry through traffic in the model).",
            service.0,
            service.1,
            closed.0,
            closed.1,
            track.0,
            track.1,
            reversible.0,
            reversible.1,
            defaults::OSRM_DEFAULT_SPEED_KMH,
            defaults::osrm_default_speed_mph(),
            open_tracks.len(),
            open_tracks.iter().map(|l| l.length_mi).sum::<f64>(),
        ),
        Some(SourceId::OsrmProfiles),
    ));
    let alternating: Vec<&CarLink> = net.car.links.iter().filter(|l| l.alternating).collect();
    if !alternating.is_empty() {
        v.push(Notice::info(
            "direction",
            format!(
                "{} link(s), {:.2} miles, are one-lane sections where traffic alternates under \
                 signal control (oneway=alternating), such as one-lane bridges. They are open in \
                 both directions at {} times the road's free-flow speed, the factor OSRM uses for \
                 the wait and the restart.",
                alternating.len(),
                alternating.iter().map(|l| l.length_mi).sum::<f64>(),
                crate::tags::ALTERNATING_SPEED_FACTOR
            ),
            Some(SourceId::OsrmProfiles),
        ));
    }
    v.push(Notice::info(
        "walk and bicycle",
        "Walk and bicycle networks follow OSRM's foot and bicycle profiles, with two changes. \
         Trunk roads not tagged expressway=yes are open to walking and cycling, because US \
         trunk roads include ordinary two-lane highways. Riders may not push a bicycle the wrong \
         way on a one-way street, so bicycle distances follow riding rules. Roads whose sidewalk \
         or bike path is mapped as a separate way stay open; the distance difference is small.",
        Some(SourceId::OsrmProfiles),
    ));
    let (cyc_ways, cyc_mi) = net
        .walk
        .cleaning
        .excluded_ways
        .iter()
        .filter(|e| e.reason == crate::tags::Excluded::HighwayValue && e.highway == "cycleway")
        .fold((0u64, 0.0), |a, e| (a.0 + e.ways, a.1 + e.length_mi));
    if cyc_ways > 0 {
        v.push(Notice::warning(
            "walk and bicycle",
            format!(
                "{cyc_ways} cycleway way(s), {cyc_mi:.1} miles in the extract, carry no foot tag \
                 and are closed to walking, as in OSRM's foot profile. In the United States most \
                 shared-use paths allow walking, so walk distances along such paths are \
                 overstated where the path is tagged as a cycleway with no foot tag."
            ),
            Some(SourceId::OsrmProfiles),
        ));
    }
    let foot_mi: f64 = net
        .bike
        .links
        .iter()
        .filter(|l| {
            l.highways
                .iter()
                .any(|h| matches!(h.as_str(), "footway" | "pedestrian" | "steps"))
        })
        .map(|l| l.length_mi)
        .sum();
    if foot_mi > 0.0 {
        v.push(Notice::info(
            "walk and bicycle",
            format!(
                "The bicycle network includes {foot_mi:.1} miles of footways, pedestrian streets, \
                 and steps, where OSRM has a rider push the bicycle. Bicycle distance counts \
                 them like any other link."
            ),
            Some(SourceId::OsrmProfiles),
        ));
    }

    // Tag issues.
    let ti = &net.tag_issues;
    if ti.maxspeed_unreadable_ways > 0 {
        v.push(Notice::info(
            "speed",
            format!(
                "{} car way(s) carry a maxspeed value with no number this builder reads (such as \
                 a zone code like US:urban, none, or signals); they use default speeds.",
                ti.maxspeed_unreadable_ways
            ),
            None,
        ));
    }
    if ti.maxspeed_bare_number_ways > 0 {
        v.push(Notice::info(
            "speed",
            format!(
                "{} car way(s) carry a maxspeed with no unit. OpenStreetMap defines a bare number \
                 as km/h, and it is read that way; in the United States it is sometimes a speed \
                 in mph entered without its unit, which would make those links too slow.",
                ti.maxspeed_bare_number_ways
            ),
            None,
        ));
    }
    if ti.maxspeed_list_ways > 0 {
        v.push(Notice::info(
            "speed",
            format!(
                "{} car way(s) list several maxspeed values; the first is used.",
                ti.maxspeed_list_ways
            ),
            None,
        ));
    }
    if ti.untagged_ramps > 0 {
        v.push(Notice::info(
            "direction",
            format!(
                "{} ramp way(s) have no oneway tag and are treated as two-way, as OSRM does.",
                ti.untagged_ramps
            ),
            Some(SourceId::OsrmProfiles),
        ));
    }

    // Cleaning.
    for m in [Mode::Car, Mode::Walk, Mode::Bike] {
        let c = match m {
            Mode::Car => &net.car.cleaning,
            Mode::Walk => &net.walk.cleaning,
            Mode::Bike => &net.bike.cleaning,
        };
        let mut by_stage: BTreeMap<DropStage, (u64, f64, f64)> = BTreeMap::new();
        for d in &c.dropped {
            let e = by_stage.entry(d.stage).or_default();
            e.0 += d.links;
            e.1 += d.length_mi;
            e.2 += d.length_inside_mi;
        }
        let mut s = String::new();
        for (stage, (n, mi, inside)) in &by_stage {
            let _ = write!(
                s,
                " {}: {n} link(s), {mi:.1} miles ({inside:.1} inside the counties);",
                stage.label()
            );
        }
        let edge = if c.edge_links > 0 {
            format!(
                " {} link(s), {:.1} miles ({:.1} inside the counties), run off the edge of the \
                 extract (such as a freeway carriageway past the last interchange); they are \
                 kept for the map and for external stations, but no trip between zones can use \
                 them, so they show no volume until trips to and from outside the region are \
                 modeled.",
                c.edge_links, c.edge_length_mi, c.edge_length_inside_mi
            )
        } else {
            String::new()
        };
        v.push(Notice::info(
            "cleaning",
            format!(
                "The {} network keeps {} links and {} nodes, built around the largest of {} \
                 strongly connected parts.{}{edge}",
                m.label(),
                c.final_links,
                c.final_nodes,
                c.components,
                if s.is_empty() {
                    " Nothing was dropped.".to_string()
                } else {
                    format!(" Dropped:{}.", s.trim_end_matches(';'))
                }
            ),
            None,
        ));
    }
    if has_region {
        v.push(Notice::info(
            "cleaning",
            "Roads outside the counties stay in the network when they connect two parts of it \
             (within the buffer the OpenStreetMap extract covers), so a path may leave the county \
             and come back. Dead-end spurs outside are removed. Links outside are marked \
             inside_region = false; summaries of the region leave them out.",
            Some(SourceId::BuilderJudgment),
        ));
    }
    v
}

fn dir_cols(d: Option<&DirAttrs>) -> [String; 14] {
    match d {
        None => Default::default(),
        Some(d) => [
            format!("{}", d.free_flow_mph),
            format!("{}", d.time_min),
            format!("{:?}", d.speed_source),
            d.posted_mph.map(|v| v.to_string()).unwrap_or_default(),
            d.signals.to_string(),
            d.lanes.to_string(),
            d.lanes_tagged.to_string(),
            d.capacity_per_lane_vph.to_string(),
            d.capacity_vph.to_string(),
            format!("{:?}", d.capacity_basis),
            d.bpr_alpha.to_string(),
            d.bpr_beta.to_string(),
            d.lane_default.map(|x| format!("{x:?}")).unwrap_or_default(),
            d.assumed_posted_mph
                .map(|v| v.to_string())
                .unwrap_or_default(),
        ],
    }
}

const DIR_FIELDS: [&str; 14] = [
    "free_flow_mph",
    "time_min",
    "speed_source",
    "posted_mph",
    "signals",
    "lanes",
    "lanes_tagged",
    "capacity_per_lane_vph",
    "capacity_vph",
    "capacity_basis",
    "bpr_alpha",
    "bpr_beta",
    "lane_default",
    "assumed_posted_mph",
];

/// The car link table as CSV, one row per link ID (the key volumes join
/// to). AB columns describe travel from `a_node` to `b_node`; BA columns are
/// empty on one-way links.
pub fn car_link_table_csv(net: &RoadNetwork) -> String {
    let mut w = csv::Writer::from_writer(Vec::new());
    let mut header: Vec<String> = [
        "link_id",
        "a_node",
        "b_node",
        "two_way",
        "class",
        "highway",
        "name",
        "ref",
        "length_mi",
        "area_type",
        "area_type_defaulted",
        "terrain",
        "inside_region",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for p in ["ab", "ba"] {
        for f in DIR_FIELDS {
            header.push(format!("{p}_{f}"));
        }
    }
    header.push("osm_way_ids".into());
    w.write_record(&header).expect("write to memory");
    for l in &net.car.links {
        let mut row: Vec<String> = vec![
            l.id.to_string(),
            l.a_node.to_string(),
            l.b_node.to_string(),
            l.two_way().to_string(),
            l.class.label().into(),
            l.highway.clone(),
            l.name.clone().unwrap_or_default(),
            l.route_ref.clone().unwrap_or_default(),
            l.length_mi.to_string(),
            l.area_type.label().into(),
            l.area_type_defaulted.to_string(),
            l.terrain.label().into(),
            l.inside_region.to_string(),
        ];
        row.extend(dir_cols(Some(&l.ab)));
        row.extend(dir_cols(l.ba.as_ref()));
        row.push(
            l.osm_way_ids
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(";"),
        );
        w.write_record(&row).expect("write to memory");
    }
    String::from_utf8(w.into_inner().expect("flush to memory")).expect("CSV is UTF-8")
}

fn round7(x: f64) -> f64 {
    (x * 1e7).round() / 1e7
}

fn round3(x: f64) -> f64 {
    (x * 1e3).round() / 1e3
}

/// The car links as a GeoJSON FeatureCollection (WGS84 longitude and
/// latitude), with class, speed, lanes, capacity, and the tagged-or-default
/// flags. `extra` adds numeric columns indexed by link ID minus one (for
/// example assigned volumes). The collection carries the OpenStreetMap
/// attribution and license, which must travel with any copy.
pub fn car_links_geojson(net: &RoadNetwork, extra: &[(&str, &[f64])]) -> String {
    let feats: Vec<Value> = net
        .car
        .links
        .iter()
        .map(|l| {
            let coords: Vec<Value> = l
                .geometry
                .iter()
                .map(|p| json!([round7(p.lon), round7(p.lat)]))
                .collect();
            let ba = l.ba.as_ref();
            let mut props = json!({
                "link_id": l.id,
                "a_node": l.a_node,
                "b_node": l.b_node,
                "class": l.class.label(),
                "highway": l.highway,
                "name": l.name,
                "ref": l.route_ref,
                "two_way": l.two_way(),
                "length_mi": round3(l.length_mi),
                "speed_ab_mph": round3(l.ab.free_flow_mph),
                "speed_ba_mph": ba.map(|d| round3(d.free_flow_mph)),
                "speed_tagged": l.speed_tagged(),
                "speed_source": l.ab.speed_source.label(),
                "posted_mph": l.ab.posted_mph,
                "lanes_ab": l.ab.lanes,
                "lanes_ba": ba.map(|d| d.lanes),
                "lanes_tagged": l.lanes_tagged(),
                "capacity_ab_vph": l.ab.capacity_vph,
                "capacity_ba_vph": ba.map(|d| d.capacity_vph),
                "capacity_unverified": l.ab.capacity_basis.needs_verification(),
                "bpr_alpha": l.ab.bpr_alpha,
                "bpr_beta": l.ab.bpr_beta,
                "area_type": l.area_type.label(),
                "area_type_defaulted": l.area_type_defaulted,
                "terrain": l.terrain.label(),
                "inside_region": l.inside_region,
                "osm_way_ids": l.osm_way_ids,
            });
            for (name, vals) in extra {
                props[*name] = json!(vals.get((l.id - 1) as usize).copied());
            }
            json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": coords},
                "properties": props,
            })
        })
        .collect();
    let fc = json!({
        "type": "FeatureCollection",
        "attribution": net.osm_attribution,
        "license": net.osm_license,
        "osm_data_timestamp": net.osm_data_timestamp,
        "features": feats,
    });
    serde_json::to_string(&fc).expect("JSON serializes")
}

/// Plain-text coverage table for logs and reports.
pub fn coverage_text(c: &CoverageReport) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{:<11} {:>6} {:>9} {:>9} {:>12} {:>12} {:>12} {:>12}",
        "class",
        "links",
        "miles",
        "lane-mi",
        "speed tagged",
        "lanes tagged",
        "area default",
        "cap VERIFY"
    );
    for r in c.by_class.iter().chain(std::iter::once(&c.total)) {
        let _ = writeln!(
            s,
            "{:<11} {:>6} {:>9.1} {:>9.1} {:>11.1}% {:>11.1}% {:>11.1}% {:>11.1}%",
            r.class,
            r.links,
            r.length_mi,
            r.lane_mi,
            100.0 * r.speed_tagged_share,
            100.0 * r.lanes_tagged_share,
            100.0 * r.area_type_default_share,
            100.0 * r.capacity_unverified_share
        );
    }
    s
}

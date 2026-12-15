//! Regression tests for defects found in review: each test failed before its fix.
//! Small hand-built OpenStreetMap networks; the expected values are worked out by hand.

use tm_data::geo::RegionShape;
use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader, compute_coverage};
use tm_roadnet::{
    AreaType, AreaTypeZone, BuildOptions, ConnectorOptions, FacilityClass, LinkTimes, LonLat, Mode,
    Polygon, SpeedSource, ZoneInput, build_network, connect_zones,
};

const D: f64 = 0.005;
const LON0: f64 = -73.20;
const LAT0: f64 = 44.50;

fn pos(r: f64, c: f64) -> LonLat {
    LonLat {
        lon: LON0 + c * D,
        lat: LAT0 + r * D,
    }
}

#[derive(Default)]
struct Toy {
    nodes: Vec<OsmNode>,
    ways: Vec<OsmWay>,
}

impl Toy {
    fn node(&mut self, id: i64, p: LonLat, in_region: bool, tags: &[(&str, &str)]) {
        self.nodes.push(OsmNode {
            id,
            version: Some(1),
            lat_e7: (p.lat * 1e7).round() as i32,
            lon_e7: (p.lon * 1e7).round() as i32,
            in_region,
            tags: tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        });
    }
    fn way(&mut self, id: i64, nodes: &[i64], tags: &[(&str, &str)]) {
        self.ways.push(OsmWay {
            id,
            version: Some(1),
            node_ids: nodes.to_vec(),
            tags: tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        });
    }
    fn finish(mut self) -> OsmNetworkData {
        self.nodes.sort_by_key(|n| n.id);
        self.ways.sort_by_key(|w| w.id);
        let big = RegionShape::new(
            &[vec![
                LonLat {
                    lon: -75.0,
                    lat: 43.0,
                },
                LonLat {
                    lon: -71.0,
                    lat: 43.0,
                },
                LonLat {
                    lon: -71.0,
                    lat: 46.0,
                },
                LonLat {
                    lon: -75.0,
                    lat: 46.0,
                },
            ]],
            0.0,
        )
        .unwrap();
        let coverage = compute_coverage(&self.nodes, &self.ways, &big);
        OsmNetworkData {
            source: OsmSource {
                extract_id: "toy".into(),
                extract_name: "toy".into(),
                extract_method: "built by hand".into(),
                pbf_url: String::new(),
                file_url: String::new(),
                data_timestamp_utc: "2026-11-15T00:00:00Z".into(),
                timestamp_method: "fixed".into(),
                header: PbfHeader::default(),
                pbf_size_bytes: 0,
                pbf_sha256: String::new(),
                md5_verified: false,
                retrieved_utc: "2026-11-15T00:00:00Z".into(),
            },
            region_name: "Review Toy".into(),
            counties: vec!["99999".into()],
            boundary_year: 2026,
            buffer_m: 5000.0,
            nodes: self.nodes,
            ways: self.ways,
            missing_node_refs: 0,
            undecodable_tag_elements: 0,
            pbf_passes: 2,
            coverage,
            attribution: tm_data::osm::OSM_ATTRIBUTION.into(),
            license: tm_data::osm::OSM_LICENSE.into(),
        }
    }
}

fn zone(id: i64, p: LonLat) -> ZoneInput {
    ZoneInput {
        id,
        centroid: p,
        polygon: None,
    }
}

fn osm_of(net: &tm_roadnet::RoadNetwork, node_id: i64) -> i64 {
    net.car.node(node_id).osm_node_id
}

/// Three nodes in a row, a local street then a collector, with a zone at
/// each end. Links are drawn west to east.
fn two_link_model() -> (tm_roadnet::RoadNetwork, tm_roadnet::ZoneModel) {
    let mut t = Toy::default();
    t.node(1, pos(0.0, 0.0), true, &[]);
    t.node(2, pos(0.0, 4.0), true, &[]);
    t.node(3, pos(0.0, 8.0), true, &[]);
    t.way(10, &[1, 2], &[("highway", "residential")]);
    t.way(11, &[2, 3], &[("highway", "tertiary")]);
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    let zones = vec![zone(1, pos(0.0, 0.0)), zone(2, pos(0.0, 8.0))];
    let zm = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
    (net, zm)
}

/// Finding 4: link times that are not a number, negative, or infinite are
/// refused; they used to become 0.00001 minutes.
#[test]
fn car_skims_refuse_bad_link_times() {
    let (net, zm) = two_link_model();
    let n = net.car.links.len();
    for bad in [f64::NAN, -5.0, f64::INFINITY, f64::NEG_INFINITY] {
        let r = zm.car_skims(&LinkTimes {
            ab_min: vec![bad; n],
            ba_min: vec![1.0; n],
        });
        assert!(r.is_err(), "A to B time {bad} must be refused");
        let r = zm.car_skims(&LinkTimes {
            ab_min: vec![1.0; n],
            ba_min: vec![bad; n],
        });
        assert!(
            r.is_err(),
            "B to A time {bad} on a two-way link must be refused"
        );
        let r = zm.car_path(
            0,
            1,
            Some(&LinkTimes {
                ab_min: vec![bad; n],
                ba_min: vec![1.0; n],
            }),
        );
        assert!(r.is_err(), "car_path must refuse time {bad}");
    }
    // Zero is allowed and floored, as zero-length links are when built.
    let s = zm
        .car_skims(&LinkTimes {
            ab_min: vec![0.0; n],
            ba_min: vec![0.0; n],
        })
        .unwrap();
    assert!(s.time(0, 1) > 0.0 && s.time(0, 1) < 0.001);
}

/// car_skims applies ab_min to travel from A to B and ba_min to the other
/// direction (a swap passed every earlier test).
#[test]
fn car_skims_keep_directions_apart() {
    let (net, zm) = two_link_model();
    let n = net.car.links.len();
    for l in &net.car.links {
        assert!(net.car.node(l.a_node).lon < net.car.node(l.b_node).lon);
    }
    let s = zm
        .car_skims(&LinkTimes {
            ab_min: vec![1.0; n],
            ba_min: vec![100.0; n],
        })
        .unwrap();
    assert!(
        (s.time(0, 1) - 2.0).abs() < 0.01,
        "west to east uses ab: {}",
        s.time(0, 1)
    );
    assert!(
        (s.time(1, 0) - 200.0).abs() < 0.01,
        "east to west uses ba: {}",
        s.time(1, 0)
    );
    let path = zm
        .car_path(
            1,
            0,
            Some(&LinkTimes {
                ab_min: vec![1.0; n],
                ba_min: vec![100.0; n],
            }),
        )
        .unwrap();
    assert_eq!(path.len(), 2);
    assert!(
        path.iter().all(|(_, fwd)| !fwd),
        "east to west travels B to A"
    );
}

fn tags_of(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Finding 3: a one-lane section with signal-controlled alternating traffic
/// (`oneway=alternating`) stays in the car network, open both ways and
/// slower; it used to be removed, cutting the road in two.
#[test]
fn alternating_one_lane_bridge_stays_in_the_network() {
    let p = tm_roadnet::tags::car_passable(&tags_of(&[
        ("highway", "secondary"),
        ("oneway", "alternating"),
    ]))
    .expect("alternating traffic is passable");
    assert!(p.forward && p.backward);
    assert!(
        tm_roadnet::tags::car_passable(&tags_of(&[
            ("highway", "secondary"),
            ("oneway", "reversible")
        ]))
        .is_err(),
        "reversible lanes stay out"
    );
    let mut t = Toy::default();
    for k in 0..6 {
        t.node(1 + k, pos(0.0, k as f64), true, &[]);
    }
    t.node(10, pos(1.0, 0.0), true, &[]);
    t.node(11, pos(1.0, 5.0), true, &[]);
    t.way(
        100,
        &[1, 2, 3],
        &[("highway", "secondary"), ("name", "River Rd")],
    );
    t.way(
        101,
        &[3, 4],
        &[
            ("highway", "secondary"),
            ("name", "River Rd"),
            ("oneway", "alternating"),
            ("bridge", "yes"),
        ],
    );
    t.way(
        102,
        &[4, 5, 6],
        &[("highway", "secondary"), ("name", "River Rd")],
    );
    t.way(103, &[1, 10], &[("highway", "residential")]);
    t.way(104, &[6, 11], &[("highway", "residential")]);
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    assert_eq!(
        net.car.cleaning.components, 1,
        "the bridge joins both sides"
    );
    let bridge = net
        .car
        .links
        .iter()
        .find(|l| l.osm_way_ids == vec![101])
        .expect("the bridge is a link of its own");
    let plain = net
        .car
        .links
        .iter()
        .find(|l| l.osm_way_ids == vec![100])
        .unwrap();
    assert!(bridge.two_way() && bridge.alternating && !plain.alternating);
    let per_mile = |l: &tm_roadnet::CarLink| l.ab.time_min / l.length_mi;
    assert!(
        (per_mile(bridge) / per_mile(plain) - 2.5).abs() < 1e-9,
        "alternating traffic runs at 0.4 of the road's speed: {}",
        per_mile(bridge) / per_mile(plain)
    );
    assert!(
        net.notices
            .iter()
            .any(|n| n.message.contains("alternating") && n.message.contains("1 link")),
        "the planner is told"
    );
}

/// Finding 9: a track tagged open to motor vehicles is in the car network
/// (OSRM routes it at its default speed); an untagged track is not.
#[test]
fn track_open_to_motor_vehicles_is_in_the_car_network() {
    use tm_roadnet::tags::{Excluded, car_passable};
    assert!(car_passable(&tags_of(&[("highway", "track"), ("motor_vehicle", "yes")])).is_ok());
    assert!(car_passable(&tags_of(&[("highway", "track"), ("access", "permissive")])).is_ok());
    assert_eq!(
        car_passable(&tags_of(&[("highway", "track")])),
        Err(Excluded::HighwayValue)
    );
    assert_eq!(
        car_passable(&tags_of(&[
            ("highway", "track"),
            ("motor_vehicle", "private")
        ])),
        Err(Excluded::HighwayValue)
    );
    assert_eq!(
        car_passable(&tags_of(&[
            ("highway", "footway"),
            ("motor_vehicle", "yes")
        ])),
        Err(Excluded::HighwayValue),
        "only tracks are opened this way"
    );
    // A hamlet reached only by a forest road tagged open to motor vehicles.
    let mut t = Toy::default();
    for k in 0..5 {
        t.node(1 + k, pos(0.0, k as f64), true, &[]);
    }
    t.node(10, pos(1.0, 0.0), true, &[]);
    t.node(11, pos(1.0, 4.0), true, &[]);
    t.way(
        100,
        &[1, 2],
        &[("highway", "residential"), ("name", "Town St")],
    );
    t.way(
        101,
        &[2, 3, 4],
        &[("highway", "track"), ("motor_vehicle", "yes")],
    );
    t.way(
        102,
        &[4, 5],
        &[("highway", "residential"), ("name", "Hamlet Rd")],
    );
    t.way(103, &[1, 10], &[("highway", "residential")]);
    t.way(104, &[5, 11], &[("highway", "residential")]);
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    assert_eq!(net.car.cleaning.components, 1);
    let track = net
        .car
        .links
        .iter()
        .find(|l| l.highway == "track")
        .expect("the track is a car link");
    assert_eq!(track.class, tm_roadnet::FacilityClass::Local);
    assert_eq!(track.ab.speed_source, tm_roadnet::SpeedSource::OsrmDefault);
    assert!((track.ab.free_flow_mph - 10.0 / 1.609344).abs() < 1e-9);
    assert!(
        net.notices
            .iter()
            .any(|n| n.topic == "not modeled" && n.message.contains("track")),
        "a notice gives the miles left out and the tracks let in"
    );
}

/// Finding 7: `direction=forward` on a signal node is read when
/// `traffic_signals:direction` is absent, as OSRM does.
#[test]
fn signal_direction_key_is_read() {
    use tm_roadnet::tags::{SignalDir, signal};
    assert_eq!(
        signal(&tags_of(&[
            ("highway", "traffic_signals"),
            ("direction", "forward")
        ])),
        Some(SignalDir::Forward)
    );
    assert_eq!(
        signal(&tags_of(&[
            ("highway", "traffic_signals"),
            ("direction", "forward"),
            ("traffic_signals:direction", "backward")
        ])),
        Some(SignalDir::Backward),
        "traffic_signals:direction wins"
    );
    assert_eq!(
        signal(&tags_of(&[
            ("highway", "traffic_signals"),
            ("direction", "both")
        ])),
        Some(SignalDir::Both)
    );
}

/// Finding 2: the largest connected part is kept even when smaller parts
/// that run off the edge of the buffer together hold more nodes. The island
/// used to be dropped and the fragments kept, leaving no usable node.
#[test]
fn largest_part_is_kept_when_fragments_run_off_the_buffer() {
    let mut t = Toy::default();
    // Island: 5 intersections, all inside the buffer.
    for k in 0..6 {
        t.node(100 + k, pos(0.0, k as f64), true, &[]);
    }
    t.way(
        1000,
        &[100, 101, 102],
        &[("highway", "residential"), ("name", "Island Rd")],
    );
    t.way(
        1001,
        &[102, 103, 104, 105],
        &[("highway", "tertiary"), ("name", "Shore Rd")],
    );
    t.way(
        1002,
        &[101, 104],
        &[("highway", "residential"), ("name", "Cross Rd")],
    );
    // Two mainland fragments of 4 nodes, each ending outside the buffer.
    for (base, row) in [(200, 10.0), (300, 20.0)] {
        for k in 0..4 {
            t.node(base + k, pos(row, k as f64), k < 3, &[]);
        }
        let w = base * 10;
        t.way(
            w,
            &[base, base + 1],
            &[("highway", "residential"), ("name", "a")],
        );
        t.way(
            w + 1,
            &[base + 1, base + 2, base + 3],
            &[("highway", "tertiary"), ("name", "b")],
        );
        t.way(
            w + 2,
            &[base, base + 2],
            &[("highway", "residential"), ("name", "c")],
        );
    }
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    let island = net
        .car
        .links
        .iter()
        .filter(|l| l.osm_way_ids.iter().all(|w| (1000..2000).contains(w)))
        .count();
    assert_eq!(island, net.car.links.len(), "only the island is kept");
    assert!(island >= 5);
    assert!(net.car.nodes.iter().all(|n| n.core));
    assert_eq!(net.car.cleaning.largest_component_nodes, 5);
    let zones = vec![zone(1, pos(0.0, 0.0)), zone(2, pos(0.0, 5.0))];
    let zm = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
    assert!(zm.free_flow_skims().unwrap().time(0, 1).is_finite());
}

/// Finding 2: a car network with no node a connector may use is an error,
/// not a model with no connectors and infinite times.
#[test]
fn no_eligible_car_node_is_an_error() {
    let mut t = Toy::default();
    t.node(1, pos(0.0, 0.0), true, &[]);
    t.node(2, pos(0.0, 2.0), true, &[]);
    t.node(3, pos(0.0, 4.0), true, &[]);
    t.node(4, pos(1.0, 0.0), true, &[]);
    t.way(
        10,
        &[1, 2, 3],
        &[("highway", "trunk"), ("expressway", "yes")],
    );
    t.way(11, &[1, 4], &[("highway", "footway")]);
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    let zones = vec![zone(1, pos(0.0, 0.0)), zone(2, pos(0.0, 4.0))];
    let err = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap_err();
    assert_eq!(err, tm_roadnet::ZoneError::NoEligibleNode(Mode::Car));
    assert!(err.to_string().contains("car"));
}

/// Finding 8: two two-way ways drawn toward the same node are compared
/// along the direction of travel before they merge.
#[test]
fn head_to_head_ways_merge_only_when_directions_match() {
    let build = |second: [(&str, &str); 2]| {
        let mut t = Toy::default();
        t.node(1, pos(0.0, 0.0), true, &[]); // A
        t.node(2, pos(0.0, 2.0), true, &[]); // N
        t.node(3, pos(0.0, 4.0), true, &[]); // B
        t.node(4, pos(1.0, 0.0), true, &[]);
        t.node(5, pos(1.0, 4.0), true, &[]);
        let base = [
            ("highway", "primary"),
            ("name", "Hill Road"),
            ("lanes", "3"),
        ];
        let mut first = base.to_vec();
        first.extend([("lanes:forward", "2"), ("lanes:backward", "1")]);
        let mut other = base.to_vec();
        other.extend(second);
        t.way(10, &[1, 2], &first); // drawn A to N
        t.way(11, &[3, 2], &other); // drawn B to N
        t.way(12, &[1, 4], &[("highway", "residential")]);
        t.way(13, &[3, 5], &[("highway", "residential")]);
        t.way(14, &[4, 5], &[("highway", "residential")]);
        build_network(&t.finish(), None, &BuildOptions::default())
    };
    // Both ways have two lanes toward N and one away: the road has 2 then 1
    // lane from A to B, so the halves differ and must stay two links.
    let net = build([("lanes:forward", "2"), ("lanes:backward", "1")]);
    let prim: Vec<_> = net
        .car
        .links
        .iter()
        .filter(|l| l.highway == "primary")
        .collect();
    assert_eq!(prim.len(), 2, "different lanes by direction: no merge");
    // The second way has one lane toward N and two away: two lanes all the
    // way from A to B and one all the way back, so the halves merge.
    let net = build([("lanes:forward", "1"), ("lanes:backward", "2")]);
    let prim: Vec<_> = net
        .car
        .links
        .iter()
        .filter(|l| l.highway == "primary")
        .collect();
    assert_eq!(prim.len(), 1, "same lanes along the road: one link");
    let l = prim[0];
    let (from_a, from_b) = if osm_of(&net, l.a_node) == 1 {
        (&l.ab, l.ba.as_ref().unwrap())
    } else {
        (l.ba.as_ref().unwrap(), &l.ab)
    };
    assert_eq!((from_a.lanes, from_b.lanes), (2.0, 1.0));
    assert_eq!(l.osm_way_ids.len(), 2);
}

/// A ladder: 12 rungs of residential street posted at 25 mph (0.49 mile
/// each, 5.9 miles on 12 ways: just over the minimum sample) between two
/// rails of residential street with no posted speed, and a collector with no
/// posted speed off one corner. `signal_at` puts a traffic signal on the
/// west rail at that rung.
fn ladder(signal_at: Option<i64>) -> Toy {
    let mut t = Toy::default();
    for r in 0..12 {
        let sig: &[(&str, &str)] = if signal_at == Some(r) {
            &[("highway", "traffic_signals")]
        } else {
            &[]
        };
        t.node(100 + r, pos(r as f64, 0.0), true, sig);
        t.node(200 + r, pos(r as f64, 2.0), true, &[]);
        t.way(
            1000 + r,
            &[100 + r, 200 + r],
            &[
                ("highway", "residential"),
                ("maxspeed", "25 mph"),
                ("name", "Rung"),
            ],
        );
    }
    let west: Vec<i64> = (0..12).map(|r| 100 + r).collect();
    let east: Vec<i64> = (0..12).map(|r| 200 + r).collect();
    t.way(
        900,
        &west,
        &[("highway", "residential"), ("name", "West Rail")],
    );
    t.way(
        901,
        &east,
        &[("highway", "residential"), ("name", "East Rail")],
    );
    t.node(300, pos(-1.0, -1.0), true, &[]);
    t.way(
        902,
        &[100, 300],
        &[("highway", "tertiary"), ("name", "Corner Rd")],
    );
    t
}

/// Finding 5: a link with no posted speed takes the typical posted speed of
/// the region's tagged links of its class, through FHWA's equation, and a
/// class with too few tagged links takes MTC's table. Connectors run at the
/// same local speed. (The FHWA example table gave these streets 40 mph.)
#[test]
fn untagged_links_take_the_regions_typical_posted_speed() {
    let net = build_network(&ladder(None).finish(), None, &BuildOptions::default());
    let local = net
        .typical_speeds
        .iter()
        .find(|s| s.class == FacilityClass::Local && s.rural == Some(false))
        .unwrap();
    assert_eq!(local.posted_mph, Some(25.0));
    assert_eq!(local.tagged_ways, 12);
    assert!(local.tagged_miles > 5.0 && local.tagged_miles < 6.5);
    let rail = net
        .car
        .links
        .iter()
        .find(|l| l.name.as_deref() == Some("West Rail"))
        .unwrap();
    assert_eq!(rail.ab.speed_source, SpeedSource::TypicalPosted);
    assert_eq!(
        (rail.ab.posted_mph, rail.ab.assumed_posted_mph),
        (None, Some(25.0))
    );
    assert!(
        (rail.ab.free_flow_mph - 31.75).abs() < 1e-9,
        "0.79 x 25 + 12"
    );
    let rung = net
        .car
        .links
        .iter()
        .find(|l| l.name.as_deref() == Some("Rung"))
        .unwrap();
    assert_eq!(rung.ab.speed_source, SpeedSource::Posted);
    assert_eq!(
        (rung.ab.posted_mph, rung.ab.assumed_posted_mph),
        (Some(25.0), None)
    );
    // No collector carries a posted speed: MTC's suburban collector, 30 mph.
    let corner = net
        .car
        .links
        .iter()
        .find(|l| l.name.as_deref() == Some("Corner Rd"))
        .unwrap();
    assert_eq!(corner.ab.speed_source, SpeedSource::MtcTable);
    assert!((corner.ab.free_flow_mph - 30.0).abs() < 1e-9);
    assert_eq!(
        net.default_free_flow_mph(FacilityClass::Local, AreaType::Suburban),
        (31.75, true)
    );
    // The planner sees the values used.
    assert!(net.notices.iter().any(|n| {
        n.message
            .contains("non-rural local: 25 mph posted, 31.8 mph free-flow")
            && n.message.contains("12 ways")
    }));
    // Connectors run at the typical local speed.
    let zones = vec![zone(1, pos(0.2, 0.0)), zone(2, pos(11.0, 2.0))];
    let zm = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
    let c = zm.connectors.iter().find(|c| c.mode == Mode::Car).unwrap();
    assert_eq!(c.speed_mph, Some(31.75));
    assert!((c.time_min.unwrap() - c.length_mi / 31.75 * 60.0).abs() < 1e-12);
}

/// Finding 7: a signal delays a link with no posted speed like one with a
/// posted speed: 16.335 seconds on top of the mid-block speed.
#[test]
fn signals_delay_tagged_and_untagged_links_alike() {
    let net = build_network(&ladder(Some(5)).finish(), None, &BuildOptions::default());
    let node = |osm: i64| {
        net.car
            .nodes
            .iter()
            .find(|n| n.osm_node_id == osm)
            .unwrap()
            .id
    };
    let sig = node(105);
    let mut checked = 0;
    for l in &net.car.links {
        for (toward, d) in [(l.b_node, Some(&l.ab)), (l.a_node, l.ba.as_ref())] {
            let Some(d) = d else { continue };
            if toward == sig {
                assert_eq!(d.signals, 1, "link {} toward the signal", l.id);
                let want = l.length_mi / 31.75 * 60.0 + 16.335 / 60.0;
                assert!((d.time_min - want).abs() < 1e-12);
                assert!(matches!(
                    d.speed_source,
                    SpeedSource::PostedSignalized | SpeedSource::TypicalPostedSignalized
                ));
                checked += 1;
            } else {
                assert_eq!(d.signals, 0);
            }
        }
    }
    assert_eq!(checked, 3, "two rail approaches and one rung approach");
}

/// Finding 7: signal nodes within 40 m of one another are one intersection
/// and delay a trip once; signals a block apart stay separate.
#[test]
fn signal_nodes_of_one_intersection_delay_a_trip_once() {
    let mut t = Toy::default();
    let sig: &[(&str, &str)] = &[("highway", "traffic_signals")];
    let at = |east_m: f64| LonLat {
        lon: LON0 + east_m / (111_195.0 * (LAT0.to_radians()).cos()),
        lat: LAT0,
    };
    // A road running east with signals at 500 m, 520 m (one divided
    // crossing) and 800 m (the next intersection).
    t.node(1, at(0.0), true, &[]);
    t.node(2, at(500.0), true, sig);
    t.node(3, at(520.0), true, sig);
    t.node(4, at(800.0), true, sig);
    t.node(5, at(1300.0), true, &[]);
    t.way(
        10,
        &[1, 2, 3, 4, 5],
        &[
            ("highway", "primary"),
            ("maxspeed", "35 mph"),
            ("name", "Main"),
        ],
    );
    // Cross streets make each signal node a junction.
    for (k, n) in [2i64, 3, 4].into_iter().enumerate() {
        let id = 20 + k as i64;
        t.node(
            id,
            LonLat {
                lon: at(0.0).lon + (n as f64) * 1e-5,
                lat: LAT0 + 0.003,
            },
            true,
            &[],
        );
        let here = match n {
            2 => at(500.0),
            3 => at(520.0),
            _ => at(800.0),
        };
        t.node(
            30 + k as i64,
            LonLat {
                lon: here.lon,
                lat: LAT0 + 0.003,
            },
            true,
            &[],
        );
        t.way(
            40 + k as i64,
            &[n, 30 + k as i64],
            &[("highway", "residential")],
        );
        let _ = id;
    }
    t.way(
        50,
        &[30, 31, 32],
        &[("highway", "residential"), ("name", "Back St")],
    );
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    assert_eq!(net.tag_issues.signal_nodes, 3);
    assert_eq!(net.tag_issues.signal_intersections, 2);
    let by_ends = |a: i64, b: i64| {
        net.car
            .links
            .iter()
            .find(|l| osm_of(&net, l.a_node) == a && osm_of(&net, l.b_node) == b)
            .unwrap_or_else(|| panic!("link {a} to {b}"))
    };
    let (l12, l23, l34, l45) = (by_ends(1, 2), by_ends(2, 3), by_ends(3, 4), by_ends(4, 5));
    let ba = |l: &tm_roadnet::CarLink| l.ba.as_ref().unwrap().signals;
    // Eastbound: pays at 2, not again at 3 (same intersection), pays at 4.
    assert_eq!(
        (
            l12.ab.signals,
            l23.ab.signals,
            l34.ab.signals,
            l45.ab.signals
        ),
        (1, 0, 1, 0)
    );
    // Westbound: pays at 4, at 3, not again at 2.
    assert_eq!((ba(l45), ba(l34), ba(l23), ba(l12)), (1, 1, 0, 0));
    // The short link inside the intersection carries no delay.
    assert!(
        (l23.ab.time_min - l23.length_mi / (0.88 * 35.0 * 0.0 + 0.79 * 35.0 + 12.0) * 60.0).abs()
            < 1e-12
    );
}

/// A stop-line signal on a node inside a link, with a direction tag, delays
/// only the direction it faces (interior signals were untested), and the
/// skim sees each direction's own time (copying A to B values onto B to A
/// passed every earlier test).
#[test]
fn a_directional_signal_inside_a_link_delays_one_direction() {
    let mut t = Toy::default();
    t.node(1, pos(0.0, 0.0), true, &[]);
    t.node(
        2,
        pos(0.0, 1.0),
        true,
        &[
            ("highway", "traffic_signals"),
            ("traffic_signals:direction", "forward"),
        ],
    );
    t.node(3, pos(0.0, 2.0), true, &[]);
    t.node(4, pos(3.0, 0.0), true, &[]);
    t.node(5, pos(3.0, 2.0), true, &[]);
    t.way(
        10,
        &[1, 2, 3],
        &[("highway", "primary"), ("maxspeed", "35 mph")],
    );
    t.way(11, &[1, 4], &[("highway", "residential")]);
    t.way(12, &[3, 5], &[("highway", "residential")]);
    t.way(13, &[4, 5], &[("highway", "residential")]);
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    let l = net
        .car
        .links
        .iter()
        .find(|l| l.highway == "primary")
        .unwrap();
    let ba = l.ba.as_ref().unwrap();
    assert_eq!((osm_of(&net, l.a_node), osm_of(&net, l.b_node)), (1, 3));
    assert_eq!((l.ab.signals, ba.signals), (1, 0));
    assert!((l.ab.time_min - ba.time_min - 16.335 / 60.0).abs() < 1e-12);
    let zones = vec![zone(1, pos(0.0, 0.0)), zone(2, pos(0.0, 2.0))];
    let zm = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
    let s = zm.free_flow_skims().unwrap();
    assert!(
        (s.time(0, 1) - s.time(1, 0) - 16.335 / 60.0).abs() < 1e-9,
        "the skim keeps the two directions apart: {} and {}",
        s.time(0, 1),
        s.time(1, 0)
    );
}

/// A way tagged oneway=-1 becomes a link that runs against its drawing
/// direction, with its lanes and the signal at its downstream end (leaving
/// it unreversed passed every earlier test).
#[test]
fn oneway_minus_one_runs_against_the_drawing_direction() {
    let mut t = Toy::default();
    t.node(1, pos(0.0, 0.0), true, &[("highway", "traffic_signals")]); // A
    t.node(2, pos(0.0, 1.0), true, &[]); // B
    t.node(3, pos(1.0, 0.5), true, &[]); // C
    t.node(4, pos(0.6, 0.2), true, &[]); // shape point
    t.way(10, &[1, 2], &[("highway", "residential")]);
    t.way(11, &[2, 3], &[("highway", "residential")]);
    t.way(
        12,
        &[1, 4, 3],
        &[
            ("highway", "secondary"),
            ("oneway", "-1"),
            ("lanes", "2"),
            ("maxspeed", "30 mph"),
        ],
    );
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    let l = net
        .car
        .links
        .iter()
        .find(|l| l.osm_way_ids == vec![12])
        .unwrap();
    assert!(!l.two_way() && l.core);
    assert_eq!((osm_of(&net, l.a_node), osm_of(&net, l.b_node)), (3, 1));
    assert_eq!((l.ab.lanes, l.ab.signals), (2.0, 1));
    assert!(
        (l.geometry[0].lat - pos(1.0, 0.5).lat).abs() < 1e-6,
        "geometry runs C to A"
    );
    assert!((l.geometry[2].lat - pos(0.0, 0.0).lat).abs() < 1e-6);
}

/// A fence across a footpath stops walkers and riders there (ignoring
/// barriers on the walk network passed every earlier test).
#[test]
fn a_fence_blocks_the_walk_and_bicycle_networks() {
    let mut t = Toy::default();
    t.node(1, pos(0.0, 0.0), true, &[]);
    t.node(2, pos(0.0, 1.0), true, &[("barrier", "fence")]);
    t.node(3, pos(0.0, 2.0), true, &[]);
    t.node(4, pos(2.0, 0.0), true, &[]);
    t.node(5, pos(2.0, 2.0), true, &[]);
    t.node(6, pos(-1.0, 0.0), true, &[]);
    t.node(7, pos(-1.0, 2.0), true, &[]);
    t.way(10, &[1, 2, 3], &[("highway", "footway")]);
    t.way(11, &[1, 4], &[("highway", "residential")]);
    t.way(12, &[4, 5], &[("highway", "residential")]);
    t.way(13, &[5, 3], &[("highway", "residential")]);
    // Side streets, so the footpath's ends are intersections.
    t.way(
        14,
        &[1, 6],
        &[("highway", "residential"), ("name", "West Spur")],
    );
    t.way(
        15,
        &[3, 7],
        &[("highway", "residential"), ("name", "East Spur")],
    );
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    for m in [&net.walk, &net.bike] {
        let copies = m
            .nodes
            .iter()
            .filter(|n| n.osm_node_id == 2 && n.barrier_split)
            .count();
        assert_eq!(copies, 2, "{}: the fence node is split", m.mode.label());
        assert_eq!(m.cleaning.blocking_nodes, 1);
    }
    let zones = vec![zone(1, pos(0.0, 0.0)), zone(2, pos(0.0, 2.0))];
    let zm = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
    let direct = 2.0 * tm_roadnet::geom::haversine_m(pos(0.0, 0.0), pos(0.0, 1.0)) / 1609.344;
    let w = zm.walk_distance().unwrap();
    // No connector lands on a copy of the fence node: its two sides share
    // one location, and a zone could attach to the wrong side.
    for c in &zm.connectors {
        let nodes = match c.mode {
            Mode::Car => &net.car.nodes,
            Mode::Walk => &net.walk.nodes,
            Mode::Bike => &net.bike.nodes,
        };
        assert!(!nodes[(c.node_id - 1) as usize].barrier_split);
    }
    assert!(
        w.distance_mi[1] > 3.0 * direct,
        "walkers go around by the streets: {} against {direct}",
        w.distance_mi[1]
    );
}

/// Finding 1: a zone cut off from the main network is connected, named in
/// a warning with its distance, and returned to the caller; its connector
/// goes to the connected network, never to the cut-off roads kept on the
/// map (attaching to those passed every earlier test).
#[test]
fn a_cut_off_zone_is_named_and_returned() {
    let mut t = Toy::default();
    // Part A: the main network, running off the buffer at node 106.
    for k in 0..7 {
        t.node(100 + k, pos(0.0, k as f64), k < 6, &[]);
    }
    t.way(
        1000,
        &[100, 101, 102],
        &[("highway", "residential"), ("name", "A1")],
    );
    t.way(
        1001,
        &[102, 103, 104, 105, 106],
        &[("highway", "tertiary"), ("name", "A2")],
    );
    t.way(
        1002,
        &[101, 104],
        &[("highway", "residential"), ("name", "A3")],
    );
    t.way(
        1003,
        &[100, 103],
        &[("highway", "residential"), ("name", "A4")],
    );
    // Part B, 6.9 miles north, joined to A only beyond the buffer.
    for k in 0..4 {
        t.node(200 + k, pos(20.0, k as f64), k < 3, &[]);
    }
    t.way(
        2000,
        &[200, 201],
        &[("highway", "residential"), ("name", "B1")],
    );
    t.way(
        2001,
        &[201, 202, 203],
        &[("highway", "tertiary"), ("name", "B2")],
    );
    t.way(
        2002,
        &[200, 202],
        &[("highway", "residential"), ("name", "B3")],
    );
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    let b_links: Vec<_> = net
        .car
        .links
        .iter()
        .filter(|l| l.osm_way_ids.iter().any(|w| *w >= 2000))
        .collect();
    assert!(
        !b_links.is_empty() && b_links.iter().all(|l| !l.core),
        "part B is kept, not core"
    );
    let poly = |r0: f64, r1: f64| {
        Polygon::new(vec![vec![
            pos(r0, -1.0),
            pos(r0, 7.0),
            pos(r1, 7.0),
            pos(r1, -1.0),
        ]])
    };
    let zones = vec![
        ZoneInput {
            id: 11,
            centroid: pos(0.1, 1.0),
            polygon: Some(poly(-1.0, 1.0)),
        },
        ZoneInput {
            id: 22,
            centroid: pos(20.0, 1.0),
            polygon: Some(poly(19.0, 21.0)),
        },
    ];
    let zm = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
    for c in zm.connectors.iter().filter(|c| c.mode == Mode::Car) {
        assert!(
            net.car.node(c.node_id).core,
            "zone {} connects to a core node",
            c.zone_id
        );
    }
    let issue = zm
        .connector_issues
        .iter()
        .find(|i| i.mode == Mode::Car)
        .expect("the cut-off zone is returned");
    assert_eq!(issue.zone_id, 22);
    assert!(issue.over_limit && issue.outside_zone);
    assert!((issue.length_mi - 6.9).abs() < 0.1, "{}", issue.length_mi);
    assert!(
        !zm.connector_issues.iter().any(|i| i.zone_id == 11),
        "the ordinary zone is not listed"
    );
    assert!(zm.notices.iter().any(|n| {
        n.severity == tm_roadnet::Severity::Warning
            && n.message.contains("zone 22 (6.9 miles)")
            && n.message.contains("car network")
    }));
}

/// Finding 1: a connector over the limit is dropped when the zone has a
/// closer one.
#[test]
fn a_far_connector_is_dropped_when_a_near_one_exists() {
    let mut t = Toy::default();
    // A road 20 rows (6.9 miles) long with a short side street at each end.
    t.node(1, pos(0.0, 0.0), true, &[]);
    t.node(2, pos(20.0, 0.0), true, &[]);
    t.node(3, pos(0.0, 1.0), true, &[]);
    t.node(4, pos(20.0, 1.0), true, &[]);
    t.way(10, &[1, 2], &[("highway", "tertiary")]);
    t.way(11, &[1, 3], &[("highway", "residential")]);
    t.way(12, &[2, 4], &[("highway", "residential")]);
    let net = build_network(&t.finish(), None, &BuildOptions::default());
    // One large zone with its centroid near the south end.
    let poly = Polygon::new(vec![vec![
        pos(-1.0, -1.0),
        pos(-1.0, 2.0),
        pos(21.0, 2.0),
        pos(21.0, -1.0),
    ]]);
    let zones = vec![
        ZoneInput {
            id: 1,
            centroid: pos(0.5, 0.5),
            polygon: Some(poly),
        },
        zone(2, pos(20.0, 1.0)),
    ];
    let opts = ConnectorOptions {
        two_connectors_from_km2: 0.0,
        four_connectors_from_km2: 0.0,
    };
    let zm = connect_zones(&net, &zones, &opts).unwrap();
    let car: Vec<_> = zm
        .connectors
        .iter()
        .filter(|c| c.mode == Mode::Car && c.zone_id == 1)
        .collect();
    assert!(!car.is_empty());
    assert!(
        car.iter()
            .all(|c| c.length_mi <= tm_roadnet::zones::MAX_CONNECTOR_MILES)
    );
    assert!(
        car.iter()
            .all(|c| [1, 3].contains(&osm_of(&net, c.node_id))),
        "near nodes only"
    );
    assert!(zm.connector_issues.is_empty());
}

/// A road in the buffer, outside every zone, takes the area type of the
/// nearest zone and is flagged; it used to take the build's default.
#[test]
fn a_road_outside_every_zone_takes_the_nearest_zones_area_type() {
    let mut t = Toy::default();
    for k in 0..7 {
        t.node(1 + k, pos(0.0, k as f64 * 2.0), true, &[]);
    }
    t.node(20, pos(1.0, 0.0), true, &[]);
    for k in 1..7 {
        t.way(
            100 + k,
            &[k, k + 1],
            &[("highway", "secondary"), ("name", "Valley Rd")],
        );
    }
    t.way(11, &[1, 20], &[("highway", "residential")]);
    let square = |c0: f64, c1: f64| {
        Polygon::new(vec![vec![
            pos(-1.0, c0),
            pos(-1.0, c1),
            pos(2.0, c1),
            pos(2.0, c0),
        ]])
    };
    let opts = BuildOptions {
        area_types: vec![
            AreaTypeZone {
                polygon: square(-1.0, 2.5),
                area_type: AreaType::Suburban,
                terrain: None,
            },
            AreaTypeZone {
                polygon: square(9.5, 13.0),
                area_type: AreaType::Rural,
                terrain: None,
            },
        ],
        ..BuildOptions::default()
    };
    let net = build_network(&t.finish(), None, &opts);
    // Node k sits at column 2 (k - 1). The first zone covers columns -1 to
    // 2.5 and the second 9.5 to 13; between them the nearer zone decides, so
    // the road turns rural past column 6.
    let links: Vec<_> = net
        .car
        .links
        .iter()
        .filter(|l| l.highway == "secondary")
        .collect();
    let mut seen_nearest = 0;
    for l in &links {
        let mid_col =
            (l.geometry.iter().map(|p| p.lon).sum::<f64>() / l.geometry.len() as f64 - LON0) / D;
        let want = if mid_col < 6.0 {
            AreaType::Suburban
        } else {
            AreaType::Rural
        };
        assert_eq!(l.area_type, want, "link with mean column {mid_col}");
        let inside_a_zone = (-1.0..=2.5).contains(&mid_col) || (9.5..=13.0).contains(&mid_col);
        assert_eq!(l.area_type_from_nearest_zone, !inside_a_zone);
        assert!(!l.area_type_defaulted);
        seen_nearest += usize::from(l.area_type_from_nearest_zone);
    }
    assert_eq!(
        links.len(),
        4,
        "in zone, nearest west, nearest east, in zone"
    );
    assert_eq!(seen_nearest, 2, "two links lie between the zones");
    assert!(
        net.notices
            .iter()
            .any(|n| n.topic == "area type" && n.message.contains("nearest zone"))
    );
}

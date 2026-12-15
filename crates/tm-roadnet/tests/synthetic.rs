//! Network builder, connectors, skims, and assignment on a small hand-built
//! OpenStreetMap network whose expected values can be worked out by hand.
//!
//! Layout (lon grows east, lat north), spacing D = 0.005 degree:
//!
//! - A 4 x 4 grid of two-way residential streets, nodes `g(r, c)` at row r
//!   (south to north) and column c (west to east). Row 1 is a primary road
//!   posted at 45 mph with two lanes and a traffic signal at `g(1, 2)`.
//! - A bollard on column 0 between rows 0 and 1 (blocks cars, not walkers).
//! - A freeway north of the grid: an eastbound and a westbound carriageway,
//!   joined to the grid by one-way ramps at `g(3, 0)` and `g(3, 3)`.
//! - East of `g(1, 3)`, a tertiary road drawn as two ways with the same tags
//!   (they should merge into one link).
//! - A private road, a disconnected two-way street, a one-way dead end, a
//!   footway spur, a spur leaving the county to the west, and a way entirely
//!   outside the buffered region.

use tm_data::geo::RegionShape;
use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader, compute_coverage};
use tm_roadnet::build::DropStage;
use tm_roadnet::geom::haversine_m;
use tm_roadnet::report::{car_link_table_csv, car_links_geojson, coverage};
use tm_roadnet::tags::Excluded;
use tm_roadnet::{
    AreaType, BuildOptions, ConnectorOptions, FacilityClass, LonLat, Mode, PeriodAssignmentInput,
    Polygon, SpeedSource, VehicleClass, ZoneInput, build_network, connect_zones,
};

const D: f64 = 0.005;
const LON0: f64 = -73.20;
const LAT0: f64 = 44.50;

fn g(r: i64, c: i64) -> i64 {
    100 + 10 * r + c
}

fn pos(r: f64, c: f64) -> LonLat {
    LonLat {
        lon: LON0 + c * D,
        lat: LAT0 + r * D,
    }
}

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
}

/// The county: the grid and freeway area, east to lon -73.16 (so the
/// tertiary road is inside) and west to -73.2025 (so the western spur,
/// whose first segment has its midpoint at -73.205, is outside).
fn county() -> RegionShape {
    let ring = vec![
        LonLat {
            lon: -73.2025,
            lat: 44.495,
        },
        LonLat {
            lon: -73.160,
            lat: 44.495,
        },
        LonLat {
            lon: -73.160,
            lat: 44.530,
        },
        LonLat {
            lon: -73.2025,
            lat: 44.530,
        },
    ];
    RegionShape::new(&[ring], 0.0).unwrap()
}

fn toy_osm() -> OsmNetworkData {
    let mut t = Toy {
        nodes: Vec::new(),
        ways: Vec::new(),
    };
    for r in 0..4 {
        for c in 0..4 {
            let tags: &[(&str, &str)] = if (r, c) == (1, 2) {
                &[("highway", "traffic_signals")]
            } else {
                &[]
            };
            t.node(g(r, c), pos(r as f64, c as f64), true, tags);
        }
    }
    // Rows: row 1 primary, others residential.
    for r in 0..4 {
        let ids: Vec<i64> = (0..4).map(|c| g(r, c)).collect();
        if r == 1 {
            t.way(
                1001,
                &ids,
                &[
                    ("highway", "primary"),
                    ("maxspeed", "45 mph"),
                    ("lanes", "2"),
                    ("name", "Main Street"),
                ],
            );
        } else {
            t.way(1000 + 10 * r, &ids, &[("highway", "residential")]);
        }
    }
    // Columns; column 0 has a bollard between rows 0 and 1.
    t.node(600, pos(0.5, 0.0), true, &[("barrier", "bollard")]);
    t.way(
        2000,
        &[g(0, 0), 600, g(1, 0), g(2, 0), g(3, 0)],
        &[("highway", "residential")],
    );
    for c in 1..4 {
        let ids: Vec<i64> = (0..4).map(|r| g(r, c)).collect();
        t.way(2000 + c, &ids, &[("highway", "residential")]);
    }
    // Freeway: eastbound m1 -> m2 -> m3 at row 4.5, westbound m4 -> m5 -> m6 at row 4.6.
    t.node(301, pos(4.5, 0.0), true, &[]);
    t.node(302, pos(4.5, 1.5), true, &[]);
    t.node(303, pos(4.5, 3.0), true, &[]);
    t.node(304, pos(4.6, 3.0), true, &[]);
    t.node(305, pos(4.6, 1.5), true, &[]);
    t.node(306, pos(4.6, 0.0), true, &[]);
    t.way(
        3001,
        &[301, 302, 303],
        &[("highway", "motorway"), ("ref", "I 89")],
    );
    t.way(
        3002,
        &[304, 305, 306],
        &[("highway", "motorway"), ("ref", "I 89")],
    );
    t.way(
        3003,
        &[g(3, 0), 301],
        &[("highway", "motorway_link"), ("oneway", "yes")],
    );
    t.way(
        3004,
        &[303, g(3, 3)],
        &[("highway", "motorway_link"), ("oneway", "yes")],
    );
    t.way(
        3005,
        &[g(3, 3), 304],
        &[("highway", "motorway_link"), ("oneway", "yes")],
    );
    t.way(
        3006,
        &[306, g(3, 0)],
        &[("highway", "motorway_link"), ("oneway", "yes")],
    );
    // The eastbound carriageway goes on past the last ramp, out of the
    // county at 307 and off the edge of the extract at 308.
    t.node(307, pos(4.5, 7.0), true, &[]);
    t.node(308, pos(4.5, 10.0), false, &[]);
    t.way(
        3007,
        &[303, 307, 308],
        &[("highway", "motorway"), ("ref", "I 89")],
    );
    // Tertiary road east of g(1,3), drawn as two ways.
    t.node(501, pos(1.0, 4.0), true, &[]);
    t.node(502, pos(1.2, 5.0), true, &[]);
    t.node(503, pos(1.0, 6.0), true, &[]);
    t.way(
        4001,
        &[g(1, 3), 501, 502],
        &[("highway", "tertiary"), ("name", "Ridge Road")],
    );
    t.way(
        4002,
        &[502, 503],
        &[("highway", "tertiary"), ("name", "Ridge Road")],
    );
    // Private road south from g(0,3).
    t.node(700, pos(-0.5, 3.0), true, &[]);
    t.way(
        5001,
        &[g(0, 3), 700],
        &[("highway", "residential"), ("access", "private")],
    );
    // Disconnected two-way street.
    t.node(800, pos(2.5, 5.0), true, &[]);
    t.node(801, pos(2.5, 6.0), true, &[]);
    t.way(5002, &[800, 801], &[("highway", "residential")]);
    // One-way dead end from g(0,1).
    t.node(900, pos(-0.5, 1.0), true, &[]);
    t.way(
        5003,
        &[g(0, 1), 900],
        &[("highway", "residential"), ("oneway", "yes")],
    );
    // Footway spur south from g(0,2).
    t.node(1100, pos(-0.5, 2.0), true, &[]);
    t.way(5004, &[g(0, 2), 1100], &[("highway", "footway")]);
    // Spur west out of the county; its far end is outside the buffer, and a
    // way beyond lies wholly outside the buffer.
    t.node(1200, pos(0.0, -2.0), true, &[]);
    t.node(1300, pos(0.0, -3.0), false, &[]);
    t.node(1301, pos(0.0, -4.0), false, &[]);
    t.way(5005, &[g(0, 0), 1200, 1300], &[("highway", "residential")]);
    t.way(5006, &[1300, 1301], &[("highway", "residential")]);
    // A loop street that leaves g(2,3) and returns to it.
    t.node(1400, pos(2.2, 3.4), true, &[]);
    t.node(1401, pos(2.5, 3.6), true, &[]);
    t.node(1402, pos(2.8, 3.4), true, &[]);
    t.way(
        5007,
        &[g(2, 3), 1400, 1401, 1402, g(2, 3)],
        &[("highway", "residential")],
    );

    t.nodes.sort_by_key(|n| n.id);
    t.ways.sort_by_key(|w| w.id);
    let coverage = compute_coverage(&t.nodes, &t.ways, &county());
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
        region_name: "Toy County".into(),
        counties: vec!["99999".into()],
        boundary_year: 2026,
        buffer_m: 5000.0,
        nodes: t.nodes,
        ways: t.ways,
        missing_node_refs: 0,
        undecodable_tag_elements: 0,
        pbf_passes: 2,
        coverage,
        attribution: tm_data::osm::OSM_ATTRIBUTION.into(),
        license: tm_data::osm::OSM_LICENSE.into(),
    }
}

fn build() -> tm_roadnet::RoadNetwork {
    build_network(&toy_osm(), Some(&county()), &BuildOptions::default())
}

/// The car node ID for an OpenStreetMap node.
fn car_node(net: &tm_roadnet::RoadNetwork, osm: i64) -> i64 {
    net.car
        .nodes
        .iter()
        .find(|n| n.osm_node_id == osm && !n.barrier_split)
        .unwrap_or_else(|| panic!("node {osm} is in the car network"))
        .id
}

#[test]
fn ways_split_classify_and_merge() {
    let net = build();
    let car = &net.car;
    // The tertiary road's two ways became one link.
    let ridge: Vec<_> = car
        .links
        .iter()
        .filter(|l| l.highway == "tertiary")
        .collect();
    assert_eq!(ridge.len(), 1, "two matching ways merge into one link");
    assert_eq!(ridge[0].osm_way_ids, vec![4001, 4002]);
    let pts = [pos(1.0, 3.0), pos(1.0, 4.0), pos(1.2, 5.0), pos(1.0, 6.0)];
    let expect_mi: f64 = pts.windows(2).map(|w| haversine_m(w[0], w[1])).sum::<f64>() / 1609.344;
    assert!(
        (ridge[0].length_mi - expect_mi).abs() < 1e-6,
        "{}",
        ridge[0].length_mi
    );
    assert_eq!(ridge[0].geometry.len(), 4);
    assert_eq!(ridge[0].class, FacilityClass::Collector);
    // Untagged tertiary in the default (suburban) area. The toy has one
    // tagged road, too few for a typical speed, so the collector takes MTC's
    // suburban collector speed, 30 mph.
    assert_eq!(ridge[0].ab.speed_source, SpeedSource::MtcTable);
    assert_eq!(ridge[0].ab.assumed_posted_mph, None);
    assert!((ridge[0].ab.free_flow_mph - 30.0).abs() < 1e-9);

    // The loop street is two links (cut at its middle node), not one link
    // from g(2,3) to itself, and both are in the core.
    let lp: Vec<_> = car
        .links
        .iter()
        .filter(|l| l.osm_way_ids == vec![5007])
        .collect();
    assert_eq!(lp.len(), 2);
    assert!(lp.iter().all(|l| l.core && l.a_node != l.b_node));
    let loop_mi: f64 = lp.iter().map(|l| l.length_mi).sum();
    let ring = [
        pos(2.0, 3.0),
        pos(2.2, 3.4),
        pos(2.5, 3.6),
        pos(2.8, 3.4),
        pos(2.0, 3.0),
    ];
    let ring_mi: f64 = ring
        .windows(2)
        .map(|w| haversine_m(w[0], w[1]))
        .sum::<f64>()
        / 1609.344;
    assert!((loop_mi - ring_mi).abs() < 1e-9);
    // Each motorway carriageway between the ramps is one link (its middle
    // node merges); the eastbound stub past the last ramp is not in the core.
    let fwy: Vec<_> = car
        .links
        .iter()
        .filter(|l| l.class == FacilityClass::Freeway && l.core)
        .collect();
    assert_eq!(fwy.len(), 2);
    assert!(
        fwy.iter()
            .all(|l| !l.two_way() && l.ab.lanes == 2.0 && !l.ab.lanes_tagged)
    );
    // MTC's suburban freeway speed, 65 mph.
    assert!(fwy.iter().all(|l| (l.ab.free_flow_mph - 65.0).abs() < 1e-9));
    // MTC's freeway curve: 0.20 x ((v/c) / 0.75)^6.
    assert!(
        fwy.iter()
            .all(|l| l.ab.bpr_beta == 6.0 && (l.ab.bpr_alpha - 0.2 / 0.177978515625).abs() < 1e-12)
    );
    // FHWA freeway capacity, urban row used for a suburban freeway.
    assert!(fwy.iter().all(|l| l.ab.capacity_vph == 4000.0));
    let ramps: Vec<_> = car
        .links
        .iter()
        .filter(|l| l.class == FacilityClass::Ramp)
        .collect();
    assert_eq!(ramps.len(), 4);
    // Ramps: MTC's suburban ramp speed (40 mph) and capacity (1,550 per lane).
    assert!(
        ramps
            .iter()
            .all(|l| l.ab.speed_source == SpeedSource::MtcTable
                && (l.ab.free_flow_mph - 40.0).abs() < 1e-9)
    );
    assert!(
        ramps
            .iter()
            .all(|l| l.ab.capacity_vph == 1550.0 && !l.ab.capacity_basis.needs_verification())
    );

    // Main Street: posted 45 mph, 2 lanes total so 1 each way, tagged.
    let main: Vec<_> = car
        .links
        .iter()
        .filter(|l| l.highway == "primary")
        .collect();
    assert_eq!(main.len(), 3);
    for l in &main {
        assert!(l.two_way() && l.speed_tagged() && l.lanes_tagged());
        assert_eq!(l.ab.lanes, 1.0);
        // Suburban two-way arterial: FHWA undivided row, 750 per lane.
        assert_eq!(l.ab.capacity_vph, 750.0);
        // The standard BPR curve.
        assert_eq!((l.ab.bpr_alpha, l.ab.bpr_beta), (0.15, 4.0));
    }
    // The signal at g(1,2) delays the eastbound approach on link g(1,1)-g(1,2).
    let (a, b) = (car_node(&net, g(1, 1)), car_node(&net, g(1, 2)));
    let l = main
        .iter()
        .find(|l| (l.a_node, l.b_node) == (a, b) || (l.a_node, l.b_node) == (b, a))
        .unwrap();
    let (toward, away) = if l.b_node == b {
        (&l.ab, l.ba.as_ref().unwrap())
    } else {
        (l.ba.as_ref().unwrap(), &l.ab)
    };
    assert_eq!((toward.signals, away.signals), (1, 0));
    assert_eq!(toward.speed_source, SpeedSource::PostedSignalized);
    assert_eq!(away.speed_source, SpeedSource::Posted);
    let len_mi = l.length_mi;
    let expect = len_mi / 47.55 * 60.0 + 16.335 / 60.0;
    assert!(
        (toward.time_min - expect).abs() < 1e-12,
        "{} vs {expect}",
        toward.time_min
    );
    assert!((away.time_min - len_mi / 47.55 * 60.0).abs() < 1e-12);
}

#[test]
fn cleaning_drops_what_cars_cannot_use() {
    let net = build();
    let c = &net.car.cleaning;
    let excluded = |reason: Excluded, hw: &str| {
        c.excluded_ways
            .iter()
            .find(|e| e.reason == reason && e.highway == hw)
            .map_or(0, |e| e.ways)
    };
    assert_eq!(excluded(Excluded::Access, "residential"), 1, "private road");
    assert_eq!(excluded(Excluded::HighwayValue, "footway"), 1);
    let dropped = |stage: DropStage| -> u64 {
        c.dropped
            .iter()
            .filter(|d| d.stage == stage)
            .map(|d| d.links)
            .sum()
    };
    assert_eq!(dropped(DropStage::OutsideBuffer), 1, "way 5006");
    // The island and the one-way dead end are not strongly connected; the
    // bollard leaves the stub g(0,0)-bollard on one side, which still
    // connects to the grid, so it stays.
    assert_eq!(dropped(DropStage::NotConnected), 2);
    // Pruned outside the county: the spur west (its two outside segments
    // merge into one link first) and the freeway past the county line.
    assert_eq!(dropped(DropStage::OutsideSpur), 2);
    assert!(net.car.links.iter().all(|l| !l.osm_way_ids.contains(&5002)));
    assert!(net.car.links.iter().all(|l| !l.osm_way_ids.contains(&5005)));
    // The bollard node is split for cars: no car link passes through it.
    let split: Vec<_> = net
        .car
        .nodes
        .iter()
        .filter(|n| n.osm_node_id == 600)
        .collect();
    assert_eq!(split.len(), 2);
    assert!(split.iter().all(|n| n.barrier_split));
    // Walkers pass the bollard: one walk link runs g(0,0) to g(1,0) through it.
    let walk_col0 = net
        .walk
        .links
        .iter()
        .filter(|l| l.osm_way_ids.contains(&2000))
        .count();
    assert!(walk_col0 >= 1);
    assert!(net.walk.nodes.iter().all(|n| !n.barrier_split));
    // The freeway past the last ramp is kept to the county line as an edge
    // stub (not in the core); the part outside the county is pruned.
    let stub: Vec<_> = net
        .car
        .links
        .iter()
        .filter(|l| l.osm_way_ids == vec![3007])
        .collect();
    assert_eq!(stub.len(), 1, "one stub link from 303 to 307");
    assert!(stub[0].inside_region && !stub[0].core);
    assert_eq!(net.car.node(stub[0].b_node).osm_node_id, 307);
    assert_eq!(c.edge_links, 1);
    assert!(
        net.car
            .links
            .iter()
            .filter(|l| l.osm_way_ids != vec![3007])
            .all(|l| l.core)
    );
    // The footway spur is in the walk and bicycle networks.
    assert!(net.walk.links.iter().any(|l| l.osm_way_ids == vec![5004]));
    assert!(net.bike.links.iter().any(|l| l.osm_way_ids == vec![5004]));
    // The freeway is not walkable.
    assert!(
        net.walk
            .links
            .iter()
            .all(|l| !l.highways.iter().any(|h| h.starts_with("motorway")))
    );
}

#[test]
fn notices_and_coverage() {
    let net = build();
    let cov = coverage(&net, true);
    let main_mi: f64 = net
        .car
        .links
        .iter()
        .filter(|l| l.highway == "primary")
        .map(|l| l.length_mi)
        .sum();
    assert!((cov.total.speed_tagged_share - main_mi / cov.total.length_mi).abs() < 1e-12);
    assert_eq!(cov.total.area_type_default_share, 1.0);
    assert!(net.notices.iter().any(|n| n.topic == "area type"));
    assert!(
        !net.notices.iter().any(|n| n.needs_verification()),
        "no unverified value is left"
    );
    // The typical-speed notice says no class had enough tagged links.
    assert!(
        net.notices
            .iter()
            .any(|n| n.message.contains("No class had enough tagged links"))
    );
    // Every notice that names a published value names its source.
    for n in &net.notices {
        if n.message.contains("FHWA") {
            assert!(n.source.is_some(), "{}", n.message);
        }
    }
    assert!(
        !net.notices.iter().any(|n| n.message.contains('\u{2014}')),
        "no em dashes"
    );
}

fn zones() -> Vec<ZoneInput> {
    // Zone 1 just west of g(1,0); zone 2 just east of g(1,3); zone 3 near
    // g(3,1); zone 4 is large (about 14 square km) and centered on the grid.
    let off = 0.0004;
    let big = Polygon::new(vec![vec![
        pos(-3.0, -2.0),
        pos(6.0, -2.0),
        pos(6.0, 6.0),
        pos(-3.0, 6.0),
    ]]);
    vec![
        ZoneInput {
            id: 11,
            centroid: LonLat {
                lon: pos(1.0, 0.0).lon - off,
                lat: pos(1.0, 0.0).lat,
            },
            polygon: None,
        },
        ZoneInput {
            id: 12,
            centroid: LonLat {
                lon: pos(1.0, 3.0).lon + off,
                lat: pos(1.0, 3.0).lat,
            },
            polygon: None,
        },
        ZoneInput {
            id: 13,
            centroid: LonLat {
                lon: pos(3.0, 1.0).lon,
                lat: pos(3.0, 1.0).lat - off,
            },
            polygon: None,
        },
        ZoneInput {
            id: 14,
            centroid: pos(1.4, 1.6),
            polygon: Some(big),
        },
        // Zone 15 sits 0.0004 degree north of freeway node 301, which
        // touches only the freeway and a ramp; its connector must go to the
        // nearest street node, g(3,0), 1.5 blocks south.
        ZoneInput {
            id: 15,
            centroid: LonLat {
                lon: pos(4.5, 0.0).lon,
                lat: pos(4.5, 0.0).lat + off,
            },
            polygon: None,
        },
    ]
}

#[test]
fn every_zone_reaches_every_other_by_car() {
    let net = build();
    let zm = connect_zones(&net, &zones(), &ConnectorOptions::default()).unwrap();
    let [car, walk, bike] = zm.reachability().unwrap();
    assert_eq!(car.mode, Mode::Car);
    assert_eq!(car.reachable_pairs, car.pairs, "{:?}", car.zones_with_gaps);
    assert_eq!(walk.reachable_pairs, walk.pairs);
    assert_eq!(bike.reachable_pairs, bike.pairs);
    // No car connector lands on a freeway or ramp node.
    let fwy_nodes: Vec<i64> = net
        .car
        .links
        .iter()
        .filter(|l| matches!(l.class, FacilityClass::Freeway | FacilityClass::Ramp))
        .flat_map(|l| [l.a_node, l.b_node])
        .filter(|&n| {
            !net.car.links.iter().any(|l| {
                (l.a_node == n || l.b_node == n)
                    && !matches!(l.class, FacilityClass::Freeway | FacilityClass::Ramp)
            })
        })
        .collect();
    assert!(!fwy_nodes.is_empty());
    for c in zm.connectors.iter().filter(|c| c.mode == Mode::Car) {
        assert!(!fwy_nodes.contains(&c.node_id));
    }
    let z15 = zm
        .connectors
        .iter()
        .find(|c| c.mode == Mode::Car && c.zone_id == 15)
        .unwrap();
    assert_eq!(net.car.node(z15.node_id).osm_node_id, g(3, 0));
    // The large zone gets four car connectors; the point zones one each.
    let n = |z: i64| {
        zm.connectors
            .iter()
            .filter(|c| c.mode == Mode::Car && c.zone_id == z)
            .count()
    };
    assert_eq!((n(11), n(12), n(13), n(14)), (1, 1, 1, 4));
}

#[test]
fn free_flow_skim_matches_hand_calculation() {
    let net = build();
    let zm = connect_zones(&net, &zones(), &ConnectorOptions::default()).unwrap();
    let s = zm.free_flow_skims().unwrap();
    // Zone 11 -> zone 12 runs along Main Street from g(1,0) to g(1,3):
    // three equal blocks at 0.79 x 45 + 12 = 47.55 mph, one signal on the
    // eastbound approach to g(1,2) (16.335 s), and two connectors of 0.0004
    // degree of longitude at the speed of a suburban local street with no
    // posted speed. The toy has too few tagged links for a typical speed, so
    // that is MTC's suburban collector speed, 30 mph.
    let block_mi = haversine_m(pos(1.0, 0.0), pos(1.0, 1.0)) / 1609.344;
    let conn_mi = haversine_m(
        pos(1.0, 0.0),
        LonLat {
            lon: pos(1.0, 0.0).lon - 0.0004,
            lat: pos(1.0, 0.0).lat,
        },
    ) / 1609.344;
    let expect_t = 2.0 * conn_mi / 30.0 * 60.0 + 3.0 * block_mi / 47.55 * 60.0 + 16.335 / 60.0;
    let expect_d = 2.0 * conn_mi + 3.0 * block_mi;
    let (t, d) = (s.time(0, 1), s.distance(0, 1));
    println!("zone 11 -> 12: {t:.6} min (hand {expect_t:.6}), {d:.6} mi (hand {expect_d:.6})");
    assert!((t - expect_t).abs() < 1e-9 * expect_t, "{t} vs {expect_t}");
    assert!((d - expect_d).abs() < 1e-9 * expect_d, "{d} vs {expect_d}");
    // The path is the three Main Street links, eastbound.
    let path = zm.car_path(0, 1, None).unwrap();
    assert_eq!(path.len(), 3);
    for (id, _) in &path {
        assert_eq!(net.car.links[(*id - 1) as usize].highway, "primary");
    }
    // Westbound has no signal on its path's approach to g(1,2)? It does:
    // the westbound approach to g(1,2) comes from g(1,3). Same total.
    assert!((s.time(1, 0) - expect_t).abs() < 1e-9 * expect_t);
    // Intrazonal: half the time to the nearest zone.
    let z = s.zones();
    for i in 0..z {
        let nearest = (0..z)
            .filter(|&j| j != i)
            .map(|j| s.time(i, j))
            .fold(f64::INFINITY, f64::min);
        assert_eq!(s.time(i, i), 0.5 * nearest);
    }
    // Skims at doubled link times: every road part doubles, connectors do not.
    let times = tm_roadnet::LinkTimes {
        ab_min: zm.free_flow_ab.iter().map(|t| 2.0 * t).collect(),
        ba_min: zm.free_flow_ba.iter().map(|t| 2.0 * t).collect(),
    };
    let s2 = zm.car_skims(&times).unwrap();
    let road = expect_t - 2.0 * conn_mi / 30.0 * 60.0;
    assert!((s2.time(0, 1) - (expect_t + road)).abs() < 1e-9);
    // Walk distance from zone 11 to 12 is the same straight street.
    let w = zm.walk_distance().unwrap();
    assert!((w.distance_mi[1] - expect_d).abs() < 1e-9);
}

#[test]
fn assignment_converges_and_conserves_flow() {
    let net = build();
    let zs = zones();
    let zm = connect_zones(&net, &zs, &ConnectorOptions::default()).unwrap();
    let z = zs.len();
    let mut cars = vec![0.0; z * z];
    let mut trucks = vec![0.0; z * z];
    for i in 0..z {
        for j in 0..z {
            if i != j {
                // Asymmetric, so trips out of a zone differ from trips in
                // and the conservation check below can see a direction error.
                cars[i * z + j] = 300.0 + 60.0 * i as f64 + 10.0 * j as f64;
                trucks[i * z + j] = 20.0;
            }
        }
    }
    let input = PeriodAssignmentInput::new(
        "AM",
        vec![
            VehicleClass {
                name: "car".into(),
                pce: 1.0,
                trips: cars.clone(),
            },
            VehicleClass {
                name: "truck".into(),
                pce: 2.0,
                trips: trucks.clone(),
            },
        ],
        1.0,
    );
    // The toy grid is oversaturated. With the exponent-10 curve used before,
    // biconjugate Frank-Wolfe needed about 270 iterations to reach the 1e-4
    // gap; the cap stays raised, and the gap target is not loosened.
    let mut input = input;
    input.max_iterations = 500;
    let r = zm.assign(&input).unwrap();
    let vc = r
        .links
        .iter()
        .map(|v| v.ab_voc.max(v.ba_voc))
        .fold(0.0, f64::max);
    println!(
        "{} iterations, final gap {:.3e}, highest v/c {vc:.2}",
        r.iterations, r.final_gap
    );
    assert!(r.converged, "final gap {}", r.final_gap);
    assert!(r.iterations > 1);
    // Flow is conserved at zone 11's only connector node, g(1,0): road
    // flow out minus road flow in equals the zone's trips out minus trips in.
    let node = zm
        .connectors
        .iter()
        .find(|c| c.mode == Mode::Car && c.zone_id == 11)
        .unwrap()
        .node_id;
    let mut net_out = [0.0; 2];
    for (l, v) in net.car.links.iter().zip(&r.links) {
        for k in 0..2 {
            if l.a_node == node {
                net_out[k] += v.ab_by_class[k] - v.ba_by_class[k];
            }
            if l.b_node == node {
                net_out[k] += v.ba_by_class[k] - v.ab_by_class[k];
            }
        }
    }
    for (k, m) in [&cars, &trucks].iter().enumerate() {
        let out: f64 = (0..z).map(|j| m[j]).sum();
        let inn: f64 = (0..z).map(|i| m[i * z]).sum();
        assert!(
            (net_out[k] - (out - inn)).abs() < 1e-6,
            "class {k}: {} vs {}",
            net_out[k],
            out - inn
        );
    }
    // PCE counts trucks twice.
    for v in &r.links {
        let pce = v.ab_by_class[0] + 2.0 * v.ab_by_class[1];
        assert!((v.ab_pce - pce).abs() < 1e-6);
    }
    // Congested skims are at least free-flow.
    let ff = zm.free_flow_skims().unwrap();
    for (c, f) in r.congested_skims.time_min.iter().zip(&ff.time_min) {
        assert!(*c >= *f - 1e-9);
    }
    // A period with half the capacity is slower.
    let mut half = input.clone();
    half.capacity_factor = 0.5;
    let r2 = zm.assign(&half).unwrap();
    let total =
        |r: &tm_roadnet::PeriodAssignment| -> f64 { r.congested_skims.time_min.iter().sum() };
    assert!(total(&r2) > total(&r));
}

#[test]
fn same_inputs_same_outputs() {
    let a = build();
    let b = build();
    assert_eq!(a, b);
    assert_eq!(car_link_table_csv(&a), car_link_table_csv(&b));
    let za = connect_zones(&a, &zones(), &ConnectorOptions::default()).unwrap();
    let zb = connect_zones(&b, &zones(), &ConnectorOptions::default()).unwrap();
    assert_eq!(za.free_flow_skims().unwrap(), zb.free_flow_skims().unwrap());
}

#[test]
fn exports() {
    let net = build();
    let csv = car_link_table_csv(&net);
    assert_eq!(csv.lines().count(), net.car.links.len() + 1);
    assert!(
        csv.lines()
            .next()
            .unwrap()
            .starts_with("link_id,a_node,b_node")
    );
    let vols: Vec<f64> = (0..net.car.links.len()).map(|i| i as f64).collect();
    let gj = car_links_geojson(&net, &[("volume", &vols)]);
    let v: serde_json::Value = serde_json::from_str(&gj).unwrap();
    let feats = v["features"].as_array().unwrap();
    assert_eq!(feats.len(), net.car.links.len());
    assert_eq!(feats[2]["properties"]["volume"], 2.0);
    assert_eq!(feats[0]["geometry"]["type"], "LineString");
    assert!(v["attribution"].as_str().unwrap().contains("OpenStreetMap"));
    for f in feats {
        let p = &f["properties"];
        for key in [
            "class",
            "speed_ab_mph",
            "lanes_ab",
            "capacity_ab_vph",
            "speed_tagged",
            "lanes_tagged",
        ] {
            assert!(!p[key].is_null(), "{key}");
        }
    }
}

#[test]
fn area_type_polygons_set_speeds() {
    let osm = toy_osm();
    let mut opts = BuildOptions::default();
    // The whole grid is rural: with no typical speed, residential streets
    // run at MTC's rural collector speed (35 mph) and the freeway at 65 mph.
    opts.area_types.push(tm_roadnet::AreaTypeZone {
        polygon: Polygon::new(vec![vec![
            pos(-5.0, -5.0),
            pos(10.0, -5.0),
            pos(10.0, 10.0),
            pos(-5.0, 10.0),
        ]]),
        area_type: AreaType::Rural,
        terrain: None,
    });
    let net = build_network(&osm, Some(&county()), &opts);
    let res = net
        .car
        .links
        .iter()
        .find(|l| l.highway == "residential")
        .unwrap();
    assert!((res.ab.free_flow_mph - 35.0).abs() < 1e-9);
    assert!(!res.area_type_defaulted && !res.area_type_from_nearest_zone);
    // Rural two-lane road, level terrain: 1,100 vehicles per lane per hour.
    assert_eq!(res.ab.capacity_vph, 1100.0);
    assert_eq!((res.ab.bpr_alpha, res.ab.bpr_beta), (0.15, 4.0));
    let fwy = net
        .car
        .links
        .iter()
        .find(|l| l.class == FacilityClass::Freeway)
        .unwrap();
    assert!((fwy.ab.free_flow_mph - 65.0).abs() < 1e-9);
}

// ---------------------------------------------------------------------------
// MTC Travel Model One's curves as an option (`VolumeDelayCurves::Mtc`).
// The expected values below are typed from MTC's files at commit
// 69217ac37f4d59f2a70a699da2c1800daac249f6, not read from the builder's
// tables: `FreeFlowSpeed.block` lines 49 to 58 (CAPCLASS 41 to 50, MTC area
// type 4, which the builder reads for suburban, the toy's area type) and
// `SpeedFlowCurve.block` lines 3 to 27.

fn mtc_build() -> tm_roadnet::RoadNetwork {
    let opts = BuildOptions {
        volume_delay: tm_roadnet::VolumeDelayCurves::Mtc,
        ..BuildOptions::default()
    };
    build_network(&toy_osm(), Some(&county()), &opts)
}

/// The demand of `assignment_converges_and_conserves_flow`.
fn mtc_test_demand(z: usize) -> Vec<VehicleClass> {
    let mut cars = vec![0.0; z * z];
    let mut trucks = vec![0.0; z * z];
    for i in 0..z {
        for j in 0..z {
            if i != j {
                cars[i * z + j] = 300.0 + 60.0 * i as f64 + 10.0 * j as f64;
                trucks[i * z + j] = 20.0;
            }
        }
    }
    vec![
        VehicleClass {
            name: "car".into(),
            pce: 1.0,
            trips: cars,
        },
        VehicleClass {
            name: "truck".into(),
            pce: 2.0,
            trips: trucks,
        },
    ]
}

#[test]
fn mtc_curves_are_off_by_default_and_change_nothing_else() {
    let base = build();
    assert!(!base.uses_akcelik());
    let text = serde_json::to_string(&base).unwrap();
    assert!(!text.contains("akcelik") && !text.contains("volume_delay"));
    let zm = connect_zones(&base, &zones(), &ConnectorOptions::default()).unwrap();
    assert_eq!(
        zm.car.graph.field_names,
        ["time", "distance", "capacity", "alpha", "beta"]
    );

    let mtc = mtc_build();
    assert!(mtc.uses_akcelik());
    let mut back = mtc.clone();
    back.set_volume_delay_curves(tm_roadnet::VolumeDelayCurves::Bpr);
    assert_eq!(back, base, "only the curves differ");
    let zm = connect_zones(&mtc, &zones(), &ConnectorOptions::default()).unwrap();
    assert_eq!(
        zm.car.graph.field_names,
        [
            "time",
            "distance",
            "capacity",
            "alpha",
            "beta",
            "vdf",
            "vdf_alpha",
            "akcelik_delay_h2",
            "tau"
        ]
    );
}

#[test]
fn mtc_curve_parameters_follow_mtcs_files() {
    let net = mtc_build();
    let mut by_class = std::collections::BTreeMap::new();
    for l in &net.car.links {
        assert_eq!(l.area_type, AreaType::Suburban);
        // (MTC facility type, CritSpd of CAPCLASS 40 + type), or None for BPR.
        let expect = match l.class {
            FacilityClass::Freeway => None,
            FacilityClass::Expressway => Some((3, 16.480)),
            FacilityClass::Ramp => Some((5, 16.480)),
            FacilityClass::Arterial => Some((7, 14.126)),
            FacilityClass::Collector | FacilityClass::Local => Some((4, 11.772)),
            FacilityClass::Connector => unreachable!(),
        };
        by_class
            .entry(l.class.label())
            .or_insert((0, expect.is_some()))
            .0 += 1;
        for d in std::iter::once(&l.ab).chain(l.ba.as_ref()) {
            match (expect, d.akcelik) {
                (None, None) => {}
                (Some((ft, crit)), Some(a)) => {
                    assert_eq!(a.capclass, 40 + ft);
                    assert_eq!(a.critical_speed_mph, crit);
                    let tc = l.length_mi / crit;
                    let to = l.length_mi / d.free_flow_mph;
                    let j = (tc - to) * (tc - to);
                    assert!((a.delay_h2 - j).abs() <= 1e-15 * j.max(1e-300));
                }
                (e, a) => panic!("link {}: expected {e:?}, found {a:?}", l.id),
            }
        }
    }
    println!("links by class (count, Akcelik): {by_class:?}");
    assert!(by_class["freeway"].0 > 0 && by_class["arterial"].0 > 0);
    let n = net
        .notices
        .iter()
        .filter(|n| n.topic == tm_roadnet::build::MTC_CURVES_TOPIC)
        .count();
    assert_eq!(n, 1);
}

/// Congested times from the assignment against MTC's Cube expressions
/// written out here (`SpeedFlowCurve.block`): the freeway BPR variation and
/// the Akcelik curve with `lw.Ja10000` from `FreeFlowSpeed.block` lines 77
/// to 85. And `congested_link_times` at the assigned volumes reproduces the
/// assignment's times bit for bit.
#[test]
fn mtc_assignment_times_follow_mtcs_formulas() {
    let net = mtc_build();
    let zs = zones();
    let zm = connect_zones(&net, &zs, &ConnectorOptions::default()).unwrap();
    let factor = 1.0;
    let mut input = PeriodAssignmentInput::new("AM", mtc_test_demand(zs.len()), factor);
    input.max_iterations = 500;
    let r = zm.assign(&input).unwrap();
    println!("{} iterations, final gap {:.3e}", r.iterations, r.final_gap);
    assert!(r.converged, "final gap {}", r.final_gap);

    let (mut akcelik, mut freeway, mut over) = (0, 0, 0);
    let mut worst = 0.0f64;
    for (l, v) in net.car.links.iter().zip(&r.links) {
        assert_eq!(l.id, v.link_id);
        let dirs = [(&l.ab, v.ab_pce, v.ab_time_min)]
            .into_iter()
            .chain(l.ba.as_ref().map(|d| (d, v.ba_pce, v.ba_time_min)));
        for (d, pce, time) in dirs {
            if l.length_mi == 0.0 || pce == 0.0 {
                continue;
            }
            let x = pce / (d.capacity_vph * factor);
            let dist = l.length_mi;
            let expect = match d.akcelik {
                Some(a) => {
                    akcelik += 1;
                    let tc = dist / a.critical_speed_mph;
                    let to = dist / d.free_flow_mph;
                    let ja10000 = ((tc - to) * (tc - to)) / (dist * dist) * 10000.0;
                    60.0 * ((dist / d.free_flow_mph)
                        + (0.25
                            * ((x - 1.0)
                                + ((x - 1.0).powi(2)
                                    + (16.0 * (ja10000 / 10000.0) * x * dist.powi(2)))
                                .sqrt())))
                }
                None => {
                    assert_eq!(l.class, FacilityClass::Freeway);
                    freeway += 1;
                    d.time_min * (1.0 + 0.20 * (x / 0.75).powi(6))
                }
            };
            over += usize::from(x > 1.0);
            let rel = (time - expect).abs() / expect;
            worst = worst.max(rel);
            assert!(
                rel <= 1e-12,
                "link {}: assignment {time}, MTC formula {expect}",
                l.id
            );
        }
    }
    println!(
        "{akcelik} Akcelik and {freeway} freeway directions with volume, {over} over capacity; worst relative difference from MTC's formula {worst:.2e}"
    );
    assert!(akcelik > 10 && freeway > 0 && over > 0);

    let ab: Vec<f64> = r.links.iter().map(|v| v.ab_pce).collect();
    let ba: Vec<f64> = r.links.iter().map(|v| v.ba_pce).collect();
    let t = tm_roadnet::congested_link_times(&net, &ab, &ba, factor).unwrap();
    for (k, (l, v)) in net.car.links.iter().zip(&r.links).enumerate() {
        assert_eq!(
            t.ab_min[k].to_bits(),
            v.ab_time_min.to_bits(),
            "link {}",
            l.id
        );
        if l.ba.is_some() {
            assert_eq!(
                t.ba_min[k].to_bits(),
                v.ba_time_min.to_bits(),
                "link {}",
                l.id
            );
        }
    }
}

/// On a default network, `congested_link_times` is the BPR expression
/// `tm-run` evaluates today (`assign::link_times`), and both equal the
/// assignment's own times.
#[test]
fn default_congested_times_match_the_assignment_and_the_runs_formula() {
    let net = build();
    let zs = zones();
    let zm = connect_zones(&net, &zs, &ConnectorOptions::default()).unwrap();
    let factor = 4.0;
    let mut input = PeriodAssignmentInput::new("AM", mtc_test_demand(zs.len()), factor);
    input.max_iterations = 500;
    let r = zm.assign(&input).unwrap();
    let ab: Vec<f64> = r.links.iter().map(|v| v.ab_pce).collect();
    let ba: Vec<f64> = r.links.iter().map(|v| v.ba_pce).collect();
    let t = tm_roadnet::congested_link_times(&net, &ab, &ba, factor).unwrap();
    for (k, (l, v)) in net.car.links.iter().zip(&r.links).enumerate() {
        for (dir, time) in [(0, v.ab_time_min), (1, v.ba_time_min)] {
            let d = if dir == 0 {
                &l.ab
            } else {
                l.ba.as_ref().unwrap_or(&l.ab)
            };
            let pce = if dir == 0 { ab[k] } else { ba[k] };
            // tm-run's assign::link_times, written out.
            let mut out = [0.0];
            tm_net::vdf::bpr(
                &mut out,
                &[pce],
                &[d.capacity_vph * factor],
                &[d.time_min.max(tm_roadnet::zones::MIN_LINK_TIME_MIN)],
                &[d.bpr_alpha],
                &[d.bpr_beta],
            );
            let got = if dir == 0 { t.ab_min[k] } else { t.ba_min[k] };
            assert_eq!(got.to_bits(), out[0].to_bits(), "link {} dir {dir}", l.id);
            if dir == 0 || l.ba.is_some() {
                assert_eq!(got.to_bits(), time.to_bits(), "link {} dir {dir}", l.id);
            }
        }
    }
}

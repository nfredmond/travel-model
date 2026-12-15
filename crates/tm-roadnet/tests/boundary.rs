//! Roads that leave the region: the link across the county line is kept
//! when asked, listed as a boundary crossing, and an external station joined
//! at its outer end can send and receive car trips without changing any
//! skim between zones. Hand-built networks; expected values worked by hand.

use tm_data::geo::RegionShape;
use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader, compute_coverage};
use tm_roadnet::{
    BuildOptions, ConnectorOptions, LonLat, StationInput, ZoneInput, build_network, connect_zones,
    connect_zones_with_stations,
};

const D: f64 = 0.01;
const LON0: f64 = -73.20;
const LAT0: f64 = 44.50;

#[path = "support/station_gates.rs"]
mod station_gates;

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
    fn node(&mut self, id: i64, p: LonLat, in_buffer: bool) {
        self.nodes.push(OsmNode {
            id,
            version: Some(1),
            lat_e7: (p.lat * 1e7).round() as i32,
            lon_e7: (p.lon * 1e7).round() as i32,
            in_region: in_buffer,
            tags: Default::default(),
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
        let coverage = compute_coverage(&self.nodes, &self.ways, &county());
        OsmNetworkData {
            source: OsmSource {
                extract_id: "toy".into(),
                extract_name: "toy".into(),
                extract_method: "built by hand".into(),
                pbf_url: String::new(),
                file_url: String::new(),
                data_timestamp_utc: "2026-11-16T00:00:00Z".into(),
                timestamp_method: "fixed".into(),
                header: PbfHeader::default(),
                pbf_size_bytes: 0,
                pbf_sha256: String::new(),
                md5_verified: false,
                retrieved_utc: "2026-11-16T00:00:00Z".into(),
            },
            region_name: "Boundary Toy".into(),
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

/// The county: rows and columns 0 to 10.
fn county() -> RegionShape {
    RegionShape::new(
        &[vec![
            pos(0.0, 0.0),
            pos(0.0, 10.0),
            pos(10.0, 10.0),
            pos(10.0, 0.0),
        ]],
        0.0,
    )
    .unwrap()
}

/// A loop of local streets inside the county (rows 2 and 6, columns 2 and
/// 8), and:
///
/// - Main Street, a two-way collector, east from the loop's corner at
///   (2, 8) to (2, 13), outside the county, and on to (2, 20), beyond the
///   buffer. Its segment across the line runs from column 8 to column 13,
///   so its midpoint (column 10.5) is outside.
/// - A divided freeway, two one-way carriageways, from (6, 8) out to
///   (6, 13) and (6.1, 13) back in, joined to the loop by ramps.
fn toy(keep: bool) -> tm_roadnet::RoadNetwork {
    let mut t = Toy::default();
    for (id, r, c) in [(1, 2.0, 2.0), (2, 2.0, 8.0), (3, 6.0, 8.0), (4, 6.0, 2.0)] {
        t.node(id, pos(r, c), true);
    }
    t.way(10, &[1, 2, 3, 4, 1], &[("highway", "residential")]);
    // Main Street.
    t.node(20, pos(2.0, 13.0), true);
    t.node(21, pos(2.0, 20.0), false);
    t.way(
        30,
        &[2, 20, 21],
        &[("highway", "tertiary"), ("name", "Main Street")],
    );
    // Freeway carriageways.
    t.node(40, pos(6.0, 13.0), true);
    t.node(41, pos(6.0, 20.0), false);
    t.node(42, pos(6.1, 20.0), false);
    t.node(43, pos(6.1, 13.0), true);
    t.node(44, pos(6.1, 8.0), true);
    t.way(
        50,
        &[3, 40, 41],
        &[("highway", "motorway"), ("ref", "I 9"), ("oneway", "yes")],
    );
    t.way(
        51,
        &[42, 43, 44, 3],
        &[("highway", "motorway"), ("ref", "I 9"), ("oneway", "yes")],
    );
    let opts = BuildOptions {
        keep_boundary_crossings: keep,
        ..BuildOptions::default()
    };
    build_network(&t.finish(), Some(&county()), &opts)
}

fn zones() -> Vec<ZoneInput> {
    vec![
        ZoneInput {
            id: 1,
            centroid: pos(2.0, 2.0),
            polygon: None,
        },
        ZoneInput {
            id: 2,
            centroid: pos(6.0, 8.0),
            polygon: None,
        },
    ]
}

#[test]
fn a_road_leaving_the_region_keeps_its_link_across_the_line_when_asked() {
    // Without the option, Main Street's crossing segment (midpoint outside)
    // is a dead end outside the county and is pruned away: no crossing.
    let off = toy(false);
    assert!(
        off.car
            .links
            .iter()
            .all(|l| !l.osm_way_ids.contains(&30) || l.inside_region),
        "the crossing segment is pruned without the option"
    );
    assert!(off.boundary_crossings.iter().all(|c| {
        !off.car.links[(c.link_id - 1) as usize]
            .osm_way_ids
            .contains(&30)
    }));
    // With it, the segment is kept and listed, its outer node outside.
    let on = toy(true);
    let main: Vec<_> = on
        .boundary_crossings
        .iter()
        .filter(|c| {
            on.car.links[(c.link_id - 1) as usize]
                .osm_way_ids
                .contains(&30)
        })
        .collect();
    assert_eq!(main.len(), 1, "{:?}", on.boundary_crossings);
    let c = main[0];
    assert_eq!(c.outward, None, "Main Street is two-way");
    assert_eq!(on.car.node(c.outer_node).osm_node_id, 20);
    assert_eq!(on.car.node(c.inner_node).osm_node_id, 2);
    assert!(
        (c.point.lon - pos(2.0, 10.5).lon).abs() < 1e-9,
        "the crossing point is the midpoint of the pair of points either side of the line"
    );
    // Both freeway carriageways cross: one outward, one inward.
    let mut fwy: Vec<Option<bool>> = on
        .boundary_crossings
        .iter()
        .filter(|c| on.car.links[(c.link_id - 1) as usize].route_ref.as_deref() == Some("I 9"))
        .map(|c| c.outward)
        .collect();
    fwy.sort();
    assert_eq!(fwy, vec![Some(false), Some(true)]);
}

#[test]
fn a_station_reaches_every_zone_and_leaves_zone_skims_alone() {
    let net = toy(true);
    let base = connect_zones(&net, &zones(), &ConnectorOptions::default()).unwrap();
    let main = net
        .boundary_crossings
        .iter()
        .find(|c| c.outward.is_none())
        .unwrap();
    let fwy: Vec<i64> = net
        .boundary_crossings
        .iter()
        .filter(|c| c.outward.is_some())
        .map(|c| c.outer_node)
        .collect();
    let stations = vec![
        StationInput {
            id: 3,
            location: main.point,
            nodes: vec![main.outer_node],
        },
        StationInput {
            id: 4,
            location: pos(6.05, 10.0),
            nodes: fwy,
        },
    ];
    let ext = connect_zones_with_stations(&net, &zones(), &stations, &ConnectorOptions::default())
        .unwrap();
    assert_eq!(ext.zones.len(), 4);
    let s0 = base.free_flow_skims().unwrap();
    let s1 = ext.free_flow_skims().unwrap();
    for o in 0..2 {
        for d in 0..2 {
            assert_eq!(s0.time(o, d), s1.time(o, d), "zone skim {o} to {d}");
            assert_eq!(s0.distance(o, d), s1.distance(o, d));
        }
    }
    for st in 2..4 {
        for z in 0..2 {
            assert!(s1.time(st, z).is_finite(), "station {st} to zone {z}");
            assert!(s1.time(z, st).is_finite(), "zone {z} to station {st}");
        }
    }
    // A trip from the freeway station into the region uses the inward
    // carriageway, which no trip between zones could use before.
    let path = ext.car_path(3, 1, None).unwrap();
    let inward = net
        .boundary_crossings
        .iter()
        .find(|c| c.outward == Some(false))
        .unwrap();
    assert!(path.iter().any(|(l, _)| *l == inward.link_id), "{path:?}");
    // Assignment takes station rows and columns.
    let z = 4;
    let mut trips = vec![0.0; z * z];
    trips[3 * z] = 100.0;
    let a = ext
        .assign(&tm_roadnet::PeriodAssignmentInput::new(
            "AM",
            vec![tm_roadnet::VehicleClass {
                name: "external".into(),
                pce: 1.0,
                trips,
            }],
            1.0,
        ))
        .unwrap();
    let v = &a.links[(inward.link_id - 1) as usize];
    assert!((v.ab_by_class[0] - 100.0).abs() < 1e-9, "{v:?}");
    // Walking to a station has no path.
    let w = ext.walk_distance().unwrap();
    assert!(!w.distance_mi[2].is_finite());
}

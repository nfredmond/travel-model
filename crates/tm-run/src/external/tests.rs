use super::factors::{StationClass, TimeOfDay};
use super::*;
use tm_roadnet::LonLat;

pub(super) fn station(id: i64, aadt: f64, su: f64, cu: f64) -> Station {
    Station {
        id,
        road: format!("road {id}"),
        side: "east".into(),
        class: StationClass::Freeway,
        class_from: String::new(),
        location: LonLat {
            lon: -73.0,
            lat: 44.5,
        },
        links: Vec::new(),
        nodes: Vec::new(),
        offset_m: (0.0, 0.0),
        count: None,
        aadt,
        single_unit: su,
        combination: cu,
        volume_source: String::new(),
        road_key: None,
        heading: (0.0, 0.0),
        from_outside_stretch: false,
        both_ends: false,
    }
}

/// Two zones and two stations (assignment zones 3 and 4).
fn setup() -> ExternalSetup {
    let stations = vec![
        station(3, 10_000.0, 500.0, 500.0),
        station(4, 4_000.0, 0.0, 400.0),
    ];
    let tt = through::balance(&[2_000.0, 2_000.0], &|_, _| true);
    let commute = commute::CommuteTrips {
        flows: vec![
            commute::CommuteFlow {
                zone: 0,
                station: 0,
                residents: true,
                workers: 100.0,
                vehicle_trips_each_way: 60.0,
            },
            commute::CommuteFlow {
                zone: 1,
                station: 1,
                residents: false,
                workers: 50.0,
                vehicle_trips_each_way: 30.0,
            },
        ],
        ..Default::default()
    };
    let by_station = vec![120.0, 60.0];
    let split = split_stations(&stations, &tt, &by_station);
    ExternalSetup {
        zones: 2,
        stations,
        through: tt,
        commute,
        split,
        nonwork_weight: vec![1.0, 3.0],
        truck_ends: vec![vec![100.0, 50.0], vec![40.0, 20.0], vec![10.0, 30.0]],
        period_hours: vec![
            ("EA".into(), vec![3, 4, 5]),
            ("AM".into(), vec![6, 7, 8, 9]),
            ("MD".into(), vec![10, 11, 12, 13, 14]),
            ("PM".into(), vec![15, 16, 17, 18]),
            ("EV".into(), vec![19, 20, 21, 22, 23, 0, 1, 2]),
        ],
        out_share: vec![0.5, 0.0],
        ..ExternalSetup::default()
    }
}

#[test]
fn a_stations_count_splits_into_through_trucks_commuters_and_the_rest() {
    let s = setup();
    // Through: 1,000 a day each way between the two stations; each pair's
    // initial truck share is the mean, capped at both stations.
    let a = &s.split[0];
    assert!(
        (a.through_auto + a.through_single_unit + a.through_combination - 2_000.0).abs() < 1e-6
    );
    assert_eq!(a.through_single_unit, 0.0, "second station has none");
    assert!((a.through_combination - 2_000.0 * 0.5 * (0.05 + 0.1)).abs() < 1e-6);
    // All single units must have one end inside.
    assert!((a.single_unit - 500.0).abs() < 1e-6);
    assert!((a.combination - 350.0).abs() < 1e-6);
    // 2,000 through, 150 of them trucks.
    assert!((a.through_auto - 1_850.0).abs() < 1e-6);
    assert!((a.commute - 120.0).abs() < 1e-12);
    assert!((a.nonwork - (10_000.0 - 1_000.0 - 1_850.0 - 120.0)).abs() < 1e-6);
    assert_eq!(a.commute_over_count, 0.0);
    // A count too small for its commuters keeps the commuters and says so.
    let small = split_stations(
        &[station(3, 100.0, 0.0, 0.0)],
        &through::balance(&[0.0], &|_, _| false),
        &[150.0],
    );
    assert_eq!(small[0].nonwork, 0.0);
    assert!((small[0].commute_over_count - 50.0).abs() < 1e-12);
}

#[test]
fn through_trucks_respect_both_counts_and_residuals_are_explicit() {
    let stations = [
        station(3, 1_000.0, 0.0, 0.0),
        station(4, 1_000.0, 500.0, 0.0),
    ];
    for (ends, expected_excess) in [(500.0, 0.0), (800.0, 300.0)] {
        let through = through::balance(&[ends, ends], &|_, _| true);
        let split = split_stations(&stations, &through, &[0.0, 0.0]);
        assert_eq!(split[0].through_single_unit, 0.0);
        assert_eq!(split[1].through_single_unit, 0.0);
        assert!((split[1].through_over_count - expected_excess).abs() < 1e-6);
        for p in split {
            let total = p.through_auto
                + p.through_single_unit
                + p.through_combination
                + p.single_unit
                + p.combination
                + p.commute
                + p.nonwork;
            assert!((total - 1_000.0 - p.through_over_count - p.commute_over_count).abs() < 1e-6);
        }
    }
}

#[test]
fn components_put_each_trip_where_it_belongs_and_keep_the_totals() {
    let s = setup();
    let n = 4;
    // Every trip takes 10 minutes.
    let time = vec![10.0; n * n];
    let (comps, unplaced) = components(&s, &time);
    assert_eq!(unplaced, Unplaced::default());
    let get = |name: &str| comps.iter().find(|c| c.name == name).unwrap();
    // Residents of zone 1 to station 3, and back.
    let to = get("commute_residents_to_work");
    assert_eq!(to.class, RESIDENT_EXTERNAL);
    assert_eq!(get("commute_residents_from_work").class, RESIDENT_EXTERNAL);
    assert_eq!(get("commute_nonresidents_from_work").class, 0);
    assert_eq!(get("commute_nonresidents_to_work").class, 0);
    assert_eq!(get("through_auto").class, 0);
    assert_eq!(to.daily[2], 60.0);
    assert_eq!(get("commute_residents_from_work").daily[2 * n], 60.0);
    // Workers from station 4 to zone 2, and back.
    assert_eq!(get("commute_nonresidents_to_work").daily[3 * n + 1], 30.0);
    assert_eq!(get("commute_nonresidents_from_work").daily[n + 3], 30.0);
    // Non-work: the station's cars, all placed, split by the zones' pull
    // (1 to 3) at equal times.
    let nw = get("nonwork_crossing_residents");
    let incoming = get("nonwork_crossing_nonresidents");
    assert_eq!(nw.class, RESIDENT_EXTERNAL);
    assert_eq!(incoming.class, 0);
    let residents: f64 = nw.daily.iter().sum();
    let total = residents + incoming.daily.iter().sum::<f64>();
    let want: f64 = s.split.iter().map(|x| x.nonwork).sum();
    assert!((total - want).abs() < 1e-6);
    assert!((residents - want * factors::NONWORK_RESIDENT_SHARE).abs() < 1e-6);
    assert!((nw.daily[2 * n + 1] / nw.daily[2 * n] - 3.0).abs() < 1e-9);
    // Through trips only between stations, by class.
    let ta = get("through_auto");
    assert!(ta.daily[2 * n + 3] > 0.0 && ta.daily[0] == 0.0);
    let all_through: f64 = ["through_auto", "through_single_unit", "through_combination"]
        .iter()
        .map(|c| get(c).daily.iter().sum::<f64>())
        .sum();
    assert!((all_through - s.through.total()).abs() < 1e-6);
    // Trucks crossing the edge come out of the zones' own trip ends: the
    // single-unit trucks at the stations (500 + 0) divide in proportion
    // to pulls 40 : 20. The zones' own origins never go below zero.
    let ii = get("internal_single_unit");
    let ext = get("external_single_unit");
    let ext_total: f64 = ext.daily.iter().sum();
    assert!((ext_total - 500.0).abs() < 1e-6);
    // Check the actual loading tables, not just the station summary.
    for (k, station) in s.stations.iter().enumerate() {
        let row = s.zones + k;
        let ends: f64 = comps
            .iter()
            .map(|c| {
                (0..n)
                    .map(|j| c.daily[row * n + j] + c.daily[j * n + row])
                    .sum::<f64>()
            })
            .sum();
        assert!((ends - station.aadt).abs() < 1e-6, "station {k}: {ends}");
    }
    assert!(ii.daily.iter().all(|v| *v >= 0.0));
    // Light commercial vehicles never cross the edge here: all of their
    // trip ends stay inside.
    let light: f64 = get("internal_light").daily.iter().sum();
    assert!((light - 150.0).abs() < 1e-6);
    // By period, every class keeps its daily total.
    let per = by_period(&comps, &s.period_hours, n);
    for c in 0..CLASSES.len() {
        let daily: f64 = comps
            .iter()
            .filter(|x| x.class == c)
            .map(|x| x.daily.iter().sum::<f64>())
            .sum();
        let periods: f64 = per.iter().map(|p| p[c].iter().sum::<f64>()).sum();
        assert!((daily - periods).abs() < 1e-6, "class {c}");
    }
    // Commuters go to work in the morning: more of them in AM than in PM.
    let am = TimeOfDay::ToWork.period_shares(&s.period_hours)[1];
    let pm = TimeOfDay::ToWork.period_shares(&s.period_hours)[3];
    assert!(am > 4.0 * pm);
}

#[test]
fn trips_with_no_path_are_reported_not_kept() {
    let s = setup();
    let n = 4;
    let mut time = vec![10.0; n * n];
    // Station 3 reaches nothing.
    for j in 0..n {
        time[2 * n + j] = f64::INFINITY;
        time[j * n + 2] = f64::INFINITY;
    }
    let (_, unplaced) = components(&s, &time);
    assert!((unplaced.nonwork - s.split[0].nonwork).abs() < 1e-6);
    assert!(unplaced.trucks_external > 0.0);
}

fn table(name: &str, index: Vec<i64>, cols: Vec<(&str, Column)>) -> Table {
    let mut t = Table::new(name, "id", index);
    for (c, v) in cols {
        t.set(c, v).unwrap();
    }
    t
}

#[test]
fn out_commuters_work_tours_leave_the_road_loading_by_the_lodes_share() {
    let s = setup();
    let hh = table(
        "households",
        vec![1, 2],
        vec![
            ("home_zone_id", Column::I64(vec![1, 2])),
            ("sample_rate", Column::F64(vec![0.5, 1.0])),
        ],
    );
    let tours = table(
        "tours",
        vec![10, 11, 12],
        vec![("number_of_participants", Column::I64(vec![1, 1, 2]))],
    );
    let text = |v: &[&str]| Column::Str(v.iter().map(|s| Some(s.to_string())).collect());
    let trips = table(
        "trips",
        vec![100, 101, 102, 103, 104],
        vec![
            ("household_id", Column::I64(vec![1, 1, 1, 2, 1])),
            ("tour_id", Column::I64(vec![10, 10, 11, 10, 12])),
            (
                "primary_purpose",
                text(&["work", "work", "atwork", "work", "shopping"]),
            ),
            (
                "trip_mode",
                text(&[
                    "DRIVEALONEFREE",
                    "WALK",
                    "SHARED2FREE",
                    "DRIVEALONEFREE",
                    "DRIVEALONEFREE",
                ]),
            ),
            // As the engine holds it: a float column.
            ("depart", Column::F64(vec![7.0, 7.0, 12.0, 7.0, 7.0])),
            ("origin", Column::I64(vec![1, 1, 2, 2, 1])),
            ("destination", Column::I64(vec![2, 2, 2, 1, 2])),
        ],
    );
    let r = work_tour_removal(&[hh, tours, trips], &s.out_share, 2, &s.period_hours).unwrap();
    // AM, drive alone, 1 to 2: half of one trip, expanded by the sample
    // rate 0.5: 1.0. The walk trip and the shopping tour are not touched;
    // household 2's zone has no out-commuters.
    assert!((r[1][0][1] - 1.0).abs() < 1e-12, "{:?}", r[1][0]);
    assert_eq!(r[1][0].iter().sum::<f64>(), 1.0);
    // MD, shared ride 2, 2 to 2: 0.5 share x 0.5 vehicles / 0.5 rate.
    assert!((r[2][1][3] - 0.5).abs() < 1e-12);
    let total: f64 = r.iter().flatten().flatten().sum();
    assert!((total - 1.5).abs() < 1e-12);
}

/// Residents' non-work trips across the edge (decision 147): each zone's
/// share of crossing trips comes out of its households' non-work tours, in
/// proportion, up to all of them; work, school, and walk trips stay.
#[test]
fn residents_nonwork_trips_across_the_edge_leave_the_road_loading() {
    let s = setup();
    let hh = table(
        "households",
        vec![1, 2],
        vec![
            ("home_zone_id", Column::I64(vec![1, 2])),
            ("sample_rate", Column::F64(vec![0.5, 1.0])),
        ],
    );
    let tours = table(
        "tours",
        vec![10, 11, 12],
        vec![("number_of_participants", Column::I64(vec![1, 2, 1]))],
    );
    let text = |v: &[&str]| Column::Str(v.iter().map(|s| Some(s.to_string())).collect());
    let trips = table(
        "trips",
        vec![100, 101, 102, 103, 104, 105],
        vec![
            ("household_id", Column::I64(vec![1, 1, 1, 1, 2, 1])),
            ("tour_id", Column::I64(vec![10, 11, 10, 10, 12, 10])),
            (
                "primary_purpose",
                text(&["shopping", "social", "work", "school", "eatout", "othmaint"]),
            ),
            (
                "trip_mode",
                text(&[
                    "DRIVEALONEFREE",
                    "SHARED2FREE",
                    "DRIVEALONEFREE",
                    "DRIVEALONEFREE",
                    "DRIVEALONEFREE",
                    "WALK",
                ]),
            ),
            ("depart", Column::F64(vec![7.0, 12.0, 7.0, 7.0, 18.0, 7.0])),
            ("origin", Column::I64(vec![1, 1, 1, 1, 2, 1])),
            ("destination", Column::I64(vec![2, 1, 2, 2, 1, 2])),
        ],
    );
    let tables = [hh, tours, trips];
    // Zone 1's households make, on non-work tours by car: 1 / 0.5 = 2.0
    // drive-alone and 0.5 x 2 / 0.5 = 2.0 shared-ride vehicle trips; zone
    // 2's make 1.0. Work, school, and walk trips do not count.
    let made = nonwork_vehicle_trips_by_home_zone(&tables, 2, &s.period_hours).unwrap();
    assert_eq!(made, vec![4.0, 1.0]);
    // Crossing trips: 5 at zone 1, 10 at zone 2; residents' share 0.4.
    let (r, rec) = nonwork_removal(&tables, &[5.0, 10.0], 0.4, 2, &s.period_hours).unwrap();
    // Zone 1: 2 of its 4 trips, so half of each; zone 2: 4 asked, all 1.
    assert!((r[1][0][1] - 1.0).abs() < 1e-12, "{:?}", r[1][0]);
    assert!((r[2][1][0] - 1.0).abs() < 1e-12, "{:?}", r[2][1]);
    assert!((r[3][0][2] - 1.0).abs() < 1e-12, "{:?}", r[3][0]);
    let total: f64 = r.iter().flatten().flatten().sum();
    assert!((total - 3.0).abs() < 1e-12, "{total}");
    assert!((rec.asked - 6.0).abs() < 1e-12);
    assert!((rec.removed - 3.0).abs() < 1e-12);
    // No crossing trips: nothing comes out.
    let (none, rec) = nonwork_removal(&tables, &[0.0, 0.0], 0.4, 2, &s.period_hours).unwrap();
    assert_eq!(none.iter().flatten().flatten().sum::<f64>(), 0.0);
    assert_eq!(rec, NonworkRemoval::default());
    // The crossing ends come from the non-work component only, both ways.
    let n = 4;
    let mut nw = vec![0.0; n * n];
    nw[2 * n] = 3.0; // station 3 to zone 1
    nw[n + 3] = 2.0; // zone 2 to station 4
    nw[1] = 7.0; // zone 1 to zone 2: not a crossing
    let comps = [
        Component {
            name: "nonwork_crossing_nonresidents",
            class: 0,
            tod: TimeOfDay::AllTrips,
            daily: nw.clone(),
        },
        Component {
            name: "through_auto",
            class: 0,
            tod: TimeOfDay::AllTrips,
            daily: vec![1.0; n * n],
        },
    ];
    assert_eq!(nonwork_crossing_ends(&comps, 2, n), vec![3.0, 2.0]);
}

#[test]
fn edge_stubs_are_usable_once_a_station_joins_them() {
    // Covered with a built network in tm-roadnet's boundary tests; here the
    // search itself: a one-way chain 1 -> 2 -> 3 with connectors at 1
    // only is not usable; with a connector at 3 too, it is.
    let mut net = toy_network();
    assert_eq!(net.car.links.len(), 2);
    // Make the second link one-way, a dead end like a carriageway that
    // runs off the region's edge.
    net.car.links[1].ba = None;
    let first = net.car.links[0].a_node;
    let end = net.car.links[1].b_node;
    assert_eq!(usable_links(&net, &[first]), vec![true, false]);
    assert_eq!(usable_links(&net, &[first, end]), vec![true, true]);
    net.car.links[1].core = false;
    let extra = [net.car.links[1].id];
    assert!(assignable(&net.car.links[0], &[]));
    assert!(!assignable(&net.car.links[1], &[]));
    assert!(!assignable(&net.car.links[1], &[net.car.links[0].id]));
    assert!(assignable(&net.car.links[1], &extra));
}

pub(super) fn toy_network() -> tm_roadnet::RoadNetwork {
    use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader};
    let node = |id: i64, lon: f64| OsmNode {
        id,
        version: Some(1),
        lat_e7: 445_000_000,
        lon_e7: (lon * 1e7).round() as i32,
        in_region: true,
        tags: Default::default(),
    };
    let nodes = vec![node(1, -73.0), node(2, -72.99), node(3, -72.98)];
    let p = |lon: f64, lat: f64| LonLat { lon, lat };
    let square = tm_data::geo::RegionShape::new(
        &[vec![
            p(-74.0, 44.0),
            p(-72.0, 44.0),
            p(-72.0, 45.0),
            p(-74.0, 45.0),
        ]],
        0.0,
    )
    .unwrap();
    let ways = vec![
        OsmWay {
            id: 10,
            version: Some(1),
            node_ids: vec![1, 2],
            tags: vec![("highway".into(), "primary".into())],
        },
        OsmWay {
            id: 11,
            version: Some(1),
            node_ids: vec![2, 3],
            tags: vec![("highway".into(), "primary".into())],
        },
    ];
    let osm = OsmNetworkData {
        source: OsmSource {
            extract_id: "toy".into(),
            extract_name: "toy".into(),
            extract_method: String::new(),
            pbf_url: String::new(),
            file_url: String::new(),
            data_timestamp_utc: String::new(),
            timestamp_method: String::new(),
            header: PbfHeader::default(),
            pbf_size_bytes: 0,
            pbf_sha256: String::new(),
            md5_verified: false,
            retrieved_utc: String::new(),
        },
        region_name: "toy".into(),
        counties: Vec::new(),
        boundary_year: 2026,
        buffer_m: 0.0,
        nodes,
        ways,
        missing_node_refs: 0,
        undecodable_tag_elements: 0,
        pbf_passes: 1,
        coverage: tm_data::osm::compute_coverage(&[], &[], &square),
        attribution: String::new(),
        license: String::new(),
    };
    let opts = tm_roadnet::BuildOptions {
        merge_chains: false,
        ..tm_roadnet::BuildOptions::default()
    };
    tm_roadnet::build_network(&osm, None, &opts)
}

#[test]
fn trip_tables_list_cells_with_trips_and_split_them_by_period() {
    let s = setup();
    let c = Component {
        name: "commute_residents_to_work",
        class: RESIDENT_EXTERNAL,
        tod: TimeOfDay::ToWork,
        daily: vec![
            0.0, 0.0, 54.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
    };
    let text =
        String::from_utf8(trips_csv(&[&c], &s.period_hours, 4, crate::MODEL_STATUS)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].starts_with("origin,destination,component,class,daily,trips_EA,trips_AM"));
    assert!(
        lines[1].starts_with("1,3,commute_residents_to_work,resident_external_auto,54.5,"),
        "{}",
        lines[1]
    );
    // AM: 36.2 of the 54.5 the column's hours add to.
    let am: f64 = lines[1].split(',').nth(6).unwrap().parse().unwrap();
    assert!((am - 36.2).abs() < 1e-9, "{am}");
}

/// Congested times come from passenger car equivalents: 50 trucks at 2.0
/// slow a link as 100 cars do.
#[test]
fn link_times_count_trucks_by_their_passenger_car_equivalents() {
    use crate::assign::{PeriodVolumes, link_times};
    let net = toy_network();
    let l = net.car.links.len();
    let cars = PeriodVolumes {
        ab: vec![vec![3_000.0; l], vec![0.0; l]],
        ba: vec![vec![0.0; l], vec![0.0; l]],
        pce: vec![1.0, 2.0],
    };
    let mixed = PeriodVolumes {
        ab: vec![vec![2_000.0; l], vec![500.0; l]],
        ba: vec![vec![0.0; l], vec![0.0; l]],
        pce: vec![1.0, 2.0],
    };
    let a = link_times(&net, &cars, 1).unwrap();
    let b = link_times(&net, &mixed, 1).unwrap();
    assert_eq!(a.ab_min, b.ab_min);
    // Counted as vehicles, the mixed volume would be faster.
    let as_vehicles = PeriodVolumes {
        pce: Vec::new(),
        ..mixed
    };
    let c = link_times(&net, &as_vehicles, 1).unwrap();
    assert!(c.ab_min[0] < b.ab_min[0]);
}

/// A county (rows and columns 0 to 10, 0.01 degree apart) with one road
/// leaving it to the east at row 6: inside the line it is "CT 101", from
/// node 2 (column 9.5) on it is "RI 101", as when a route changes its
/// number at a state line. A residential street meets the road at node 2;
/// with `junction`, a second secondary road does too.
fn renamed_network(junction: bool) -> tm_roadnet::RoadNetwork {
    use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader};
    let pos = |r: f64, c: f64| LonLat {
        lon: -73.2 + c * 0.01,
        lat: 44.5 + r * 0.01,
    };
    let county = tm_data::geo::RegionShape::new(
        &[vec![
            pos(0.0, 0.0),
            pos(0.0, 10.0),
            pos(10.0, 10.0),
            pos(10.0, 0.0),
        ]],
        0.0,
    )
    .unwrap();
    let mut nodes = Vec::new();
    let mut node = |id: i64, p: LonLat, in_buffer: bool| {
        nodes.push(OsmNode {
            id,
            version: Some(1),
            lat_e7: (p.lat * 1e7).round() as i32,
            lon_e7: (p.lon * 1e7).round() as i32,
            in_region: in_buffer,
            tags: Default::default(),
        })
    };
    node(1, pos(6.0, 2.0), true);
    node(2, pos(6.0, 9.5), true);
    node(3, pos(6.0, 10.5), true);
    node(4, pos(6.0, 30.0), false);
    node(5, pos(8.0, 9.5), true);
    node(6, pos(2.0, 9.5), true);
    node(7, pos(8.0, 2.0), true);
    node(8, pos(2.0, 2.0), true);
    let way = |id: i64, n: &[i64], highway: &str, name: &str, r: Option<&str>| {
        let mut tags = vec![
            ("highway".to_string(), highway.to_string()),
            ("name".to_string(), name.to_string()),
        ];
        if let Some(r) = r {
            tags.push(("ref".to_string(), r.to_string()));
        }
        OsmWay {
            id,
            version: Some(1),
            node_ids: n.to_vec(),
            tags,
        }
    };
    let mut ways = vec![
        way(10, &[1, 2], "secondary", "Hartford Pike", Some("CT 101")),
        way(11, &[2, 3, 4], "secondary", "Hartford Pike", Some("RI 101")),
        way(12, &[2, 5, 7, 1], "residential", "Riley Chase Road", None),
    ];
    if junction {
        ways.push(way(
            13,
            &[2, 6, 8, 1],
            "secondary",
            "Brooklyn Road",
            Some("CT 6A"),
        ));
    }
    let coverage = tm_data::osm::compute_coverage(&nodes, &ways, &county);
    let osm = OsmNetworkData {
        source: OsmSource {
            extract_id: "toy".into(),
            extract_name: "toy".into(),
            extract_method: String::new(),
            pbf_url: String::new(),
            file_url: String::new(),
            data_timestamp_utc: String::new(),
            timestamp_method: String::new(),
            header: PbfHeader::default(),
            pbf_size_bytes: 0,
            pbf_sha256: String::new(),
            md5_verified: false,
            retrieved_utc: String::new(),
        },
        region_name: "toy".into(),
        counties: Vec::new(),
        boundary_year: 2026,
        buffer_m: 5000.0,
        nodes,
        ways,
        missing_node_refs: 0,
        undecodable_tag_elements: 0,
        pbf_passes: 1,
        coverage,
        attribution: String::new(),
        license: String::new(),
    };
    let opts = tm_roadnet::BuildOptions {
        keep_boundary_crossings: true,
        ..tm_roadnet::BuildOptions::default()
    };
    tm_roadnet::build_network(&osm, Some(&county), &opts)
}

/// An HPMS section of functional system 4 (minor arterial), rural, along
/// `path`.
pub(super) fn hpms_section(
    objectid: i64,
    route: &str,
    aadt: i64,
    path: Vec<LonLat>,
) -> tm_data::hpms::HpmsSection {
    tm_data::hpms::HpmsSection {
        objectid,
        data_year: Some(2025),
        route_id: route.into(),
        begin_point: 0.0,
        end_point: 0.1,
        f_system: Some(4),
        facility_type: Some(2),
        county_id: Some(15),
        urban_id: Some(99_999),
        through_lanes: Some(2),
        aadt: Some(aadt),
        aadt_value_text: None,
        aadt_value_date: None,
        aadt_single_unit: None,
        aadt_combination: None,
        section_length_mi: Some(0.1),
        route_number: None,
        route_name: None,
        nhs: None,
        paths: vec![path],
    }
}

/// Two counts on one route near a station can disagree: one record at a
/// bridge gave 119,000 at the county line and 54,000 a hundred meters on.
/// The station takes the nearest count and reports the range.
#[test]
fn a_station_reports_counts_that_disagree_on_its_route() {
    use tm_check::traffic::{HpmsLayer, SectionMatch};
    let pos = |r: f64, c: f64| LonLat {
        lon: -73.2 + c * 0.01,
        lat: 44.5 + r * 0.01,
    };
    let net = renamed_network(false);
    let (base, _) = stations::group_crossings(&net, 10, pos(5.0, 5.0));
    let main = base[0].links[0];
    let here = base[0].location;
    // A count at the station, and another `north` meters away.
    let range = |other: i64, route: &str, facility_type: u8, north: f64| {
        let own = if route.is_empty() { "" } else { "A101" };
        let along = |m: f64| {
            let y = here.lat + m / 111_000.0;
            vec![
                LonLat { lat: y, ..here },
                LonLat {
                    lon: here.lon + 0.001,
                    lat: y,
                },
            ]
        };
        let mut far = hpms_section(2, route, other, along(north));
        far.facility_type = Some(facility_type);
        let hpms = tm_data::hpms::HpmsRegion {
            states: vec![tm_data::hpms::HpmsState {
                state: tm_data::region::StateFips::new("09").unwrap(),
                data_year: 2025,
                service_url: String::new(),
                sections: vec![hpms_section(1, own, 10_000, along(0.0)), far],
            }],
        };
        let matches = [SectionMatch {
            layer: HpmsLayer {
                state_fips: "09".into(),
                year: 2025,
            },
            objectid: 1,
            route_id: own.into(),
            f_system: 4,
            facility_type: 2,
            aadt: 10_000,
            trucks: None,
            length_mi: 0.1,
            points: 10,
            matched_points: 10,
            model_volume: None,
            unmatched: None,
            main_link: Some(main),
            main_link_class: None,
            class_fits: Some(true),
        }];
        let mut st = base.clone();
        stations::size_stations(&mut st, &net, &matches, &hpms);
        assert_eq!(st[0].aadt, 10_000.0);
        let r = st[0].count.as_ref().unwrap().route_range;
        assert_eq!(
            st[0].volume_source.contains("check which applies"),
            r.is_some()
        );
        r
    };
    assert_eq!(range(15_000, "A101", 2, 200.0), Some((10_000, 15_000)));
    assert_eq!(range(6_000, "A101", 2, 200.0), Some((6_000, 10_000)));
    assert_eq!(range(14_900, "A101", 2, 200.0), None);
    // Another route, a one-direction count and a distant count do not bear
    // on it.
    assert_eq!(range(15_000, "A102", 2, 200.0), None);
    assert_eq!(range(4_000, "A101", 1, 200.0), None);
    assert_eq!(range(15_000, "A101", 2, 1_100.0), None);
    // Two records without a route are not known to be on one.
    assert_eq!(range(15_000, "", 2, 200.0), None);
}

/// A road that changes its number or name at the line takes the count on
/// its inside stretch, not the class median. In Northeastern Connecticut
/// (round 8) RI 101, RI 138, MA 193, and nine more crossings lay 6 to 425 m
/// from a count on their own road and took the median instead.
#[test]
fn a_station_takes_the_count_on_its_road_past_a_change_of_name() {
    use tm_check::traffic::SectionMatch;
    let pos = |r: f64, c: f64| LonLat {
        lon: -73.2 + c * 0.01,
        lat: 44.5 + r * 0.01,
    };
    let center = pos(5.0, 5.0);
    let size = |junction: bool| {
        let net = renamed_network(junction);
        let (mut st, _) = stations::group_crossings(&net, 10, center);
        assert_eq!(
            st.len(),
            1,
            "{:?}",
            st.iter().map(|s| &s.road).collect::<Vec<_>>()
        );
        assert_eq!(st[0].road, "RI 101");
        let inside = net
            .car
            .links
            .iter()
            .find(|l| l.route_ref.as_deref() == Some("CT 101"))
            .expect("the inside stretch")
            .id;
        // The count on CT 101 just inside the line, and five counts of
        // the class far away (median 9,000).
        let mut sections = vec![hpms_section(
            1,
            "A101",
            5_700,
            vec![pos(6.0, 8.0), pos(6.0, 9.4)],
        )];
        let mut matches = vec![SectionMatch {
            layer: tm_check::traffic::HpmsLayer {
                state_fips: "09".into(),
                year: 2025,
            },
            objectid: 1,
            route_id: "A101".into(),
            f_system: 4,
            facility_type: 2,
            aadt: 5_700,
            trucks: None,
            length_mi: 0.1,
            points: 10,
            matched_points: 10,
            model_volume: None,
            unmatched: None,
            main_link: Some(inside),
            main_link_class: None,
            class_fits: Some(true),
        }];
        for k in 2..7 {
            sections.push(hpms_section(
                k,
                "A999",
                9_000,
                vec![pos(1.0, 1.0), pos(1.0, 1.5)],
            ));
            matches.push(SectionMatch {
                objectid: k,
                aadt: 9_000,
                route_id: "A999".into(),
                main_link: None,
                ..matches[0].clone()
            });
        }
        let hpms = tm_data::hpms::HpmsRegion {
            states: vec![tm_data::hpms::HpmsState {
                state: tm_data::region::StateFips::new("09").unwrap(),
                data_year: 2025,
                service_url: String::new(),
                sections,
            }],
        };
        stations::size_stations(&mut st, &net, &matches, &hpms);
        st.remove(0)
    };
    let s = size(false);
    assert_eq!(s.aadt, 5_700.0, "{}", s.volume_source);
    assert_eq!(s.count.as_ref().map(|c| c.objectid), Some(1));
    assert_eq!(s.class, StationClass::MinorArterial);
    // Where two roads of a class stations take meet the crossing, the
    // continuation is not guessed: the median, as before.
    let s = size(true);
    assert_eq!(s.aadt, 9_000.0, "{}", s.volume_source);
    assert!(s.count.is_none());
}

/// Through pairs: two freeways leading out opposite ways may pair; two that
/// lead the same way, or a collector, may not.
#[test]
fn through_pairs_need_roads_leading_different_ways() {
    let mut east = station(1, 10_000.0, 0.0, 0.0);
    east.heading = (1.0, 0.0);
    let mut west = station(2, 10_000.0, 0.0, 0.0);
    west.heading = (-1.0, 0.0);
    let mut east2 = station(3, 10_000.0, 0.0, 0.0);
    east2.heading = (0.9, 0.3);
    assert!(through::pair_allowed(&east, &west));
    assert!(
        !through::pair_allowed(&east, &east2),
        "about 18 degrees apart"
    );
    let mut north = station(4, 10_000.0, 0.0, 0.0);
    north.heading = (0.0, 1.0);
    assert!(through::pair_allowed(&east, &north), "90 degrees apart");
    north.class = StationClass::Collector;
    assert!(!through::pair_allowed(&east, &north));
}

/// Fills a two-zone, two-station setup from `data`, collects the notices,
/// and builds one iteration's external trips from it, as the run would.
fn fill_with(data: &setup::ExternalData) -> (ExternalSetup, Vec<(bool, String, String)>) {
    let (region, _, _, zone_of_bg) = commute::tests::sample();
    let net = toy_network();
    let mut found = vec![station(3, 0.0, 0.0, 0.0), station(4, 0.0, 0.0, 0.0)];
    found[1].location.lon = -72.5;
    let mut s = ExternalSetup {
        zones: 2,
        ..ExternalSetup::default()
    };
    let inp = setup::FillInputs {
        net: &net,
        usable: &[],
        region: &region,
        zone_of_bg,
        ff_time: &[10.0; 16],
        n: 4,
        workers: vec![60.0, 10.0],
        population: 1_000.0,
        activity: vec![
            trucks::ZoneActivity {
                jobs_by_sector: vec![5.0; 20],
                households: 10.0,
            };
            2
        ],
        jobs_known: true,
    };
    setup::fill(&mut s, found, &inp, data);
    s.period_hours = vec![
        ("EA".into(), vec![3, 4, 5]),
        ("AM".into(), vec![6, 7, 8, 9]),
        ("MD".into(), vec![10, 11, 12, 13, 14]),
        ("PM".into(), vec![15, 16, 17, 18]),
        ("EV".into(), vec![19, 20, 21, 22, 23, 0, 1, 2]),
    ];
    let mut said = Vec::new();
    setup::notices(
        &mut |w, topic, text| said.push((w, topic.to_string(), text)),
        &s,
    );
    // The run goes on: one iteration's external and truck trips build.
    let (comps, _) = components(&s, &[10.0; 16]);
    let per = by_period(&comps, &s.period_hours, 4);
    assert_eq!(per.len(), 5);
    (s, said)
}

fn missing(what: &str) -> String {
    format!("{what} is not in the data cache")
}

/// HPMS, the other states' LODES files, ACS B08301, and the Census
/// Gazetteer each missing: the setup still completes, each piece is listed
/// as not modeled, a warning says so, and the iteration's trips build.
#[test]
fn a_missing_dataset_leaves_its_piece_out_and_says_so() {
    let (_, lodes, _, _) = commute::tests::sample();
    let data = setup::ExternalData {
        hpms: Err(missing("HPMS")),
        lodes: Ok(lodes),
        outbound: Some(Err(missing("LODES for other states"))),
        commute_acs: Err(missing("ACS B08301")),
        counties: Err(missing("the Census Gazetteer county list")),
    };
    let (s, said) = fill_with(&data);
    let starts = [
        "Traffic at external stations: the HPMS traffic counts could not be read (HPMS is not in the data cache)",
        "Residents who work in other states: the other states' LODES files could not be read",
        "Work from home and car share of commuters: ACS table B08301 could not be read",
        "Commuting across the edge: the Census Gazetteer county list could not be read",
    ];
    assert_eq!(s.not_modeled.len(), starts.len(), "{:#?}", s.not_modeled);
    for (m, want) in s.not_modeled.iter().zip(starts) {
        assert!(m.starts_with(want), "{m}");
        assert!(
            said.iter()
                .any(|(w, t, text)| *w && t == "external-not-modeled" && text == m),
            "no warning for: {m}"
        );
    }
    // What each gap leaves: stations with no volume, every commuter by car
    // and none at home, and nobody routed to a station.
    assert!(
        s.stations
            .iter()
            .all(|x| x.volume_source == "no HPMS data: no volume" && x.aadt == 0.0)
    );
    let f = s.factors.as_ref().unwrap();
    assert_eq!((f.work_from_home_share, f.auto_share), (0.0, 1.0));
    assert!(s.commute.flows.is_empty());
    // Zone 0: 60 model workers x 0.4 outside; LODES for other states is
    // missing, so only the 10 of 40 jobs in Vermont count: 60 x 0.25.
    assert!((s.commute.unrouted_residents - 15.0).abs() < 1e-12);
    let summary = crate::outputs::commute_summary(&s);
    assert_eq!(summary["basis"]["outbound_read"], false);
    assert_eq!(summary["basis"]["job_type"], "JT01");
    assert_eq!(summary["estimated_residents_working_outside"], 15.0);
    assert_eq!(summary["unrouted_residents"], 15.0);
    assert_eq!(summary["unrouted_nonresidents"], 10.0);
    assert_eq!(
        summary["unrouted_vehicle_trips"],
        25.0 * f.vehicle_trips_per_worker()
    );
    assert!(said.iter().any(|(warning, topic, text)| *warning
        && topic == "external-commuting"
        && text.contains("outside-work share")));
    assert_eq!(s.through.trips.iter().sum::<f64>(), 0.0);
}

/// Without LODES, no commuter crosses the edge and work tours stay whole.
#[test]
fn without_lodes_no_commuter_crosses_the_edge() {
    let data = setup::ExternalData {
        hpms: Err(missing("HPMS")),
        lodes: Err(missing("LODES")),
        outbound: None,
        commute_acs: Err(missing("ACS B08301")),
        counties: Err(missing("the Census Gazetteer county list")),
    };
    let (s, said) = fill_with(&data);
    assert!(
        s.not_modeled
            .iter()
            .any(|m| m.starts_with("Commuting across the edge: LODES flows could not be read")),
        "{:#?}",
        s.not_modeled
    );
    assert_eq!(s.out_share, vec![0.0, 0.0]);
    assert!(s.factors.is_none() && s.commute.flows.is_empty());
    assert_eq!(
        said.iter()
            .filter(|(w, t, _)| *w && t == "external-not-modeled")
            .count(),
        s.not_modeled.len()
    );
}

/// The planner is told of every place the crossings alone would not show:
/// roads removed, long outside stretches, stations outside the counties, and
/// counts that disagree.
#[test]
fn the_notices_name_what_the_gateways_leave_out() {
    let said = |s: &ExternalSetup| {
        let mut out = Vec::new();
        setup::notices(&mut |w, _, text| out.push((w, text)), s);
        out
    };
    let mut s = ExternalSetup {
        stations: vec![station(3, 20_000.0, 0.0, 0.0), station(4, 0.0, 0.0, 0.0)],
        ..ExternalSetup::default()
    };
    let count = stations::StationCount {
        layer: tm_check::traffic::HpmsLayer {
            state_fips: "09".into(),
            year: 2025,
        },
        objectid: 1,
        route_id: "A101".into(),
        f_system: 1,
        facility_type: 2,
        aadt: 20_000,
        single_unit: None,
        combination: None,
        distance_m: 10.0,
        route_range: None,
    };
    s.stations[0].count = Some(count.clone());
    let topics = [
        "end on one of those outside stretches",
        "run 5 miles or more outside the counties",
        "where a road leads away from one that leaves and comes back",
        "the highest is at least 1.5 times the lowest",
        "both ends of a road that crosses a small part of the counties",
    ];
    let plain = said(&s);
    assert!(
        topics
            .iter()
            .all(|t| plain.iter().all(|x| !x.1.contains(t)))
    );
    s.ending_roads = vec!["NF 18 (east edge, 0.4 mi)".into()];
    s.long_returns = vec!["US 302 (north edge, 11.5 mi)".into()];
    s.stations[1].from_outside_stretch = true;
    s.stations[1].volume_source = "no volume".into();
    s.stations[0].both_ends = true;
    s.stations[0].count = Some(stations::StationCount {
        route_range: Some((12_000, 20_000)),
        ..count
    });
    let all = said(&s);
    let named = [
        (false, "NF 18 (east edge, 0.4 mi)".to_string()),
        (true, "US 302 (north edge, 11.5 mi)".to_string()),
        (
            true,
            format!("{}, 0 vehicles a day (no volume)", s.stations[1].label()),
        ),
        (
            true,
            format!("{} (20000, from 12000 to 20000)", s.stations[0].label()),
        ),
        (true, s.stations[0].label()),
    ];
    for (topic, (warning, name)) in topics.iter().zip(named) {
        let hit: Vec<_> = all.iter().filter(|x| x.1.contains(topic)).collect();
        assert_eq!(hit.len(), 1, "{topic}");
        assert!(hit[0].0 == warning && hit[0].1.contains(&name), "{hit:?}");
    }
}

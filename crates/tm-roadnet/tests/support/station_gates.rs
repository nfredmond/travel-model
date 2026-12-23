use super::*;
use tm_roadnet::{
    AkcelikCurve, BoundaryCrossing, FacilityClass, LinkDirection, LinkTimes, PeriodAssignmentInput,
    RoadNetwork, StationGate, StationMovement, VehicleClass, ZoneError, ZoneModel,
    congested_link_times, connect_zones_with_station_gates,
};

// Two expensive divided-road gates and very cheap buffer bypasses. Original
// outer nodes branch even on the physically correct inbound carriageway.
fn fixture() -> RoadNetwork {
    let mut net = toy(true);
    let node = net.car.nodes[0].clone();
    let road = net.car.links[0].clone();
    let points = [
        pos(2.0, 13.0),
        pos(2.0, 8.0),
        pos(6.0, 8.0),
        pos(6.0, 13.0),
        pos(6.0, -3.0),
        pos(2.0, -3.0),
        pos(40.0, 40.0),
        pos(40.0, 41.0),
    ];
    net.car.nodes = points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut n = node.clone();
            n.id = i as i64 + 1;
            n.osm_node_id = n.id;
            n.lon = p.lon;
            n.lat = p.lat;
            n.core = i < 6;
            n.barrier_split = false;
            n
        })
        .collect();
    let specs = [
        (1, 2, false, 10.0),
        (3, 4, false, 12.0),
        (2, 3, true, 2.0),
        (1, 4, true, 0.1),
        (1, 3, true, 0.1),
        (5, 3, false, 8.0),
        (2, 6, false, 9.0),
        (5, 6, true, 0.1),
        (5, 2, true, 0.1),
        (7, 8, true, 1.0),
    ];
    net.car.links = specs
        .iter()
        .enumerate()
        .map(|(i, &(a, b, two_way, time))| {
            let mut l = road.clone();
            l.id = i as i64 + 1;
            l.a_node = a;
            l.b_node = b;
            l.class = FacilityClass::Local;
            l.core = i != 9;
            l.length_mi = time;
            l.ab.time_min = time;
            l.ab.free_flow_mph = 60.0;
            l.ab.capacity_vph = 100.0;
            l.ab.bpr_alpha = 0.15;
            l.ab.bpr_beta = 4.0;
            l.ab.akcelik = None;
            l.ba = two_way.then(|| l.ab.clone());
            l.geometry = vec![points[(a - 1) as usize], points[(b - 1) as usize]];
            l
        })
        .collect();
    net.boundary_crossings = [
        (1, 1, 2, false),
        (2, 4, 3, true),
        (6, 5, 3, false),
        (7, 6, 2, true),
    ]
    .into_iter()
    .map(
        |(link_id, outer_node, inner_node, outward)| BoundaryCrossing {
            link_id,
            outer_node,
            inner_node,
            outward: Some(outward),
            from_outside_stretch: false,
            point: points[(outer_node - 1) as usize],
        },
    )
    .collect();
    net
}

fn inputs(net: &RoadNetwork) -> (Vec<ZoneInput>, Vec<StationInput>) {
    let zones = [2, 3, 1, 4, 5, 6]
        .into_iter()
        .enumerate()
        .map(|(i, n)| ZoneInput {
            id: i as i64 + 1,
            centroid: LonLat {
                lon: net.car.node(n).lon,
                lat: net.car.node(n).lat,
            },
            polygon: None,
        })
        .collect();
    let stations = vec![
        StationInput {
            id: 101,
            location: pos(4.0, 13.0),
            nodes: vec![1, 4],
        },
        StationInput {
            id: 102,
            location: pos(4.0, -3.0),
            nodes: vec![5, 6],
        },
    ];
    (zones, stations)
}

fn constrained(net: &RoadNetwork) -> ZoneModel {
    let (zones, stations) = inputs(net);
    let gates = [
        StationGate::from_crossings(net, &stations[0], &[2, 1]).unwrap(),
        StationGate::from_crossings(net, &stations[1], &[6, 7]).unwrap(),
    ];
    connect_zones_with_station_gates(net, &zones, &stations, &gates, &ConnectorOptions::default())
        .unwrap()
}

fn assign(
    m: &ZoneModel,
    movements: &[(usize, usize, f64)],
    pce: f64,
) -> tm_roadnet::PeriodAssignment {
    let n = m.zones.len();
    let mut trips = vec![0.0; n * n];
    for &(o, d, amount) in movements {
        trips[o * n + d] += amount;
    }
    m.assign(&PeriodAssignmentInput::new(
        "gate test",
        vec![VehicleClass {
            name: "vehicles".into(),
            pce,
            trips,
        }],
        1.0,
    ))
    .unwrap()
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-8, "{a} != {b}");
}

#[test]
fn divided_gate_forces_first_and_last_crossings_despite_buffer_branches() {
    let net = fixture();
    let (zones, stations) = inputs(&net);
    let legacy =
        connect_zones_with_stations(&net, &zones, &stations, &ConnectorOptions::default()).unwrap();
    // A control that can fail: the old graph actually uses the cheap bypass.
    assert!(
        !legacy
            .car_path(6, 1, None)
            .unwrap()
            .iter()
            .any(|&(id, _)| id == 1)
    );
    assert!(
        !legacy
            .car_path(0, 6, None)
            .unwrap()
            .iter()
            .any(|&(id, _)| id == 2)
    );
    let gated = constrained(&net);
    for destination in 0..6 {
        let path = gated.car_path(6, destination, None).unwrap();
        assert_eq!(path.first(), Some(&(1, true)), "{path:?}");
        let path = gated.car_path(destination, 6, None).unwrap();
        assert_eq!(path.last(), Some(&(2, true)), "{path:?}");
    }
    assert_eq!(
        gated.car_path(6, 7, None).unwrap(),
        vec![(1, true), (7, true)]
    );
    assert_eq!(
        gated.car_path(7, 6, None).unwrap(),
        vec![(6, true), (2, true)]
    );
    // Both free-flow and feedback Dijkstra use the same strict topology.
    let mut times = LinkTimes {
        ab_min: gated.free_flow_ab.clone(),
        ba_min: gated.free_flow_ba.clone(),
    };
    times.ab_min[0] = 1000.0;
    times.ab_min[1] = 1200.0;
    assert_eq!(
        gated.car_path(6, 7, Some(&times)).unwrap().first(),
        Some(&(1, true))
    );
    assert_eq!(
        gated.car_path(7, 6, Some(&times)).unwrap().last(),
        Some(&(2, true))
    );
    let skim = gated.car_skims(&times).unwrap();
    assert!(skim.time(6, 7) > 1000.0);
    assert!(skim.time(7, 6) > 1200.0);
    // Distances include each physical gate once, plus existing connectors.
    let skims = gated.free_flow_skims().unwrap();
    let connectors: f64 = gated
        .connectors
        .iter()
        .filter(|c| c.zone_id == 101 || c.zone_id == 102)
        .map(|c| c.length_mi)
        .sum::<f64>()
        / 2.0;
    close(skims.distance(6, 7), 19.0 + connectors);
    let walk = gated.walk_distance().unwrap();
    let bike = gated.bike_distance().unwrap();
    assert!(walk.distance_mi[6].is_infinite());
    assert!(bike.distance_mi[6].is_infinite());
}

#[test]
fn ordinary_routes_and_skims_are_unchanged_including_buffer_traffic() {
    let net = fixture();
    let (zones, stations) = inputs(&net);
    let legacy =
        connect_zones_with_stations(&net, &zones, &stations, &ConnectorOptions::default()).unwrap();
    let gated = constrained(&net);
    let old = legacy.free_flow_skims().unwrap();
    let new = gated.free_flow_skims().unwrap();
    for o in 0..6 {
        for d in 0..6 {
            assert_eq!(old.time(o, d), new.time(o, d), "time {o}->{d}");
            assert_eq!(old.distance(o, d), new.distance(o, d), "distance {o}->{d}");
            if o != d {
                assert_eq!(
                    legacy.car_path(o, d, None).unwrap(),
                    gated.car_path(o, d, None).unwrap()
                );
            }
        }
    }
    let empty = connect_zones_with_station_gates(
        &net,
        &zones,
        &stations,
        &[],
        &ConnectorOptions::default(),
    )
    .unwrap();
    assert_eq!(old, empty.free_flow_skims().unwrap());
    let a = assign(&legacy, &[(0, 1, 150.0), (2, 5, 50.0)], 1.0);
    let b = assign(&gated, &[(0, 1, 150.0), (2, 5, 50.0)], 1.0);
    for (a, b) in a.links.iter().zip(&b.links) {
        close(a.ab_pce, b.ab_pce);
        close(a.ba_pce, b.ba_pce);
        close(a.ab_time_min, b.ab_time_min);
        if a.ba_time_min.is_finite() {
            close(a.ba_time_min, b.ba_time_min);
        }
    }
}

#[test]
fn exact_gate_volumes_and_costs_survive_assignment_and_feedback() {
    let net = fixture();
    let gated = constrained(&net);
    let a = assign(
        &gated,
        &[(6, 7, 100.0), (7, 6, 70.0), (6, 0, 30.0), (1, 6, 20.0)],
        2.0,
    );
    for (id, vehicles) in [(1, 130.0), (2, 90.0), (6, 70.0), (7, 100.0)] {
        let v = &a.links[id - 1];
        close(v.ab_by_class[0], vehicles);
        close(v.ab_pce, vehicles * 2.0);
        close(
            v.ab_time_min,
            net.car.links[id - 1].ab.time_min * (1.0 + 0.15 * (vehicles * 2.0 / 100.0).powi(4)),
        );
    }
    // No part of the station demand leaks to the cheap buffer bypasses.
    for id in [4, 5, 8, 9] {
        close(a.links[id - 1].ab_pce + a.links[id - 1].ba_pce, 0.0);
    }
    assert_eq!(a.links.len(), net.car.links.len());
    let feedback = congested_link_times(
        &net,
        &a.links.iter().map(|l| l.ab_pce).collect::<Vec<_>>(),
        &a.links.iter().map(|l| l.ba_pce).collect::<Vec<_>>(),
        1.0,
    )
    .unwrap();
    for (x, y) in feedback.ab_min.iter().zip(&a.link_times().ab_min) {
        close(*x, *y);
    }
    assert_eq!(
        gated.car_path(6, 7, Some(&feedback)).unwrap(),
        vec![(1, true), (7, true)]
    );
}

fn terminal_fixture(
    connected: bool,
) -> (
    RoadNetwork,
    Vec<ZoneInput>,
    Vec<StationInput>,
    Vec<StationGate>,
) {
    // The buffer (link 4) beats the internal road (3). When disconnected
    // the buffer is the only way between the western and eastern zones.
    let mut net = fixture();
    let specs = [
        (1, 2, 1.0),
        (3, 4, 1.0),
        (if connected { 2 } else { 5 }, 3, 12.0),
        (1, 4, 0.1),
        (3, 5, 1.0),
        (5, 6, 0.5),
        (7, 8, 1.0),
    ];
    net.car.links.truncate(specs.len());
    for (l, (a, b, time)) in net.car.links.iter_mut().zip(specs) {
        l.a_node = a;
        l.b_node = b;
        l.length_mi = time;
        l.ab.time_min = time;
        l.ab.capacity_vph = 1000.;
        l.ba = Some(l.ab.clone());
    }
    net.boundary_crossings.truncate(2);
    for c in &mut net.boundary_crossings {
        c.outward = None;
    }
    let (mut zones, mut stations) = inputs(&net);
    zones.truncate(2);
    let mut gates = Vec::new();
    for (s, c) in stations.iter_mut().zip(&net.boundary_crossings) {
        s.nodes = vec![c.outer_node];
        s.location = c.point;
        gates.push(StationGate::from_crossings(&net, s, &[c.link_id]).unwrap());
    }
    (net, zones, stations, gates)
}

#[test]
fn boundary_traffic_cannot_turn_back_but_internal_trips_can_take_the_buffer() {
    let (net, zones, stations, gates) = terminal_fixture(true);
    let opts = ConnectorOptions::default();
    let open = connect_zones_with_station_gates(&net, &zones, &stations, &gates, &opts).unwrap();
    let m =
        tm_roadnet::connect_zones_with_terminal_stations(&net, &zones, &stations, &gates, &opts)
            .unwrap();
    assert_eq!(
        open.car_path(2, 1, None).unwrap(),
        [(1, true), (1, false), (4, true), (2, false)]
    );
    assert_eq!(m.car_path(2, 1, None).unwrap(), [(1, true), (3, true)]);
    assert_eq!(m.car_path(1, 2, None).unwrap(), [(3, false), (1, false)]);
    assert_eq!(
        m.car_path(3, 2, None).unwrap(),
        [(2, false), (3, false), (1, false)]
    );
    assert_eq!(
        m.car_path(0, 1, None).unwrap(),
        [(1, false), (4, true), (2, false)]
    );
    let ff = m.free_flow_skims().unwrap();
    close(ff.distance(2, 1), 13.);
    close(ff.distance(0, 1), 2.1);
    close(ff.distance(3, 2), 14.);

    let mut first = vec![0.; 16];
    first[1] = 8.;
    first[9] = 17.;
    first[14] = 11.;
    let mut second = vec![0.; 16];
    second[9] = 6.;
    second[6] = 5.;
    let out = m
        .assign(&PeriodAssignmentInput::new(
            "AM",
            vec![
                VehicleClass {
                    name: "mixed".into(),
                    pce: 2.,
                    trips: first,
                },
                VehicleClass {
                    name: "across".into(),
                    pce: 1.,
                    trips: second,
                },
            ],
            1.,
        ))
        .unwrap();
    assert_eq!(out.class_names, ["mixed", "across"]);
    assert!(out.converged);
    let expected = [
        ([17., 6.], [19., 5.]),
        ([0., 0.], [19., 0.]),
        ([17., 6.], [11., 5.]),
        ([8., 0.], [0., 0.]),
    ];
    for (l, (ab, ba)) in out.links.iter().zip(expected) {
        for i in 0..2 {
            close(l.ab_by_class[i], ab[i]);
            close(l.ba_by_class[i], ba[i]);
        }
        close(l.ab_pce, 2. * ab[0] + ab[1]);
        close(l.ba_pce, 2. * ba[0] + ba[1]);
    }
    let mut times = out.link_times();
    close(
        out.congested_skims.time(2, 1) - ff.time(2, 1),
        times.ab_min[0] + times.ab_min[2] - 13.,
    );
    times.ab_min[3] = 30.;
    times.ba_min[2] = 26.;
    let updated = m.car_skims(&times).unwrap();
    close(updated.distance(0, 1), 12.);
    close(
        updated.time(1, 2) - ff.time(1, 2),
        26. + times.ba_min[0] - 13.,
    );
    assert_eq!(m.car_path(0, 1, Some(&times)).unwrap(), [(3, true)]);
    assert_eq!(
        m.car_path(1, 2, Some(&times)).unwrap(),
        [(3, false), (1, false)]
    );
}

#[test]
fn unreachable_station_demand_is_rejected_without_severing_the_internal_network() {
    let (net, zones, stations, gates) = terminal_fixture(false);
    let m = tm_roadnet::connect_zones_with_terminal_stations(
        &net,
        &zones,
        &stations,
        &gates,
        &ConnectorOptions::default(),
    )
    .unwrap();
    let ff = m.free_flow_skims().unwrap();
    assert!(ff.time(0, 1).is_finite() && ff.time(1, 0).is_finite());
    assert!(ff.time(2, 0).is_finite() && ff.time(0, 2).is_finite());
    assert!(ff.time(2, 1).is_infinite() && ff.time(1, 2).is_infinite());
    assert!(ff.time(2, 3).is_infinite());
    let out = assign(&m, &[(0, 1, 2.), (2, 0, 3.)], 1.);
    close(out.links[0].ab_by_class[0], 3.);
    close(out.links[0].ba_by_class[0], 2.);
    for index in [9, 6, 10, 11] {
        let mut trips = vec![0.; 16];
        trips[index] = 1.;
        let err = m
            .assign(&PeriodAssignmentInput::new(
                "AM",
                vec![VehicleClass {
                    name: "unreachable".into(),
                    pce: 1.,
                    trips,
                }],
                1.,
            ))
            .unwrap_err()
            .to_string();
        assert!(err.contains("without a permitted station path"), "{err}");
    }
}

#[test]
fn station_and_ordinary_classes_share_one_physical_congestion_curve() {
    let mut net = fixture();
    for id in [4, 5, 8, 9] {
        net.car.links[id - 1].ab.time_min = 1e6;
        net.car.links[id - 1].ba.as_mut().unwrap().time_min = 1e6;
    }
    let gated = constrained(&net);
    let n = gated.zones.len();
    let class = |name: &str, pce, movements: &[(usize, usize, f64)]| {
        let mut trips = vec![0.0; n * n];
        for &(o, d, amount) in movements {
            trips[o * n + d] += amount;
        }
        VehicleClass {
            name: name.into(),
            pce,
            trips,
        }
    };
    let a = gated
        .assign(&PeriodAssignmentInput::new(
            "mixed",
            vec![
                class(
                    "cars",
                    1.0,
                    &[(6, 0, 100.0), (2, 0, 50.0), (1, 6, 80.0), (1, 3, 20.0)],
                ),
                class("trucks", 2.0, &[(6, 0, 20.0), (1, 6, 10.0)]),
            ],
            1.0,
        ))
        .unwrap();
    for (id, cars, trucks) in [(1, 150.0, 20.0), (2, 100.0, 10.0)] {
        let v = &a.links[id - 1];
        close(v.ab_by_class[0], cars);
        close(v.ab_by_class[1], trucks);
        let pce = cars + trucks * 2.0;
        close(v.ab_pce, pce);
        close(
            v.ab_time_min,
            net.car.links[id - 1].ab.time_min * (1.0 + 0.15 * (pce / 100.0).powi(4)),
        );
    }
}

fn two_way(reversed: bool) -> (RoadNetwork, Vec<ZoneInput>, StationInput) {
    let mut net = fixture();
    let l = &mut net.car.links[0];
    l.ba = Some(l.ab.clone());
    l.ba.as_mut().unwrap().time_min = 15.0;
    l.ba.as_mut().unwrap().capacity_vph = 200.0;
    if reversed {
        std::mem::swap(&mut l.a_node, &mut l.b_node);
        std::mem::swap(&mut l.ab, l.ba.as_mut().unwrap());
    }
    net.boundary_crossings[0].outward = None;
    let (zones, mut stations) = inputs(&net);
    stations[0].nodes = vec![1];
    (net, zones, stations.remove(0))
}

#[test]
fn one_outer_node_two_way_gate_keeps_both_physical_directions_and_asymmetric_costs() {
    for reversed in [false, true] {
        let (net, zones, station) = two_way(reversed);
        let gate = StationGate::from_crossings(&net, &station, &[1]).unwrap();
        assert_eq!(gate.crossings().len(), 2);
        assert_eq!(gate.crossings()[0].direction, LinkDirection::Ab);
        assert_eq!(
            gate.crossings()[0].movement,
            if reversed {
                StationMovement::Outbound
            } else {
                StationMovement::Inbound
            }
        );
        let gated = connect_zones_with_station_gates(
            &net,
            &zones,
            &[station],
            &[gate],
            &ConnectorOptions::default(),
        )
        .unwrap();
        assert_eq!(gated.car_path(6, 0, None).unwrap(), vec![(1, !reversed)]);
        assert_eq!(gated.car_path(0, 6, None).unwrap(), vec![(1, reversed)]);
        // The original outer-node connector uses the same physical edges.
        let mut times = LinkTimes {
            ab_min: gated.free_flow_ab.clone(),
            ba_min: gated.free_flow_ba.clone(),
        };
        times.ab_min[4] = 1e6;
        times.ba_min[4] = 1e6;
        assert_eq!(
            gated.car_path(2, 0, Some(&times)).unwrap(),
            vec![(1, !reversed)]
        );
        let a = assign(&gated, &[(6, 0, 150.0), (0, 6, 80.0)], 1.0);
        let v = &a.links[0];
        close(v.ab_by_class[0], if reversed { 80.0 } else { 150.0 });
        close(v.ba_by_class[0], if reversed { 150.0 } else { 80.0 });
        for (attrs, flow, time, voc) in [
            (&net.car.links[0].ab, v.ab_pce, v.ab_time_min, v.ab_voc),
            (
                net.car.links[0].ba.as_ref().unwrap(),
                v.ba_pce,
                v.ba_time_min,
                v.ba_voc,
            ),
        ] {
            close(voc, flow / attrs.capacity_vph);
            close(
                time,
                attrs.time_min * (1.0 + 0.15 * (flow / attrs.capacity_vph).powi(4)),
            );
        }
        let feedback = a.link_times();
        assert_eq!(
            gated.car_path(6, 0, Some(&feedback)).unwrap(),
            vec![(1, !reversed)]
        );
        let connector = gated
            .connectors
            .iter()
            .find(|c| c.zone_id == 101)
            .unwrap()
            .time_min
            .unwrap();
        let incoming = if reversed {
            v.ba_time_min
        } else {
            v.ab_time_min
        };
        close(a.congested_skims.time(6, 0), incoming + connector + 1e-5);
        let legacy = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
        let old = legacy.free_flow_skims().unwrap();
        let new = gated.free_flow_skims().unwrap();
        for o in 0..6 {
            for d in 0..6 {
                assert_eq!(old.time(o, d), new.time(o, d));
            }
        }
    }
}

#[test]
fn akcelik_gate_uses_one_physical_edge_and_matches_volume_feedback() {
    let (mut net, zones, station) = two_way(true);
    net.car.links[0].ab.akcelik = Some(AkcelikCurve {
        capclass: 11,
        critical_speed_mph: 20.0,
        delay_h2: 0.1,
    });
    net.car.links[0].ba.as_mut().unwrap().akcelik = Some(AkcelikCurve {
        capclass: 11,
        critical_speed_mph: 20.0,
        delay_h2: 0.2,
    });
    let gate = StationGate::from_crossings(&net, &station, &[1]).unwrap();
    let gated = connect_zones_with_station_gates(
        &net,
        &zones,
        &[station],
        &[gate],
        &ConnectorOptions::default(),
    )
    .unwrap();
    let a = assign(&gated, &[(6, 0, 150.0), (0, 6, 80.0)], 1.0);
    let expected = congested_link_times(
        &net,
        &a.links.iter().map(|l| l.ab_pce).collect::<Vec<_>>(),
        &a.links.iter().map(|l| l.ba_pce).collect::<Vec<_>>(),
        1.0,
    )
    .unwrap();
    close(a.links[0].ab_pce, 80.0);
    close(a.links[0].ba_pce, 150.0);
    close(a.links[0].ab_time_min, expected.ab_min[0]);
    close(a.links[0].ba_time_min, expected.ba_min[0]);
}

fn rejected(result: Result<StationGate, ZoneError>) {
    assert!(
        matches!(result, Err(ZoneError::InvalidStationGate { .. })),
        "{result:?}"
    );
}

#[test]
fn missing_ambiguous_and_single_direction_evidence_is_rejected() {
    let mut net = fixture();
    let (_, stations) = inputs(&net);
    let s = &stations[0];
    for ids in [
        vec![],
        vec![1],
        vec![2],
        vec![3],
        vec![1, 1, 2],
        vec![1, 99],
        vec![i64::MIN],
    ] {
        rejected(StationGate::from_crossings(&net, s, &ids));
    }
    let mut one_side = s.clone();
    one_side.nodes = vec![1];
    rejected(StationGate::from_crossings(&net, &one_side, &[1]));
    one_side.nodes = vec![4];
    rejected(StationGate::from_crossings(&net, &one_side, &[2]));
    net.boundary_crossings
        .push(net.boundary_crossings[0].clone());
    rejected(StationGate::from_crossings(&net, s, &[1, 2]));
    net.boundary_crossings.pop();
    net.boundary_crossings[0].outward = Some(true);
    rejected(StationGate::from_crossings(&net, s, &[1, 2]));
    net.boundary_crossings[0].outward = Some(false);
    net.boundary_crossings[0].inner_node = 3;
    rejected(StationGate::from_crossings(&net, s, &[1, 2]));
}

#[test]
fn conflicting_stale_or_unbound_gates_cannot_silently_apply() {
    let mut net = fixture();
    let (zones, mut stations) = inputs(&net);
    let gate = StationGate::from_crossings(&net, &stations[0], &[1, 2]).unwrap();
    let check = |net: &RoadNetwork, stations: &[StationInput], gates: &[StationGate]| {
        assert!(matches!(
            connect_zones_with_station_gates(
                net,
                &zones,
                stations,
                gates,
                &ConnectorOptions::default()
            ),
            Err(ZoneError::InvalidStationGate { .. })
        ));
    };
    check(&net, &stations, &[gate.clone(), gate.clone()]);
    check(&net, &[], std::slice::from_ref(&gate));
    let mut duplicate = stations[0].clone();
    duplicate.id = 103;
    let conflict = StationGate::from_crossings(&net, &duplicate, &[1, 2]).unwrap();
    stations.push(duplicate);
    check(&net, &stations, &[gate.clone(), conflict]);
    stations[0].nodes.push(5);
    check(&net, &stations, std::slice::from_ref(&gate));
    stations[0].nodes.pop();
    net.boundary_crossings[0].outward = Some(true);
    check(&net, &stations, &[gate]);
}

#[test]
fn island_station_keeps_honest_reachability_and_unconstrained_fallback() {
    let mut net = fixture();
    let (zones, mut stations) = inputs(&net);
    net.boundary_crossings.push(BoundaryCrossing {
        link_id: 10,
        inner_node: 8,
        outer_node: 7,
        point: pos(40.0, 40.5),
        outward: None,
        from_outside_stretch: false,
    });
    stations.push(StationInput {
        id: 103,
        location: pos(40.0, 40.5),
        nodes: vec![7],
    });
    let gate = StationGate::from_crossings(&net, &stations[2], &[10]).unwrap();
    let gated = connect_zones_with_station_gates(
        &net,
        &zones,
        &stations,
        &[gate],
        &ConnectorOptions::default(),
    )
    .unwrap();
    let legacy =
        connect_zones_with_stations(&net, &zones, &stations, &ConnectorOptions::default()).unwrap();
    let a = legacy.free_flow_skims().unwrap();
    let b = gated.free_flow_skims().unwrap();
    for z in 0..8 {
        assert!(b.time(z, 8).is_infinite());
        assert!(b.time(8, z).is_infinite());
        assert_eq!(a.time(6, z), b.time(6, z));
    }
    // The disconnected road survives as exactly one edge per physical direction.
    assert_eq!(
        gated
            .car
            .edge_link
            .iter()
            .filter(|(l, _)| *l == Some(9))
            .count(),
        2
    );
}

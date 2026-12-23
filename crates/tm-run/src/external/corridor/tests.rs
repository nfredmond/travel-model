use super::*;
use crate::external::{split_stations, tests::station, through, through_classes};

fn observed() -> (Vec<Station>, Corridor) {
    // Reconstruct the one-source daily margins, including the A171 off-ramp.
    let s = vec![
        station(116, 57200.0, 2313.0, 9839.0),
        station(126, 58000.0, 2000.0, 9500.0),
    ];
    let c = Corridor {
        road: "I 84".to_owned(),
        station_ids: [116, 126],
        layer: HpmsLayer {
            state_fips: "09".to_owned(),
            year: 2025,
        },
        gate_aadt: [57200, 58000],
        gate_links: [vec![1, 2], vec![3, 4]],
        ramps: vec![],
        return_loop_links: vec![],
        ramp_aadt: 8600,
        conditional_minimum: 53300.0,
        feasible_maximum: 0.0,
        initial_targets: [0.0; 2],
        applied: false,
        reason: String::new(),
        vehicles: [0.0; 3],
    };
    (s, c)
}

#[test]
fn both_counted_gates_retain_every_commuter_and_truck_margin() {
    let (mut s, mut c) = observed();
    s.push(station(150, 1000.0, 50.0, 0.0));
    s.push(station(151, 1000.0, 50.0, 0.0));
    let work = [2996.747417620007, 2312.9016560597724, 100.0, 0.0];
    let base = through::balance(&[29637.8368, 30052.352, 300.0, 300.0], &|_, _| true);
    let tt = constrain(std::slice::from_mut(&mut c), &s, &work, base, &|_, _| 1.0);
    assert!(c.applied);
    assert_eq!(tt.achieved, [53300.0, 53300.0, 300.0, 300.0]);
    assert_eq!(tt.trips[1], 26650.0);
    assert_eq!(tt.trips[4], 26650.0);
    assert_eq!(tt.total(), 53600.0);
    let mix = through_classes(&s, &tt);
    assert_eq!(mix[1], mix[4]);
    assert!((mix[1].iter().sum::<f64>() - 26650.0).abs() < 1e-9);
    let split = split_stations(&s, &tt, &work);
    for (k, sp) in split.iter().enumerate() {
        assert!(sp.through_over_count < 1e-9 && sp.commute_over_count < 1e-9);
        assert!(
            (sp.commute + sp.through_auto + sp.nonwork + s[k].single_unit + s[k].combination
                - s[k].aadt)
                .abs()
                < 1e-8
        );
        assert!((sp.single_unit + sp.through_single_unit - s[k].single_unit).abs() < 1e-9);
        assert!((sp.combination + sp.through_combination - s[k].combination).abs() < 1e-9);
    }
    let access = split
        .iter()
        .take(2)
        .map(|sp| sp.nonwork + sp.commute + sp.single_unit + sp.combination)
        .sum::<f64>();
    assert!((access - 8600.0).abs() < 1e-8);
}

#[test]
fn incomplete_or_incompatible_margins_do_not_override_the_base() {
    let (s, c) = observed();
    let base = through::balance(&[29000.0, 30000.0], &|_, _| true);
    for (work, minimum, allow) in [
        ([9000.0, 0.0], 53300.0, true),
        ([0.0, 0.0], 53300.0, false),
        ([0.0, 0.0], 30000.0, true),
    ] {
        let mut case = c.clone();
        case.conditional_minimum = minimum;
        let tt = constrain(
            std::slice::from_mut(&mut case),
            &s,
            &work,
            base.clone(),
            &|_, _| if allow { 1.0 } else { 0.0 },
        );
        assert_eq!(tt, base);
        assert!(!case.applied && !case.reason.is_empty());
    }
}

#[test]
fn reject_invalid_margins_and_clear_a_previous_reservation() {
    let (s, mut c) = observed();
    for value in [f64::NAN, f64::INFINITY, -1.] {
        assert!(vehicle_mix([&s[0], &s[1]], [value, 1.], 1.).1.is_none());
        assert!(vehicle_mix([&s[0], &s[1]], [0., 0.], value).1.is_none());
    }
    let base = through::balance(&[29000., 30000.], &|_, _| true);
    constrain(
        std::slice::from_mut(&mut c),
        &s,
        &[0., 0.],
        base.clone(),
        &|_, _| 1.0,
    );
    assert!(c.applied);
    let result = constrain(
        std::slice::from_mut(&mut c),
        &s,
        &[0., 0.],
        base.clone(),
        &|_, _| f64::NAN,
    );
    assert_eq!(result, base);
    assert!(!c.applied);
    assert_eq!(c.vehicles, [0.; 3]);
}

#[test]
fn inventory_groups_contiguous_hpms_sections_and_rejects_partial_matches() {
    use crate::external::stations::StationCount;
    use crate::external::tests::{hpms_section, toy_network};
    use tm_data::{hpms::HpmsState, region::StateFips};
    let (g, mut stations, layer) = test_graph();
    let mut net = toy_network();
    let template = net.car.links[0].clone();
    net.car.links = g
        .links
        .iter()
        .map(|(&id, l)| {
            let mut car = template.clone();
            car.id = id;
            car.a_node = l.from;
            car.b_node = l.to;
            car.ba = None;
            car.route_ref = Some(l.route.into());
            car.highway = l.highway.into();
            car.inside_region = l.inside;
            car.crosses_boundary = g.gates.contains_key(&id);
            car
        })
        .collect();
    net.boundary_crossings = g
        .gates
        .iter()
        .map(|(&id, &out)| {
            let l = &g.links[&id];
            tm_roadnet::BoundaryCrossing {
                link_id: id,
                point: stations[0].location,
                inner_node: if out { l.from } else { l.to },
                outer_node: if out { l.to } else { l.from },
                outward: Some(out),
                from_outside_stretch: false,
            }
        })
        .collect();
    for (k, s) in stations.iter_mut().enumerate() {
        s.road_key = Some("i 84".into());
        s.count = Some(StationCount {
            layer: layer.clone(),
            objectid: k as i64 + 10,
            route_id: "084".into(),
            f_system: 1,
            facility_type: 2,
            aadt: s.aadt as i64,
            single_unit: Some(0),
            combination: Some(0),
            distance_m: 0.,
            route_range: None,
        });
    }
    let mut sections = Vec::new();
    let mut matched = Vec::new();
    for (objectid, link_id, route, aadt, begin) in [
        (100, 7, "A", 400, 0.),
        (101, 7, "A", 400, 0.1),
        (102, 8, "B", 1000, 0.),
    ] {
        let mut h = hpms_section(objectid, route, aadt, vec![]);
        h.begin_point = begin;
        h.end_point = begin + 0.1;
        h.facility_type = Some(4);
        h.f_system = Some(1);
        sections.push(h);
        matched.push(SectionMatch {
            layer: layer.clone(),
            objectid,
            route_id: route.into(),
            f_system: 1,
            facility_type: 4,
            aadt,
            trucks: None,
            length_mi: 0.1,
            points: 8,
            matched_points: 8,
            model_volume: Some(0.),
            unmatched: None,
            main_link: Some(link_id),
            main_link_class: None,
            class_fits: Some(true),
        });
    }
    let hpms = HpmsRegion {
        states: vec![HpmsState {
            state: StateFips::new("09").unwrap(),
            data_year: 2025,
            service_url: String::new(),
            sections,
        }],
    };
    let actual = identify(&stations, &net, &hpms, &matched);
    assert!(actual.skipped.is_empty(), "{:?}", actual.skipped);
    assert_eq!(actual.corridors.len(), 1);
    let corridor = &actual.corridors[0];
    assert_eq!(corridor.ramp_aadt, 1400);
    assert_eq!(corridor.conditional_minimum, 4550.);
    assert_eq!(corridor.ramps[0].objectids, [100, 101]);
    // One roadway leaves the counties and comes back on the way.
    let mut weaving = net.clone();
    let middle = &mut weaving.car.links[1];
    (middle.inside_region, middle.crosses_boundary) = (false, true);
    let cut = identify(&stations, &weaving, &hpms, &matched);
    assert!(cut.corridors.is_empty(), "{:?}", cut.corridors);
    weaving.outside_roads.links = vec![2];
    let whole = identify(&stations, &weaving, &hpms, &matched);
    assert_eq!(whole.corridors, actual.corridors);
    for defect in 0..9 {
        let mut data = matched.clone();
        let mut st = stations.clone();
        let mut h = hpms.clone();
        match defect {
            0 => data[1].matched_points = 7,
            1 => data[1].main_link = Some(8),
            2 => data[1].class_fits = Some(false),
            3 => h.states[0].sections[1].begin_point += 0.02,
            4 => st[0].count = None,
            5 => st[1].count.as_mut().unwrap().route_id = "081".into(),
            6 => st[1].count.as_mut().unwrap().layer.year = 2024,
            7 => st[0].count.as_mut().unwrap().facility_type = 1,
            8 => st[1].count.as_mut().unwrap().objectid = 10,
            _ => unreachable!(),
        }
        let failed = identify(&st, &net, &h, &data);
        assert!(
            failed.corridors.is_empty() && failed.skipped.len() == 1,
            "defect {defect}"
        );
    }
}

fn test_graph() -> (Topology<'static>, [Station; 2], HpmsLayer) {
    let mut g = Topology::default();
    let layer = HpmsLayer {
        state_fips: "09".into(),
        year: 2025,
    };
    for (id, from, to) in [
        (1, 10, 11),
        (2, 11, 12),
        (3, 12, 13),
        (4, 20, 21),
        (5, 21, 22),
        (6, 22, 23),
        (7, 31, 11),
        (8, 21, 32),
        (9, 11, 40),
        (10, 40, 12),
    ] {
        g.add(
            id,
            Link {
                from,
                to,
                inside: !matches!(id, 1 | 3 | 4 | 6),
                one_way: true,
                highway: if id <= 6 { "motorway" } else { "motorway_link" },
                route: if id <= 6 { "I 84" } else { "" },
            },
        );
    }
    g.gates = BTreeMap::from([(1, false), (3, true), (4, false), (6, true)]);
    for (id, aadt, objects) in [(7, 400, vec![100, 101]), (8, 1000, vec![102])] {
        g.counts.insert(
            id,
            vec![(
                layer.clone(),
                Ramp {
                    link_id: id,
                    entering: false,
                    route_id: format!("route {id}"),
                    aadt,
                    objectids: objects,
                },
            )],
        );
    }
    let mut s = [station(2, 5000.0, 0.0, 0.0), station(3, 5500.0, 0.0, 0.0)];
    s[0].links = vec![1, 6];
    s[1].links = vec![3, 4];
    (g, s, layer)
}

#[test]
fn complete_directed_chains_require_every_public_access_count() {
    let (mut g, s, layer) = test_graph();
    let endpoints = [&s[0], &s[1]];
    let (ramps, loops) = g.inventory(endpoints, "i 84", &layer).unwrap();
    assert_eq!(loops, [9, 10]);
    assert_eq!(ramps.len(), 2);
    assert!(ramps[0].entering && !ramps[1].entering);
    assert_eq!(ramps.iter().map(|r| r.aadt).sum::<i64>(), 1400);
    let mut c = observed().1;
    c.ramps = ramps;
    assert_eq!(c.inputs().count(), 0);
    c.applied = true;
    assert_eq!(
        c.inputs().map(|r| r.objectid).collect::<Vec<_>>(),
        [100, 101, 102]
    );
    g.counts.remove(&8);
    assert!(
        g.inventory(endpoints, "i 84", &layer)
            .unwrap_err()
            .contains("link 8")
    );
}

#[test]
fn branches_reused_ids_and_other_vintages_are_ineligible() {
    for fault in 0..6 {
        let (mut g, s, layer) = test_graph();
        match fault {
            0 => g.counts.get_mut(&7).unwrap()[0].0.year -= 1,
            1 => g.counts.get_mut(&7).unwrap()[0].1.objectids.push(102),
            2 => g.add(
                11,
                Link {
                    from: 40,
                    to: 50,
                    one_way: true,
                    inside: true,
                    highway: "service",
                    route: "",
                },
            ),
            3 => g.add(
                11,
                Link {
                    from: 11,
                    to: 70,
                    one_way: true,
                    inside: true,
                    highway: "motorway",
                    route: "I 84",
                },
            ),
            4 => g.links.get_mut(&2).unwrap().inside = false,
            5 => g.links.get_mut(&5).unwrap().one_way = false,
            _ => unreachable!(),
        }
        assert!(
            g.inventory([&s[0], &s[1]], "i 84", &layer).is_err(),
            "fault {fault}"
        );
    }
}

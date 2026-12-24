//! Where external stations go when a road crosses the counties' outline more
//! than once. Every case is a small fictional network whose answer can be
//! read off a sketch. Most run on every road class that stations take, and all
//! under several numberings of the map's points and lines, which must not
//! change the answer.

use std::collections::BTreeMap;

use tm_check::traffic::{HpmsLayer, SectionMatch};
use tm_data::geo::RegionShape;
use tm_data::hpms::{HpmsRegion, HpmsSection, HpmsState};
use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader, compute_coverage};
use tm_data::region::StateFips;
use tm_roadnet::{BuildOptions, LonLat, RoadNetwork, build_network};
use tm_run::external::stations::{Station, group_crossings, list_stretches, size_stations};

/// A place as (row, column), 0.01 degree apart. The county is rows and
/// columns 0 to 10. A row is 1.1 km and a column 0.8 km. Points 20 rows or
/// columns past the county lie outside the extract.
type P = (f64, f64);

/// One road: its points, `highway` value, route number, name, and whether it is
/// one-way or a roundabout. Roads that share a point meet there.
#[derive(Clone)]
struct Way {
    pts: Vec<P>,
    highway: String,
    route: Option<String>,
    name: Option<String>,
    oneway: bool,
    roundabout: bool,
}

fn two(highway: &str, route: &str, pts: &[P]) -> Way {
    Way {
        pts: pts.to_vec(),
        highway: highway.into(),
        route: (!route.is_empty()).then(|| route.into()),
        name: None,
        oneway: false,
        roundabout: false,
    }
}

fn one(highway: &str, route: &str, pts: &[P]) -> Way {
    Way {
        oneway: true,
        ..two(highway, route, pts)
    }
}

const CLASSES: [&str; 5] = ["motorway", "trunk", "primary", "secondary", "tertiary"];
const NUMBERINGS: u64 = 6;

fn pos((r, c): P) -> LonLat {
    LonLat {
        lon: -73.2 + c * 0.01,
        lat: 44.5 + r * 0.01,
    }
}

/// A repeatable order that has nothing to do with the map (splitmix64).
fn shuffled(n: usize, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    if seed > 0 {
        order.sort_by_key(|&k| {
            let mut z = (k as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (seed << 32);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        });
    }
    order
}

/// Builds the network. A loop of local streets joins every point of the
/// roads that lies in column 9.
fn build(roads: &[Way], numbering: u64) -> RoadNetwork {
    let mut street: Vec<P> = roads
        .iter()
        .flat_map(|w| w.pts.iter().copied())
        .filter(|p| p.1 == 9.0)
        .chain([(1.0, 9.0), (9.0, 9.0)])
        .collect();
    street.sort_by(|a, b| a.0.total_cmp(&b.0));
    street.dedup();
    street.extend([(9.0, 2.0), (1.0, 2.0), (1.0, 9.0)]);
    let mut ways = roads.to_vec();
    ways.push(two("residential", "", &street));

    let key = |p: P| ((p.0 * 1e6).round() as i64, (p.1 * 1e6).round() as i64);
    let mut places: Vec<P> = Vec::new();
    for p in ways.iter().flat_map(|w| &w.pts) {
        if !places.iter().any(|q| key(*q) == key(*p)) {
            places.push(*p);
        }
    }
    let mut id = BTreeMap::new();
    for (number, k) in shuffled(places.len(), numbering).into_iter().enumerate() {
        id.insert(key(places[k]), number as i64 + 1);
    }
    let mut nodes: Vec<OsmNode> = places
        .iter()
        .map(|&p| {
            let at = pos(p);
            OsmNode {
                id: id[&key(p)],
                version: Some(1),
                lat_e7: (at.lat * 1e7).round() as i32,
                lon_e7: (at.lon * 1e7).round() as i32,
                in_region: p.1 < 30.0 && (-20.0..30.0).contains(&p.0),
                tags: Default::default(),
            }
        })
        .collect();
    nodes.sort_by_key(|n| n.id);
    let mut out: Vec<OsmWay> = Vec::new();
    for (number, k) in shuffled(ways.len(), numbering).into_iter().enumerate() {
        let w = &ways[k];
        let mut node_ids: Vec<i64> = w.pts.iter().map(|p| id[&key(*p)]).collect();
        // The direction a two-way road is drawn in means nothing.
        if !w.oneway && numbering % 2 == 1 {
            node_ids.reverse();
        }
        let mut tags = vec![
            ("highway".to_string(), w.highway.clone()),
            (
                "oneway".to_string(),
                if w.oneway { "yes" } else { "no" }.to_string(),
            ),
        ];
        if w.highway == "trunk" {
            tags.push(("expressway".into(), "yes".into()));
        }
        if w.roundabout {
            tags.push(("junction".into(), "roundabout".into()));
        }
        if let Some(r) = &w.route {
            tags.push(("ref".into(), r.clone()));
        }
        if let Some(n) = &w.name {
            tags.push(("name".into(), n.clone()));
        }
        out.push(OsmWay {
            id: number as i64 + 1,
            version: Some(1),
            node_ids,
            tags,
        });
    }
    let county = RegionShape::new(
        &[vec![
            pos((0.0, 0.0)),
            pos((0.0, 10.0)),
            pos((10.0, 10.0)),
            pos((10.0, 0.0)),
        ]],
        0.0,
    )
    .unwrap();
    let coverage = compute_coverage(&nodes, &out, &county);
    let osm = OsmNetworkData {
        source: OsmSource {
            extract_id: "toy".into(),
            extract_name: "toy".into(),
            extract_method: "built by hand".into(),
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
        ways: out,
        missing_node_refs: 0,
        undecodable_tag_elements: 0,
        pbf_passes: 1,
        coverage,
        attribution: String::new(),
        license: String::new(),
    };
    let opts = BuildOptions {
        keep_boundary_crossings: true,
        ..BuildOptions::default()
    };
    build_network(&osm, Some(&county), &opts)
}

const CENTER: P = (5.0, 5.0);

fn stations(net: &RoadNetwork) -> Vec<Station> {
    group_crossings(net, 100, pos(CENTER)).0
}

/// An expected station: road, place, and crossing links.
type Expected<'a> = (&'a str, P, usize);

/// Checks a network's stations against what its sketch shows, under every
/// numbering. A place matches within a tenth of a row or column.
fn check(what: &str, roads: &[Way], expected: &[Expected]) {
    for numbering in 0..NUMBERINGS {
        let net = build(roads, numbering);
        let mut got: Vec<(String, f64, f64, usize)> = stations(&net)
            .iter()
            .map(|s| {
                (
                    s.road.clone(),
                    (s.location.lat - 44.5) / 0.01,
                    (s.location.lon + 73.2) / 0.01,
                    s.links.len(),
                )
            })
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let same = got.len() == expected.len()
            && got.iter().zip(expected).all(|(g, e)| {
                g.0 == e.0 && (g.1 - e.1.0).abs() < 0.1 && (g.2 - e.1.1).abs() < 0.1 && g.3 == e.2
            });
        assert!(
            same,
            "{what}, numbering {numbering}\n  expected {expected:?}\n  got      {got:?}\n  returning {:?}",
            net.outside_roads.stretches
        );
    }
}

/// The road leaves at row 2 and comes back at row `back`.
fn undivided_return(hw: &str, route: &str, back: f64) -> Vec<Way> {
    vec![two(
        hw,
        route,
        &[(2.0, 9.0), (2.0, 11.0), (back, 11.0), (back, 9.0)],
    )]
}

/// The same with a roadway for each direction.
fn divided_return(hw: &str, route: &str, back: f64) -> Vec<Way> {
    vec![
        one(
            hw,
            route,
            &[(2.0, 9.0), (2.0, 11.0), (back, 11.0), (back, 9.0)],
        ),
        one(
            hw,
            route,
            &[
                (back - 0.1, 9.0),
                (back - 0.1, 10.9),
                (2.1, 10.9),
                (2.1, 9.0),
            ],
        ),
    ]
}

#[test]
fn a_road_that_only_leaves_and_returns_has_no_station() {
    for hw in CLASSES {
        for route in ["R 1", ""] {
            // 0.7, 1.1, 2.2 and 6.7 km between the crossings.
            for back in [2.6, 3.0, 4.0, 8.0] {
                check(
                    &format!("undivided {hw} {route}, back at {back}"),
                    &undivided_return(hw, route, back),
                    &[],
                );
                check(
                    &format!("divided {hw} {route}, back at {back}"),
                    &divided_return(hw, route, back),
                    &[],
                );
            }
        }
    }
}

#[test]
fn a_road_that_leads_away_keeps_its_station() {
    for hw in CLASSES {
        for route in ["R 1", ""] {
            check(
                &format!("undivided {hw} {route}"),
                &[two(hw, route, &[(2.0, 9.0), (2.0, 11.0), (2.0, 40.0)])],
                &[(
                    if route.is_empty() { unnamed(hw) } else { "R 1" },
                    (2.0, 10.0),
                    1,
                )],
            );
        }
        // The two directions join outside and go on, near the line and far
        // from it.
        for join in [10.6, 14.0] {
            check(
                &format!("divided {hw}, joining at {join}"),
                &[
                    one(hw, "R 1", &[(2.0, 9.0), (2.0, join - 0.4), (2.05, join)]),
                    one(hw, "R 1", &[(2.05, join), (2.1, join - 0.4), (2.1, 9.0)]),
                    two(hw, "R 1", &[(2.05, join), (2.05, 40.0)]),
                ],
                &[("R 1", (2.05, joined_mid(join)), 2)],
            );
            // The road takes another number where they join.
            check(
                &format!("divided {hw}, joining at {join} under a new number"),
                &[
                    one(hw, "R 1", &[(2.0, 9.0), (2.0, join - 0.4), (2.05, join)]),
                    one(hw, "R 1", &[(2.05, join), (2.1, join - 0.4), (2.1, 9.0)]),
                    two(hw, "R 7", &[(2.05, join), (2.05, 40.0)]),
                ],
                &[("R 1", (2.05, joined_mid(join)), 2)],
            );
        }
    }
}

/// Column of the middle of the segment that crosses the line.
fn joined_mid(join: f64) -> f64 {
    0.5 * (9.0 + join - 0.4)
}

fn unnamed(hw: &str) -> &'static str {
    match hw {
        "motorway" | "trunk" => "unnamed freeway or expressway",
        "primary" => "unnamed principal arterial",
        "secondary" => "unnamed minor arterial",
        _ => "unnamed collector",
    }
}

#[test]
fn a_road_that_leaves_returns_and_leaves_for_good_has_one_station() {
    for hw in CLASSES {
        for (first, last) in [(2.0, 3.2), (2.0, 7.0)] {
            let mid = 0.5 * (first + last);
            check(
                &format!("undivided {hw}, {first} to {last}"),
                &[two(
                    hw,
                    "R 1",
                    &[
                        (first, 9.0),
                        (first, 10.4),
                        (mid, 10.4),
                        (mid, 9.6),
                        (last, 9.6),
                        (last, 10.4),
                        (last, 40.0),
                    ],
                )],
                &[("R 1", (last, 10.0), 1)],
            );
            check(
                &format!("divided {hw}, {first} to {last}"),
                &[
                    one(
                        hw,
                        "R 1",
                        &[
                            (first, 9.0),
                            (first, 10.4),
                            (mid, 10.4),
                            (mid, 9.6),
                            (last, 9.6),
                            (last, 10.4),
                            (last, 40.0),
                        ],
                    ),
                    one(
                        hw,
                        "R 1",
                        &[
                            (last + 0.1, 40.0),
                            (last + 0.1, 10.4),
                            (last + 0.1, 9.5),
                            (mid - 0.1, 9.5),
                            (mid - 0.1, 10.3),
                            (first + 0.1, 10.3),
                            (first + 0.1, 9.0),
                        ],
                    ),
                ],
                &[("R 1", (last + 0.05, 9.975), 2)],
            );
        }
        // Along the line: out for under 100 m, back, and away.
        check(
            &format!("{hw} weaving along the line"),
            &[two(
                hw,
                "R 1",
                &[
                    (2.0, 9.0),
                    (3.0, 9.98),
                    (3.04, 10.02),
                    (3.08, 9.98),
                    (4.0, 9.98),
                    (4.0, 10.02),
                    (4.0, 40.0),
                ],
            )],
            &[("R 1", (4.0, 10.0), 1)],
        );
    }
}

#[test]
fn a_main_road_that_leaves_an_outside_stretch_is_the_station() {
    for hw in CLASSES {
        for main in ["motorway", "trunk", "primary"] {
            let mut roads = undivided_return(hw, "R 1", 8.0);
            roads[0].pts.insert(2, (5.0, 11.0));
            roads.push(two(main, "R 2", &[(5.0, 11.0), (5.0, 40.0)]));
            check(
                &format!("undivided {hw} meeting {main}"),
                &roads,
                &[("R 2", (5.0, 11.0), 1)],
            );
        }
        // Minor roads carry no through traffic in the model.
        for minor in ["secondary", "tertiary", "residential"] {
            let mut roads = undivided_return(hw, "R 1", 8.0);
            roads[0].pts.insert(2, (5.0, 11.0));
            roads.push(two(minor, "R 2", &[(5.0, 11.0), (5.0, 40.0)]));
            check(&format!("undivided {hw} meeting {minor}"), &roads, &[]);
        }
        // Another branch of the returning road is a way out on any class.
        let mut roads = undivided_return(hw, "R 1", 8.0);
        roads[0].pts.insert(2, (5.0, 11.0));
        roads.push(two(hw, "R 1", &[(5.0, 11.0), (5.0, 40.0)]));
        check(
            &format!("{hw} with a branch of its own"),
            &roads,
            &[("R 1", (5.0, 11.0), 1)],
        );
    }
}

/// A divided road that leaves and returns 6.7 km apart, with an interchange
/// outside: a cross road over it at row 5, joined by a ramp each way on each
/// side. The ramps are of the road's own class.
fn interchange(hw: &str, cross: Way) -> Vec<Way> {
    let ramp = format!("{hw}_link");
    let mut roads = vec![
        one(
            hw,
            "R 1",
            &[
                (2.0, 9.0),
                (2.0, 11.0),
                (4.6, 11.0),
                (5.4, 11.0),
                (8.0, 11.0),
                (8.0, 9.0),
            ],
        ),
        one(
            hw,
            "R 1",
            &[
                (7.9, 9.0),
                (7.9, 10.9),
                (5.4, 10.9),
                (4.6, 10.9),
                (2.1, 10.9),
                (2.1, 9.0),
            ],
        ),
        one(&ramp, "", &[(4.6, 11.0), (4.8, 11.2), (5.0, 11.2)]),
        one(&ramp, "", &[(5.0, 11.2), (5.2, 11.2), (5.4, 11.0)]),
        one(&ramp, "", &[(5.4, 10.9), (5.2, 10.7), (5.0, 10.7)]),
        one(&ramp, "", &[(5.0, 10.7), (4.8, 10.7), (4.6, 10.9)]),
    ];
    roads.push(cross);
    roads
}

#[test]
fn a_main_road_at_an_outside_interchange_is_the_station() {
    for hw in CLASSES {
        check(
            &format!("{hw} interchange, cross road leading away"),
            &interchange(
                hw,
                two(
                    "primary",
                    "R 2",
                    &[(5.0, 10.7), (5.0, 11.2), (5.0, 12.0), (5.0, 40.0)],
                ),
            ),
            &[("R 2", (5.0, 11.2), 1)],
        );
        // From one side of the interchange the cross road leads into the
        // county, so its gateway is at the line.
        check(
            &format!("{hw} interchange, cross road from the county"),
            &interchange(
                hw,
                two(
                    "primary",
                    "R 2",
                    &[
                        (5.0, 9.0),
                        (5.0, 10.7),
                        (5.0, 11.2),
                        (5.0, 12.0),
                        (5.0, 40.0),
                    ],
                ),
            ),
            &[("R 2", (5.0, 9.85), 1)],
        );
        // It leads only into the county: nothing goes anywhere.
        check(
            &format!("{hw} interchange, ramps leading back in"),
            &interchange(
                hw,
                two("primary", "R 2", &[(5.0, 9.0), (5.0, 10.7), (5.0, 11.2)]),
            ),
            &[],
        );
        // Both ways out along the cross road are one station.
        let roads = interchange(
            hw,
            two(
                "primary",
                "R 2",
                &[(-30.0, 10.7), (5.0, 10.7), (5.0, 11.2), (40.0, 11.2)],
            ),
        );
        for numbering in 0..NUMBERINGS {
            let st = stations(&build(&roads, numbering));
            assert_eq!(st.len(), 1, "{st:?}");
            assert_eq!((st[0].road.as_str(), st[0].links.len()), ("R 2", 2));
            // Its two links lead north and south, so its direction is the one
            // from the center of the county, east.
            assert!(
                st[0].heading.0 > 4_000.0 && st[0].heading.1.abs() < 1.0,
                "{:?}",
                st[0].heading
            );
        }
    }
}

/// A road that takes another name outside and comes back at row `back` under
/// a third. The outside stretch is 1.8 km for row 2.6 and 5.6 km for row 6.
fn renamed(hw: &str, outside: &str, back: f64) -> Vec<Way> {
    vec![
        two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.4)]),
        two(
            hw,
            outside,
            &[(2.0, 10.4), (2.0, 10.7), (back, 10.7), (back, 10.4)],
        ),
        two(hw, "R 5", &[(back, 10.4), (back, 9.0)]),
    ]
}

#[test]
fn a_new_name_outside_changes_nothing() {
    for hw in CLASSES {
        for outside in ["R 9", ""] {
            check(
                &format!("{hw} renamed {outside:?} and returning"),
                &renamed(hw, outside, 2.6),
                &[],
            );
            // Too far apart to be one road that only leaves and returns.
            check(
                &format!("{hw} renamed {outside:?} and returning far away"),
                &renamed(hw, outside, 6.0),
                &[("R 1", (2.0, 9.7), 1), ("R 5", (6.0, 9.7), 1)],
            );
            check(
                &format!("{hw} renamed {outside:?} and leading away"),
                &[
                    two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.4)]),
                    two(hw, outside, &[(2.0, 10.4), (2.0, 40.0)]),
                ],
                &[("R 1", (2.0, 9.7), 1)],
            );
        }
        // At a junction with another main road, a new name is another road.
        // Nothing says the first one comes back, so both keep a station.
        check(
            &format!("{hw} renamed at a crossroads"),
            &[
                two(hw, "R 1", &[(2.0, 9.0), (2.0, 11.0)]),
                two(
                    hw,
                    "R 9",
                    &[(2.0, 11.0), (2.2, 12.0), (4.0, 12.0), (4.0, 9.0)],
                ),
                two("tertiary", "R 3", &[(1.0, 11.0), (2.0, 11.0), (3.0, 11.0)]),
            ],
            &[("R 1", (2.0, 10.0), 1), ("R 9", (4.0, 10.5), 1)],
        );
    }
}

#[test]
fn two_crossings_that_share_one_outside_point_are_no_way_out() {
    for hw in CLASSES {
        check(
            &format!("{hw} touching one outside point"),
            &[two(
                hw,
                "R 1",
                &[(2.0, 9.0), (2.0, 9.8), (2.2, 10.4), (2.4, 9.8), (2.4, 9.0)],
            )],
            &[],
        );
        // A local street meets it there.
        check(
            &format!("{hw} touching one outside point with a street"),
            &[
                two(
                    hw,
                    "R 1",
                    &[(2.0, 9.0), (2.0, 9.8), (2.2, 10.4), (2.4, 9.8), (2.4, 9.0)],
                ),
                two("residential", "", &[(2.2, 10.4), (2.2, 40.0)]),
            ],
            &[],
        );
    }
}

#[test]
fn a_turnaround_or_a_junction_beyond_a_gateway_does_not_remove_it() {
    for hw in CLASSES {
        // The two directions join 6 km out, where the mapped road stops.
        check(
            &format!("{hw} with a turnaround"),
            &[
                one(
                    hw,
                    "R 1",
                    &[(2.0, 9.0), (2.0, 11.0), (2.0, 18.0), (2.05, 18.1)],
                ),
                one(
                    hw,
                    "R 1",
                    &[(2.05, 18.1), (2.1, 18.0), (2.1, 11.0), (2.1, 9.0)],
                ),
            ],
            &[("R 1", (2.05, 10.0), 2)],
        );
        // It ends at a crossing road.
        for divided in [false, true] {
            let mut roads = if divided {
                vec![
                    one(hw, "R 1", &[(2.0, 9.0), (2.0, 11.0), (2.05, 11.5)]),
                    one(hw, "R 1", &[(2.05, 11.5), (2.1, 11.0), (2.1, 9.0)]),
                ]
            } else {
                vec![two(hw, "R 1", &[(2.05, 9.0), (2.05, 11.0), (2.05, 11.5)])]
            };
            roads.push(two(
                "secondary",
                "R 2",
                &[
                    (0.5, 40.0),
                    (0.5, 11.5),
                    (2.05, 11.5),
                    (4.0, 11.5),
                    (4.0, 40.0),
                ],
            ));
            check(
                &format!("{hw} ending at a crossing road, divided {divided}"),
                &roads,
                &[("R 1", (2.05, 10.0), if divided { 2 } else { 1 })],
            );
        }
    }
}

#[test]
fn ramps_beside_a_gateway_leave_it_in_place() {
    for hw in ["motorway", "trunk"] {
        let roads = [
            one(
                hw,
                "R 1",
                &[(2.0, 9.0), (2.0, 9.6), (2.0, 10.6), (2.0, 40.0)],
            ),
            one(
                hw,
                "R 1",
                &[(2.1, 40.0), (2.1, 10.6), (2.1, 9.6), (2.1, 9.0)],
            ),
            // Off outside the line and into the county, and the reverse.
            one("motorway_link", "", &[(2.1, 10.6), (2.5, 10.2), (3.0, 9.0)]),
            one("motorway_link", "", &[(3.0, 9.0), (2.6, 10.3), (2.0, 10.6)]),
        ];
        check(
            &format!("{hw} with ramps"),
            &roads,
            &[("R 1", (2.05, 10.1), 2)],
        );
        let (_, skipped) = group_crossings(&build(&roads, 0), 100, pos(CENTER));
        assert_eq!(skipped.get("ramp"), Some(&2), "{skipped:?}");
    }
    // A slip road of a smaller road is no road of its own either.
    let roads = [
        two("primary", "R 1", &[(2.0, 9.0), (2.0, 10.6), (2.0, 40.0)]),
        one("primary_link", "", &[(2.0, 10.6), (2.3, 10.4), (3.0, 9.0)]),
    ];
    check(
        "a primary road with a slip road",
        &roads,
        &[("R 1", (2.0, 9.8), 1)],
    );
    let (_, skipped) = group_crossings(&build(&roads, 0), 100, pos(CENTER));
    assert_eq!(skipped.get("slip road"), Some(&1), "{skipped:?}");
}

/// A road through a small corner of the county has its two ends close
/// together. They are one station, which is marked.
#[test]
fn both_ends_of_a_road_through_a_corner_are_marked() {
    let marks = |roads: &[Way]| -> Vec<(usize, bool)> {
        stations(&build(roads, 0))
            .iter()
            .map(|s| (s.links.len(), s.both_ends))
            .collect()
    };
    for hw in CLASSES {
        // In at the bottom edge and out at the right one, 1.3 km apart.
        let corner = [
            (-30.0, 8.5),
            (-0.5, 8.5),
            (0.5, 8.5),
            (0.5, 9.0),
            (0.5, 11.0),
            (0.5, 40.0),
        ];
        assert_eq!(marks(&[two(hw, "R 1", &corner)]), [(2, true)], "{hw}");
        let back = [
            (0.6, 40.0),
            (0.6, 11.0),
            (0.6, 9.0),
            (0.6, 8.4),
            (-0.5, 8.4),
            (-30.0, 8.4),
        ];
        assert_eq!(
            marks(&[one(hw, "R 1", &corner), one(hw, "R 1", &back)]),
            [(4, true)],
            "{hw}, divided"
        );
        // A divided road with one end is not marked.
        assert_eq!(
            marks(&[
                one(hw, "R 1", &[(5.0, 9.0), (5.0, 11.0), (5.0, 40.0)]),
                one(hw, "R 1", &[(5.1, 40.0), (5.1, 11.0), (5.1, 9.0)]),
            ]),
            [(2, false)],
            "{hw}, one end"
        );
    }
}

#[test]
fn a_road_ending_on_an_outside_stretch_is_no_way_out() {
    for hw in CLASSES {
        for minor in ["secondary", "tertiary"] {
            let what = format!("{minor} and {hw}");
            // R 3 leaves the county and ends where R 1, itself returning,
            // passes.
            let mut roads = undivided_return(hw, "R 1", 8.0);
            roads[0].pts.insert(2, (5.0, 11.0));
            roads.push(two(minor, "R 3", &[(5.0, 9.0), (5.0, 10.5), (5.0, 11.0)]));
            check(&format!("{what}, ending on a stretch"), &roads, &[]);
            // A minor road leads away from R 1, so R 3 leads there.
            let mut third = roads.clone();
            third[0].pts.insert(3, (6.0, 11.0));
            third.push(two(minor, "R 4", &[(6.0, 11.0), (6.0, 40.0)]));
            check(
                &format!("{what}, on a stretch that a minor road leaves"),
                &third,
                &[("R 3", (5.0, 9.75), 1)],
            );
            // A main road gets the gateway itself.
            third[2].highway = "primary".into();
            check(
                &format!("{what}, on a stretch that a main road leaves"),
                &third,
                &[("R 4", (6.0, 11.0), 1)],
            );
            // One that already has a gateway at the line is still a way out.
            third[2].pts.insert(0, (6.0, 9.0));
            check(
                &format!("{what}, on a stretch that another gateway road crosses"),
                &third,
                &[("R 3", (5.0, 9.75), 1), ("R 4", (6.0, 10.0), 1)],
            );
            // It passes through instead, and leads away.
            let mut past = roads.clone();
            past[1].pts.push((5.0, 40.0));
            check(
                &format!("{what}, crossing a stretch"),
                &past,
                &[("R 3", (5.0, 9.75), 1)],
            );
            // Across R 1 it goes on as R 4, which only loops back to R 1.
            let mut looped = roads.clone();
            looped[0].pts.insert(3, (7.0, 11.0));
            looped.push(two(
                minor,
                "R 4",
                &[(5.0, 11.0), (5.0, 12.0), (7.0, 12.0), (7.0, 11.0)],
            ));
            check(
                &format!("{what}, going on in a loop of another name"),
                &looped,
                &[],
            );
            // The same with a side street on the loop.
            looped.push(two("residential", "", &[(7.0, 12.0), (7.0, 12.4)]));
            check(
                &format!("{what}, going on in a loop with a side street"),
                &looped,
                &[],
            );
        }
        // The same through an interchange, whose cross road is minor.
        let through = |pts: &[P]| interchange(hw, two("tertiary", "R 2", pts));
        check(
            &format!("a minor road from the county through a {hw} interchange"),
            &through(&[(5.0, 9.0), (5.0, 10.7), (5.0, 11.2), (5.0, 40.0)]),
            &[("R 2", (5.0, 9.85), 1)],
        );
        check(
            &format!("a minor road over a {hw} interchange"),
            &through(&[(-30.0, 10.7), (5.0, 10.7), (5.0, 11.2), (5.0, 40.0)]),
            &[],
        );
    }
}

/// A main road crosses two returning roads 3.3 km apart, with a side street
/// between them. It leads away only past each of them.
#[test]
fn a_main_road_between_two_outside_stretches_is_no_gateway() {
    for hw in CLASSES {
        let stretch = |route: &str, from: f64, col: f64| {
            let mid = from + 1.5;
            two(
                hw,
                route,
                &[
                    (from, 9.0),
                    (from, col),
                    (mid, col),
                    (from + 3.0, col),
                    (from + 3.0, 9.0),
                ],
            )
        };
        let mut roads = vec![
            stretch("R 1", 1.0, 11.0),
            stretch("R 3", 5.5, 11.0),
            two(
                "primary",
                "R 2",
                &[
                    (2.5, 40.0),
                    (2.5, 11.0),
                    (2.5, 10.6),
                    (4.5, 10.6),
                    (7.0, 10.6),
                    (7.0, 11.0),
                    (7.0, 40.0),
                ],
            ),
            two("residential", "", &[(4.5, 10.6), (4.5, 10.8)]),
        ];
        let both = [("R 2", (2.5, 11.0), 1), ("R 2", (7.0, 11.0), 1)];
        check(
            &format!("a main road across two {hw} stretches"),
            &roads,
            &both,
        );
        // A third main road leaves from between them.
        roads.push(two("primary", "R 5", &[(4.5, 10.6), (4.4, 40.0)]));
        check(
            &format!("a main road from between two {hw} stretches"),
            &roads,
            &[both[0], both[1], ("R 5", (4.5, 10.6), 1)],
        );
    }
}

/// Maps often class the outside part of a road lower. It is still the same
/// road by its number or name.
#[test]
fn a_road_that_returns_as_a_local_street_has_no_station() {
    let stretch = |hw: &str, outside: &str, name: &str| {
        vec![
            two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.4)]),
            two(
                outside,
                name,
                &[(2.0, 10.4), (2.0, 11.0), (5.0, 11.0), (5.0, 10.4)],
            ),
            two(hw, "R 1", &[(5.0, 10.4), (5.0, 9.0)]),
        ]
    };
    for hw in ["primary", "secondary", "tertiary"] {
        for outside in ["unclassified", "residential"] {
            let mut roads = stretch(hw, outside, "R 1");
            check(&format!("{hw} as {outside}"), &roads, &[]);
            // Another road ends where the class changes.
            roads.push(two("tertiary", "R 5", &[(3.0, 9.0), (2.0, 10.4)]));
            check(
                &format!("{hw} as {outside}, with a road ending on it"),
                &roads,
                &[],
            );
            // A local street of another name is not the same road.
            check(
                &format!("{hw} ending at another {outside} street"),
                &stretch(hw, outside, "R 7"),
                &[("R 1", (2.0, 9.7), 1), ("R 1", (5.0, 9.7), 1)],
            );
            // A street that leads away does not make its road a gateway.
            check(
                &format!("{hw} ending on an outside stretch, then {outside}"),
                &[
                    two(
                        "motorway",
                        "R 9",
                        &[
                            (2.0, 9.0),
                            (2.0, 11.0),
                            (5.0, 11.0),
                            (8.0, 11.0),
                            (8.0, 9.0),
                        ],
                    ),
                    two(hw, "R 1", &[(5.0, 9.0), (5.0, 11.0)]),
                    two(outside, "R 1", &[(5.0, 11.0), (5.0, 40.0)]),
                ],
                &[],
            );
        }
    }
}

/// Side roads on the part of a road that is mapped as a local street.
#[test]
fn side_roads_on_a_local_street_change_nothing() {
    for hw in ["primary", "secondary", "tertiary"] {
        for outside in ["unclassified", "residential"] {
            let stretch = |col: f64| {
                vec![
                    two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.4)]),
                    two(
                        outside,
                        "R 1",
                        &[(2.0, 10.4), (2.0, col), (3.5, col), (5.0, col), (5.0, 10.4)],
                    ),
                    two(hw, "R 1", &[(5.0, 10.4), (5.0, 9.0)]),
                ]
            };
            let with = |col: f64, side: Way| {
                let mut roads = stretch(col);
                roads.push(side);
                roads
            };
            check(
                &format!("minor road off a {hw} as {outside}"),
                &with(11.0, two("tertiary", "R 5", &[(3.5, 11.0), (3.5, 40.0)])),
                &[],
            );
            check(
                &format!("main road off a {hw} as {outside}"),
                &with(11.0, two("primary", "R 2", &[(3.5, 11.0), (3.5, 40.0)])),
                &[("R 2", (3.5, 11.0), 1)],
            );
            check(
                &format!("road ending on a {hw} as {outside}"),
                &with(11.5, two("tertiary", "R 5", &[(3.5, 9.0), (3.5, 11.5)])),
                &[],
            );
            check(
                &format!("minor road where a {hw} becomes {outside}"),
                &with(11.0, two("tertiary", "R 5", &[(2.0, 10.4), (0.5, 40.0)])),
                &[],
            );
            check(
                &format!("one-way road into the point where a {hw} becomes {outside}"),
                &with(11.0, one("tertiary", "R 9", &[(1.0, 40.0), (2.0, 10.4)])),
                &[],
            );
            // The same street leading away, with a road from the county
            // ending on it.
            for join in [10.4, 10.7] {
                check(
                    &format!("{hw} away as {outside}, joined at column {join}"),
                    &[
                        two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.4)]),
                        two(outside, "R 1", &[(2.0, 10.4), (2.0, 10.7), (2.0, 40.0)]),
                        two("tertiary", "R 5", &[(3.0, 9.0), (2.0, join)]),
                    ],
                    &[
                        ("R 1", (2.0, 9.7), 1),
                        ("R 5", (2.5, 0.5 * (9.0 + join)), 1),
                    ],
                );
            }
            // A road that goes on under another number, with a street of its
            // own number turning back.
            check(
                &format!("{hw} ahead under another number, {outside} turning back"),
                &[
                    two(hw, "R 1", &[(5.0, 9.0), (5.0, 11.0)]),
                    two("tertiary", "R 7", &[(5.0, 11.0), (5.0, 40.0)]),
                    two("tertiary", "R 8", &[(3.0, 11.0), (5.0, 11.0)]),
                    two(outside, "R 1", &[(5.0, 11.0), (7.0, 11.0), (7.0, 9.0)]),
                ],
                &[("R 1", (5.0, 10.0), 1)],
            );
        }
    }
}

/// Two numbered roads can share a street name. The number says which is which.
#[test]
fn a_shared_street_name_does_not_join_two_numbered_roads() {
    let named = |hw: &str, route: &str, name: &str, pts: &[P]| Way {
        name: Some(name.into()),
        ..two(hw, route, pts)
    };
    for hw in CLASSES {
        check(
            &format!("{hw}, two numbers on one street name"),
            &[
                named(hw, "R 1", "Main Street", &[(2.0, 9.0), (2.0, 11.0)]),
                named(
                    hw,
                    "R 1",
                    "North Road",
                    &[(2.0, 11.0), (0.5, 12.0), (0.5, 40.0)],
                ),
                named(
                    hw,
                    "R 2",
                    "Main Street",
                    &[(2.0, 11.0), (2.0, 12.0), (6.0, 12.0), (6.0, 9.0)],
                ),
            ],
            &[("R 1", (2.0, 10.0), 1), ("R 2", (6.0, 10.5), 1)],
        );
        // The number goes on when the name turns back, also after a piece
        // that has only the name.
        for piece in ["R 1", ""] {
            for back in ["", "R 2"] {
                if piece == back {
                    continue;
                }
                let end = if back.is_empty() { None } else { Some(back) };
                let mut expected = vec![("R 1", (2.0, 9.75), 1)];
                expected.extend(end.map(|r| (r, (6.0, 10.5), 1)));
                check(
                    &format!("{hw}, piece '{piece}', name back on '{back}'"),
                    &[
                        named(hw, "R 1", "Main Street", &[(2.0, 9.0), (2.0, 10.5)]),
                        named(hw, piece, "Main Street", &[(2.0, 10.5), (2.0, 11.0)]),
                        named(
                            hw,
                            "R 1",
                            "North Road",
                            &[(2.0, 11.0), (0.5, 12.0), (0.5, 40.0)],
                        ),
                        named(
                            hw,
                            back,
                            "Main Street",
                            &[(2.0, 11.0), (2.0, 12.0), (6.0, 12.0), (6.0, 9.0)],
                        ),
                    ],
                    &expected,
                );
            }
        }
        // The same with the other road coming back close by. That road is a
        // short return under another number, and R 1 still leads away.
        check(
            &format!("{hw}, a short way back on the same street"),
            &[
                named(hw, "R 1", "Main Street", &[(2.0, 9.0), (2.0, 10.2)]),
                named(hw, "", "Main Street", &[(2.0, 10.2), (2.0, 10.4)]),
                named(
                    hw,
                    "R 1",
                    "North Road",
                    &[(2.0, 10.4), (0.5, 12.0), (0.5, 40.0)],
                ),
                named(
                    hw,
                    "R 2",
                    "Main Street",
                    &[(2.0, 10.4), (2.0, 10.6), (2.6, 10.6), (2.6, 9.0)],
                ),
            ],
            &[("R 1", (2.0, 9.6), 1)],
        );
        // A road that changes its number and comes back far away.
        check(
            &format!("{hw}, a new number on the same street"),
            &[
                named(hw, "R 1", "Main Street", &[(2.0, 9.0), (2.0, 11.0)]),
                named(
                    hw,
                    "R 2",
                    "Main Street",
                    &[(2.0, 11.0), (6.0, 11.0), (6.0, 9.0)],
                ),
            ],
            &[("R 1", (2.0, 10.0), 1), ("R 2", (6.0, 10.0), 1)],
        );
    }
}

/// Short one-way entries and exits at a roundabout make a right-angle turn a
/// little sharper.
#[test]
fn a_road_turns_at_a_roundabout_with_separate_entries_and_exits() {
    for hw in CLASSES {
        check(
            &format!("{hw} turning back at a roundabout"),
            &[
                Way {
                    roundabout: true,
                    ..one(
                        hw,
                        "",
                        &[
                            (1.98, 10.95),
                            (1.95, 11.0),
                            (1.98, 11.05),
                            (2.05, 11.02),
                            (2.05, 10.98),
                            (2.02, 10.95),
                            (1.98, 10.95),
                        ],
                    )
                },
                two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.8)]),
                one(hw, "R 1", &[(2.0, 10.8), (1.98, 10.95)]),
                one(hw, "R 1", &[(2.02, 10.95), (2.0, 10.8)]),
                one(hw, "R 1", &[(2.05, 11.02), (2.2, 11.0)]),
                one(hw, "R 1", &[(2.2, 11.0), (2.05, 10.98)]),
                two(hw, "R 1", &[(2.2, 11.0), (5.0, 11.0), (5.0, 9.0)]),
                two("tertiary", "R 5", &[(1.98, 11.05), (1.5, 40.0)]),
            ],
            &[],
        );
    }
}

/// One roadway of a divided road cuts across the county's corner and the
/// other stays outside. The two crossings are opposite ends of a trip through
/// the county, not two sides of one gateway.
#[test]
fn an_entry_and_an_exit_of_one_roadway_are_not_one_station() {
    for hw in CLASSES {
        // 2.3 and 1.4 km between the crossings.
        for (row, entry, exit) in [(2.0, 0.75, 2.5), (1.0, 0.25, 1.5)] {
            check(
                &format!("{hw} with one roadway across the corner, row {row}"),
                &[
                    one(
                        hw,
                        "R 1",
                        &[
                            (-30.0, 8.0),
                            (-0.5, 8.0),
                            (row, 9.0),
                            (row + 1.0, 11.0),
                            (row + 1.0, 40.0),
                        ],
                    ),
                    one(hw, "R 1", &[(-1.0, 40.0), (-30.0, 12.0)]),
                ],
                &[("R 1", (entry, 8.5), 1), ("R 1", (exit, 10.0), 1)],
            );
        }
    }
}

/// Interstate 89 at a county corner: one direction leaves, clips the corner
/// and leaves again. The other enters once, 3.3 km away.
#[test]
fn the_two_directions_are_one_station_when_only_one_weaves() {
    for hw in CLASSES {
        let roads = |gap: f64, out: &str| {
            vec![
                one(
                    hw,
                    out,
                    &[
                        (5.0, 9.0),
                        (5.0, 10.3),
                        (4.0, 10.3),
                        (4.0, 9.9),
                        (5.0 - gap, 9.9),
                        (5.0 - gap, 10.3),
                        (5.0 - gap, 40.0),
                    ],
                ),
                one(
                    hw,
                    "R 1",
                    &[
                        (5.1 - gap, 40.0),
                        (5.1 - gap, 10.4),
                        (5.1, 10.4),
                        (5.1, 9.0),
                    ],
                ),
            ]
        };
        // It sits where the group nearer the center crosses.
        // One direction can carry a second number there.
        for out in ["R 1", "R 1;R 4"] {
            check(
                &format!("{hw} with one weaving direction, {out}"),
                &roads(3.0, out),
                &[("R 1", (5.1, 9.7), 2)],
            );
        }
        // So can one of two roadways that lead out side by side.
        check(
            &format!("{hw} with a second number on one of three roadways"),
            &[
                one(hw, "R 1", &[(5.0, 9.0), (5.0, 11.0), (5.0, 40.0)]),
                one(hw, "R 1;R 4", &[(5.05, 9.0), (5.05, 11.0), (5.05, 40.0)]),
                one(hw, "R 1", &[(5.1, 40.0), (5.1, 11.0), (5.1, 9.0)]),
            ],
            &[("R 1", (5.05, 10.0), 3)],
        );
    }
}

/// One road leaves with two numbers. One of them turns off outside and comes
/// back, and the other leads away.
#[test]
fn a_shared_road_is_a_gateway_for_the_number_that_leads_away() {
    for hw in CLASSES {
        check(
            &format!("{hw} with two numbers"),
            &[
                two(hw, "R 1;R 2", &[(2.0, 9.0), (2.0, 11.0)]),
                two(hw, "R 1", &[(2.0, 11.0), (2.0, 40.0)]),
                two(hw, "R 2", &[(2.0, 11.0), (6.0, 11.0), (6.0, 9.0)]),
            ],
            &[("R 1;R 2", (2.0, 10.0), 1)],
        );
    }
}

/// Two roads leave and end at a third in a town outside. None comes back.
#[test]
fn roads_that_end_in_an_outside_town_keep_their_stations() {
    for hw in CLASSES {
        check(
            &format!("{hw} roads ending in a town"),
            &[
                two(hw, "R 1", &[(2.0, 9.0), (2.0, 12.0)]),
                two(hw, "R 2", &[(6.0, 9.0), (6.0, 12.0)]),
                two(
                    "primary",
                    "R 3",
                    &[(-30.0, 12.0), (2.0, 12.0), (6.0, 12.0), (40.0, 12.0)],
                ),
            ],
            &[("R 1", (2.0, 10.5), 1), ("R 2", (6.0, 10.5), 1)],
        );
    }
}

/// A roundabout outside at rows 1.9 to 2.1, columns 10.9 to 11.1.
fn roundabout(hw: &str) -> Way {
    Way {
        roundabout: true,
        ..one(
            hw,
            "",
            &[
                (2.0, 10.9),
                (1.9, 11.0),
                (2.0, 11.1),
                (2.1, 11.0),
                (2.0, 10.9),
            ],
        )
    }
}

#[test]
fn a_road_goes_through_a_roundabout_as_through_any_junction() {
    for hw in CLASSES {
        // Straight through and away. A second road from the county ends there.
        check(
            &format!("{hw} through a roundabout"),
            &[
                roundabout(hw),
                two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.9)]),
                two(hw, "R 1", &[(2.0, 11.1), (2.0, 40.0)]),
                two(hw, "R 2", &[(6.0, 9.0), (6.0, 11.0), (2.1, 11.0)]),
            ],
            &[("R 1", (2.0, 9.95), 1), ("R 2", (6.0, 10.0), 1)],
        );
        // Through it and back.
        check(
            &format!("{hw} back through a roundabout"),
            &[
                roundabout(hw),
                two(hw, "R 1", &[(2.0, 9.0), (2.0, 10.9)]),
                two(hw, "R 1", &[(2.1, 11.0), (6.0, 11.0), (6.0, 9.0)]),
                two("tertiary", "R 5", &[(2.0, 11.1), (2.0, 40.0)]),
            ],
            &[],
        );
        // One that lies on the county line, on a road leading away.
        check(
            &format!("{hw} through a roundabout on the line"),
            &[
                Way {
                    pts: vec![
                        (2.0, 9.9),
                        (1.9, 10.0),
                        (2.0, 10.1),
                        (2.1, 10.0),
                        (2.0, 9.9),
                    ],
                    ..roundabout(hw)
                },
                two(hw, "R 1", &[(2.0, 9.0), (2.0, 9.9)]),
                two(hw, "R 1", &[(2.0, 10.1), (2.0, 40.0)]),
            ],
            &[("R 1", (2.0, 10.1), 1)],
        );
    }
}

#[test]
fn the_returning_roads_are_listed_with_their_length() {
    for hw in CLASSES {
        let mut roads = undivided_return(hw, "R 1", 4.0);
        // R 3 ends on R 1 outside.
        roads[0].pts.insert(2, (3.0, 11.0));
        roads.push(two("tertiary", "R 3", &[(3.0, 9.0), (3.0, 11.0)]));
        for numbering in 0..NUMBERINGS {
            let net = build(&roads, numbering);
            let outside = &net.outside_roads;
            // From the line out 1 column, up 2 rows and back 1 column is
            // 3.8 km, 2.4 miles. The two directions of travel are one road.
            assert_eq!(
                list_stretches(&outside.stretches, pos(CENTER)),
                ["R 1 (southeast edge, 2.4 mi)"]
            );
            // One column is 0.8 km, 0.5 miles.
            assert_eq!(
                list_stretches(&outside.ending, pos(CENTER)),
                ["R 3 (southeast edge, 0.5 mi)"]
            );
            assert!(!outside.links.is_empty());
        }
    }
    // A road that clips the line between two junctions is all in the area.
    let net = build(
        &[
            two("primary", "R 1", &[(2.0, 9.0), (3.0, 10.1), (4.0, 9.0)]),
            two("primary", "R 1", &[(2.0, 9.0), (2.0, 8.0)]),
            two("primary", "R 1", &[(4.0, 9.0), (4.0, 8.0)]),
        ],
        0,
    );
    assert_eq!(net.outside_roads.links.len(), 1);
    assert!(net.outside_roads.stretches.is_empty() && stations(&net).is_empty());
    // A network without one says nothing, and saves nothing.
    let net = build(&[two("primary", "R 1", &[(2.0, 9.0), (2.0, 40.0)])], 0);
    assert!(net.outside_roads.is_empty());
    let saved = serde_json::to_string(&net).unwrap();
    assert!(!saved.contains("outside_roads"));
    let back: RoadNetwork = serde_json::from_str(&saved).unwrap();
    assert_eq!(back, net);
}

/// A road of its own class can lose its number for a stretch. One roadway
/// leaves as two links side by side, one of them unnamed, and the other
/// enters 3.3 km away. Whichever link comes first, it is one station.
#[test]
fn an_unnamed_roadway_beside_a_numbered_one_does_not_split_a_station() {
    for hw in ["motorway", "trunk"] {
        check(
            &format!("{hw} with an unnamed roadway"),
            &[
                one(hw, "R 1", &[(2.0, 9.0), (2.0, 11.0), (2.0, 40.0)]),
                one(hw, "", &[(2.2, 9.0), (2.2, 11.0), (2.2, 40.0)]),
                one(hw, "R 1", &[(5.0, 40.0), (5.0, 11.0), (5.0, 9.0)]),
            ],
            &[("R 1", (5.0, 10.0), 3)],
        );
    }
}

/// The cross road of an outside interchange has a side street on its bridge.
/// Only the link that leaves the interchange is a gateway.
#[test]
fn a_link_within_an_outside_interchange_is_no_gateway() {
    for hw in CLASSES {
        let mut roads = interchange(
            hw,
            two(
                "primary",
                "R 2",
                &[
                    (5.0, 10.7),
                    (5.0, 10.95),
                    (5.0, 11.2),
                    (5.0, 12.0),
                    (5.0, 40.0),
                ],
            ),
        );
        // A loop of streets, so its corner stays a junction.
        roads.push(two(
            "residential",
            "",
            &[(5.0, 10.95), (5.1, 10.96), (5.1, 10.94), (5.0, 10.95)],
        ));
        roads.push(two("residential", "", &[(5.0, 10.95), (4.9, 10.95)]));
        check(
            &format!("{hw} interchange with a street on the bridge"),
            &roads,
            &[("R 2", (5.0, 11.2), 1)],
        );
    }
}

/// A main road from the county divides where it crosses an outside stretch.
/// Its gateway is at the county line, for both roadways.
#[test]
fn a_road_that_divides_outside_has_one_gateway() {
    for hw in CLASSES {
        // The stretch is 0.8 and 2.8 km out.
        for col in [11.0, 13.5] {
            let mut roads = vec![
                two(
                    hw,
                    "R 1",
                    &[
                        (2.0, 9.0),
                        (2.0, col),
                        (4.9, col),
                        (5.1, col),
                        (8.0, col),
                        (8.0, 9.0),
                    ],
                ),
                two("primary", "R 2", &[(5.0, 9.0), (5.0, col - 0.5)]),
                one(
                    "primary",
                    "R 2",
                    &[(5.0, col - 0.5), (4.9, col), (5.0, col + 0.5)],
                ),
                one(
                    "primary",
                    "R 2",
                    &[(5.0, col + 0.5), (5.1, col), (5.0, col - 0.5)],
                ),
                two("primary", "R 2", &[(5.0, col + 0.5), (5.0, 40.0)]),
            ];
            check(
                &format!("a main road dividing across {hw} at column {col}"),
                &roads,
                &[("R 2", (5.0, 0.5 * (8.5 + col)), 1)],
            );
            // It can also end there, one roadway on each side.
            roads.truncate(2);
            roads.push(one("primary", "R 2", &[(5.0, col - 0.5), (4.9, col)]));
            roads.push(one("primary", "R 2", &[(5.1, col), (5.0, col - 0.5)]));
            check(
                &format!("a main road dividing to end on {hw} at column {col}"),
                &roads,
                &[],
            );
        }
    }
}

/// The ramps of an outside interchange can end at roundabouts, and driveways
/// can meet them on the way.
#[test]
fn ramps_reach_the_cross_road_past_roundabouts_and_driveways() {
    for hw in CLASSES {
        let ring = |pts: &[P]| Way {
            roundabout: true,
            ..one("primary", "", pts)
        };
        let mut roads = interchange(hw, two("primary", "R 2", &[(5.0, 11.3), (5.0, 40.0)]));
        roads.push(ring(&[
            (5.0, 11.2),
            (4.95, 11.25),
            (5.0, 11.3),
            (5.05, 11.25),
            (5.0, 11.2),
        ]));
        roads.push(ring(&[
            (5.0, 10.7),
            (5.05, 10.65),
            (5.0, 10.6),
            (4.95, 10.65),
            (5.0, 10.7),
        ]));
        roads.push(two("primary", "R 2", &[(5.05, 11.25), (5.05, 10.65)]));
        check(
            &format!("{hw} interchange with roundabouts"),
            &roads,
            &[("R 2", (5.0, 11.3), 1)],
        );
        let mut roads = interchange(
            hw,
            two(
                "primary",
                "R 2",
                &[(5.0, 10.7), (5.0, 11.2), (5.0, 12.0), (5.0, 40.0)],
            ),
        );
        for (row, col) in [(4.8, 11.2), (5.2, 11.2), (5.2, 10.7), (4.8, 10.7)] {
            roads.push(two(
                "residential",
                "",
                &[
                    (row, col),
                    (row + 0.02, col + 0.05),
                    (row - 0.02, col + 0.05),
                    (row, col),
                ],
            ));
        }
        check(
            &format!("{hw} interchange with driveways on the ramps"),
            &roads,
            &[("R 2", (5.0, 11.2), 1)],
        );
    }
}

/// A road from the county merges at a slant onto one that only returns. The
/// returning road lies straight ahead, and it leads nowhere else.
#[test]
fn a_road_merging_onto_an_outside_stretch_is_no_way_out() {
    for hw in CLASSES {
        for minor in ["primary", "tertiary"] {
            let mut roads = vec![
                two(
                    hw,
                    "R 1",
                    &[
                        (2.0, 9.0),
                        (2.0, 11.0),
                        (5.0, 11.0),
                        (8.0, 11.0),
                        (8.0, 9.0),
                    ],
                ),
                two(minor, "R 3", &[(3.0, 9.0), (4.0, 10.6), (5.0, 11.0)]),
            ];
            check(&format!("{minor} merging onto {hw}"), &roads, &[]);
            // Straight ahead a third road leads away instead.
            roads.push(two(
                "tertiary",
                "R 4",
                &[(5.0, 11.0), (7.0, 12.0), (7.0, 40.0)],
            ));
            check(
                &format!("{minor} meeting {hw} with a road ahead"),
                &roads,
                &[("R 3", (3.5, 9.8), 1)],
            );
            // A main road ahead has its own gateway, and one is enough.
            for main in ["primary", "motorway"] {
                roads[2].highway = main.into();
                check(
                    &format!("{minor} meeting {hw} with a {main} ahead"),
                    &roads,
                    &[("R 4", (5.0, 11.0), 1)],
                );
            }
        }
    }
}

/// Two unnamed roads of one class are not known to be the same road.
#[test]
fn an_unnamed_minor_road_off_an_unnamed_stretch_is_no_gateway() {
    for hw in ["secondary", "tertiary"] {
        let mut roads = undivided_return(hw, "", 8.0);
        roads[0].pts.insert(2, (5.0, 11.0));
        roads.push(two(hw, "", &[(5.0, 11.0), (5.0, 40.0)]));
        check(&format!("unnamed {hw} off its own class"), &roads, &[]);
    }
}

/// An interchange on an outside stretch joins freeway I 9, which never enters
/// the county. Its own count can lie in a county the study does not load. The
/// station then has a typical volume or none, never another road's count, and
/// is marked so the planner is told.
#[test]
fn a_station_on_an_outside_stretch_does_not_borrow_another_roads_count() {
    let mut roads = interchange(
        "motorway",
        two(
            "motorway",
            "I 9",
            &[(-30.0, 11.2), (5.0, 11.2), (40.0, 11.2)],
        ),
    );
    // The only other counted road at the junction comes from the county and
    // ends there.
    roads.push(two(
        "tertiary",
        "R 3",
        &[(5.0, 9.0), (5.0, 10.2), (5.0, 11.2)],
    ));
    for numbering in 0..NUMBERINGS {
        let net = build(&roads, numbering);
        let sized = |counts: &[(&str, u8, i64)]| {
            let mut sections = Vec::new();
            let mut matches = Vec::new();
            for (k, &(road, f_system, aadt)) in counts.iter().enumerate() {
                let link = net
                    .car
                    .links
                    .iter()
                    .find(|l| {
                        l.route_ref.as_deref() == Some(road)
                            && [l.a_node, l.b_node]
                                .iter()
                                .any(|&n| (net.car.node(n).lon - pos((5.0, 11.2)).lon).abs() < 1e-6)
                    })
                    .unwrap();
                sections.push(section(k as i64, f_system, aadt, link.geometry.clone()));
                matches.push(matched(k as i64, f_system, aadt, link.id));
            }
            let hpms = HpmsRegion {
                states: vec![HpmsState {
                    state: StateFips::new("09").unwrap(),
                    data_year: 2025,
                    service_url: String::new(),
                    sections,
                }],
            };
            let mut st = stations(&net);
            size_stations(&mut st, &net, &matches, &hpms);
            assert_eq!((st.len(), st[0].road.as_str()), (1, "I 9"), "{st:?}");
            assert!(st[0].from_outside_stretch);
            (st[0].aadt, st[0].count.is_some())
        };
        // R 3's count beside the junction is not I 9's.
        assert_eq!(sized(&[("R 3", 5, 900)]), (0.0, false));
        assert_eq!(
            sized(&[("R 3", 5, 900), ("I 9", 1, 60_000)]),
            (60_000.0, true)
        );
    }
    // At the county line a station is not marked.
    let net = build(&[two("primary", "R 1", &[(2.0, 9.0), (2.0, 40.0)])], 0);
    assert!(!stations(&net)[0].from_outside_stretch);
}

fn section(objectid: i64, f_system: u8, aadt: i64, path: Vec<LonLat>) -> HpmsSection {
    HpmsSection {
        objectid,
        data_year: Some(2025),
        route_id: format!("A{objectid}"),
        begin_point: 0.0,
        end_point: 0.1,
        f_system: Some(f_system),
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

fn matched(objectid: i64, f_system: u8, aadt: i64, link: i64) -> SectionMatch {
    SectionMatch {
        layer: HpmsLayer {
            state_fips: "09".into(),
            year: 2025,
        },
        objectid,
        route_id: format!("A{objectid}"),
        f_system,
        facility_type: 2,
        aadt,
        trucks: None,
        length_mi: 0.1,
        points: 10,
        matched_points: 10,
        model_volume: None,
        unmatched: None,
        main_link: Some(link),
        main_link_class: None,
        class_fits: Some(true),
    }
}

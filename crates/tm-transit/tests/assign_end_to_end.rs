//! Transit assignment and drive access on constructed timetables, with
//! loads counted by hand: one route with a stop between its ends, a second
//! route for a transfer, a return route, two periods, a park-and-ride lot,
//! and a road skim. Then the loaded paths against an independent
//! single-pair search on a random feed, and thread independence.

use tm_data::gtfs::{GtfsFeed, format_gtfs_time};
use tm_transit::assign::{RouteLoad, TransitLoads, path_for_trip_mode, period_of_hour};
use tm_transit::drive::{DriveParams, LotKind, ParkRideLot, RoadSkim};
use tm_transit::testfeed::{FeedBuilder, Lcg, random_feed};
use tm_transit::walk::haversine_m;
use tm_transit::{
    FareConversion, FeedInput, PathClass, PathEnds, PathMode, SkimOptions, TransitSkimmer,
    TransitTrip, Zone, mtc_tm1_periods,
};

const WK: [bool; 7] = [true, true, true, true, true, false, false];
const LAT: f64 = 44.0;

fn conv() -> FareConversion {
    FareConversion {
        to_2000_dollars: 0.5,
        source: "test value".into(),
    }
}

/// Stops A to E, 0.05 degrees of longitude apart (about 4 km, too far to
/// walk between). Route R1 runs A, B, C every 10 minutes (10 minutes a
/// leg); R2 runs C, D, E five minutes after each R1 bus leaves A plus 25;
/// R1B runs C, B, A.
fn line_feed() -> GtfsFeed {
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    for (i, s) in ["A", "B", "C", "D", "E"].iter().enumerate() {
        b.stop(s, LAT, lon(i));
    }
    let hm = |m: u32| format_gtfs_time(m * 60);
    for k in 0..120u32 {
        let x = 5 * 60 + 10 * k; // 05:00 to 24:50
        b.trip(
            "R1",
            3,
            "WK",
            &format!("r1-{k}"),
            &[("A", &hm(x)), ("B", &hm(x + 10)), ("C", &hm(x + 20))],
        );
        b.trip(
            "R2",
            3,
            "WK",
            &format!("r2-{k}"),
            &[("C", &hm(x + 5)), ("D", &hm(x + 15)), ("E", &hm(x + 25))],
        );
        b.trip(
            "R1B",
            3,
            "WK",
            &format!("r1b-{k}"),
            &[("C", &hm(x)), ("B", &hm(x + 10)), ("A", &hm(x + 20))],
        );
    }
    b.build()
}

fn lon(i: usize) -> f64 {
    -73.0 + 0.05 * i as f64
}

/// Zones 1, 2, 3, 5 at stops A, B, C, E, and zone 9 (home) 16 km west of
/// A, beyond walking distance of any stop.
fn zones() -> Vec<Zone> {
    vec![
        Zone {
            id: 1,
            lon: lon(0),
            lat: LAT,
        },
        Zone {
            id: 2,
            lon: lon(1),
            lat: LAT,
        },
        Zone {
            id: 3,
            lon: lon(2),
            lat: LAT,
        },
        Zone {
            id: 5,
            lon: lon(4),
            lat: LAT,
        },
        Zone {
            id: 9,
            lon: -73.2,
            lat: LAT,
        },
    ]
}

/// Lots at A, at B, and beside E.
fn lots() -> Vec<ParkRideLot> {
    let lot = |id: &str, lon: f64| ParkRideLot {
        id: id.into(),
        name: format!("Lot {id}"),
        lon,
        lat: LAT,
        capacity: Some(50),
        source: "test".into(),
    };
    vec![
        lot("L1", lon(0)),
        lot("L2", lon(1)),
        lot("L3", lon(4) + 0.001),
    ]
}

/// Road skim over zones [1, 2, 3, 5, 9]: (minutes, miles). From home
/// (zone 9): to zone 1 12 min, 6 mi; to zone 2 30 min, 7 mi; to zone 3
/// 35 min, 9 mi; to zone 5 39 min, 8.5 mi. Back home: from zone 1 15 min,
/// 6.5 mi; from zone 2 30 min, 7 mi. Every other pair 10 min, 5 mi;
/// a zone to itself 1 min, 0.5 mi.
fn road() -> (Vec<f64>, Vec<f64>) {
    let n = 5;
    let mut t = vec![10.0; n * n];
    let mut d = vec![5.0; n * n];
    for z in 0..n {
        t[z * n + z] = 1.0;
        d[z * n + z] = 0.5;
    }
    let h = 4;
    for (z, tm, mi) in [
        (0, 12.0, 6.0),
        (1, 30.0, 7.0),
        (2, 35.0, 9.0),
        (3, 39.0, 8.5),
    ] {
        t[h * n + z] = tm;
        d[h * n + z] = mi;
    }
    for (z, tm, mi) in [(0, 15.0, 6.5), (1, 30.0, 7.0)] {
        t[z * n + h] = tm;
        d[z * n + h] = mi;
    }
    (t, d)
}

fn trip(o: i64, d: i64, period: &str, path: &str, trips: f64) -> TransitTrip {
    TransitTrip {
        origin: o,
        destination: d,
        period: period.into(),
        path: path.into(),
        trips,
    }
}

fn table() -> Vec<TransitTrip> {
    vec![
        trip(1, 3, "AM", "WLK_LOC_WLK", 30.0),
        trip(2, 3, "AM", "WLK_LOC_WLK", 6.0),
        trip(1, 5, "MD", "WLK_LOC_WLK", 12.0),
        trip(9, 3, "AM", "DRV_LOC_WLK", 10.0),
        trip(3, 9, "MD", "WLK_LOC_DRV", 10.0),
        trip(1, 1, "AM", "WLK_LOC_WLK", 2.0),
        trip(1, 3, "AM", "WLK_XYZ_WLK", 3.0),
    ]
}

fn close(got: f64, want: f64, what: &str) {
    assert!(
        (got - want).abs() <= 1e-9 * want.abs().max(1.0),
        "{what}: {got} vs {want}"
    );
}

fn close3(got: (f64, f64, f64), want: (f64, f64, f64), what: &str) {
    close(got.0, want.0, &format!("{what} boardings"));
    close(got.1, want.1, &format!("{what} alightings"));
    close(got.2, want.2, &format!("{what} transfer boardings"));
}

fn route<'a>(l: &'a TransitLoads, id: &str, period: &str) -> &'a RouteLoad {
    l.routes
        .iter()
        .find(|r| r.route_id == id && r.period == period)
        .unwrap_or_else(|| panic!("no load on {id} in {period}"))
}

fn stop(l: &TransitLoads, id: &str, period: &str) -> (f64, f64, f64) {
    l.stops
        .iter()
        .find(|s| s.stop_id == id && s.period == period)
        .map_or((0.0, 0.0, 0.0), |s| {
            (s.boardings, s.alightings, s.transfer_boardings)
        })
}

#[test]
fn loads_are_counted_by_hand() {
    let feed = line_feed();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = zones();
    let sk = TransitSkimmer::new(&feeds, &z, SkimOptions::new(conv())).unwrap();
    let walk = sk.straight_line_walk(&z);
    let (t, d) = road();
    let drive = sk.drive_access(
        &z,
        &lots(),
        RoadSkim {
            time_min: &t,
            distance_mi: &d,
            label: "a test road skim",
        },
        &DriveParams::default(),
    );
    let l = sk.assign(&z, &walk, Some(&drive), &table());

    // AM: 30 riders board R1 at A and 6 at B for C; 10 drive to the lot at
    // A and ride R1 to C. One boarding each.
    let r1 = route(&l, "R1", "AM");
    close(r1.boardings, 46.0, "R1 AM boardings");
    close(r1.alightings, 46.0, "R1 AM alightings");
    close(r1.transfer_boardings, 0.0, "R1 AM transfers");
    close(
        r1.passenger_hours,
        (30.0 * 20.0 + 6.0 * 10.0 + 10.0 * 20.0) / 60.0,
        "R1 AM hours",
    );
    let leg = |a: usize, b: usize| haversine_m(lon(a), LAT, lon(b), LAT) / 1_609.344;
    close(
        r1.passenger_miles,
        40.0 * (leg(0, 1) + leg(1, 2)) + 6.0 * leg(1, 2),
        "R1 AM miles",
    );
    close3(stop(&l, "A", "AM"), (40.0, 0.0, 0.0), "stop A AM");
    close3(stop(&l, "B", "AM"), (6.0, 0.0, 0.0), "stop B AM");
    close3(stop(&l, "C", "AM"), (0.0, 46.0, 0.0), "stop C AM");
    // MD: 12 riders A to E ride R1 to C and transfer to R2: 12 linked
    // trips, 24 boardings. 10 riders ride R1B from C to A and drive home.
    let r1md = route(&l, "R1", "MD");
    close(r1md.boardings, 12.0, "R1 MD boardings");
    close(r1md.passenger_hours, 12.0 * 20.0 / 60.0, "R1 MD hours");
    let r2 = route(&l, "R2", "MD");
    close(r2.boardings, 12.0, "R2 MD boardings");
    close(r2.transfer_boardings, 12.0, "R2 MD transfer boardings");
    close(r2.passenger_hours, 12.0 * 20.0 / 60.0, "R2 MD hours");
    let r1b = route(&l, "R1B", "MD");
    close(r1b.boardings, 10.0, "R1B MD boardings");
    close(r1b.passenger_hours, 10.0 * 20.0 / 60.0, "R1B MD hours");
    assert!(
        !l.routes
            .iter()
            .any(|r| r.route_id == "R2" && r.period == "AM")
    );
    // At C the 12 transferring riders leave R1 and board R2; 10 more board
    // R1B there.
    close3(stop(&l, "C", "MD"), (22.0, 12.0, 12.0), "stop C MD");
    close3(stop(&l, "E", "MD"), (0.0, 12.0, 0.0), "stop E MD");
    close3(stop(&l, "A", "MD"), (12.0, 10.0, 0.0), "stop A MD");
    assert_eq!(l.transfers.len(), 1);
    let x = &l.transfers[0];
    assert_eq!(
        (
            x.period.as_str(),
            x.from_route_id.as_str(),
            x.to_route_id.as_str()
        ),
        ("MD", "R1", "R2")
    );
    close(x.transfers, 12.0, "R1 to R2 transfers");
    // Linked trips and boardings apart.
    let p = |path: &str, per: &str| l.paths.iter().find(|x| x.path == path && x.period == per);
    let w_am = p("WLK_LOC_WLK", "AM").unwrap();
    close(w_am.linked_trips, 36.0, "AM walk linked trips");
    close(w_am.trips_given, 38.0, "AM walk trips given (2 intrazonal)");
    let w_md = p("WLK_LOC_WLK", "MD").unwrap();
    close(w_md.linked_trips, 12.0, "MD walk linked trips");
    close(w_md.boardings, 24.0, "MD walk boardings");
    close(w_md.transfer_boardings, 12.0, "MD walk transfer boardings");
    close(l.linked_trips, 68.0, "linked trips");
    close(l.boardings, 80.0, "boardings");
    // Lots: the lot at A both ways.
    let lot = |path: &str| {
        l.lots
            .iter()
            .filter(|x| x.path == path)
            .map(|x| {
                (
                    x.lot_id.clone(),
                    x.period.clone(),
                    (x.trips * 1e9).round() / 1e9,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(lot("DRV_LOC_WLK"), vec![("L1".into(), "AM".into(), 10.0)]);
    assert_eq!(lot("WLK_LOC_DRV"), vec![("L1".into(), "MD".into(), 10.0)]);
    // Trips that cannot be loaded are listed with the reason.
    let lost: Vec<(String, f64)> = l
        .unloaded
        .iter()
        .map(|u| (u.reason.clone(), u.trips))
        .collect();
    assert_eq!(lost.len(), 2, "{lost:?}");
    assert!(lost.iter().any(|x| x.0.contains("same zone") && x.1 == 2.0));
    assert!(
        lost.iter()
            .any(|x| x.0.contains("not a transit skim") && x.1 == 3.0)
    );
    assert!(l.notices.iter().any(|n| {
        n.message
            .contains("5 of 73 transit trips could not be loaded")
    }));
    // By agency and class, for NTD.
    let ag = l.boardings_by_agency_and_class();
    assert_eq!(ag.len(), 1);
    assert_eq!(
        (ag[0].agency_name.as_str(), ag[0].class.as_str()),
        ("Test", "LOC")
    );
    close(ag[0].boardings, 80.0, "agency boardings");
    // Day totals.
    let day = l.routes_for_day();
    let r1d = day.iter().find(|r| r.route_id == "R1").unwrap();
    close(r1d.boardings, 58.0, "R1 day boardings");
}

#[test]
fn loads_reproduce_the_skims() {
    let feed = line_feed();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = zones();
    let sk = TransitSkimmer::new(&feeds, &z, SkimOptions::new(conv())).unwrap();
    let walk = sk.straight_line_walk(&z);
    let (t, d) = road();
    let drive = sk.drive_access(
        &z,
        &lots(),
        RoadSkim {
            time_min: &t,
            distance_mi: &d,
            label: "a test road skim",
        },
        &DriveParams::default(),
    );
    let skims = sk.skim_with(&z, &walk, Some(&drive));
    let l = sk.assign(&z, &walk, Some(&drive), &table());
    let ix = |id: i64| z.iter().position(|x| x.id == id).unwrap();
    for p in &l.paths {
        let (mut boards, mut hours) = (0.0, 0.0);
        for r in table()
            .iter()
            .filter(|r| r.path == p.path && r.period == p.period && r.origin != r.destination)
        {
            let cell = ix(r.origin) * z.len() + ix(r.destination);
            let m = |f: &str| {
                skims
                    .matrix(&format!("{}_{f}__{}", r.path, r.period))
                    .unwrap()[cell]
            };
            boards += r.trips * m("BOARDS");
            hours += r.trips * m("TOTIVT") / 100.0 / 60.0;
        }
        close(
            p.boardings,
            boards,
            &format!("{} {} boardings", p.path, p.period),
        );
        close(
            p.passenger_hours,
            hours,
            &format!("{} {} hours", p.path, p.period),
        );
    }
}

#[test]
fn drive_access_follows_the_lot_rules() {
    let feed = line_feed();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = zones();
    let sk = TransitSkimmer::new(&feeds, &z, SkimOptions::new(conv())).unwrap();
    let walk = sk.straight_line_walk(&z);
    let (t, d) = road();
    let road = RoadSkim {
        time_min: &t,
        distance_mi: &d,
        label: "a test road skim",
    };
    let home = 4;
    let stops_of = |links: &[tm_transit::drive::DriveLink]| -> Vec<String> {
        links
            .iter()
            .map(|l| sk.timetable.stops[l.stop as usize].stop_id.clone())
            .collect()
    };
    // Two nearest lots by distance: L1 (6 mi) and L2 (7 mi), not L3
    // (8.5 mi), though all three are within 40 minutes.
    let dr = sk.drive_access(&z, &lots(), road, &DriveParams::default());
    assert_eq!(dr.lots.len(), 3);
    assert!(dr.lots.iter().all(|l| l.classes == vec![PathClass::Loc]));
    assert_eq!(
        stops_of(dr.access_links(PathClass::Loc, home)),
        vec!["A", "B"]
    );
    let a = dr.access_links(PathClass::Loc, home)[0];
    assert_eq!((a.drive_s, a.walk_s, a.seconds), (720, 0, 720));
    assert_eq!(a.drive_mi, 6.0);
    // Premium classes read no local-bus lot.
    assert!(dr.access_links(PathClass::Exp, home).is_empty());
    // With a 25-minute limit only L1 (12 min) is in reach; L3 (39 min)
    // then is one of the two nearest usable lots only under the default.
    let short = DriveParams {
        max_drive_min: 25.0,
        ..DriveParams::default()
    };
    let dr25 = sk.drive_access(&z, &lots(), road, &short);
    assert_eq!(stops_of(dr25.access_links(PathClass::Loc, home)), vec!["A"]);
    // The drive home comes from the same lots, timed lot to zone.
    let e: Vec<(String, u32, f64)> = dr
        .egress_links(PathClass::Loc, home)
        .iter()
        .map(|l| {
            (
                sk.timetable.stops[l.stop as usize].stop_id.clone(),
                l.drive_s,
                l.drive_mi,
            )
        })
        .collect();
    assert_eq!(e, vec![("A".into(), 900, 6.5), ("B".into(), 1800, 7.0)]);

    // Skims: drive 12 minutes to the lot at A, ride 20 minutes to C.
    let skims = sk.skim_with(&z, &walk, Some(&dr));
    let cell = |o: usize, d: usize| o * z.len() + d;
    let m = |name: &str, c: usize| skims.matrix(name).unwrap()[c];
    assert_eq!(m("DRV_LOC_WLK_DTIM__AM", cell(home, 2)), 1_200.0);
    assert_eq!(m("DRV_LOC_WLK_DDIST__AM", cell(home, 2)), 600.0);
    assert_eq!(m("DRV_LOC_WLK_TOTIVT__AM", cell(home, 2)), 2_000.0);
    assert_eq!(m("DRV_LOC_WLK_BOARDS__AM", cell(home, 2)), 1.0);
    assert_eq!(m("DRV_LOC_WLK_WAUX__AM", cell(home, 2)), 0.0);
    // Home from C: R1B to A (20 min) and 15 minutes' drive beats R1B to B
    // (10 min) and 30 minutes' drive.
    assert_eq!(m("WLK_LOC_DRV_DTIM__MD", cell(2, home)), 1_500.0);
    assert_eq!(m("WLK_LOC_DRV_DDIST__MD", cell(2, home)), 650.0);
    assert_eq!(m("WLK_LOC_DRV_TOTIVT__MD", cell(2, home)), 2_000.0);
    // Home has no walk access, so no walk path from it.
    assert_eq!(m("WLK_LOC_WLK_TOTIVT__AM", cell(home, 2)), 0.0);
    assert!(skims.drive_summaries.iter().any(|s| s.path == "DRV_LOC_WLK"
        && s.summary.period == "AM"
        && s.summary.pairs_with_path > 0));
    // The walk skims do not change when drive access is added.
    let plain = sk.skim(&z, &walk);
    for (name, mat) in &plain.matrices {
        if name.starts_with("WLK_") && !name.contains("_DRV_") {
            assert_eq!(Some(mat.as_slice()), skims.matrix(name), "{name}");
        } else {
            assert!(mat.iter().all(|v| *v == 0.0), "{name} without drive access");
        }
    }
    assert_eq!(plain.summaries, skims.summaries);
    let topics = |s: &tm_transit::TransitSkims| -> Vec<String> {
        s.notices
            .iter()
            .filter(|n| n.topic == "drive-access")
            .map(|n| n.message.clone())
            .collect()
    };
    assert!(topics(&plain)[0].contains("not modeled yet"));
    assert!(
        topics(&skims)
            .iter()
            .any(|m| m.contains("within 40 minutes"))
    );
}

#[test]
fn stations_are_lots_and_no_lot_leaves_drive_skims_zero() {
    // A commuter rail line F to G beside the bus line: its stops are
    // stations, read by every class; a region with no lot and only local
    // bus gets zero drive skims and a warning that says why.
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("A", LAT, lon(0));
    b.stop("C", LAT, lon(2));
    b.stop("F", LAT + 0.05, lon(0));
    b.stop("G", LAT + 0.05, lon(0) + 0.03);
    for k in 0..40u32 {
        let x = 5 * 60 + 30 * k;
        let hm = |m: u32| format_gtfs_time(m * 60);
        b.trip(
            "R",
            3,
            "WK",
            &format!("r-{k}"),
            &[("A", &hm(x)), ("C", &hm(x + 20))],
        );
        b.trip(
            "CR",
            2,
            "WK",
            &format!("c-{k}"),
            &[("F", &hm(x)), ("G", &hm(x + 15))],
        );
    }
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = vec![
        Zone {
            id: 1,
            lon: lon(0),
            lat: LAT,
        },
        Zone {
            id: 2,
            lon: lon(0),
            lat: LAT + 0.05,
        },
    ];
    let sk = TransitSkimmer::new(&feeds, &z, SkimOptions::new(conv())).unwrap();
    let t = vec![1.0, 10.0, 10.0, 1.0];
    let d = vec![0.5, 5.0, 5.0, 0.5];
    let road = RoadSkim {
        time_min: &t,
        distance_mi: &d,
        label: "test",
    };
    let dr = sk.drive_access(&z, &[], road, &DriveParams::default());
    let ids: Vec<(String, LotKind, Vec<PathClass>)> = dr
        .lots
        .iter()
        .map(|l| (l.id.clone(), l.kind, l.classes.clone()))
        .collect();
    assert_eq!(
        ids,
        vec![
            ("station:t:F".into(), LotKind::Station, vec![PathClass::Com]),
            ("station:t:G".into(), LotKind::Station, vec![PathClass::Com]),
        ]
    );
    assert!(!dr.access_links(PathClass::Com, 0).is_empty());
    assert!(!dr.access_links(PathClass::Loc, 0).is_empty());

    // No rail and no lot: zero drive skims and a warning.
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("A", LAT, lon(0));
    b.stop("C", LAT, lon(2));
    for k in 0..40u32 {
        let x = 5 * 60 + 30 * k;
        let hm = |m: u32| format_gtfs_time(m * 60);
        b.trip(
            "R",
            3,
            "WK",
            &format!("r-{k}"),
            &[("A", &hm(x)), ("C", &hm(x + 20))],
        );
    }
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = vec![
        Zone {
            id: 1,
            lon: lon(0),
            lat: LAT,
        },
        Zone {
            id: 2,
            lon: lon(2),
            lat: LAT,
        },
    ];
    let sk = TransitSkimmer::new(&feeds, &z, SkimOptions::new(conv())).unwrap();
    let walk = sk.straight_line_walk(&z);
    let dr = sk.drive_access(&z, &[], road, &DriveParams::default());
    assert!(dr.lots.is_empty());
    let skims = sk.skim_with(&z, &walk, Some(&dr));
    for (name, m) in &skims.matrices {
        if name.contains("DRV") {
            assert!(m.iter().all(|v| *v == 0.0), "{name}");
        }
    }
    assert!(skims.notices.iter().any(|n| n.topic == "drive-access"
        && n.message.contains("No park-and-ride lot or station")
        && n.message.contains("stays 0")));
    assert!(skims.matrix("WLK_LOC_WLK_TOTIVT__AM").unwrap()[1] > 0.0);
    let (same_skims, plan) = sk.skim_with_drive_plan(&z, &walk, &dr);
    assert_eq!(same_skims, skims);
    let trips = [trip(1, 2, "AM", "DRV_LOC_WLK", 1.0)];
    assert!(plan.load(&trips).is_empty());
    let (loads, legs) = sk.assign_with_drive_legs(&z, &walk, Some(&dr), &trips);
    assert_eq!(loads.linked_trips, 0.0);
    assert!(legs.is_empty());
}

#[test]
fn trip_modes_and_hours_map_to_skims() {
    assert_eq!(
        path_for_trip_mode("WALK_LOC", true).as_deref(),
        Some("WLK_LOC_WLK")
    );
    assert_eq!(
        path_for_trip_mode("WALK_COM", false).as_deref(),
        Some("WLK_COM_WLK")
    );
    assert_eq!(
        path_for_trip_mode("DRIVE_EXP", true).as_deref(),
        Some("DRV_EXP_WLK")
    );
    assert_eq!(
        path_for_trip_mode("DRIVE_EXP", false).as_deref(),
        Some("WLK_EXP_DRV")
    );
    assert_eq!(path_for_trip_mode("DRIVEALONEFREE", true), None);
    assert_eq!(path_for_trip_mode("TNC_SINGLE", true), None);
    let p = mtc_tm1_periods();
    let got: Vec<Option<String>> = [4, 5, 6, 9, 10, 14, 15, 18, 19, 23]
        .iter()
        .map(|h| period_of_hour(&p, *h))
        .collect();
    let want: Vec<Option<String>> = [
        None,
        Some("EA"),
        Some("AM"),
        Some("AM"),
        Some("MD"),
        Some("MD"),
        Some("PM"),
        Some("PM"),
        Some("EV"),
        Some("EV"),
    ]
    .iter()
    .map(|x| x.map(str::to_string))
    .collect();
    assert_eq!(got, want);
    assert_eq!(
        PathEnds::parse("WLK_TRN_WLK"),
        Some((PathEnds::WalkWalk, PathMode::AnyTransit))
    );
    assert_eq!(PathEnds::parse("DRV_TRN_WLK"), None);
}

/// A random feed and zones, a random trip table, the loaded paths against
/// the single-pair search at every recorded minute, and the loads at one
/// and four threads.
#[test]
fn loaded_paths_equal_a_single_pair_search_and_ignore_threads() {
    let mut checked = 0usize;
    let mut minutes = 0usize;
    for seed in [3u64, 11, 29] {
        let feed = random_feed(seed);
        let feeds = [FeedInput {
            id: "r",
            feed: &feed,
        }];
        let mut rng = Lcg(seed);
        // Zones at random stops.
        let z: Vec<Zone> = (0..8)
            .map(|i| {
                let s = &feed.stops[rng.below(feed.stops.len() as u64) as usize];
                Zone {
                    id: 100 + i,
                    lon: s.lon.unwrap(),
                    lat: s.lat.unwrap(),
                }
            })
            .collect();
        let mut opts = SkimOptions::new(conv());
        opts.threads = 1;
        let Ok(sk1) = TransitSkimmer::new(&feeds, &z, opts.clone()) else {
            continue;
        };
        opts.threads = 4;
        let sk4 = TransitSkimmer::new(&feeds, &z, opts).unwrap();
        let walk = sk1.straight_line_walk(&z);
        let n = z.len();
        let road_t: Vec<f64> = (0..n * n).map(|i| 3.0 + (i % 7) as f64 * 4.0).collect();
        let road_d: Vec<f64> = road_t.iter().map(|t| t / 2.0).collect();
        let road = RoadSkim {
            time_min: &road_t,
            distance_mi: &road_d,
            label: "test",
        };
        let lots: Vec<ParkRideLot> = (0..3)
            .map(|i| {
                let s = &feed.stops[rng.below(feed.stops.len() as u64) as usize];
                ParkRideLot {
                    id: format!("L{i}"),
                    name: String::new(),
                    lon: s.lon.unwrap() + 0.001,
                    lat: s.lat.unwrap(),
                    capacity: None,
                    source: "test".into(),
                }
            })
            .collect();
        let dr = sk1.drive_access(&z, &lots, road, &DriveParams::default());
        let classes = sk1.timetable.classes_present();
        let mut trips = Vec::new();
        for _ in 0..40 {
            let o = rng.below(n as u64) as usize;
            let d = rng.below(n as u64) as usize;
            let c = classes[rng.below(classes.len() as u64) as usize];
            let ends = PathEnds::ALL[rng.below(3) as usize];
            let per = ["EA", "AM", "MD", "PM", "EV"][rng.below(5) as usize];
            trips.push(trip(
                z[o].id,
                z[d].id,
                per,
                &ends.path_name(PathMode::Class(c)),
                1.0 + rng.below(5) as f64,
            ));
        }
        let (l1, legs1) = sk1.assign_with_drive_legs(&z, &walk, Some(&dr), &trips);
        let (l4, legs4) = sk4.assign_with_drive_legs(&z, &walk, Some(&dr), &trips);
        assert_eq!(l1, l4, "seed {seed}: loads differ between 1 and 4 threads");
        assert_eq!(
            legs1, legs4,
            "seed {seed}: drive minutes differ between threads"
        );
        let (skims, plan) = sk1.skim_with_drive_plan(&z, &walk, &dr);
        assert_eq!(
            skims,
            sk1.skim_with(&z, &walk, Some(&dr)),
            "seed {seed}: skim reuse differs"
        );
        let mut expected = skims;
        expected
            .matrices
            .retain(|(_, m)| m.iter().any(|v| *v != 0.0));
        expected.served_share.clear();
        let compact = sk4.skim_for_demand(&z, &walk, Some(&dr));
        assert_eq!(compact, expected, "seed {seed}: demand skims differ");
        for ((_, values), (_, full)) in compact.matrices.iter().zip(&expected.matrices) {
            assert!(
                values
                    .iter()
                    .zip(full)
                    .all(|(x, y)| x.to_bits() == y.to_bits())
            );
        }
        assert_eq!(
            plan.load(&trips),
            legs1,
            "seed {seed}: prepared drive minutes differ"
        );
        // Every 7th recorded minute: each check is a full single-pair
        // search over the day.
        let recs = sk1.recorded_paths(&z, &walk, Some(&dr), &trips);
        for r in recs.iter().step_by(7) {
            let (ends, mode) = PathEnds::parse(&r.path).unwrap();
            let (own, lower) = sk1.paths_at(
                &walk,
                Some(&dr),
                r.origin,
                r.destination,
                mode,
                ends,
                r.depart,
            );
            let want = if r.variant == 0 { own } else { lower };
            assert_eq!(
                Some(&r.rides),
                want.as_ref(),
                "seed {seed} {} {} to {} at {}",
                r.path,
                r.origin,
                r.destination,
                r.depart
            );
            minutes += 1;
        }
        checked += l1.paths.len();
    }
    assert!(checked > 10, "only {checked} path and period cells loaded");
    assert!(minutes > 300, "only {minutes} minutes compared");
    println!("{minutes} recorded minutes compared with the single-pair search");
}

/// A bus that runs route X from A to B and continues, same vehicle block,
/// as route Y from B to C: a rider from A to C stays seated, so one
/// boarding on X, one alighting on Y, and the miles and hours of each leg
/// on the route that runs it.
#[test]
fn a_seated_continuation_is_one_boarding_on_the_route_boarded() {
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    for (i, s) in ["A", "B", "C"].iter().enumerate() {
        b.stop(s, LAT, lon(i));
    }
    let hm = |m: u32| format_gtfs_time(m * 60);
    for k in 0..120u32 {
        let x = 5 * 60 + 10 * k;
        b.trip(
            "X",
            3,
            "WK",
            &format!("x-{k}"),
            &[("A", &hm(x)), ("B", &hm(x + 10))],
        );
        b.trip(
            "Y",
            3,
            "WK",
            &format!("y-{k}"),
            &[("B", &hm(x + 12)), ("C", &hm(x + 22))],
        );
        b.block(&format!("x-{k}"), &format!("blk-{k}"));
        b.block(&format!("y-{k}"), &format!("blk-{k}"));
    }
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z: Vec<Zone> = (0..3)
        .map(|i| Zone {
            id: i as i64 + 1,
            lon: lon(i),
            lat: LAT,
        })
        .collect();
    let sk = TransitSkimmer::new(&feeds, &z, SkimOptions::new(conv())).unwrap();
    let walk = sk.straight_line_walk(&z);
    let l = sk.assign(&z, &walk, None, &[trip(1, 3, "AM", "WLK_LOC_WLK", 20.0)]);
    let x = route(&l, "X", "AM");
    let y = route(&l, "Y", "AM");
    close(x.boardings, 20.0, "X boardings");
    close(x.alightings, 0.0, "X alightings");
    close(y.boardings, 0.0, "Y boardings");
    close(y.alightings, 20.0, "Y alightings");
    let leg = |a: usize, b: usize| haversine_m(lon(a), LAT, lon(b), LAT) / 1_609.344;
    close(x.passenger_miles, 20.0 * leg(0, 1), "X miles");
    close(y.passenger_miles, 20.0 * leg(1, 2), "Y miles");
    // X's hours run to the departure from B, so the layover counts on X.
    close(x.passenger_hours, 20.0 * 12.0 / 60.0, "X hours");
    close(y.passenger_hours, 20.0 * 10.0 / 60.0, "Y hours");
    close(l.boardings, 20.0, "one boarding per rider");
    assert!(l.transfers.is_empty());
}

#[test]
fn drive_legs_keep_direction_intrazonals_and_linked_trip_weights() {
    let feed = line_feed();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = zones();
    let sk = TransitSkimmer::new(&feeds, &z, SkimOptions::new(conv())).unwrap();
    let walk = sk.straight_line_walk(&z);
    let (t, d) = road();
    let drive = sk.drive_access(
        &z,
        &lots(),
        RoadSkim {
            time_min: &t,
            distance_mi: &d,
            label: "test",
        },
        &DriveParams {
            lots_per_kind: 1,
            ..DriveParams::default()
        },
    );
    let trips = vec![
        trip(9, 3, "AM", "DRV_LOC_WLK", 10.0),
        trip(3, 9, "MD", "WLK_LOC_DRV", 11.0),
        trip(1, 3, "AM", "DRV_LOC_WLK", 7.0),
        trip(3, 1, "MD", "WLK_LOC_DRV", 13.0),
        trip(9, 5, "AM", "DRV_LOC_WLK", 17.0), // two rides, one drive
        trip(1, 1, "AM", "DRV_LOC_WLK", 19.0), // no transit intrazonal
        trip(1, 5, "MD", "WLK_LOC_WLK", 23.0),
    ];
    let (loads, legs) = sk.assign_with_drive_legs(&z, &walk, Some(&drive), &trips);
    assert_eq!(loads, sk.assign(&z, &walk, Some(&drive), &trips));
    assert_eq!(legs.len(), 3 * 240 + 2 * 300);
    for leg in &legs {
        assert_eq!(leg.lot_id, "L1", "{leg:?}");
        let (origin, destination, seconds, miles, weight) = match (
            leg.transit_origin,
            leg.transit_destination,
            leg.path.as_str(),
        ) {
            (9, 3, "DRV_LOC_WLK") => (9, 1, 720, 6.0, 10.0 / 240.0),
            (3, 9, "WLK_LOC_DRV") => (1, 9, 900, 6.5, 11.0 / 300.0),
            (1, 3, "DRV_LOC_WLK") => (1, 1, 60, 0.5, 7.0 / 240.0),
            (3, 1, "WLK_LOC_DRV") => (1, 1, 60, 0.5, 13.0 / 300.0),
            (9, 5, "DRV_LOC_WLK") => (9, 1, 720, 6.0, 17.0 / 240.0),
            other => panic!("unexpected drive leg {other:?}"),
        };
        assert_eq!((leg.origin, leg.destination), (origin, destination));
        assert_eq!((leg.drive_seconds, leg.drive_miles), (seconds, miles));
        assert_eq!(leg.trips, weight);
        let (start, end) = if leg.period == "AM" {
            (6 * 3600, 10 * 3600)
        } else {
            assert_eq!(leg.period, "MD");
            (10 * 3600, 15 * 3600)
        };
        assert!((start..end).contains(&leg.depart));
        assert_eq!(leg.depart % 60, 0);
    }
    close(
        legs.iter().map(|l| l.trips).sum(),
        58.0,
        "one drive per linked trip",
    );
    let transfer = loads
        .paths
        .iter()
        .find(|p| p.path == "DRV_LOC_WLK" && p.period == "AM")
        .unwrap();
    close(transfer.linked_trips, 34.0, "drive linked trips");
    close(
        transfer.boardings,
        51.0,
        "transfers do not duplicate drive legs",
    );
    for lot in &loads.lots {
        close(
            legs.iter()
                .filter(|l| l.lot_id == lot.lot_id && l.path == lot.path && l.period == lot.period)
                .map(|l| l.trips)
                .sum(),
            lot.trips,
            "minute loads reproduce lot totals",
        );
    }
    let (_, no_drive) = sk.assign_with_drive_legs(&z, &walk, None, &trips);
    assert!(no_drive.is_empty());

    // A two-ride egress path must use its final alighting stop.
    let mut egress_times = t.clone();
    egress_times[4] = f64::INFINITY; // lot A to home
    egress_times[z.len() + 4] = f64::INFINITY; // lot B to home
    let egress_drive = sk.drive_access(
        &z,
        &lots(),
        RoadSkim {
            time_min: &egress_times,
            distance_mi: &d,
            label: "egress",
        },
        &DriveParams {
            lots_per_kind: 3,
            ..DriveParams::default()
        },
    );
    let egress_trips = [trip(1, 9, "AM", "WLK_LOC_DRV", 4.0)];
    let (egress_loads, egress_legs) =
        sk.assign_with_drive_legs(&z, &walk, Some(&egress_drive), &egress_trips);
    assert_eq!(egress_legs.len(), 240);
    assert!(egress_legs.iter().all(|l| l.lot_id == "L3"
        && (l.origin, l.destination, l.drive_seconds, l.drive_miles) == (5, 9, 600, 5.0)));
    close(egress_loads.boardings, 8.0, "egress with two boardings");
    close(
        egress_legs.iter().map(|l| l.trips).sum(),
        4.0,
        "one egress after both rides",
    );
    assert_eq!(
        sk.prepare_drive_legs(&z, &walk, &egress_drive)
            .load(&egress_trips),
        egress_legs
    );
}

#[test]
fn drive_plan_reuses_all_minutes_exactly_and_preserves_every_skim() {
    let feed = line_feed();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = zones();
    let mut opts = SkimOptions::new(conv());
    opts.threads = 1;
    let sk = TransitSkimmer::new(&feeds, &z, opts.clone()).unwrap();
    let walk = sk.straight_line_walk(&z);
    let (t, d) = road();
    let drive = sk.drive_access(
        &z,
        &lots(),
        RoadSkim {
            time_min: &t,
            distance_mi: &d,
            label: "test",
        },
        &DriveParams::default(),
    );
    let (skims, plan) = sk.skim_with_drive_plan(&z, &walk, &drive);
    assert_eq!(skims, sk.skim_with(&z, &walk, Some(&drive)));
    assert!(
        skims
            .matrix("WLK_TRN_WLK_IVT__AM")
            .unwrap()
            .iter()
            .any(|v| *v > 0.0)
    );
    let prepared = sk.prepare_drive_legs(&z, &walk, &drive);
    let mut trips = Vec::new();
    // Every OD and period, including cells absent from an earlier demand table.
    for o in &z {
        for dest in &z {
            for (pi, period) in mtc_tm1_periods().iter().enumerate() {
                for path in ["DRV_LOC_WLK", "WLK_LOC_DRV"] {
                    trips.push(trip(
                        o.id,
                        dest.id,
                        &period.label,
                        path,
                        1.0 / 7.0 + (o.id + dest.id) as f64 * 0.013 + pi as f64,
                    ));
                }
            }
        }
    }
    trips.extend([
        trip(9, 3, "AM", "DRV_LOC_WLK", 0.17), // repeated demand cell
        trip(9, 3, "AM", "DRV_LOC_WLK", -1.0),
        trip(9, 3, "AM", "DRV_LOC_WLK", f64::NAN),
        trip(9, 3, "AM", "DRV_LOC_WLK", f64::INFINITY),
        trip(999, 3, "AM", "DRV_LOC_WLK", 2.0),
        trip(9, 3, "BAD", "DRV_LOC_WLK", 2.0),
        trip(9, 3, "AM", "DRV_BAD_WLK", 2.0),
        trip(9, 3, "AM", "DRV_COM_WLK", 2.0), // class absent
        trip(1, 3, "AM", "WLK_LOC_WLK", 4.0),
    ]);
    // Plan loading has no skimmer, walk, or drive argument and cannot reroute.
    for scale in [0.0, 1.0, 0.317, 17.0] {
        let changed: Vec<_> = trips
            .iter()
            .cloned()
            .map(|mut r| {
                r.trips *= scale;
                r
            })
            .collect();
        let direct = sk
            .assign_with_drive_legs(&z, &walk, Some(&drive), &changed)
            .1;
        assert!(!direct.is_empty());
        assert_eq!(plan.load(&changed), direct, "scale {scale}");
        assert_eq!(
            prepared.load(&changed),
            direct,
            "separate preparation, scale {scale}"
        );
    }
    assert!(plan.load(&[]).is_empty());
    opts.threads = 4;
    let parallel = TransitSkimmer::new(&feeds, &z, opts).unwrap();
    let valid = [
        trip(9, 3, "AM", "DRV_LOC_WLK", 1.0 / 3.0),
        trip(3, 9, "MD", "WLK_LOC_DRV", 0.17),
    ];
    assert_eq!(
        parallel
            .assign_with_drive_legs(&z, &walk, Some(&drive), &valid)
            .1,
        plan.load(&valid)
    );
    assert_eq!(
        parallel
            .skim_with_drive_plan(&z, &walk, &drive)
            .1
            .load(&valid),
        plan.load(&valid)
    );
}

#[test]
fn drive_minutes_choose_multiple_lots_and_reject_sparse_or_missing_paths() {
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    for (i, s) in ["A", "B", "D", "X", "Y"].iter().enumerate() {
        b.stop(s, LAT, lon(i));
    }
    // Two independent direct routes reach the same destination. Their best
    // departure alternates between lots, so nearest-lot-only recovery fails.
    b.trip("A-D", 3, "WK", "a", &[("A", "06:10:00"), ("D", "06:20:00")]);
    b.trip("B-D", 3, "WK", "b", &[("B", "06:20:00"), ("D", "06:30:00")]);
    b.trip(
        "late",
        3,
        "WK",
        "c",
        &[("X", "19:05:00"), ("Y", "19:15:00")],
    );
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = vec![
        Zone {
            id: 10,
            lon: lon(0),
            lat: LAT,
        },
        Zone {
            id: 20,
            lon: lon(1),
            lat: LAT,
        },
        Zone {
            id: 30,
            lon: lon(2),
            lat: LAT,
        },
        Zone {
            id: 40,
            lon: lon(3),
            lat: LAT,
        },
        Zone {
            id: 50,
            lon: lon(4),
            lat: LAT,
        },
        Zone {
            id: 90,
            lon: -73.2,
            lat: LAT,
        },
    ];
    let mut opts = SkimOptions::new(conv());
    opts.periods = vec![
        tm_transit::Period {
            label: "AM".into(),
            start: 6 * 3600,
            end: 6 * 3600 + 20 * 60,
        },
        tm_transit::Period {
            label: "EV".into(),
            start: 19 * 3600,
            end: 24 * 3600,
        },
    ];
    let sk = TransitSkimmer::new(&feeds, &z, opts).unwrap();
    let walk = sk.straight_line_walk(&z);
    let mut times = vec![f64::INFINITY; z.len() * z.len()];
    let mut miles = vec![f64::INFINITY; times.len()];
    for (dest, time, dist) in [(0, 1.0, 2.0), (1, 2.0, 3.0), (3, 1.0, 2.0)] {
        times[5 * z.len() + dest] = time;
        miles[5 * z.len() + dest] = dist;
    }
    let lots: Vec<_> = [0, 1, 3]
        .into_iter()
        .map(|i| ParkRideLot {
            id: format!("L{i}"),
            name: String::new(),
            lon: lon(i),
            lat: LAT,
            capacity: None,
            source: "test".into(),
        })
        .collect();
    let drive = sk.drive_access(
        &z,
        &lots,
        RoadSkim {
            time_min: &times,
            distance_mi: &miles,
            label: "test",
        },
        &DriveParams {
            lots_per_kind: 3,
            stations: false,
            ..DriveParams::default()
        },
    );
    let trips = [
        trip(90, 30, "AM", "DRV_LOC_WLK", 19.0),
        trip(90, 50, "EV", "DRV_LOC_WLK", 11.0), // four of 300 minutes, unavailable
        trip(90, 10, "AM", "DRV_LOC_WLK", 13.0), // service exists, no path to A
    ];
    let (loads, legs) = sk.assign_with_drive_legs(&z, &walk, Some(&drive), &trips);
    close(loads.linked_trips, 19.0, "only the served OD loads");
    assert_eq!(legs.len(), 18); // B's 2-minute drive leaves 18 departures with service
    let a: Vec<_> = legs.iter().filter(|l| l.lot_id == "L0").collect();
    let b: Vec<_> = legs.iter().filter(|l| l.lot_id == "L1").collect();
    assert_eq!((a.len(), b.len()), (9, 9));
    for l in a {
        assert_eq!(
            (l.destination, l.drive_seconds, l.drive_miles),
            (10, 60, 2.0)
        );
    }
    for l in b {
        assert_eq!(
            (l.destination, l.drive_seconds, l.drive_miles),
            (20, 120, 3.0)
        );
    }
    assert!(
        legs.iter()
            .all(|l| l.trips == 19.0 / 18.0 && l.transit_destination == 30)
    );
    close(
        legs.iter().map(|l| l.trips).sum(),
        19.0,
        "both lots conserve demand",
    );
    close(
        loads.unloaded.iter().map(|r| r.trips).sum(),
        24.0,
        "sparse and no-path rows unloaded",
    );
    let (skims, plan) = sk.skim_with_drive_plan(&z, &walk, &drive);
    assert_eq!(skims, sk.skim_with(&z, &walk, Some(&drive)));
    assert_eq!(plan.load(&trips), legs);
    // Road inputs changed: rebuilding changes the selected lots. The old plan
    // remains an explicit snapshot, so its reuse boundary is observable.
    times[5 * z.len()] = f64::INFINITY;
    let changed = sk.drive_access(
        &z,
        &lots,
        RoadSkim {
            time_min: &times,
            distance_mi: &miles,
            label: "changed",
        },
        &DriveParams {
            lots_per_kind: 3,
            stations: false,
            ..DriveParams::default()
        },
    );
    let rebuilt = sk.prepare_drive_legs(&z, &walk, &changed).load(&trips);
    assert!(!rebuilt.is_empty());
    assert!(rebuilt.iter().all(|l| l.lot_id == "L1"));
    assert_ne!(rebuilt, legs);
    assert_eq!(plan.load(&trips), legs);
    assert_eq!(
        rebuilt,
        sk.assign_with_drive_legs(&z, &walk, Some(&changed), &trips)
            .1
    );
}

#[test]
fn drive_plan_preserves_a_premium_skims_lower_class_minutes() {
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("A", LAT, lon(0));
    b.stop("D", LAT, lon(2));
    b.stop("X", LAT, lon(4));
    for (id, depart, arrive) in [
        ("b1", "06:05:00", "06:15:00"),
        ("b2", "06:15:00", "06:25:00"),
        ("b3", "06:25:00", "06:35:00"),
    ] {
        b.trip("BUS", 3, "WK", id, &[("A", depart), ("D", arrive)]);
    }
    // Rail makes A a premium lot but never reaches D. The COM skim for
    // home to D holds the lower-class bus path.
    b.trip(
        "RAIL",
        2,
        "WK",
        "r",
        &[("A", "06:10:00"), ("X", "06:30:00")],
    );
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let z = vec![
        Zone {
            id: 10,
            lon: lon(0),
            lat: LAT,
        },
        Zone {
            id: 30,
            lon: lon(2),
            lat: LAT,
        },
        Zone {
            id: 90,
            lon: -73.2,
            lat: LAT,
        },
    ];
    let mut opts = SkimOptions::new(conv());
    opts.periods = vec![tm_transit::Period {
        label: "AM".into(),
        start: 6 * 3600,
        end: 6 * 3600 + 20 * 60,
    }];
    let sk = TransitSkimmer::new(&feeds, &z, opts).unwrap();
    let walk = sk.straight_line_walk(&z);
    let mut time = vec![f64::INFINITY; 9];
    let mut miles = time.clone();
    time[6] = 1.0;
    miles[6] = 2.0;
    let dr = sk.drive_access(
        &z,
        &[],
        RoadSkim {
            time_min: &time,
            distance_mi: &miles,
            label: "test",
        },
        &DriveParams::default(),
    );
    let trips = [trip(90, 30, "AM", "DRV_COM_WLK", 0.17)];
    let (skims, plan) = sk.skim_with_drive_plan(&z, &walk, &dr);
    assert_eq!(skims, sk.skim_with(&z, &walk, Some(&dr)));
    assert_eq!(skims.matrix("DRV_COM_WLK_KEYIVT__AM").unwrap()[7], 0.0);
    assert_eq!(skims.matrix("DRV_COM_WLK_TOTIVT__AM").unwrap()[7], 1000.0);
    let records = sk.recorded_paths(&z, &walk, Some(&dr), &trips);
    assert_eq!(records.len(), 20);
    assert!(records.iter().all(|r| r.variant == 1));
    let (loads, legs) = sk.assign_with_drive_legs(&z, &walk, Some(&dr), &trips);
    assert_eq!(legs.len(), records.len());
    assert_eq!(plan.load(&trips), legs);
    assert!(
        legs.iter().all(
            |l| (l.origin, l.destination, l.drive_seconds, l.drive_miles) == (90, 10, 60, 2.0)
        )
    );
    close(
        legs.iter().map(|l| l.trips).sum(),
        0.17,
        "held lower-class drive load",
    );
    close(loads.boardings, 0.17, "held lower-class transit load");
}

//! The plan's test for transit skims: stop-to-stop arrival times from the
//! RAPTOR engine equal a brute-force timetable search, on constructed feeds.
//! The real-feed version is in `live_chittenden_transit.rs`.

use tm_data::gtfs::{GtfsDate, GtfsFeed, format_gtfs_time};
use tm_transit::FeedInput;
use tm_transit::classes::PathClass;
use tm_transit::fares::FareSystem;
use tm_transit::raptor::{Engine, PathMode, PathRule, RaptorParams, Source, UNREACHED, better};
use tm_transit::testfeed::{Lcg, random_feed};
use tm_transit::timetable::{Timetable, TimetableOptions};
use tm_transit::verify::brute_force_arrivals;
use tm_transit::walk::{WalkLinks, WalkParams};

const MODES: [PathMode; 6] = [
    PathMode::Class(PathClass::Loc),
    PathMode::Class(PathClass::Lrf),
    PathMode::Class(PathClass::Exp),
    PathMode::Class(PathClass::Hvy),
    PathMode::Class(PathClass::Com),
    PathMode::AnyTransit,
];

struct World {
    tt: Timetable,
    fares: FareSystem,
    walk: WalkLinks,
}

fn world(feed: &GtfsFeed) -> World {
    let feeds = [FeedInput { id: "t", feed }];
    let tt = Timetable::build(
        &feeds,
        GtfsDate(20261104),
        &TimetableOptions::window(3 * 3600, 27 * 3600, 4 * 3600),
    );
    let fares = FareSystem::build(&feeds, &tt, &[]);
    let pts: Vec<(f64, f64)> = tt.stops.iter().map(|s| (s.lon, s.lat)).collect();
    let walk = WalkLinks::straight_line(&[], &pts, &WalkParams::default());
    World { tt, fares, walk }
}

fn params() -> RaptorParams {
    RaptorParams {
        max_rides: 4,
        min_board_wait: 60,
        max_trip: 3 * 3600,
    }
}

/// Compares every (rides, copy, stop) arrival. Engine labels later than the
/// limit are treated as unreached (range RAPTOR keeps them as bounds).
fn compare(
    w: &World,
    eng: &Engine<'_>,
    rule: &PathRule,
    t: i32,
    sources: &[Source],
    what: &str,
) -> usize {
    let p = params();
    let brute = brute_force_arrivals(&w.tt, &w.walk.transfers, rule, &p, t, sources);
    let ns = w.tt.stops.len();
    let limit = t + p.max_trip;
    let mut n = 0;
    for k in 1..=p.max_rides {
        for f in 0..rule.flags() {
            for s in 0..ns {
                let mut got = eng.ride_label(k, f, s).arr;
                if got > limit {
                    got = UNREACHED;
                }
                let want = brute[k][f * ns + s];
                assert_eq!(
                    got,
                    want,
                    "{what}: mode {:?}, t {}, {k} rides, copy {f}, stop {}",
                    rule.mode,
                    format_gtfs_time(t as u32),
                    w.tt.stops[s].stop_id
                );
                n += 1;
            }
        }
    }
    n
}

#[test]
fn raptor_equals_brute_force_on_constructed_feeds() {
    let mut checked = 0usize;
    let mut reached = 0usize;
    let (mut labels_compared, mut range_better) = (0usize, 0usize);
    for seed in [1u64, 7, 42] {
        let feed = random_feed(seed);
        let w = world(&feed);
        assert!(
            w.tt.stats.overtaking_splits > 0,
            "the feed has an overtaking trip"
        );
        assert!(w.tt.stats.frequency_instances > 0);
        let ns = w.tt.stops.len() as u32;
        let mut rng = Lcg(seed ^ 0xABCD);
        for mode in MODES {
            let rule = PathRule::new(&w.tt, mode);
            let mut eng = Engine::new(&w.tt, &w.walk.transfers, &w.fares, &rule, params());
            let mut fresh = Engine::new(&w.tt, &w.walk.transfers, &w.fares, &rule, params());
            // Independent searches from random sources and times.
            for _ in 0..25 {
                let t = 4 * 3600 + rng.below(22 * 3600) as i32;
                let nsrc = 1 + rng.below(3) as usize;
                let sources: Vec<Source> = (0..nsrc)
                    .map(|_| {
                        let a = rng.below(600) as u32;
                        Source {
                            stop: rng.below(ns as u64) as u32,
                            time: t + a as i32,
                            access: a,
                        }
                    })
                    .collect();
                eng.reset();
                eng.run(t, &sources);
                checked += compare(&w, &eng, &rule, t, &sources, "single minute");
                reached += (0..ns as usize)
                    .filter(|&s| {
                        eng.ride_label(params().max_rides, rule.target_flag(), s)
                            .reached()
                    })
                    .count();
            }
            // Range RAPTOR: every minute from 08:59 back to 07:00, reusing
            // labels, equals an independent search at each minute.
            let src_stops: Vec<(u32, u32)> = (0..2)
                .map(|_| (rng.below(ns as u64) as u32, rng.below(400) as u32))
                .collect();
            eng.reset();
            let mut t = 9 * 3600 - 60;
            while t >= 7 * 3600 {
                let sources: Vec<Source> = src_stops
                    .iter()
                    .map(|&(s, a)| Source {
                        stop: s,
                        time: t + a as i32,
                        access: a,
                    })
                    .collect();
                eng.run(t, &sources);
                checked += compare(&w, &eng, &rule, t, &sources, "range");
                // The range search keeps paths found from later minutes, so
                // its label is never worse than a fresh search's under the
                // engine's order, and is sometimes better (for example a
                // later first ride with a shorter transfer wait).
                fresh.reset();
                fresh.run(t, &sources);
                let limit = t + params().max_trip;
                for k in 1..=params().max_rides {
                    for f in 0..rule.flags() {
                        for st in 0..ns as usize {
                            let (a, b) = (eng.ride_label(k, f, st), fresh.ride_label(k, f, st));
                            if a.arr > limit && !b.reached() {
                                continue;
                            }
                            assert!(!better(b, a), "fresh beats range at t {t} k {k} stop {st}");
                            if better(a, b) {
                                range_better += 1;
                            }
                            labels_compared += 1;
                        }
                    }
                }
                t -= 60;
            }
        }
    }
    println!(
        "range labels never worse than fresh-search labels: {labels_compared} compared, {range_better} strictly better"
    );
    println!("compared {checked} (rides, copy, stop) arrivals; {reached} target stops reached");
    assert!(
        reached > 1_000,
        "the comparison must reach many stops, reached {reached}"
    );
}

#[test]
fn labels_add_up_and_class_paths_ride_their_own_mode() {
    let feed = random_feed(42);
    let w = world(&feed);
    let ns = w.tt.stops.len();
    for mode in MODES {
        let rule = PathRule::new(&w.tt, mode);
        let mut eng = Engine::new(&w.tt, &w.walk.transfers, &w.fares, &rule, params());
        let mut t = 10 * 3600;
        let mut n = 0;
        while t >= 6 * 3600 {
            let sources: Vec<Source> = (0..ns as u32)
                .step_by(4)
                .map(|s| Source {
                    stop: s,
                    time: t + 120,
                    access: 120,
                })
                .collect();
            eng.run(t, &sources);
            for k in 1..=params().max_rides {
                for f in 0..rule.flags() {
                    for s in 0..ns {
                        let l = eng.ride_label(k, f, s);
                        if !l.reached() {
                            continue;
                        }
                        n += 1;
                        // Arrival = first boarding + ride + transfer wait + transfer walk.
                        assert_eq!(l.arr, l.first_board + (l.ivt + l.xwait + l.waux) as i32);
                        assert!(l.first_board >= t + l.access as i32 + 60, "boarding wait");
                        assert!((1..=k as u8).contains(&l.boards));
                        assert!(l.key_ivt <= l.ivt && l.ferry_ivt <= l.ivt);
                        if rule.need_key && f == 1 {
                            assert!(l.key_ivt > 0, "{:?} path without its own mode", mode);
                        }
                        if rule.need_key && f == 0 {
                            assert_eq!(l.key_ivt, 0);
                        }
                    }
                }
            }
            t -= 300;
        }
        assert!(n > 0, "{mode:?}");
    }
}

#[test]
fn breaking_the_engine_is_caught() {
    // A search with one fewer ride must differ from the brute force with
    // the full count somewhere, or the comparison could not fail.
    let feed = random_feed(7);
    let w = world(&feed);
    let rule = PathRule::new(&w.tt, PathMode::AnyTransit);
    let mut short = params();
    short.max_rides = 1;
    let mut eng = Engine::new(&w.tt, &w.walk.transfers, &w.fares, &rule, short);
    let t = 8 * 3600;
    let sources = [Source {
        stop: 0,
        time: t,
        access: 0,
    }];
    eng.run(t, &sources);
    let brute = brute_force_arrivals(&w.tt, &w.walk.transfers, &rule, &params(), t, &sources);
    let ns = w.tt.stops.len();
    let differs = (0..ns).any(|s| brute[4][s] != eng.ride_label(1, 0, s).arr);
    assert!(differs);
}

#[test]
fn boarding_the_same_trip_later_wins_when_it_rides_more() {
    // From O, route R1 reaches U at 07:35 after 5 minutes on board and route
    // R2 reaches D at 07:40 after 20 minutes. Bus R3 passes U at 08:00, D at
    // 08:05, and E at 08:15. Both ways reach E at 08:15 with two rides; via
    // D the rider has 30 minutes on board, via U only 20.
    let mut b = tm_transit::testfeed::FeedBuilder::new();
    b.calendar("ALL", [true; 7], 20261101, 20261130);
    b.stop("O", 44.40, -73.0);
    b.stop("U", 44.45, -73.0);
    b.stop("D", 44.50, -73.0);
    b.stop("E", 44.55, -73.0);
    b.trip(
        "R1",
        3,
        "ALL",
        "T1",
        &[("O", "07:30:00"), ("U", "07:35:00")],
    );
    b.trip(
        "R2",
        3,
        "ALL",
        "T2",
        &[("O", "07:20:00"), ("D", "07:40:00")],
    );
    b.trip(
        "R3",
        3,
        "ALL",
        "T3",
        &[("U", "08:00:00"), ("D", "08:05:00"), ("E", "08:15:00")],
    );
    let feed = b.build();
    let w = world(&feed);
    let rule = PathRule::new(&w.tt, PathMode::AnyTransit);
    let mut eng = Engine::new(&w.tt, &w.walk.transfers, &w.fares, &rule, params());
    let sid = |id: &str| w.tt.stops.iter().position(|s| s.stop_id == id).unwrap();
    let t = 7 * 3600;
    eng.run(
        t,
        &[Source {
            stop: sid("O") as u32,
            time: t,
            access: 0,
        }],
    );
    let l = eng.ride_label(2, 0, sid("E"));
    assert_eq!(l.arr, 8 * 3600 + 900);
    assert_eq!(
        l.ivt,
        30 * 60,
        "boarded R3 at D after the longer first ride"
    );
    assert_eq!(l.xwait, 25 * 60);
}

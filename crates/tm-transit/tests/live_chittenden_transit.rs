//! Live test: transit skims for Chittenden County, Vermont (state 50,
//! county 007), from the GTFS feeds and TIGER/Line block groups already in
//! the data cache. It makes no network requests (offline mode).
//!
//! Run with:
//! `cargo test -p tm-transit --test live_chittenden_transit -- --ignored --nocapture`
//!
//! The cache is filled by the tm-data live tests
//! (`cargo test -p tm-data -- --ignored`), under `<repo>/.cache/tm-data/main`.
//! Block-group internal points stand in for zone centroids.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_data::gtfs::{GtfsOptions, format_gtfs_time, parse_gtfs_time};
use tm_data::tiger::TigerLayer;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};
use tm_transit::classes::PathClass;
use tm_transit::raptor::{Engine, PathMode, PathRule, RaptorParams, Source};
use tm_transit::testfeed::Lcg;
use tm_transit::verify::brute_force_arrivals;
use tm_transit::{FareConversion, FeedInput, SkimOptions, TransitSkimmer, Zone};

fn cache_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join(".cache")
        .join("tm-data")
        .join("main")
}

/// FNV-1a, 64 bits, over the bits of every value: equal fingerprints mean
/// the matrices are the same bit for bit.
fn fingerprint(matrices: &[(String, Vec<f64>)]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for (name, m) in matrices {
        name.bytes().for_each(&mut eat);
        for v in m {
            v.to_bits().to_le_bytes().into_iter().for_each(&mut eat);
        }
    }
    h
}

/// The stop_times rows of one trip, read with a plain split from the zip:
/// (stop_id, arrival, departure).
fn raw_stop_times(zip_path: &Path, trip_id: &str) -> Vec<(String, Option<u32>, Option<u32>)> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(zip_path).unwrap()).unwrap();
    let mut text = String::new();
    z.by_name("stop_times.txt")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    let mut lines = text.lines();
    let header: Vec<&str> = lines
        .next()
        .unwrap()
        .trim_start_matches('\u{feff}')
        .split(',')
        .collect();
    let col = |n: &str| header.iter().position(|h| *h == n).unwrap();
    let (ct, ca, cd, cs, cq) = (
        col("trip_id"),
        col("arrival_time"),
        col("departure_time"),
        col("stop_id"),
        col("stop_sequence"),
    );
    let mut rows: Vec<(u32, String, Option<u32>, Option<u32>)> = lines
        .map(|l| l.split(',').collect::<Vec<_>>())
        .filter(|f| f.get(ct) == Some(&trip_id))
        .map(|f| {
            (
                f[cq].parse().unwrap(),
                f[cs].to_string(),
                parse_gtfs_time(f[ca]),
                parse_gtfs_time(f[cd]),
            )
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    rows.into_iter().map(|r| (r.1, r.2, r.3)).collect()
}

#[test]
#[ignore = "live: reads the Chittenden County GTFS feeds and TIGER block groups from the data cache"]
fn chittenden_transit_skims_live() {
    let region = Region::new(
        "Chittenden County, Vermont",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap();
    let mut opts = SessionOptions::new(cache_root());
    opts.mode = NetworkMode::Offline;
    let mut s = DataSession::new(opts).unwrap();
    let t0 = Instant::now();
    // The feed check uses the date the cached feeds were retrieved, not
    // today's date, so the test gives the same answer on any day.
    let transit = s
        .transit_feeds(
            &region,
            &GtfsOptions {
                today: Some(tm_data::gtfs::GtfsDate(20261115)),
                ..GtfsOptions::default()
            },
        )
        .unwrap();
    let bgs = s
        .tiger_boundaries(TigerLayer::BlockGroup, &region, YearChoice::Latest)
        .unwrap();
    println!(
        "== data read from the cache in {:.1} s",
        t0.elapsed().as_secs_f64()
    );
    let zones: Vec<Zone> = bgs
        .features
        .iter()
        .filter(|f| f.geoid.starts_with("50007"))
        .map(|f| Zone {
            id: f.geoid.parse().unwrap(),
            lon: f.internal_point.lon,
            lat: f.internal_point.lat,
        })
        .collect();
    println!(
        "   {} TIGER {} block groups in the county",
        zones.len(),
        bgs.year
    );
    let feeds: Vec<FeedInput<'_>> = transit
        .feeds
        .iter()
        .map(|f| FeedInput {
            id: f.entry.id.as_str(),
            feed: &f.feed,
        })
        .collect();
    for f in &transit.feeds {
        println!(
            "   feed {} {}: {} routes, {} trips, fares: {} fare_attributes rows, {} fare_rules rows",
            f.entry.id,
            f.entry.provider,
            f.feed.routes.len(),
            f.feed.trips.len(),
            f.feed.fare_attributes.len(),
            f.feed.fare_rules.len()
        );
    }

    let mut o = SkimOptions::new(FareConversion {
        to_2000_dollars: 0.5,
        source: "test placeholder [VERIFY: CPI-U ratio of 2000 to the feeds' fare year, from BLS]"
            .into(),
    });
    o.threads = 0;
    // The date the cached feeds were retrieved.
    o.reference_date = Some(tm_data::gtfs::GtfsDate(20261115));
    let t1 = Instant::now();
    let sk = TransitSkimmer::new(&feeds, &zones, o.clone()).unwrap();
    let walk = sk.straight_line_walk(&zones);
    let t_build = t1.elapsed().as_secs_f64();
    let t2 = Instant::now();
    let out = sk.skim(&zones, &walk);
    let o_periods = o.periods.clone();
    let o_pen = o.transfer_penalty as i64;
    let t_skim = t2.elapsed().as_secs_f64();
    println!(
        "== timetable and walk table in {t_build:.2} s; skims ({} zones, {} stops, {} patterns) in {t_skim:.2} s",
        zones.len(),
        sk.timetable.stops.len(),
        sk.timetable.patterns.len()
    );
    println!("== service day: {}", out.service_day.reason);
    println!(
        "   trips by feed on that day: {:?}",
        out.service_day.trips_by_feed
    );
    println!(
        "== zones with a stop within walking distance: {} of {}",
        out.zones_with_access,
        zones.len()
    );
    println!(
        "== zone pairs with a path (of {} pairs), by period and class:",
        zones.len() * (zones.len() - 1)
    );
    for m in ["LOC", "LRF", "EXP", "HVY", "COM", "TRN"] {
        let row: Vec<String> = out
            .summaries
            .iter()
            .filter(|x| x.mode == m)
            .map(|x| {
                format!(
                    "{} {:>5} ({:>4.1}%, minutes served {:>3.0}%, fare unknown {:>3.0}%, lower-class {}, too sparse {})",
                    x.period,
                    x.pairs_with_path,
                    100.0 * x.pairs_with_path as f64 / x.pairs as f64,
                    100.0 * x.mean_served_share,
                    100.0 * x.unknown_fare_share,
                    x.pairs_lower_class,
                    x.pairs_too_sparse
                )
            })
            .collect();
        println!("   {m}: {}", row.join(" | "));
    }
    println!("== notices:");
    for n in &out.notices {
        println!("   [{:?} {}] {}", n.severity, n.topic, n.message);
        if let Some(src) = &n.source {
            println!("       source: {src}");
        }
    }
    println!(
        "== fingerprint of the {} matrices: {:016x}; of the {} served-share tables: {:016x}",
        out.matrices.len(),
        fingerprint(&out.matrices),
        out.served_share.len(),
        fingerprint(&out.served_share)
    );
    let loc_am = out
        .summaries
        .iter()
        .find(|x| x.mode == "LOC" && x.period == "AM")
        .unwrap();
    assert!(
        out.zones_with_access > zones.len() / 3,
        "most of the county's people live near a bus"
    );
    assert!(loc_am.pairs_with_path > 1_000, "{loc_am:?}");

    // ------------------------------------------------ RAPTOR vs brute force
    let tt = &sk.timetable;
    let p = RaptorParams::default();
    let ns = tt.stops.len();
    let mut rng = Lcg(2026);
    let mut compared = 0usize;
    let mut reached = 0usize;
    let t3 = Instant::now();
    for mode in [
        PathMode::Class(PathClass::Loc),
        PathMode::Class(PathClass::Lrf),
        PathMode::Class(PathClass::Exp),
        PathMode::Class(PathClass::Com),
        PathMode::AnyTransit,
    ] {
        let rule = PathRule::new(tt, mode);
        let mut eng = Engine::new(tt, &walk.transfers, &sk.fares, &rule, p);
        for _ in 0..12 {
            let t = 5 * 3600 + rng.below(18 * 3600) as i32;
            let sources: Vec<Source> = (0..2)
                .map(|_| Source {
                    stop: rng.below(ns as u64) as u32,
                    time: t + 120,
                    access: 120,
                })
                .collect();
            eng.reset();
            eng.run(t, &sources);
            let br = brute_force_arrivals(tt, &walk.transfers, &rule, &p, t, &sources);
            for k in 1..=p.max_rides {
                for f in 0..rule.flags() {
                    for st in 0..ns {
                        let got = eng.ride_label(k, f, st).arr;
                        assert_eq!(
                            got,
                            br[k][f * ns + st],
                            "{mode:?} t {t} k {k} f {f} stop {}",
                            tt.stops[st].stop_id
                        );
                        compared += 1;
                        if got != i32::MAX && k == p.max_rides && f == rule.target_flag() {
                            reached += 1;
                        }
                    }
                }
            }
        }
    }
    println!(
        "== RAPTOR equals the brute-force search on the real timetable: {compared} (rides, copy, stop) arrivals from 60 searches, {reached} stops reached, {:.1} s",
        t3.elapsed().as_secs_f64()
    );
    assert!(reached > 500);

    // -------------------------------------------------------- itineraries
    let n = zones.len();
    let ivt = out.matrix("WLK_LOC_WLK_TOTIVT__AM").unwrap();
    let boards = out.matrix("WLK_LOC_WLK_BOARDS__AM").unwrap();
    let am = out.served("WLK_LOC_WLK_SERVED__AM").unwrap();
    let md = out.served("WLK_TRN_WLK_SERVED__MD").unwrap();
    // A pair with a path in some midday minutes but fewer than half: it
    // must be unavailable, not a short wait.
    if let Some(sparse) = (0..n * n)
        .filter(|&c| md[c] > 0.0 && md[c] < o.min_served_share)
        .min_by(|&a, &b| md[a].total_cmp(&md[b]).then(a.cmp(&b)))
    {
        for f in ["IVT", "IWAIT", "XWAIT", "WACC", "WAUX", "WEGR"] {
            assert_eq!(
                out.matrix(&format!("WLK_TRN_WLK_{f}__MD")).unwrap()[sparse],
                0.0
            );
        }
        println!(
            "   CHECK a pair with a path in {:.1}% of midday minutes has no midday skim",
            100.0 * md[sparse]
        );
    }
    // A frequent one-ride pair with the longest ride, and a pair that
    // usually needs a transfer.
    let one = (0..n * n)
        .filter(|&c| boards[c] == 1.0 && am[c] >= 0.9)
        .max_by(|&a, &b| ivt[a].total_cmp(&ivt[b]).then(b.cmp(&a)))
        .unwrap();
    let two = (0..n * n)
        .filter(|&c| boards[c] >= 1.9 && am[c] >= 0.5)
        .min_by(|&a, &b| ivt[a].total_cmp(&ivt[b]).then(a.cmp(&b)))
        .unwrap();
    let mut all_minutes: Vec<(i32, bool)> = Vec::new();
    for pr in &o_periods {
        let mut t = pr.start;
        while t < pr.end {
            all_minutes.push((t, pr.label == "AM"));
            t += 60;
        }
    }
    all_minutes.sort_by(|a, b| b.cmp(a));
    for (cell, mode, from) in [
        (one, PathMode::Class(PathClass::Loc), 7 * 3600 + 30 * 60),
        (two, PathMode::Class(PathClass::Loc), 8 * 3600),
    ] {
        let (o, d) = (cell / n, cell % n);
        // Fresh single-minute searches, latest minute first, with the rider
        // keeping the better of the best path from each minute and the path
        // chosen for the minute after, give the skim's mean door-to-door
        // time for the generic path.
        let rule = PathRule::new(tt, PathMode::AnyTransit);
        let mut eng = Engine::new(tt, &walk.transfers, &sk.fares, &rule, p);
        let (mut sum, mut cnt) = (0.0f64, 0.0f64);
        let mut carried: Option<(i64, i64)> = None;
        for &(t, in_am) in &all_minutes {
            let sources: Vec<Source> = walk.access[o]
                .iter()
                .map(|l| Source {
                    stop: l.stop,
                    time: t + l.seconds as i32,
                    access: l.seconds,
                })
                .collect();
            eng.reset();
            eng.run(t, &sources);
            let mut best: Option<(i64, i64)> = None;
            for k in 1..=p.max_rides {
                for e in &walk.egress[d] {
                    let l = eng.ride_label(k, 0, e.stop as usize);
                    if !l.reached() {
                        continue;
                    }
                    let arrive = l.arr as i64 + e.seconds as i64;
                    if arrive - t as i64 > p.max_trip as i64 {
                        continue;
                    }
                    let cost = arrive + o_pen * (l.boards as i64 - 1);
                    if best.is_none_or(|b| cost < b.0) {
                        best = Some((cost, arrive));
                    }
                }
            }
            if let Some(b) = best
                && carried.is_none_or(|c| b.0 < c.0)
            {
                carried = Some(b);
            }
            if let (true, Some((_, arrive))) = (in_am, carried) {
                sum += (arrive - t as i64) as f64;
                cnt += 1.0;
            }
        }
        let m = |f: &str| out.matrix(&format!("WLK_TRN_WLK_{f}__AM")).unwrap()[cell];
        let skim_total =
            (m("WACC") + m("IWAIT") + m("IVT") + m("XWAIT") + m("WAUX") + m("WEGR")) / 100.0;
        println!(
            "   CHECK AM generic path: mean door-to-door time over {cnt} departure minutes of fresh single-minute searches {:.6} min; skim {skim_total:.6} min",
            sum / cnt / 60.0
        );
        assert!((sum / cnt / 60.0 - skim_total).abs() < 1e-9);
        // The first departure minute from `from` with a path.
        let depart = (0..300)
            .map(|i| from + i * 60)
            .find(|&t| sk.itinerary(&zones, &walk, o, d, mode, t).is_some())
            .expect("a served minute");
        let it = sk.itinerary(&zones, &walk, o, d, mode, depart).unwrap();
        println!(
            "== itinerary {} from block group {} to {} leaving {} (AM LOC share served {:.2}; skim AM LOC TOTIVT {:.0}, BOARDS {:.2}):",
            mode.code(),
            zones[o].id,
            zones[d].id,
            format_gtfs_time(depart as u32),
            am[cell],
            ivt[cell],
            boards[cell]
        );
        for l in &it.legs {
            println!("   {l}");
        }
        println!(
            "   arrive {}; total {:.1} min = access {:.1} + initial wait {:.1} + in vehicle {:.1} + transfer wait {:.1} + transfer walk {:.1} + egress {:.1}; {} boardings; fare {:?}",
            it.arrive,
            it.total_min,
            it.access_min,
            it.initial_wait_min,
            it.in_vehicle_min,
            it.transfer_wait_min,
            it.transfer_walk_min,
            it.egress_min,
            it.boardings,
            it.fare_usd
        );
        let sum = it.access_min
            + it.initial_wait_min
            + it.in_vehicle_min
            + it.transfer_wait_min
            + it.transfer_walk_min
            + it.egress_min;
        assert!((sum - it.total_min).abs() < 1e-9);
        // Every ride's departure and arrival must be in stop_times.txt,
        // read independently: the departure in the trip boarded, and the
        // arrival in the trip the rider is on at the end (the same trip
        // unless the rider stays seated onto the next one).
        for l in it.legs.iter().filter(|l| l.starts_with("ride ")) {
            let inside = l.split("(trip ").nth(1).unwrap().split(')').next().unwrap();
            let first = inside.split(',').next().unwrap();
            let last = inside.rsplit("as trip ").next().unwrap();
            let feed = transit
                .feeds
                .iter()
                .find(|f| l.starts_with(&format!("ride {} ", f.entry.id)))
                .unwrap();
            let zip = cache_root().join(&feed.cache_path);
            // The leg's two times are its only HH:MM:SS tokens.
            let times: Vec<u32> = l.split_whitespace().filter_map(parse_gtfs_time).collect();
            let (dep, arr) = (times[0], times[1]);
            let has_dep = raw_stop_times(&zip, first)
                .iter()
                .any(|r| r.2 == Some(dep) || (r.2.is_none() && r.1 == Some(dep)));
            let has_arr = raw_stop_times(&zip, last)
                .iter()
                .any(|r| r.1 == Some(arr) || (r.1.is_none() && r.2 == Some(arr)));
            println!(
                "   CHECK trip {inside}: departure {} found: {has_dep}; arrival {} found: {has_arr}",
                format_gtfs_time(dep),
                format_gtfs_time(arr)
            );
            assert!(has_dep && has_arr, "{l}");
        }
    }
}

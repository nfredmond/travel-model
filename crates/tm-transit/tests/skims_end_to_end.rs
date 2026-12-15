//! Skims on constructed feeds, with expected values worked out by hand:
//! names, units, initial wait, sparse service, premium classes and their
//! lower-class paths, walking charged, blocks, clocks, thread independence,
//! and the skim averages against a brute-force search at every departure
//! minute.

use std::collections::BTreeSet;

use tm_data::gtfs::{GtfsFeed, format_gtfs_time};
use tm_transit::raptor::{PathMode, PathRule, Source, UNREACHED};
use tm_transit::skims::nearest_stop_seconds;
use tm_transit::testfeed::{FeedBuilder, random_feed};
use tm_transit::verify::brute_force_arrivals;
use tm_transit::{
    FareConversion, FeedInput, PathClass, Severity, SkimOptions, TransitSkimmer, TransitSkims,
    Zone, mtc_tm1_periods, skim_names, tm1_clock_periods,
};

const WK: [bool; 7] = [true, true, true, true, true, false, false];

fn conv() -> FareConversion {
    FareConversion {
        to_2000_dollars: 0.5,
        source: "test value".into(),
    }
}

fn idx(sk: &TransitSkims, o: i64, d: i64) -> usize {
    let n = sk.zone_ids.len();
    let oi = sk.zone_ids.iter().position(|&z| z == o).unwrap();
    let di = sk.zone_ids.iter().position(|&z| z == d).unwrap();
    oi * n + di
}

fn get(sk: &TransitSkims, name: &str, o: i64, d: i64) -> f64 {
    sk.matrix(name).unwrap_or_else(|| panic!("no {name}"))[idx(sk, o, d)]
}

fn served(sk: &TransitSkims, name: &str, o: i64, d: i64) -> f64 {
    sk.served(name).unwrap_or_else(|| panic!("no {name}"))[idx(sk, o, d)]
}

fn close(got: f64, want: f64, what: &str) {
    assert!((got - want).abs() < 1e-6, "{what}: {got} vs {want}");
}

fn skims(feed: &GtfsFeed, zones: &[Zone], opts: SkimOptions) -> TransitSkims {
    let feeds = [FeedInput { id: "t", feed }];
    let sk = TransitSkimmer::new(&feeds, zones, opts).unwrap();
    let walk = sk.straight_line_walk(zones);
    sk.skim(zones, &walk)
}

fn notices(sk: &TransitSkims) -> String {
    sk.notices
        .iter()
        .map(|n| format!("[{:?} {}] {}", n.severity, n.topic, n.message))
        .collect::<Vec<_>>()
        .join("\n")
}

fn zone(id: i64, lon: f64, lat: f64) -> Zone {
    Zone { id, lon, lat }
}

#[test]
fn names_match_the_example_skims_and_periods_match_network_los() {
    let frame = tm_parity::parquet::read("prototype_mtc/inputs/skims.parquet");
    let want: BTreeSet<String> = frame
        .names
        .iter()
        .filter(|n| n.starts_with("WLK_") || n.starts_with("DRV_"))
        .cloned()
        .collect();
    let acc = vec!["AM".to_string(), "MD".to_string(), "PM".to_string()];
    let got_v = skim_names(&mtc_tm1_periods(), &acc);
    let got: BTreeSet<String> = got_v.iter().cloned().collect();
    assert_eq!(got_v.len(), got.len(), "no duplicate names");
    assert_eq!(got.len(), 718);
    assert_eq!(got, want);

    // The periods are network_los.yaml's hour breaks, h meaning h:00-h:59.
    let configs =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1/configs");
    let yaml = std::fs::read_to_string(configs.join("network_los.yaml")).unwrap();
    assert!(yaml.contains("periods: [0, 3, 5, 9, 14, 18, 24]"));
    assert!(yaml.contains("labels: ['EA', 'EA', 'AM', 'MD', 'PM', 'EV']"));
    let hours = |p: Vec<tm_transit::Period>| -> Vec<(String, i32, i32)> {
        p.iter()
            .map(|x| (x.label.clone(), x.start / 3600, x.end / 3600))
            .collect()
    };
    // TM1 by the clock: EA 03:00-05:59, AM 06:00-09:59, MD 10:00-14:59,
    // PM 15:00-18:59, EV 19:00 to 02:59.
    assert_eq!(
        hours(tm1_clock_periods()),
        vec![
            ("EA".into(), 3, 6),
            ("AM".into(), 6, 10),
            ("MD".into(), 10, 15),
            ("PM".into(), 15, 19),
            ("EV".into(), 19, 27)
        ]
    );
    // The minutes averaged: the demand model schedules trips in hours 5
    // through 23 only, so EA is 05:00-05:59 and EV ends at midnight.
    let tdd = std::fs::read_to_string(configs.join("tour_departure_and_duration_alternatives.csv"))
        .unwrap();
    let starts: BTreeSet<i32> = tdd
        .lines()
        .skip(1)
        .filter_map(|l| l.split(',').next()?.trim().parse().ok())
        .collect();
    assert_eq!(
        (starts.first().copied(), starts.last().copied()),
        (Some(5), Some(23))
    );
    assert_eq!(
        hours(mtc_tm1_periods()),
        vec![
            ("EA".into(), 5, 6),
            ("AM".into(), 6, 10),
            ("MD".into(), 10, 15),
            ("PM".into(), 15, 19),
            ("EV".into(), 19, 24)
        ]
    );
}

/// Two zones 3.2 km apart, each at a stop; a 10-minute bus from A to B
/// leaving at each time in `deps` (seconds), $2.00 a ride.
fn ab_feed(deps: &[i32]) -> (GtfsFeed, Vec<Zone>) {
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("A", 44.5, -73.20);
    b.stop("B", 44.5, -73.16);
    for (i, &d) in deps.iter().enumerate() {
        let dep = format_gtfs_time(d as u32);
        let arr = format_gtfs_time((d + 600) as u32);
        b.trip(
            "BUS",
            3,
            "WK",
            &format!("T{i}"),
            &[("A", dep.as_str()), ("B", arr.as_str())],
        );
    }
    b.fare("F", 2.0, None, None);
    b.fare_rule("F", Some("BUS"), None, None, None);
    (
        b.build(),
        vec![zone(101, -73.20, 44.5), zone(102, -73.16, 44.5)],
    )
}

/// One bus an hour at five past, 05:05 to 22:05.
fn hourly() -> (GtfsFeed, Vec<Zone>) {
    ab_feed(&(5..23).map(|h| h * 3600 + 300).collect::<Vec<_>>())
}

#[test]
fn hourly_bus_waits_half_the_headway_in_model_units() {
    let (feed, zones) = hourly();
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    // A rider must reach the stop 60 s before the bus leaves, so the waits
    // over an hour of departure minutes are 60, 59, ..., 1 minutes: mean
    // 30.5 minutes.
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 101, 102),
        3_050.0,
        "AM IWAIT",
    );
    assert_eq!(
        get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 101, 102),
        1_000.0,
        "10 min x 100"
    );
    assert_eq!(get(&sk, "WLK_LOC_WLK_BOARDS__AM", 101, 102), 1.0);
    assert_eq!(get(&sk, "WLK_LOC_WLK_XWAIT__AM", 101, 102), 0.0);
    assert_eq!(get(&sk, "WLK_LOC_WLK_WAUX__AM", 101, 102), 0.0);
    close(
        get(&sk, "WLK_LOC_WLK_WAIT__AM", 101, 102),
        3_050.0,
        "AM WAIT",
    );
    assert_eq!(
        get(&sk, "WLK_LOC_WLK_FAR__AM", 101, 102),
        100.0,
        "$2.00 x 0.5 = 100 cents of 2000"
    );
    assert_eq!(
        get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 102, 101),
        0.0,
        "one-way service"
    );
    assert_eq!(
        get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 101, 101),
        0.0,
        "intrazonal"
    );
    assert_eq!(served(&sk, "WLK_LOC_WLK_SERVED__AM", 101, 102), 1.0);
    assert_eq!(get(&sk, "WLK_TRN_WLK_IVT__AM", 101, 102), 1_000.0);
    assert_eq!(
        get(&sk, "WLK_TRN_WLK_WACC__AM", 101, 102),
        0.0,
        "zone point at the stop"
    );
    assert_eq!(sk.zone_access_miles, vec![Some(0.0), Some(0.0)]);
    assert_eq!(sk.zones_with_access, 2);
    // Evening, 19:00 to 23:59: the last bus leaves 22:05, so the 185
    // minutes from 19:00 to 22:04 have a path and the 115 after it do not.
    // 185 of 300 is above one half, so the evening is available, and its
    // wait is the mean over the 185: 5..1, then three hours of 60..1.
    close(
        served(&sk, "WLK_LOC_WLK_SERVED__EV", 101, 102),
        185.0 / 300.0,
        "EV share",
    );
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__EV", 101, 102),
        (15.0 + 3.0 * 1_830.0) / 185.0 * 100.0,
        "EV IWAIT",
    );
    // Early, 05:00 to 05:59: the 05:05 bus for 05:00 to 05:04 (5..1), then
    // the 06:05 bus (60..6).
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__EA", 101, 102),
        (15.0 + (6..=60).sum::<i32>() as f64) / 60.0 * 100.0,
        "EA IWAIT",
    );
    let s = sk
        .summaries
        .iter()
        .find(|s| s.mode == "LOC" && s.period == "AM")
        .unwrap();
    assert_eq!((s.pairs_with_path, s.pairs), (1, 2));
    assert_eq!((s.pairs_too_sparse, s.pairs_lower_class), (0, 0));
    assert_eq!(s.unknown_fare_share, 0.0);
}

#[test]
fn a_bus_every_two_hours_waits_an_hour_and_every_minute_counts() {
    // Buses at 05:05, 07:05, ..., 21:05. A rider who has just missed one
    // waits two hours for the next, and that minute counts. AM waits:
    // 06:00-07:04 for the 07:05 bus (65..1 minutes), 07:05-09:04 for the
    // 09:05 (120..1), 09:05-09:59 for the 11:05 (120..66). Their sum is
    // 2,145 + 7,260 + 5,115 = 14,520 minutes over 240 departures: 60.5.
    let deps: Vec<i32> = (0..9).map(|i| 5 * 3600 + 300 + i * 7200).collect();
    let (feed, zones) = ab_feed(&deps);
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    assert_eq!(served(&sk, "WLK_LOC_WLK_SERVED__AM", 101, 102), 1.0);
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 101, 102),
        6_050.0,
        "AM IWAIT",
    );
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 101, 102), 1_000.0);
    // A bus every four hours (05:05, 09:05, 13:05, ...) waits two hours on
    // average at midday, twice the two-hour bus: 10:00-13:04 for the 13:05
    // (185..1), 13:05-14:59 for the 17:05 (240..126).
    let deps: Vec<i32> = (0..5).map(|i| 5 * 3600 + 300 + i * 14_400).collect();
    let (feed, zones) = ab_feed(&deps);
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    let sum = (1..=185).sum::<i32>() + (126..=240).sum::<i32>();
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__MD", 101, 102),
        sum as f64 / 300.0 * 100.0,
        "MD IWAIT",
    );
    assert_eq!(served(&sk, "WLK_LOC_WLK_SERVED__MD", 101, 102), 1.0);
}

#[test]
fn service_in_fewer_than_half_the_minutes_is_unavailable() {
    // Hourly bus whose last trip leaves at 19:05: 5 of the evening's 300
    // departure minutes have a path. The evening must not look like a
    // 3-minute wait.
    let (feed, zones) = ab_feed(&(6..=19).map(|h| h * 3600 + 300).collect::<Vec<_>>());
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    close(
        served(&sk, "WLK_LOC_WLK_SERVED__EV", 101, 102),
        5.0 / 300.0,
        "EV share",
    );
    for f in ["TOTIVT", "IWAIT", "XWAIT", "WAIT", "WAUX", "BOARDS", "FAR"] {
        assert_eq!(
            get(&sk, &format!("WLK_LOC_WLK_{f}__EV"), 101, 102),
            0.0,
            "{f}"
        );
    }
    assert!(get(&sk, "WLK_LOC_WLK_TOTIVT__PM", 101, 102) > 0.0);
    let ev = sk
        .summaries
        .iter()
        .find(|s| s.mode == "LOC" && s.period == "EV")
        .unwrap();
    assert_eq!((ev.pairs_with_path, ev.pairs_too_sparse), (0, 1));
    let text = notices(&sk);
    assert!(text.contains("at least 50% of the period's"), "{text}");
    assert!(text.contains("LOC EV 1"), "{text}");

    // One trip a day at 06:02: 2 of the AM peak's 240 minutes. The early
    // hour, 05:00 to 05:59, is served throughout, with waits of 62..3
    // minutes (mean 32.5).
    let (feed, zones) = ab_feed(&[6 * 3600 + 120]);
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    close(
        served(&sk, "WLK_LOC_WLK_SERVED__AM", 101, 102),
        2.0 / 240.0,
        "AM share",
    );
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 101, 102), 0.0);
    assert_eq!(get(&sk, "WLK_LOC_WLK_IWAIT__AM", 101, 102), 0.0);
    assert_eq!(get(&sk, "WLK_TRN_WLK_IVT__AM", 101, 102), 0.0);
    assert_eq!(served(&sk, "WLK_LOC_WLK_SERVED__EA", 101, 102), 1.0);
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__EA", 101, 102),
        3_250.0,
        "EA IWAIT",
    );
    // A lower threshold lets the two minutes through, with their 1.5-minute
    // mean wait: the setting is what keeps them out.
    let mut o = SkimOptions::new(conv());
    o.min_served_share = 0.005;
    let sk = skims(&feed, &zones, o);
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 101, 102),
        150.0,
        "AM IWAIT",
    );
}

/// Zones 1 and 2 have a bus every 30 minutes (20-minute ride) and two
/// morning trains (15 minutes); zone 3 has two express buses to zone 2.
fn mixed() -> (GtfsFeed, Vec<Zone>) {
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("A", 44.5, -73.20);
    b.stop("RA", 44.5, -73.198);
    b.stop("B", 44.5, -73.16);
    b.stop("RB", 44.5, -73.158);
    b.stop("C", 44.54, -73.20);
    let mut h = 6 * 3600;
    let mut i = 0;
    while h < 22 * 3600 {
        let d = format_gtfs_time(h as u32);
        let a = format_gtfs_time((h + 1200) as u32);
        b.trip(
            "BUS",
            3,
            "WK",
            &format!("B{i}"),
            &[("A", d.as_str()), ("B", a.as_str())],
        );
        h += 1800;
        i += 1;
    }
    b.trip(
        "RAIL",
        2,
        "WK",
        "R1",
        &[("RA", "07:00:00"), ("RB", "07:15:00")],
    );
    b.trip(
        "RAIL",
        2,
        "WK",
        "R2",
        &[("RA", "08:00:00"), ("RB", "08:15:00")],
    );
    b.trip(
        "XB",
        702,
        "WK",
        "X1",
        &[("C", "07:10:00"), ("B", "07:35:00")],
    );
    b.trip(
        "XB",
        702,
        "WK",
        "X2",
        &[("C", "08:10:00"), ("B", "08:35:00")],
    );
    (
        b.build(),
        vec![
            zone(1, -73.20, 44.5),
            zone(2, -73.16, 44.5),
            zone(3, -73.20, 44.54),
        ],
    )
}

#[test]
fn a_premium_class_without_its_own_mode_holds_the_lower_class_path() {
    let (feed, zones) = mixed();
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    // Local bus: the bus, 20 minutes, every 30 minutes (waits 30..1).
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 1, 2), 2_000.0);
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 1, 2),
        1_550.0,
        "LOC IWAIT",
    );

    // Commuter rail, zone 1 to 2. The stations are 149 s on foot from the
    // zone points. By TM1's weights the train (15 min riding, 298 s of
    // walking) beats the bus (20 min at 1.5) only when its wait is at most
    // 152 s longer than the bus's, that is, when both leave on the hour:
    // departure minutes 06:30-06:56 and 07:30-07:56, 54 of 240. Below one
    // half, so the commuter rail skim holds the bus path with no key time,
    // as TM1's skims do.
    close(
        served(&sk, "WLK_COM_WLK_SERVED__AM", 1, 2),
        54.0 / 240.0,
        "COM AM share",
    );
    assert_eq!(get(&sk, "WLK_COM_WLK_TOTIVT__AM", 1, 2), 2_000.0);
    assert_eq!(get(&sk, "WLK_COM_WLK_KEYIVT__AM", 1, 2), 0.0);
    close(
        get(&sk, "WLK_COM_WLK_IWAIT__AM", 1, 2),
        1_550.0,
        "COM IWAIT",
    );
    assert_eq!(get(&sk, "WLK_COM_WLK_BOARDS__AM", 1, 2), 1.0);
    // No train at midday: the same bus path, no key time. The donor's tour
    // mode choice needs TOTIVT above 0 each way and KEYIVT above 0 summed
    // over both ways, so this direction no longer blocks a rail tour.
    assert_eq!(get(&sk, "WLK_COM_WLK_TOTIVT__MD", 1, 2), 2_000.0);
    assert_eq!(get(&sk, "WLK_COM_WLK_KEYIVT__MD", 1, 2), 0.0);
    assert_eq!(served(&sk, "WLK_COM_WLK_SERVED__MD", 1, 2), 0.0);
    // Express bus between zones 1 and 2 does not exist: the bus path, as in
    // TM1's example skims.
    assert_eq!(get(&sk, "WLK_EXP_WLK_TOTIVT__AM", 1, 2), 2_000.0);
    assert_eq!(get(&sk, "WLK_EXP_WLK_KEYIVT__AM", 1, 2), 0.0);

    // Express bus from zone 3: 07:10 and 08:10, 25 minutes, and no local
    // bus. Departures 06:00-08:09 have a path, 130 of 240, above one half.
    // Waits: 70..1 for the first bus and 60..1 for the second.
    close(
        served(&sk, "WLK_EXP_WLK_SERVED__AM", 3, 2),
        130.0 / 240.0,
        "EXP AM share",
    );
    assert_eq!(get(&sk, "WLK_EXP_WLK_KEYIVT__AM", 3, 2), 2_500.0);
    assert_eq!(get(&sk, "WLK_EXP_WLK_TOTIVT__AM", 3, 2), 2_500.0);
    close(
        get(&sk, "WLK_EXP_WLK_IWAIT__AM", 3, 2),
        (2_485.0 + 1_830.0) / 130.0 * 100.0,
        "EXP IWAIT",
    );
    // No express after 08:10 and no local bus from zone 3: nothing at
    // midday.
    for f in ["TOTIVT", "KEYIVT", "IWAIT", "BOARDS", "FAR"] {
        assert_eq!(get(&sk, &format!("WLK_EXP_WLK_{f}__MD"), 3, 2), 0.0, "{f}");
    }
    let com = sk
        .summaries
        .iter()
        .find(|s| s.mode == "COM" && s.period == "AM")
        .unwrap();
    // Zone 1 to 2 by bus, and zone 3 to 2 by express bus, a class below
    // commuter rail.
    assert_eq!((com.pairs_with_path, com.pairs_lower_class), (0, 2));
    let exp = sk
        .summaries
        .iter()
        .find(|s| s.mode == "EXP" && s.period == "AM")
        .unwrap();
    assert_eq!((exp.pairs_with_path, exp.pairs_lower_class), (1, 1));

    // No light rail, ferry, or heavy rail anywhere; no drive access.
    for (name, m) in &sk.matrices {
        let none = name.contains("_LRF_")
            || name.contains("_HVY_")
            || name.starts_with("DRV_")
            || name.contains("_DRV_");
        if none {
            assert!(m.iter().all(|&v| v == 0.0), "{name}");
        }
        if name.contains("_WAIT__") {
            let iw = sk.matrix(&name.replace("_WAIT__", "_IWAIT__")).unwrap();
            let xw = sk.matrix(&name.replace("_WAIT__", "_XWAIT__")).unwrap();
            for c in 0..m.len() {
                assert!((m[c] - iw[c] - xw[c]).abs() < 1e-9, "{name}");
            }
        }
    }
    // Every intrazonal cell is 0.
    for (_, m) in &sk.matrices {
        for z in 0..3 {
            assert_eq!(m[z * 3 + z], 0.0);
        }
    }
    let text = notices(&sk);
    assert!(
        text.contains("No light rail or ferry, no heavy rail runs"),
        "{text}"
    );
    assert!(text.contains("no fare was given"), "{text}");
    assert!(
        text.contains("holds the best lower-class path with KEYIVT 0"),
        "{text}"
    );
    assert!(text.contains("COM AM 2"), "{text}");
    // The generic path uses whatever is fastest.
    assert!(get(&sk, "WLK_TRN_WLK_IVT__AM", 1, 2) > 0.0);
    assert!(
        sk.matrix("WLK_TRN_WLK_IVT__EA").is_none(),
        "accessibility path in AM, MD, PM only"
    );
}

#[test]
fn a_bus_and_ferry_path_by_hand() {
    // Hourly: BUS leaves A on the hour and reaches B at :10. FERRY leaves B
    // at :15 and reaches C at :35. BUS2 leaves B at :20 and reaches D at
    // :30. BUS3 leaves C at :40 and reaches F at :50. LOCAL ($2.00, one
    // transfer within an hour) covers the bus routes; BOAT ($3.00) covers
    // the ferry.
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("A", 44.5, -73.20);
    b.stop("B", 44.5, -73.16);
    b.stop("C", 44.5, -73.10);
    b.stop("D", 44.54, -73.16);
    b.stop("F", 44.5, -73.04);
    for h in 5..=21 {
        let t = |m: i32| format_gtfs_time((h * 3600 + m * 60) as u32);
        b.trip(
            "BUS",
            3,
            "WK",
            &format!("b{h}"),
            &[("A", t(0).as_str()), ("B", t(10).as_str())],
        );
        b.trip(
            "FERRY",
            4,
            "WK",
            &format!("f{h}"),
            &[("B", t(15).as_str()), ("C", t(35).as_str())],
        );
        b.trip(
            "BUS2",
            3,
            "WK",
            &format!("c{h}"),
            &[("B", t(20).as_str()), ("D", t(30).as_str())],
        );
        b.trip(
            "BUS3",
            3,
            "WK",
            &format!("d{h}"),
            &[("C", t(40).as_str()), ("F", t(50).as_str())],
        );
    }
    b.fare("LOCAL", 2.00, Some(1), Some(3600));
    b.fare_rule("LOCAL", Some("BUS3"), None, None, None);
    b.fare_rule("LOCAL", Some("BUS"), None, None, None);
    b.fare_rule("LOCAL", Some("BUS2"), None, None, None);
    b.fare("BOAT", 3.00, Some(0), None);
    b.fare_rule("BOAT", Some("FERRY"), None, None, None);
    let feed = b.build();
    let zones = vec![
        zone(1, -73.20, 44.5),
        zone(2, -73.10, 44.5),
        zone(3, -73.16, 44.54),
        zone(4, -73.04, 44.5),
    ];
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    let lrf = |f: &str, d: i64| get(&sk, &format!("WLK_LRF_WLK_{f}__AM"), 1, d);
    // Zone 1 to 2, light rail and ferry class: 10 minutes on the bus, 5
    // waiting at B, 20 on the ferry. Hourly from the zone: wait 30.5.
    assert_eq!(lrf("TOTIVT", 2), 3_000.0);
    assert_eq!(
        lrf("KEYIVT", 2),
        2_000.0,
        "the ferry is the class's own mode"
    );
    assert_eq!(lrf("FERRYIVT", 2), 2_000.0);
    assert_eq!(lrf("XWAIT", 2), 500.0);
    close(lrf("IWAIT", 2), 3_050.0, "IWAIT");
    close(lrf("WAIT", 2), 3_550.0, "WAIT");
    assert_eq!(lrf("BOARDS", 2), 2.0);
    assert_eq!(lrf("WAUX", 2), 0.0);
    assert_eq!(lrf("FAR", 2), 250.0, "($2.00 + $3.00) x 0.5 x 100");
    assert_eq!(served(&sk, "WLK_LRF_WLK_SERVED__AM", 1, 2), 1.0);
    // No local bus reaches zone 2.
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 1, 2), 0.0);
    assert_eq!(get(&sk, "WLK_TRN_WLK_IVT__AM", 1, 2), 3_000.0);
    assert_eq!(get(&sk, "WLK_TRN_WLK_XWAIT__AM", 1, 2), 500.0);
    // Zone 1 to 3 by local bus: two 10-minute rides, 10 minutes between
    // them, and the second boarding rides free on the first fare.
    let loc = |f: &str| get(&sk, &format!("WLK_LOC_WLK_{f}__AM"), 1, 3);
    assert_eq!(loc("TOTIVT"), 2_000.0);
    assert_eq!(loc("XWAIT"), 1_000.0);
    assert_eq!(loc("BOARDS"), 2.0);
    assert_eq!(loc("FAR"), 100.0, "$2.00 once x 0.5 x 100");
    // The ferry does not go to zone 3: the light rail and ferry class
    // holds the local path, with no key or ferry time.
    assert_eq!(lrf("TOTIVT", 3), 2_000.0);
    assert_eq!(lrf("KEYIVT", 3), 0.0);
    assert_eq!(lrf("FERRYIVT", 3), 0.0);
    assert_eq!(lrf("FAR", 3), 100.0);
    assert_eq!(lrf("BOARDS", 3), 2.0);
    let s = sk
        .summaries
        .iter()
        .find(|s| s.mode == "LRF" && s.period == "AM")
        .unwrap();
    // Zone 1 to 4: bus, ferry, then a bus again. Only the ferry's 20
    // minutes are the class's own mode. The ferry fare replaces the bus
    // ticket, so the last bus is paid again: $2.00 + $3.00 + $2.00.
    assert_eq!(lrf("TOTIVT", 4), 4_000.0);
    assert_eq!(lrf("KEYIVT", 4), 2_000.0);
    assert_eq!(lrf("FERRYIVT", 4), 2_000.0);
    assert_eq!(lrf("XWAIT", 4), 1_000.0);
    assert_eq!(lrf("BOARDS", 4), 3.0);
    assert_eq!(lrf("FAR", 4), 350.0);
    // With the ferry on its own mode: zone 1 to 2 and 1 to 4. Lower-class
    // paths: zone 1 to 3 and zone 2 to 4 (the last bus alone).
    assert_eq!((s.pairs_with_path, s.pairs_lower_class), (2, 2));
}

#[test]
fn the_path_boards_at_the_nearest_stop_and_extra_walking_is_charged() {
    // Zone 1 is 79 m from stop D and 793 m from U, the stop before D on an
    // hourly bus (U on the hour, D at :04, E at :20). Both boardings reach
    // E together. The rider waits at D, the stop the model charges the
    // walk to, and does not walk 12 minutes up the line to ride 4 minutes
    // more.
    let bus = |b: &mut FeedBuilder, stops: &[(&str, i32)]| {
        for h in 5..=21 {
            let rows: Vec<(String, String)> = stops
                .iter()
                .map(|(s, m)| (s.to_string(), format_gtfs_time((h * 3600 + m * 60) as u32)))
                .collect();
            let refs: Vec<(&str, &str)> =
                rows.iter().map(|(s, t)| (s.as_str(), t.as_str())).collect();
            b.trip("BUS", 3, "WK", &format!("T{h}"), &refs);
        }
    };
    let zones = vec![zone(1, -73.1990, 44.5), zone(2, -73.10, 44.5)];
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("U", 44.5, -73.2090);
    b.stop("D", 44.5, -73.2000);
    b.stop("E", 44.5, -73.10);
    bus(&mut b, &[("U", 0), ("D", 4), ("E", 20)]);
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let skm = TransitSkimmer::new(&feeds, &zones, SkimOptions::new(conv())).unwrap();
    let walk = skm.straight_line_walk(&zones);
    let mut acc: Vec<u32> = walk.access[0].iter().map(|l| l.seconds).collect();
    acc.sort_unstable();
    assert_eq!(acc, vec![74, 745], "walks to D and to U, seconds");
    let sk = skm.skim(&zones, &walk);
    assert_eq!(
        get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 1, 2),
        1_600.0,
        "boards at D"
    );
    // The bus leaves D at :04. Over an hour of departure minutes the time
    // to that departure is 62..3 minutes, mean 32.5, of which 74 s is the
    // walk: wait (1,950 - 74) s.
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 1, 2),
        1_876.0 / 60.0 * 100.0,
        "IWAIT",
    );
    assert_eq!(
        get(&sk, "WLK_LOC_WLK_WAUX__AM", 1, 2),
        0.0,
        "no walking beyond the nearest stop"
    );
    close(
        get(&sk, "WLK_TRN_WLK_WACC__AM", 1, 2),
        74.0 / 60.0 * 100.0,
        "WACC",
    );

    // Now the bus does not stop at D, and the zone's nearest stop, N, 40 m
    // away, is on a route that goes elsewhere. The path must walk 745 s to
    // U; the model charges the 37 s to N; the other 708 s go into WAUX.
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.stop("U", 44.5, -73.2090);
    b.stop("N", 44.5, -73.1995);
    b.stop("E", 44.5, -73.10);
    b.stop("Q", 44.60, -73.1995);
    bus(&mut b, &[("U", 0), ("E", 20)]);
    b.trip(
        "OTHER",
        3,
        "WK",
        "O1",
        &[("N", "08:00:00"), ("Q", "08:30:00")],
    );
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let skm = TransitSkimmer::new(&feeds, &zones, SkimOptions::new(conv())).unwrap();
    let walk = skm.straight_line_walk(&zones);
    let mut acc: Vec<u32> = walk.access[0].iter().map(|l| l.seconds).collect();
    acc.sort_unstable();
    assert_eq!(acc, vec![37, 745], "walks to N and to U, seconds");
    let sk = skm.skim(&zones, &walk);
    assert!(
        (sk.zone_access_miles[0].unwrap() * 1_200.0 - 37.0).abs() < 0.5,
        "the model's walk is the 37 s to N (miles x 1,200 s at 3 mph)"
    );
    close(
        get(&sk, "WLK_LOC_WLK_WAUX__AM", 1, 2),
        708.0 / 60.0 * 100.0,
        "WAUX holds the walk beyond the nearest stop",
    );
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 1, 2), 2_000.0);
    // The rider must leave 805 s before the hour. Over an hour of
    // departure minutes the time to the departure is 73..14 minutes, mean
    // 43.5, of which 745 s is the walk.
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 1, 2),
        (2_610.0 - 745.0) / 60.0 * 100.0,
        "IWAIT",
    );
    // The accessibility path carries the real walks and no extra.
    close(
        get(&sk, "WLK_TRN_WLK_WACC__AM", 1, 2),
        745.0 / 60.0 * 100.0,
        "WACC",
    );
    assert_eq!(get(&sk, "WLK_TRN_WLK_WAUX__AM", 1, 2), 0.0);
    assert!(
        notices(&sk).contains("is added to WAUX"),
        "{}",
        notices(&sk)
    );
}

#[test]
fn a_rider_stays_seated_on_a_vehicle_that_continues_as_another_trip() {
    // Each hour one vehicle runs R1 from A to B (:10 to :30) and leaves B
    // at :30:00 as R2 to C (:50). Staying on board: 40 minutes, one
    // boarding, one $2.00 fare.
    let through = |blocks: bool| {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        b.stop("A", 44.5, -73.30);
        b.stop("B", 44.5, -73.20);
        b.stop("C", 44.5, -73.10);
        for h in 5..=21 {
            let t = |m: i32| format_gtfs_time((h * 3600 + m * 60) as u32);
            b.trip(
                "R1",
                3,
                "WK",
                &format!("a{h}"),
                &[("A", t(10).as_str()), ("B", t(30).as_str())],
            );
            b.trip(
                "R2",
                3,
                "WK",
                &format!("b{h}"),
                &[("B", t(30).as_str()), ("C", t(50).as_str())],
            );
            if blocks {
                b.block(&format!("a{h}"), &format!("V{h}"));
                b.block(&format!("b{h}"), &format!("V{h}"));
            }
        }
        b.fare("F", 2.0, Some(0), None);
        b.fare_rule("F", Some("R1"), None, None, None);
        b.fare_rule("F", Some("R2"), None, None, None);
        b.build()
    };
    let zones = vec![zone(1, -73.30, 44.5), zone(2, -73.10, 44.5)];
    let sk = skims(&through(true), &zones, SkimOptions::new(conv()));
    let m = |sk: &TransitSkims, f: &str| get(sk, &format!("WLK_LOC_WLK_{f}__AM"), 1, 2);
    assert_eq!(m(&sk, "TOTIVT"), 4_000.0);
    assert_eq!(m(&sk, "XWAIT"), 0.0);
    assert_eq!(m(&sk, "BOARDS"), 1.0);
    assert_eq!(m(&sk, "FAR"), 100.0, "one $2.00 fare x 0.5 x 100");
    close(m(&sk, "IWAIT"), 3_050.0, "IWAIT");
    assert!(
        notices(&sk).contains("A rider stays seated"),
        "{}",
        notices(&sk)
    );
    // The same schedule with no block_id: the rider reaches B as the bus
    // to C leaves, waits an hour for the next, and pays twice.
    let sk = skims(&through(false), &zones, SkimOptions::new(conv()));
    assert_eq!(m(&sk, "XWAIT"), 6_000.0);
    assert_eq!(m(&sk, "BOARDS"), 2.0);
    assert_eq!(m(&sk, "FAR"), 200.0);
    assert!(
        notices(&sk).contains("no feed gives block_id"),
        "{}",
        notices(&sk)
    );
}

#[test]
fn a_feed_on_another_clock_is_moved_to_the_regions() {
    // The local feed, on Pacific time, runs an hourly bus from A to B (18
    // trips). A national feed on Eastern time has one bus from C to D at
    // 11:05:00, which is 08:05 in the region, and 30 trips between three
    // cities far away, so it has the most trips and most of its stops are
    // elsewhere.
    let (local, _) = hourly();
    let mut local = local;
    for a in &mut local.agencies {
        a.timezone = "America/Los_Angeles".into();
        a.name = "Local Transit".into();
    }
    let mut b = FeedBuilder::new();
    b.calendar("WK", WK, 20261101, 20261130);
    b.timezone("America/New_York");
    b.stop("C", 44.6, -73.20);
    b.stop("D", 44.6, -73.16);
    b.trip(
        "LONG",
        3,
        "WK",
        "L1",
        &[("C", "11:05:00"), ("D", "11:15:00")],
    );
    b.stop("X", 40.75, -73.99);
    b.stop("Y", 41.88, -87.64);
    b.stop("Z", 39.75, -105.0);
    for i in 0..30 {
        let at = |h: i32| format_gtfs_time((h * 3600 + i * 600) as u32);
        let (x, y, z) = (at(6), at(20), at(40));
        b.trip(
            "FAR",
            3,
            "WK",
            &format!("F{i}"),
            &[("X", x.as_str()), ("Y", y.as_str()), ("Z", z.as_str())],
        );
    }
    let national = b.build();
    let zones = vec![
        zone(101, -73.20, 44.5),
        zone(102, -73.16, 44.5),
        zone(201, -73.20, 44.6),
        zone(202, -73.16, 44.6),
    ];
    let feeds = [
        FeedInput {
            id: "local",
            feed: &local,
        },
        FeedInput {
            id: "national",
            feed: &national,
        },
    ];
    let skm = TransitSkimmer::new(&feeds, &zones, SkimOptions::new(conv())).unwrap();
    assert_eq!(
        skm.service_day.trips_by_feed,
        vec![("local".to_string(), 18), ("national".to_string(), 31)]
    );
    assert_eq!(
        skm.region_timezone(),
        "America/Los_Angeles",
        "the zone of the stops near the zones, not of the feed with the most trips"
    );
    // The national feed's stops C and D are in reach, but the feed gives no
    // stop time zone and three of its five stops are far away, so only the
    // local feed's two stops count.
    assert_eq!(
        skm.region_clock().tally,
        vec![("America/Los_Angeles".to_string(), 2)]
    );
    let walk = skm.straight_line_walk(&zones);
    let sk = skm.skim(&zones, &walk);
    assert!(
        notices(&sk).contains(
            "[Info time-zone] Skim periods and schedules are on the clock of \
             America/Los_Angeles. Rule: the time zone of the stops within walking reach of the \
             zones: 2 stops, all on that clock."
        ),
        "{}",
        notices(&sk)
    );
    // The same whichever feed is listed first.
    let swapped = [feeds[1], feeds[0]];
    let skm2 = TransitSkimmer::new(&swapped, &zones, SkimOptions::new(conv())).unwrap();
    assert_eq!(skm2.region_timezone(), "America/Los_Angeles");
    // A zone given for the region is used as given, and the notice says so.
    let mut given = SkimOptions::new(conv());
    given.region_timezone = Some("America/Denver".into());
    let skm3 = TransitSkimmer::new(&feeds, &zones, given).unwrap();
    assert_eq!(skm3.region_timezone(), "America/Denver");
    let sk3 = skm3.skim(&zones, &skm3.straight_line_walk(&zones));
    assert!(
        notices(&sk3)
            .contains("on the clock of America/Denver. Rule: the zone given for the region."),
        "{}",
        notices(&sk3)
    );
    // The local bus is unchanged.
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 101, 102),
        3_050.0,
        "local IWAIT",
    );
    // The other bus leaves at 08:05 on the region's clock: AM departures
    // 06:00 to 08:04 can catch it (125 of 240), waiting 125..1 minutes,
    // mean 63. Left on its own clock it would leave at 11:05, and every AM
    // departure would wait for it, 185.5 minutes on average.
    close(
        served(&sk, "WLK_LOC_WLK_SERVED__AM", 201, 202),
        125.0 / 240.0,
        "AM share",
    );
    close(
        get(&sk, "WLK_LOC_WLK_IWAIT__AM", 201, 202),
        6_300.0,
        "IWAIT",
    );
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__MD", 201, 202), 0.0);
    let text = notices(&sk);
    assert!(
        text.contains(
            "Feed national publishes its times in America/New_York. They were moved 3 hours \
             earlier"
        ),
        "{text}"
    );
    // A zone this program does not know is used as published, with a
    // warning.
    let mut odd = national.clone();
    for a in &mut odd.agencies {
        a.timezone = "Mars/Olympus".into();
    }
    let feeds = [
        FeedInput {
            id: "local",
            feed: &local,
        },
        FeedInput {
            id: "odd",
            feed: &odd,
        },
    ];
    let skm = TransitSkimmer::new(&feeds, &zones, SkimOptions::new(conv())).unwrap();
    let sk = skm.skim(&zones, &skm.straight_line_walk(&zones));
    assert_eq!(served(&sk, "WLK_LOC_WLK_SERVED__AM", 201, 202), 1.0);
    assert!(
        notices(&sk).contains("which this program does not know"),
        "{}",
        notices(&sk)
    );
}

/// An hourly bus from C to D (zones 201 and 202), run by `agency` from
/// `start` to `end`, $1.00 a ride.
fn cd_feed(agency: &str, start: u32, end: u32) -> GtfsFeed {
    let mut b = FeedBuilder::new();
    b.agency_name(agency);
    b.calendar("WK", WK, start, end);
    b.stop("C", 44.6, -73.20);
    b.stop("D", 44.6, -73.16);
    for h in 5..23 {
        let dep = format_gtfs_time((h * 3600 + 300) as u32);
        let arr = format_gtfs_time((h * 3600 + 900) as u32);
        b.trip(
            "R9",
            3,
            "WK",
            &format!("T{h}"),
            &[("C", dep.as_str()), ("D", arr.as_str())],
        );
    }
    b.fare("F9", 1.0, Some(0), None);
    b.fare_rule("F9", Some("R9"), None, None, None);
    b.build()
}

#[test]
fn an_agency_whose_only_feed_expired_is_skimmed_from_its_last_weeks_with_a_warning() {
    // City Bus runs A to B in November 2026. County Bus, between C and D
    // 11 km north, has one feed, which ended 2026-01-31.
    let (mut city, mut zones) = hourly();
    for a in &mut city.agencies {
        a.name = "City Bus".into();
    }
    zones.push(zone(201, -73.20, 44.6));
    zones.push(zone(202, -73.16, 44.6));
    let run = |county: &GtfsFeed| {
        let feeds = [
            FeedInput {
                id: "city",
                feed: &city,
            },
            FeedInput {
                id: "county",
                feed: county,
            },
        ];
        let mut o = SkimOptions::new(conv());
        o.reference_date = Some(tm_data::gtfs::GtfsDate(20261115));
        let skm = TransitSkimmer::new(&feeds, &zones, o).unwrap();
        let walk = skm.straight_line_walk(&zones);
        skm.skim(&zones, &walk)
    };
    let sk = run(&cd_feed("County Bus", 20250725, 20260131));
    assert_eq!(sk.service_day.date, tm_data::gtfs::GtfsDate(20261117));
    assert_eq!(sk.zones_with_access, 4);
    // The county bus is skimmed as an hourly bus on the service day: the
    // same wait and ride as the city bus, and its own fare.
    for (o, d, fare) in [(101, 102, 100.0), (201, 202, 50.0)] {
        close(get(&sk, "WLK_LOC_WLK_IWAIT__AM", o, d), 3_050.0, "IWAIT");
        assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", o, d), 1_000.0);
        assert_eq!(get(&sk, "WLK_LOC_WLK_FAR__AM", o, d), fare);
        assert_eq!(served(&sk, "WLK_LOC_WLK_SERVED__MD", o, d), 1.0);
    }
    let text = notices(&sk);
    assert!(
        text.contains(
            "[Warning expired-feed] Feed county (County Bus) has no schedule for the service \
             day: its last day of service is 2026-01-31. No feed that runs carries its agency \
             or half of its stops, so its schedule of Thursday 2026-01-29 (18 scheduled trips) \
             is used as if it ran on the service day. Its routes, times, and fares may be out \
             of date."
        ),
        "{text}"
    );
    assert!(!text.contains("feed(s) have no trips on"), "{text}");
    assert_eq!(
        sk.timetable_stats.trips_on_day,
        vec![("city".to_string(), 18), ("county".to_string(), 18)]
    );

    // Ended more than 24 months before the reference date: left out, with
    // a warning that names the agency, and no transit between C and D.
    let sk = run(&cd_feed("County Bus", 20230101, 20241114));
    assert_eq!(sk.zones_with_access, 2);
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 201, 202), 0.0);
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 101, 102), 1_000.0);
    let text = notices(&sk);
    assert!(
        text.contains(
            "[Warning expired-feed] Feed county (County Bus) is left out: its last day of \
             service is 2024-11-14, more than 24 months before 2026-11-15, and no feed that \
             runs carries its agency or half of its stops. County Bus is not modeled."
        ),
        "{text}"
    );

    // An old feed of the agency that still runs: left out, nothing lost,
    // so information only.
    let sk = run(&cd_feed("city bus", 20250725, 20260131));
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 201, 202), 0.0);
    let text = notices(&sk);
    assert!(
        text.contains(
            "[Info expired-feed] Feed county (city bus) is left out: its last day of service \
             is 2026-01-31, and current feed city carries the same agency, city bus."
        ),
        "{text}"
    );
    assert!(!text.contains("Warning expired-feed"), "{text}");

    // Every feed expired: the most recent one gives the day, with a
    // warning; one that ended too long ago is an error that names it.
    let county = cd_feed("County Bus", 20250725, 20260131);
    let feeds = [FeedInput {
        id: "county",
        feed: &county,
    }];
    let mut o = SkimOptions::new(conv());
    o.reference_date = Some(tm_data::gtfs::GtfsDate(20261115));
    let skm = TransitSkimmer::new(&feeds, &zones, o.clone()).unwrap();
    let sk = skm.skim(&zones, &skm.straight_line_walk(&zones));
    assert_eq!(sk.service_day.date, tm_data::gtfs::GtfsDate(20260129));
    assert_eq!(get(&sk, "WLK_LOC_WLK_TOTIVT__AM", 201, 202), 1_000.0);
    assert!(
        notices(&sk).contains(
            "[Warning service-day] No feed has a schedule for 2026-11-15 or later: every \
             feed's service has ended. The schedule used is from 2026-01-29, 290 days before \
             that date, in the last weeks of feed county, whose last day of service is \
             2026-01-31."
        ),
        "{}",
        notices(&sk)
    );
    let gone = cd_feed("County Bus", 20230101, 20241114);
    let feeds = [FeedInput {
        id: "county",
        feed: &gone,
    }];
    let err = match TransitSkimmer::new(&feeds, &zones, o) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("a feed that ended more than 24 months ago was used"),
    };
    assert_eq!(
        err,
        "no feed has a schedule that can be used: 1 feed(s) ended more than 24 months before \
         2026-11-15 and are left out, so their agencies are not modeled: county (County Bus, \
         last day of service 2024-11-14)"
    );
}

#[test]
fn the_same_schedule_in_two_feeds_changes_nothing_and_is_reported() {
    let (feed, zones) = hourly();
    let one = skims(&feed, &zones, SkimOptions::new(conv()));
    // The second copy has no fares: its runs are dropped, so the first
    // feed's fare stands.
    let mut copy = feed.clone();
    copy.fare_attributes.clear();
    copy.fare_rules.clear();
    let feeds = [
        FeedInput {
            id: "first",
            feed: &feed,
        },
        FeedInput {
            id: "copy",
            feed: &copy,
        },
    ];
    let skm = TransitSkimmer::new(&feeds, &zones, SkimOptions::new(conv())).unwrap();
    let two = skm.skim(&zones, &skm.straight_line_walk(&zones));
    for ((na, a), (nb, b)) in one.matrices.iter().zip(&two.matrices) {
        assert_eq!(na, nb);
        assert_eq!(a, b, "{na}");
    }
    assert_eq!(get(&two, "WLK_LOC_WLK_FAR__AM", 101, 102), 100.0);
    let text = notices(&two);
    assert!(text.contains("Feed copy repeats"), "{text}");
    assert!(
        text.contains("Feeds first and copy both carry the agency \"Test\""),
        "{text}"
    );
}

#[test]
fn few_zones_in_reach_of_a_stop_is_a_warning() {
    let (feed, mut zones) = hourly();
    let walk_notice = |sk: &TransitSkims| {
        sk.notices
            .iter()
            .find(|n| n.topic == "walk" && n.message.contains("zones have a stop"))
            .unwrap()
            .clone()
    };
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    assert_eq!(walk_notice(&sk).severity, Severity::Info, "2 of 2 zones");
    // Three more zones far from any stop: 2 of 5.
    for i in 0..3 {
        zones.push(zone(900 + i, -73.0 + 0.05 * i as f64, 44.8));
    }
    let sk = skims(&feed, &zones, SkimOptions::new(conv()));
    let n = walk_notice(&sk);
    assert_eq!(n.severity, Severity::Warning);
    assert!(n.message.starts_with("Only 2 of 5 zones"), "{}", n.message);
}

fn grid_zones() -> Vec<Zone> {
    (0..12)
        .map(|i| {
            let s = (i * 3) % 40;
            let (x, y) = ((s % 8) as f64, (s / 8) as f64);
            Zone {
                id: 1000 + i as i64,
                lon: -73.22 + x * 0.0037 + 0.0004,
                lat: 44.47 + y * 0.0027 - 0.0003,
            }
        })
        .collect()
}

#[test]
fn results_do_not_depend_on_thread_count() {
    let feed = random_feed(7);
    let zones = grid_zones();
    let mut o1 = SkimOptions::new(conv());
    o1.threads = 1;
    let mut o4 = SkimOptions::new(conv());
    o4.threads = 4;
    let a = skims(&feed, &zones, o1);
    let b = skims(&feed, &zones, o4);
    let mut nonzero = 0;
    for ((na, ma), (nb, mb)) in a.matrices.iter().zip(&b.matrices) {
        assert_eq!(na, nb);
        for (x, y) in ma.iter().zip(mb) {
            assert_eq!(x.to_bits(), y.to_bits(), "{na}");
            if *x != 0.0 {
                nonzero += 1;
            }
        }
    }
    assert!(nonzero > 1_000, "{nonzero}");
    assert_eq!(a.summaries, b.summaries);
}

#[test]
fn skim_totals_equal_a_brute_force_search_at_every_minute() {
    // For local bus and the generic path, the door-to-door time the skims
    // imply equals an independent search: at every departure minute of the
    // day, latest first, the brute force finds the arrivals within the trip
    // limit, and the rider takes the better of the best path from that
    // minute and the path already chosen for the minute after.
    let feed = random_feed(42);
    let zones = grid_zones();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let opts = SkimOptions::new(conv());
    let sk = TransitSkimmer::new(&feeds, &zones, opts.clone()).unwrap();
    let walk = sk.straight_line_walk(&zones);
    let near = nearest_stop_seconds(&walk);
    let out = sk.skim(&zones, &walk);
    let n = zones.len();
    let p = opts.raptor;
    let pen = opts.transfer_penalty as i64;
    let np = opts.periods.len();
    let mut minutes: Vec<(i32, usize)> = Vec::new();
    for (pi, per) in opts.periods.iter().enumerate() {
        let mut t = per.start;
        while t < per.end {
            minutes.push((t, pi));
            t += opts.departure_step;
        }
    }
    minutes.sort_by(|a, b| b.cmp(a));
    let (mut checked, mut available, mut dropped) = (0, 0, 0);
    for (mode, base, periods) in [
        (PathMode::AnyTransit, "WLK_TRN_WLK", vec!["AM", "MD"]),
        (
            PathMode::Class(PathClass::Loc),
            "WLK_LOC_WLK",
            vec!["AM", "EV"],
        ),
    ] {
        let rule = PathRule::new(&sk.timetable, mode);
        for o in (0..n).filter(|o| !walk.access[*o].is_empty()) {
            // (sum of door-to-door seconds, minutes with a path) per period
            // and destination.
            let mut acc = vec![(0.0f64, 0usize); np * n];
            // (cost, arrival at the zone) carried from the minute after.
            let mut carried: Vec<Option<(i64, i64)>> = vec![None; n];
            for &(t, pi) in &minutes {
                let sources: Vec<Source> = walk.access[o]
                    .iter()
                    .map(|l| Source {
                        stop: l.stop,
                        time: t + l.seconds as i32,
                        access: l.seconds,
                    })
                    .collect();
                let br =
                    brute_force_arrivals(&sk.timetable, &walk.transfers, &rule, &p, t, &sources);
                for d in 0..n {
                    if d == o {
                        continue;
                    }
                    let mut best: Option<(i64, i64)> = None;
                    for k in 1..=p.max_rides {
                        for e in &walk.egress[d] {
                            let s = e.stop as usize;
                            let a = br[k][s];
                            if a == UNREACHED {
                                continue;
                            }
                            let arrive = a as i64 + e.seconds as i64;
                            if arrive - t as i64 > p.max_trip as i64 {
                                continue;
                            }
                            let rides = (1..=k).find(|&j| br[j][s] == a).unwrap() as i64;
                            let cost = arrive + pen * (rides - 1);
                            if best.is_none_or(|b| cost < b.0) {
                                best = Some((cost, arrive));
                            }
                        }
                    }
                    if let Some(b) = best
                        && carried[d].is_none_or(|c| b.0 < c.0)
                    {
                        carried[d] = Some(b);
                    }
                    if let Some((_, arrive)) = carried[d] {
                        acc[pi * n + d].0 += (arrive - t as i64) as f64;
                        acc[pi * n + d].1 += 1;
                    }
                }
            }
            for (pi, per) in opts.periods.iter().enumerate() {
                if !periods.contains(&per.label.as_str()) {
                    continue;
                }
                let n_min = ((per.end - per.start) / opts.departure_step) as f64;
                for d in 0..n {
                    let cell = o * n + d;
                    let m =
                        |f: &str| out.matrix(&format!("{base}_{f}__{}", per.label)).unwrap()[cell];
                    // Seconds the model adds for the walks the class skims
                    // leave to the zones' nearest stops.
                    let (total, charged) = if mode == PathMode::AnyTransit {
                        (
                            m("WACC") + m("IWAIT") + m("IVT") + m("XWAIT") + m("WAUX") + m("WEGR"),
                            0.0,
                        )
                    } else {
                        (
                            m("IWAIT") + m("TOTIVT") + m("XWAIT") + m("WAUX"),
                            (near[o] + near[d]) as f64,
                        )
                    };
                    let (sum, served) = acc[pi * n + d];
                    let share = out
                        .served(&format!("WLK_{}_WLK_SERVED__{}", mode.code(), per.label))
                        .unwrap()[cell];
                    assert!(
                        (share - served as f64 / n_min).abs() < 1e-12,
                        "{base} {} {o}->{d}: share {share} vs {served} of {n_min}",
                        per.label
                    );
                    if served == 0 {
                        assert_eq!(total, 0.0);
                        continue;
                    }
                    checked += 1;
                    if (served as f64 / n_min) < opts.min_served_share {
                        assert_eq!(total, 0.0, "{base} {} {o}->{d}", per.label);
                        dropped += 1;
                        continue;
                    }
                    available += 1;
                    let mean = (sum / served as f64 - charged) / 60.0 * 100.0;
                    assert!(
                        (total - mean).abs() < 1e-6 * mean.max(1.0),
                        "{base} {} {o}->{d}: {total} vs {mean}",
                        per.label
                    );
                }
            }
        }
    }
    println!(
        "checked {checked} zone pairs with a path against the brute force: {available} available, {dropped} below the share"
    );
    assert!(available > 100, "{available}");
}

#[test]
fn itineraries_show_the_paths_the_skims_average() {
    let feed = random_feed(1);
    let zones = grid_zones();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let mut opts = SkimOptions::new(conv());
    opts.departure_step = 600;
    let sk = TransitSkimmer::new(&feeds, &zones, opts.clone()).unwrap();
    let walk = sk.straight_line_walk(&zones);
    let near = nearest_stop_seconds(&walk);
    let out = sk.skim(&zones, &walk);
    let n = zones.len();
    let am = opts.periods.iter().find(|p| p.label == "AM").unwrap();
    let n_min = ((am.end - am.start) / opts.departure_step) as f64;
    let mut checked = 0;
    for (mode, base, ivt) in [
        (PathMode::Class(PathClass::Loc), "WLK_LOC_WLK", "TOTIVT"),
        (PathMode::AnyTransit, "WLK_TRN_WLK", "IVT"),
    ] {
        for cell in (0..n * n).filter(|c| c % 7 == 0) {
            let (o, d) = (cell / n, cell % n);
            let (mut iv, mut iw, mut xw, mut wx, mut extra, mut cnt) =
                (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            let mut t = am.start;
            while t < am.end {
                if let Some(it) = sk.itinerary(&zones, &walk, o, d, mode, t) {
                    assert!(it.rides_own_class);
                    iv += it.in_vehicle_min;
                    iw += it.initial_wait_min;
                    xw += it.transfer_wait_min;
                    wx += it.transfer_walk_min;
                    extra += it.access_min + it.egress_min - (near[o] + near[d]) as f64 / 60.0;
                    cnt += 1.0;
                    let sum = it.access_min
                        + it.initial_wait_min
                        + it.in_vehicle_min
                        + it.transfer_wait_min
                        + it.transfer_walk_min
                        + it.egress_min;
                    assert!((sum - it.total_min).abs() < 1e-9);
                }
                t += opts.departure_step;
            }
            let m = |f: &str| out.matrix(&format!("{base}_{f}__AM")).unwrap()[cell] / 100.0;
            if cnt / n_min < opts.min_served_share {
                assert_eq!(m(ivt), 0.0);
                continue;
            }
            // The class skim's WAUX also holds the walk beyond the two
            // nearest-stop walks.
            let waux = if mode == PathMode::AnyTransit {
                wx
            } else {
                wx + extra
            };
            for (got, want) in [
                (iv, m(ivt)),
                (iw, m("IWAIT")),
                (xw, m("XWAIT")),
                (waux, m("WAUX")),
            ] {
                assert!(
                    (got / cnt - want).abs() < 1e-9,
                    "{base} {o}->{d}: {} vs {want}",
                    got / cnt
                );
            }
            checked += 1;
        }
    }
    assert!(checked > 10, "{checked}");
}

#[test]
fn equal_arrivals_keep_the_path_with_more_riding() {
    // Zone 1 sits midway between stop U and stop D, 300 m from each. One bus
    // passes U at 08:00 and D at 08:05 and reaches E (zone 2) at 08:15.
    // Boarding at U or D arrives at the same time after the same walk; the
    // skims keep the path with more in-vehicle time (15 minutes from U), as
    // MTC's path builder weighs walking and waiting at twice riding time.
    let mut b = FeedBuilder::new();
    b.calendar("WK", [true; 7], 20261101, 20261130);
    b.stop("U", 44.5, -73.2038);
    b.stop("D", 44.5, -73.1962);
    b.stop("E", 44.5, -73.10);
    b.trip(
        "BUS",
        3,
        "WK",
        "T1",
        &[("U", "08:00:00"), ("D", "08:05:00"), ("E", "08:15:00")],
    );
    let feed = b.build();
    let zones = vec![zone(1, -73.2, 44.5), zone(2, -73.10, 44.5)];
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let sk = TransitSkimmer::new(&feeds, &zones, SkimOptions::new(conv())).unwrap();
    let walk = sk.straight_line_walk(&zones);
    assert_eq!(
        walk.access[0].len(),
        2,
        "both stops within walking distance"
    );
    assert_eq!(
        walk.access[0][0].seconds, walk.access[0][1].seconds,
        "the same walk to each"
    );
    let it = sk
        .itinerary(
            &zones,
            &walk,
            0,
            1,
            PathMode::Class(PathClass::Loc),
            7 * 3600 + 30 * 60,
        )
        .unwrap();
    assert_eq!(it.in_vehicle_min, 15.0, "{:?}", it.legs);
    assert!(it.legs[0].contains(" to U"), "{:?}", it.legs);
    // A rider leaving at 07:57 cannot reach U in time and boards at D.
    let late = sk
        .itinerary(
            &zones,
            &walk,
            0,
            1,
            PathMode::Class(PathClass::Loc),
            7 * 3600 + 57 * 60,
        )
        .unwrap();
    assert_eq!(late.in_vehicle_min, 10.0, "{:?}", late.legs);
}

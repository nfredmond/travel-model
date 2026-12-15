//! Live check: transit boardings and drive access for a finished run, from
//! the data cache and the run folder (offline). It rebuilds the run's
//! transit skims the way `tm-run` does (same zones, feeds, reference date,
//! and fare conversion), compares the walk skims with the run's saved ones,
//! adds drive access from OpenStreetMap park-and-ride lots and the run's
//! free-flow road skim, and loads the run's transit trips.
//!
//! Run with:
//! `cargo test --release -p tm-transit --test live_transit_loads -- --ignored --nocapture`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_data::gtfs::{GtfsDate, GtfsOptions};
use tm_data::osm::OsmOptions;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions};
use tm_transit::assign::{path_for_trip_mode, period_of_hour};
use tm_transit::drive::{DriveParams, ParkRideLot, RoadSkim};
use tm_transit::{
    FareConversion, FeedInput, PathEnds, SkimOptions, TransitSkimmer, TransitTrip, Zone,
    mtc_tm1_periods,
};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn retrieval_date(utc: &str) -> Option<GtfsDate> {
    GtfsDate::parse(&utc.get(..10)?.replace('-', ""))
}

/// The number after `key` at or after `from` in JSON text.
fn number_after(s: &str, from: usize, key: &str) -> (f64, usize) {
    let k = from + s[from..].find(key).expect(key);
    let c = k + key.len() + s[k + key.len()..].find(':').unwrap() + 1;
    let rest = &s[c..];
    let end = rest.find([',', '}', '\n']).unwrap();
    (rest[..end].trim().parse().unwrap(), c + end)
}

/// The run's zones with full-precision centroids, from work/state/zones.json.
fn run_zones(run: &Path) -> Vec<Zone> {
    let s = std::fs::read_to_string(run.join("work/state/zones.json")).unwrap();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(k) = s[at..].find("\"zone_id\"") {
        let (id, p) = number_after(&s, at + k, "\"zone_id\"");
        let c = p + s[p..].find("\"centroid\"").unwrap();
        let (lon, p2) = number_after(&s, c, "\"lon\"");
        let (lat, p3) = number_after(&s, p2, "\"lat\"");
        out.push(Zone {
            id: id as i64,
            lon,
            lat,
        });
        at = p3;
    }
    out
}

/// work/state/skims.bin: a JSON header line, then little-endian f64s.
fn run_skims(run: &Path) -> Vec<(String, Vec<f64>)> {
    let b = std::fs::read(run.join("work/state/skims.bin")).unwrap();
    let nl = b.iter().position(|&c| c == b'\n').unwrap();
    let h = std::str::from_utf8(&b[..nl]).unwrap();
    let list = |key: &str| -> Vec<String> {
        let a = h.find(key).unwrap() + key.len();
        let e = a + h[a..].find(']').unwrap();
        h[a..e]
            .split(',')
            .map(|x| x.trim_matches('"').to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    let names = list("\"names\":[");
    let nz = list("\"zones\":[").len();
    let cells = nz * nz;
    let body = &b[nl + 1..];
    assert_eq!(body.len(), names.len() * cells * 8);
    names
        .into_iter()
        .enumerate()
        .map(|(k, n)| {
            let m = body[k * cells * 8..(k + 1) * cells * 8]
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| f64::from_le_bytes(*c))
                .collect();
            (n, m)
        })
        .collect()
}

/// Rows of a CSV with no quoted commas: header and records.
fn csv(path: &Path) -> (Vec<String>, Vec<Vec<String>>) {
    let s = std::fs::read_to_string(path).unwrap();
    let mut it = s.lines();
    let head: Vec<String> = it.next().unwrap().split(',').map(String::from).collect();
    let rows = it
        .map(|l| l.split(',').map(String::from).collect())
        .collect();
    (head, rows)
}

/// The run's transit trips, weighted as the reality check weights them:
/// one over the household's sample rate, times the tour's participants.
fn run_trips(run: &Path) -> (Vec<TransitTrip>, f64) {
    let periods = mtc_tm1_periods();
    let (hh, hrows) = csv(&run.join("results/households.csv"));
    let (hid, hsr) = (
        hh.iter().position(|c| c == "household_id").unwrap(),
        hh.iter().position(|c| c == "sample_rate").unwrap(),
    );
    let weight: BTreeMap<String, f64> = hrows
        .iter()
        .map(|r| (r[hid].clone(), 1.0 / r[hsr].parse::<f64>().unwrap()))
        .collect();
    let (th, trows) = csv(&run.join("results/tours.csv"));
    let (tid, tpart) = (
        th.iter().position(|c| c == "tour_id").unwrap(),
        th.iter()
            .position(|c| c == "number_of_participants")
            .unwrap(),
    );
    let party: BTreeMap<String, f64> = trows
        .iter()
        .map(|r| (r[tid].clone(), r[tpart].parse::<f64>().unwrap().max(1.0)))
        .collect();
    let (h, rows) = csv(&run.join("results/trips.csv"));
    let col = |n: &str| h.iter().position(|c| c == n).unwrap();
    let (o, d, dep, mode, out, hhc, tour) = (
        col("origin"),
        col("destination"),
        col("depart"),
        col("trip_mode"),
        col("outbound"),
        col("household_id"),
        col("tour_id"),
    );
    let mut v = Vec::new();
    let mut total = 0.0;
    for r in &rows {
        let Some(path) = path_for_trip_mode(&r[mode], r[out] == "True") else {
            continue;
        };
        let w = weight[&r[hhc]] * party[&r[tour]];
        total += w;
        v.push(TransitTrip {
            origin: r[o].parse().unwrap(),
            destination: r[d].parse().unwrap(),
            period: period_of_hour(&periods, r[dep].parse().unwrap()).unwrap_or_default(),
            path,
            trips: w,
        });
    }
    (v, total)
}

fn live(name: &str, state: &str, county: &str, cache: &str, run: &str) {
    let t0 = Instant::now();
    let run = repo().join(".cache/tm-run/final4").join(run);
    let region = Region::new(name, [CountyFips::new(state, county).unwrap()]).unwrap();
    let mut so = SessionOptions::new(repo().join(".cache/tm-data").join(cache));
    so.mode = NetworkMode::Offline;
    let mut s = DataSession::new(so).unwrap();
    // As tm-run's transit_skims: the feed check uses the catalog's
    // retrieval date, the service day search the newest feed's.
    let first = s.transit_feeds(&region, &GtfsOptions::default()).unwrap();
    let today = retrieval_date(&first.catalog_retrieved_utc);
    let feeds = s
        .transit_feeds(
            &region,
            &GtfsOptions {
                today,
                ..GtfsOptions::default()
            },
        )
        .unwrap();
    let cpi = tm_data::cpi::BUILTIN_CPI_U;
    let v = |y: u16| {
        cpi.iter()
            .find(|(yy, _)| *yy == y)
            .map(|(_, v)| *v)
            .unwrap()
    };
    let mut o = SkimOptions::new(FareConversion {
        to_2000_dollars: v(2000) / v(2025),
        source: "as tm-run".into(),
    });
    o.reference_date = feeds
        .feeds
        .iter()
        .filter_map(|f| retrieval_date(&f.retrieved_utc))
        .max_by_key(|d| d.iso());
    let inputs: Vec<FeedInput<'_>> = feeds
        .feeds
        .iter()
        .map(|f| FeedInput {
            id: f.entry.id.as_str(),
            feed: &f.feed,
        })
        .collect();
    let zones = run_zones(&run);
    let n = zones.len();
    let sk = TransitSkimmer::new(&inputs, &zones, o.clone()).unwrap();
    let walk = sk.straight_line_walk(&zones);
    println!(
        "== {name}: {n} zones, {} feeds, service day {}, {} stops",
        inputs.len(),
        sk.service_day.date.iso(),
        sk.timetable.stops.len()
    );

    // Road skim and lots.
    let saved = run_skims(&run);
    let get = |k: &str| saved.iter().find(|x| x.0 == k).unwrap().1.clone();
    let (ff_t, ff_d) = (get("CAR_FF_TIME"), get("CAR_FF_DIST"));
    let pr = s
        .osm_park_and_ride(&region, &OsmOptions::default())
        .unwrap();
    println!(
        "== OpenStreetMap park-and-ride lots ({}, edits to {}): {} found, {} multipolygon relations skipped, {} incomplete ways",
        pr.source.extract_id,
        pr.source.data_timestamp_utc,
        pr.lots.len(),
        pr.relations_skipped,
        pr.incomplete_ways
    );
    let lots: Vec<ParkRideLot> = pr
        .lots
        .iter()
        .map(|l| ParkRideLot {
            id: format!("osm:{}/{}", l.osm_type, l.osm_id),
            name: l.name.clone(),
            lon: l.lon,
            lat: l.lat,
            capacity: l.capacity,
            source: format!(
                "OpenStreetMap {} (park_ride={})",
                pr.source.extract_id, l.park_ride
            ),
        })
        .collect();
    let road = RoadSkim {
        time_min: &ff_t,
        distance_mi: &ff_d,
        label: "the run's free-flow car skim (work/state/skims.bin CAR_FF_TIME, CAR_FF_DIST)",
    };
    let drive = sk.drive_access(&zones, &lots, road, &DriveParams::default());
    println!(
        "   {} lots and stations kept, {} left out",
        drive.lots.len(),
        drive.dropped.len()
    );
    for (l, why) in &drive.dropped {
        println!("   left out: {l}: {why}");
    }

    // Walk skims: unchanged by drive access, and equal to the run's.
    let t1 = Instant::now();
    let plain = sk.skim(&zones, &walk);
    let with = sk.skim_with(&zones, &walk, Some(&drive));
    println!("== skims twice in {:.1} s", t1.elapsed().as_secs_f64());
    let mut same = 0usize;
    for (nm, m) in &plain.matrices {
        if nm.starts_with("WLK_") && !nm.contains("_DRV_") {
            assert_eq!(Some(m.as_slice()), with.matrix(nm), "{nm}");
            same += 1;
        }
    }
    assert_eq!(plain.summaries, with.summaries);
    let mut bit_equal = 0usize;
    let mut differ = Vec::new();
    for (nm, m) in &plain.matrices {
        let nonzero = m.iter().any(|x| *x != 0.0);
        match saved.iter().find(|x| &x.0 == nm) {
            Some((_, sm)) => {
                if sm.iter().zip(m).all(|(a, b)| a.to_bits() == b.to_bits()) {
                    bit_equal += 1;
                } else {
                    differ.push(nm.clone());
                }
            }
            None if nonzero => differ.push(format!("{nm} (not saved by the run)")),
            None => {}
        }
    }
    println!(
        "   CHECK walk skims with drive access = without: {same} matrices bit for bit; against the run's saved skims.bin: {bit_equal} saved matrices bit for bit, {} differ {:?}",
        differ.len(),
        differ.iter().take(5).collect::<Vec<_>>()
    );
    assert!(differ.is_empty());

    // Drive access skims.
    println!(
        "== drive access: zone pairs with a path on the class's own mode, by path and period:"
    );
    for p in ["DRV", "WLK"] {
        let rows: Vec<String> = with
            .drive_summaries
            .iter()
            .filter(|x| {
                x.path.starts_with(p) && x.summary.pairs_with_path + x.summary.pairs_lower_class > 0
            })
            .map(|x| {
                format!(
                    "{} {} {} (lower-class {})",
                    x.path,
                    x.summary.period,
                    x.summary.pairs_with_path,
                    x.summary.pairs_lower_class
                )
            })
            .collect();
        println!(
            "   {p}: {}",
            if rows.is_empty() {
                "none".into()
            } else {
                rows.join(" | ")
            }
        );
    }
    for n in with.notices.iter().filter(|n| n.topic == "drive-access") {
        println!("   [{:?}] {}", n.severity, n.message);
    }
    // Lots used: one trip per zone pair with an AM drive path, each way.
    let mut probe = Vec::new();
    for x in &with.drive_summaries {
        if x.summary.period != "AM" || x.summary.pairs_with_path == 0 {
            continue;
        }
        let m = with.matrix(&format!("{}_TOTIVT__AM", x.path)).unwrap();
        let key = with.matrix(&format!("{}_KEYIVT__AM", x.path));
        for c in 0..n * n {
            if m[c] > 0.0 && key.is_none_or(|k| k[c] > 0.0) {
                probe.push(TransitTrip {
                    origin: zones[c / n].id,
                    destination: zones[c % n].id,
                    period: "AM".into(),
                    path: x.path.clone(),
                    trips: 1.0,
                });
            }
        }
    }
    if !probe.is_empty() {
        let pl = sk.assign(&zones, &walk, Some(&drive), &probe);
        let mut by: BTreeMap<(String, String), f64> = BTreeMap::new();
        for l in &pl.lots {
            *by.entry((format!("{} {}", l.lot_id, l.lot_name), l.path.clone()))
                .or_default() += l.trips;
        }
        println!("   lots used by the AM drive paths (one trip per zone pair with a path):");
        for ((l, p), t) in &by {
            println!("     {l}: {p} {t:.1}");
        }
    }

    // Load the run's trips.
    let (trips, weighted) = run_trips(&run);
    let t2 = Instant::now();
    let l1 = sk.assign(&zones, &walk, Some(&drive), &trips);
    println!(
        "== {} transit trip rows ({weighted:.0} weighted linked trips, as the reality check counts) loaded in {:.1} s",
        trips.len(),
        t2.elapsed().as_secs_f64()
    );
    println!(
        "   linked trips loaded {:.1}, boardings {:.1}, boardings per linked trip {:.4}",
        l1.linked_trips,
        l1.boardings,
        l1.boardings / l1.linked_trips.max(1e-9)
    );
    for p in &l1.paths {
        println!(
            "   {} {}: given {:.1}, loaded {:.1}, boardings {:.1}, transfer boardings {:.1}, passenger miles {:.0}, hours {:.0}",
            p.path,
            p.period,
            p.trips_given,
            p.linked_trips,
            p.boardings,
            p.transfer_boardings,
            p.passenger_miles,
            p.passenger_hours
        );
    }
    for u in &l1.unloaded {
        println!(
            "   not loaded: {} {} {:.1} trips ({} rows): {}",
            u.path, u.period, u.trips, u.rows, u.reason
        );
    }
    // Loads reproduce the skims: trips x BOARDS and trips x TOTIVT.
    let zi: BTreeMap<i64, usize> = zones.iter().enumerate().map(|(i, z)| (z.id, i)).collect();
    for p in &l1.paths {
        let (mut b, mut h) = (0.0, 0.0);
        for r in trips
            .iter()
            .filter(|r| r.path == p.path && r.period == p.period)
        {
            let c = zi[&r.origin] * n + zi[&r.destination];
            let bm = with
                .matrix(&format!("{}_BOARDS__{}", r.path, r.period))
                .unwrap()[c];
            if bm > 0.0 {
                b += r.trips * bm;
                h += r.trips
                    * with
                        .matrix(&format!("{}_TOTIVT__{}", r.path, r.period))
                        .unwrap()[c]
                    / 6_000.0;
            }
        }
        assert!(
            (p.boardings - b).abs() < 1e-6 * b.max(1.0),
            "{} {}: {} vs {b}",
            p.path,
            p.period,
            p.boardings
        );
        assert!((p.passenger_hours - h).abs() < 1e-6 * h.max(1.0));
    }
    println!(
        "   CHECK loaded boardings and hours equal trips x BOARDS and trips x TOTIVT for every path and period"
    );

    for (label, rows) in [
        (
            "AM",
            l1.routes
                .iter()
                .filter(|r| r.period == "AM")
                .cloned()
                .collect::<Vec<_>>(),
        ),
        ("day", l1.routes_for_day()),
    ] {
        let mut rows = rows;
        rows.sort_by(|a, b| {
            b.boardings
                .total_cmp(&a.boardings)
                .then(a.route_id.cmp(&b.route_id))
        });
        let tot: f64 = rows.iter().map(|r| r.boardings).sum();
        println!(
            "== boardings by route, {label} ({tot:.0} in all, {} routes); busiest ten:",
            rows.len()
        );
        for r in rows.iter().take(10) {
            println!(
                "   {:<48} {:>8.1} boardings, {:>6.1} transfers, {:>8.0} passenger miles, {:>6.0} hours",
                r.route_label,
                r.boardings,
                r.transfer_boardings,
                r.passenger_miles,
                r.passenger_hours
            );
        }
    }
    let mut st = l1.stops_for_day();
    st.sort_by(|a, b| {
        b.boardings
            .total_cmp(&a.boardings)
            .then(a.stop_id.cmp(&b.stop_id))
    });
    println!(
        "== busiest ten stops, day ({} stops with a boarding or alighting):",
        st.len()
    );
    for s in st.iter().take(10) {
        println!(
            "   {} {:<40} {:>8.1} boardings ({:.1} transfers), {:>8.1} alightings",
            s.stop_id, s.stop_name, s.boardings, s.transfer_boardings, s.alightings
        );
    }
    let mut xf = l1.transfers.clone();
    xf.sort_by(|a, b| b.transfers.total_cmp(&a.transfers));
    println!("== top transfers (period, from, to):");
    for x in xf.iter().take(5) {
        println!(
            "   {} {} -> {}: {:.1}",
            x.period, x.from_route_label, x.to_route_label, x.transfers
        );
    }
    println!("== boardings by agency and class (for NTD):");
    for a in l1.boardings_by_agency_and_class() {
        println!(
            "   {} {} ({}): {:.1}",
            a.feed_id, a.agency_name, a.class, a.boardings
        );
    }

    // Brute force: recorded paths against the single-pair search.
    let recs = sk.recorded_paths(&zones, &walk, Some(&drive), &trips);
    let t3 = Instant::now();
    let mut compared = 0usize;
    let stride = (recs.len() / 150).max(1);
    let mut pairs = std::collections::BTreeSet::new();
    for r in recs.iter().step_by(stride) {
        let (ends, mode) = PathEnds::parse(&r.path).unwrap();
        let (own, lower) = sk.paths_at(
            &walk,
            Some(&drive),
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
            "{} {} to {} at {}",
            r.path,
            r.origin,
            r.destination,
            r.depart
        );
        compared += 1;
        pairs.insert((r.origin, r.destination));
    }
    println!(
        "   CHECK {compared} recorded minutes ({} zone pairs) of {} equal the single-pair search, {:.1} s",
        pairs.len(),
        recs.len(),
        t3.elapsed().as_secs_f64()
    );
    assert!(compared > 50 || recs.len() < 50);

    // Thread independence.
    let mut o1 = o.clone();
    o1.threads = 1;
    let sk1 = TransitSkimmer::new(&inputs, &zones, o1).unwrap();
    let l_one = sk1.assign(&zones, &walk, Some(&drive), &trips);
    assert_eq!(l1, l_one, "loads differ between 1 thread and all");
    println!("   CHECK loads at one thread equal loads at every core");
    println!("== done in {:.1} s", t0.elapsed().as_secs_f64());
}

#[test]
#[ignore = "live: reads the Chittenden County cache and run folder"]
fn chittenden_loads_live() {
    live("Chittenden County, VT", "50", "007", "main", "chit-A");
}

#[test]
#[ignore = "live: reads the Nevada County cache and run folder"]
fn nevada_loads_live() {
    live("Nevada County, CA", "06", "057", "nevada-gate7", "nev-A");
}

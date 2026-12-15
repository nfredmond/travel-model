//! Live comparison: frequency-based (optimal strategies) boardings beside
//! the RAPTOR loads a finished run made (decision 129), for Chittenden
//! County, from the data cache and the run folder (offline).
//!
//! It rebuilds the run's timetable the way `tm-run` does (same zones, feeds,
//! reference date), turns it into AequilibraE's public transport tables
//! (`tm_transit::frequency`), builds one frequency-based graph per MTC
//! period over that period's hours, assigns the run's transit trips of the
//! period (weighted as the reality check weights them, every access mode,
//! zone to zone), and sets boardings by route beside the run's
//! `results/transit_routes.csv`.
//!
//! Run with:
//! `cargo test --release -p tm-transit --test live_frequency_vs_raptor -- --ignored --nocapture`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_data::gtfs::{GtfsDate, GtfsOptions};
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions};
use tm_net::transit::assignment::{DemandMatrix, TransitGraph, optimal_strategies};
use tm_net::transit::builder::{BuilderOptions, ConnectorMethod, TransitGraphBuilder};
use tm_transit::assign::{path_for_trip_mode, period_of_hour};
use tm_transit::frequency::{boardings_by_route, tables_from_timetable, zone_points};
use tm_transit::{FareConversion, FeedInput, SkimOptions, TransitSkimmer, Zone, mtc_tm1_periods};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn retrieval_date(utc: &str) -> Option<GtfsDate> {
    GtfsDate::parse(&utc.get(..10)?.replace('-', ""))
}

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

fn csv(path: &Path) -> (Vec<String>, Vec<Vec<String>>) {
    let s = std::fs::read_to_string(path).unwrap();
    let mut it = s.lines();
    let head: Vec<String> = it.next().unwrap().split(',').map(String::from).collect();
    let rows = it
        .map(|l| l.split(',').map(String::from).collect())
        .collect();
    (head, rows)
}

/// (origin, destination, period, path, weight) of every transit trip,
/// weighted as the reality check weights them.
fn run_trips(run: &Path) -> Vec<(i64, i64, String, String, f64)> {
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
    rows.iter()
        .filter_map(|r| {
            let path = path_for_trip_mode(&r[mode], r[out] == "True")?;
            Some((
                r[o].parse().unwrap(),
                r[d].parse().unwrap(),
                period_of_hour(&periods, r[dep].parse().unwrap()).unwrap_or_default(),
                path,
                weight[&r[hhc]] * party[&r[tour]],
            ))
        })
        .collect()
}

#[test]
#[ignore = "live: reads the Chittenden data cache and the r8 run folder"]
fn chittenden_frequency_vs_raptor() {
    let t0 = Instant::now();
    let run = repo().join(".cache/tm-run/r8/chit-default");
    let region = Region::new(
        "Chittenden County, VT",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap();
    let mut so = SessionOptions::new(repo().join(".cache/tm-data/main"));
    so.mode = NetworkMode::Offline;
    let mut s = DataSession::new(so).unwrap();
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
    let sk = TransitSkimmer::new(&inputs, &zones, o).unwrap();
    let tt = &sk.timetable;
    println!(
        "== Chittenden: {n} zones, {} feeds {:?}, service day {}, {} stops, {} routes, {} patterns",
        inputs.len(),
        tt.feed_ids,
        sk.service_day.date.iso(),
        tt.stops.len(),
        tt.routes.len(),
        tt.patterns.len()
    );
    let ft = tables_from_timetable(tt, &inputs);
    let zin = zone_points(&zones);
    let zidx: BTreeMap<i64, usize> = zones.iter().enumerate().map(|(i, z)| (z.id, i)).collect();

    // RAPTOR loads from the run, by (period, feed, route).
    let rt = tm_parity::fixtures::Table::read_path(&run.join("results/transit_routes.csv"));
    let rb = rt.f64("boardings");
    let mut raptor: BTreeMap<(String, String, String), f64> = BTreeMap::new();
    for (i, b) in rb.iter().enumerate() {
        *raptor
            .entry((
                rt.text("period")[i].clone(),
                rt.text("feed_id")[i].clone(),
                rt.text("route_id")[i].clone(),
            ))
            .or_default() += b;
    }
    let trips = run_trips(&run);
    let total_trips: f64 = trips.iter().map(|t| t.4).sum();
    println!("   transit trips in the run: {total_trips:.0} (weighted, every access mode)");

    let route_key = |r: usize| {
        let rt = &tt.routes[r];
        (tt.feed_ids[rt.feed as usize].clone(), rt.route_id.clone())
    };
    for method in [
        ConnectorMethod::OverlappingRegions,
        ConnectorMethod::NearestNeighbour,
    ] {
        println!("\n######## connectors: {method:?}");
        let mut day_os = vec![0.0; tt.routes.len()];
        let (mut day_trips, mut day_loaded, mut day_b_os, mut day_b_r) = (0.0, 0.0, 0.0, 0.0);
        let mut day_intra = 0.0;
        for p in mtc_tm1_periods() {
            let (a, b) = (i64::from(p.start), i64::from(p.end));
            let mut opts = BuilderOptions::for_period(a, b, 0);
            opts.connector_method = method;
            let t1 = Instant::now();
            let build = match TransitGraphBuilder::new(&ft.tables, &zin, opts).build() {
                Ok(g) => g,
                Err(e) => {
                    println!("{}: no graph: {e}", p.label);
                    continue;
                }
            };
            let g = TransitGraph::prepare(&build).unwrap();
            // Demand of the period, zone to zone; intrazonal trips left out.
            let mut m = vec![0.0; n * n];
            let (mut given, mut intra) = (0.0, 0.0);
            for t in trips.iter().filter(|t| t.2 == p.label) {
                if t.0 == t.1 {
                    intra += t.4;
                    continue;
                }
                m[zidx[&t.0] * n + zidx[&t.1]] += t.4;
                given += t.4;
            }
            let index: Vec<i64> = zones.iter().map(|z| z.id).collect();
            let r = optimal_strategies(
                &g,
                &DemandMatrix {
                    index: index.clone(),
                    values: m.clone(),
                },
                &["trav_time", "boardings"],
            )
            .unwrap();
            let sk = r.skims.as_ref().unwrap();
            let (tm, bm) = (sk.core("trav_time").unwrap(), sk.core("boardings").unwrap());
            // Trips with a strategy: travel time skim above zero.
            let loaded: f64 = (0..n * n).filter(|&c| tm[c] > 0.0).map(|c| m[c]).sum();
            let boards_skim: f64 = (0..n * n).map(|c| m[c] * bm[c]).sum();
            let by_route =
                boardings_by_route(&build, &g, &r.volume, &ft.pattern_route, tt.routes.len());
            let os_total: f64 = by_route.iter().sum();
            let r_total: f64 = raptor
                .iter()
                .filter(|(k, _)| k.0 == p.label)
                .map(|(_, v)| v)
                .sum();
            println!(
                "{}: graph {} vertices, {} edges ({:.1} s); trips {:.0} (+{:.0} intrazonal left out), with a strategy {:.0}; OS boardings {:.0} (skim check {:.0}), {:.3} per linked trip; RAPTOR boardings {:.0}",
                p.label,
                build.vertices.len(),
                build.edges.len(),
                t1.elapsed().as_secs_f64(),
                given,
                intra,
                loaded,
                os_total,
                boards_skim,
                os_total / loaded.max(1e-9),
                r_total
            );
            for (k, b) in by_route.iter().enumerate() {
                day_os[k] += b;
            }
            if p.label == "AM" && method == ConnectorMethod::OverlappingRegions {
                // Upstream's headway (smallest gap between consecutive trips
                // at any stop) beside the window over the trip count.
                println!(
                    "   AM headways: route, pattern, trips leaving the first stop in the window, upstream headway (min), window / trips (min)"
                );
                let mut seen = std::collections::BTreeSet::new();
                for s in &build.line_segments {
                    if !seen.insert(s.pattern_id) {
                        continue;
                    }
                    let route = ft.pattern_route[(s.pattern_id - 1) as usize] as usize;
                    if by_route[route] < 50.0 {
                        continue;
                    }
                    let tids: std::collections::BTreeSet<i64> = ft
                        .tables
                        .trips
                        .iter()
                        .filter(|t| t.pattern_id == s.pattern_id)
                        .map(|t| t.trip_id)
                        .collect();
                    let in_window = ft
                        .tables
                        .trips_schedule
                        .iter()
                        .filter(|r| {
                            r.seq == 0
                                && tids.contains(&r.trip_id)
                                && r.departure >= a
                                && r.departure < b
                        })
                        .count();
                    println!(
                        "     {:<40} pattern {:>3}: {:>2} trips, headway {:>6.1}, window/trips {:>6.1}",
                        tt.routes[route].label,
                        s.pattern_id,
                        in_window,
                        s.headway / 60.0,
                        (b - a) as f64 / 60.0 / in_window.max(1) as f64
                    );
                }
            }
            day_trips += given;
            day_intra += intra;
            day_loaded += loaded;
            day_b_os += os_total;
            day_b_r += r_total;
        }
        println!(
            "DAY: trips {day_trips:.0} (+{day_intra:.0} intrazonal), with a strategy {day_loaded:.0}; OS boardings {day_b_os:.0} ({:.3} per linked trip); RAPTOR boardings {day_b_r:.0}",
            day_b_os / day_loaded.max(1e-9)
        );
        // Routes over the day.
        let mut rows: Vec<(String, f64, f64)> = Vec::new();
        let mut keys_seen = std::collections::BTreeSet::new();
        for (k, rt) in tt.routes.iter().enumerate() {
            let key = route_key(k);
            if !keys_seen.insert(key.clone()) {
                continue;
            }
            let os: f64 = (0..tt.routes.len())
                .filter(|&j| route_key(j) == key)
                .map(|j| day_os[j])
                .sum();
            let ra: f64 = raptor
                .iter()
                .filter(|(kk, _)| kk.0 == "DAY" && kk.1 == key.0 && kk.2 == key.1)
                .map(|(_, v)| v)
                .sum();
            rows.push((rt.label.clone(), os, ra));
        }
        rows.sort_by(|a, b| b.2.total_cmp(&a.2).then(b.1.total_cmp(&a.1)));
        let (so, sr): (f64, f64) = rows.iter().fold((0.0, 0.0), |s, r| (s.0 + r.1, s.1 + r.2));
        let mut sq = 0.0;
        let mut abs = 0.0;
        for r in &rows {
            let (a, b) = (r.1 / so, r.2 / sr);
            sq += (a - b) * (a - b);
            abs += (a - b).abs();
        }
        println!(
            "routes: {} with boardings in either; share of boardings differs by {:.1} points in all (half the sum of absolute share differences), RMS {:.2} points per route",
            rows.iter().filter(|r| r.1 > 0.0 || r.2 > 0.0).count(),
            50.0 * abs,
            100.0 * (sq / rows.len().max(1) as f64).sqrt()
        );
        println!(
            "{:<52} {:>10} {:>10} {:>8} {:>8}",
            "route", "OS", "RAPTOR", "OS %", "RAPTOR %"
        );
        for r in rows.iter().filter(|r| r.1 > 0.5 || r.2 > 0.5).take(25) {
            println!(
                "{:<52} {:>10.1} {:>10.1} {:>8.1} {:>8.1}",
                r.0,
                r.1,
                r.2,
                100.0 * r.1 / so,
                100.0 * r.2 / sr
            );
        }
    }
    println!("\n== done in {:.1} s", t0.elapsed().as_secs_f64());
}

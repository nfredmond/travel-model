//! Live test: transit skims for Nevada County, California (state 06, county
//! 057), from the GTFS feeds and TIGER/Line block groups already in a data
//! cache. It makes no network requests (offline mode).
//!
//! Nevada County is the case behind two rules: the region's clock comes from
//! the stops near the region, not from the feed with the most trips (Amtrak
//! publishes on Eastern time), and an agency whose only feed has expired is
//! skimmed from that feed's last weeks of service (Nevada County Connects and
//! Placer County Transit).
//!
//! Run with:
//! `cargo test -p tm-transit --test live_nevada_transit -- --ignored --nocapture`
//!
//! The feeds, the dates, and the options are derived as the run crate
//! derives them: the feed check uses the date the catalog was retrieved, and
//! the service day is searched from the date the newest feed was retrieved.
//!
//! Environment, all optional:
//! - `TM_LIVE_CACHE`: the data cache folder (default
//!   `<repo>/.cache/tm-data/nevada-gate7`).
//! - `TM_LIVE_COUNTY`: five-digit county code (default `06057`).
//! - `TM_LIVE_ZONE_POINTS`: a CSV of `id,lon,lat` zone points with a header
//!   row, for example a run's zone centroids. Without it the block groups'
//!   internal points stand in for the zones.
//! - `TM_LIVE_THREADS`: worker threads (default 0, every core). The
//!   fingerprints printed at the end must not change with it.

use std::path::{Path, PathBuf};

use tm_data::gtfs::{GtfsDate, GtfsOptions};
use tm_data::tiger::TigerLayer;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};
use tm_transit::{FareConversion, FeedInput, SkimOptions, TransitSkimmer, Zone};

fn cache_root() -> PathBuf {
    match std::env::var("TM_LIVE_CACHE") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join(".cache")
            .join("tm-data")
            .join("nevada-gate7"),
    }
}

/// The date of a retrieval time such as `2026-11-15T04:17:27Z`.
fn retrieval_date(utc: &str) -> Option<GtfsDate> {
    GtfsDate::parse(&utc.get(..10)?.replace('-', ""))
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

#[test]
#[ignore = "live: reads a county's GTFS feeds and TIGER block groups from the data cache"]
fn nevada_county_transit_skims_live() {
    let county = std::env::var("TM_LIVE_COUNTY").unwrap_or_else(|_| "06057".into());
    let region = Region::new(
        format!("county {county}"),
        [CountyFips::new(&county[..2], &county[2..]).unwrap()],
    )
    .unwrap();
    let mut opts = SessionOptions::new(cache_root());
    opts.mode = NetworkMode::Offline;
    let mut s = DataSession::new(opts).unwrap();
    // As the run crate does: the feed check uses the date the catalog was
    // read, never today's date.
    let first = s.transit_feeds(&region, &GtfsOptions::default()).unwrap();
    let _ = s.take_ledger();
    let today = retrieval_date(&first.catalog_retrieved_utc);
    let transit = s
        .transit_feeds(
            &region,
            &GtfsOptions {
                today,
                ..GtfsOptions::default()
            },
        )
        .unwrap();
    println!(
        "== county {county}; catalog retrieved {}",
        first.catalog_retrieved_utc
    );
    println!("== feed notices from the data crate:");
    for n in &s.ledger().notices {
        if n.dataset_id.starts_with("gtfs-") {
            println!("   [{:?} {}] {}", n.severity, n.dataset_id, n.message);
        }
    }
    println!("== feeds the catalog matched:");
    for c in &transit.candidates {
        if c.outcome != tm_data::gtfs::FeedOutcome::NoBoundingBox {
            println!(
                "   {} {}: {:?} ({})",
                c.entry.id, c.entry.provider, c.outcome, c.reason
            );
        }
    }

    let zones: Vec<Zone> = match std::env::var("TM_LIVE_ZONE_POINTS") {
        Ok(p) if !p.is_empty() => {
            let text = std::fs::read_to_string(&p).unwrap();
            let z: Vec<Zone> = text
                .lines()
                .skip(1)
                .filter(|l| !l.trim().is_empty())
                .map(|l| {
                    let f: Vec<&str> = l.split(',').collect();
                    Zone {
                        id: f[0].trim().parse().unwrap(),
                        lon: f[1].trim().parse().unwrap(),
                        lat: f[2].trim().parse().unwrap(),
                    }
                })
                .collect();
            println!("== {} zone points from {p}", z.len());
            z
        }
        _ => {
            let bgs = s
                .tiger_boundaries(TigerLayer::BlockGroup, &region, YearChoice::Latest)
                .unwrap();
            let z: Vec<Zone> = bgs
                .features
                .iter()
                .filter(|f| f.geoid.starts_with(&county))
                .map(|f| Zone {
                    id: f.geoid.parse().unwrap(),
                    lon: f.internal_point.lon,
                    lat: f.internal_point.lat,
                })
                .collect();
            println!(
                "== {} TIGER {} block groups (internal points)",
                z.len(),
                bgs.year
            );
            z
        }
    };
    let feeds: Vec<FeedInput<'_>> = transit
        .feeds
        .iter()
        .map(|f| FeedInput {
            id: f.entry.id.as_str(),
            feed: &f.feed,
        })
        .collect();
    println!("== feeds kept:");
    for f in &transit.feeds {
        println!(
            "   {} {}: catalog status {:?}, {} stops, {} trips, {}, retrieved {}",
            f.entry.id,
            f.entry.provider,
            f.entry.status,
            f.feed.stops.len(),
            f.feed.trips.len(),
            f.vintage,
            f.retrieved_utc
        );
    }

    // The run crate's fare conversion: CPI-U 2000 over 2025.
    let cpi = tm_data::cpi::BUILTIN_CPI_U;
    let v = |y: u16| {
        cpi.iter()
            .find(|(yy, _)| *yy == y)
            .map(|(_, v)| *v)
            .unwrap()
    };
    let mut o = SkimOptions::new(FareConversion {
        to_2000_dollars: v(2000) / v(2025),
        source: "BLS CPI-U annual averages, 2000 over 2025, as the run crate uses".into(),
    });
    o.threads = std::env::var("TM_LIVE_THREADS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    o.reference_date = transit
        .feeds
        .iter()
        .filter_map(|f| retrieval_date(&f.retrieved_utc))
        .max_by_key(|d| d.iso());
    println!("== reference date: {:?}", o.reference_date.map(|d| d.iso()));
    let sk = TransitSkimmer::new(&feeds, &zones, o).unwrap();
    let walk = sk.straight_line_walk(&zones);
    let out = sk.skim(&zones, &walk);
    println!("== region clock: {}", sk.region_timezone());
    println!("   rule: {}", sk.region_clock().rule);
    println!("== feeds whose service ended before the service day:");
    for x in &out.service_day.expired {
        println!(
            "   {} {:?}: last day of service {}, {:?}",
            x.id,
            x.agencies,
            x.ended.iso(),
            x.outcome
        );
    }
    println!("== service day: {}", out.service_day.reason);
    println!(
        "   trips by feed on that day: {:?}",
        out.service_day.trips_by_feed
    );
    println!(
        "   trips by feed in the timetable: {:?}",
        out.timetable_stats.trips_on_day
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
                    "{} {:>5} ({:>5.2}%, lower-class {}, too sparse {})",
                    x.period,
                    x.pairs_with_path,
                    100.0 * x.pairs_with_path as f64 / x.pairs as f64,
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
    }
    // One line per matrix with a value, in the layout of a run's
    // inputs/skims_summary.csv, to compare with a full run.
    println!("== skims with a value (name,mean,min,max,nonzero_cells):");
    for (name, m) in &out.matrices {
        let nz = m.iter().filter(|v| **v != 0.0).count();
        if nz == 0 {
            continue;
        }
        let sum: f64 = m.iter().sum();
        let lo = m.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = m.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        println!("SKIM,{name},{},{lo},{hi},{nz}", sum / m.len() as f64);
    }
    println!(
        "== fingerprint of the {} matrices: {:016x}",
        out.matrices.len(),
        fingerprint(&out.matrices)
    );
    println!(
        "== fingerprint of the {} served-share tables: {:016x}",
        out.served_share.len(),
        fingerprint(&out.served_share)
    );

    // Every expired feed that stands in brings trips to the timetable.
    for x in &out.service_day.expired {
        if let tm_transit::ExpiredOutcome::Used { trips, .. } = &x.outcome {
            let in_timetable = out
                .timetable_stats
                .trips_on_day
                .iter()
                .find(|t| t.0 == x.id)
                .map(|t| t.1);
            assert!(*trips > 0 && in_timetable.is_some_and(|n| n > 0), "{x:?}");
        }
    }
    if county == "06057" {
        // California keeps Pacific time. The largest feed, Amtrak's, is
        // published on Eastern time and must not set the clock.
        assert_eq!(sk.region_timezone(), "America/Los_Angeles");
        assert!(sk.region_clock().certain);
        // With the county's own bus system in the skims, far more than the
        // 4 zones at Truckee have a stop in reach.
        assert!(out.zones_with_access >= 20, "{}", out.zones_with_access);
    }
}

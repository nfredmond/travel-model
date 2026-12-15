//! Live tests of the OpenStreetMap and GTFS sources for one small region:
//! Chittenden County, Vermont (state 50, county 007).
//!
//! Run with `cargo test -p tm-data -- --ignored --nocapture`. The first run
//! downloads the Geofabrik Vermont extract (about 46 MB), Geofabrik's and the
//! Mobility Database's catalogs, the transit feeds that serve the county, and
//! the 2026 TIGER/Line primary and secondary roads file for Vermont (used
//! only as an independent check), into `<repo>/.cache/tm-data/`, which git
//! ignores. County polygons come from the cache the Census live test fills.
//!
//! The checks compare results with independent figures, not just that
//! parsing succeeds.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_data::fetch::Expect;
use tm_data::geo::RegionShape;
use tm_data::gtfs::{FeedOutcome, GtfsOptions, TransitFeeds, format_gtfs_time};
use tm_data::osm::{OsmNetworkData, OsmOptions};
use tm_data::provenance::CacheStatus;
use tm_data::tiger::TigerLayer;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn cache_root() -> PathBuf {
    repo_root().join(".cache").join("tm-data").join("main")
}

fn region() -> Region {
    Region::new(
        "Chittenden County, Vermont",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap()
}

fn session(mode: NetworkMode) -> DataSession {
    let mut opts = SessionOptions::new(cache_root());
    opts.mode = mode;
    DataSession::new(opts).unwrap()
}

/// Route designations Green Mountain Transit lists on its Schedules page,
/// https://ridegmt.com/180/Schedules, retrieved 2026-11-15 UTC: thirteen
/// numbered routes and nine Neighborhood Specials. The page also lists two
/// "Market 32 Shopping Special" links without numbers.
const GMT_PUBLISHED_ROUTES: [&str; 22] = [
    "1", "2", "4", "5", "6", "7", "8", "9", "11", "86", "96", "756", "778", "326", "334", "336",
    "337", "342", "344", "347", "348", "349",
];

/// Criteria, set before the first live run.
/// OSM motorway length in the county within 20 percent of TIGER primary
/// roads (MTFCC S1100) in the county. (First planned as motorway plus trunk;
/// see the comment at the check.)
const PRIMARY_TOLERANCE: f64 = 0.20;
/// OSM Interstate 89 (motorway ways with ref "I 89") within 10 percent of the
/// TIGER lines named "I- 89", both clipped to the county.
const I89_TOLERANCE: f64 = 0.10;

struct Pass {
    osm: OsmNetworkData,
    transit: TransitFeeds,
}

fn run_pass(s: &mut DataSession) -> Pass {
    let osm = s.osm_network(&region(), &OsmOptions::default()).unwrap();
    let transit = s.transit_feeds(&region(), &GtfsOptions::default()).unwrap();
    Pass { osm, transit }
}

/// TIGER/Line road lines in a state file: (MTFCC, FULLNAME, points).
fn tiger_roads(zip_path: &Path) -> Vec<(String, String, Vec<tm_data::region::LonLat>)> {
    let f = std::fs::File::open(zip_path).unwrap();
    let mut z = zip::ZipArchive::new(f).unwrap();
    let names: Vec<String> = z
        .file_names()
        .filter_map(|n| n.ok())
        .map(|n| n.to_string())
        .collect();
    let dir = zip_path.with_extension("unzipped");
    std::fs::create_dir_all(&dir).unwrap();
    for n in &names {
        let mut m = z.by_name(n).unwrap();
        let mut b = Vec::new();
        m.read_to_end(&mut b).unwrap();
        std::fs::write(dir.join(Path::new(n).file_name().unwrap()), b).unwrap();
    }
    let shp = names.iter().find(|n| n.ends_with(".shp")).unwrap();
    let mut r = shapefile::Reader::from_path(dir.join(shp)).unwrap();
    let mut out = Vec::new();
    for item in r.iter_shapes_and_records() {
        let (shape, rec) = item.unwrap();
        let text = |k: &str| match rec.get(k) {
            Some(shapefile::dbase::FieldValue::Character(Some(s))) => s.trim().to_string(),
            _ => String::new(),
        };
        if let shapefile::Shape::Polyline(pl) = shape {
            for part in pl.parts() {
                let pts = part
                    .iter()
                    .map(|p| tm_data::region::LonLat { lon: p.x, lat: p.y })
                    .collect();
                out.push((text("MTFCC"), text("FULLNAME"), pts));
            }
        }
    }
    out
}

#[test]
#[ignore = "live: downloads about 60 MB from Geofabrik, MobilityData, transit agencies, and census.gov on the first run"]
fn chittenden_network_and_transit_live() {
    let r = region();

    // ---------------------------------------------------------------- pass 1
    let t0 = Instant::now();
    let mut s1 = session(NetworkMode::Online);
    let progress = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let pc = progress.clone();
    s1.set_progress(Some(Box::new(move |_| {
        pc.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    })));
    let p1 = run_pass(&mut s1);
    let st1 = s1.stats();
    println!("== pass 1 (online, main cache)");
    println!(
        "   requests {}, bytes received {} ({:.1} MB), files downloaded {}, {:.1} s, progress callbacks {}",
        st1.requests,
        st1.bytes_received,
        st1.bytes_received as f64 / 1e6,
        st1.files_downloaded,
        t0.elapsed().as_secs_f64(),
        progress.load(std::sync::atomic::Ordering::Relaxed)
    );

    // ------------------------------------------------------------ OSM facts
    let osm = &p1.osm;
    let src = &osm.source;
    println!(
        "   OSM extract {} ({}), file {}, {} bytes, MD5 verified {}",
        src.extract_id, src.pbf_url, src.file_url, src.pbf_size_bytes, src.md5_verified
    );
    println!("   OSM extract chosen as: {}", src.extract_method);
    println!(
        "   OSM data timestamp {} (sequence {:?}, written by {:?}); {}",
        src.data_timestamp_utc,
        src.header.replication_sequence,
        src.header.writing_program,
        src.timestamp_method
    );
    assert_eq!(src.extract_id, "us/vermont");
    assert!(src.md5_verified);

    // CHECK: the data timestamp against Geofabrik's separately published
    // replication state file for the extract.
    let state_url = src.pbf_url.replace("-latest.osm.pbf", "-updates/state.txt");
    let (state, _) = s1
        .fetcher_mut()
        .get_bytes(&state_url, false, Expect::Data, "state.txt", 10_000)
        .unwrap();
    let state = String::from_utf8_lossy(&state).to_string();
    let field = |k: &str| {
        state
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .unwrap_or("")
            .replace("\\:", ":")
    };
    let (st_ts, st_seq) = (field("timestamp"), field("sequenceNumber"));
    println!(
        "   CHECK timestamp: PBF header {} (sequence {:?}) vs {} today: {} (sequence {})",
        src.data_timestamp_utc, src.header.replication_sequence, state_url, st_ts, st_seq
    );
    if src.header.replication_sequence.map(|v| v.to_string()) == Some(st_seq.clone()) {
        assert_eq!(src.data_timestamp_utc, st_ts);
        println!("   CHECK timestamp: same sequence, identical timestamps");
    } else {
        println!(
            "   NOTE Geofabrik has published a newer extract since the cached one was downloaded"
        );
        assert!(src.data_timestamp_utc < st_ts);
    }

    // Counts.
    let c = &osm.coverage;
    let in_region_nodes = osm.nodes.iter().filter(|n| n.in_region).count();
    println!(
        "   OSM region data: {} ways, {} nodes ({} in the buffered region, {} tagged), {:.1} km of ways, {:.1} km inside the county, {} PBF passes, buffer {} m",
        c.ways,
        c.nodes,
        in_region_nodes,
        c.tagged_nodes,
        c.length_km,
        c.length_in_counties_km,
        osm.pbf_passes,
        osm.buffer_m
    );
    println!(
        "   OSM tag coverage, all ways: maxspeed {} ({:.1}%), lanes {} ({:.1}%), oneway {} ({:.1}%), surface {} ({:.1}%)",
        c.with_maxspeed,
        100.0 * c.with_maxspeed as f64 / c.ways as f64,
        c.with_lanes,
        100.0 * c.with_lanes as f64 / c.ways as f64,
        c.with_oneway,
        100.0 * c.with_oneway as f64 / c.ways as f64,
        c.with_surface,
        100.0 * c.with_surface as f64 / c.ways as f64
    );
    println!("   highway value: ways, km, km in county, maxspeed, lanes, oneway, surface");
    for h in &c.by_highway {
        println!(
            "     {:<16} {:>6} {:>9.1} {:>9.1} {:>6} {:>6} {:>6} {:>6}",
            h.highway,
            h.ways,
            h.length_km,
            h.length_in_counties_km,
            h.with_maxspeed,
            h.with_lanes,
            h.with_oneway,
            h.with_surface
        );
    }
    println!("   nodes by highway value: {:?}", c.nodes_by_highway);
    println!("   nodes by barrier value: {:?}", c.nodes_by_barrier);
    assert!(
        c.ways > 10_000,
        "a county of 168,000 people has more than 10,000 highway ways"
    );

    // CHECK: every way has every node's coordinates, recomputed here.
    let ids: BTreeSet<i64> = osm.nodes.iter().map(|n| n.id).collect();
    let mut refs = 0u64;
    let mut missing = 0u64;
    for w in &osm.ways {
        assert!(w.tag("highway").is_some());
        for id in &w.node_ids {
            refs += 1;
            if !ids.contains(id) {
                missing += 1;
            }
        }
    }
    println!(
        "   CHECK node coordinates: {refs} way-node references, {missing} without a node (reported {})",
        osm.missing_node_refs
    );
    assert_eq!(missing, 0);
    assert_eq!(osm.missing_node_refs, 0);
    // Every way touches the buffered region.
    assert!(osm.ways.iter().all(|w| {
        w.node_ids
            .iter()
            .any(|id| osm.node(*id).is_some_and(|n| n.in_region))
    }));
    // IDs strictly increasing, versions present.
    assert!(osm.ways.windows(2).all(|p| p[0].id < p[1].id));
    assert!(osm.nodes.windows(2).all(|p| p[0].id < p[1].id));
    assert!(osm.ways.iter().all(|w| w.version.is_some_and(|v| v >= 1)));

    // CHECK: motorway and trunk length against TIGER primary roads.
    let counties = s1
        .tiger_boundaries(TigerLayer::County, &r, YearChoice::Latest)
        .unwrap();
    let year = counties.year;
    let county_shape = RegionShape::from_boundaries(&counties, 0.0).unwrap();
    let tiger_url = format!(
        "https://www2.census.gov/geo/tiger/TIGER{year}/PRISECROADS/tl_{year}_50_prisecroads.zip"
    );
    let tiger_zip = repo_root()
        .join(".cache")
        .join("tm-data")
        .join("check")
        .join(format!("tl_{year}_50_prisecroads.zip"));
    if !tiger_zip.exists() {
        s1.fetcher_mut()
            .download_to_file(&tiger_url, false, Expect::Data, "TIGER roads", &tiger_zip)
            .unwrap();
    }
    let roads = tiger_roads(&tiger_zip);
    // TIGER repeats a road's line once per name (Interstate 89 is also in
    // the file as "Vietnam Veterans Memorial Hwy", with its own LINEARID), so
    // each distinct segment (pair of vertices, either direction) is counted
    // once. The first live run summed every record and found 244.12 km, twice
    // the road.
    let tiger_len_raw = |pred: &dyn Fn(&str, &str) -> bool| -> f64 {
        roads
            .iter()
            .filter(|(m, n, _)| pred(m, n))
            .map(|(_, _, p)| county_shape.length_inside_m(p))
            .sum::<f64>()
            / 1000.0
    };
    let tiger_len = |pred: &dyn Fn(&str, &str) -> bool| -> f64 {
        let key = |p: &tm_data::region::LonLat| (p.lon.to_bits(), p.lat.to_bits());
        let mut segs = BTreeSet::new();
        for (_, _, pts) in roads.iter().filter(|(m, n, _)| pred(m, n)) {
            for w in pts.windows(2) {
                let (a, b) = (key(&w[0]), key(&w[1]));
                segs.insert(if a <= b { (a, b) } else { (b, a) });
            }
        }
        let pt = |k: (u64, u64)| tm_data::region::LonLat {
            lon: f64::from_bits(k.0),
            lat: f64::from_bits(k.1),
        };
        segs.iter()
            .map(|&(a, b)| county_shape.length_inside_m(&[pt(a), pt(b)]))
            .sum::<f64>()
            / 1000.0
    };
    let t_s1100_raw = tiger_len_raw(&|m, _| m == "S1100");
    let t_s1100 = tiger_len(&|m, _| m == "S1100");
    let t_s1200 = tiger_len(&|m, _| m == "S1200");
    let s1100_names: BTreeSet<&str> = roads
        .iter()
        .filter(|(m, _, p)| m == "S1100" && county_shape.length_inside_m(p) > 0.0)
        .map(|(_, n, _)| n.as_str())
        .collect();
    println!(
        "   TIGER {year} S1100 names in the county: {s1100_names:?}; every record summed {t_s1100_raw:.2} km, distinct segments {t_s1100:.2} km"
    );
    let km_of = |v: &str| {
        c.by_highway
            .iter()
            .find(|h| h.highway == v)
            .map(|h| h.length_in_counties_km)
            .unwrap_or(0.0)
    };
    // Which roads OpenStreetMap tags trunk, and how TIGER classes them.
    let mut trunk_refs: std::collections::BTreeMap<String, f64> = Default::default();
    for w in osm
        .ways
        .iter()
        .filter(|w| w.tag("highway") == Some("trunk"))
    {
        let km = county_shape.length_inside_m(&osm.way_points(w)) / 1000.0;
        *trunk_refs
            .entry(w.tag("ref").unwrap_or("(no ref)").to_string())
            .or_default() += km;
    }
    println!("   OSM trunk ways by ref, km in the county: {trunk_refs:?}");
    let (mw, tr) = (km_of("motorway"), km_of("trunk"));
    let (mwl, trl) = (km_of("motorway_link"), km_of("trunk_link"));
    // The check as first planned paired OSM motorway plus trunk with TIGER
    // S1100. On 2026-11-15 it failed at +21.8 percent: in this county the
    // only OSM trunk road is US 7, which TIGER files as a secondary road
    // (S1200). The two sources class roads differently, so the check now
    // pairs OSM motorway with S1100 under the same 20 percent tolerance, and
    // the trunk roads are checked against TIGER's road names below.
    let both = (mw + tr) - t_s1100;
    println!(
        "   REPORT (planned pairing, not asserted): OSM motorway {mw:.2} km + trunk {tr:.2} km = {:.2} km vs TIGER {year} S1100 {t_s1100:.2} km: {both:+.2} km ({:+.1}%)",
        mw + tr,
        100.0 * both / t_s1100
    );
    let diff = mw - t_s1100;
    println!(
        "   CHECK primary roads in the county: OSM motorway {mw:.2} km (links not included: motorway_link {mwl:.2} km, trunk_link {trl:.2} km) vs TIGER {year} S1100 {t_s1100:.2} km: {diff:+.2} km ({:+.1}%); TIGER S1200 secondary roads {t_s1200:.2} km",
        100.0 * diff / t_s1100
    );
    assert!(
        (diff / t_s1100).abs() <= PRIMARY_TOLERANCE,
        "OSM motorway differs from TIGER S1100 by more than {PRIMARY_TOLERANCE}"
    );
    // Every OSM trunk route is a TIGER primary or secondary road in the
    // county, under TIGER's naming ("US 7" is "US Hwy 7").
    let tiger_name = |r: &str| -> String {
        let r = r.trim();
        if let Some(n) = r.strip_prefix("US ") {
            format!("US Hwy {n}")
        } else if let Some(n) = r.strip_prefix("VT ") {
            format!("State Rte {n}")
        } else if let Some(n) = r.strip_prefix("I ") {
            format!("I- {n}")
        } else {
            r.to_string()
        }
    };
    for (r, km) in &trunk_refs {
        for part in r.split(';') {
            let name = tiger_name(part);
            let s12 = tiger_len(&|m, n| m == "S1200" && n == name);
            let s11 = tiger_len(&|m, n| m == "S1100" && n == name);
            println!(
                "   CHECK trunk {part}: OSM trunk {km:.2} km in the county; TIGER \"{name}\" S1100 {s11:.2} km, S1200 {s12:.2} km in the county"
            );
            assert!(
                s11 + s12 > 0.0,
                "OSM trunk {part} is not a TIGER primary or secondary road"
            );
        }
    }

    // CHECK: Interstate 89 by ref, against TIGER lines named "I- 89".
    let is_i89 = |w: &tm_data::osm::OsmWay| {
        w.tag("ref")
            .is_some_and(|r| r.split(';').any(|p| p.trim() == "I 89"))
    };
    let mut i89_main = 0.0;
    let mut i89_link = 0.0;
    let mut i89_ways = 0;
    for w in osm.ways.iter().filter(|w| is_i89(w)) {
        let len = county_shape.length_inside_m(&osm.way_points(w)) / 1000.0;
        i89_ways += 1;
        if w.tag("highway") == Some("motorway") {
            i89_main += len;
        } else {
            i89_link += len;
        }
    }
    let t_names: BTreeSet<&str> = roads
        .iter()
        .filter(|(_, n, _)| n.contains("89"))
        .map(|(_, n, _)| n.as_str())
        .collect();
    let t_i89 = tiger_len(&|_, n| n == "I- 89");
    let d89 = i89_main - t_i89;
    println!(
        "   CHECK Interstate 89: {i89_ways} OSM ways with ref \"I 89\"; motorway ways {i89_main:.2} km in the county (both carriageways), other classes {i89_link:.2} km; TIGER \"I- 89\" {t_i89:.2} km; difference {d89:+.2} km ({:+.1}%). TIGER names containing 89: {t_names:?}",
        100.0 * d89 / t_i89
    );
    assert!(i89_main > 0.0);
    assert!(
        (d89 / t_i89).abs() <= I89_TOLERANCE,
        "OSM I-89 differs from TIGER I- 89 by more than {I89_TOLERANCE}"
    );

    // ---------------------------------------------------------------- GTFS
    let t = &p1.transit;
    println!(
        "   GTFS catalog: {} rows, {} US schedule feeds ({} without a bounding box), retrieved {}",
        t.catalog_rows, t.us_feeds, t.us_feeds_without_bbox, t.catalog_retrieved_utc
    );
    for cnd in &t.candidates {
        println!(
            "   feed {:<10} {:<60} status {:<11} -> {:?}: {}",
            cnd.entry.id, cnd.entry.provider, cnd.entry.status, cnd.outcome, cnd.reason
        );
    }
    for f in &t.feeds {
        let s = &f.summary;
        println!(
            "   KEPT {} {}: agencies {:?}; {} routes {:?}; {} stops, {} in the county, {} in the buffer; {} trips; vintage {}; covers today ({}) {:?}; typical weekday {:?} ({} trips + {} frequency departures, {} to {}); skipped rows {}; terms: {}",
            f.entry.id,
            f.entry.provider,
            s.agency_names,
            s.routes,
            s.routes_by_type,
            s.stops,
            s.stops_in_counties,
            s.stops_in_buffer,
            s.trips,
            f.vintage,
            s.today.iso(),
            s.covers_today,
            s.typical_weekday.map(|d| d.iso()),
            s.weekday_trips,
            s.weekday_frequency_departures,
            s.weekday_first.map(format_gtfs_time).unwrap_or_default(),
            s.weekday_last.map(format_gtfs_time).unwrap_or_default(),
            s.skipped_rows,
            f.terms
        );
    }
    // Every candidate has an outcome and a reason; feeds needing a key were
    // not downloaded.
    assert!(t.candidates.iter().all(|c| !c.reason.is_empty()));
    for c in t
        .candidates
        .iter()
        .filter(|c| c.entry.authentication_type != 0)
    {
        assert_eq!(c.outcome, FeedOutcome::NeedsAuthentication);
    }

    // CHECK: Green Mountain Transit (catalog mdb-629, listed under its former
    // name, CCTA) against the routes GMT publishes on its website.
    let gmt = t.feed("mdb-629").expect("the GMT feed is kept");
    assert!(
        gmt.summary
            .agency_names
            .iter()
            .any(|a| a == "Green Mountain Transit")
    );
    let feed_routes: BTreeSet<&str> = gmt
        .feed
        .routes
        .iter()
        .map(|r| r.short_name.as_str())
        .collect();
    let published: BTreeSet<&str> = GMT_PUBLISHED_ROUTES.iter().copied().collect();
    let missing_routes: Vec<&&str> = published.difference(&feed_routes).collect();
    let extra: Vec<String> = gmt
        .feed
        .routes
        .iter()
        .filter(|r| !published.contains(r.short_name.as_str()))
        .map(|r| format!("{} {}", r.short_name, r.long_name))
        .collect();
    println!(
        "   CHECK GMT routes: feed {} routes; GMT Schedules page lists {} numbered designations, all {} found in the feed: {}; feed routes not numbered on the page: {:?}",
        gmt.feed.routes.len(),
        published.len(),
        published.len() - missing_routes.len(),
        missing_routes.is_empty(),
        extra
    );
    assert!(
        missing_routes.is_empty(),
        "missing from the feed: {missing_routes:?}"
    );
    println!(
        "   GMT stops: {} stops and platforms in the feed, {} in the county; no independent published stop count was found",
        gmt.summary.stops, gmt.summary.stops_in_counties
    );

    // CHECK: one trip's stop times against the feed's own text. The first
    // trip of route 1 is read straight from stop_times.txt with a plain
    // split and an independent time parser.
    let gmt_zip = cache_root().join(&gmt.cache_path);
    let mut z = zip::ZipArchive::new(std::fs::File::open(&gmt_zip).unwrap()).unwrap();
    let mut text = String::new();
    z.by_name("stop_times.txt")
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    let r1 = gmt
        .feed
        .routes
        .iter()
        .position(|r| r.short_name == "1")
        .unwrap() as u32;
    let ti = gmt.feed.trips.iter().position(|t| t.route == r1).unwrap();
    let trip_id = gmt.feed.trips[ti].trip_id.clone();
    let mut lines = text.lines();
    let header: Vec<&str> = lines
        .next()
        .unwrap()
        .trim_start_matches('\u{feff}')
        .split(',')
        .collect();
    let col = |n: &str| header.iter().position(|h| *h == n).unwrap();
    let (c_trip, c_arr, c_dep, c_stop, c_seq) = (
        col("trip_id"),
        col("arrival_time"),
        col("departure_time"),
        col("stop_id"),
        col("stop_sequence"),
    );
    let secs = |s: &str| -> Option<u32> {
        if s.is_empty() {
            return None;
        }
        let v: Vec<u32> = s.split(':').map(|x| x.parse().unwrap()).collect();
        Some(v[0] * 3600 + v[1] * 60 + v[2])
    };
    let mut raw: Vec<(u32, String, Option<u32>, Option<u32>)> = lines
        .map(|l| l.split(',').collect::<Vec<&str>>())
        .filter(|f| f[c_trip] == trip_id)
        .map(|f| {
            (
                f[c_seq].parse().unwrap(),
                f[c_stop].to_string(),
                secs(f[c_arr]),
                secs(f[c_dep]),
            )
        })
        .collect();
    raw.sort_by_key(|x| x.0);
    let parsed: Vec<(u32, String, Option<u32>, Option<u32>)> = gmt
        .feed
        .stop_times_of(ti)
        .iter()
        .map(|st| {
            (
                st.stop_sequence,
                gmt.feed.stops[st.stop as usize].stop_id.clone(),
                st.arrival,
                st.departure,
            )
        })
        .collect();
    println!(
        "   CHECK trip {trip_id} (route 1): {} stop times in the text, {} parsed; first {:?}, last {:?}",
        raw.len(),
        parsed.len(),
        raw.first(),
        raw.last()
    );
    assert_eq!(parsed, raw);
    // Times past midnight in any kept feed are kept as published.
    let late = t
        .feeds
        .iter()
        .flat_map(|f| f.feed.stop_times.iter())
        .filter_map(|s| s.departure.or(s.arrival))
        .filter(|&x| x >= 24 * 3600)
        .count();
    println!("   stop times at or after 24:00:00 across kept feeds: {late}");

    // ------------------------------------------------------------ provenance
    let ledger = s1.take_ledger();
    let ids: BTreeSet<&str> = ledger
        .records
        .iter()
        .map(|r| r.dataset_id.as_str())
        .collect();
    for want in [
        "geofabrik-index",
        "osm-geofabrik-us-vermont",
        "osm-region",
        "mobilitydatabase-catalog",
        "gtfs-mdb-629",
        "tiger-county-us",
    ] {
        assert!(ids.contains(want), "ledger lacks {want}");
    }
    let verify = ledger.verify(s1.cache());
    let bad: Vec<_> = verify.iter().filter(|v| !v.ok).collect();
    println!(
        "   CHECK provenance: {} records, {} notices; re-hash matches for {} of {}",
        ledger.records.len(),
        ledger.notices.len(),
        verify.len() - bad.len(),
        verify.len()
    );
    assert!(bad.is_empty(), "{bad:?}");
    for rec in &ledger.records {
        assert!(!rec.license.is_empty() && !rec.attribution.is_empty() && !rec.vintage.is_empty());
        println!(
            "     {} [{:?}] vintage {} | {} bytes | license: {}",
            rec.dataset_id,
            rec.cache_status,
            rec.vintage,
            rec.size_bytes,
            rec.license.chars().take(90).collect::<String>()
        );
    }
    let osm_rec = ledger
        .records_for("osm-geofabrik-us-vermont")
        .next()
        .unwrap();
    assert_eq!(osm_rec.attribution, "\u{a9} OpenStreetMap contributors");
    assert!(osm_rec.license.contains("ODbL"));
    assert_eq!(osm_rec.vintage, src.data_timestamp_utc);
    let region_rec = ledger.records_for("osm-region").next().unwrap();
    println!(
        "   OSM region cache file: {} ({} bytes)",
        region_rec.cache_path, region_rec.size_bytes
    );
    for n in &ledger.notices {
        println!(
            "   notice [{:?}] {}: {}",
            n.severity, n.dataset_id, n.message
        );
    }

    // ---------------------------------------------------------------- pass 2
    let mut s2 = session(NetworkMode::Online);
    let p2 = run_pass(&mut s2);
    let st2 = s2.stats();
    println!(
        "== pass 2 (online, same cache): requests {}, bytes {}, files downloaded {}",
        st2.requests, st2.bytes_received, st2.files_downloaded
    );
    assert_eq!(st2.requests, 0, "a second online run must download nothing");
    assert!(
        s2.ledger()
            .records
            .iter()
            .all(|r| r.cache_status != CacheStatus::Downloaded)
    );

    // ---------------------------------------------------------------- pass 3
    let mut s3 = session(NetworkMode::Offline);
    let p3 = run_pass(&mut s3);
    println!("== pass 3 (offline): requests {}", s3.stats().requests);
    assert_eq!(s3.stats().requests, 0);
    for (name, p) in [("pass 2", &p2), ("pass 3 offline", &p3)] {
        assert_eq!(p.osm, p1.osm, "{name}: OSM");
        assert_eq!(p.transit, p1.transit, "{name}: transit");
    }
    let norm = |mut l: tm_data::Ledger| {
        for r in &mut l.records {
            r.cache_status = CacheStatus::Downloaded;
        }
        l.records
    };
    assert_eq!(
        norm(s3.take_ledger()),
        norm(ledger.clone()),
        "offline ledger records differ"
    );
    println!("   CHECK offline results and ledger identical to pass 1");
}

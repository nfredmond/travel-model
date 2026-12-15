//! Live checks of the region picker's data and of a data plan, using
//! Chittenden County, Vermont (state 50, county 007) as the worked example.
//!
//! Run with `cargo test -p tm-data --test live_region_picker -- --ignored --nocapture`.
//! The first run downloads about 10 MB (cartographic boundary files,
//! population estimates, NTAD MPO boundaries, the Gazetteer places file, and
//! the 2020 place-by-county list) into `<repo>/.cache/tm-data/main`, the
//! cache the other Chittenden live tests fill. The plan check expects those
//! tests to have run, and sends only listing reads and one-byte range
//! requests.
//!
//! Expected values are independent of this crate. Chittenden County RPC
//! "serves the region as the sole Metropolitan Planning Organization (MPO)
//! operating within Vermont" (https://www.ccrpcvt.org/about-us/commission/mpo/,
//! retrieved 2026-11-15), and its member municipalities, listed on
//! https://www.ccrpcvt.org/about-us/, all lie in Chittenden County. Burlington
//! lies wholly in Chittenden County.

use std::path::{Path, PathBuf};

use tm_data::gather::{self, StepState};
use tm_data::picker::HitKind;
use tm_data::provenance::CacheStatus;
use tm_data::{CancelFlag, CountyFips, DataSession, NetworkMode, Region, SessionOptions};

fn cache_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join(".cache")
        .join("tm-data")
        .join("main")
}

fn session(mode: NetworkMode) -> DataSession {
    let mut opts = SessionOptions::new(cache_root());
    opts.mode = mode;
    DataSession::new(opts).unwrap()
}

/// As the app's data screen opens it: cached files are checked by size, not
/// re-hashed.
fn plan_session(mode: NetworkMode) -> DataSession {
    let mut opts = SessionOptions::new(cache_root());
    opts.mode = mode;
    opts.verify_on_reuse = false;
    DataSession::new(opts).unwrap()
}

#[test]
#[ignore = "live: downloads about 10 MB from census.gov and services.arcgis.com on the first run"]
fn chittenden_picker_live() {
    let mut s = session(NetworkMode::Online);
    let p = s.picker_data().unwrap();
    println!("problems: {:?}", p.problems);
    assert!(p.problems.is_empty(), "{:?}", p.problems);
    for r in &p.ledger.records {
        println!(
            "   source: {} | {} | vintage {} | {} bytes | {:?}",
            r.dataset_id, r.title, r.vintage, r.size_bytes, r.cache_status
        );
    }
    let outlines = p.county_outlines.as_ref().unwrap();
    let map = p.map_counties.as_ref().unwrap();
    let pop = p.population.as_ref().unwrap();
    let mpos = p.mpos.as_ref().unwrap();
    let places = p.places.as_ref().unwrap();
    println!(
        "   counties: Gazetteer {} ({}), outlines {} at 5m ({}), map {} at 20m, population vintage {} ({} counties), \
         {} MPOs compiled {}, {} places ({}), 2020 place-by-county entries {}",
        p.counties.counties.len(),
        p.counties.year,
        outlines.areas.len(),
        outlines.year,
        map.areas.len(),
        pop.year,
        pop.by_county.len(),
        mpos.mpos.len(),
        mpos.compiled,
        places.places.len(),
        places.year,
        places.counties_2020.len()
    );
    // Every Gazetteer county has an outline, and the reverse.
    let gaz: Vec<String> = p.counties.counties.iter().map(|c| c.fips.geoid()).collect();
    let out: Vec<String> = outlines.areas.iter().map(|a| a.id.clone()).collect();
    let missing: Vec<&String> = gaz.iter().filter(|g| !out.contains(g)).collect();
    let extra: Vec<&String> = out.iter().filter(|g| !gaz.contains(g)).collect();
    println!(
        "   CHECK Gazetteer vs outline GEOIDs: {} missing, {} extra: {missing:?} {extra:?}",
        missing.len(),
        extra.len()
    );
    assert!(missing.is_empty() && extra.is_empty());

    let ch = p.county_facts("50007").unwrap();
    println!(
        "   Chittenden: population {:?} (vintage {}), land {} m2",
        ch.population, pop.year, ch.land_area_m2
    );
    assert!(ch.population.unwrap() > 150_000);

    // Search finds the county, the MPO, and the city.
    let hits = p.search("Chittenden", 8);
    println!("   search 'Chittenden': {hits:?}");
    assert_eq!(hits[0].kind, HitKind::County);
    assert_eq!(hits[0].id, "50007");
    let mpo = hits
        .iter()
        .find(|h| h.kind == HitKind::Mpo)
        .expect("CCRPC is found");

    let e = p.counties_for_mpo(&mpo.id).unwrap();
    for c in e.counties.iter().chain(&e.left_out) {
        println!(
            "   MPO {}: {} share {:?} ({})",
            mpo.label, c.geoid, c.share, c.reason
        );
    }
    let got: Vec<&str> = e.counties.iter().map(|c| c.geoid.as_str()).collect();
    println!("   CHECK CCRPC counties: {got:?} (expected [\"50007\"])");
    assert_eq!(got, vec!["50007"]);

    let burl = p
        .search("Burlington city vermont", 8)
        .into_iter()
        .find(|h| h.kind == HitKind::Place)
        .unwrap();
    let e = p.counties_for_place(&burl.id).unwrap();
    let got: Vec<&str> = e.counties.iter().map(|c| c.geoid.as_str()).collect();
    println!(
        "   CHECK Burlington city counties: {got:?}; {}",
        e.counties[0].reason
    );
    assert_eq!(got, vec!["50007"]);

    // Atlanta crosses county lines.
    let atl = p
        .search("Atlanta city georgia", 8)
        .into_iter()
        .find(|h| h.kind == HitKind::Place)
        .unwrap();
    let e = p.counties_for_place(&atl.id).unwrap();
    let got: Vec<String> = e
        .counties
        .iter()
        .map(|c| p.county_name(&c.geoid).unwrap())
        .collect();
    println!("   Atlanta city counties: {got:?}");
    assert!(got.len() >= 2);

    let gj = tm_data::picker::outlines_geojson(&map.areas, 4).to_string();
    println!("   map GeoJSON: {} bytes", gj.len());

    // A second session offline reads it all from the cache.
    let mut off = session(NetworkMode::Offline);
    let p2 = off.picker_data().unwrap();
    assert!(p2.problems.is_empty(), "{:?}", p2.problems);
    assert!(
        p2.ledger
            .records
            .iter()
            .all(|r| r.cache_status == CacheStatus::Reused)
    );
    assert_eq!(off.stats().requests, 0);
    println!(
        "   CHECK offline reload: {} records reused, 0 requests",
        p2.ledger.records.len()
    );
}

#[test]
#[ignore = "live: reads listings from census.gov and other publishers; expects the Chittenden cache"]
fn chittenden_plan_live() {
    let region = Region::new(
        "Chittenden County, Vermont",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap();
    let steps = gather::model_input_steps();
    let mut s = plan_session(NetworkMode::Online);
    let t0 = std::time::Instant::now();
    let mut last = t0;
    let p = gather::plan(&mut s, &steps, &region, &CancelFlag::new(), &mut |_, r| {
        println!(
            "   step {}: {:?} {:?} ({:.1} s)",
            r.id,
            r.state,
            r.error,
            last.elapsed().as_secs_f64()
        );
        last = std::time::Instant::now();
    });
    println!("   plan took {:.1} s", t0.elapsed().as_secs_f64());
    println!(
        "   plan: {} records, {} notices, {} files to download ({} bytes known, {} unknown); requests {}, files downloaded {}",
        p.ledger.records.len(),
        p.ledger.notices.len(),
        p.to_download.len(),
        p.known_bytes,
        p.unknown_sizes,
        s.stats().requests,
        s.stats().files_downloaded
    );
    for f in &p.to_download {
        println!(
            "   to download: {} | {} | {:?} | {:?}",
            f.what, f.url, f.size_bytes, f.size_note
        );
    }
    for n in &p.ledger.notices {
        println!(
            "   notice [{:?}] {}: {}",
            n.severity, n.dataset_id, n.message
        );
    }
    assert_eq!(
        s.stats().files_downloaded,
        0,
        "a plan downloads no data file"
    );
    assert!(
        p.steps.iter().all(|r| r.state != StepState::Failed),
        "{:?}",
        p.steps
    );
    for id in [
        "tiger-county",
        "tiger-bg",
        "acs-b11001",
        "lodes",
        "pums",
        "osm",
        "gtfs",
    ] {
        let st = p.steps.iter().find(|r| r.id == id).unwrap();
        assert_eq!(st.state, StepState::Ready, "{id} should be cached");
    }
    assert!(
        p.ledger
            .records
            .iter()
            .any(|r| r.dataset_id.starts_with("gtfs-"))
    );

    // Offline gives the same records and sends nothing.
    let mut off = plan_session(NetworkMode::Offline);
    let p2 = gather::plan(
        &mut off,
        &steps,
        &region,
        &CancelFlag::new(),
        &mut |_, _| {},
    );
    assert_eq!(off.stats().requests, 0);
    assert_eq!(p2.ledger.records.len(), p.ledger.records.len());
    println!(
        "   CHECK offline plan: same {} records, 0 requests",
        p2.ledger.records.len()
    );
}

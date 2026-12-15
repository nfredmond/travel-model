//! Live checks of the sources the zone system and land-use table use, for
//! Chittenden County, Vermont (state 50, county 007): 2020 blocks from
//! TIGER/Line, LODES workplace jobs, NCES public and private schools, and
//! IPEDS colleges.
//!
//! Run with `cargo test -p tm-data --test live_chittenden_zones -- --ignored --nocapture`.
//! Uses the shared cache `<repo>/.cache/tm-data/main`; the first run downloads
//! about 290 MB (the CCD membership file is about 210 MB). No API key.
//!
//! Independent figures below were computed on 2026-11-15 by reading the
//! published files with Python's standard library (csv, zipfile, and a dBase
//! reader), not with this crate.

use std::path::{Path, PathBuf};

use tm_data::lodes::LodesOptions;
use tm_data::schools::SchoolOptions;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};

/// From `tl_2026_50_tabblock20.dbf`: Chittenden County rows.
const BLOCKS: usize = 2_903;
const POP20: i64 = 168_323;
const HOUSING20: i64 = 73_085;
const BLOCKS_NO_LAND: usize = 155;
/// From `ef2024a.csv`: University of Vermont (UNITID 231174), EFALEVEL 21 and 41.
const UVM_FULL_TIME: i64 = 13_290;
const UVM_PART_TIME: i64 = 1_186;
/// From `ef2024a_dist.csv`: UVM, EFDELEV 1, EFDEEXC.
const UVM_DISTANCE_ONLY: i64 = 456;
/// From `EDGE_GEOCODE_PUBLICSCH_2425`: schools with STFIP 50 and county 007.
const EDGE_SCHOOLS: usize = 49;
/// From `pss2324_pu.csv`: schools with PSTANSI 50 and PCNTY 007, and the
/// sum of their P270, P280, P290, P300 (grades 9 to 12).
const PSS_SCHOOLS: usize = 19;
const PSS_GRADES_9_12: i64 = 174;
/// From `ccd_sch_052_2425_l_1a_073025.csv` (read with Info-ZIP `unzip`, which
/// decodes Deflate64, and Python's csv module) for the 49 EDGE school IDs:
/// "Subtotal 4 - By Grade" rows for Grade 9 to 12, and "Education Unit Total".
const CCD_GRADES_9_12: i64 = 6_166;
const CCD_ALL_GRADES: i64 = 20_894;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn region() -> Region {
    Region::new(
        "Chittenden County, Vermont",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap()
}

fn session(mode: NetworkMode) -> DataSession {
    let mut opts = SessionOptions::new(repo_root().join(".cache").join("tm-data").join("main"));
    opts.mode = mode;
    DataSession::new(opts).unwrap()
}

#[test]
#[ignore = "live: downloads about 290 MB from census.gov and nces.ed.gov on the first run"]
fn chittenden_zone_sources_live() {
    let r = region();
    let mut s = session(NetworkMode::Online);

    // 2020 blocks.
    let blocks = s.tiger_blocks(&r, YearChoice::Latest).unwrap();
    let no_land = blocks.blocks.iter().filter(|b| b.land_area_m2 == 0).count();
    println!(
        "   CHECK TIGER/Line {} TABBLOCK20: {} blocks (independent {BLOCKS}), POP20 {} ({POP20}), HOUSING20 {} ({HOUSING20}), no land {no_land} ({BLOCKS_NO_LAND})",
        blocks.year,
        blocks.blocks.len(),
        blocks.total_population(),
        blocks.total_housing_units()
    );
    assert_eq!(blocks.blocks.len(), BLOCKS);
    assert_eq!(blocks.total_population(), POP20);
    assert_eq!(blocks.total_housing_units(), HOUSING20);
    assert_eq!(no_land, BLOCKS_NO_LAND);

    // LODES workplace jobs: the workplace-only fetch gives the same table as
    // the full fetch.
    let w = s.lodes_workplace(&r, LodesOptions::default()).unwrap();
    let full = s.lodes(&r, LodesOptions::default()).unwrap();
    assert_eq!(w[0].wac_blocks, full.states[0].wac_blocks);
    assert_eq!(w[0].year, full.states[0].year);
    println!(
        "   CHECK LODES {} workplace-only fetch equals the full fetch: {} blocks, {} jobs",
        w[0].year,
        w[0].wac_blocks.rows.len(),
        w[0].wac_blocks.total("C000").unwrap()
    );

    // Schools.
    let opts = SchoolOptions {
        accept_nces_data_usage_agreement: true,
        ..SchoolOptions::default()
    };
    let t = std::time::Instant::now();
    let public = s.public_schools(&r, opts).unwrap();
    println!(
        "   public schools: CCD {} membership, EDGE {} locations, {} schools (independent {EDGE_SCHOOLS}), {} without membership, {:.1} s",
        public.membership_year,
        public.geocode_year,
        public.schools.len(),
        public.without_membership,
        t.elapsed().as_secs_f64()
    );
    if public.geocode_year == "2024-25" {
        assert_eq!(public.schools.len(), EDGE_SCHOOLS);
    }
    let g: i64 = public.schools.iter().filter_map(|x| x.grades_9_12).sum();
    let tot: i64 = public.schools.iter().filter_map(|x| x.total).sum();
    println!(
        "   CHECK public grades 9-12 {g} (independent {CCD_GRADES_9_12}), all grades {tot} ({CCD_ALL_GRADES})"
    );
    if public.membership_year == "2024-25" {
        assert_eq!((g, tot), (CCD_GRADES_9_12, CCD_ALL_GRADES));
    }
    for x in public
        .schools
        .iter()
        .filter(|x| x.grades_9_12.unwrap_or(0) > 0)
    {
        println!(
            "      {} {}: grades 9-12 {:?} of {:?}",
            x.id, x.name, x.grades_9_12, x.total
        );
    }
    let private = s.private_schools(&r, opts).unwrap();
    let pg: i64 = private.schools.iter().filter_map(|x| x.grades_9_12).sum();
    println!(
        "   CHECK private schools: PSS {}, {} schools (independent {PSS_SCHOOLS}), grades 9-12 {pg} ({PSS_GRADES_9_12})",
        private.survey_year,
        private.schools.len()
    );
    if private.survey_year == "2023-24" {
        assert_eq!((private.schools.len(), pg), (PSS_SCHOOLS, PSS_GRADES_9_12));
    }

    // Colleges.
    let c = s.colleges(&r, YearChoice::Latest).unwrap();
    println!(
        "   colleges: IPEDS fall {} ({}), {} institutions",
        c.fall_year,
        c.release,
        c.colleges.len()
    );
    for col in &c.colleges {
        println!(
            "      {} {} (sector {}): full-time {}, part-time {}, distance only {}, located {}",
            col.unitid,
            col.name,
            col.sector,
            col.full_time,
            col.part_time,
            col.exclusively_distance,
            col.location.is_some()
        );
    }
    let uvm = c.colleges.iter().find(|x| x.unitid == "231174").unwrap();
    if c.fall_year == 2024 {
        assert_eq!(
            (uvm.full_time, uvm.part_time, uvm.exclusively_distance),
            (UVM_FULL_TIME, UVM_PART_TIME, UVM_DISTANCE_ONLY)
        );
        println!(
            "   CHECK UVM fall 2024: full-time {UVM_FULL_TIME}, part-time {UVM_PART_TIME}, distance only {UVM_DISTANCE_ONLY} match the independent read"
        );
    }

    // Provenance for every new dataset.
    let ledger = s.ledger().clone();
    for id in [
        "tiger-tabblock20-50",
        "nces-ccd-membership-grades-9-12",
        "nces-edge-public-school-geocodes",
        "nces-pss-public-use",
        "nces-ipeds-hd",
        "nces-ipeds-ef-a",
        "nces-ipeds-ef-a-dist",
    ] {
        let rec = ledger
            .records_for(id)
            .next()
            .unwrap_or_else(|| panic!("ledger lacks {id}"));
        println!(
            "   ledger {id}: vintage {}, {} bytes, sha256 {}..., {:?}; {}",
            rec.vintage,
            rec.size_bytes,
            &rec.sha256[..12],
            rec.cache_status,
            rec.vintage_method
        );
        assert!(!rec.license.is_empty() && !rec.attribution.is_empty());
    }
    assert!(ledger.verify(s.cache()).iter().all(|v| v.ok));

    // Offline: the same answers from the cache, with no requests.
    let mut off = session(NetworkMode::Offline);
    assert_eq!(off.public_schools(&r, opts).unwrap(), public);
    assert_eq!(off.private_schools(&r, opts).unwrap(), private);
    assert_eq!(off.colleges(&r, YearChoice::Latest).unwrap(), c);
    assert_eq!(off.tiger_blocks(&r, YearChoice::Latest).unwrap(), blocks);
    assert_eq!(off.stats().requests, 0);
    println!("   CHECK offline: identical results, no requests");
}

//! Live fetch of the observed data the reality check compares the model
//! with, for Chittenden County, Vermont (state 50, county 007).
//!
//! Run with
//! `cargo test -p tm-data --test live_reality_check -- --ignored --nocapture --test-threads 1`.
//! The first run downloads about 70 MB into `<repo>/.cache/tm-data/main/`
//! (ACS tract extracts by range request, every other state's LODES aux file,
//! HPMS pages from geo.dot.gov, and NTD rows from data.transportation.gov).
//! No key is used.
//!
//! The checks compare figures across independent tables, not only that
//! parsing succeeds.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tm_data::acs::{AcsLevel, AcsOptions, AcsTable};
use tm_data::lodes::{LodesOptions, OdPart};
use tm_data::ntd::NtdMatchRule;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};

/// The county's household count in the 2020 to 2024 ACS (see live_chittenden.rs).
const CHITTENDEN_HOUSEHOLDS_2024: i64 = 71_456;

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

fn session() -> DataSession {
    let mut opts = SessionOptions::new(repo_root().join(".cache").join("tm-data").join("main"));
    opts.mode = NetworkMode::Online;
    DataSession::new(opts).unwrap()
}

fn county_value(t: &AcsTable, col: &str) -> i64 {
    t.estimate("0500000US50007", col)
        .and_then(|v| v.as_int())
        .unwrap_or_else(|| panic!("{} has no county value for {col}", t.table_id))
}

fn print_county(t: &AcsTable) {
    println!(
        "== ACS {} {} ({}), universe: {}",
        t.table_id,
        t.title,
        t.vintage.describe(),
        t.universe
    );
    println!("   obtained by: {}", t.obtained_by);
    let total = county_value(t, &t.columns[0].id) as f64;
    for (i, c) in t.columns.iter().enumerate() {
        let row = t.row("0500000US50007").unwrap();
        let (Some(e), m) = (row.estimates[i].as_int(), row.moes[i].as_int()) else {
            continue;
        };
        println!(
            "   {:<12} {:<60} {:>9} +/- {:>6}  {:>6.2}%",
            c.id,
            format!("{}{}", "  ".repeat(c.indent as usize), c.label),
            e,
            m.map(|m| m.to_string()).unwrap_or_default(),
            100.0 * e as f64 / total
        );
    }
    println!(
        "   tracts with rows: {}",
        t.rows_at(AcsLevel::Tract).count()
    );
}

#[test]
#[ignore = "live: downloads about 70 MB on the first run; run with --ignored"]
fn chittenden_observed_data_live() {
    let mut s = session();
    let r = region();

    // ---------------------------------------------------------------- ACS
    let tables = ["B25044", "B08301", "B08303", "B08013"];
    let acs = s
        .acs_tract_tables(&r, &tables, AcsOptions::default())
        .unwrap();
    for t in &acs.tables {
        print_county(t);
    }
    let b25044 = acs.table("B25044").unwrap();
    let b08301 = acs.table("B08301").unwrap();
    let b08303 = acs.table("B08303").unwrap();
    let b08013 = acs.table("B08013").unwrap();
    // Independent check 1: households in B25044 equal the county total
    // confirmed from the Census Data API in another test.
    assert_eq!(
        county_value(b25044, "B25044_001"),
        CHITTENDEN_HOUSEHOLDS_2024
    );
    // Independent check 2: B08303's universe is workers who did not work
    // from home, so it equals B08301's total minus "Worked from home".
    let wfh_col = b08301
        .columns
        .iter()
        .find(|c| c.label.to_ascii_lowercase().starts_with("worked from home"))
        .expect("B08301 has a worked-from-home column")
        .id
        .clone();
    let commuters = county_value(b08301, "B08301_001") - county_value(b08301, &wfh_col);
    assert_eq!(county_value(b08303, "B08303_001"), commuters);
    println!(
        "   CHECK: B08303 total {} equals B08301 total minus worked from home ({})",
        county_value(b08303, "B08303_001"),
        commuters
    );
    println!(
        "   mean travel time to work (B08013 aggregate / B08303 total): {:.1} minutes",
        county_value(b08013, "B08013_001") as f64 / commuters as f64
    );
    // Tracts of each count table sum to the county (estimates add). B08013
    // is an aggregate whose tract cells can carry the Census Bureau's
    // negative annotation codes; those are counted and left out.
    for t in [b25044, b08301, b08303, b08013] {
        let c = t.columns[0].id.clone();
        let i = t.column(&c).unwrap();
        let vals: Vec<i64> = t
            .rows_at(AcsLevel::Tract)
            .map(|row| row.estimates[i].as_int().unwrap_or(0))
            .collect();
        let coded = vals.iter().filter(|v| **v < 0).count();
        let sum: i64 = vals.iter().filter(|v| **v >= 0).sum();
        if coded == 0 {
            assert_eq!(
                sum,
                county_value(t, &c),
                "{} tracts sum to the county",
                t.table_id
            );
        } else {
            println!(
                "   {}: {coded} tract(s) carry an annotation code instead of a value; the other tracts sum to {sum} \
                 against the county's {}",
                t.table_id,
                county_value(t, &c)
            );
        }
    }
    println!("   CHECK: tract estimates of the count tables sum to the county estimate");

    // -------------------------------------------------------------- LODES
    let lodes = s.lodes(&r, LodesOptions::default()).unwrap();
    let vt = &lodes.states[0];
    let s0 = vt.od.column("S000").unwrap();
    let mut both = 0i64;
    let mut home_in_work_out_state = 0i64;
    let mut work_in_home_out_state = 0i64;
    let mut work_in_home_other_state = 0i64;
    for f in &vt.od.flows {
        let h = r.contains_geoid(&f.h_geocode);
        let w = r.contains_geoid(&f.w_geocode);
        let v = f.values[s0];
        match (f.part, h, w) {
            (OdPart::Main, true, true) => both += v,
            (OdPart::Main, true, false) => home_in_work_out_state += v,
            (OdPart::Main, false, true) => work_in_home_out_state += v,
            (OdPart::Aux, _, true) => work_in_home_other_state += v,
            _ => {}
        }
    }
    let rac = vt.rac_blocks.total("C000").unwrap();
    let wac = vt.wac_blocks.total("C000").unwrap();
    let t0 = std::time::Instant::now();
    let out = s.lodes_outbound(&r, &lodes).unwrap();
    let outbound: i64 = out.states.iter().map(|x| x.jobs_from_region).sum();
    println!(
        "== LODES {} ({}, {}), Chittenden County",
        vt.year,
        vt.release_format,
        vt.job_type.describe()
    );
    println!("   jobs held by residents (RAC C000):            {rac:>8}");
    println!(
        "     work in the county (OD main):               {both:>8}  ({:.1}%)",
        100.0 * both as f64 / rac as f64
    );
    println!(
        "     work elsewhere in Vermont (OD main):        {home_in_work_out_state:>8}  ({:.1}%)",
        100.0 * home_in_work_out_state as f64 / rac as f64
    );
    println!(
        "     work in other states (other states' aux):   {outbound:>8}  ({:.1}%)   [{} files read in {:.1} s]",
        100.0 * outbound as f64 / rac as f64,
        out.states.iter().filter(|x| x.year.is_some()).count(),
        t0.elapsed().as_secs_f64()
    );
    let mut by_state: Vec<(&str, i64)> = out
        .states
        .iter()
        .filter(|x| x.jobs_from_region > 0)
        .map(|x| (x.usps.as_str(), x.jobs_from_region))
        .collect();
    by_state.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    println!("       largest: {:?}", &by_state[..by_state.len().min(8)]);
    for x in out.earlier_years() {
        println!("       earlier year used: {} {:?}", x.usps, x.year);
    }
    for x in out.missing() {
        println!("       no aux file: {}", x.usps);
    }
    println!("   jobs located in the county (WAC C000):         {wac:>8}");
    println!(
        "     held by county residents:                  {both:>8}  ({:.1}%)",
        100.0 * both as f64 / wac as f64
    );
    println!(
        "     held by other Vermont residents:            {work_in_home_out_state:>8}  ({:.1}%)",
        100.0 * work_in_home_out_state as f64 / wac as f64
    );
    println!(
        "     held by residents of other states:          {work_in_home_other_state:>8}  ({:.1}%)",
        100.0 * work_in_home_other_state as f64 / wac as f64
    );
    // Independent check 3: jobs located in the county from the OD files
    // equal the WAC total.
    assert_eq!(
        both + work_in_home_out_state + work_in_home_other_state,
        wac
    );
    println!("   CHECK: OD flows into the county sum to the WAC total");
    // Check 4: residents' jobs from the OD files of every state against the
    // RAC total. Reported, with the gap, not asserted equal.
    let od_resident = both + home_in_work_out_state + outbound;
    println!(
        "   CHECK: residents' jobs from all states' OD files {od_resident} vs RAC {rac} (difference {})",
        rac - od_resident
    );
    assert!(
        out.flows
            .flows
            .iter()
            .all(|f| f.part == OdPart::Aux && r.contains_geoid(&f.h_geocode))
    );

    // --------------------------------------------------------------- HPMS
    let hp = s.hpms(&r, YearChoice::Latest).unwrap();
    for st in &hp.states {
        println!(
            "== HPMS {} data year {}: {} sections in the county from {}",
            st.state.usps(),
            st.data_year,
            st.sections.len(),
            st.service_url
        );
        let mut by_fs: BTreeMap<(u8, u8), (usize, f64, f64)> = BTreeMap::new();
        for sec in st.counted() {
            let len = sec.section_length_mi.unwrap_or(0.0);
            let e = by_fs
                .entry((sec.f_system.unwrap_or(0), sec.facility_type.unwrap_or(0)))
                .or_default();
            e.0 += 1;
            e.1 += len;
            e.2 += len * sec.aadt.unwrap_or(0) as f64;
        }
        let (mut n, mut mi, mut vmt) = (0usize, 0.0, 0.0);
        println!("   functional system / facility type: sections with AADT, miles, daily VMT");
        for ((fs, ft), (c, l, v)) in &by_fs {
            println!("   F{fs} T{ft}: {c:>5} {l:>8.2} mi {v:>12.0}");
            n += c;
            mi += l;
            vmt += v;
        }
        println!("   total: {n} sections with AADT, {mi:.1} miles, {vmt:.0} vehicle miles per day");
        let mut by_year: BTreeMap<String, usize> = BTreeMap::new();
        for sec in st.counted() {
            *by_year
                .entry(format!(
                    "{} {}",
                    sec.aadt_value_text.clone().unwrap_or_default(),
                    sec.aadt_value_date
                        .clone()
                        .unwrap_or_default()
                        .get(..4)
                        .unwrap_or("")
                ))
                .or_default() += 1;
        }
        println!("   AADT value text and date year (state use): {by_year:?}");
        assert!(n > 1000, "the county has more than 1,000 counted sections");
    }

    // ---------------------------------------------------------------- NTD
    let ntd = s.ntd(&r, YearChoice::Latest).unwrap();
    println!(
        "== NTD report year {} (agency list {}), datasets: {}; {}",
        ntd.report_year, ntd.agency_list_year, ntd.service_dataset, ntd.agency_dataset
    );
    for m in &ntd.agencies {
        let a = &m.agency;
        let weekday: i64 = ntd
            .service
            .iter()
            .filter(|x| x.ntd_id == a.ntd_id && x.time_period == "Average Typical Weekday")
            .filter_map(|x| x.upt)
            .sum();
        let annual: i64 = ntd
            .service
            .iter()
            .filter(|x| x.ntd_id == a.ntd_id && x.time_period == "Annual Total")
            .filter_map(|x| x.upt)
            .sum();
        println!(
            "   {} {} ({}), {}, {}; UZA {:?}; service area population {:?}: annual UPT {annual}, typical weekday UPT {weekday}",
            if m.rule == NtdMatchRule::HeadquartersInRegion {
                "COUNTED"
            } else {
                "NEARBY "
            },
            a.name,
            a.ntd_id,
            a.city.clone().unwrap_or_default(),
            a.reporter_type.clone().unwrap_or_default(),
            a.uza_name,
            a.service_area_population
        );
        for x in ntd
            .service
            .iter()
            .filter(|x| x.ntd_id == a.ntd_id && x.time_period == "Average Typical Weekday")
        {
            println!(
                "      {} {:<20} {} weekday UPT {:?} on {:?} days",
                x.mode,
                x.mode_name.clone().unwrap_or_default(),
                x.type_of_service,
                x.upt,
                x.days_operated
            );
        }
    }
    println!("   unplaced reporters: {}", ntd.unplaced.len());
    assert!(ntd.counted().count() >= 1);

    // ------------------------------------------------------------- ledger
    let l = s.ledger();
    println!(
        "== ledger: {} records, {} notices",
        l.records.len(),
        l.notices.len()
    );
    for rec in l.records.iter().filter(|r| {
        r.dataset_id.starts_with("hpms")
            || r.dataset_id.starts_with("ntd")
            || r.dataset_id.starts_with("acs5-sf-b08")
    }) {
        println!(
            "   {} | {} | {} | {}",
            rec.dataset_id, rec.vintage, rec.title, rec.source_url
        );
    }
    for n in &l.notices {
        if n.dataset_id.starts_with("hpms")
            || n.dataset_id.starts_with("ntd")
            || n.dataset_id.starts_with("lodes8-out")
        {
            println!("   notice {}: {}", n.dataset_id, n.message);
        }
    }
}

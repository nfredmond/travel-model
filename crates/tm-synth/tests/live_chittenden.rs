//! Live synthesis of Chittenden County, Vermont (state 50, county 007), one
//! zone per block group.
//!
//! Run with `cargo test -p tm-synth --test live_chittenden -- --ignored --nocapture`.
//! It reads the Census files already cached under `<repo>/.cache/tm-data/main`
//! by `crates/tm-data/tests/live_chittenden.rs` (ACS national tables, PUMS,
//! TIGER/Line) and downloads, once, the 2020 tract to PUMA file (1.7 MB),
//! the Vermont 2020 redistricting file (3.5 MB), and the BLS CPI-U file
//! (2.7 MB). It needs no Census API key.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_data::acs::{AcsLevel, AcsOptions, AcsValue};
use tm_data::cpi::BUILTIN_CPI_U;
use tm_data::tiger::TigerLayer;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};
use tm_synth::{PrepareOptions, SynthOptions, prepare, synthesize};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn session() -> DataSession {
    let mut o = SessionOptions::new(repo_root().join(".cache").join("tm-data").join("main"));
    o.mode = NetworkMode::Online;
    DataSession::new(o).unwrap()
}

fn region() -> Region {
    Region::new(
        "Chittenden County, Vermont",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap()
}

fn county_estimate(s: &mut DataSession, table: &str, col: &str) -> i64 {
    let d = s
        .acs_tables(&region(), &[table], AcsOptions::default())
        .unwrap();
    d.table(table)
        .unwrap()
        .estimate("0500000US50007", col)
        .and_then(AcsValue::as_int)
        .unwrap()
}

#[test]
#[ignore = "live: reads cached Census files and downloads about 8 MB the first time"]
fn chittenden_county_synthesis() {
    let mut s = session();
    let r = region();

    // Zones: the county's block groups, in GEOID order.
    let t0 = Instant::now();
    let bgs = s
        .tiger_boundaries(TigerLayer::BlockGroup, &r, YearChoice::Latest)
        .unwrap();
    let mut zones: Vec<String> = bgs.features.iter().map(|f| f.geoid.clone()).collect();
    zones.sort();
    let tracts = s
        .tiger_boundaries(TigerLayer::Tract, &r, YearChoice::Latest)
        .unwrap();
    println!(
        "zones: {} block groups in {} tracts (TIGER/Line, {})",
        zones.len(),
        tracts.features.len(),
        s.ledger().records_for("tiger-bg").next().unwrap().vintage
    );

    // Independent checks on the new fetchers.
    let tp = s.tract_puma(&r).unwrap();
    assert_eq!(
        tp.tract_to_puma.len(),
        tracts.features.len(),
        "the tract to PUMA file and TIGER/Line list the same tracts"
    );
    for t in &tracts.features {
        assert!(
            tp.puma_of_tract(&t.geoid).is_some(),
            "{} has no PUMA",
            t.geoid
        );
    }
    println!("PUMAs: {:?}", tp.pumas());
    let cpi = s
        .cpi_u(&BUILTIN_CPI_U.iter().map(|&(y, _)| y).collect::<Vec<_>>())
        .unwrap();
    for &(y, v) in &BUILTIN_CPI_U {
        assert_eq!(cpi.value(y), Some(v), "built-in CPI-U for {y} matches BLS");
    }
    let tr = s
        .acs_tract_tables(&r, &["B08202"], AcsOptions::default())
        .unwrap();
    let b08202 = tr.table("B08202").unwrap();
    assert_eq!(
        b08202.rows_at(AcsLevel::Tract).count(),
        tracts.features.len(),
        "B08202 has a row for every tract"
    );
    let tract_hh: i64 = b08202
        .rows_at(AcsLevel::Tract)
        .map(|row| row.estimates[0].as_int().unwrap())
        .sum();
    let county_hh = county_estimate(&mut s, "B11001", "B11001_001");
    let county_pop = county_estimate(&mut s, "B01001", "B01001_001");
    println!(
        "ACS 2020 to 2024: county households {county_hh}, population {county_pop}; B08202 tract households sum {tract_hh}"
    );

    // Synthesis.
    let t1 = Instant::now();
    let p = prepare(&mut s, &r, &zones, &PrepareOptions::default()).unwrap();
    let t_prep = t1.elapsed();
    let opts = SynthOptions {
        seed: 1,
        income_factor_to_2000: Some(p.income_factor_to_2000),
        ..SynthOptions::default()
    };
    let t2 = Instant::now();
    let a = synthesize(&p.seed, &p.controls, &opts).unwrap();
    let t_synth = t2.elapsed();
    println!(
        "runtime: prepare {:.1} s (inputs cached), synthesize {:.1} s, total since start {:.1} s",
        t_prep.as_secs_f64(),
        t_synth.as_secs_f64(),
        t0.elapsed().as_secs_f64()
    );
    println!(
        "seed: {} PUMS units in {} groups; {} used; most copies of one record {}",
        a.stats.seed_units,
        a.stats.seed_groups,
        a.stats.seed_units_used,
        a.stats.max_copies_of_one_record
    );

    // Totals against the ACS.
    let hh: u64 = a.zone_totals.iter().map(|t| t.households).sum();
    let gq: u64 = a.zone_totals.iter().map(|t| t.gq_persons).sum();
    let persons: u64 = a.zone_totals.iter().map(|t| t.persons).sum();
    let hh_persons: u64 = a.zone_totals.iter().map(|t| t.household_persons).sum();
    let target_hh: f64 = p
        .controls
        .zone_targets
        .iter()
        .map(|z| z[p.controls.households])
        .sum();
    println!(
        "households {hh} (ACS county {county_hh}, sum of block groups {target_hh}); group quarters persons {gq} \
         (controls {}, 2020 Census {}); persons {persons} (household persons {hh_persons}); ACS county population \
         {county_pop} less 2020 institutional {} = {}",
        p.noninstitutional_gq_controlled,
        p.noninstitutional_gq_2020,
        p.institutional_gq_omitted_2020,
        county_pop - p.institutional_gq_omitted_2020
    );
    assert_eq!(
        hh as f64, target_hh,
        "households match the block-group controls exactly"
    );
    assert_eq!(hh as i64, county_hh, "block groups add to the county");
    assert_eq!(gq as f64, p.noninstitutional_gq_controlled);
    for (zi, t) in a.zone_totals.iter().enumerate() {
        assert_eq!(
            t.households as f64,
            p.controls.zone_targets[zi][p.controls.households].round(),
            "zone {}",
            t.geoid
        );
    }
    let pop_target = (county_pop - p.institutional_gq_omitted_2020) as f64;
    let pop_diff = (persons as f64 - pop_target) / pop_target * 100.0;
    println!("persons vs ACS less institutional: {pop_diff:+.2} percent");
    assert!(pop_diff.abs() < 3.0);

    // Person types.
    let mut ptype: BTreeMap<u8, u64> = BTreeMap::new();
    for pr in &a.persons {
        *ptype.entry(pr.ptype).or_default() += 1;
    }
    let names = [
        "",
        "full-time worker",
        "part-time worker",
        "university student",
        "non-working adult",
        "non-working senior",
        "driving-age student",
        "non-driving-age student",
        "preschool child",
    ];
    println!("person types:");
    for (k, v) in &ptype {
        println!(
            "  {k} {:<24} {v:>8} {:>6.2} percent",
            names[*k as usize],
            *v as f64 / persons as f64 * 100.0
        );
    }
    let mut veh: BTreeMap<i64, u64> = BTreeMap::new();
    for h in a.households.iter().filter(|h| h.gqtype == 0) {
        *veh.entry(h.vehicles.map_or(-9, i64::from).min(4))
            .or_default() += 1;
    }
    println!("households by PUMS vehicles (4 = 4 or more): {veh:?}");
    println!("{}", a.fit.to_text());
    for n in &a.notices {
        println!("notice [{:?}] {}", n.severity, n.message);
    }
    for n in &p.notices {
        println!("notice [{:?}] {}", n.severity, n.message);
    }

    // Same seed, same tables; another seed, different tables.
    let b = synthesize(&p.seed, &p.controls, &opts).unwrap();
    assert!(a == b, "same seed gives identical output");
    let c = synthesize(
        &p.seed,
        &p.controls,
        &SynthOptions {
            seed: 2,
            ..opts.clone()
        },
    )
    .unwrap();
    assert!(
        a.households != c.households,
        "another seed gives different households"
    );
    let differ = a
        .households
        .iter()
        .zip(&c.households)
        .filter(|(x, y)| x.serialno != y.serialno)
        .count();
    println!(
        "seed 2 vs seed 1: {differ} of {} household rows draw a different PUMS record",
        a.households.len()
    );

    let out = std::env::temp_dir().join("tm-synth-chittenden");
    tm_synth::write_all(&a, &out, tm_synth::CsvOptions::default()).unwrap();
    println!("wrote {}", out.display());
}

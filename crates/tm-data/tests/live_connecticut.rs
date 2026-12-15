//! Live check of every source that is coded with Connecticut's former
//! counties, for the Northeastern Connecticut Planning Region (state 09,
//! county 150): 2020 blocks, LODES jobs and flows, the tract to PUMA file,
//! the 2020 redistricting file, residents who work in other states, and
//! HPMS sections. The region is named by its current code, and each reader
//! converts the former codes with the LODES block crosswalk (see
//! `tm_data::county_change`).
//!
//! Run with `cargo test -p tm-data --test live_connecticut -- --ignored --nocapture`.
//! Uses the cache `<repo>/.cache/tm-data/connecticut`; the first run
//! downloads about 250 MB (the national county boundary file is about
//! 80 MB, and every other state's LODES aux file is read). No API key.
//!
//! Independent figures below were computed on 2026-11-15 by reading the
//! published files with Python's standard library (csv, gzip, zipfile, and
//! a dBase reader), not with this crate. Each 2020 block was placed by the
//! `cty` column of `ct_xwalk.csv.gz` (LODES 8.5, data vintage 20261014_0725).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tm_data::lodes::{LodesOptions, OdPart};
use tm_data::tiger::TigerLayer;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};

/// From `tl_2026_09_tabblock20.dbf`: the 2,514 blocks the crosswalk places
/// in planning region 09150 (former counties 09011, 09013, and 09015).
const BLOCKS: usize = 2_514;
const POP20: i64 = 95_348;
const HOUSING20: i64 = 41_439;
/// From `tl_2026_09_bg.dbf` and `tl_2026_09_tract.dbf`: GEOID starts 09150.
const BLOCK_GROUPS: usize = 83;
const TRACTS: usize = 26;
/// From `ct_wac_S000_JT00_2024.csv.gz` and `ct_rac_S000_JT00_2024.csv.gz`: C000.
const WAC_JOBS_2024: i64 = 28_129;
const RAC_JOBS_2024: i64 = 45_403;
/// From `ct_od_main_JT00_2024.csv.gz` and `ct_od_aux_JT00_2024.csv.gz`: S000.
const LIVE_AND_WORK_INSIDE: i64 = 16_260;
const LIVE_INSIDE_WORK_ELSEWHERE_IN_STATE: i64 = 17_732;
const WORK_INSIDE_LIVE_ELSEWHERE_IN_STATE: i64 = 8_268;
const WORK_INSIDE_LIVE_OUT_OF_STATE: i64 = 3_601;
/// From the other 50 states' `_od_aux_JT00_` files: S000 with the home in
/// the region. 2024 files, and the older Alaska (2016) and Michigan (2021)
/// files.
const WORK_OUT_OF_STATE_2024: i64 = 11_411;
const WORK_OUT_OF_STATE_EARLIER: i64 = 2;
/// From `ct2020.pl.zip`: POP100 and P0050001 summed over the region's blocks.
const GROUP_QUARTERS_2020: i64 = 1_752;
/// From `2020_Census_Tract_to_2020_PUMA.txt`: the one PUMA of the region's tracts.
const PUMA: &str = "20301";
/// From `HPMS_FULL_CT_2025`: sections with `county_id` 11, 13, or 15.
const HPMS_FORMER_COUNTY_SECTIONS: usize = 18_277;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn region() -> Region {
    Region::new(
        "Northeastern Connecticut Planning Region",
        [CountyFips::new("09", "150").unwrap()],
    )
    .unwrap()
}

fn session(mode: NetworkMode) -> DataSession {
    let mut opts = SessionOptions::new(
        repo_root()
            .join(".cache")
            .join("tm-data")
            .join("connecticut"),
    );
    opts.mode = mode;
    DataSession::new(opts).unwrap()
}

#[test]
#[ignore = "live: downloads about 250 MB from census.gov, lehd.ces.census.gov, and geo.dot.gov on the first run"]
fn northeastern_connecticut_sources_live() {
    let r = region();
    let mut s = session(NetworkMode::Online);

    // The crosswalk and its notice.
    let xw = s.code_crosswalk(&r).unwrap();
    let former: Vec<String> = xw.counties_2020("09150").into_iter().collect();
    println!(
        "   CHECK crosswalk: {} blocks, former counties of 09150 {:?}",
        xw.block_count(),
        former
    );
    assert_eq!(xw.block_count(), 49_926);
    assert_eq!(former, ["09011", "09013", "09015"]);
    assert_eq!(xw.tracts_2020("09150").len(), TRACTS);
    let notice = s
        .ledger()
        .notices
        .iter()
        .find(|n| n.dataset_id == "county-codes-ct")
        .expect("a notice about the two sets of county codes")
        .message
        .clone();
    println!("   NOTICE {notice}");
    assert!(notice.contains("two sets of county codes"), "{notice}");
    assert!(notice.contains("ct_xwalk.csv.gz"), "{notice}");

    // 2020 blocks, under current codes, against the block-group boundaries.
    let bgs = s
        .tiger_boundaries(TigerLayer::BlockGroup, &r, YearChoice::Latest)
        .unwrap();
    let tracts = s
        .tiger_boundaries(TigerLayer::Tract, &r, YearChoice::Latest)
        .unwrap();
    let blocks = s.tiger_blocks(&r, YearChoice::Year(bgs.year)).unwrap();
    println!(
        "   CHECK TIGER/Line {}: {} block groups ({BLOCK_GROUPS}), {} tracts ({TRACTS}), {} blocks ({BLOCKS}), POP20 {} ({POP20}), HOUSING20 {} ({HOUSING20})",
        bgs.year,
        bgs.features.len(),
        tracts.features.len(),
        blocks.blocks.len(),
        blocks.total_population(),
        blocks.total_housing_units()
    );
    assert_eq!(bgs.features.len(), BLOCK_GROUPS);
    assert_eq!(tracts.features.len(), TRACTS);
    assert_eq!(blocks.blocks.len(), BLOCKS);
    assert_eq!(blocks.total_population(), POP20);
    assert_eq!(blocks.total_housing_units(), HOUSING20);
    // Every block is in a block group of the boundary file, and every
    // block group has blocks.
    let bg_ids: BTreeSet<&str> = bgs.features.iter().map(|f| f.geoid.as_str()).collect();
    let from_blocks: BTreeSet<&str> = blocks.blocks.iter().map(|b| &b.geoid[..12]).collect();
    assert_eq!(from_blocks, bg_ids);

    // LODES jobs and flows.
    let wp = s.lodes_workplace(&r, LodesOptions::default()).unwrap();
    let lodes = s.lodes(&r, LodesOptions::default()).unwrap();
    assert_eq!(lodes.states.len(), 1);
    let ct = &lodes.states[0];
    assert_eq!(ct.year, 2024, "the independent figures are for 2024");
    let wac = ct.wac_blocks.total("C000").unwrap();
    let rac = ct.rac_blocks.total("C000").unwrap();
    let inside = |g: &str| r.contains_geoid(g);
    let flows = |part: OdPart, w_in: bool, h_in: bool| {
        ct.od
            .total_where("S000", |f| {
                f.part == part && inside(&f.w_geocode) == w_in && inside(&f.h_geocode) == h_in
            })
            .unwrap()
    };
    let (both, out_ct, in_ct, in_other) = (
        flows(OdPart::Main, true, true),
        flows(OdPart::Main, false, true),
        flows(OdPart::Main, true, false),
        flows(OdPart::Aux, true, false),
    );
    println!(
        "   CHECK LODES {}: WAC jobs {wac} ({WAC_JOBS_2024}), RAC jobs {rac} ({RAC_JOBS_2024}), live and work inside {both} ({LIVE_AND_WORK_INSIDE}), live inside and work elsewhere in Connecticut {out_ct} ({LIVE_INSIDE_WORK_ELSEWHERE_IN_STATE}), work inside and live elsewhere in Connecticut {in_ct} ({WORK_INSIDE_LIVE_ELSEWHERE_IN_STATE}), work inside and live out of state {in_other} ({WORK_INSIDE_LIVE_OUT_OF_STATE})",
        ct.year
    );
    assert_eq!(wac, WAC_JOBS_2024);
    assert_eq!(wp[0].wac_blocks, ct.wac_blocks);
    assert_eq!(rac, RAC_JOBS_2024);
    assert_eq!(both, LIVE_AND_WORK_INSIDE);
    assert_eq!(out_ct, LIVE_INSIDE_WORK_ELSEWHERE_IN_STATE);
    assert_eq!(in_ct, WORK_INSIDE_LIVE_ELSEWHERE_IN_STATE);
    assert_eq!(in_other, WORK_INSIDE_LIVE_OUT_OF_STATE);
    // Jobs in the region are held by someone: the flows add up to the WAC.
    assert_eq!(both + in_ct + in_other, wac);
    // Every job block is one of the region's blocks.
    let block_ids: BTreeSet<&str> = blocks.blocks.iter().map(|b| b.geoid.as_str()).collect();
    assert!(
        ct.wac_blocks
            .rows
            .iter()
            .all(|row| block_ids.contains(row.geocode.as_str()))
    );
    assert_eq!(ct.crosswalk.rows.len(), BLOCKS);

    // Residents who work in other states.
    let out = s.lodes_outbound(&r, &lodes).unwrap();
    println!(
        "   CHECK other states' aux files: residents who work out of state {} ({WORK_OUT_OF_STATE_2024}), from earlier years {} ({WORK_OUT_OF_STATE_EARLIER})",
        out.jobs_same_year(),
        out.jobs_earlier_years()
    );
    assert_eq!(out.jobs_same_year(), WORK_OUT_OF_STATE_2024);
    assert_eq!(out.jobs_earlier_years(), WORK_OUT_OF_STATE_EARLIER);
    // Every resident's job is somewhere: inside, elsewhere in the state, or
    // in another state.
    assert_eq!(both + out_ct + out.jobs_same_year(), rac);

    // Tract to PUMA.
    let tp = s.tract_puma(&r).unwrap();
    let pumas: Vec<(String, String)> = tp.pumas().into_iter().collect();
    println!(
        "   CHECK tract to PUMA: {} tracts ({TRACTS}), PUMAs {pumas:?}",
        tp.tract_to_puma.len()
    );
    assert_eq!(tp.tract_to_puma.len(), TRACTS);
    assert_eq!(pumas, [("09".to_string(), PUMA.to_string())]);
    for f in &bgs.features {
        assert_eq!(tp.puma_of_block_group(&f.geoid), Some(PUMA), "{}", f.geoid);
    }

    // 2020 group quarters.
    let gq = s.group_quarters_2020(&r).unwrap();
    let gq_total: i64 = gq.block_groups.values().map(|g| g.gq_total).sum();
    let gq_pop: i64 = gq.block_groups.values().map(|g| g.total_population).sum();
    println!(
        "   CHECK 2020 redistricting file: {} block groups ({BLOCK_GROUPS}), population {gq_pop} ({POP20}), group quarters {gq_total} ({GROUP_QUARTERS_2020})",
        gq.block_groups.len()
    );
    let gq_ids: BTreeSet<&str> = gq.block_groups.keys().map(String::as_str).collect();
    assert_eq!(gq_ids, bg_ids);
    assert_eq!(gq_pop, POP20);
    assert_eq!(gq_total, GROUP_QUARTERS_2020);

    // HPMS: read by former county, kept by the region's boundary.
    let hp = s.hpms(&r, YearChoice::Latest).unwrap();
    let st = &hp.states[0];
    let counties: BTreeSet<u16> = st.sections.iter().filter_map(|x| x.county_id).collect();
    let note = s
        .ledger()
        .notices
        .iter()
        .find(|n| n.dataset_id == "hpms-ct" && n.message.contains("former counties"))
        .expect("a notice about the former counties")
        .message
        .clone();
    println!(
        "   CHECK HPMS {}: {} sections kept, {} with a count, former counties {counties:?}",
        st.data_year,
        st.sections.len(),
        st.counted().count()
    );
    println!("   NOTICE {note}");
    assert!(!st.sections.is_empty());
    assert!(st.counted().count() > 0);
    assert!(st.sections.len() < HPMS_FORMER_COUNTY_SECTIONS);
    assert!(
        counties.iter().all(|c| [11, 13, 15].contains(c)),
        "{counties:?}"
    );
    if st.data_year == 2025 {
        assert!(
            note.contains(&format!("read the {HPMS_FORMER_COUNTY_SECTIONS} sections")),
            "{note}"
        );
    }

    // Offline, the same answers come from the cache.
    let mut off = session(NetworkMode::Offline);
    assert_eq!(
        off.tiger_blocks(&r, YearChoice::Year(bgs.year)).unwrap(),
        blocks
    );
    assert_eq!(off.tract_puma(&r).unwrap(), tp);
    assert_eq!(off.group_quarters_2020(&r).unwrap(), gq);
    assert_eq!(off.hpms(&r, YearChoice::Latest).unwrap(), hp);
}

/// The nine planning regions, each with independent figures: 2020 blocks
/// the crosswalk places in it, block groups and tracts in the TIGER/Line
/// 2026 files, 2020 population and group quarters population summed over
/// its blocks in `ct2020.pl.zip`, and 2024 LODES workplace jobs (C000).
const REGIONS: [(&str, usize, usize, usize, i64, i64, i64); 9] = [
    ("110", 12_391, 731, 249, 976_248, 36_380, 536_395),
    ("120", 4_011, 235, 79, 325_778, 9_773, 122_100),
    ("130", 3_183, 137, 45, 174_225, 6_514, 70_507),
    ("140", 5_704, 319, 98, 450_376, 7_062, 164_837),
    ("150", 2_514, 83, 26, 95_348, 1_752, 28_129),
    ("160", 3_024, 114, 37, 112_503, 2_314, 37_320),
    ("170", 7_028, 436, 136, 570_487, 23_502, 293_520),
    ("180", 5_058, 225, 68, 280_430, 12_301, 121_587),
    ("190", 7_013, 437, 146, 620_549, 8_404, 287_339),
];

/// Every planning region at once: each former county's blocks, residents,
/// and jobs land in exactly one planning region, so the nine add up to the
/// state (3,605,944 residents and 108,002 in group quarters in the 2020
/// Census; 1,661,734 jobs in the 2024 LODES workplace file), and each
/// region matches its own independent figures.
///
/// Reads files the test above leaves in the cache; on its own it downloads
/// about 55 MB.
#[test]
#[ignore = "live: downloads about 55 MB from census.gov and lehd.ces.census.gov on the first run"]
fn every_connecticut_planning_region_adds_up_live() {
    let state = Region::new(
        "Connecticut",
        REGIONS
            .iter()
            .map(|(c, ..)| CountyFips::new("09", c).unwrap()),
    )
    .unwrap();
    let mut s = session(NetworkMode::Online);
    let bgs = s
        .tiger_boundaries(TigerLayer::BlockGroup, &state, YearChoice::Latest)
        .unwrap();
    let blocks = s.tiger_blocks(&state, YearChoice::Year(bgs.year)).unwrap();
    let gq = s.group_quarters_2020(&state).unwrap();
    let wp = s.lodes_workplace(&state, LodesOptions::default()).unwrap();
    assert_eq!(wp[0].year, 2024, "the independent figures are for 2024");
    let tp = s.tract_puma(&state).unwrap();

    // One pair of water-only blocks shares a code in planning region 09130
    // and is added together, and the planner is told.
    let note = s
        .ledger()
        .notices
        .iter()
        .find(|n| n.message.contains("stand for more than one 2020 block"))
        .expect("a notice about the shared block code")
        .message
        .clone();
    println!("   NOTICE {note}");
    assert!(
        note.contains("091309901000005 (2020 blocks 090079901000005 and 090119901000005)"),
        "{note}"
    );
    let every_block: usize = REGIONS.iter().map(|r| r.1).sum();
    assert_eq!(every_block, 49_926);
    assert_eq!(blocks.blocks.len(), every_block - 1);
    let codes: BTreeSet<&str> = blocks.blocks.iter().map(|b| b.geoid.as_str()).collect();
    assert_eq!(codes.len(), blocks.blocks.len(), "no code is used twice");

    for (county, n_blocks, n_bgs, n_tracts, pop, group_quarters, jobs) in REGIONS {
        let code = format!("09{county}");
        let mine = |g: &str| g.starts_with(&code);
        let b: Vec<_> = blocks.blocks.iter().filter(|b| mine(&b.geoid)).collect();
        let merged = usize::from(county == "130");
        let got = (
            b.len() + merged,
            bgs.features.iter().filter(|f| mine(&f.geoid)).count(),
            tp.tract_to_puma.keys().filter(|t| mine(t)).count(),
            b.iter().map(|b| b.population).sum::<i64>(),
            gq.block_groups
                .iter()
                .filter(|(g, _)| mine(g))
                .map(|(_, r)| r.gq_total)
                .sum::<i64>(),
            wp[0]
                .wac_blocks
                .rows
                .iter()
                .filter(|r| mine(&r.geocode))
                .map(|r| r.values[0])
                .sum::<i64>(),
        );
        println!(
            "   CHECK {code}: blocks, block groups, tracts, 2020 population, 2020 group quarters, 2024 jobs {got:?}"
        );
        assert_eq!(
            got,
            (n_blocks, n_bgs, n_tracts, pop, group_quarters, jobs),
            "{code}"
        );
        // The redistricting file's block groups are the boundary file's.
        let from_pl: BTreeSet<&str> = gq
            .block_groups
            .keys()
            .filter(|g| mine(g))
            .map(String::as_str)
            .collect();
        let from_tiger: BTreeSet<&str> = bgs
            .features
            .iter()
            .filter(|f| mine(&f.geoid))
            .map(|f| f.geoid.as_str())
            .collect();
        assert_eq!(from_pl, from_tiger, "{code}");
    }
    assert_eq!(wp[0].wac_blocks.columns[0], "C000");
    let totals = (
        blocks.total_population(),
        gq.block_groups.values().map(|r| r.gq_total).sum::<i64>(),
        gq.block_groups
            .values()
            .map(|r| r.total_population)
            .sum::<i64>(),
        wp[0].wac_blocks.total("C000").unwrap(),
    );
    println!(
        "   CHECK Connecticut: 2020 population, group quarters, population in the redistricting file, 2024 jobs {totals:?}"
    );
    assert_eq!(totals, (3_605_944, 108_002, 3_605_944, 1_661_734));

    // Tract to PUMA: every current tract, 25 PUMAs, and the one water tract
    // with blocks of two PUMAs takes the one most of its blocks are in.
    assert_eq!(tp.tract_to_puma.len(), 884);
    assert_eq!(tp.pumas().len(), 25);
    assert_eq!(tp.puma_of_tract("09130990100"), Some("20500"));
    let two = s
        .ledger()
        .notices
        .iter()
        .filter(|n| n.message.contains("in different PUMAs"))
        .count();
    assert_eq!(two, 1);
}

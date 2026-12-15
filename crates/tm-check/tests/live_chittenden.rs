//! Live check for Chittenden County, Vermont (state 50, county 007): the
//! HPMS sections matched to the road network `tm-roadnet` builds from the
//! cached OpenStreetMap extract, and the LODES boundary counts.
//!
//! Run with
//! `cargo test -p tm-check --test live_chittenden -- --ignored --nocapture`.
//! It reads `<repo>/.cache/tm-data/main/` offline, which
//! `cargo test -p tm-data --test live_reality_check -- --ignored` and the
//! other `tm-data` live tests fill; it downloads nothing.
//!
//! No demand model has run, so link volumes are zero: this test reports the
//! match, not the volume measures.

use std::path::{Path, PathBuf};

use tm_check::flows::external_flows;
use tm_check::traffic::{MatchOptions, links_from_roadnet, traffic_volumes};
use tm_data::geo::RegionShape;
use tm_data::lodes::LodesOptions;
use tm_data::osm::OsmOptions;
use tm_data::tiger::TigerLayer;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};
use tm_roadnet::{BuildOptions, build_network};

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

#[test]
#[ignore = "live: reads the cached Chittenden County OpenStreetMap, TIGER/Line, HPMS, and LODES files; run with --ignored"]
fn chittenden_hpms_match_live() {
    let mut opts = SessionOptions::new(repo_root().join(".cache").join("tm-data").join("main"));
    opts.mode = NetworkMode::Offline;
    let mut s = DataSession::new(opts).unwrap();
    let r = region();

    // LODES boundary counts through tm-check.
    let lodes = s.lodes(&r, LodesOptions::default()).unwrap();
    let out = s.lodes_outbound(&r, &lodes).unwrap();
    let e = external_flows(&r, &lodes, Some(&out)).unwrap();
    let rac = e.resident_jobs_rac as f64;
    let wac = e.jobs_in_region_wac as f64;
    println!(
        "== LODES {} boundary counts (tm-check external_flows)",
        e.year
    );
    println!(
        "   residents' jobs {}: in county {} ({:.1}%), elsewhere in Vermont {} ({:.1}%), other states {} ({:.1}%)",
        e.resident_jobs_rac,
        e.home_in_work_in,
        100.0 * e.home_in_work_in as f64 / rac,
        e.home_in_work_out_same_states,
        100.0 * e.home_in_work_out_same_states as f64 / rac,
        e.home_in_work_other_states.unwrap(),
        100.0 * e.home_in_work_other_states.unwrap() as f64 / rac
    );
    println!(
        "   jobs in county {}: held by residents {} ({:.1}%), other Vermonters {} ({:.1}%), other states {} ({:.1}%)",
        e.jobs_in_region_wac,
        e.home_in_work_in,
        100.0 * e.home_in_work_in as f64 / wac,
        e.work_in_home_out_same_states,
        100.0 * e.work_in_home_out_same_states as f64 / wac,
        e.work_in_home_other_states,
        100.0 * e.work_in_home_other_states as f64 / wac
    );
    assert_eq!(
        e.home_in_work_in + e.work_in_home_out_same_states + e.work_in_home_other_states,
        e.jobs_in_region_wac
    );
    // The residence side: with earlier-year files kept apart (Alaska 2016
    // and Michigan 2021 are not in the 2024 residence total), the three
    // parts sum to the residence total exactly.
    let other = e.home_in_work_other_states.unwrap();
    let earlier = e.home_in_work_other_states_earlier.unwrap();
    println!(
        "   other states, same year {other}; from earlier-year files, kept out of the shares {earlier}"
    );
    assert_eq!(other, out.jobs_same_year());
    assert_eq!(earlier, out.jobs_earlier_years());
    assert_eq!(
        e.home_in_work_in + e.home_in_work_out_same_states + other,
        e.resident_jobs_rac,
        "in the region, elsewhere in Vermont, and other states sum to the RAC total"
    );
    assert!(other > 1000, "over 1,000 residents work in other states");

    // Road network from the cached OpenStreetMap extract.
    let osm = s.osm_network(&r, &OsmOptions::default()).unwrap();
    let counties = s
        .tiger_boundaries(TigerLayer::County, &r, YearChoice::Latest)
        .unwrap();
    let shape = RegionShape::from_boundaries(&counties, 0.0).unwrap();
    let net = build_network(&osm, Some(&shape), &BuildOptions::default());
    let links = links_from_roadnet(&net, &[]);
    println!(
        "== network: {} car links (OSM data timestamp {})",
        links.len(),
        osm.source.data_timestamp_utc
    );

    // HPMS, matched.
    let hpms = s.hpms(&r, YearChoice::Latest).unwrap();
    let t0 = std::time::Instant::now();
    let tc = traffic_volumes(&links, &hpms, &MatchOptions::default());
    println!(
        "== HPMS {} matched in {:.2} s",
        hpms.states[0].data_year,
        t0.elapsed().as_secs_f64()
    );
    let c = &tc.comparison;
    for key in ["match_rate", "class_check"] {
        let t = c.table(key).unwrap();
        println!("-- {}", t.title);
        let head: Vec<&str> = t.columns.iter().map(|c| c.key.as_str()).collect();
        println!("   {:<22} {}", "row", head.join(" | "));
        for row in &t.rows {
            let cells: Vec<String> = row
                .cells
                .iter()
                .map(|c| match c.num() {
                    Some(v) if v.fract() == 0.0 => format!("{v:.0}"),
                    Some(v) => format!("{v:.1}"),
                    None => "-".into(),
                })
                .collect();
            println!("   {:<22} {}", row.key, cells.join(" | "));
        }
    }
    let compared = tc.count_sections.iter().filter(|x| x.compared()).count();
    println!(
        "   count sections: {} ({} compared)",
        tc.count_sections.len(),
        compared
    );
    let mr = c.table("match_rate").unwrap();
    let all = mr.value("all", "matched_share").unwrap();
    println!(
        "   overall match rate {all:.1}% of sections, {:.1}% of miles",
        mr.value("all", "matched_miles_share").unwrap()
    );
    // 98.1 percent matched before sections on links outside the connected
    // network were set aside; they are now unmatched with their own reason.
    let outside = mr.value("all", "not_connected").unwrap();
    println!(
        "   set aside: {outside} on links outside the connected network, {} ramps with no model ramp, {} with direction unclear",
        mr.value("all", "ramp_not_in_model").unwrap(),
        mr.value("all", "direction_unclear").unwrap()
    );
    assert!(
        all > 90.0,
        "{all} percent of counted sections found a model road"
    );
    assert!(
        outside > 0.0,
        "the edge stubs of I-89 are outside the connected network"
    );
    let sections = mr.value("all", "sections").unwrap();
    assert!(
        (mr.value("all", "matched").unwrap() + outside) / sections > 0.97,
        "matched plus set-aside sections cover nearly every count"
    );
    // No matched ramp sits on a freeway link, and no matched section on a
    // link outside the connected network.
    let by_id: std::collections::BTreeMap<i64, &tm_check::traffic::ModelLink> =
        links.iter().map(|l| (l.id, l)).collect();
    for m in tc.matches.iter().filter(|m| m.model_volume.is_some()) {
        let l = by_id[&m.main_link.unwrap()];
        assert!(
            l.assignable,
            "section {} on a link outside the network",
            m.objectid
        );
        assert!(
            !(m.facility_type == 4
                && matches!(
                    l.class,
                    tm_check::traffic::LinkClass::Freeway
                        | tm_check::traffic::LinkClass::Expressway
                )),
            "ramp section {} on a freeway link",
            m.objectid
        );
    }
    // Ramps that OpenStreetMap tags primary_link now fit the HPMS ramp class.
    let ramp_fit = mr.value("ramp", "class_fits").unwrap();
    assert!(ramp_fit > 80.0, "{ramp_fit} percent of matched ramps fit");

    // Independent check of match quality: on numbered Interstate, US, and
    // state routes, the matched link's OpenStreetMap route reference should
    // carry the HPMS route number.
    let refs: std::collections::BTreeMap<i64, String> = net
        .car
        .links
        .iter()
        .map(|l| (l.id, l.route_ref.clone().unwrap_or_default()))
        .collect();
    let numbers: std::collections::BTreeMap<i64, i64> = hpms.states[0]
        .sections
        .iter()
        .filter_map(|s| s.route_number.map(|n| (s.objectid, n)))
        .collect();
    let mut by_system: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    for m in tc.matches.iter().filter(|m| m.model_volume.is_some()) {
        let system: String = m
            .route_id
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        // Vermont route IDs start with I (Interstate), U (US route), V (state
        // route); S (town highway) numbers are not signed in OpenStreetMap refs.
        if !matches!(system.as_str(), "I" | "U" | "V") {
            continue;
        }
        let (Some(n), Some(link)) = (numbers.get(&m.objectid), m.main_link) else {
            continue;
        };
        let r = &refs[&link];
        let has = r
            .split(|c: char| !c.is_ascii_digit())
            .any(|tok| tok.parse::<i64>().ok() == Some(*n));
        let e = by_system.entry(system).or_default();
        e.0 += 1;
        if has {
            e.1 += 1;
        }
    }
    for (sys, (n, ok)) in &by_system {
        println!(
            "   route check {sys}: {ok} of {n} matched sections ({:.1}%) land on a link whose OSM ref has the HPMS route number",
            100.0 * *ok as f64 / *n as f64
        );
        // Decision 82 rests on this figure, so it is held here.
        assert!(
            *ok as f64 >= 0.99 * *n as f64,
            "route check {sys}: only {ok} of {n}"
        );
    }
    assert!(
        by_system.values().map(|v| v.0).sum::<usize>() > 1500,
        "the route check covers over 1,500 numbered sections"
    );
    // The same inputs give the same result.
    let again = traffic_volumes(&links, &hpms, &MatchOptions::default());
    assert_eq!(again.matches, tc.matches);
    println!("   CHECK: a second match is identical");
}

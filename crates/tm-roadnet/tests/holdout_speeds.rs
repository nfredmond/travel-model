//! Hold-out test of three rules for the free-flow speed of a link with no
//! posted speed, on a cached county. It hides the posted speed of one fifth
//! of the tagged links at a time (five folds, split by OpenStreetMap way ID),
//! predicts each hidden link's free-flow speed from the rule, and compares
//! it with FHWA's equation applied to the hidden posted speed.
//!
//! The rules:
//!
//! 1. **FHWA example table** by facility class and area type (OSRM's speed
//!    for ramps), the rule the builder used before.
//! 2. **MTC Travel Model One table** by facility type and area type.
//! 3. **Regional**: the length-weighted median posted speed of the other
//!    tagged links of the same class, split rural and non-rural when the
//!    group has the minimum sample, through FHWA's equation.
//!
//! Run with
//! `cargo test -p tm-roadnet --test holdout_speeds -- --ignored --nocapture`
//! after setting `RN_TMOSM` (the cached `.tmosm` region file), `RN_COUNTY_ZIP`
//! and `RN_BG_ZIP` (TIGER/Line county and block group zips), `RN_BLOCK_ZIP`
//! (the state's `tabblock20` zip, for the Census urban and rural flag), and
//! `RN_GEOID` (five digits). It reads those files only and writes nothing.
//! Zones are block groups; a block group is rural when most of its 2020
//! residents (or, with no residents, most of its land) are in rural blocks.

use std::collections::BTreeMap;
use std::path::Path;

use tm_data::geo::RegionShape;
use tm_data::osm::decode_region_file;
use tm_data::tiger::{read_tiger_block_zip, read_tiger_zip};
use tm_roadnet::defaults::{
    self, free_flow_from_posted_mph, mtc_free_flow_mph, osrm_link_speed_mph, table_free_flow_mph,
};
use tm_roadnet::{
    AreaType, AreaTypeZone, BuildOptions, FacilityClass, LonLat, Polygon, build_network,
};

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| panic!("set {k}"))
}

struct Obs {
    class: FacilityClass,
    area: AreaType,
    highway: String,
    way: i64,
    miles: f64,
    posted: f64,
}

/// Length-weighted lower median.
fn median(mut v: Vec<(f64, f64)>) -> Option<f64> {
    let total: f64 = v.iter().map(|x| x.1).sum();
    if total <= 0.0 {
        return None;
    }
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut run = 0.0;
    for (x, w) in v {
        run += w;
        if run >= total / 2.0 {
            return Some(x);
        }
    }
    None
}

#[test]
#[ignore = "analysis on cached county files; needs RN_* environment variables"]
fn holdout_of_default_speed_rules() {
    let geoid = env("RN_GEOID");
    let osm = decode_region_file(&std::fs::read(env("RN_TMOSM")).unwrap()).unwrap();
    assert_eq!(osm.counties, vec![geoid.clone()]);
    let (_, cf) = read_tiger_zip(Path::new(&env("RN_COUNTY_ZIP")), &|g| g == geoid).unwrap();
    let rings: Vec<Vec<LonLat>> = cf[0].rings.iter().map(|r| r.points.clone()).collect();
    let county = RegionShape::new(&rings, 0.0).unwrap();
    let (_, bgs) =
        read_tiger_zip(Path::new(&env("RN_BG_ZIP")), &|g| g.starts_with(&geoid)).unwrap();
    let blocks =
        read_tiger_block_zip(Path::new(&env("RN_BLOCK_ZIP")), &|g| g.starts_with(&geoid)).unwrap();
    // (rural people, people, rural land, land) by block group.
    let mut ur: BTreeMap<String, (i64, i64, i64, i64)> = BTreeMap::new();
    for b in &blocks {
        let e = ur.entry(b.geoid[..12].to_string()).or_default();
        let rural = b.urban_rural == "R";
        e.1 += b.population;
        e.3 += b.land_area_m2;
        if rural {
            e.0 += b.population;
            e.2 += b.land_area_m2;
        }
    }
    let mut rural_zones = 0;
    let area_types: Vec<AreaTypeZone> = bgs
        .iter()
        .filter(|f| f.land_area_m2 > 0)
        .map(|f| {
            let (rp, p, rl, l) = ur.get(&f.geoid).copied().unwrap_or((0, 0, 0, 0));
            let rural = if p > 0 { 2 * rp > p } else { 2 * rl > l };
            rural_zones += usize::from(rural);
            AreaTypeZone {
                polygon: Polygon::new(f.rings.iter().map(|r| r.points.clone()).collect()),
                area_type: if rural {
                    AreaType::Rural
                } else {
                    AreaType::Suburban
                },
                terrain: None,
            }
        })
        .collect();
    println!(
        "== {}: {} block groups, {} rural by the Census flag",
        osm.region_name,
        area_types.len(),
        rural_zones
    );
    let opts = BuildOptions {
        area_types,
        merge_chains: false,
        ..BuildOptions::default()
    };
    let net = build_network(&osm, Some(&county), &opts);
    let obs: Vec<Obs> = net
        .car
        .links
        .iter()
        .filter(|l| l.inside_region && l.ab.posted_mph.is_some() && l.ab.speed_source.is_tagged())
        .map(|l| Obs {
            class: l.class,
            area: l.area_type,
            highway: l.highway.clone(),
            way: l.osm_way_ids[0],
            miles: l.length_mi,
            posted: l.ab.posted_mph.unwrap(),
        })
        .collect();
    let total_mi: f64 = net
        .car
        .links
        .iter()
        .filter(|l| l.inside_region)
        .map(|l| l.length_mi)
        .sum();
    println!(
        "   {} tagged links, {:.1} of {:.1} miles inside the county",
        obs.len(),
        obs.iter().map(|o| o.miles).sum::<f64>(),
        total_mi
    );

    // The whole sample by class and area group, for reference.
    for class in FacilityClass::ROADS {
        for rural in [false, true] {
            let v: Vec<&Obs> = obs
                .iter()
                .filter(|o| o.class == class && (o.area == AreaType::Rural) == rural)
                .collect();
            if v.is_empty() {
                continue;
            }
            let mut hist: BTreeMap<i64, f64> = BTreeMap::new();
            for o in &v {
                *hist.entry(o.posted.round() as i64).or_default() += o.miles;
            }
            println!(
                "   posted speeds, {} {}: {:.1} miles, median {:?} mph, miles by speed {:?}",
                class.label(),
                if rural { "rural" } else { "non-rural" },
                v.iter().map(|o| o.miles).sum::<f64>(),
                median(v.iter().map(|o| (o.posted, o.miles)).collect()),
                hist.iter()
                    .map(|(k, m)| format!("{k}:{m:.1}"))
                    .collect::<Vec<_>>()
            );
        }
    }

    const FOLDS: i64 = 5;
    // Sums by class and rule: (miles, abs error x miles, signed error x miles).
    let mut acc: BTreeMap<(FacilityClass, usize), (f64, f64, f64)> = BTreeMap::new();
    let mut fallback_mi = 0.0;
    let rules = ["FHWA example table", "MTC table", "regional median"];
    for fold in 0..FOLDS {
        let train: Vec<&Obs> = obs
            .iter()
            .filter(|o| o.way.rem_euclid(FOLDS) != fold)
            .collect();
        let group = |class: FacilityClass, rural: Option<bool>| -> Option<f64> {
            let v: Vec<&&Obs> = train
                .iter()
                .filter(|o| {
                    o.class == class && rural.is_none_or(|r| (o.area == AreaType::Rural) == r)
                })
                .collect();
            let miles: f64 = v.iter().map(|o| o.miles).sum();
            let mut ways: Vec<i64> = v.iter().map(|o| o.way).collect();
            ways.sort_unstable();
            ways.dedup();
            if miles < defaults::TYPICAL_SPEED_MIN_MILES
                || ways.len() < defaults::TYPICAL_SPEED_MIN_WAYS
            {
                return None;
            }
            median(v.iter().map(|o| (o.posted, o.miles)).collect())
        };
        for o in obs.iter().filter(|o| o.way.rem_euclid(FOLDS) == fold) {
            let truth = free_flow_from_posted_mph(o.posted);
            let fhwa = osrm_link_speed_mph(&o.highway)
                .or_else(|| table_free_flow_mph(o.class, o.area))
                .unwrap();
            let mtc = mtc_free_flow_mph(o.class, o.area).unwrap();
            let regional = match group(o.class, Some(o.area == AreaType::Rural))
                .or_else(|| group(o.class, None))
            {
                Some(p) => free_flow_from_posted_mph(p),
                None => {
                    fallback_mi += o.miles;
                    mtc
                }
            };
            for (k, pred) in [fhwa, mtc, regional].into_iter().enumerate() {
                let e = acc.entry((o.class, k)).or_default();
                e.0 += o.miles;
                e.1 += (pred - truth).abs() * o.miles;
                e.2 += (pred - truth) * o.miles;
            }
        }
    }
    println!(
        "   error in free-flow mph, length-weighted (mean absolute error, then mean error): {} | {} | {}",
        rules[0], rules[1], rules[2]
    );
    let mut all = [(0.0, 0.0, 0.0); 3];
    for class in FacilityClass::ROADS {
        let Some(first) = acc.get(&(class, 0)) else {
            continue;
        };
        let cell = |k: usize| {
            let e = acc[&(class, k)];
            format!("{:>5.1} {:>+6.1}", e.1 / e.0, e.2 / e.0)
        };
        println!(
            "   {:<10} {:>7.1} mi | {} | {} | {}",
            class.label(),
            first.0,
            cell(0),
            cell(1),
            cell(2)
        );
        for k in 0..3 {
            let e = acc[&(class, k)];
            all[k].0 += e.0;
            all[k].1 += e.1;
            all[k].2 += e.2;
        }
    }
    println!(
        "   {:<10} {:>7.1} mi | {:>5.1} {:>+6.1} | {:>5.1} {:>+6.1} | {:>5.1} {:>+6.1}",
        "all",
        all[0].0,
        all[0].1 / all[0].0,
        all[0].2 / all[0].0,
        all[1].1 / all[1].0,
        all[1].2 / all[1].0,
        all[2].1 / all[2].0,
        all[2].2 / all[2].0
    );
    println!(
        "   the regional rule fell back to the MTC table on {fallback_mi:.1} miles (group under {} miles or {} ways)",
        defaults::TYPICAL_SPEED_MIN_MILES,
        defaults::TYPICAL_SPEED_MIN_WAYS
    );
}

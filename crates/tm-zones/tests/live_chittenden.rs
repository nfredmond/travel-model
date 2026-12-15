//! Live build of the zone system and land-use table for Chittenden County,
//! Vermont (state 50, county 007).
//!
//! Run with `cargo test -p tm-zones --test live_chittenden -- --ignored --nocapture`.
//! It uses the shared cache at `<repo>/.cache/tm-data/main` (Census files from
//! the tm-data live tests are reused) and downloads what is missing: the
//! Vermont 2020 block file (35 MB), LODES workplace jobs, the NCES school
//! files (the CCD membership file is about 210 MB), and IPEDS. Outputs go to
//! `<repo>/.cache/tm-zones/chittenden/`. Needs no Census API key.
//!
//! Each total is printed beside the county figure the fetched data publish,
//! where they publish one.

use std::path::{Path, PathBuf};

use tm_abm::config::Config;
use tm_abm::inputs::InputReader;
use tm_abm::pandas_csv::{CsvOptions, read_file};
use tm_abm::pipeline::Pipeline;
use tm_data::acs::{AcsLevel, AcsOptions};
use tm_data::schools::SchoolOptions;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions};
use tm_zones::build::{BuildOptions, RegionBuild, build_region, write_outputs};
use tm_zones::geojson::{GeoJsonOptions, zones_geojson};
use tm_zones::landuse::{AREA_TYPE_NAMES, LAND_USE_COLUMNS};
use tm_zones::sectors::MTC_SECTORS;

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

fn options() -> BuildOptions {
    BuildOptions {
        // The national ACS files are already in the shared cache.
        acs: AcsOptions {
            range_requests: false,
            ..AcsOptions::default()
        },
        schools: SchoolOptions {
            // The test stands in for a user who has read and accepted the
            // NCES Data Usage Agreement (statistical use only).
            accept_nces_data_usage_agreement: true,
            ..SchoolOptions::default()
        },
        ..BuildOptions::default()
    }
}

fn acs_county(b: &RegionBuild, table: &str, cols: &[&str]) -> i64 {
    let t = b.acs.table(table).unwrap();
    let row = t
        .rows_at(AcsLevel::County)
        .find(|r| r.geoid() == "50007")
        .unwrap();
    cols.iter()
        .map(|c| row.estimates[t.column(c).unwrap()].as_int().unwrap())
        .sum()
}

#[test]
#[ignore = "live: reads the shared data cache and downloads about 300 MB on the first run"]
fn chittenden_zones_and_land_use_live() {
    let t0 = std::time::Instant::now();
    let mut s = session(NetworkMode::Online);
    let b = build_region(&mut s, &region(), &options()).unwrap();
    let st = s.stats();
    println!(
        "== built in {:.1} s: {} requests, {:.1} MB received, {} files downloaded",
        t0.elapsed().as_secs_f64(),
        st.requests,
        st.bytes_received as f64 / 1e6,
        st.files_downloaded
    );
    let zs = &b.zones;
    let lu = &b.land_use;

    // Zones.
    println!(
        "   zones: {} (TIGER/Line {} block groups; 2020 blocks from TIGER/Line {}; LODES {}); dropped {:?}",
        zs.len(),
        zs.boundary_year,
        zs.block_year,
        zs.jobs_years.join(", "),
        zs.dropped
            .iter()
            .map(|d| d.geoid.as_str())
            .collect::<Vec<_>>()
    );
    let mut methods = std::collections::BTreeMap::new();
    for z in &zs.zones {
        *methods.entry(z.centroid_method.describe()).or_insert(0) += 1;
    }
    println!(
        "   centroids: {methods:?}; moved inside {}",
        zs.zones.iter().filter(|z| z.centroid_moved_inside).count()
    );
    assert!(zs.len() > 100);
    assert!(zs.zones.iter().all(|z| z.geoid.starts_with("50007")));
    assert!(
        zs.zones
            .iter()
            .all(|z| tm_zones::geom::multipolygon_contains(&z.polygons, z.centroid))
    );
    let ids: Vec<u32> = zs.zones.iter().map(|z| z.zone_id).collect();
    assert_eq!(ids, (1..=zs.len() as u32).collect::<Vec<_>>());

    // 2020 Census counts carried by the blocks.
    let pop20: i64 = zs.zones.iter().map(|z| z.population_2020()).sum();
    let hu20: i64 = zs.zones.iter().map(|z| z.housing_units_2020()).sum();
    println!(
        "   2020 Census in zones (from TABBLOCK20 POP20, HOUSING20): population {pop20}, housing units {hu20}"
    );

    // Households, population, persons 5 to 19 against the ACS county row.
    let sum = |f: &dyn Fn(&tm_zones::LandUseRow) -> f64| lu.rows.iter().map(f).sum::<f64>();
    let tothh = sum(&|r| r.TOTHH as f64) as i64;
    let totpop = sum(&|r| r.TOTPOP as f64) as i64;
    let age = sum(&|r| r.AGE0519 as f64) as i64;
    let c_hh = acs_county(&b, "B11001", &["B11001_001"]);
    let c_pop = acs_county(&b, "B01001", &["B01001_001"]);
    let c_age = acs_county(
        &b,
        "B01001",
        &[
            "B01001_004",
            "B01001_005",
            "B01001_006",
            "B01001_007",
            "B01001_028",
            "B01001_029",
            "B01001_030",
            "B01001_031",
        ],
    );
    println!(
        "   CHECK households: zones {tothh} | ACS {} county row {c_hh}",
        b.acs.vintage.describe()
    );
    println!("   CHECK population: zones {totpop} | ACS county row {c_pop}");
    println!("   CHECK persons 5 to 19: zones {age} | ACS county row {c_age}");
    // Block-group estimates are published to sum to the county.
    assert_eq!(tothh, c_hh);
    assert_eq!(totpop, c_pop);
    assert_eq!(age, c_age);

    // Jobs by MTC sector against the LODES county totals.
    let lodes_county = |cols: &[&str]| -> i64 {
        let idx: Vec<usize> = cols.iter().map(|c| b.jobs.column(c).unwrap()).collect();
        b.jobs
            .blocks
            .iter()
            .filter(|(g, _)| g.starts_with("50007"))
            .map(|(_, v)| idx.iter().map(|&i| v[i]).sum::<i64>())
            .sum()
    };
    let totemp = sum(&|r| r.TOTEMP as f64) as i64;
    println!(
        "   CHECK jobs (LODES {}): zones TOTEMP {totemp} | LODES county C000 {}",
        zs.jobs_years.join(", "),
        lodes_county(&["C000"])
    );
    assert_eq!(totemp, lodes_county(&["C000"]));
    for (k, sct) in MTC_SECTORS.iter().enumerate() {
        let z: i64 = lu
            .rows
            .iter()
            .map(|r| {
                [
                    r.RETEMPN, r.FPSEMPN, r.HEREMPN, r.OTHEMPN, r.AGREMPN, r.MWTEMPN,
                ][k]
            })
            .sum();
        let c = lodes_county(sct.lodes);
        println!(
            "      {} ({}): zones {z} | LODES county {} = {c}",
            sct.column,
            sct.name,
            sct.lodes.join("+")
        );
        assert_eq!(z, c);
    }

    // Schools and colleges.
    let hs = sum(&|r| r.HSENROLL);
    // Schools that teach only online are left out of HSENROLL.
    let pub_912: i64 = b
        .public_schools
        .schools
        .iter()
        .filter(|s| !s.is_fully_virtual())
        .filter_map(|s| s.grades_9_12)
        .sum();
    let virtual_912: i64 = b
        .public_schools
        .schools
        .iter()
        .filter(|s| s.is_fully_virtual())
        .filter_map(|s| s.grades_9_12)
        .sum();
    println!(
        "   virtual status from CCD school characteristics {:?}: {virtual_912} grade 9-12 students at fully virtual schools left out",
        b.public_schools.characteristics
    );
    assert!(b.public_schools.characteristics.is_some());
    for r in &b.private_schools.as_ref().unwrap().response {
        println!(
            "   PSS response, {}: {} schools in the file of about {:.0}; grades 9-12 {} of about {:.0}",
            r.area,
            r.schools_in_file,
            r.schools_estimated,
            r.grades_9_12_in_file,
            r.grades_9_12_estimated
        );
    }
    assert_eq!(b.private_schools.as_ref().unwrap().response.len(), 2);
    let priv_912: i64 = b
        .private_schools
        .as_ref()
        .unwrap()
        .schools
        .iter()
        .filter_map(|s| s.grades_9_12)
        .sum();
    println!(
        "   CHECK HSENROLL: zones {hs} | county grades 9-12: public {pub_912} ({} schools, CCD {}, locations {}) + private {priv_912} ({} schools, PSS {})",
        b.public_schools.schools.len(),
        b.public_schools.membership_year,
        b.public_schools.geocode_year,
        b.private_schools.as_ref().unwrap().schools.len(),
        b.private_schools.as_ref().unwrap().survey_year
    );
    assert!((hs - (pub_912 + priv_912) as f64).abs() < 0.5);
    let (ft, pt) = (sum(&|r| r.COLLFTE), sum(&|r| r.COLLPTE));
    let (cft, cpt, conline): (i64, i64, i64) =
        b.colleges.colleges.iter().fold((0, 0, 0), |a, c| {
            (
                a.0 + c.full_time,
                a.1 + c.part_time,
                a.2 + c.exclusively_distance,
            )
        });
    println!(
        "   CHECK colleges (IPEDS fall {}, {}): zones COLLFTE {ft:.1}, COLLPTE {pt:.1} | county full-time {cft}, part-time {cpt}, of whom {conline} take only distance courses",
        b.colleges.fall_year, b.colleges.release
    );
    for c in &b.colleges.colleges {
        println!(
            "      {} ({}): full-time {}, part-time {}, distance only {}",
            c.name, c.unitid, c.full_time, c.part_time, c.exclusively_distance
        );
    }
    assert!((ft + pt - (cft + cpt - conline) as f64).abs() < 0.5);

    // Area type and developed acres.
    let at = lu.area_type_counts();
    println!(
        "   area type: {}",
        at.iter()
            .enumerate()
            .map(|(k, c)| format!("{k} {} {c}", AREA_TYPE_NAMES[k]))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let (tot, res, ci) = (sum(&|r| r.TOTACRE), sum(&|r| r.RESACRE), sum(&|r| r.CIACRE));
    println!(
        "   developed acres: residential {res:.0} + commercial-industrial {ci:.0} = {:.0} of {tot:.0} land acres ({:.1} percent)",
        res + ci,
        100.0 * (res + ci) / tot
    );
    assert!(
        lu.rows
            .iter()
            .all(|r| r.RESACRE + r.CIACRE > 0.0 && r.TOTACRE > 0.0)
    );
    // Developed acres never exceed land acres.
    assert!(
        lu.rows
            .iter()
            .all(|r| r.RESACRE + r.CIACRE <= r.TOTACRE + 1e-9)
    );
    // Urban share: the share of 2020 population in Census urban blocks.
    let shares: Vec<f64> = zs
        .zones
        .iter()
        .map(|z| z.urban_population_share())
        .collect();
    assert!(shares.iter().all(|s| (0.0..=1.0).contains(s)));
    let (pop_u, pop_all) = zs.zones.iter().fold((0i64, 0i64), |a, z| {
        (
            a.0 + z
                .blocks
                .iter()
                .filter(|b| b.urban)
                .map(|b| b.population)
                .sum::<i64>(),
            a.1 + z.population_2020(),
        )
    });
    println!(
        "   urban share: {} zones at 0.9 or more, {} under 0.1, {} between; {pop_u} of {pop_all} 2020 residents in urban blocks ({:.1} percent)",
        shares.iter().filter(|s| **s >= 0.9).count(),
        shares.iter().filter(|s| **s < 0.1).count(),
        shares.iter().filter(|s| **s >= 0.1 && **s < 0.9).count(),
        100.0 * pop_u as f64 / pop_all as f64
    );
    assert!(
        pop_u > 0 && pop_u < pop_all,
        "Chittenden has urban and rural residents"
    );
    assert!(
        zs.crosswalk_csv()
            .lines()
            .next()
            .unwrap()
            .ends_with(",urban_population_share,urban_share_basis")
    );
    assert!(lu.rows.iter().all(|r| r.COUNTY == 50007 && r.TOPOLOGY == 1));

    // GeoJSON size with and without simplification.
    for tol in [None, Some(5.0), Some(10.0), Some(25.0)] {
        let (_, sm) = zones_geojson(
            zs,
            &GeoJsonOptions {
                simplify_tolerance_m: tol,
                decimals: 6,
            },
        );
        println!(
            "   GeoJSON, simplification {:?} m: {} points written of {} published, {:.2} MB",
            tol,
            sm.points_written,
            sm.points_published,
            sm.bytes as f64 / 1e6
        );
    }

    // Outputs, and the engine reading them.
    let out = repo_root()
        .join(".cache")
        .join("tm-zones")
        .join("chittenden");
    let w = write_outputs(&b, &out, &GeoJsonOptions::default()).unwrap();
    println!("   wrote {}", out.display());
    let frame = read_file(&w.land_use_csv, CsvOptions::default()).unwrap();
    assert_eq!(frame.names, LAND_USE_COLUMNS);
    assert_eq!(frame.len(), zs.len());
    let config =
        Config::open(&[repo_root().join("packs").join("mtc-tm1").join("configs")]).unwrap();
    let reader = InputReader::new(&config, &[&out]).unwrap();
    let (table, _) = reader.read("land_use", &|_| None).unwrap();
    println!(
        "   CHECK the engine's input reader accepts land_use.csv: {} zones, columns {:?}",
        table.len(),
        table.column_names()
    );
    let mut p = Pipeline::new(config, &[&out]).unwrap();
    match tm_abm::steps::initialize::initialize_landuse(&mut p) {
        Ok(()) => {
            let t = p.table("land_use").unwrap();
            let col = |n: &str| -> Vec<f64> {
                match t.column(n).unwrap() {
                    tm_core::table::Column::F64(v) => v.clone(),
                    other => panic!("{n} is {}", other.dtype()),
                }
            };
            let di = col("density_index");
            let bad = di.iter().filter(|x| !x.is_finite()).count();
            let max = di.iter().cloned().fold(0.0f64, f64::max);
            println!(
                "   CHECK engine initialize_landuse: density_index finite in {} of {} zones, max {max:.2}",
                di.len() - bad,
                di.len()
            );
            assert_eq!(bad, 0);
        }
        Err(e) => panic!("initialize_landuse failed: {e}"),
    }

    // Same inputs, same bytes: a second build from the cache.
    let mut s2 = session(NetworkMode::Offline);
    let b2 = build_region(&mut s2, &region(), &options()).unwrap();
    assert_eq!(s2.stats().requests, 0);
    let out2 = out.join("second");
    let w2 = write_outputs(&b2, &out2, &GeoJsonOptions::default()).unwrap();
    for (a, c) in [
        (&w.land_use_csv, &w2.land_use_csv),
        (&w.zones_geojson, &w2.zones_geojson),
        (&w.crosswalk_csv, &w2.crosswalk_csv),
        (&w.notices_json, &w2.notices_json),
    ] {
        assert_eq!(
            std::fs::read(a).unwrap(),
            std::fs::read(c).unwrap(),
            "{}",
            a.display()
        );
    }
    println!(
        "   CHECK offline rebuild: no requests, identical land_use.csv, zones.geojson, crosswalk, notices"
    );

    for n in &b.notices {
        println!(
            "   notice [{:?}/{:?}] {}: {}",
            n.kind, n.severity, n.id, n.message
        );
    }
}

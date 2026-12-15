//! The demand-side comparisons run on real engine output: the final tables
//! of ActivitySim's `prototype_mtc` example (5,000 households, seed 0), read
//! from the reference checkpoints with `tm_parity::parquet`.
//!
//! The example is 25 San Francisco zones with no Census geography, so the
//! observed side here is constructed: zones are assigned to made-up block
//! groups in five made-up tracts, and the ACS and LODES tables are small
//! hand-built ones. What the test proves is that every comparison runs on
//! the engine's real tables and that the model-side numbers it reports equal
//! counts taken independently from ActivitySim's own CSV outputs
//! (`final_households.csv`, `final_tours.csv`, `final_trips.csv`,
//! `final_persons.csv`), which are read here with plain code.
//!
//! Fixtures are required (rule: parity and fixture tests fail, not skip,
//! when fixtures are missing). Build them with `reference/activitysim/build_fixtures.py`.

use std::collections::BTreeMap;

use tm_check::flows::{Districts, commute_distance, home_to_work_flows};
use tm_check::model::{ModelRun, ZoneCrosswalk, ZoneMatrix};
use tm_check::{commute, transit, vehicles};
use tm_core::table::Column;
use tm_data::acs::{AcsColumn, AcsRow, AcsTable, AcsValue};
use tm_data::lodes::{
    Crosswalk, JobType, LodesRegion, LodesRow, LodesState, LodesTable, OdFlow, OdPart, OdTable,
};
use tm_data::ntd::{NtdAgency, NtdAgencyMatch, NtdMatchRule, NtdRegion, NtdServiceRow};
use tm_data::region::{CountyFips, LonLat, Region, StateFips};
use tm_data::vintage::Vintage;
use tm_parity::fixtures;
use tm_parity::parquet;

const CASE: &str = "prototype_mtc/seed0_all/output";

fn checkpoint(table: &str, step: &str, index: &str) -> tm_core::table::Table {
    parquet::read(&format!(
        "{CASE}/pipeline.parquetpipeline/{table}/{step}.parquet"
    ))
    .into_table(table, index)
}

fn run() -> ModelRun {
    ModelRun {
        households: checkpoint("households", "joint_tour_frequency", "household_id"),
        persons: checkpoint("persons", "non_mandatory_tour_frequency", "person_id"),
        tours: checkpoint("tours", "stop_frequency", "tour_id"),
        trips: checkpoint("trips", "trip_mode_choice", "trip_id"),
    }
}

/// ActivitySim's own CSV output, read with no help from tm-check.
fn csv_rows(name: &str) -> Vec<BTreeMap<String, String>> {
    let path = fixtures::path(&format!("{CASE}/{name}"));
    let mut r = csv::Reader::from_path(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let h = r.headers().unwrap().clone();
    r.records()
        .map(|rec| {
            let rec = rec.unwrap();
            h.iter()
                .zip(rec.iter())
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .collect()
}

/// Zone z (1 to 25) to a made-up block group: tract (z - 1) / 5, block
/// group (z - 1) % 5 + 1, in county 50007.
fn geoid(z: i64) -> String {
    format!("50007{:06}{}", 100 * ((z - 1) / 5 + 1), (z - 1) % 5 + 1)
}

fn xwalk() -> ZoneCrosswalk {
    ZoneCrosswalk::new((1..=25).map(|z| (z, geoid(z)))).unwrap()
}

fn region() -> Region {
    Region::new("test county", [CountyFips::new("50", "007").unwrap()]).unwrap()
}

fn acs(id: &str, labels: &[&str], rows: Vec<(String, Vec<i64>)>) -> AcsTable {
    let mut rs: Vec<AcsRow> = rows
        .into_iter()
        .map(|(g, v)| AcsRow {
            geo_id: g,
            moes: v
                .iter()
                .map(|x| AcsValue::Int((*x as f64).sqrt().ceil() as i64 + 10))
                .collect(),
            estimates: v.into_iter().map(AcsValue::Int).collect(),
        })
        .collect();
    rs.sort_by(|a, b| a.geo_id.cmp(&b.geo_id));
    AcsTable {
        table_id: id.into(),
        title: format!("constructed {id}"),
        universe: "constructed for the test".into(),
        vintage: Vintage::span(2020, 2024),
        columns: labels
            .iter()
            .enumerate()
            .map(|(i, l)| AcsColumn {
                id: format!("{id}_{:03}", i + 1),
                label: (*l).into(),
                indent: 0,
            })
            .collect(),
        rows: rs,
        obtained_by: "constructed".into(),
    }
}

fn matrix() -> ZoneMatrix {
    let f = parquet::read("prototype_mtc/inputs/skims.parquet");
    let pick = |want: &str| -> Vec<f64> {
        match f.column(want) {
            Column::F64(v) => v.clone(),
            other => panic!("skim {want} is {}", other.dtype()),
        }
    };
    assert!(
        f.has("SOV_TIME__AM") && f.has("DIST"),
        "skims.parquet columns: {:?}",
        f.names
    );
    ZoneMatrix::new(
        (1..=25).collect(),
        pick("SOV_TIME__AM"),
        pick("DIST"),
        "SOV_TIME__AM and DIST from the example's skims",
    )
    .unwrap()
}

#[test]
fn vehicles_on_the_example_run() {
    let r = run();
    // Independent count from final_households.csv.
    // Rows with HHT 0 are people in group quarters, which the comparison
    // leaves out (ACS B25044 counts occupied housing units only).
    let all = csv_rows("final_households.csv");
    let gq = all.iter().filter(|h| h["HHT"] == "0").count();
    let hh: Vec<_> = all.iter().filter(|h| h["HHT"] != "0").collect();
    println!("households {} of which group quarters rows {gq}", all.len());
    let zero = hh.iter().filter(|h| h["auto_ownership"] == "0").count() as f64;
    let three = hh.iter().filter(|h| h["auto_ownership"] == "3").count() as f64;
    let labels = [
        "Total:",
        "Owner occupied:",
        "No vehicle available",
        "1 vehicle available",
        "2 vehicles available",
        "3 vehicles available",
        "4 vehicles available",
        "5 or more vehicles available",
    ];
    let mut rows = vec![(
        "0500000US50007".to_string(),
        vec![5000, 5000, 1000, 2000, 1500, 400, 80, 20],
    )];
    for t in 1..=5 {
        rows.push((
            format!("1400000US50007{:06}", 100 * t),
            vec![1000, 1000, 200, 400, 300, 80, 16, 4],
        ));
    }
    let b = acs("B25044", &labels, rows);
    let c = vehicles::vehicles_available(&r, &xwalk(), &b).unwrap();
    let t = c.table("region").unwrap();
    assert_eq!(t.value("0", "model_households"), Some(zero));
    assert_eq!(t.value("3", "model_households"), Some(three));
    assert_eq!(
        t.value("mean", "model_households"),
        Some(hh.len() as f64),
        "households without the group quarters rows"
    );
    assert_eq!(
        all.iter().filter(|h| h["auto_ownership"] == "0").count(),
        3120,
        "the count over every row, noted when this test was written"
    );
    assert_eq!(c.table("tracts").unwrap().rows.len(), 5);
    println!("{}", c.summary.join("\n"));
}

#[test]
fn commute_mode_and_time_on_the_example_run() {
    let r = run();
    // Independent: each person's first work tour from final_tours.csv.
    let tours = csv_rows("final_tours.csv");
    let mut first: BTreeMap<i64, (i64, i64, String)> = BTreeMap::new();
    for t in tours
        .iter()
        .filter(|t| t["primary_purpose"] == "work" && t["tour_category"] == "mandatory")
    {
        let key = (
            t["tour_type_num"].parse::<i64>().unwrap(),
            t["tour_id"].parse::<i64>().unwrap(),
        );
        let p = t["person_id"].parse::<i64>().unwrap();
        let e = first
            .entry(p)
            .or_insert((key.0, key.1, t["tour_mode"].clone()));
        if key < (e.0, e.1) {
            *e = (key.0, key.1, t["tour_mode"].clone());
        }
    }
    let walk = first.values().filter(|v| v.2 == "WALK").count() as f64;
    let da = first
        .values()
        .filter(|v| v.2.starts_with("DRIVEALONE"))
        .count() as f64;
    let labels = [
        "Total:",
        "Car, truck, or van:",
        "Drove alone",
        "Carpooled:",
        "Public transportation:",
        "Taxi or ride-hailing services",
        "Motorcycle",
        "Bicycle",
        "Walked",
        "Other means",
        "Worked from home",
    ];
    let b08301 = acs(
        "B08301",
        &labels,
        vec![(
            "0500000US50007".into(),
            vec![4000, 1500, 1200, 300, 1300, 100, 0, 200, 500, 50, 350],
        )],
    );
    let c = commute::commute_mode(&r, &b08301).unwrap();
    let t = c.table("region").unwrap();
    assert_eq!(t.value("walk", "model_workers"), Some(walk));
    assert_eq!(t.value("drove_alone", "model_workers"), Some(da));
    let total: f64 = [
        "drove_alone",
        "carpool",
        "transit",
        "taxi",
        "walk",
        "bicycle",
        "motorcycle",
        "other",
    ]
    .iter()
    .map(|k| t.value(k, "model_workers").unwrap())
    .sum();
    assert_eq!(
        total,
        first.len() as f64,
        "every first work tour lands in a row"
    );
    println!("{}", c.summary.join("\n"));

    let bands = [
        "Total:",
        "Less than 5 minutes",
        "5 to 9 minutes",
        "10 to 14 minutes",
        "15 to 19 minutes",
        "20 to 24 minutes",
        "25 to 29 minutes",
        "30 to 34 minutes",
        "35 to 39 minutes",
        "40 to 44 minutes",
        "45 to 59 minutes",
        "60 to 89 minutes",
        "90 or more minutes",
    ];
    let b08303 = acs(
        "B08303",
        &bands,
        vec![(
            "0500000US50007".into(),
            vec![3650, 200, 600, 800, 700, 500, 300, 250, 100, 80, 70, 40, 10],
        )],
    );
    let b08013 = acs(
        "B08013",
        &["Aggregate travel time to work (in minutes):"],
        vec![("0500000US50007".into(), vec![65000])],
    );
    let m = matrix();
    let c = commute::commute_time(&r, &m, &b08303, &b08013).unwrap();
    let t = c.table("bands").unwrap();
    // Independent mean drive time over the same first work tours.
    let f = parquet::read("prototype_mtc/inputs/skims.parquet");
    let time = f.f64("SOV_TIME__AM");
    let tours_by_id: BTreeMap<i64, &BTreeMap<String, String>> = tours
        .iter()
        .map(|t| (t["tour_id"].parse::<i64>().unwrap(), t))
        .collect();
    let mut sum = 0.0;
    for (_, id, _) in first.values() {
        let t = tours_by_id[id];
        let (o, d) = (
            t["origin"].parse::<usize>().unwrap(),
            t["destination"].parse::<usize>().unwrap(),
        );
        sum += time[(o - 1) * 25 + (d - 1)];
    }
    let mean = sum / first.len() as f64;
    assert!((t.value("mean", "model_share").unwrap() - mean).abs() < 1e-9);
    println!("{}", c.summary.join("\n"));
}

fn lodes() -> LodesRegion {
    // A few constructed flows between the made-up block groups.
    let b = |z: i64| format!("{}000", geoid(z));
    let flows = vec![
        (b(1), b(1), 400),
        (b(2), b(1), 300),
        (b(13), b(7), 250),
        (b(25), b(3), 100),
        (b(4), "500110001001000".to_string(), 120),
        (b(5), "330090001001000".to_string(), 60),
    ];
    let od = OdTable {
        columns: vec!["S000".into()],
        flows: flows
            .into_iter()
            .map(|(w, h, v)| OdFlow {
                part: if h.starts_with("33") {
                    OdPart::Aux
                } else {
                    OdPart::Main
                },
                w_geocode: w,
                h_geocode: h,
                values: vec![v],
            })
            .collect(),
    };
    let area = |col: &str, rows: Vec<(String, i64)>| LodesTable {
        geocode_column: col.into(),
        columns: vec!["C000".into()],
        rows: rows
            .into_iter()
            .map(|(g, v)| LodesRow {
                geocode: g,
                values: vec![v],
            })
            .collect(),
        create_dates: vec![],
    };
    LodesRegion {
        states: vec![LodesState {
            state: StateFips::new("50").unwrap(),
            year: 2024,
            job_type: JobType::JT00,
            release_format: "8.5".into(),
            data_vintage: "constructed".into(),
            wac_blocks: area(
                "w_geocode",
                vec![
                    (b(1), 700),
                    (b(2), 0),
                    (b(5), 60),
                    (b(13), 250),
                    (b(25), 100),
                ],
            ),
            wac_block_groups: area("w_geocode", vec![]),
            rac_blocks: area(
                "h_geocode",
                vec![
                    (b(1), 400),
                    (b(3), 100),
                    (b(4), 200),
                    (b(7), 250),
                    (b(1), 300),
                ],
            ),
            rac_block_groups: area("h_geocode", vec![]),
            od,
            crosswalk: Crosswalk {
                columns: vec![],
                rows: vec![],
            },
        }],
    }
}

#[test]
fn flows_and_distance_on_the_example_run() {
    let r = run();
    let persons = csv_rows("final_persons.csv");
    let workers = persons
        .iter()
        .filter(|p| p["workplace_zone_id"].parse::<i64>().unwrap() >= 0)
        .count() as f64;
    let c = home_to_work_flows(&r, &xwalk(), &region(), &lodes(), None, &Districts::Tract).unwrap();
    let x = c.table("external").unwrap();
    assert_eq!(x.value("residents_all", "model_workers"), Some(workers));
    assert_eq!(workers, 4361.0, "the count in decision 39");
    // Constructed LODES: 1,050 in-region jobs, 120 held by out-of-region residents.
    assert_eq!(
        x.value("jobs_held_by_residents", "lodes_jobs"),
        Some(1050.0)
    );
    assert_eq!(x.value("jobs_held_same_states", "lodes_jobs"), Some(120.0));
    assert!(
        x.value("residents_work_other_states", "lodes_jobs")
            .is_none()
    );
    let pairs = c.table("pairs").unwrap();
    let model_sum: f64 = pairs
        .rows
        .iter()
        .map(|row| row.cells[0].num().unwrap())
        .sum();
    assert_eq!(model_sum, workers);
    println!("{}", c.summary.join("\n"));

    let pts: BTreeMap<String, LonLat> = (1..=25)
        .map(|z| {
            (
                geoid(z),
                LonLat {
                    lon: -122.45 + 0.01 * ((z - 1) % 5) as f64,
                    lat: 37.75 + 0.01 * ((z - 1) / 5) as f64,
                },
            )
        })
        .collect();
    let src = tm_check::report::SourceNote {
        dataset: "Made-up points for the example zones".into(),
        publisher: "this test".into(),
        vintage: "none (constructed)".into(),
        detail: "A grid of points, one for each made-up block group.".into(),
    };
    let c = commute_distance(
        &r,
        &xwalk(),
        &pts,
        &src,
        &region(),
        &lodes(),
        Some(&matrix()),
    )
    .unwrap();
    let t = c.table("bands").unwrap();
    let banded: f64 = t.rows.iter().map(|row| row.cells[0].num().unwrap()).sum();
    assert_eq!(banded, workers);
    println!("{}", c.summary.join("\n"));
}

#[test]
fn transit_on_the_example_run() {
    let r = run();
    let trips = csv_rows("final_trips.csv");
    // A joint tour's trips are one row for the whole party, so the people
    // on each trip come from the tour's number_of_participants.
    let party: BTreeMap<String, f64> = csv_rows("final_tours.csv")
        .iter()
        .map(|t| {
            (
                t["tour_id"].clone(),
                t["number_of_participants"].parse::<f64>().unwrap(),
            )
        })
        .collect();
    let people = |pick: &dyn Fn(&str) -> bool| -> f64 {
        trips
            .iter()
            .filter(|t| pick(&t["trip_mode"]))
            .map(|t| party[&t["tour_id"]])
            .sum()
    };
    let loc_rows = trips
        .iter()
        .filter(|t| t["trip_mode"] == "WALK_LOC" || t["trip_mode"] == "DRIVE_LOC")
        .count();
    let loc = people(&|m| m == "WALK_LOC" || m == "DRIVE_LOC");
    let lrf = people(&|m| m.ends_with("_LRF"));
    println!("local bus trip rows {loc_rows}, people on them {loc}");
    let ntd = NtdRegion {
        report_year: 2025,
        agency_list_year: 2025,
        agencies: vec![NtdAgencyMatch {
            agency: NtdAgency {
                ntd_id: "99999".into(),
                name: "Constructed agency".into(),
                acronym: None,
                city: None,
                state: None,
                reporter_type: Some("Full Reporter".into()),
                reporting_module: None,
                organization_type: None,
                uza_code: None,
                uza_name: None,
                service_area_sq_miles: None,
                service_area_population: None,
                location: None,
            },
            rule: NtdMatchRule::HeadquartersInRegion,
        }],
        service: vec![NtdServiceRow {
            ntd_id: "99999".into(),
            agency: "Constructed agency".into(),
            report_year: 2025,
            mode: "MB".into(),
            mode_name: None,
            type_of_service: "DO".into(),
            time_period: "Average Typical Weekday".into(),
            upt: Some(5000),
            upt_questionable: None,
            days_operated: Some(255),
        }],
        unplaced: vec![],
        service_dataset: "constructed".into(),
        agency_dataset: "constructed".into(),
    };
    let c = transit::transit_boardings(&r, &ntd).unwrap();
    let t = c.table("by_class").unwrap();
    assert_eq!(t.value("LOC", "model_trips"), Some(loc));
    assert_eq!(t.value("LRF", "model_trips"), Some(lrf));
    assert_eq!(
        loc_rows, 4177,
        "4,167 WALK_LOC plus 10 DRIVE_LOC trip rows in final_trips.csv"
    );
    assert!(loc >= loc_rows as f64);
    println!("{}", c.summary.join("\n"));
    // The whole result serializes for the app.
    assert!(c.to_json().contains("\"model_label\""));
}

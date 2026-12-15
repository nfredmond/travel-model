use std::path::PathBuf;

use tm_core::table::{Column, Table};

use super::*;
use crate::RunOptions;
use crate::options::{RECORD_KEY, Used, pack_options, record_json, refusal, used_in};

fn pack() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1")
}

fn opts(vehicles: bool, telecommute: bool) -> RunOptions {
    let mut o = RunOptions::new(
        vec!["50007".into()],
        PathBuf::from("out"),
        PathBuf::from("cache"),
        pack(),
    );
    o.vehicles = vehicles;
    o.telecommute = telecommute;
    o
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tm-run-vehicles-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ---------------------------------------------------------------------------
// The option in the run's record and the demand model's folders
// ---------------------------------------------------------------------------

#[test]
fn the_option_is_recorded_only_when_on() {
    assert_eq!(record_json(&opts(false, false)), None);
    let r = record_json(&opts(true, false)).unwrap();
    assert_eq!(
        r[KEY]["pack_options_searched"],
        serde_json::json!(["vehicles", "work_from_home"])
    );
    let mut record = serde_json::json!({ "seed": 1 });
    record[RECORD_KEY] = r;
    assert_eq!(
        used_in(&record),
        Used {
            vehicles: true,
            ..Used::default()
        }
    );
    // In the summary's list of changes and the notices, only when on.
    assert!(crate::options::change_texts(&opts(false, false)).is_empty());
    let c = crate::options::change_texts(&opts(true, false));
    assert_eq!(c.len(), 1);
    assert!(
        c[0].contains("--vehicles") && c[0].contains(TEXT),
        "{}",
        c[0]
    );
    assert_eq!(crate::options::notices(&opts(true, false))[0].0, "vehicles");
}

#[test]
fn the_option_adds_its_two_steps_and_keeps_work_from_home() {
    let dir = temp("dirs");
    let p = tm_abm::pack::Pack::open(pack()).unwrap();
    let on =
        crate::demand::config_dirs(&pack(), &dir, None, &pack_options(&opts(true, false))).unwrap();
    let v = p.option_dir(OPTION).unwrap();
    assert_eq!(
        on,
        [
            dir.clone(),
            v.join("with_work_from_home"),
            v.clone(),
            p.option_dir("work_from_home").unwrap()
        ]
    );
    let off = crate::demand::config_dirs(&pack(), &dir, None, &pack_options(&opts(false, false)))
        .unwrap();
    let models = |dirs: &[PathBuf]| {
        p.config_with_overrides(dirs)
            .unwrap()
            .settings()
            .models()
            .unwrap()
            .unwrap()
    };
    let (m_on, m_off) = (models(&on), models(&off));
    let at = |m: &[String], s: &str| m.iter().position(|x| x == s).unwrap();
    assert_eq!(
        m_on[at(&m_on, "auto_ownership_simulate") + 1],
        "vehicle_type_choice"
    );
    assert_eq!(
        m_on[at(&m_on, "non_mandatory_tour_scheduling") + 1],
        "vehicle_allocation"
    );
    assert_eq!(m_on[at(&m_on, "workplace_location") + 1], "work_from_home");
    let without: Vec<&String> = m_on
        .iter()
        .filter(|m| *m != "vehicle_type_choice" && *m != "vehicle_allocation")
        .collect();
    assert_eq!(without, m_off.iter().collect::<Vec<_>>());
    // The batches start after work from home, before vehicle type choice,
    // so vehicles are chosen batch by batch.
    let split = crate::demand::split_index(&m_on).unwrap();
    assert_eq!(m_on[split], "work_from_home");
    assert!(at(&m_on, "vehicle_type_choice") > split);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn telecommute_and_vehicles_are_refused_by_name() {
    assert_eq!(refusal(&opts(true, false)), None);
    assert_eq!(refusal(&opts(false, true)), None);
    let both = opts(true, true);
    let why = refusal(&both).unwrap();
    assert!(
        why.contains("--vehicles") && why.contains("--telecommute"),
        "{why}"
    );
    // The run stops before it touches its folder.
    let mut o = both;
    o.out_dir =
        std::env::temp_dir().join(format!("tm-run-vehicles-refused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&o.out_dir);
    let e = crate::run(&o, &mut |_| {}, &crate::CancelFlag::default()).unwrap_err();
    assert_eq!(e, crate::RunError::Usage(REFUSE_WITH_TELECOMMUTE.into()));
    assert!(!o.out_dir.exists());
}

// ---------------------------------------------------------------------------
// The region's constants
// ---------------------------------------------------------------------------

#[test]
fn the_override_sets_the_regions_constants_and_inherits_the_rest() {
    let dir = temp("override");
    let c = regional_constants(168_323, 2023);
    assert_eq!(c.cbsa, NO_CBSA);
    assert_eq!(c.msa_pop, 168_323);
    assert_eq!(c.chargers_per_cap, BAY_AREA_CHARGERS_PER_CAP);
    for s in [
        &c.cbsa_source,
        &c.msa_pop_source,
        &c.chargers_per_cap_source,
    ] {
        assert!(s.contains("[VERIFY"), "{s}");
        assert!(!s.contains('\u{2014}'), "an em dash in {s}");
    }
    assert!(c.msa_pop_source.contains("region's own population"));
    std::fs::write(dir.join("vehicle_type_choice.yaml"), override_yaml(&c)).unwrap();
    let p = tm_abm::pack::Pack::open(pack()).unwrap();
    let dirs =
        crate::demand::config_dirs(&pack(), &dir, None, &pack_options(&opts(true, false))).unwrap();
    let s = p
        .config_with_overrides(&dirs)
        .unwrap()
        .model_settings("vehicle_type_choice.yaml")
        .unwrap();
    let k = s.constants().unwrap();
    assert_eq!(k.get("CBSA").and_then(|v| v.as_str()), Some("none"));
    assert_eq!(k.get("MSA_POP").and_then(|v| v.as_i64()), Some(168_323));
    assert_eq!(
        k.get("CHARGERS_PER_CAP").and_then(|v| v.as_f64()),
        Some(BAY_AREA_CHARGERS_PER_CAP)
    );
    // Everything else comes from the option's file.
    assert_eq!(s.get("FLEET_YEAR").and_then(|v| v.as_i64()), Some(2017));
    assert_eq!(
        s.get("SPEC").and_then(|v| v.as_str()),
        Some("vehicle_type_choice_op4.csv")
    );
    // Without the override, the Bay Area's.
    std::fs::remove_file(dir.join("vehicle_type_choice.yaml")).unwrap();
    let k = p
        .config_with_overrides(&dirs)
        .unwrap()
        .model_settings("vehicle_type_choice.yaml")
        .unwrap()
        .constants()
        .unwrap();
    assert_eq!(k.get("CBSA").and_then(|v| v.as_str()), Some(BAY_AREA_CBSA));
    assert_eq!(
        k.get("MSA_POP").and_then(|v| v.as_i64()),
        Some(BAY_AREA_MSA_POP)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// results/vehicles.csv and summary.json
// ---------------------------------------------------------------------------

fn vehicles_table() -> Table {
    let mut t = Table::new("vehicles", "vehicle_id", vec![11, 12, 21, 31]);
    t.set("household_id", Column::I64(vec![1, 1, 2, 3]))
        .unwrap();
    t.set("vehicle_num", Column::I64(vec![1, 2, 1, 1])).unwrap();
    t.set(
        "vehicle_type",
        Column::Cat {
            codes: vec![0, 1, 0, 2],
            categories: vec![
                "Car_10_Gas".into(),
                "SUV_1_BEV".into(),
                "Pickup_20_Diesel".into(),
            ],
            ordered: false,
        },
    )
    .unwrap();
    t.set(
        "auto_operating_cost",
        Column::F64(vec![20.5, 4.25, 20.5, 25.0]),
    )
    .unwrap();
    t.set("Range", Column::F64(vec![0.0, 238.0, 0.0, 0.0]))
        .unwrap();
    t.set("MPG", Column::F64(vec![24.0, 119.0, 24.0, 18.5]))
        .unwrap();
    t
}

#[test]
fn vehicles_csv_has_one_row_per_vehicle_with_its_parts() {
    let out = results_table(&vehicles_table()).unwrap();
    let csv = String::from_utf8(crate::tables::table_csv(&out, "s")).unwrap();
    let mut lines = csv.lines();
    assert_eq!(
        lines.next().unwrap(),
        "vehicle_id,household_id,vehicle_num,body_type,age,fuel_type,auto_operating_cost,MPG,Range,vehicle_type,model_status"
    );
    assert_eq!(
        lines.next().unwrap(),
        "11,1,1,Car,10,Gas,20.5,24,0,Car_10_Gas,s"
    );
    assert_eq!(
        lines.next().unwrap(),
        "12,1,2,SUV,1,BEV,4.25,119,238,SUV_1_BEV,s"
    );
    assert_eq!(lines.count(), 2);
    // A type the option cannot have is refused, not guessed at.
    let mut bad = vehicles_table();
    bad.set(
        "vehicle_type",
        Column::Str(vec![Some("Car_x_Gas".into()); 4]),
    )
    .unwrap();
    assert!(results_table(&bad).unwrap_err().contains("Car_x_Gas"));
    assert_eq!(
        split_type("Pickup_20_Diesel"),
        Some(("Pickup", 20, "Diesel"))
    );
    assert_eq!(split_type("non_hh_veh"), None);
}

#[test]
fn the_fleet_and_miles_by_fuel_add_up() {
    let mut s = fleet(&vehicles_table()).unwrap();
    assert_eq!(s.vehicles, 4);
    assert_eq!(
        s.fleet[0],
        FleetCell {
            body_type: "Car".into(),
            fuel_type: "Gas".into(),
            age: 10,
            vehicles: 2
        }
    );
    // Tours: one in each kind of vehicle, one from outside, one with none.
    let mut tours = Table::new("tours", "tour_id", vec![100, 101, 102, 103]);
    tours
        .set(
            "selected_vehicle",
            Column::Str(vec![
                Some("Car_10_Gas".into()),
                Some("SUV_1_BEV".into()),
                Some(OUTSIDE_VEHICLE.into()),
                None,
            ]),
        )
        .unwrap();
    let f = tour_fuels(&tours).unwrap();
    assert_eq!(f[&100], "Gas");
    assert_eq!(f[&101], "BEV");
    assert_eq!(f[&102], OUTSIDE_VEHICLE);
    assert_eq!(f[&103], NO_VEHICLE);
    for (k, m) in [
        ("Gas", 30.0),
        ("BEV", 10.0),
        (OUTSIDE_VEHICLE, 5.0),
        (NO_VEHICLE, 5.0),
    ] {
        s.vehicle_miles_by_fuel.insert(k.into(), m);
        s.vehicle_trips_by_fuel.insert(k.into(), 1.0);
    }
    let j = summary_json(&s, 2, &regional_constants(100, 2023));
    assert_eq!(j["vehicles"], 4);
    assert_eq!(j["vehicles_per_household"], 2.0);
    // Mean age: (10 + 1 + 10 + 20) / 4.
    assert_eq!(j["mean_age_years"], 10.25);
    let fuels: Vec<&str> = j["by_fuel_type"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["fuel_type"].as_str().unwrap())
        .collect();
    assert_eq!(fuels, ["Gas", "Diesel", "BEV"], "in the option's order");
    assert_eq!(j["by_fuel_type"][0]["share"], 0.5);
    let bodies: Vec<&str> = j["by_body_type"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["body_type"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["Car", "SUV", "Pickup"]);
    let m = &j["vehicle_miles_by_fuel"];
    assert_eq!(m["total"], 50.0);
    let rows = m["rows"].as_array().unwrap();
    let keys: Vec<&str> = rows.iter().map(|r| r["fuel"].as_str().unwrap()).collect();
    assert_eq!(keys, ["Gas", "BEV", OUTSIDE_VEHICLE, NO_VEHICLE]);
    assert_eq!(rows[0]["share"], 0.6);
    assert!(rows[2]["label"].as_str().unwrap().starts_with("unknown"));
    assert_eq!(j["what_it_means"], TEXT);
    assert_eq!(j["batches"], BATCH_NOTE);
}

#[test]
fn texts_are_plain() {
    for t in [TEXT, BATCH_NOTE, REFUSE_WITH_TELECOMMUTE] {
        assert!(!t.contains('\u{2014}'), "an em dash in {t}");
    }
    assert!(TEXT.contains("uncalibrated"));
    assert!(TEXT.contains("model year 2017"));
    assert!(TEXT.contains("not as a forecast"));
    assert!(BATCH_NOTE.contains("any thread count"));
}

//! Exact diagnostic identities, severities and acceptance from real upstream.
use serde_json::Value;
use tm_abm::input_checker::{self, Profile};
use tm_core::table::{Column, Table};
use tm_parity::{compare_exact, fixtures, ledger};

fn tables(case: &Value) -> Vec<Table> {
    case["tables"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, df)| {
            let index = df["index"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_i64().unwrap())
                .collect();
            let mut t = Table::new(name, "row", index);
            for (name, c) in df["columns"].as_object().unwrap() {
                let v = c["values"].as_array().unwrap();
                let column = match c["dtype"].as_str().unwrap() {
                    "int64" => Column::I64(v.iter().map(|x| x.as_i64().unwrap()).collect()),
                    "int32" => Column::I32(v.iter().map(|x| x.as_i64().unwrap() as i32).collect()),
                    "float64" => {
                        Column::F64(v.iter().map(|x| if x.is_null() { f64::NAN } else { x.as_f64().expect("float fixture must contain a number or null") }).collect())
                    }
                    "object" => {
                        Column::Str(v.iter().map(|x| if x.is_null() { None } else { Some(x.as_str().expect("object fixture must contain strings or null, never silently replace numeric values").to_owned()) }).collect())
                    }
                    other => panic!("unsupported fixture dtype {other}"),
                };
                t.set(name, column).unwrap();
            }
            t
        })
        .collect()
}

fn fixture() -> Value {
    let file = fixtures::root().join("input_checker/cases.json");
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("missing input checker fixture {}: {e}; build with reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_input_checker_fixtures.py --out fixtures/input_checker", file.display()));
    let fx: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(fx["version"], "1.6.0");
    assert_eq!(fx["commit"], "8ca6741c83e44e70fbfe718cb91066dece989805");
    assert_eq!(fx["criterion"], "exact");
    fx
}

#[test]
fn extended_schema_diagnostics_match_upstream() {
    let fx = fixture();
    assert_eq!(
        fx["cases"].as_array().unwrap().len(),
        112,
        "rebuild the complete input checker fixture set"
    );
    for case in fx["cases"].as_array().unwrap() {
        let tables = tables(case);
        let before = tables.clone();
        let report = input_checker::check(
            &tables.iter().collect::<Vec<_>>(),
            Profile::PrototypeMtcExtended,
        );
        assert_eq!(
            format!("{tables:?}"),
            format!("{before:?}"),
            "checker changed its inputs"
        );
        let actual = report
            .issues
            .iter()
            .map(|i| {
                format!(
                    "{}|{}|{}",
                    i.table,
                    i.rule,
                    match i.severity {
                        input_checker::Severity::Error => "error",
                        input_checker::Severity::Warning => "warning",
                    }
                )
            })
            .collect::<Vec<_>>();
        let expected = case["expected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let name = case["name"].as_str().unwrap();
        // ledger::slug removes punctuation. Spell negative signs so the
        // -1 and +1 cases cannot overwrite one another's evidence files.
        let ledger_case = name.replace("_-", "_negative_");
        // Compare a sorted union's presence flags, so missing or added issues
        // create ledger failures rather than bypassing recording on length.
        let mut keys = actual.iter().chain(&expected).cloned().collect::<Vec<_>>();
        keys.sort();
        keys.dedup();
        let mut a = keys.iter().map(|k| actual.contains(k)).collect::<Vec<_>>();
        let mut e = keys
            .iter()
            .map(|k| expected.contains(k))
            .collect::<Vec<_>>();
        a.push(report.passed());
        e.push(case["passed"].as_bool().unwrap());
        ledger::check(
            "ActivitySim 1.6.0",
            "input checker extended",
            &ledger_case,
            &compare_exact(&a, &e),
            &format!(
                "Exact discrete outcomes, docs/plan.md boolean criterion; keys {keys:?}; no diagnostic text or pandas row expansion comparison"
            ),
        );
    }
}

#[test]
fn regional_integrity_checks_actual_relationships() {
    let fx = fixture();
    for name in [
        "valid_boundaries",
        "shuffled_households",
        "nonconsecutive_zones",
        "empty",
    ] {
        let case = fx["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap();
        let tables = tables(case);
        assert_eq!(
            input_checker::check(&tables.iter().collect::<Vec<_>>(), Profile::Integrity).issues,
            vec![],
            "{name}"
        );
    }
    for name in [
        "households_hhsize_3",
        "household_without_person",
        "persons_household_id_999",
        "duplicate_persons",
        "null_age",
        "age_dtype_object",
        "land_use_TOTHH_2",
        "land_use_TOTPOP_3",
        "land_use_TOTEMP_1",
        "households_num_workers_2",
        "land_use_RETEMPN_-1",
        "households_income_-1",
    ] {
        let case = fx["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap();
        let tables = tables(case);
        let report = input_checker::check(&tables.iter().collect::<Vec<_>>(), Profile::Integrity);
        assert!(!report.passed(), "{name} must fail");
        assert!(report.require_valid().is_err());
    }
    assert!(!input_checker::check(&[], Profile::Integrity).passed());
}

#[test]
fn configured_reader_checks_raw_inputs_and_preserves_pipeline() {
    use tm_abm::{config::Config, pipeline::Pipeline};
    let root = fixtures::workspace_root().join("target/review-input-checks/reader-api");
    std::fs::create_dir_all(&root).unwrap();
    let settings = "rng_base_seed: 0\nsharrow: false\nrecode_pipeline_columns: false\ninput_table_list:\n  - {tablename: households, filename: households.csv}\n  - {tablename: persons, filename: persons.csv}\n  - {tablename: land_use, filename: land_use.csv}\n";
    std::fs::write(root.join("settings.yaml"), settings).unwrap();
    std::fs::write(root.join("network_los.yaml"), "zone_system: 1\nskim_time_periods:\n  time_window: 1440\n  period_minutes: 30\n  periods: [0, 48]\n  labels: [ALL]\n").unwrap();
    std::fs::write(
        root.join("households.csv"),
        "household_id,home_zone_id,hhsize\n9007199254740993,10,1\n9007199254740994,10,1\n",
    )
    .unwrap();
    std::fs::write(
        root.join("persons.csv"),
        "person_id,household_id,age\n0,9007199254740993,18\n1,9007199254740994,65\n",
    )
    .unwrap();
    std::fs::write(root.join("land_use.csv"), "zone_id\n10\n").unwrap();
    let config = Config::open(&[&root]).unwrap();
    let mut pipeline = Pipeline::new(config.clone(), &[&root]).unwrap();
    assert!(
        input_checker::check_inputs(&config, &[&root], Profile::Integrity)
            .unwrap()
            .passed()
    );
    let tables = pipeline.table_names();
    let checkpoints = pipeline.checkpoints().to_vec();
    input_checker::run(&mut pipeline).unwrap();
    assert_eq!(pipeline.table_names(), tables);
    assert_eq!(pipeline.checkpoints(), checkpoints);
    // Alter disposable inputs only. Distinct 64-bit household IDs must not
    // collide through an f64 conversion.
    std::fs::write(
        root.join("persons.csv"),
        "person_id,household_id,age\n0,9007199254740992,18\n1,9007199254740994,65\n",
    )
    .unwrap();
    assert!(
        !input_checker::check_inputs(&config, &[&root], Profile::Integrity)
            .unwrap()
            .passed()
    );
    std::fs::write(
        root.join("persons.csv"),
        "person_id,household_id,age\n0,9007199254740993,bad\n1,9007199254740994,65\n",
    )
    .unwrap();
    assert!(
        !input_checker::check_inputs(&config, &[&root], Profile::Integrity)
            .unwrap()
            .passed()
    );
    // A missing file is an I/O error before any model state changes.
    std::fs::rename(root.join("persons.csv"), root.join("persons-missing.csv")).unwrap();
    assert!(input_checker::check_pipeline(&pipeline, Profile::Integrity).is_err());
    std::fs::rename(root.join("persons-missing.csv"), root.join("persons.csv")).unwrap();
    std::fs::write(
        root.join("persons.csv"),
        "person_id,household_id,age\n0,9007199254740993,18,extra\n",
    )
    .unwrap();
    assert!(input_checker::check_pipeline(&pipeline, Profile::Integrity).is_err());
}

#[test]
fn synthesis_profile_counts_group_quarters_people_and_keeps_net_losses() {
    use tm_abm::config::Config;
    let root = fixtures::workspace_root().join("target/review-input-checks/synth-reader");
    std::fs::create_dir_all(&root).unwrap();
    let put = |name: &str, content: &str| std::fs::write(root.join(name), content).unwrap();
    // GQ type is absent from keep_columns, as in the real model pack.
    put(
        "settings.yaml",
        "recode_pipeline_columns: false\ninput_table_list:\n  - {tablename: households, filename: households.csv, keep_columns: [home_zone_id, hhsize, income, auto_ownership, num_workers]}\n  - {tablename: persons, filename: persons.csv}\n  - {tablename: land_use, filename: land_use.csv}\n",
    );
    let households = "household_id,home_zone_id,hhsize,gqtype,income,auto_ownership,num_workers\n10,1,2,0,-2000,1,1\n21,1,1,2,250,-9,0\n";
    let people = "person_id,household_id,age,pemploy\n8,10,39,1\n9,10,6,4\n10,21,22,3\n";
    let land = "zone_id,TOTHH,TOTPOP,TOTEMP,RETEMPN,FPSEMPN,HEREMPN,OTHEMPN,AGREMPN,MWTEMPN\n1,1,3,1,0,0,0,0,1,0\n";
    put("households.csv", households);
    put("persons.csv", people);
    put("land_use.csv", land);
    let config = Config::open(&[&root]).unwrap();
    let check =
        || input_checker::check_inputs(&config, &[&root], Profile::SynthesizedRegion).unwrap();
    check().require_valid().unwrap();
    for (name, valid, from, to, expected) in [
        (
            "households.csv",
            households,
            ",250,-9,",
            ",250,-8,",
            "check_vehicle_count",
        ),
        (
            "households.csv",
            households,
            ",-2000,1,",
            ",-2000,-9,",
            "check_vehicle_count",
        ),
        (
            "households.csv",
            households,
            ",2,250,",
            ",4,250,",
            "gqtype.max",
        ),
        (
            "land_use.csv",
            land,
            "1,1,3,1,",
            "1,2,3,1,",
            "check_hh_per_zone",
        ),
        (
            "land_use.csv",
            land,
            "1,1,3,1,",
            "1,1,2,1,",
            "check_pop_per_zone",
        ),
        (
            "persons.csv",
            people,
            "9,10,6,4",
            "9,21,6,4",
            "check_persons_per_household",
        ),
        (
            "persons.csv",
            people,
            "9,10,6,4",
            "9,99,6,4",
            "check_persons_in_households",
        ),
    ] {
        put(name, &valid.replace(from, to));
        let report = check();
        assert!(
            !report.passed() && report.issues.iter().any(|i| i.rule == expected),
            "{expected}: {report:?}"
        );
        put(name, valid);
    }
    check().require_valid().unwrap();
}

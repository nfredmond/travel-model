//! Compare the extended MTC prototype population and its use by simulated people
//! with the named workflow steps in ActivitySim 1.6.0. No expected table is
//! loaded into the native pipeline.

mod matrix_support;
mod output_support;
mod pipeline_support;

use pipeline_support::{Totals, data_dir, record, skim_source};
use tm_abm::{
    config::Config,
    input_checker::{self, Severity},
    pipeline::Pipeline,
};
use tm_core::table::Table;
use tm_parity::{compare_exact, ledger};
use tm_parity::{fixtures, parquet};

const ROOT: &str = "disaggregate_accessibility";
const INIT: &str = "initialize_proto_population";
const ACCESS: &str = "compute_disaggregate_accessibility";
const TRANSFER: &str = "initialize_households";

fn pipeline(case: &str) -> Pipeline {
    pipeline_with_output(case, None)
}

fn pipeline_with_output(case: &str, dir: Option<std::path::PathBuf>) -> Pipeline {
    let root = fixtures::path(ROOT);
    let dirs = [
        root.join(case).join("override"),
        root.join("test"),
        root.join("extended"),
        root.join("base"),
    ];
    let mut p = Pipeline::new(
        Config::open(&dirs).unwrap(),
        &[data_dir(), root.join("data")],
    )
    .unwrap();
    p.set_output_dir(dir);
    p.load_skims(&skim_source()).unwrap();
    p.run_model("input_checker").unwrap();
    p
}

#[test]
fn highway_inputs_match_extended_schema() {
    let root = fixtures::path(ROOT);
    let schema = fixtures::path("input_checker");
    let raw = std::fs::read(schema.join("cases.json")).unwrap();
    let fx: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let cases = fx["network"].as_array().unwrap();
    assert_eq!(cases.len(), 27);
    let skims = skim_source();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let custom = schema.join("network").join(name);
        let dirs = [
            custom.clone(),
            root.join("test"),
            root.join("extended"),
            root.join("base"),
        ];
        let mut p = Pipeline::new(Config::open(&dirs).unwrap(), &[custom, data_dir()]).unwrap();
        p.load_skims(&skims).unwrap();
        let report = input_checker::check_configured(&p).unwrap();
        let mut events = Vec::new();
        for issue in &report.issues {
            if issue.table != "example_hwy_data" {
                assert_eq!(issue.severity, Severity::Warning, "{issue:?}");
                continue;
            }
            if issue.severity == Severity::Warning {
                assert!(
                    issue.message.contains("ABSENT_TEST, ABSENT_COMMENT"),
                    "{issue:?}"
                );
            }
            let level = match issue.severity {
                Severity::Warning => "warning",
                Severity::Error => "error",
            };
            events.push(format!("{}|{}|{level}", issue.table, issue.rule));
        }
        let expected = case["expected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let mut union = events.clone();
        union.extend(expected.iter().cloned());
        union.sort();
        union.dedup();
        let mut observed = union.iter().map(|s| events.contains(s)).collect::<Vec<_>>();
        let mut required = union
            .iter()
            .map(|s| expected.contains(s))
            .collect::<Vec<_>>();
        observed.push(report.passed());
        required.push(case["passed"].as_bool().unwrap());
        ledger::check(
            "ActivitySim 1.6.0",
            "extended highway checks",
            name,
            &compare_exact(&observed, &required),
            &format!("NetworkLinks field rules, skim warning, and acceptance. {union:?}"),
        );
        assert_eq!(events, expected, "{name}");
        assert!(!p.has_table("households"));
    }
}

fn expected(case: &str, name: &str, index: &str) -> Table {
    let f = parquet::read(&format!("{ROOT}/{case}/{name}.parquet"));
    let mut frame = Table::new(name, index, f.i64("__row_id"));
    for (n, c) in f.names.iter().zip(f.columns) {
        if n != "__row_id" {
            frame.set(n, c).unwrap();
        }
    }
    frame
}

fn check_table(totals: &mut Totals, actual: &Table, reference: &Table) {
    totals.same_table(actual, reference, actual.name());
}

#[test]
fn prototype_population() {
    for meta in cases().iter().filter(|m| m["reject"].is_null()) {
        let case = meta["id"].as_str().unwrap();
        let mut p = pipeline(case);
        p.run_model(INIT).unwrap_or_else(|e| panic!("{case} {e}"));
        let mut totals = Totals::default();
        for (table, index) in [
            ("land_use", "zone_id"),
            ("accessibility", "zone_id"),
            ("proto_households", "proto_household_id"),
            ("proto_persons", "proto_person_id"),
            ("proto_tours", "proto_tour_id"),
            ("proto_persons_merged", "proto_person_id"),
            ("school_destination_size", "zone_id"),
            ("workplace_destination_size", "zone_id"),
        ] {
            let actual = p.table(table).unwrap();
            if ["proto_households", "proto_persons", "proto_tours"].contains(&table) {
                assert_eq!(p.channel_for_index(index).unwrap(), table);
                for id in actual.index() {
                    assert!(p.rng().channel(table).unwrap().offset(*id).is_some());
                }
            }
            check_table(&mut totals, actual, &expected(case, table, index));
        }
        assert!(!p.has_table("persons"));
        assert!(!p.has_table("households"));
        record(INIT, case, "extended population from raw inputs", &totals);
    }
}

fn cases() -> Vec<serde_json::Value> {
    let raw = std::fs::read(fixtures::path(ROOT).join("manifest.json")).unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(doc["commit"], "8ca6741c83e44e70fbfe718cb91066dece989805");
    let cases = doc["cases"].as_array().unwrap();
    let names: Vec<_> = cases.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "published",
            "published_shadow",
            "seed1_shadow",
            "students",
            "all_destinations",
            "short_sample",
            "weighted",
            "partial_transfer",
            "product",
            "product_reordered",
            "no_household_match",
            "no_person_match",
            "missing_weight",
            "missing_join",
            "product_bad_join",
            "product_bad_filter"
        ]
    );
    assert_eq!(cases[0]["published_columns"], 104);
    cases.clone()
}

fn compare_frames(totals: &mut Totals, case: &str, tables: &[Table], manifest: &serde_json::Value) {
    let entries = manifest.as_array().unwrap();
    assert_eq!(tables.len(), entries.len(), "{case} table count");
    for (table, entry) in tables.iter().zip(entries) {
        let name = entry["name"].as_str().unwrap();
        let index = entry["index"].as_str().unwrap();
        assert_eq!(table.name(), name, "{case} frame name");
        let reference = expected(case, name, index);
        assert_eq!(entry["rows"].as_u64().unwrap() as usize, reference.len());
        check_table(totals, table, &reference);
    }
}

fn check_step(
    case: &str,
    p: &mut Pipeline,
    meta: &serde_json::Value,
    step: &str,
    description_label: &str,
) {
    let description = meta["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == step)
        .unwrap();
    let mut totals = Totals::default();
    let mut channels = description["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect::<Vec<_>>();
    channels.sort_unstable();
    assert_eq!(channels, p.rng().channel_names().collect::<Vec<_>>());
    let records = description["tables"].as_array().unwrap();
    if step == ACCESS {
        let mut actual = p
            .table_names()
            .into_iter()
            .filter(|n| n.ends_with("_accessibility"))
            .collect::<Vec<_>>();
        let mut want = records
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        actual.sort();
        want.sort();
        assert_eq!(actual, want, "{case} access table names");
    }
    for record in records {
        let name = record["name"].as_str().unwrap();
        let reference = expected(case, name, record["index"].as_str().unwrap());
        let temporary;
        let table = if name == "persons_merged" {
            temporary = tm_abm::steps::tables::persons_merged(p).unwrap();
            &temporary
        } else {
            p.table(name).unwrap()
        };
        if name == "non_mandatory_tour_destination_accessibility" {
            // Python uses a set for the extra tour fields. Only these
            // columns have unspecified order. The person columns are fixed.
            let prefix = p
                .table("proto_persons_merged")
                .unwrap()
                .column_names()
                .len()
                + 1;
            assert_eq!(table.column_names().len(), reference.column_names().len());
            assert_eq!(
                table.column_names()[..prefix],
                reference.column_names()[..prefix]
            );
            let mut ordered = Table::new(name, reference.index_name(), reference.index().to_vec());
            for key in table.column_names() {
                ordered
                    .set(key, reference.column(key).unwrap().clone())
                    .unwrap();
            }
            check_table(&mut totals, table, &ordered);
        } else {
            check_table(&mut totals, table, &reference);
        }
    }
    record(step, case, description_label, &totals);
}

#[test]
fn prototype_accessibility() {
    use tm_abm::steps::disaggregate_accessibility::{AccessibilityTrace, compute_with_trace};
    use tm_core::table::Column;
    for meta in cases().iter().filter(|m| m["reject"].is_null()) {
        let case = meta["id"].as_str().unwrap();
        let mut p = pipeline(case);
        p.run_model(INIT).unwrap();
        let mut trace = AccessibilityTrace::default();
        p.run_step(ACCESS, |p| compute_with_trace(p, &mut trace))
            .unwrap_or_else(|e| panic!("{case} {e}"));
        let mut totals = Totals::default();
        let draws = trace
            .sampling
            .draws
            .iter()
            .enumerate()
            .map(|(i, draw)| {
                let mut f = Table::new(&format!("draws_{i}"), &draw.index_name, draw.ids.clone());
                assert_eq!(draw.ids.len() * draw.count, draw.values.len());
                for col in 0..draw.count {
                    f.set(
                        &col.to_string(),
                        Column::I64(
                            draw.values
                                .chunks_exact(draw.count)
                                .map(|row| row[col].to_bits() as i64)
                                .collect(),
                        ),
                    )
                    .unwrap();
                }
                f
            })
            .collect::<Vec<_>>();
        compare_frames(&mut totals, case, &draws, &meta["uniforms"]);
        compare_frames(&mut totals, case, &trace.offsets, &meta["offsets"]);
        record(ACCESS, case, "uniform bits and channel offsets", &totals);
        let mut totals = Totals::default();
        compare_frames(&mut totals, case, &trace.sampling.samples, &meta["samples"]);
        record(
            ACCESS,
            case,
            "destination samples and mode logsums",
            &totals,
        );
        check_step(
            case,
            &mut p,
            meta,
            ACCESS,
            "traced extended workflow tables",
        );
        assert!(!p.has_table("persons"));
        assert!(!p.has_table("households"));
    }
}

#[test]
fn transfer_to_simulated_people() {
    use tm_abm::steps::disaggregate_accessibility::find_nearest_accessibility_zone;
    for meta in cases().iter().filter(|m| m["reject"].is_null()) {
        let case = meta["id"].as_str().unwrap();
        let mut p = pipeline(case);
        for step in [INIT, ACCESS, "initialize_landuse", TRANSFER] {
            p.run_model(step).unwrap_or_else(|e| panic!("{case} {e}"));
        }
        check_step(
            case,
            &mut p,
            meta,
            TRANSFER,
            "transferred extended workflow tables",
        );
        let people = tm_abm::steps::tables::persons_merged(&mut p).unwrap();
        let matched = find_nearest_accessibility_zone(
            &p,
            &people,
            p.table("proto_disaggregate_accessibility").unwrap(),
        )
        .unwrap();
        let mut subset = Table::new("matches", matched.index_name(), matched.index().to_vec());
        for key in [
            "home_zone_id",
            "nearest_accessibility_zone_id",
            "auto_ownership",
            "income_segment",
            "age",
        ] {
            subset
                .set(key, matched.column(key).unwrap().clone())
                .unwrap();
        }
        let mut totals = Totals::default();
        check_table(
            &mut totals,
            &subset,
            &expected(case, "matches", "person_id"),
        );
        record(
            TRANSFER,
            case,
            "nearest prototype zone and matching keys",
            &totals,
        );
    }
}

#[test]
fn upstream_rejections() {
    for row in cases().iter().filter(|m| !m["reject"].is_null()) {
        let case = row["id"].as_str().unwrap();
        let mut p = pipeline(case);
        let expected = row["reject"]["step"].as_str().unwrap();
        let reason = row["reject"]["reason"].as_str().unwrap();
        let mut failed = None;
        for step in [INIT, ACCESS, "initialize_landuse", TRANSFER] {
            if let Err(e) = p.run_model(step) {
                failed = Some((step, e.to_string()));
                break;
            }
        }
        let right_step = failed.as_ref().is_some_and(|(step, _)| *step == expected);
        let right_reason = failed
            .as_ref()
            .is_some_and(|(_, message)| message.contains(reason));
        ledger::check(
            "ActivitySim 1.6.0",
            "Prototype accessibility rejections",
            case,
            &compare_exact(&[right_step, right_reason], &[true, true]),
            &format!("{expected} rejects {reason}"),
        );
        assert!(right_step && right_reason, "{case} {failed:?}");
    }
}

#[test]
fn extended_regression_from_raw_inputs() {
    for meta in cases().iter().take(2) {
        let case = meta["id"].as_str().unwrap();
        let output = std::env::temp_dir().join(format!(
            "tm-extended-{}-{}-{case}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&output).unwrap();
        eprintln!("Checking {}", output.display());
        let mut p = pipeline_with_output(case, Some(output.clone()));
        let expected_steps = meta["chain"].as_array().unwrap();
        assert_eq!(expected_steps.len(), 39);
        let model_names = p.config().settings().models().unwrap().unwrap();
        assert_eq!(model_names.len(), expected_steps.len());
        for (step, entry) in model_names.iter().zip(expected_steps) {
            assert_eq!(step, entry["step"].as_str().unwrap());
            if step == "input_checker" {
                continue;
            }
            p.run_model(step)
                .unwrap_or_else(|e| panic!("{case} {step}: {e}"));
            if step == "track_skim_usage" {
                assert_eq!(meta["used_skims"].as_array().unwrap().len(), 175);
                matrix_support::check_usage(
                    case,
                    &p,
                    &output,
                    &fixtures::path(ROOT).join(case),
                    &meta["used_skims"],
                );
            }
            if step == INIT || step == ACCESS {
                check_step(
                    case,
                    &mut p,
                    meta,
                    step,
                    "registered extended workflow tables",
                );
                continue;
            }
            let mut totals = Totals::default();
            let records = entry["tables"].as_array().unwrap();
            let mut names = records
                .iter()
                .map(|r| r["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            names.sort();
            let checkpoint = p.last_checkpoint().unwrap();
            assert_eq!(&checkpoint.name, step);
            totals.table_set(&checkpoint.tables, &names);
            for desc in records {
                let name = desc["name"].as_str().unwrap();
                let index = desc["index"].as_str().unwrap();
                let key = format!("{case}/checkpoints/{step}");
                let expected = expected(&key, name, index);
                // Same SCHOOL_ESCORT_SIDE_TABLES rule as the standalone escort port.
                totals.values_only = matches!(
                    name,
                    "school_escort_tours" | "school_escort_trips" | "escort_bundles"
                );
                check_table(&mut totals, p.table(name).unwrap(), &expected);
            }
            record(step, case, "extended chain from raw inputs", &totals);
        }
        assert_eq!(p.checkpoints().len(), 39);
        let reference = fixtures::path(ROOT).join(case);
        for name in ["data_dict.csv", "data_dict.txt"] {
            let read = |path| std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
            let ours = read(output.join(name));
            let theirs = read(reference.join(name));
            ledger::check(
                "ActivitySim 1.6.0",
                "Extended data dictionary",
                &format!("{case} {name}"),
                &compare_exact(
                    &ours.split('\n').collect::<Vec<_>>(),
                    &theirs.split('\n').collect::<Vec<_>>(),
                ),
                "Table order, shapes, index and column types, first checkpoint, text spacing and line order",
            );
        }
        matrix_support::check_matrices(
            ROOT,
            case,
            &output,
            &p,
            meta["matrices"].as_array().unwrap(),
        );
        for name in [
            "final_trips.csv",
            "final_vehicles.csv",
            "final_proto_disaggregate_accessibility.csv",
        ] {
            output_support::csv(case, name, &output, &reference);
        }
        let mut names = std::fs::read_dir(&output)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|s| s.starts_with("final_"))
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            [
                "final_proto_disaggregate_accessibility.csv",
                "final_trips.csv",
                "final_vehicles.csv"
            ]
        );
        std::fs::remove_dir_all(output).unwrap();
    }
}

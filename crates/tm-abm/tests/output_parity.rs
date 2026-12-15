//! Synthetic CSV and schema exports using real upstream workflow steps.
//! The extended regression separately checks the unmodified MTC settings.
mod output_support;

use output_support::{SOURCE, read};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tm_abm::{config::Config, pipeline::Pipeline};
use tm_core::table::{Column, Table};
use tm_parity::{compare_exact, fixtures, ledger};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tm-output-{}-{}-{name}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    dir
}

fn make(doc: &Value, config: &Path, dir: &Path) -> Pipeline {
    let root = fixtures::path("output_tables");
    let mut p = Pipeline::new(Config::open(&[config, &root]).unwrap(), &[&root]).unwrap();
    p.set_output_dir(Some(dir.to_owned()));
    for step in ["original", "changed"] {
        for input in doc["inputs"][step].as_array().unwrap() {
            let mut t = Table::new(
                input["name"].as_str().unwrap(),
                input["index"].as_str().unwrap(),
                input["ids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_i64().unwrap())
                    .collect(),
            );
            for field in input["fields"].as_array().unwrap() {
                let key = field.as_str().unwrap();
                let rows = input["columns"][key].as_array().unwrap();
                let column = if rows.iter().all(Value::is_boolean) {
                    Column::Bool(rows.iter().map(|v| v.as_bool().unwrap()).collect())
                } else if rows.iter().all(Value::is_i64) {
                    Column::I64(rows.iter().map(|v| v.as_i64().unwrap()).collect())
                } else if rows.iter().all(|x| x.is_number() || x.is_null()) {
                    Column::F64(
                        rows.iter()
                            .map(|x| x.as_f64().unwrap_or(f64::NAN))
                            .collect(),
                    )
                } else {
                    assert!(rows.iter().all(|x| x.is_string() || x.is_null()));
                    Column::Str(rows.iter().map(|x| x.as_str().map(str::to_owned)).collect())
                };
                t.set(key, column).unwrap();
            }
            p.add_table(t).unwrap();
        }
        p.add_checkpoint(step);
    }
    p
}

fn manifest() -> Value {
    let data = fixtures::read_json("output_tables/manifest.json");
    assert_eq!(data["commit"], "8ca6741c83e44e70fbfe718cb91066dece989805");
    let ids = data["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "no_output",
            "null_output",
            "empty_list",
            "all_tables",
            "skip",
            "unknown",
            "sorted",
            "recode_off",
            "recode",
            "local_map",
            "bare_index",
            "absent_column",
            "checkpoint_inventory",
            "dictionary",
            "dictionary_all",
            "dictionary_csv",
            "dictionary_text",
            "dictionary_small",
            "bad_filter",
            "bad_field",
            "bad_table",
            "bad_period_field",
            "missing_code",
            "large_code",
            "missing_dictionary",
            "bad_action",
            "missing_skip"
        ]
    );
    data
}

fn snapshot(p: &Pipeline) -> Vec<Table> {
    p.table_names()
        .iter()
        .map(|k| p.table(k).unwrap().clone())
        .collect()
}

fn unchanged(p: &Pipeline, before: &[Table]) {
    assert_eq!(
        p.table_names(),
        before.iter().map(|t| t.name()).collect::<Vec<_>>()
    );
    for t in before {
        let other = p.table(t.name()).unwrap();
        assert_eq!(other.index_name(), t.index_name());
        assert_eq!(other.index(), t.index());
        assert_eq!(other.column_names(), t.column_names());
        for k in other.column_names() {
            let a = t.column(k).unwrap();
            let b = other.column(k).unwrap();
            if let (Column::F64(x), Column::F64(y)) = (a, b) {
                assert!(x.iter().zip(y).all(|(l, r)| l.to_bits() == r.to_bits()));
            } else {
                assert_eq!(a, b);
            }
        }
    }
    assert!(p.uncheckpointed_table_names().is_empty());
}

#[test]
fn configured_exports() {
    let doc = manifest();
    let mut count = 0;
    for entry in doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["reject"].is_null())
    {
        count += 1;
        let case = entry["name"].as_str().unwrap();
        let step = entry["step"].as_str().unwrap();
        let source = fixtures::path("output_tables").join(case);
        let dir = scratch(case);
        let mut p = make(&doc, &source, &dir);
        let before = snapshot(&p);
        p.run_model(step).unwrap_or_else(|e| panic!("{case}: {e}"));
        unchanged(&p, &before);
        let mut written = std::fs::read_dir(&dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        written.sort();
        let reference = entry["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        ledger::check(
            SOURCE,
            "Selected output files",
            case,
            &compare_exact(&[written], std::slice::from_ref(&reference)),
            "Exact selected file set, including empty selections",
        );
        for name in reference {
            if step == "write_tables" {
                output_support::csv(case, &name, &dir, &source);
            } else {
                let a = read(&dir.join(&name));
                let b = read(&source.join(&name));
                ledger::check(
                    SOURCE,
                    "Schema and checkpoint history",
                    &format!("{case} {name}"),
                    &compare_exact(
                        &a.split('\n').collect::<Vec<_>>(),
                        &b.split('\n').collect::<Vec<_>>(),
                    ),
                    "All lines, including field order, current dtypes and first checkpoint. Normalize CRLF",
                );
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    assert_eq!(count, 17);
}

#[test]
fn output_failures() {
    let doc = manifest();
    let mut count = 0;
    for entry in doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !e["reject"].is_null())
    {
        count += 1;
        let case = entry["name"].as_str().unwrap();
        let step = entry["step"].as_str().unwrap();
        let source = fixtures::path("output_tables").join(case);
        let dir = scratch(case);
        let mut p = make(&doc, &source, &dir);
        let before = snapshot(&p);
        let err = p
            .run_model(step)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        let (class, fragment) = match case {
            "bad_filter" => ("ValueError", "unknown decode_filter"),
            "bad_field" => ("KeyError", "districts.missing"),
            "bad_table" => ("ValueError", "no table 'absent'"),
            "bad_period_field" => ("KeyError", "missing time_period output field"),
            "missing_code" => ("IntCastingNaNError", "cannot decode a missing value"),
            "large_code" => ("IndexError", "out of bounds"),
            "missing_dictionary" => ("ValueError", "no registered tables"),
            "bad_action" => ("TypeError", "expected action"),
            "missing_skip" => ("TypeError", "skip requires"),
            "null_output" => ("ValidationError", "output_tables must be a mapping"),
            _ => panic!("{case}"),
        };
        ledger::check(
            SOURCE,
            "Output configuration rejection",
            case,
            &compare_exact(
                &[entry["reject"] == class, err.contains(fragment)],
                &[true, true],
            ),
            &format!("Source {class}. Native reason must include {fragment:?}. Got {err}"),
        );
        unchanged(&p, &before);
        assert_eq!(p.checkpoints().len(), 2);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(dir).unwrap();
    }
    assert_eq!(count, 10);
}

#[test]
fn unsupported_formats_and_unsafe_names_fail_without_writes() {
    let doc = manifest();
    for (setting, message) in [
        ("file_type: parquet", "CSV only"),
        ("file_type: h5", "CSV only"),
        ("h5_store: true", "CSV only"),
        ("prefix: '../'", "invalid output file name"),
        ("prefix: 'data\\'", "invalid output file name"),
        ("prefix: 'C:'", "invalid output file name"),
        ("prefix: 'NUL.'", "invalid output file name"),
        ("prefix: 'COM1.'", "invalid output file name"),
    ] {
        let config = scratch("unsafe");
        let dir = config.join("out");
        std::fs::write(
            config.join("settings.yaml"),
            format!("output_tables:\n  action: include\n  tables: [persons]\n  {setting}\n"),
        )
        .unwrap();
        let mut p = make(&doc, &config, &dir);
        let result = p.run_model("write_tables").unwrap_err();
        assert!(result.to_string().contains(message), "{setting}: {result}");
        assert_eq!(std::fs::read_dir(&config).unwrap().count(), 1);
        std::fs::remove_dir_all(config).unwrap();
    }
}

#[test]
fn skim_usage_is_per_pipeline_and_incomplete_history_is_explicit() {
    use tm_abm::los::{InMemorySkims, SkimKey, SkimStore};
    let source = InMemorySkims {
        zone_ids: Some(vec![8, 13]),
        shape: (2, 2),
        matrices: vec![
            ("DIST".into(), vec![0., 3., 2., 0.]),
            ("TIME__AM".into(), vec![0., 9., 7., 0.]),
        ],
    };
    let skims = SkimStore::load(&source, &["AM".into()]).unwrap();
    let root = fixtures::path("output_tables");
    let config = root.join("dictionary");
    let new_pipeline =
        || Pipeline::new(Config::open(&[&config, &root]).unwrap(), &[&root]).unwrap();
    let work = scratch("tracking");
    let mut a = new_pipeline();
    a.set_output_dir(Some(work.join("preparation")));
    a.set_skims(skims.clone());
    let wrapper = a.skims().unwrap().clone();
    assert_eq!(
        wrapper
            .lookup(&[8], &[13], &SkimKey::period("TIME", "AM"))
            .unwrap(),
        [9.]
    );
    // Reusing the same matrices in another pipeline must not share lookups.
    let mut b = new_pipeline();
    b.set_skims(wrapper.clone());
    b.set_output_dir(Some(work.join("second")));
    assert_eq!(
        b.skims()
            .unwrap()
            .lookup_3d(&[13], &[8], &["AM"], "TIME")
            .unwrap(),
        [7.]
    );
    a.set_output_dir(Some(work.join("first")));
    for (p, expected) in [
        (
            &mut a,
            "\n### skim_dict usage\n('TIME', 'AM')\nDIST\nTIME\n",
        ),
        (&mut b, "\n### skim_dict usage\nTIME\nDIST\n"),
    ] {
        p.run_model("track_skim_usage").unwrap();
        assert_eq!(
            read(&p.output_dir().unwrap().join("skim_usage.txt")),
            expected
        );
    }
    assert!(skims.usage().is_err());
    let mut late = new_pipeline();
    late.set_skims(skims.clone());
    late.add_checkpoint("missed");
    late.set_output_dir(Some(work.join("late")));
    for step in ["track_skim_usage", "write_data_dictionary"] {
        let err = late.run_model(step).unwrap_err().to_string();
        assert!(err.contains("history is incomplete"), "{step}: {err}");
    }
    assert!(!work.join("late").exists());
    let mut resumed = new_pipeline();
    resumed.restore_checkpoint("saved", vec![]).unwrap();
    resumed.set_output_dir(Some(work.join("resumed")));
    resumed.set_skims(skims);
    resumed
        .skims()
        .unwrap()
        .lookup(&[8], &[13], &SkimKey::plain("DIST"))
        .unwrap();
    resumed.run_model("track_skim_usage").unwrap();
    assert_eq!(
        read(&work.join("resumed/skim_usage.txt")),
        "\n### skim_dict usage\nDIST\nTIME\n"
    );
    // A restart has a new skim log, but cannot recreate prior field lineage.
    let err = resumed
        .run_model("write_data_dictionary")
        .unwrap_err()
        .to_string();
    assert!(err.contains("history is incomplete"), "{err}");
    std::fs::remove_dir_all(work).unwrap();
}

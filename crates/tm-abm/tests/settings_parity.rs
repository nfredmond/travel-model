//! settings.yaml after inheritance equals ActivitySim's merged settings, and
//! the typed settings equal ActivitySim's validated `Settings` model.

mod common;

use common::{ASIM, compare_lines, decode, flatten, pack_configs};
use tm_abm::config::{Config, IndexCol};
use tm_abm::yaml::Value;
use tm_parity::{fixtures, ledger};

fn dirs_for(case: &str) -> Vec<std::path::PathBuf> {
    match case {
        "trace_run" => vec![
            fixtures::path("prototype_mtc/trace/_runs/instrumented/configs_override"),
            pack_configs(),
        ],
        "example_only" => vec![pack_configs()],
        other => panic!("unknown case {other}"),
    }
}

/// Typed settings as lines, from the Rust view.
fn typed_lines(config: &Config) -> Vec<String> {
    let s = config.settings();
    let mut out = vec![
        format!("models\t{:?}", s.models().unwrap()),
        format!(
            "households_sample_size\t{:?}",
            s.households_sample_size().unwrap()
        ),
        format!("rng_base_seed\t{:?}", s.rng_base_seed().unwrap()),
        format!(
            "recode_pipeline_columns\t{}",
            s.recode_pipeline_columns().unwrap()
        ),
        format!("sharrow\t{}", s.sharrow().unwrap()),
        format!("use_shadow_pricing\t{}", s.use_shadow_pricing().unwrap()),
        format!("skip_failed_choices\t{}", s.skip_failed_choices().unwrap()),
        format!("trace_hh_id\t{:?}", s.trace_hh_id().unwrap()),
        format!("chunk_size\t{}", s.chunk_size().unwrap()),
    ];
    for t in s.input_table_list().unwrap() {
        let idx = match &t.index_col {
            IndexCol::NotSet => "NOTSET".to_string(),
            IndexCol::None => "None".to_string(),
            IndexCol::Name(n) => n.clone(),
        };
        let pairs = |p: &Vec<(String, String)>| {
            if p.is_empty() {
                "None".to_string()
            } else {
                format!("{p:?}")
            }
        };
        out.push(format!(
            "input_table {}\tfilename {:?}\tindex_col {idx}\trename {}\trecode {}\tkeep {:?}\tdrop {:?}\th5 {:?}\tdtypes {}",
            t.tablename,
            t.filename,
            pairs(&t.rename_columns),
            pairs(&t.recode_columns),
            t.keep_columns,
            t.drop_columns,
            t.h5_tablename,
            pairs(&t.dtypes)
        ));
    }
    out
}

/// The same lines from ActivitySim's validated `Settings.model_dump()`.
fn validated_lines(v: &Value) -> Vec<String> {
    let get = |k: &str| {
        v.get(k)
            .unwrap_or_else(|| panic!("validated settings lack {k}"))
    };
    let opt_int = |k: &str| match get(k) {
        Value::Null => "None".to_string(),
        Value::Int(i) => format!("Some({i})"),
        other => panic!("{k}: {other:?}"),
    };
    let models = match get("models") {
        Value::Null => "None".to_string(),
        Value::Seq(items) => format!(
            "Some({:?})",
            items
                .iter()
                .map(|i| i.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        ),
        other => panic!("models: {other:?}"),
    };
    let b = |k: &str| match get(k) {
        Value::Bool(b) => b.to_string(),
        other => panic!("{k}: {other:?}"),
    };
    let mut out = vec![
        format!("models\t{models}"),
        format!(
            "households_sample_size\t{}",
            opt_int("households_sample_size")
        ),
        format!("rng_base_seed\t{}", opt_int("rng_base_seed")),
        format!("recode_pipeline_columns\t{}", b("recode_pipeline_columns")),
        format!("sharrow\t{}", b("sharrow")),
        format!("use_shadow_pricing\t{}", b("use_shadow_pricing")),
        format!("skip_failed_choices\t{}", b("skip_failed_choices")),
        format!("trace_hh_id\t{}", opt_int("trace_hh_id")),
        format!("chunk_size\t{}", get("chunk_size").as_i64().unwrap()),
    ];
    for t in get("input_table_list").as_seq().unwrap() {
        let s = |k: &str| match t.get(k) {
            Some(Value::Null) | None => None,
            Some(Value::Str(s)) => Some(s.clone()),
            other => panic!("{k}: {other:?}"),
        };
        let pairs = |k: &str| match t.get(k) {
            Some(Value::Null) | None => "None".to_string(),
            Some(Value::Map(m)) => {
                format!(
                    "{:?}",
                    m.iter()
                        .map(|(a, b)| (
                            a.as_str().unwrap().to_string(),
                            b.as_str().unwrap().to_string()
                        ))
                        .collect::<Vec<_>>()
                )
            }
            other => panic!("{k}: {other:?}"),
        };
        let list = |k: &str| match t.get(k) {
            Some(Value::Null) | None => None,
            Some(Value::Seq(items)) => Some(
                items
                    .iter()
                    .map(|i| i.as_str().unwrap().to_string())
                    .collect::<Vec<_>>(),
            ),
            other => panic!("{k}: {other:?}"),
        };
        let idx = match t.get("index_col") {
            Some(Value::Null) => "None".to_string(),
            Some(Value::Str(s)) => s.clone(),
            other => panic!("index_col: {other:?}"),
        };
        out.push(format!(
            "input_table {}\tfilename {:?}\tindex_col {idx}\trename {}\trecode {}\tkeep {:?}\tdrop {:?}\th5 {:?}\tdtypes {}",
            s("tablename").unwrap(),
            s("filename"),
            pairs("rename_columns"),
            pairs("recode_columns"),
            list("keep_columns"),
            list("drop_columns"),
            s("h5_tablename"),
            pairs("dtypes")
        ));
    }
    out
}

#[test]
fn resolved_settings_match_activitysim() {
    let fx = fixtures::read_json("prototype_mtc/configs/settings_resolved.json");
    for (case, label) in [
        ("trace_run", "trace run: override folder, then pack configs"),
        ("example_only", "pack configs alone"),
    ] {
        let f = &fx[case];
        let dirs = dirs_for(case);
        let config = Config::open(&dirs).unwrap_or_else(|e| panic!("{case}: {e}"));

        // Raw merged mapping, key order included, plus the files read.
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        flatten(
            &Value::Map(config.settings().raw().clone()),
            "settings",
            &mut actual,
        );
        flatten(&decode(&f["raw"]), "settings", &mut expected);
        for p in &config.settings().file.source_files {
            let i = dirs
                .iter()
                .position(|d| Some(d.as_path()) == p.parent())
                .expect("source in a config folder");
            actual.push(format!(
                "source\t{i}\t{}",
                p.file_name().unwrap().to_string_lossy()
            ));
        }
        for s in f["source_files"].as_array().unwrap() {
            expected.push(format!("source\t{}\t{}", s[0], s[1].as_str().unwrap()));
        }
        let cmp = compare_lines(&actual, &expected);
        ledger::check(
            ASIM,
            "Settings inheritance",
            &format!("settings.yaml, {label}"),
            &cmp,
            "FileSystem.read_settings_file: merged mapping node by node with key order, and the files read",
        );

        // Typed view against the validated pydantic model (defaults included).
        let cmp = compare_lines(
            &typed_lines(&config),
            &validated_lines(&decode(&f["validated"])),
        );
        ledger::check(
            ASIM,
            "Settings, typed fields",
            &format!("settings.yaml, {label}"),
            &cmp,
            "models, sample size, seed, recode, sharrow, shadow pricing, skip_failed_choices, trace_hh_id, chunk_size, input_table_list against Settings.model_dump()",
        );
    }
}

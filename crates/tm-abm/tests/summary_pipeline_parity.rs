//! Full donor summary settings and preprocessor against the unmodified pinned
//! ActivitySim 1.6.0 step, including preparation tables and every summary CSV.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tm_abm::config::Config;
use tm_abm::los::InMemorySkims;
use tm_abm::pipeline::Pipeline;
use tm_abm::summarize::{Cell, SummaryTable, prepare_tables};
use tm_core::table::{Column, Table};
use tm_parity::{compare_exact, compare_f64, fixtures, ledger, tolerances};

#[derive(Deserialize)]
struct Fixture {
    metadata: serde_json::Value,
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Case {
    name: String,
    settings: String,
    tables: BTreeMap<String, SummaryTable>,
    prepared: BTreeMap<String, SummaryTable>,
    prepared_csv: BTreeMap<String, String>,
    skims: Skims,
    expected: Vec<Expected>,
}
#[derive(Deserialize)]
struct Skims {
    zone_ids: Vec<i64>,
    matrices: Vec<(String, Vec<Option<f64>>)>,
}
#[derive(Deserialize)]
struct Expected {
    output: String,
    table: SummaryTable,
    csv: String,
}

fn fixture() -> Fixture {
    let path = fixtures::root().join("summary_pipeline/pipeline.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("missing summary pipeline fixture {}: {e}; run reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_summary_pipeline.py --out fixtures/summary_pipeline --include-staged",path.display()));
    serde_json::from_str(&text).expect("valid summary pipeline fixture")
}

fn exact(case: &str, part: &str, a: &[String], e: &[String]) {
    ledger::check(
        "ActivitySim 1.6.0",
        "Summary pipeline discrete",
        &format!("{case}-{part}"),
        &compare_exact(a, e),
        "Unmodified donor summarize YAML and preprocessor, same inputs; labels, masks, counts and indexes exact.",
    );
}

fn cells(case: &str, part: &str, a: &[Cell], e: &[Cell]) {
    assert_eq!(a.len(), e.len(), "{case} {part} dimensions");
    let mut ad = Vec::new();
    let mut ed = Vec::new();
    let mut af = Vec::new();
    let mut ef = Vec::new();
    for (i, (a, e)) in a.iter().zip(e).enumerate() {
        match e {
            Cell::Float(v) if v.fract() != 0. && part == "values" => {
                af.push(match a {
                    Cell::Float(x) => *x,
                    Cell::Int(x) => *x as f64,
                    Cell::Null => f64::NAN,
                    _ => panic!("{case} {part} {i}: expected numeric, got {a:?}"),
                });
                ef.push(*v);
            }
            _ => {
                ad.push(if a == e {
                    "equal".into()
                } else {
                    format!("{a:?}")
                });
                ed.push("equal".into());
            }
        }
    }
    if !ad.is_empty() {
        exact(case, part, &ad, &ed);
    }
    if !af.is_empty() {
        ledger::check(
            "ActivitySim 1.6.0",
            "Summary pipeline floats",
            &format!("{case}-{part}"),
            &compare_f64(&af, &ef, tolerances::ACTIVITYSIM_FLOAT),
            "Actual ActivitySim annotation and summary expressions on identical raw tables and float32 skims.",
        );
    }
}

fn table(case: &str, a: &SummaryTable, e: &SummaryTable) {
    exact(
        case,
        "structure",
        &[format!(
            "{}:{}:{}:{:?}:{:?}",
            a.rows.len(),
            a.columns.len(),
            a.series,
            a.name,
            a.index_names
        )],
        &[format!(
            "{}:{}:{}:{:?}:{:?}",
            e.rows.len(),
            e.columns.len(),
            e.series,
            e.name,
            e.index_names
        )],
    );
    cells(case, "columns", &a.columns, &e.columns);
    if !a.index.is_empty() {
        cells(
            case,
            "index",
            &a.index.iter().flatten().cloned().collect::<Vec<_>>(),
            &e.index.iter().flatten().cloned().collect::<Vec<_>>(),
        );
    }
    if !a.rows.is_empty() && !a.columns.is_empty() {
        cells(
            case,
            "values",
            &a.rows.iter().flatten().cloned().collect::<Vec<_>>(),
            &e.rows.iter().flatten().cloned().collect::<Vec<_>>(),
        );
    }
    exact(
        case,
        "categories",
        &[format!("{:?}", a.categories)],
        &[format!("{:?}", e.categories)],
    );
}

fn core(name: &str, d: &SummaryTable) -> Table {
    let mut t = Table::new(
        name,
        d.index_names[0].as_deref().unwrap_or(""),
        d.index
            .iter()
            .map(|k| match k[0] {
                Cell::Int(i) => i,
                _ => panic!("integer fixture index"),
            })
            .collect(),
    );
    for (j, n) in d.columns.iter().enumerate() {
        let Cell::Text(n) = n else {
            panic!("text fixture column")
        };
        let values = d.rows.iter().map(|r| &r[j]).collect::<Vec<_>>();
        let c = if let Some(levels) = d.categories.get(&j) {
            Column::Cat {
                codes: values
                    .iter()
                    .map(|v| levels.iter().position(|c| c == *v).map_or(-1, |i| i as i32))
                    .collect(),
                categories: levels.iter().map(Cell::text_for_test).collect(),
                ordered: true,
            }
        } else if values.iter().all(|v| matches!(v, Cell::Int(_))) {
            Column::I64(
                values
                    .iter()
                    .map(|v| {
                        if let Cell::Int(i) = v {
                            *i
                        } else {
                            unreachable!()
                        }
                    })
                    .collect(),
            )
        } else if values.iter().all(|v| matches!(v, Cell::Bool(_))) {
            Column::Bool(
                values
                    .iter()
                    .map(|v| matches!(v, Cell::Bool(true)))
                    .collect(),
            )
        } else if values
            .iter()
            .all(|v| matches!(v, Cell::Text(_) | Cell::Null))
            && values.iter().any(|v| matches!(v, Cell::Text(_)))
        {
            Column::Str(
                values
                    .iter()
                    .map(|v| {
                        if let Cell::Text(s) = v {
                            Some(s.clone())
                        } else {
                            None
                        }
                    })
                    .collect(),
            )
        } else {
            Column::F64(
                values
                    .iter()
                    .map(|v| match v {
                        Cell::Int(i) => *i as f64,
                        Cell::Float(x) => *x,
                        Cell::Null => f64::NAN,
                        _ => panic!("mixed fixture column"),
                    })
                    .collect(),
            )
        };
        t.set(n, c).unwrap();
    }
    t
}

trait TextForTest {
    fn text_for_test(&self) -> String;
}
impl TextForTest for Cell {
    fn text_for_test(&self) -> String {
        if let Cell::Text(s) = self {
            s.clone()
        } else {
            panic!("text category")
        }
    }
}

fn work(name: &str) -> PathBuf {
    let ledger = PathBuf::from(
        std::env::var_os("TM_PARITY_DIR").expect("set private absolute TM_PARITY_DIR"),
    );
    assert!(ledger.is_absolute(), "private ledger must be absolute");
    let root = ledger
        .parent()
        .unwrap()
        .join(format!("pipeline-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn pipeline(c: &Case, root: &Path) -> Pipeline {
    std::fs::write(root.join("settings.yaml"), "rng_base_seed: 0\n").unwrap();
    for file in [
        "network_los.yaml",
        "summarize.yaml",
        "summarize.csv",
        "summarize_preprocessor.csv",
    ] {
        std::fs::copy(
            fixtures::root().join("summary_pipeline").join(file),
            root.join(file),
        )
        .unwrap();
    }
    let mut p = Pipeline::new(Config::open(&[root]).unwrap(), &[root]).unwrap();
    for (n, d) in &c.tables {
        p.add_table(core(n, d)).unwrap();
    }
    p.load_skims(&InMemorySkims {
        shape: (c.skims.zone_ids.len(), c.skims.zone_ids.len()),
        zone_ids: Some(c.skims.zone_ids.clone()),
        matrices: c
            .skims
            .matrices
            .iter()
            .map(|(n, v)| (n.clone(), v.iter().map(|x| x.unwrap_or(f64::NAN)).collect()))
            .collect(),
    })
    .unwrap();
    p.set_output_dir(Some(root.join("output")));
    p
}

fn snapshot(p: &Pipeline, c: &Case) -> BTreeMap<String, SummaryTable> {
    c.tables
        .keys()
        .map(|n| {
            (
                n.clone(),
                SummaryTable::from_table(p.table(n).unwrap()).unwrap(),
            )
        })
        .collect()
}

fn csv(case: &str, a: &str, e: &str) {
    let a = tm_abm::pandas_csv::read_str(a, Default::default()).unwrap();
    let e = tm_abm::pandas_csv::read_str(e, Default::default()).unwrap();
    exact(case, "csv-headers", &a.names, &e.names);
    assert_eq!(a.len(), e.len(), "{case} CSV rows");
    let convert = |v: tm_abm::pandas_csv::Cell| match v {
        tm_abm::pandas_csv::Cell::Int(i) => Cell::Int(i),
        tm_abm::pandas_csv::Cell::Float(x) if x.is_nan() => Cell::Null,
        tm_abm::pandas_csv::Cell::Float(x) => Cell::Float(x),
        tm_abm::pandas_csv::Cell::Bool(b) => Cell::Bool(b),
        tm_abm::pandas_csv::Cell::Str(s) => Cell::Text(s),
    };
    for j in 0..a.columns.len() {
        let av = (0..a.len())
            .map(|i| convert(a.columns[j].cell(i)))
            .collect::<Vec<_>>();
        let ev = (0..e.len())
            .map(|i| convert(e.columns[j].cell(i)))
            .collect::<Vec<_>>();
        if !av.is_empty() {
            cells(&format!("{case}-csv-column-{j}"), "values", &av, &ev);
        }
    }
}

#[test]
fn actual_donor_summary_workflow_matches() {
    let f = fixture();
    assert_eq!(
        f.metadata["commit"],
        "8ca6741c83e44e70fbfe718cb91066dece989805"
    );
    assert_eq!(f.metadata["actual_shipped_step_executed"], true);
    assert_eq!(f.metadata["actual_export_step_executed"], true);
    assert_eq!(f.metadata["unmodified_donor_settings"], true);
    assert_eq!(f.metadata["rows"], 47);
    assert_eq!(
        f.metadata["periods"]["labels"],
        serde_json::json!(["EA", "EA", "AM", "MD", "PM", "EV"])
    );
    assert_eq!(
        f.metadata["periods"]["periods"],
        serde_json::json!([0, 3, 5, 9, 14, 18, 24])
    );
    assert_eq!(
        f.cases.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        [
            "all_modes_edges",
            "reordered",
            "constant_income",
            "categorical_unused",
            "categorical_mode",
            "categorical_mode_partial",
            "missing_skims",
            "staged_regress10",
            "staged_sampled_seed0"
        ],
        "Rebuild the donor workflows with --include-staged"
    );
    for c in f.cases {
        let root = work(&c.name);
        let mut p = pipeline(&c, &root);
        let before = snapshot(&p, &c);
        let prepared = prepare_tables(&mut p).unwrap_or_else(|e| panic!("{}: {e}", c.name));
        assert_eq!(before, snapshot(&p, &c), "preparation mutated inputs");
        assert_eq!(
            prepared,
            prepare_tables(&mut p).unwrap(),
            "preparation repeatability"
        );
        exact(
            &c.name,
            "prepared-names",
            &prepared.keys().cloned().collect::<Vec<_>>(),
            &c.prepared.keys().cloned().collect::<Vec<_>>(),
        );
        for (n, e) in &c.prepared {
            table(&format!("{}-prepared-{n}", c.name), &prepared[n], e);
        }
        let rows = tm_abm::summarize::read_spec(
            &std::fs::read_to_string(root.join("summarize.csv")).unwrap(),
        )
        .unwrap();
        let results = tm_abm::summarize::compute("summarize.csv", &rows, &prepared).unwrap();
        exact(
            &c.name,
            "output-order",
            &results.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
            &c.expected
                .iter()
                .map(|e| e.output.clone())
                .collect::<Vec<_>>(),
        );
        for ((n, a), e) in results.iter().zip(&c.expected) {
            table(&format!("{}-output-{n}", c.name), a, &e.table);
        }
        tm_abm::summarize::step(&mut p).unwrap_or_else(|e| panic!("{} step: {e}", c.name));
        assert_eq!(before, snapshot(&p, &c), "step mutated inputs");
        let output = root.join("output/summarize");
        assert_eq!(
            std::fs::read_dir(&output).unwrap().count(),
            c.expected.len()
        );
        for e in &c.expected {
            csv(
                &format!("{}-{}", c.name, e.output),
                &std::fs::read_to_string(output.join(format!("{}.csv", e.output))).unwrap(),
                &e.csv,
            );
        }
        let settings = c.settings.replace(
            "EXPORT_PIPELINE_TABLES: false",
            "EXPORT_PIPELINE_TABLES: true",
        );
        std::fs::write(root.join("summarize.yaml"), settings).unwrap();
        tm_abm::summarize::step(&mut p).unwrap();
        for (n, d) in &c.prepared {
            let exported =
                std::fs::read_to_string(output.join("pipeline_tables").join(format!("{n}.csv")))
                    .unwrap();
            assert!(exported.starts_with(d.index_names[0].as_deref().unwrap()));
            csv(
                &format!("{}-export-{n}", c.name),
                &exported,
                &c.prepared_csv[n],
            );
        }
        assert_eq!(before, snapshot(&p, &c), "export mutated inputs");
    }
}

#[test]
fn invalid_preparation_stops_without_writes_or_input_changes() {
    let f = fixture();
    let c = &f.cases[0];
    for (i,setting) in [
        "OUTPUT: ../outside\n",
        "OUTPUT: CON\n",
        "unknown_table: {BIN: []}\n",
        "trips_merged: {SLICERS: []}\n",
        "persons_merged: {BIN: [{column: income, label: bad, type: equal_intervals, bins: 1000000000, label_format: '{rank}'}]}\n",
        "persons_merged: {BIN: [{column: income, label: bad, type: spaced_intervals, lower_bound: 0, interval: 0, label_format: '{rank}'}]}\n",
        "persons_merged: {BIN: [{column: income, label: bad, type: spaced_intervals, lower_bound: 0, interval: 1e-300, label_format: '{rank}'}]}\n",
        "persons_merged: {BIN: [{column: income, label: bad, type: equal_intervals, bins: 10, label_format: '{bad}'}]}\n",
        "persons_merged: {BIN: [{column: income, label: bad, type: spaced_intervals, lower_bound: 0, interval: 10000, label_format: '{rank}'}]}\n",
        "persons_merged: {BIN: [{column: income, label: bad, type: manual_breaks, bin_breaks: [0,2,1], bin_labels: [a,b]}]}\n",
        "preprocessor: {DF: trips_merged, SPEC: absent.csv}\n",
    ].iter().enumerate() {
        let root=work(&format!("invalid-{i}")); let mut p=pipeline(c,&root);let before=snapshot(&p,c);
        std::fs::write(root.join("summarize.yaml"),setting).unwrap();
        let error=tm_abm::summarize::step(&mut p).unwrap_err().to_string();
        assert!(!error.is_empty()); assert!(!root.join("output").exists(),"invalid config wrote output: {setting}");
        assert_eq!(before,snapshot(&p,c));
    }
}

#[test]
fn bounded_syntax_rejects_token_recursion_and_binary_chain_limits() {
    let cases = [
        ("bytes", " ".repeat(16385), "16384 bytes"),
        (
            "tokens",
            format!("pd.Series([{}])", vec!["1"; 600].join(",")),
            "1024 tokens",
        ),
        (
            "nesting",
            format!("{}1{}", "(".repeat(33), ")".repeat(33)),
            "nesting exceeds 32",
        ),
        (
            "unary",
            format!("{}1", "-".repeat(33)),
            "nesting exceeds 32",
        ),
        (
            "binary-chain",
            vec!["1"; 80].join("+"),
            "AST depth exceeds 64",
        ),
        (
            "power-recursion",
            vec!["1"; 80].join("**"),
            "unsupported summary exponentiation",
        ),
    ];
    for (name, expression, diagnostic) in cases {
        let row = tm_abm::summarize::SummaryRow {
            line: 23,
            output: "bounded".into(),
            expression,
        };
        let error = tm_abm::summarize::compute("bounded.csv", &[row], &BTreeMap::new())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(diagnostic) && error.contains("bounded.csv") && error.contains("23"),
            "{name}: {error}"
        );
    }
    let row = tm_abm::summarize::SummaryRow {
        line: 2,
        output: "good".into(),
        expression: "pd.Series(1+2+3, name='n')".into(),
    };
    assert_eq!(
        tm_abm::summarize::compute("bounded.csv", &[row], &BTreeMap::new()).unwrap()[0]
            .1
            .rows,
        vec![vec![Cell::Int(6)]]
    );
    let mut categorical = SummaryTable::new(
        vec!["a".into(), "b".into()],
        vec![vec![Cell::Text("v0".into()), Cell::Text("v0".into())]],
    )
    .unwrap();
    let levels = (0..1001)
        .map(|i| Cell::Text(format!("v{i}")))
        .collect::<Vec<_>>();
    categorical.categories.insert(0, levels.clone());
    categorical.categories.insert(1, levels);
    let tables = BTreeMap::from([("d".into(), categorical)]);
    let row = tm_abm::summarize::SummaryRow {
        line: 24,
        output: "bounded".into(),
        expression: "d.groupby(['a','b']).size()".into(),
    };
    let error = tm_abm::summarize::compute("bounded.csv", &[row], &tables)
        .unwrap_err()
        .to_string();
    assert!(error.contains("1000000 groups"), "{error}");
}

#[test]
fn unbounded_preprocessor_calls_stop_before_evaluation() {
    let f = fixture();
    let c = &f.cases[0];
    let root = work("bounded-preprocessor");
    let mut p = pipeline(c, &root);
    let before = snapshot(&p, c);
    std::fs::write(
        root.join("unsafe.csv"),
        "Description,Target,Expression\n,x,np.zeros(1000000000)\n",
    )
    .unwrap();
    std::fs::write(
        root.join("summarize.yaml"),
        "preprocessor: {DF: trips_merged, SPEC: unsafe.csv}\n",
    )
    .unwrap();
    let error = tm_abm::summarize::step(&mut p).unwrap_err().to_string();
    assert!(
        error.contains("unsupported summary preprocessor"),
        "{error}"
    );
    assert!(!root.join("output").exists());
    assert_eq!(before, snapshot(&p, c));
    // A complete one-to-one rename differs from the donor's aggregates.
    // The pinned pandas fillna rejects these incompatible category sets.
    let root = work("categorical-aggregate");
    let mut p = pipeline(c, &root);
    let mut trips = p.table("trips").unwrap().clone();
    let modes = c.tables["trips"]
        .columns
        .iter()
        .position(|n| n == &Cell::Text("trip_mode".into()))
        .unwrap();
    let mut levels = c.tables["trips"]
        .rows
        .iter()
        .filter_map(|r| {
            if let Cell::Text(s) = &r[modes] {
                Some(s.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    levels.sort();
    levels.dedup();
    let mappings = levels
        .iter()
        .enumerate()
        .map(|(i, name)| format!("        {name}: group{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(root.join("summarize.yaml"),
        format!("trips_merged:\n  AGGREGATE:\n    - column: trip_mode\n      label: major_trip_mode\n      map:\n{mappings}\n")
    ).unwrap();
    let codes = c.tables["trips"]
        .rows
        .iter()
        .map(|r| {
            if let Cell::Text(s) = &r[modes] {
                levels.iter().position(|v| v == s).unwrap() as i32
            } else {
                -1
            }
        })
        .collect();
    trips
        .set(
            "trip_mode",
            Column::Cat {
                codes,
                categories: levels,
                ordered: true,
            },
        )
        .unwrap();
    p.add_table(trips).unwrap();
    let before = snapshot(&p, c);
    let error = tm_abm::summarize::step(&mut p).unwrap_err().to_string();
    assert!(error.contains("one-to-one categorical map"), "{error}");
    assert!(!root.join("output").exists());
    assert_eq!(before, snapshot(&p, c));
}

//! Prepared summary tables against the pinned ActivitySim 1.6.0 summarize
//! function and shipped expressions. See the independent fixture builder.
use serde::Deserialize;
use std::collections::BTreeMap;
use tm_abm::summarize::{Cell, SummaryRow, SummaryTable, compute, read_spec};
use tm_parity::{compare_exact, compare_f64, fixtures, ledger, tolerances};

#[derive(Deserialize)]
struct Fixture {
    metadata: serde_json::Value,
    cases: Vec<Case>,
    negative: Vec<Negative>,
}
#[derive(Deserialize)]
struct Case {
    name: String,
    rows: Vec<SummaryRow>,
    tables: BTreeMap<String, SummaryTable>,
    expected: Vec<Expected>,
}
#[derive(Deserialize)]
struct Expected {
    output: String,
    table: SummaryTable,
    csv: String,
}
#[derive(Deserialize)]
struct Negative {
    expression: String,
    error_type: String,
}

fn fixture() -> Fixture {
    let path = fixtures::root().join("summary_tables/summaries.json");
    let text=std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("missing summary fixture {}: {e}; run reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_summary_fixtures.py --out fixtures/summary_tables",path.display()));
    serde_json::from_str(&text).expect("summary fixture must be valid JSON")
}

fn exact(case: &str, part: &str, actual: &[String], expected: &[String]) {
    ledger::check(
        "ActivitySim 1.6.0",
        "Summary tables discrete",
        &format!("{case}-{part}"),
        &compare_exact(actual, expected),
        "Pinned summarize.py; labels, IDs, counts and missing masks exact; prepared inputs.",
    );
}

fn check_cells(case: &str, part: &str, actual: &[Cell], expected: &[Cell]) {
    assert_eq!(actual.len(), expected.len(), "{case} {part} dimensions");
    let mut discrete = Vec::new();
    let mut reference = Vec::new();
    let mut floats = Vec::new();
    let mut ref_floats = Vec::new();
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        match e {
            Cell::Float(v) if v.fract() == 0. || part == "index" || part == "columns" => {
                discrete.push(if a == e {
                    "equal".into()
                } else {
                    format!("{a:?}")
                });
                reference.push("equal".into());
            }
            Cell::Float(v) => {
                floats.push(match a {
                    Cell::Float(x) => *x,
                    Cell::Int(x) => *x as f64,
                    Cell::Null => f64::NAN,
                    _ => panic!("{case} {part}[{i}] numeric type mismatch {a:?}"),
                });
                ref_floats.push(*v);
            }
            Cell::Int(v) => {
                // pandas may promote an entire pivot column to float because
                // another cell is missing. Exact discrete values still apply.
                discrete.push(match a {
                    Cell::Int(x) => x.to_string(),
                    Cell::Float(x)
                        if x.is_finite() && x.fract() == 0. && x.abs() <= (1u64 << 53) as f64 =>
                    {
                        (*x as i64).to_string()
                    }
                    _ => format!("{a:?}"),
                });
                reference.push(v.to_string());
            }
            _ => {
                discrete.push(format!("{a:?}"));
                reference.push(format!("{e:?}"));
            }
        }
    }
    if !discrete.is_empty() {
        exact(case, part, &discrete, &reference);
    }
    if !floats.is_empty() {
        ledger::check(
            "ActivitySim 1.6.0",
            "Summary tables floats",
            &format!("{case}-{part}"),
            &compare_f64(&floats, &ref_floats, tolerances::ACTIVITYSIM_FLOAT),
            "Same prepared inputs, original summary expressions; deterministic grouped sums.",
        );
    }
}

#[test]
fn summarize_shipped_expressions_match_activitysim() {
    let f = fixture();
    assert_eq!(
        f.metadata["commit"],
        "8ca6741c83e44e70fbfe718cb91066dece989805"
    );
    assert_eq!(f.metadata["actual_shipped_step_executed"], true);
    assert!(
        f.cases
            .iter()
            .any(|c| c.name == "quantile_network_257_equal"),
        "rebuild summary fixtures to exercise ties across the partition threshold"
    );
    let spec =
        std::fs::read_to_string(fixtures::root().join("summary_tables/shipped_summarize.csv"))
            .unwrap();
    let parsed = read_spec(&spec).unwrap();
    assert_eq!(parsed.len(), 47, "rebuild all shipped summary expressions");
    assert_eq!(
        parsed
            .iter()
            .map(|r| (&r.output, &r.expression))
            .collect::<Vec<_>>(),
        f.cases[0]
            .rows
            .iter()
            .map(|r| (&r.output, &r.expression))
            .collect::<Vec<_>>()
    );
    for c in f.cases {
        let inputs_before = c.tables.clone();
        let actual = compute("summarize.csv", &c.rows, &c.tables)
            .unwrap_or_else(|e| panic!("{}: {e}", c.name));
        assert_eq!(c.tables, inputs_before, "summary changed its inputs");
        assert_eq!(
            actual,
            compute("summarize.csv", &c.rows, &c.tables).unwrap(),
            "summary repeat changed output"
        );
        exact(
            &c.name,
            "output-order",
            &actual.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
            &c.expected
                .iter()
                .map(|e| e.output.clone())
                .collect::<Vec<_>>(),
        );
        for ((name, a), e) in actual.iter().zip(&c.expected) {
            let case = format!("{}-{name}", c.name);
            exact(
                &case,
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
                    e.table.rows.len(),
                    e.table.columns.len(),
                    e.table.series,
                    e.table.name,
                    e.table.index_names
                )],
            );
            if !a.columns.is_empty() {
                check_cells(&case, "columns", &a.columns, &e.table.columns);
            }
            if !a.index.is_empty() {
                check_cells(
                    &case,
                    "index",
                    &a.index.iter().flatten().cloned().collect::<Vec<_>>(),
                    &e.table.index.iter().flatten().cloned().collect::<Vec<_>>(),
                );
            }
            if !a.rows.is_empty() && !a.columns.is_empty() {
                check_cells(
                    &case,
                    "values",
                    &a.rows.iter().flatten().cloned().collect::<Vec<_>>(),
                    &e.table.rows.iter().flatten().cloned().collect::<Vec<_>>(),
                );
            }
        }
    }
}

fn core_table(name: &str, d: &SummaryTable) -> tm_core::table::Table {
    use tm_core::table::{Column, Table};
    let mut t = Table::new(
        name,
        d.index_names[0].as_deref().unwrap_or(""),
        d.index
            .iter()
            .map(|k| match k[0] {
                Cell::Int(i) => i,
                _ => panic!("fixture integer index"),
            })
            .collect(),
    );
    for (j, n) in d.columns.iter().enumerate() {
        let Cell::Text(n) = n else {
            panic!("fixture column name");
        };
        let cells = d.rows.iter().map(|r| &r[j]).collect::<Vec<_>>();
        let c = if let Some(categories) = d.categories.get(&j) {
            Column::Cat {
                codes: cells
                    .iter()
                    .map(|c| {
                        categories
                            .iter()
                            .position(|v| v == *c)
                            .map_or(-1, |p| p as i32)
                    })
                    .collect(),
                categories: categories
                    .iter()
                    .map(|c| match c {
                        Cell::Text(s) => s.clone(),
                        _ => panic!("category"),
                    })
                    .collect(),
                ordered: true,
            }
        } else if cells.iter().all(|c| matches!(c, Cell::Int(_))) {
            Column::I64(
                cells
                    .iter()
                    .map(|c| match c {
                        Cell::Int(i) => *i,
                        _ => unreachable!(),
                    })
                    .collect(),
            )
        } else if cells.iter().any(|c| matches!(c, Cell::Text(_))) {
            Column::Str(
                cells
                    .iter()
                    .map(|c| match c {
                        Cell::Text(s) => Some(s.clone()),
                        Cell::Null => None,
                        _ => panic!("mixed strings"),
                    })
                    .collect(),
            )
        } else {
            Column::F64(
                cells
                    .iter()
                    .map(|c| match c {
                        Cell::Int(i) => *i as f64,
                        Cell::Float(f) => *f,
                        Cell::Null => f64::NAN,
                        _ => panic!("numeric"),
                    })
                    .collect(),
            )
        };
        t.set(n, c).unwrap();
    }
    t
}

#[test]
fn pipeline_adapter_writes_prepared_summary_tables() {
    use tm_abm::{config::Config, pandas_csv, pipeline::Pipeline};
    let f = fixture();
    let c = &f.cases[0];
    let work = fixtures::workspace_root()
        .join("target/review-summaries")
        .join(format!("adapter-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("settings.yaml"), "rng_base_seed: 0\n").unwrap();
    std::fs::write(work.join("network_los.yaml"),"zone_system: 1\nskim_time_periods:\n  time_window: 1440\n  period_minutes: 60\n  periods: [0, 24]\n  labels: [AM]\n").unwrap();
    std::fs::write(
        work.join("summarize.yaml"),
        "SPECIFICATION: summarize.csv\nOUTPUT: summarize\nEXPORT_PIPELINE_TABLES: true\n",
    )
    .unwrap();
    let spec =
        std::fs::read_to_string(fixtures::root().join("summary_tables/shipped_summarize.csv"))
            .unwrap();
    std::fs::write(work.join("summarize.csv"), spec).unwrap();
    let mut p = Pipeline::new(Config::open(&[&work]).unwrap(), &[&work]).unwrap();
    for n in [
        "persons",
        "persons_merged",
        "households",
        "households_merged",
        "trips",
        "tours_merged",
        "land_use",
    ] {
        let mut t = core_table(n, &c.tables[n]);
        if n == "trips" {
            let merged = core_table("trips_merged", &c.tables["trips_merged"]);
            for name in ["home_zone_id", "workplace_zone_id", "major_trip_mode"] {
                t.set(name, merged.column(name).unwrap().clone()).unwrap();
            }
        }
        p.add_table(t).unwrap();
    }
    let before = p.table("trips").unwrap().clone();
    p.set_output_dir(Some(work.join("output")));
    tm_abm::summarize::step(&mut p).unwrap();
    assert_eq!(
        SummaryTable::from_table(p.table("trips").unwrap()).unwrap(),
        SummaryTable::from_table(&before).unwrap(),
        "summarize changed pipeline inputs"
    );
    for e in &c.expected {
        let actual = std::fs::read_to_string(
            work.join("output/summarize")
                .join(format!("{}.csv", e.output)),
        )
        .unwrap();
        let a = pandas_csv::read_str(&actual, Default::default()).unwrap();
        let r = pandas_csv::read_str(&e.csv, Default::default()).unwrap();
        exact(
            "pipeline",
            &format!("{}-headers", e.output),
            &a.names,
            &r.names,
        );
        assert_eq!(a.len(), r.len(), "{} rows", e.output);
        for j in 0..a.columns.len() {
            let convert = |c: pandas_csv::Cell| match c {
                pandas_csv::Cell::Int(i) => Cell::Int(i),
                pandas_csv::Cell::Float(f) if f.is_nan() => Cell::Null,
                pandas_csv::Cell::Float(f) => Cell::Float(f),
                pandas_csv::Cell::Bool(b) => Cell::Bool(b),
                pandas_csv::Cell::Str(s) => Cell::Text(s),
            };
            let actual = (0..a.len())
                .map(|i| convert(a.columns[j].cell(i)))
                .collect::<Vec<_>>();
            let reference = (0..r.len())
                .map(|i| convert(r.columns[j].cell(i)))
                .collect::<Vec<_>>();
            if !actual.is_empty() {
                check_cells(
                    "pipeline",
                    &format!("{}-column-{j}", e.output),
                    &actual,
                    &reference,
                );
            }
        }
    }
    assert!(
        work.join("output/summarize/pipeline_tables/trips_merged.csv")
            .exists()
    );
    assert!(
        std::fs::read_to_string(work.join("output/summarize/pipeline_tables/trips_merged.csv"))
            .unwrap()
            .starts_with("trip_id,")
    );
    std::fs::write(
        work.join("summarize.yaml"),
        "preprocessor:\n  DF: trips_merged\n  SPEC: unsupported.csv\n",
    )
    .unwrap();
    assert!(
        tm_abm::summarize::step(&mut p)
            .unwrap_err()
            .to_string()
            .contains("unsupported preparation setting")
    );
}

#[test]
fn summary_upstream_errors_are_errors_with_row_context() {
    let f = fixture();
    let tables = &f.cases[0].tables;
    for (i, n) in f.negative.iter().enumerate() {
        let row = SummaryRow {
            line: 37,
            output: "bad".into(),
            expression: n.expression.clone(),
        };
        let e = compute("negative_summary.csv", &[row], tables)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("negative_summary.csv") && e.contains("37") && e.contains("bad"),
            "{e}"
        );
        exact(
            &format!("negative-{i}"),
            &n.error_type,
            &["error".into()],
            &["error".into()],
        );
    }
}

#[test]
fn unsupported_summary_features_fail_explicitly() {
    let f = fixture();
    let tables = &f.cases[0].tables;
    for expression in [
        "persons_merged.head()",
        "persons_merged.groupby('household_id', sort=False).size()",
        "equal_intervals(persons_merged.income, 5)",
        "quantiles(persons_merged.income, 5, '{left}')",
        "persons_merged.apply(lambda x: x)",
        "__import__('os').system('anything')",
    ] {
        let row = SummaryRow {
            line: 19,
            output: "bad".into(),
            expression: expression.into(),
        };
        let error = compute("unsupported.csv", &[row], tables)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unsupported") && error.contains("19"),
            "{expression}: {error}"
        );
    }
    let mut bounded_tables = BTreeMap::new();
    bounded_tables.insert(
        "q".into(),
        SummaryTable::new(
            vec!["value".into()],
            vec![vec![Cell::Float(0.)], vec![Cell::Null]],
        )
        .unwrap(),
    );
    let row = SummaryRow {
        line: 71,
        output: "ranks".into(),
        expression: "quantiles(q.value, 5, '{rank}')".into(),
    };
    let error = compute("too_few_values.csv", &[row], &bounded_tables)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("too_few_values.csv")
            && error.contains("71")
            && error.contains("two nonmissing"),
        "{error}"
    );
}

#[test]
fn summary_spec_csv_temporaries_and_output_names() {
    let rows = read_spec(
        "Description,Output,Expression\n# comment\n,_n,1\n,x,\"pd.Series(_n, name='a,b')\"\n",
    )
    .unwrap();
    let out = compute("example.csv", &rows, &BTreeMap::new()).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].1.to_csv(), "\"a,b\"\n1\n");
    assert!(read_spec("Output,Expression\nx,\n").is_err());
    assert!(
        compute(
            "bad.csv",
            &[SummaryRow {
                line: 2,
                output: "../escape".into(),
                expression: "1".into()
            }],
            &BTreeMap::new()
        )
        .is_err()
    );
    assert!(
        compute(
            "bad.csv",
            &[SummaryRow {
                line: 2,
                output: "scalar".into(),
                expression: "1".into()
            }],
            &BTreeMap::new()
        )
        .is_err()
    );
    let mut malformed = SummaryTable::new(vec!["a".into()], vec![vec![Cell::Int(1)]]).unwrap();
    malformed.index.clear();
    assert!(malformed.validate().is_err());
}

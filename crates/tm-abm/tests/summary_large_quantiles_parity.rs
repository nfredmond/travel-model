//! Exact ordered identities and labels from the unmodified ActivitySim helper.
//! Sources and environment checks live in build_large_quantiles.py.
use serde::Deserialize;
use std::collections::BTreeMap;
use tm_abm::summarize::{Cell, SummaryRow, SummaryTable, compute};
use tm_parity::{compare_exact, fixtures, ledger};

#[derive(Deserialize)]
struct Fixture {
    metadata: serde_json::Value,
    cases: Vec<Case>,
}
#[derive(Deserialize)]
struct Case {
    name: String,
    bins: usize,
    dtype: String,
    values: Vec<Cell>,
    ids: Vec<i64>,
    expected_ids: Vec<i64>,
    expected_labels: Vec<Cell>,
}

fn fixture() -> Fixture {
    let path = fixtures::root().join("large_quantiles/quantiles.json");
    let source = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("missing large quantile fixture {}: {e}; run reference/upstream/activitysim/.venv/Scripts/python.exe reference/activitysim/build_large_quantiles.py", path.display())
    });
    serde_json::from_str(&source).expect("valid large quantile fixture")
}

fn exact<T: PartialEq + std::fmt::Debug>(case: &str, part: &str, actual: &[T], expected: &[T]) {
    ledger::check(
        "ActivitySim 1.6.0",
        "Large regional quantiles",
        &format!("{case}-{part}"),
        &compare_exact(actual, expected),
        "Unmodified summarize.py:113-134; NumPy 2.2.6 AVX2; exact ordered identities and rank labels.",
    );
}

#[test]
fn large_quantiles_match_activitysim_exactly() {
    let fixture = fixture();
    assert_eq!(
        fixture.metadata["commit"],
        "8ca6741c83e44e70fbfe718cb91066dece989805"
    );
    assert_eq!(fixture.metadata["numpy"], "2.2.6");
    assert_eq!(fixture.metadata["pandas"], "2.3.2");
    assert_eq!(
        fixture.metadata["intel_sort_commit"],
        "9a1b616d5cd4eaf49f7664fb86ccc1d18bad2b8d"
    );
    assert_eq!(
        fixture.metadata["msvc_stl_behavioral_source_commit"],
        "8eca13a3bfd44300c848bb93153cded88168aea4"
    );
    assert_eq!(fixture.metadata["actual_helper_executed"], true);
    assert!(fixture.cases.len() >= 220);
    assert!(fixture.cases.iter().any(|c| c.values.len() > 250000));
    assert!(fixture.cases.iter().any(|c| c.name == "mtc_income"));
    for case in fixture.cases {
        assert!(matches!(case.dtype.as_str(), "float64" | "int64"));
        assert_eq!(case.ids.len(), case.values.len());
        let mut table = SummaryTable::new(
            vec!["value".into()],
            case.values.into_iter().map(|v| vec![v]).collect(),
        )
        .unwrap();
        table.index = case.ids.iter().map(|&id| vec![Cell::Int(id)]).collect();
        table.index_names = vec![Some("zone_id".into())];
        let rows = vec![SummaryRow {
            line: 2,
            output: "quantile".into(),
            expression: format!("quantiles(q.value, {}, '{{rank}}')", case.bins),
        }];
        let tables = BTreeMap::from([("q".into(), table)]);
        let actual = compute("large_quantiles.csv", &rows, &tables)
            .unwrap_or_else(|e| panic!("{}: {e}", case.name));
        assert_eq!(actual.len(), 1);
        let (name, output) = &actual[0];
        assert_eq!(name, "quantile");
        assert!(output.series);
        assert_eq!(output.name, None);
        assert_eq!(output.index_names, vec![Some("zone_id".into())]);
        let ids = output
            .index
            .iter()
            .map(|row| {
                assert_eq!(row.len(), 1);
                let Cell::Int(id) = row[0] else {
                    panic!("integer identity lost")
                };
                id
            })
            .collect::<Vec<_>>();
        exact(
            &case.name,
            "ordered-row-identities",
            &ids,
            &case.expected_ids,
        );
        // Numeric labels compare by exact value using Cell equality. This
        // accepts integral pandas floats, while preserving literal strings
        // such as "1.0" and "nan" in missing-value cases.
        let labels = output
            .rows
            .iter()
            .map(|r| {
                assert_eq!(r.len(), 1);
                r[0].clone()
            })
            .collect::<Vec<_>>();
        let expected_labels = case.expected_labels;
        exact(&case.name, "rank-labels", &labels, &expected_labels);
        let mut assignments = ids.iter().zip(&labels).collect::<Vec<_>>();
        assignments.sort_by_key(|(id, _)| **id);
        let mut expected = case
            .expected_ids
            .iter()
            .zip(&expected_labels)
            .collect::<Vec<_>>();
        expected.sort_by_key(|(id, _)| **id);
        exact(
            &case.name,
            "identity-label-assignments",
            &assignments,
            &expected,
        );
    }
}

#[test]
fn unproven_sort_input_kinds_stop_explicitly() {
    for (value, diagnostic) in [
        (Cell::Float(f64::INFINITY), "infinite values"),
        (Cell::Float(f64::NEG_INFINITY), "infinite values"),
        (Cell::Bool(true), "boolean-sort parity"),
        (Cell::Text("42".into()), "requires numeric data"),
    ] {
        let table = SummaryTable::new(vec!["value".into()], vec![vec![value]; 257]).unwrap();
        let rows = [SummaryRow {
            line: 83,
            output: "rank".into(),
            expression: "quantiles(q.value, 5, '{rank}')".into(),
        }];
        let error = compute(
            "sort_kinds.csv",
            &rows,
            &BTreeMap::from([("q".into(), table)]),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(diagnostic) && error.contains("83"),
            "{error}"
        );
    }
}

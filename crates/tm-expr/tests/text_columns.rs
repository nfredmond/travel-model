//! Text values and indices, from the pinned ActivitySim Python environment.
//! Fixed-width NumPy unicode is compared by label, as with skim time labels.

use serde_json::Value as Json;
use std::rc::Rc;
use tm_core::table::Column;
use tm_expr::value::{Frame, Index, Value};
use tm_expr::{Host, simulate};
use tm_parity::{compare_exact, fixtures, ledger};

struct Empty;
impl Host for Empty {
    fn resolve(&self, _: &str) -> Option<Value> {
        None
    }
}

fn strings(v: &Json) -> Vec<Option<String>> {
    serde_json::from_value(v.clone()).unwrap()
}

#[test]
fn series_case_and_nested_text_choices_match_reference() {
    let data =
        std::fs::read(fixtures::path("text_columns/cases.json")).expect("build_text_fixtures.py");
    let rows: Vec<Json> = serde_json::from_slice(&data).unwrap();
    assert_eq!(rows.len(), 42);
    for (i, row) in rows.iter().enumerate() {
        let ids: Vec<i64> = serde_json::from_value(row["index"].clone()).unwrap();
        let mut frame = Frame::new(Index::new(Some("tour_id"), ids));
        let labels = strings(&row["input"]);
        let text = if row["categorical"].as_bool().unwrap() {
            let mut categories: Vec<_> = labels.iter().flatten().cloned().collect();
            categories.sort();
            categories.dedup();
            let codes = labels
                .iter()
                .map(|s| {
                    s.as_ref()
                        .map_or(-1, |s| categories.binary_search(s).unwrap() as i32)
                })
                .collect();
            Column::Cat {
                codes,
                categories,
                ordered: true,
            }
        } else {
            Column::Str(labels)
        };
        frame.set("text", text);
        frame.set(
            "flag",
            Column::Bool(serde_json::from_value(row["flag"].clone()).unwrap()),
        );
        let df = Rc::new(frame);
        let expr = row["expression"].as_str().unwrap();
        let got = simulate::interp_for(&mut Empty, &df)
            .eval_str(expr)
            .unwrap_or_else(|e| panic!("case {i} {expr}: {e}"));
        let Value::Array(arr) = got else {
            panic!("case {i} returned a scalar")
        };
        let Column::Str(values) = arr.data else {
            panic!("case {i} returned non-text")
        };
        let expected_index: Option<Vec<i64>> =
            serde_json::from_value(row["result_index"].clone()).unwrap();
        let expected = strings(&row["expected"]);
        let index = arr.index.as_ref().map(|ix| ix.values.clone());
        let case = format!("text-{i:02}");
        let note = "pandas 2.3.2 and NumPy 2.2.6 in the pinned ActivitySim environment. Exact labels and missing values. Fixed-width unicode metadata is not represented.";
        ledger::check(
            "ActivitySim 1.6.0",
            "Text column index and length",
            &case,
            &compare_exact(
                &[(index, values.len())],
                &[(expected_index, expected.len())],
            ),
            note,
        );
        if !expected.is_empty() {
            ledger::check(
                "ActivitySim 1.6.0",
                expr,
                &case,
                &compare_exact(&values, &expected),
                note,
            );
        }
    }
}

#[test]
fn string_methods_require_a_text_series_and_valid_arguments() {
    let mut frame = Frame::new(Index::new(None, vec![1, 2]));
    frame.set("text", Column::Str(vec![Some("B".into()), None]));
    frame.set("num", Column::I64(vec![0, 1]));
    let df = Rc::new(frame);
    for expr in [
        "df.num.str.lower()",
        "df.text.values.str.lower()",
        "df.text.str.lower(1)",
        "df.text.str.upper(bad=True)",
        "df.text.str.unhandled()",
        "np.where(df.num == 0, 'yes', 2)",
    ] {
        assert!(
            simulate::interp_for(&mut Empty, &df)
                .eval_str(expr)
                .is_err(),
            "{expr}"
        );
    }
}

//! `network_los.skim_time_period_label` on an ndarray against the three
//! calls ActivitySim 1.6.0 made in `trip_destination`, recorded with their
//! inputs and returned labels in `fixtures/prototype_mtc/trace_tt`.
//!
//! Upstream (`core/los.py:663-675`) runs `pd.cut(periods, breaks, labels,
//! ordered=False).astype(str)`, which for an ndarray returns a NumPy
//! fixed-width unicode array (`<U2`). The test host answers with an ndarray
//! of strings; labels must match exactly.

mod common;

use tm_core::table::Column;
use tm_expr::value::{Series, Value};
use tm_parity::{Comparison, ledger};

#[test]
fn skim_time_period_labels_of_arrays() {
    let periods = common::time_periods();
    let calls = common::tt::label_calls();
    assert_eq!(calls.len(), 3, "trace_tt should hold three array calls");
    let (mut count, mut failures, mut first) = (0usize, 0usize, None);
    for c in &calls {
        assert!(
            c.result_dtype.starts_with("<U"),
            "call {} returned {}",
            c.id,
            c.result_dtype
        );
        let input = Series::array(Column::F64(c.input.clone()));
        let Value::Array(s) = periods.label_array(&input).expect("labels") else {
            panic!("labels are not an array");
        };
        assert!(!s.is_series(), "an ndarray input gives an ndarray");
        let Column::Str(mine) = s.data else {
            panic!("labels are not strings");
        };
        let mine: Vec<String> = mine.into_iter().map(Option::unwrap_or_default).collect();
        let cmp = tm_parity::compare_exact(&mine, &c.labels);
        count += cmp.count;
        failures += cmp.failures;
        if first.is_none() {
            first = cmp
                .first_failure
                .map(|(i, a, b)| (i, format!("step {} call {}: {a}", c.step, c.id), b));
        }
    }
    let cmp = Comparison {
        criterion: "exact".into(),
        count,
        failures,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: first,
    };
    ledger::check(
        "ActivitySim 1.6.0",
        "Skim time period labels (ndarray)",
        "prototype_mtc, 100 households, seed 0",
        &cmp,
        &format!(
            "{} calls in trip_destination; NumPy returned <U2, compared as strings",
            calls.len()
        ),
    );
}

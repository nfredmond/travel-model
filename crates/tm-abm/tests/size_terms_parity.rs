//! The destination size term matrix (`DataFrameMatrix`,
//! `core/skim_dictionary.py:889-971`) as spec rows call it, against the 83
//! rows of the 100-household trace that call `size_terms.get` or
//! `size_terms.get_cols` (all in `trip_destination`: 40 sample rows, 40
//! simulate rows, and 3 preprocessor rows).
//!
//! The matrix is built the way `trip_destination` builds it
//! (`abm/models/trip_destination.py:1425-1431`): the `trip` size terms of the
//! trace run's land use. Each recorded row is evaluated by the expression
//! evaluator over the recorded frame (its `dest_taz` and `purpose`) with the
//! production host ([`tm_abm::host::ModelHost`]) and the matrix bound as
//! `size_terms`; the result's dtype must equal the recorded dtype, integers
//! and booleans must be equal, and floats within `ACTIVITYSIM_FLOAT`.
//!
//! These rows are what `docs/expression-coverage.md` lists as unsupported:
//! the coverage test in `tm-expr` uses its own host, which has no size
//! terms, so the rows are proven here instead.

mod pipeline_support;

use std::rc::Rc;

use pipeline_support::{ASIM, ReferenceCheckpoints, checkpoint_before, new_pipeline, skim_source};
use tm_abm::size_terms::{DataFrameMatrix, SizeTerms, tour_destination_size_terms};
use tm_core::table::{Column, DType};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};
use tm_parity::{Comparison, tolerances};

const TRACE_RUN: &str = "trace/_runs/instrumented";
const STEP_DIR: &str = "prototype_mtc/trace/26_trip_destination";

fn dtype_of(name: &str) -> DType {
    match name {
        "float64" => DType::F64,
        "bool" => DType::Bool,
        "int64" => DType::I64,
        other => panic!("unexpected recorded dtype {other}"),
    }
}

#[test]
fn size_term_rows_match_trace() {
    let reference = ReferenceCheckpoints::read(TRACE_RUN);
    let skims = skim_source();
    let mut p = new_pipeline(TRACE_RUN, &skims);
    let before = checkpoint_before(&reference, "trip_destination");
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    let land_use = p.dataframe("land_use").expect("land use");
    let sizes = SizeTerms::read(&p).expect("size terms");
    let trip = tour_destination_size_terms(&land_use, &sizes, "trip").expect("trip size terms");
    let matrix = Rc::new(DataFrameMatrix::new(&trip).expect("matrix"));

    let index = tm_parity::fixtures::read_json(&format!("{STEP_DIR}/index.json"));
    let mut rows_checked = 0usize;
    let mut values = 0usize;
    let mut failures = 0usize;
    let mut first_failure: Option<(usize, String, String)> = None;
    let mut ours_f = Vec::new();
    let mut theirs_f = Vec::new();
    let mut by_spec: std::collections::BTreeMap<String, usize> = Default::default();
    for call in index["calls"].as_array().expect("calls") {
        let kind = call["kind"].as_str().unwrap_or_default();
        if kind != "eval_interaction_utilities" && kind != "assign_variables" {
            continue;
        }
        let rows: Vec<&serde_json::Value> = call["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .filter(|r| {
                r["expression"]
                    .as_str()
                    .is_some_and(|e| e.contains("size_terms"))
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        let table = call
            .get("df")
            .or_else(|| call.get("input"))
            .and_then(|v| v.as_str())
            .expect("recorded frame");
        let input = tm_parity::parquet::read(&format!("{STEP_DIR}/{table}"));
        let n = input.len();
        let mut df = Frame::new(Index::new(None, (0..n as i64).collect()));
        for c in ["dest_taz", "purpose"] {
            if input.has(c) {
                df.set(c, input.column(c).clone());
            }
        }
        let df = Rc::new(df);
        let raw = tm_parity::parquet::read(&format!(
            "{STEP_DIR}/{}",
            call["files"]["raw"].as_str().expect("raw file")
        ));
        let mut host = p.host();
        host.bind_size_terms("size_terms", matrix.clone());
        for r in rows {
            let expression = r["expression"].as_str().expect("expression");
            let mut interp = tm_expr::interaction::interp_for(&mut host, &df);
            let got = if kind == "assign_variables" {
                interp.eval_str(expression)
            } else {
                tm_expr::interaction::eval_row(&mut interp, &df, expression, 1.0).map(|x| x.raw)
            }
            .unwrap_or_else(|e| panic!("{expression}: {}", e.message));
            let Value::Array(s) = got else {
                panic!("{expression}: result is not an array or Series");
            };
            let theirs = raw.column(r["column"].as_str().expect("column"));
            let want = dtype_of(r["dtype"].as_str().expect("dtype"));
            rows_checked += 1;
            *by_spec
                .entry(call["spec_file"].as_str().unwrap_or("?").to_string())
                .or_default() += 1;
            values += 1;
            if s.data.dtype() != want {
                failures += 1;
                first_failure.get_or_insert((
                    values,
                    format!("{expression}: dtype {}", s.data.dtype()),
                    want.to_string(),
                ));
                continue;
            }
            match want {
                DType::F64 => {
                    ours_f.extend(s.data.to_f64().expect("floats"));
                    theirs_f.extend(theirs.to_f64().expect("floats"));
                    values += n;
                }
                _ => {
                    let a = match &s.data {
                        Column::Bool(v) => v.iter().map(|&b| i64::from(b)).collect(),
                        c => c.to_i64().expect("ints"),
                    };
                    let e = match theirs {
                        Column::Bool(v) => v.iter().map(|&b| i64::from(b)).collect(),
                        c => c.to_i64().expect("ints"),
                    };
                    for i in 0..n {
                        values += 1;
                        if a[i] != e[i] {
                            failures += 1;
                            first_failure.get_or_insert((
                                values,
                                format!("{expression} row {i}: {}", a[i]),
                                e[i].to_string(),
                            ));
                        }
                    }
                }
            }
        }
    }
    let fcmp = tm_parity::compare_f64(&ours_f, &theirs_f, tolerances::ACTIVITYSIM_FLOAT);
    let spec_note: Vec<String> = by_spec.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    eprintln!(
        "size_terms rows: {rows_checked} rows, {values} checks, {failures} discrete failures; {} floats, {} outside, worst abs {:e} rel {:e}; {}",
        fcmp.count,
        fcmp.failures,
        fcmp.max_abs_err,
        fcmp.max_rel_err,
        spec_note.join("; ")
    );
    assert_eq!(rows_checked, 83, "the trace holds 83 size_terms rows");
    let cmp = Comparison {
        criterion: "dtype, integers, and booleans exact; floats within 1e-8 + 1e-6 x reference"
            .to_string(),
        count: values,
        failures: failures + fcmp.failures,
        max_abs_err: fcmp.max_abs_err,
        max_rel_err: fcmp.max_rel_err,
        first_failure: first_failure.or(fcmp.first_failure.clone()),
    };
    tm_parity::ledger::check(
        ASIM,
        "Destination size term matrix (DataFrameMatrix, core/skim_dictionary.py)",
        "trace run, 100 households, seed 0, trip_destination spec rows",
        &cmp,
        &format!(
            "{rows_checked} spec rows calling size_terms.get or size_terms.get_cols; {}",
            spec_note.join("; ")
        ),
    );
}

//! Replays every recorded `assign_variables`, `eval_utilities`,
//! `eval_variables`, and `eval_interaction_utilities` call of a step and
//! compares each row with the trace.
//!
//! Rows run in order with the evaluator's own results feeding later rows.
//! When a row cannot be evaluated or does not match, the recorded result is
//! fed forward instead (when the trace holds it), so each row's verdict
//! depends on its own expression and the recorded inputs, not on an earlier
//! row's failure.

use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::Value as Json;
use tm_core::table::Column;
use tm_expr::assign::Assigner;
use tm_expr::error::{ErrorKind, EvalError};
use tm_expr::spec::AssignRow;
use tm_expr::value::{Frame, Series, Value};
use tm_expr::{interaction, simulate};
use tm_parity::parquet;

use super::{
    FixtureSkims, Lookup, RowCheck, Step, TraceHost, compare_columns, compare_scalar, describe,
    json_scalar,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Match,
    Differ(String),
    Unsupported(String),
}

#[derive(Clone, Debug)]
pub struct RowOutcome {
    pub spec_file: String,
    pub call_id: i64,
    pub call_kind: String,
    pub row: usize,
    pub expression: String,
    pub status: Status,
    pub check: RowCheck,
}

/// A check on a whole call (utilities, the expression-values matrix,
/// interaction terms, skim lookups, random draws).
#[derive(Clone, Debug)]
pub struct CallCheck {
    pub spec_file: String,
    pub call_id: i64,
    pub what: String,
    pub check: RowCheck,
}

#[derive(Default)]
pub struct StepReport {
    pub rows: Vec<RowOutcome>,
    pub calls: Vec<CallCheck>,
    /// Calls per spec file.
    pub call_counts: BTreeMap<String, usize>,
}

pub const KINDS: &[&str] = &[
    "assign_variables",
    "eval_utilities",
    "eval_variables",
    "eval_interaction_utilities",
];

pub fn spec_name(call: &Json) -> String {
    match call["spec_file"].as_str() {
        Some(s) => s.to_string(),
        None => match call["kind"].as_str() {
            Some("eval_variables") => {
                "CDAP fixed proportions (eval_variables, built in code)".to_string()
            }
            Some("eval_utilities") => "CDAP interaction spec (built in code)".to_string(),
            _ => format!("unmatched spec ({})", call["label"].as_str().unwrap_or("?")),
        },
    }
}

pub fn run_step(
    step: &Step,
    settings: &Rc<std::collections::HashMap<String, Value>>,
    skims: &Rc<FixtureSkims>,
) -> StepReport {
    let mut report = StepReport::default();
    for call in step.calls() {
        let kind = call["kind"].as_str().unwrap_or("");
        if !KINDS.contains(&kind) {
            continue;
        }
        *report.call_counts.entry(spec_name(call)).or_insert(0) += 1;
        let host = TraceHost::for_call(step, call, settings.clone(), skims.clone());
        match kind {
            "assign_variables" => run_assign(step, call, host, &mut report),
            "eval_utilities" | "eval_variables" => run_simulate(step, call, host, &mut report),
            _ => run_interaction(step, call, host, &mut report),
        }
    }
    report
}

fn status_of_error(e: &EvalError) -> Status {
    match &e.kind {
        ErrorKind::Unsupported(c) => Status::Unsupported(c.clone()),
        _ => Status::Differ(format!("error: {e}")),
    }
}

fn file_frame(step: &Step, call: &Json, part: &str) -> Option<Rc<Frame>> {
    call["files"][part].as_str().map(|rel| step.frame(rel))
}

/// The value the trace recorded for a row, rebuilt so it can be fed
/// forward. `None` when the trace does not hold it (functions, dicts).
fn recorded_value(step: &Step, row: &Json, raw: Option<&Frame>, df: &Frame) -> Option<Value> {
    let ty = row["result_type"].as_str().unwrap_or("");
    if let Some(name) = row["column"].as_str() {
        let col = raw?.column(name)?.clone();
        return Some(match ty {
            "Series" => {
                let index = match row["series_index_file"].as_str() {
                    Some(rel) => step.frame(rel).index.clone(),
                    None => df.index.clone(),
                };
                Value::Array(Series::new(col, Some(index)))
            }
            _ => Value::array(col),
        });
    }
    if row.get("scalar").is_some() {
        return Some(json_scalar(&row["scalar"], ty));
    }
    if let (Some(rel), "DataFrame") = (row["file"].as_str(), ty) {
        return Some(Value::Frame(step.frame(rel)));
    }
    None
}

/// NumPy's fixed-width unicode arrays (`<U2` from
/// `skim_time_period_label` on an ndarray) have no counterpart in
/// `tm_core::table::DType`. An ndarray of strings (`Column::Str`, which
/// `describe` reports as `object`) counts as the same dtype; the values are
/// still compared string by string.
pub fn numpy_unicode_matches(ty: &str, mine: Option<&str>, rec: Option<&str>) -> bool {
    ty == "ndarray" && mine == Some("object") && rec.is_some_and(|r| r.starts_with("<U"))
}

/// Compare a row's result with the trace.
pub fn compare_row(
    step: &Step,
    mine: &Value,
    row: &Json,
    raw: Option<&Frame>,
    df: &Frame,
) -> RowCheck {
    let mut check = RowCheck::default();
    let (ty, dt) = describe(mine);
    let rec_ty = row["result_type"].as_str().unwrap_or("?");
    let rec_dt = row["dtype"].as_str().map(str::to_string);
    if ty != rec_ty {
        check.fail(format!("result type {ty}, trace has {rec_ty}"));
    }
    if dt != rec_dt && !numpy_unicode_matches(&ty, dt.as_deref(), rec_dt.as_deref()) {
        check.fail(format!("dtype {dt:?}, trace has {rec_dt:?}"));
    }
    if let Some(name) = row["column"].as_str() {
        let Some(rec) = raw.and_then(|r| r.column(name)) else {
            check.fail(format!("raw column {name} missing from the trace"));
            return check;
        };
        match mine {
            Value::Array(s) => {
                compare_columns(&s.data, rec, &mut check);
                if let (Some(ix), "Series") = (&s.index, rec_ty) {
                    let want = match row["series_index_file"].as_str() {
                        Some(rel) => step.frame(rel).index.values.clone(),
                        None => df.index.values.clone(),
                    };
                    if ix.values != want {
                        check.fail("Series index differs from the trace".into());
                    }
                }
            }
            other => check.fail(format!(
                "a {} where the trace has a column",
                other.type_name()
            )),
        }
        return check;
    }
    if row.get("scalar").is_some() {
        compare_scalar(mine, &row["scalar"], &mut check);
        return check;
    }
    if let Some(rel) = row["file"].as_str() {
        let rec = step.frame(rel);
        match mine {
            Value::Frame(f) => {
                if f.names != rec.names {
                    check.fail(format!("columns {:?}, trace has {:?}", f.names, rec.names));
                } else {
                    for (a, b) in f.columns.iter().zip(&rec.columns) {
                        if a.dtype() != b.dtype() {
                            check.fail(format!(
                                "frame column dtype {} vs {}",
                                a.dtype(),
                                b.dtype()
                            ));
                        }
                        compare_columns(a, b, &mut check);
                    }
                    if f.index.values != rec.index.values {
                        check.fail("frame index differs".into());
                    }
                }
            }
            Value::Array(s) if rec.columns.len() == 1 => {
                compare_columns(&s.data, &rec.columns[0], &mut check)
            }
            other => check.fail(format!(
                "a {} where the trace has a table",
                other.type_name()
            )),
        }
        return check;
    }
    // Functions, dicts, and other objects: the trace holds no values.
    check.type_only = true;
    check
}

fn outcome(
    spec: &str,
    call: &Json,
    i: usize,
    expression: &str,
    status: Status,
    check: RowCheck,
) -> RowOutcome {
    RowOutcome {
        spec_file: spec.to_string(),
        call_id: call["id"].as_i64().unwrap_or(-1),
        call_kind: call["kind"].as_str().unwrap_or("").to_string(),
        row: i,
        expression: expression.to_string(),
        status,
        check,
    }
}

fn verdict(result: &Result<RowCheck, EvalError>) -> Status {
    match result {
        Ok(c) if c.ok() => Status::Match,
        Ok(c) => Status::Differ(c.problem.clone().unwrap_or_else(|| "values differ".into())),
        Err(e) => status_of_error(e),
    }
}

/// Check the skim lookups the evaluator made against the recorded ones,
/// row by row, in order.
fn check_lookups(step: &Step, call: &Json, mine: &[Lookup], rows_ok: &[bool]) -> Option<RowCheck> {
    let id = call["id"].as_i64()?;
    let recorded = step.children(id, "skim_lookup");
    if recorded.is_empty() && mine.is_empty() {
        return None;
    }
    let mut check = RowCheck::default();
    let mut by_row: BTreeMap<usize, Vec<&Json>> = BTreeMap::new();
    for r in recorded {
        by_row
            .entry(r["parent_row"].as_u64().unwrap_or(u64::MAX) as usize)
            .or_default()
            .push(r);
    }
    let mut mine_by_row: BTreeMap<usize, Vec<&Lookup>> = BTreeMap::new();
    for l in mine {
        mine_by_row.entry(l.row).or_default().push(l);
    }
    for (row, rec) in &by_row {
        if !rows_ok.get(*row).copied().unwrap_or(false) {
            continue;
        }
        let empty = Vec::new();
        let got = mine_by_row.get(row).unwrap_or(&empty);
        if got.len() != rec.len() {
            check.fail(format!(
                "row {row}: {} skim lookups, trace has {}",
                got.len(),
                rec.len()
            ));
            continue;
        }
        for (g, r) in got.iter().zip(rec) {
            let od = step.frame(r["od"].as_str().expect("od table"));
            let orig = od
                .column("orig")
                .and_then(Column::to_f64)
                .unwrap_or_default();
            let dest = od
                .column("dest")
                .and_then(Column::to_f64)
                .unwrap_or_default();
            let o: Vec<f64> = g.orig.iter().map(|&x| x as f64).collect();
            let d: Vec<f64> = g.dest.iter().map(|&x| x as f64).collect();
            let orig_t: Vec<f64> = orig.iter().map(|x| x.trunc()).collect();
            let dest_t: Vec<f64> = dest.iter().map(|x| x.trunc()).collect();
            if o != orig_t || d != dest_t {
                check.fail(format!(
                    "row {row}: skim lookup origins or destinations differ from the trace"
                ));
            }
            let key = match &r["key"] {
                Json::String(s) => format!("'{s}'"),
                Json::Array(v) => format!(
                    "('{}', '{}')",
                    v[0].as_str().unwrap_or(""),
                    v[1].as_str().unwrap_or("")
                ),
                other => other.to_string(),
            };
            if key != g.key && format!("'{}'", g.key) != key {
                check.fail(format!("row {row}: skim key {} vs trace {key}", g.key));
            }
            let vals = step.skim_values(r["id"].as_i64().expect("id"));
            compare_columns(
                &Column::F32(g.values.clone()),
                &Column::F32(vals),
                &mut check,
            );
        }
    }
    Some(check)
}

fn push_call_check(report: &mut StepReport, spec: &str, call: &Json, what: &str, check: RowCheck) {
    report.calls.push(CallCheck {
        spec_file: spec.to_string(),
        call_id: call["id"].as_i64().unwrap_or(-1),
        what: what.to_string(),
        check,
    });
}

fn run_assign(step: &Step, call: &Json, mut host: TraceHost, report: &mut StepReport) {
    let spec = spec_name(call);
    let df = step.frame(call["input"].as_str().expect("input table"));
    let rec_rows = call["rows"].as_array().expect("rows");
    let rows: Vec<AssignRow> = rec_rows
        .iter()
        .enumerate()
        .map(|(i, r)| AssignRow {
            spec_row: r["spec_row"].as_u64().map_or(i, |x| x as usize),
            target: r["target"].as_str().unwrap_or("").to_string(),
            expression: r["expression"].as_str().unwrap_or("").to_string(),
        })
        .collect();
    let raw = file_frame(step, call, "raw");
    let state = host.state.clone();
    let mut a = match Assigner::new(&mut host, &rows, df.clone(), call["df_alias"].as_str()) {
        Ok(a) => a,
        Err(e) => {
            for (i, r) in rows.iter().enumerate() {
                report.rows.push(outcome(
                    &spec,
                    call,
                    i,
                    &r.expression,
                    status_of_error(&e),
                    RowCheck::default(),
                ));
            }
            return;
        }
    };
    let mut rows_ok = vec![false; rows.len()];
    for i in 0..rows.len() {
        state.borrow_mut().row = i;
        let rec = &rec_rows[i];
        let mut result = a.eval_row(i).map(|v| {
            let c = compare_row(step, &v, rec, raw.as_deref(), &df);
            (v, c)
        });
        if let Some(rw) = rec["expression_rewritten"].as_str()
            && rw != a.expression(i)
            && let Ok((_, c)) = &mut result
        {
            c.fail(format!(
                "lognormal rewrite gave '{}', trace has '{rw}'",
                a.expression(i)
            ));
        }
        let st = verdict(
            &result
                .as_ref()
                .map(|(_, c)| c.clone())
                .map_err(Clone::clone),
        );
        rows_ok[i] = result.is_ok();
        let to_store = match (&result, &st) {
            (Ok((v, _)), Status::Match) => Some(v.clone()),
            (Ok((v, _)), _) => {
                recorded_value(step, rec, raw.as_deref(), &df).or_else(|| Some(v.clone()))
            }
            (Err(_), _) => recorded_value(step, rec, raw.as_deref(), &df),
        };
        if let Some(v) = to_store {
            // A value that cannot be bound makes later rows that need it fail.
            let _ = a.store(i, v);
        }
        let check = result.map(|(_, c)| c).unwrap_or_default();
        report
            .rows
            .push(outcome(&spec, call, i, &rows[i].expression, st, check));
    }
    if let Some(c) = check_lookups(step, call, &state.borrow().lookups, &rows_ok) {
        push_call_check(report, &spec, call, "skim lookups", c);
    }
    if let Some((checked, bad, worst)) = state.borrow().draw_check {
        let mut c = RowCheck {
            values: checked,
            failures: bad,
            max_abs: worst,
            ..RowCheck::default()
        };
        if bad > 0 {
            c.fail("normal draws differ".into());
        }
        push_call_check(report, &spec, call, "random draws", c);
    }
}

/// Coefficients from a `<id>_coefficients.parquet`: the alternative columns
/// as float32, rows in spec order.
fn coefficients(step: &Step, call: &Json) -> Option<Vec<Vec<f32>>> {
    let rel = call["files"]["coefficients"].as_str()?;
    let fr = parquet::read_path(&step.dir.join(rel));
    let cols: Vec<&Column> = fr
        .names
        .iter()
        .zip(&fr.columns)
        .filter(|(n, _)| !matches!(n.as_str(), "Expression" | "Label") && !n.starts_with("__index"))
        .map(|(_, c)| c)
        .collect();
    let n = cols.first()?.len();
    let mut out = vec![Vec::with_capacity(cols.len()); n];
    for c in cols {
        let Column::F32(v) = c else { return None };
        for (i, x) in v.iter().enumerate() {
            out[i].push(*x);
        }
    }
    Some(out)
}

fn run_simulate(step: &Step, call: &Json, mut host: TraceHost, report: &mut StepReport) {
    let spec = spec_name(call);
    let table = call["choosers"]
        .as_str()
        .or(call["input"].as_str())
        .expect("choosers table");
    let choosers = step.frame(table);
    let rec_rows = call["rows"].as_array().expect("rows");
    let raw = file_frame(step, call, "raw");
    let ev = file_frame(step, call, "expression_values");
    host.bind_wrapper_frames(step, call, &choosers);
    let state = host.state.clone();
    let mut interp = simulate::interp_for(&mut host, &choosers);
    let n = choosers.len();
    let mut matrix: Vec<Option<Vec<f64>>> = Vec::new();
    let mut ev_check = RowCheck::default();
    let mut rows_ok = vec![false; rec_rows.len()];
    for (i, rec) in rec_rows.iter().enumerate() {
        state.borrow_mut().row = i;
        let expr = rec["expression"].as_str().unwrap_or("");
        let result = simulate::eval_row(&mut interp, &choosers, expr).map(|v| {
            let c = compare_row(step, &v, rec, raw.as_deref(), &choosers);
            (v, c)
        });
        let st = verdict(
            &result
                .as_ref()
                .map(|(_, c)| c.clone())
                .map_err(Clone::clone),
        );
        rows_ok[i] = result.is_ok();
        let row_values = match &result {
            Ok((v, _)) => simulate::expression_values_row(v, n).ok(),
            Err(_) => None,
        };
        if let (Some(mine), Some(ev)) = (&row_values, &ev)
            && let Some(rec_col) = ev.column(&format!("r{i:04}"))
        {
            compare_columns(&Column::F64(mine.clone()), rec_col, &mut ev_check);
        }
        matrix.push(if st == Status::Match {
            row_values
        } else {
            None
        });
        let check = result.map(|(_, c)| c).unwrap_or_default();
        report.rows.push(outcome(&spec, call, i, expr, st, check));
    }
    drop(interp);
    if ev.is_some() {
        push_call_check(report, &spec, call, "expression-values matrix", ev_check);
    }
    if let (Some(coefs), Some(util)) = (
        coefficients(step, call),
        file_frame(step, call, "utilities"),
    ) {
        let mut c = RowCheck::default();
        if matrix.iter().all(Option::is_some) && coefs.len() == matrix.len() {
            let m: Vec<Vec<f64>> = matrix.into_iter().map(|r| r.expect("checked")).collect();
            let u = simulate::utilities(&m, &coefs, n);
            for (a, col) in util.columns.iter().enumerate() {
                let mine: Vec<f64> = u.iter().map(|r| r[a]).collect();
                compare_columns(&Column::F64(mine), col, &mut c);
            }
        } else {
            c.fail("not compared: some rows were not reproduced".into());
        }
        push_call_check(report, &spec, call, "utilities", c);
    }
    if let Some(c) = check_lookups(step, call, &state.borrow().lookups, &rows_ok) {
        push_call_check(report, &spec, call, "skim lookups", c);
    }
}

fn run_interaction(step: &Step, call: &Json, mut host: TraceHost, report: &mut StepReport) {
    let spec = spec_name(call);
    let df = step.frame(call["df"].as_str().expect("interaction df"));
    let rec_rows = call["rows"].as_array().expect("rows");
    let raw = file_frame(step, call, "raw");
    let terms = file_frame(step, call, "terms");
    let state = host.state.clone();
    let mut interp = interaction::interp_for(&mut host, &df);
    let mut utility = vec![0.0f64; df.len()];
    let mut all_terms_ok = true;
    let mut term_check = RowCheck::default();
    let mut rows_ok = vec![false; rec_rows.len()];
    for (i, rec) in rec_rows.iter().enumerate() {
        state.borrow_mut().row = i;
        let expr = rec["expression"].as_str().unwrap_or("");
        let coef = rec["coefficient"].as_f64().unwrap_or(f64::NAN);
        let result = interaction::eval_row(&mut interp, &df, expr, coef).map(|r| {
            let mut c = compare_row(step, &r.raw, rec, raw.as_deref(), &df);
            if let Some(t) = &r.term {
                let want = rec["term_dtype"].as_str();
                if Some(t.dtype().numpy_name()) != want {
                    c.fail(format!("term dtype {}, trace has {want:?}", t.dtype()));
                }
                if let Some(rec_t) = terms.as_ref().and_then(|f| f.column(&format!("t{i:04}"))) {
                    let mut tc = RowCheck::default();
                    compare_columns(t, rec_t, &mut tc);
                    term_check.absorb(&tc);
                    if !tc.ok() {
                        c.fail(format!(
                            "term differs: {}",
                            tc.problem.clone().unwrap_or_default()
                        ));
                    }
                }
            }
            (r, c)
        });
        let st = verdict(
            &result
                .as_ref()
                .map(|(_, c)| c.clone())
                .map_err(Clone::clone),
        );
        rows_ok[i] = result.is_ok();
        let is_temp = rec["temp"].as_bool().unwrap_or(false);
        match (&result, &st) {
            (Ok((r, _)), Status::Match) => {
                if let Some(t) = &r.term
                    && interaction::accumulate(&mut utility, t).is_err()
                {
                    all_terms_ok = false;
                }
            }
            _ => {
                all_terms_ok &= is_temp;
                if is_temp {
                    // Feed the recorded temporary forward.
                    let target = rec["target"].as_str().unwrap_or("").to_string();
                    if let Some(Ok(v)) = recorded_value(step, rec, raw.as_deref(), &df)
                        .map(|v| interaction::to_series(&v, &df))
                    {
                        interp.locals.set(&target, v);
                    }
                }
            }
        }
        let check = result.map(|(_, c)| c).unwrap_or_default();
        report.rows.push(outcome(&spec, call, i, expr, st, check));
    }
    drop(interp);
    if terms.is_some() {
        push_call_check(report, &spec, call, "interaction terms", term_check);
    }
    if let Some(util) = file_frame(step, call, "utilities") {
        let mut c = RowCheck::default();
        if all_terms_ok {
            compare_columns(
                &Column::F64(utility),
                util.column("utility").expect("utility column"),
                &mut c,
            );
        } else {
            c.fail("not compared: some rows were not reproduced".into());
        }
        push_call_check(report, &spec, call, "utilities", c);
    }
    if let Some(c) = check_lookups(step, call, &state.borrow().lookups, &rows_ok) {
        push_call_check(report, &spec, call, "skim lookups", c);
    }
}

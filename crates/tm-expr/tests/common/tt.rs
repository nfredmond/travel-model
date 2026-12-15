//! Timetable state for the `tt.*` and time-window overlap rows.
//!
//! The main trace does not record the timetable. The recordings in
//! `fixtures/prototype_mtc/trace_tt` (written by
//! `reference/activitysim/build_timetable_fixtures.py`) do: every timetable
//! method call and overlap call made while an expression row was being
//! evaluated carries the main trace's call id and row (`expr_call`,
//! `expr_row`), with the window array the call read. The host here finds
//! that record, builds a `tm_timetable::TimeTable` holding those windows, and
//! calls it with the arguments the evaluator computed, so the result comes
//! from the Rust port and only the state comes from the recording.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::Value as Json;
use tm_core::table::Column;
use tm_expr::error::{EvalError, Result};
use tm_expr::value::{Frame, Index, Series, Value};
use tm_parity::parquet;
use tm_timetable::{TddAlts, TimeTable, Windows, overlap};

pub const TRACE_TT: &str = "prototype_mtc/trace_tt";

struct TtStep {
    dir: PathBuf,
    index: Json,
}

/// All step indexes of trace_tt, and what each TimeTable was created with.
pub struct TtTrace {
    steps: HashMap<usize, TtStep>,
    /// tt number -> (table name, tdd alternatives)
    inits: HashMap<i64, (Option<String>, TddAlts)>,
}

thread_local! {
    static TRACE: RefCell<Option<Rc<TtTrace>>> = const { RefCell::new(None) };
}

/// The recordings, loaded once per test thread. Panics with rebuild
/// instructions when the fixture is missing: a parity test fails, not skips.
pub fn trace() -> Rc<TtTrace> {
    TRACE.with(|t| {
        if let Some(x) = t.borrow().as_ref() {
            return x.clone();
        }
        let loaded = Rc::new(TtTrace::load());
        *t.borrow_mut() = Some(loaded.clone());
        loaded
    })
}

fn split_index(
    raw: parquet::Frame,
    index_name: &str,
) -> (Option<Vec<i64>>, Vec<String>, Vec<Column>) {
    let mut index = None;
    let mut names = Vec::new();
    let mut cols = Vec::new();
    for (n, c) in raw.names.into_iter().zip(raw.columns) {
        if n == index_name {
            index = c.to_i64();
        } else {
            names.push(n);
            cols.push(c);
        }
    }
    (index, names, cols)
}

impl TtStep {
    fn read(&self, rel: &str) -> (Option<Vec<i64>>, Vec<String>, Vec<Column>) {
        let meta = &self.index["tables"][rel];
        let index_name = match &meta["index"][0]["name"] {
            Json::String(s) => s.clone(),
            _ => "__index_level_0__".to_string(),
        };
        split_index(parquet::read_path(&self.dir.join(rel)), &index_name)
    }

    fn windows(&self, rel: &str) -> Windows {
        let (index, names, cols) = self.read(rel);
        let periods: Vec<i64> = names
            .iter()
            .map(|n| n.parse().expect("period column"))
            .collect();
        let row_ids = index.expect("window index");
        let cols: Vec<&Vec<i8>> = cols
            .iter()
            .map(|c| match c {
                Column::I8(v) => v,
                other => panic!("window column is {}", other.dtype()),
            })
            .collect();
        let mut values = Vec::with_capacity(row_ids.len() * periods.len());
        for r in 0..row_ids.len() {
            values.extend(cols.iter().map(|c| c[r]));
        }
        Windows::new(row_ids, periods, values).expect("window shape")
    }

    fn tdd_alts(&self, rel: &str) -> TddAlts {
        let (_, names, cols) = self.read(rel);
        let col = |n: &str| match &cols[names.iter().position(|x| x == n).expect("tdd column")] {
            Column::I8(v) => v.clone(),
            other => panic!("tdd column {n} is {}", other.dtype()),
        };
        TddAlts::from_columns(col("start"), col("end"), col("duration")).expect("tdd alts")
    }
}

impl TtTrace {
    fn load() -> TtTrace {
        let root = tm_parity::fixtures::path(TRACE_TT);
        let mut steps = HashMap::new();
        for e in std::fs::read_dir(&root).expect("trace_tt folder") {
            let p = e.expect("entry").path();
            let name = p.file_name().expect("name").to_string_lossy().to_string();
            if let Some((num, _)) = name.split_once('_')
                && let Ok(n) = num.parse::<usize>()
                && p.join("index.json").exists()
            {
                let text = std::fs::read_to_string(p.join("index.json")).expect("index.json");
                steps.insert(
                    n,
                    TtStep {
                        dir: p,
                        index: serde_json::from_str(&text).expect("index.json parses"),
                    },
                );
            }
        }
        let mut inits = HashMap::new();
        for s in steps.values() {
            for c in s.index["calls"].as_array().expect("calls") {
                if c["kind"] == "tt_init" {
                    inits.insert(
                        c["tt"].as_i64().expect("tt"),
                        (
                            c["table_name"].as_str().map(str::to_string),
                            s.tdd_alts(c["tdd_alts"].as_str().expect("tdd_alts")),
                        ),
                    );
                }
            }
        }
        TtTrace { steps, inits }
    }

    /// The record of `kind` (and `label`) made during row `row` of
    /// expression call `call` in step `step`.
    fn record(
        &self,
        step: usize,
        kind: &str,
        label: &str,
        call: i64,
        row: usize,
    ) -> Result<(&TtStep, &Json)> {
        let s = self
            .steps
            .get(&step)
            .ok_or_else(|| EvalError::host(format!("trace_tt has no step {step:02}")))?;
        s.index["calls"]
            .as_array()
            .expect("calls")
            .iter()
            .find(|c| {
                c["kind"] == kind
                    && c["label"] == label
                    && c["expr_call"].as_i64() == Some(call)
                    && c["expr_row"].as_u64() == Some(row as u64)
            })
            .map(|c| (s, c))
            .ok_or_else(|| {
                EvalError::host(format!(
                    "trace_tt step {step:02} has no {kind} {label} for expression call {call} row {row}"
                ))
            })
    }

    fn timetable(&self, s: &TtStep, rec: &Json, windows_key: &str) -> Result<TimeTable> {
        let tt_no = rec["tt"]
            .as_i64()
            .ok_or_else(|| EvalError::host("record names no timetable"))?;
        let (name, alts) = self
            .inits
            .get(&tt_no)
            .ok_or_else(|| EvalError::host(format!("no tt_init for timetable {tt_no}")))?;
        let w = s.windows(rec[windows_key].as_str().expect("windows"));
        TimeTable::new(w, alts, name.as_deref()).map_err(|e| EvalError::host(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// argument conversion
// ---------------------------------------------------------------------------

/// Integer values of an id or period argument. pandas and the timetable
/// cast ids with `astype(np.int64)`; floats must be whole numbers here.
fn int_values(v: &Value, what: &str) -> Result<(Vec<i64>, Option<Rc<Index>>)> {
    let Value::Array(s) = v else {
        return Err(EvalError::type_error(format!(
            "{what} must be a Series or array, got {}",
            v.type_name()
        )));
    };
    let ints = match s.data.to_i64() {
        Some(v) => v,
        None => {
            let f = s
                .data
                .to_f64()
                .ok_or_else(|| EvalError::type_error(format!("{what} is not numeric")))?;
            let mut out = Vec::with_capacity(f.len());
            for x in f {
                if x.fract() != 0.0 || !x.is_finite() {
                    return Err(EvalError::type_error(format!(
                        "{what} holds a non-integral value {x}"
                    )));
                }
                out.push(x as i64);
            }
            out
        }
    };
    Ok((ints, s.index.clone()))
}

fn tt_err(e: tm_timetable::TimetableError) -> EvalError {
    EvalError::host(format!("timetable: {e}"))
}

/// The result as upstream returns it: a Series with the index of
/// `window_row_ids` (`pd.Series(..., index=window_row_ids.index)`).
fn with_index(data: Column, index: Option<Rc<Index>>, method: &str) -> Result<Value> {
    match index {
        Some(ix) => Ok(Value::series(data, ix)),
        None => Err(EvalError::type_error(format!(
            "tt.{method} needs window_row_ids as a Series (upstream reads its .index)"
        ))),
    }
}

/// `tt.<method>(args)` during row `row` of expression call `call`.
pub fn call_tt_method(
    step: usize,
    call: i64,
    row: usize,
    method: &str,
    args: &[Value],
) -> Result<Value> {
    let trace = trace();
    let (s, rec) = trace.record(step, "tt_method", method, call, row)?;
    let tt = trace.timetable(s, rec, "windows_before")?;
    let arg = |i: usize, what: &str| -> Result<(Vec<i64>, Option<Rc<Index>>)> {
        int_values(
            args.get(i)
                .ok_or_else(|| EvalError::type_error(format!("tt.{method} needs {what}")))?,
            what,
        )
    };
    match method {
        "adjacent_window_before" | "adjacent_window_after" => {
            let (ids, ix) = arg(0, "window_row_ids")?;
            let (periods, _) = arg(1, "periods")?;
            let v = if method == "adjacent_window_before" {
                tt.adjacent_window_before(&ids, &periods)
            } else {
                tt.adjacent_window_after(&ids, &periods)
            }
            .map_err(tt_err)?;
            with_index(Column::I32(v), ix, method)
        }
        "previous_tour_ends" | "previous_tour_begins" => {
            let (ids, ix) = arg(0, "window_row_ids")?;
            let (periods, _) = arg(1, "periods")?;
            let v = if method == "previous_tour_ends" {
                tt.previous_tour_ends(&ids, &periods)
            } else {
                tt.previous_tour_begins(&ids, &periods)
            }
            .map_err(tt_err)?;
            with_index(Column::Bool(v), ix, method)
        }
        "remaining_periods_available" => {
            let (ids, ix) = arg(0, "window_row_ids")?;
            let (starts, _) = arg(1, "starts")?;
            let (ends, _) = arg(2, "ends")?;
            let v = tt
                .remaining_periods_available(&ids, &starts, &ends)
                .map_err(tt_err)?;
            // core/timetable.py:1030-1032: a Series only when the ids are one
            Ok(match ix {
                Some(ix) => Value::series(Column::I64(v), ix),
                None => Value::array(Column::I64(v)),
            })
        }
        "max_time_block_available" => {
            let (ids, ix) = arg(0, "window_row_ids")?;
            let v = tt.max_time_block_available(&ids).map_err(tt_err)?;
            with_index(Column::U8(v), ix, method)
        }
        other => Err(EvalError::unsupported(format!("method tt.{other}"))),
    }
}

/// The persons columns the overlap helpers read.
struct PersonsColumns {
    ids: Vec<i64>,
    household_id: Vec<i64>,
    adult: Vec<bool>,
    index: Rc<Index>,
}

impl PersonsColumns {
    fn view(&self) -> overlap::Persons<'_> {
        overlap::Persons {
            person_id: &self.ids,
            household_id: &self.household_id,
            adult: &self.adult,
        }
    }
}

fn persons_columns(v: &Value) -> Result<PersonsColumns> {
    let Value::Frame(f) = v else {
        return Err(EvalError::type_error(format!(
            "persons must be a DataFrame, got {}",
            v.type_name()
        )));
    };
    let hh = f
        .column("household_id")
        .and_then(Column::to_i64)
        .ok_or_else(|| EvalError::type_error("persons needs an integer household_id column"))?;
    let adult = match f.column("adult") {
        Some(Column::Bool(b)) => b.clone(),
        _ => return Err(EvalError::type_error("persons needs a bool adult column")),
    };
    Ok(PersonsColumns {
        ids: f.index.values.clone(),
        household_id: hh,
        adult,
        index: f.index.clone(),
    })
}

/// The result table as a DataFrame on `index`.
fn frame_from(t: &tm_core::table::Table, index: Rc<Index>) -> Value {
    let mut f = Frame::new(index);
    for n in t.column_names() {
        f.set(n, t.column(n).expect("listed column").clone());
    }
    Value::Frame(Rc::new(f))
}

/// The overlap helpers bound as host functions in the preprocessors.
pub fn call_overlap(
    step: usize,
    call: i64,
    row: usize,
    function: &str,
    args: &[Value],
) -> Result<Value> {
    let trace = trace();
    let (s, rec) = trace.record(step, "overlap", function, call, row)?;
    let tt = trace.timetable(s, rec, "windows")?;
    match (function, args) {
        ("hh_time_window_overlap", [households, persons]) => {
            let Value::Frame(h) = households else {
                return Err(EvalError::type_error("households must be a DataFrame"));
            };
            let p = persons_columns(persons)?;
            let t =
                overlap::hh_time_window_overlap(&tt, &h.index.values, &p.view()).map_err(tt_err)?;
            Ok(frame_from(&t, h.index.clone()))
        }
        ("person_time_window_overlap", [persons]) => {
            let p = persons_columns(persons)?;
            let t = overlap::person_time_window_overlap(&tt, &p.view()).map_err(tt_err)?;
            Ok(frame_from(&t, p.index.clone()))
        }
        ("person_max_window", [persons]) => {
            let Value::Frame(f) = persons else {
                return Err(EvalError::type_error("persons must be a DataFrame"));
            };
            let m = overlap::person_max_window(&tt, &f.index.values).map_err(tt_err)?;
            // int64, or float64 when pandas' reindex introduced NaN
            let data = if m.float64 {
                Column::F64(m.values.iter().map(|&x| x as f64).collect())
            } else {
                Column::I64(m.values)
            };
            Ok(Value::Array(Series::new(data, Some(f.index.clone()))))
        }
        _ => Err(EvalError::unsupported(format!("host function {function}"))),
    }
}

/// Names of the overlap helpers bound as host functions.
pub const OVERLAP_FUNCTIONS: &[&str] = &[
    "hh_time_window_overlap",
    "person_time_window_overlap",
    "person_max_window",
];

/// The recorded `skim_time_period_label` calls on arrays: input periods,
/// returned labels, and the result dtype NumPy reported.
pub struct LabelCall {
    pub step: usize,
    pub id: i64,
    pub input: Vec<f64>,
    pub labels: Vec<String>,
    pub result_dtype: String,
}

pub fn label_calls() -> Vec<LabelCall> {
    let trace = trace();
    let mut out = Vec::new();
    let mut numbers: Vec<&usize> = trace.steps.keys().collect();
    numbers.sort();
    for n in numbers {
        let s = &trace.steps[n];
        for c in s.index["calls"].as_array().expect("calls") {
            if c["kind"] != "skim_time_period_label" {
                continue;
            }
            let (_, _, input) = s.read(c["files"]["input"].as_str().expect("input"));
            let (_, _, result) = s.read(c["files"]["result"].as_str().expect("result"));
            let labels = match &result[0] {
                Column::Str(v) => v.iter().map(|x| x.clone().unwrap_or_default()).collect(),
                other => panic!("labels are {}", other.dtype()),
            };
            out.push(LabelCall {
                step: *n,
                id: c["id"].as_i64().expect("id"),
                input: input[0].to_f64().expect("numeric periods"),
                labels,
                result_dtype: c["result_dtype"].as_str().unwrap_or("?").to_string(),
            });
        }
    }
    out
}

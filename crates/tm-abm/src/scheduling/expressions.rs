//! What scheduling and tour frequency expressions call on the timetable.
//!
//! Spec rows reach the timetable two ways:
//!
//! - as the object `tt` (`locals_d = {"tt": timetable}`,
//!   `abm/models/util/tour_scheduling.py:138`,
//!   `vectorize_tour_scheduling.py:847`), whose methods
//!   [`call_tt_method`] dispatches to [`tm_timetable::TimeTable`];
//! - as helper functions bound by name (`hh_time_window_overlap`,
//!   `person_time_window_overlap`, `person_max_window`,
//!   `person_available_periods`, from `abm/models/util/overlap.py`), which
//!   [`call_overlap`] dispatches to [`tm_timetable::overlap`].
//!
//! [`crate::host::ModelHost`] forwards both to this module with the
//! timetable the pipeline holds ([`crate::pipeline::Pipeline::set_timetable`]).
//! Argument conversion and result types follow what the expression trace
//! recorded (`crates/tm-expr/tests/common/tt.rs` replays every recorded call
//! through the same rules).

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::error::{EvalError, Result};
use tm_expr::value::{Frame, Index, Series, Value};
use tm_timetable::{TimeTable, overlap};

/// The name `tt` is bound to in scheduling locals.
pub const TT: &str = "tt";

/// The overlap helpers a step may bind by name.
pub const OVERLAP_FUNCTIONS: &[&str] = &[
    "hh_time_window_overlap",
    "person_time_window_overlap",
    "person_max_window",
    "person_available_periods",
];

/// `("tt", <timetable>)` for a locals list.
pub fn tt_local() -> (String, Value) {
    (TT.to_string(), Value::Host(Rc::from(TT)))
}

/// Bindings for the overlap helpers named in `names`, as host functions.
pub fn overlap_locals(names: &[&str]) -> Vec<(String, Value)> {
    names
        .iter()
        .map(|n| (n.to_string(), Value::host_fn(n)))
        .collect()
}

fn no_timetable() -> EvalError {
    EvalError::host("no timetable is set for this expression (tt and the overlap helpers need one)")
}

fn tt_err(e: tm_timetable::TimetableError) -> EvalError {
    EvalError::host(format!("timetable: {e}"))
}

/// Integer values of an id or period argument. The timetable casts with
/// `astype(np.int64)`; floats must be whole numbers here.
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

/// `tt.<method>(args)` (`core/timetable.py`).
pub fn call_tt_method(
    tt: Option<&TimeTable>,
    method: &str,
    args: &[Value],
    kwargs: &[(String, Value)],
) -> Result<Value> {
    let tt = tt.ok_or_else(no_timetable)?;
    if !kwargs.is_empty() {
        return Err(EvalError::unsupported(format!(
            "tt.{method} with keyword arguments"
        )));
    }
    let arg = |i: usize, what: &str| -> Result<(Vec<i64>, Option<Rc<Index>>)> {
        int_values(
            args.get(i)
                .ok_or_else(|| EvalError::type_error(format!("tt.{method} needs {what}")))?,
            what,
        )
    };
    match method {
        // core/timetable.py:655-697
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
        // core/timetable.py:726-769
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
        // core/timetable.py:771-797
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
        // core/timetable.py:799-817
        "max_time_block_available" => {
            let (ids, ix) = arg(0, "window_row_ids")?;
            let v = tt.max_time_block_available(&ids).map_err(tt_err)?;
            with_index(Column::U8(v), ix, method)
        }
        // core/timetable.py:699-724
        "window_periods_in_states" => {
            let (ids, ix) = arg(0, "window_row_ids")?;
            let (periods, _) = arg(1, "periods")?;
            let states = match args.get(2) {
                Some(Value::List(v)) | Some(Value::Tuple(v)) => v
                    .iter()
                    .map(|s| match s {
                        Value::Int(i) => Ok(*i as i8),
                        other => Err(EvalError::type_error(format!(
                            "window states must be integers, got {}",
                            other.type_name()
                        ))),
                    })
                    .collect::<Result<Vec<i8>>>()?,
                _ => {
                    return Err(EvalError::type_error(
                        "tt.window_periods_in_states needs a list of states",
                    ));
                }
            };
            let v = tt
                .window_periods_in_states(&ids, &periods, &states)
                .map_err(tt_err)?;
            with_index(Column::Bool(v), ix, method)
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

/// A result table as a DataFrame on `index`.
fn frame_from(t: &Table, index: Rc<Index>) -> Value {
    let mut f = Frame::new(index);
    for n in t.column_names() {
        f.set(n, t.column(n).expect("listed column").clone());
    }
    Value::Frame(Rc::new(f))
}

/// An optional integer argument (`None` or an int).
fn opt_int(v: Option<&Value>, what: &str) -> Result<Option<i64>> {
    match v {
        None | Some(Value::None) => Ok(None),
        Some(Value::Int(i)) => Ok(Some(*i)),
        Some(other) => Err(EvalError::type_error(format!(
            "{what} must be an integer or None, got {}",
            other.type_name()
        ))),
    }
}

/// A call of one of [`OVERLAP_FUNCTIONS`] (`abm/models/util/overlap.py`).
pub fn call_overlap(tt: Option<&TimeTable>, function: &str, args: &[Value]) -> Result<Value> {
    let tt = tt.ok_or_else(no_timetable)?;
    match (function, args) {
        // overlap.py:167-186
        ("hh_time_window_overlap", [households, persons]) => {
            let Value::Frame(h) = households else {
                return Err(EvalError::type_error("households must be a DataFrame"));
            };
            let p = persons_columns(persons)?;
            let t =
                overlap::hh_time_window_overlap(tt, &h.index.values, &p.view()).map_err(tt_err)?;
            Ok(frame_from(&t, h.index.clone()))
        }
        // overlap.py:189-220
        ("person_time_window_overlap", [persons]) => {
            let p = persons_columns(persons)?;
            let t = overlap::person_time_window_overlap(tt, &p.view()).map_err(tt_err)?;
            Ok(frame_from(&t, p.index.clone()))
        }
        // overlap.py:223-250
        ("person_max_window", [persons]) => {
            let Value::Frame(f) = persons else {
                return Err(EvalError::type_error("persons must be a DataFrame"));
            };
            let m = overlap::person_max_window(tt, &f.index.values).map_err(tt_err)?;
            // int64, or float64 when pandas' reindex introduced NaN
            let data = if m.float64 {
                Column::F64(m.values.iter().map(|&x| x as f64).collect())
            } else {
                Column::I64(m.values)
            };
            Ok(Value::Array(Series::new(data, Some(f.index.clone()))))
        }
        // overlap.py:277-345
        ("person_available_periods", [persons, rest @ ..]) if rest.len() <= 3 => {
            let Value::Frame(f) = persons else {
                return Err(EvalError::type_error("persons must be a DataFrame"));
            };
            let start_bin = opt_int(rest.first(), "start_bin")?;
            let end_bin = opt_int(rest.get(1), "end_bin")?;
            let continuous = match rest.get(2) {
                None => false,
                Some(v) => v.truthy()?,
            };
            let v = overlap::person_available_periods(
                tt,
                &f.index.values,
                start_bin,
                end_bin,
                continuous,
            )
            .map_err(tt_err)?;
            Ok(Value::Array(Series::new(
                Column::I64(v),
                Some(f.index.clone()),
            )))
        }
        _ => Err(EvalError::unsupported(format!("host function {function}"))),
    }
}

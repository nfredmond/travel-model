//! Interaction specs: `eval_interaction_utilities`
//! (`core/interaction_simulate.py:211-380`).
//!
//! The frame holds one row per chooser and alternative. Each spec row has
//! one coefficient. Rows of the form `_name@expression` are temporaries:
//! evaluated, kept for later rows, and not added to the utility (`:291-307`).
//! Other rows are `@` rows (Python `eval`) or pandas-eval rows, where names
//! resolve to the locals first and the frame's columns second (`:313`).
//!
//! Each term is `(v * coefficient).astype("float")` (`:342`). The
//! coefficient comes from iterating a float32 Series, so it is a Python
//! float holding a float32 value, and under NumPy 2 it is weak: a float32
//! `v` gives a float32 product, rounded before it widens to float64. The
//! utility starts as float64 zeros (`:237`) and adds terms in spec order
//! (`:366`).

use std::rc::Rc;

use tm_core::table::{Column, DType};

use crate::array;
use crate::ast::BinOp;
use crate::error::{EvalError, Result, type_err};
use crate::eval::{self, Interp};
use crate::host::Host;
use crate::numexpr::{self, FrameResolver};
use crate::simulate::pandas_result_series;
use crate::spec::{RowForm, row_form};
use crate::value::{Frame, Series, Value};

/// One evaluated interaction row.
#[derive(Clone, Debug)]
pub struct RowResult {
    /// The raw result as ActivitySim's `eval` or `fast_eval` returned it.
    pub raw: Value,
    /// For temporaries, the name bound.
    pub temp: Option<String>,
    /// `v * coefficient` before the float64 cast (`None` for temporaries).
    pub term: Option<Column>,
}

/// An interpreter bound as `eval_interaction_utilities` binds its locals:
/// the host's names and `df`, without `local_utilities`.
pub fn interp_for<'h>(host: &'h mut dyn Host, df: &Rc<Frame>) -> Interp<'h> {
    let mut interp = Interp::new(host);
    interp.df = Some(df.clone());
    interp.local_utilities = false;
    interp.locals.set("df", Value::Frame(df.clone()));
    interp
}

/// `to_series` in `eval_interaction_utilities` (`:217-222`): a scalar
/// becomes `pd.Series([x] * len(df))`, an ndarray gets the frame's index.
pub fn to_series(raw: &Value, df: &Frame) -> Result<Value> {
    let n = df.len();
    Ok(match raw {
        Value::Bool(b) => Value::series(Column::Bool(vec![*b; n]), df.index.clone()),
        Value::Int(i) => Value::series(Column::I64(vec![*i; n]), df.index.clone()),
        Value::Float(f) => Value::series(Column::F64(vec![*f; n]), df.index.clone()),
        Value::Str(s) => Value::series(Column::Str(vec![Some(s.to_string()); n]), df.index.clone()),
        Value::Scalar(_) => {
            return Err(EvalError::unsupported(
                "a NumPy scalar result in an interaction row (pandas infers the dtype of a list of them)",
            ));
        }
        Value::Array(s) if !s.is_series() => {
            if s.len() != n {
                return type_err(format!("array of {} values for {n} rows", s.len()));
            }
            Value::Array(Series::new(s.data.clone(), Some(df.index.clone())))
        }
        other => other.clone(),
    })
}

/// Evaluate row `expression` with coefficient `coefficient` (the float32
/// value as a Python float).
pub fn eval_row(
    interp: &mut Interp<'_>,
    df: &Rc<Frame>,
    expression: &str,
    coefficient: f64,
) -> Result<RowResult> {
    match row_form(expression, true) {
        RowForm::Temp { target, expression } => {
            let raw = interp.eval_str(expression)?;
            let v = to_series(&raw, df)?;
            interp.locals.set(target, v);
            Ok(RowResult {
                raw,
                temp: Some(target.to_string()),
                term: None,
            })
        }
        RowForm::Python(src) => {
            let raw = interp.eval_str(src)?;
            let v = to_series(&raw, df)?;
            let term = term(&v, coefficient)?;
            Ok(RowResult {
                raw,
                temp: None,
                term: Some(term),
            })
        }
        RowForm::Pandas(src) => {
            let out = {
                let mut r = FrameResolver {
                    frame: df,
                    interp: Some(interp),
                    locals_first: true,
                };
                numexpr::evaluate(src, &mut r)?
            };
            let v = Value::Array(pandas_result_series(out.values, df)?);
            let term = term(&v, coefficient)?;
            Ok(RowResult {
                raw: v,
                temp: None,
                term: Some(term),
            })
        }
    }
}

/// `v * coefficient`, with the coefficient a weak Python float.
pub fn term(v: &Value, coefficient: f64) -> Result<Column> {
    match eval::binary(BinOp::Mul, v, &Value::Float(coefficient))? {
        Value::Array(s) => Ok(s.data),
        other => type_err(format!(
            "interaction term is a {}, not a Series",
            other.type_name()
        )),
    }
}

/// Add a term to the running float64 utility (`.astype("float")`, then
/// `+=`).
pub fn accumulate(utility: &mut [f64], term: &Column) -> Result<()> {
    let t = array::cast(term, DType::F64)?;
    let Column::F64(v) = t else { unreachable!() };
    if v.len() != utility.len() {
        return type_err("interaction term length does not match the frame");
    }
    for (u, x) in utility.iter_mut().zip(v) {
        *u += x;
    }
    Ok(())
}

/// Evaluate a whole interaction spec: each row's result, and the summed
/// utility.
pub fn eval_interaction_utilities(
    host: &mut dyn Host,
    rows: &[(String, f64)],
    df: Rc<Frame>,
) -> Result<(Vec<RowResult>, Vec<f64>)> {
    let mut interp = interp_for(host, &df);
    let mut utility = vec![0.0f64; df.len()];
    let mut out = Vec::with_capacity(rows.len());
    for (e, c) in rows {
        let r = eval_row(&mut interp, &df, e, *c).map_err(|err| EvalError {
            message: format!("{e}: {}", err.message),
            ..err
        })?;
        if let Some(t) = &r.term {
            accumulate(&mut utility, t)?;
        }
        out.push(r);
    }
    Ok((out, utility))
}

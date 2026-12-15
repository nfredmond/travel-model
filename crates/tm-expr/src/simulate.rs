//! Simulate specs: `eval_utilities` (`core/simulate.py:570-780`).
//!
//! Each row is evaluated over the choosers: rows starting with `@` by
//! Python `eval` with `df` bound to the choosers, other rows by
//! `pandas.eval` over the choosers' columns (`:723-728`). Each raw result is
//! written by position into a float64 matrix, one row per spec row
//! (`:712, :754`); booleans, integers, float16, and float32 widen exactly.
//! The utilities are that matrix times the coefficients, which
//! `eval_coefficients` rounded to float32 (`:550`) and `eval_utilities`
//! widens back to float64 (`:771`).

use std::rc::Rc;

use tm_core::table::Column;

use crate::array;
use crate::error::{EvalError, Result, type_err};
use crate::eval::Interp;
use crate::host::Host;
use crate::numexpr::{self, FrameResolver};
use crate::spec::{ModelSpec, RowForm, row_form};
use crate::value::{Frame, Series, Value, broadcast_to};

/// Evaluate one simulate row over `choosers` and return its raw result as
/// ActivitySim sees it: for `@` rows the `eval` result, for other rows the
/// Series `fast_eval` builds (`core/fast_eval.py:93-95`).
pub fn eval_row(interp: &mut Interp<'_>, choosers: &Rc<Frame>, expression: &str) -> Result<Value> {
    match row_form(expression, false) {
        RowForm::Python(src) => interp.eval_str(src),
        RowForm::Pandas(src) => {
            let mut r = FrameResolver {
                frame: choosers,
                interp: None,
                locals_first: false,
            };
            let out = numexpr::evaluate(src, &mut r)?;
            Ok(Value::Array(pandas_result_series(out.values, choosers)?))
        }
        RowForm::Temp { .. } => unreachable!("simulate rows have no temporaries"),
    }
}

/// `pd.Series(result, index=df.index)`: a constant result is repeated.
pub fn pandas_result_series(values: Column, frame: &Frame) -> Result<Series> {
    let n = frame.len();
    if values.len() == n {
        return Ok(Series::new(values, Some(frame.index.clone())));
    }
    if values.len() == 1 {
        return broadcast_to(&Value::Scalar(values), n, Some(frame.index.clone()));
    }
    type_err(format!(
        "pandas expression gave {} values for {n} rows",
        values.len()
    ))
}

/// A new interpreter bound the way `eval_utilities` binds its locals:
/// `local_utilities`, the host's names, and `df` as the choosers.
pub fn interp_for<'h>(host: &'h mut dyn Host, choosers: &Rc<Frame>) -> Interp<'h> {
    let mut interp = Interp::new(host);
    interp.df = Some(choosers.clone());
    interp.local_utilities = true;
    interp.locals.set("df", Value::Frame(choosers.clone()));
    interp
}

/// One row of the float64 expression-values matrix
/// (`expression_values[i] = expression_value`).
pub fn expression_values_row(raw: &Value, n: usize) -> Result<Vec<f64>> {
    let col = match raw {
        Value::Array(s) => {
            if s.len() != n {
                return type_err(format!(
                    "expression gave {} values for {n} choosers",
                    s.len()
                ));
            }
            s.data.clone()
        }
        Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Scalar(_) => {
            broadcast_to(raw, n, None)?.data
        }
        other => {
            return type_err(format!(
                "cannot put a {} into the expression-values matrix",
                other.type_name()
            ));
        }
    };
    array::f64s(&col).map_err(|_| {
        EvalError::type_error(format!(
            "cannot put {} values into the expression-values matrix",
            col.dtype()
        ))
    })
}

/// Evaluate every row: the raw results and the expression-values matrix
/// (`[row][chooser]`).
pub fn eval_utilities_rows(
    host: &mut dyn Host,
    expressions: &[String],
    choosers: Rc<Frame>,
) -> Result<(Vec<Value>, Vec<Vec<f64>>)> {
    let mut interp = interp_for(host, &choosers);
    let n = choosers.len();
    let mut raws = Vec::with_capacity(expressions.len());
    let mut matrix = Vec::with_capacity(expressions.len());
    for e in expressions {
        let raw = eval_row(&mut interp, &choosers, e).map_err(|err| EvalError {
            message: format!("{e}: {}", err.message),
            ..err
        })?;
        matrix.push(expression_values_row(&raw, n)?);
        raws.push(raw);
    }
    Ok((raws, matrix))
}

/// The names coefficient cells can see: the coefficients, nothing else.
struct CoefficientNames<'a>(&'a [(String, f64)]);

impl Host for CoefficientNames<'_> {
    fn resolve(&self, name: &str) -> Option<Value> {
        self.0
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| Value::Float(*v))
    }
}

/// Coefficients as `eval_coefficients` makes them (`core/simulate.py:530-567`):
/// each cell (an empty cell is 0, from `fillna(0)` in `read_model_spec`)
/// is evaluated with the coefficients as its only names, then cast to
/// float32; rows whose coefficients are all zero are dropped. Returns the
/// kept rows (indexes into `spec.rows`) and their coefficients.
pub fn eval_coefficients(
    spec: &ModelSpec,
    coefficients: &[(String, f64)],
) -> Result<(Vec<usize>, Vec<Vec<f32>>)> {
    let mut host = CoefficientNames(coefficients);
    let mut interp = Interp::new(&mut host);
    interp.local_utilities = false;
    let mut kept = Vec::new();
    let mut values = Vec::new();
    for (i, row) in spec.rows.iter().enumerate() {
        let mut out = Vec::with_capacity(row.coefficients.len());
        for cell in &row.coefficients {
            let text = cell.as_deref().map_or("0", str::trim);
            let v = interp.eval_str(text).map_err(|e| EvalError {
                message: format!(
                    "coefficient '{text}' in row {}: {}",
                    row.spec_row, e.message
                ),
                ..e
            })?;
            let x = match &v {
                Value::Scalar(c) => array::f64s(c)?[0],
                other => other.as_py_number().ok_or_else(|| {
                    EvalError::type_error(format!(
                        "coefficient '{text}' is a {}, not a number",
                        other.type_name()
                    ))
                })?,
            };
            out.push(x as f32);
        }
        if out.iter().any(|&x| x != 0.0) {
            kept.push(i);
            values.push(out);
        }
    }
    Ok((kept, values))
}

/// Utilities: expression values times coefficients (float32, widened),
/// summed over rows in spec order. ActivitySim uses `np.dot` (BLAS), whose
/// summation order differs; the differences are below 2e-12
/// (`docs/dtype-census.md` section 4).
pub fn utilities(
    matrix: &[Vec<f64>],
    coefficients: &[Vec<f32>],
    n_choosers: usize,
) -> Vec<Vec<f64>> {
    let n_alts = coefficients.first().map_or(0, Vec::len);
    let mut u = vec![vec![0.0f64; n_alts]; n_choosers];
    for (row, coefs) in matrix.iter().zip(coefficients) {
        for (c, ui) in u.iter_mut().enumerate() {
            for (a, uia) in ui.iter_mut().enumerate() {
                *uia += row[c] * f64::from(coefs[a]);
            }
        }
    }
    u
}

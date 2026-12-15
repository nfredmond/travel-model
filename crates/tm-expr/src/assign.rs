//! Annotation specs: `assign_variables` (`core/assign.py:197-436`).
//!
//! Rows run in order through Python `eval`. Each target becomes a name later
//! rows can use. Targets starting with `_` are temporaries: `_lower` ones are
//! temporary columns, `_UPPER` ones are temporary scalars kept as evaluated
//! (`str.isupper`), and `_` alone is thrown away. Every other result is
//! turned into a Series first (`to_series`, `:256-261`): a scalar is
//! repeated for every row, `None` becomes a column of `None`, and arrays are
//! kept as they are.
//!
//! In version 1.6, expressions containing `rng.lognormal_for_df(df,` are
//! rewritten before any row runs (`:310-341`): the k-th becomes
//! `rng_lognormal(random_draws[k],`, and `random_draws` is one block of
//! standard normal draws for the frame, one column per rewritten expression.

use std::rc::Rc;

use tm_core::table::Column;

use crate::error::{EvalError, Result};
use crate::eval::Interp;
use crate::host::Host;
use crate::spec::AssignRow;
use crate::value::{Builtin, Frame, Index, Series, Value, broadcast_to};

const LOGNORMAL_CALL: &str = "rng.lognormal_for_df(df,";

/// `str.isupper()`: at least one cased character and no lowercase ones.
pub fn py_isupper(s: &str) -> bool {
    let mut cased = false;
    for c in s.chars() {
        if c.is_lowercase() {
            return false;
        }
        if c.is_uppercase() {
            cased = true;
        }
    }
    cased
}

/// What happens to a row's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    /// `_`: evaluated and discarded.
    Throwaway,
    /// `_UPPER`: kept as evaluated (a scalar, function, dict, ...).
    TempScalar,
    /// `_lower`: a temporary column (not in the output).
    TempColumn,
    /// Anything else: an output column.
    Column,
}

pub fn target_kind(target: &str) -> TargetKind {
    if target == "_" {
        TargetKind::Throwaway
    } else if target.starts_with('_') && py_isupper(target) {
        TargetKind::TempScalar
    } else if target.starts_with('_') {
        TargetKind::TempColumn
    } else {
        TargetKind::Column
    }
}

/// The lognormal rewrite: the expressions as ActivitySim evaluates them,
/// and how many draw columns they need.
pub fn rewrite_lognormal(rows: &[AssignRow]) -> (Vec<String>, usize) {
    let mut n = 0;
    let exprs = rows
        .iter()
        .map(|r| {
            if r.expression.contains(LOGNORMAL_CALL) {
                let e = r
                    .expression
                    .replace(LOGNORMAL_CALL, &format!("rng_lognormal(random_draws[{n}],"));
                n += 1;
                e
            } else {
                r.expression.clone()
            }
        })
        .collect();
    (exprs, n)
}

/// Row-by-row evaluation of an annotation spec.
pub struct Assigner<'h> {
    pub interp: Interp<'h>,
    df: Rc<Frame>,
    rows: Vec<AssignRow>,
    expressions: Vec<String>,
    /// Output columns in order of first assignment.
    variables: Vec<(String, Series)>,
    /// The error from drawing random numbers, if the host could not.
    pub draw_error: Option<EvalError>,
}

impl<'h> Assigner<'h> {
    /// Set up the locals as `assign_variables` does: the frame under
    /// `df_alias` (or `df`), and the lognormal draws if any row needs them.
    pub fn new(
        host: &'h mut dyn Host,
        rows: &[AssignRow],
        df: Rc<Frame>,
        df_alias: Option<&str>,
    ) -> Result<Self> {
        let (expressions, n_randoms) = rewrite_lognormal(rows);
        let mut interp = Interp::new(host);
        interp.df = Some(df.clone());
        interp
            .locals
            .set(df_alias.unwrap_or("df"), Value::Frame(df.clone()));
        let mut draw_error = None;
        if n_randoms > 0 {
            // normal_for_df(df, broadcast=True, size=n): a frame with columns
            // 0..n, then `* sigma + mu` with the defaults 1 and 0, which leaves
            // the values unchanged.
            match interp.host.normal_draws(&df.index, n_randoms) {
                Ok(z) => {
                    let n = df.len();
                    if z.len() != n * n_randoms {
                        return Err(EvalError::host(format!(
                            "normal_draws returned {} values for {n} rows x {n_randoms}",
                            z.len()
                        )));
                    }
                    let mut f = Frame::new(df.index.clone());
                    for j in 0..n_randoms {
                        f.set(
                            &j.to_string(),
                            Column::F64((0..n).map(|i| z[i * n_randoms + j]).collect()),
                        );
                    }
                    interp.locals.set("random_draws", Value::Frame(Rc::new(f)));
                    interp
                        .locals
                        .set("rng_lognormal", Value::builtin(Builtin::RngLognormal));
                }
                // ActivitySim skips the binding when the draw raises.
                Err(e) => draw_error = Some(e),
            }
        }
        Ok(Assigner {
            interp,
            df,
            rows: rows.to_vec(),
            expressions,
            variables: Vec::new(),
            draw_error,
        })
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The expression of row `i` as evaluated (after the lognormal rewrite).
    pub fn expression(&self, i: usize) -> &str {
        &self.expressions[i]
    }

    /// Evaluate row `i` and return its raw result (before `to_series`).
    pub fn eval_row(&mut self, i: usize) -> Result<Value> {
        let src = self.expressions[i].clone();
        self.interp.eval_str(&src).map_err(|e| {
            if self.draw_error.is_some() && matches!(&e.kind, crate::error::ErrorKind::Name(n) if n == "rng_lognormal" || n == "random_draws") {
                let d = self.draw_error.clone().expect("checked");
                EvalError::host(format!("{}; the random draws failed: {}", e.message, d.message))
            } else {
                e
            }
        })
    }

    /// Bind row `i`'s target to `raw` as `assign_variables` does.
    pub fn store(&mut self, i: usize, raw: Value) -> Result<()> {
        let target = self.rows[i].target.clone();
        match target_kind(&target) {
            TargetKind::Throwaway => Ok(()),
            TargetKind::TempScalar => {
                self.interp.locals.set(&target, raw);
                Ok(())
            }
            kind => {
                let v = to_series(&raw, &self.df.index)?;
                if kind == TargetKind::Column {
                    let s = match &v {
                        Value::Array(s) => s.clone(),
                        other => {
                            return Err(EvalError::unsupported(format!(
                                "an output column holding a {}",
                                other.type_name()
                            )));
                        }
                    };
                    match self.variables.iter_mut().find(|(n, _)| *n == target) {
                        Some(slot) => slot.1 = s,
                        None => self.variables.push((target.clone(), s)),
                    }
                }
                self.interp.locals.set(&target, v);
                Ok(())
            }
        }
    }

    /// The output columns as a frame with the input frame's index.
    pub fn finish(&self) -> Result<Frame> {
        let mut out = Frame::new(self.df.index.clone());
        for (name, s) in &self.variables {
            if s.len() != self.df.len() {
                return Err(EvalError::type_error(format!(
                    "target '{name}' has {} rows, the frame has {}",
                    s.len(),
                    self.df.len()
                )));
            }
            if let (Some(ix), true) = (&s.index, s.is_series())
                && ix.values != self.df.index.values
            {
                return Err(EvalError::unsupported(format!(
                    "output column '{name}' with an index that differs from the frame's (pandas would align it)"
                )));
            }
            out.set(name, s.data.clone());
        }
        Ok(out)
    }
}

/// `to_series` in `assign_variables`: scalars become a Series on the
/// frame's index; arrays, Series, and other objects pass through.
pub fn to_series(raw: &Value, index: &Rc<Index>) -> Result<Value> {
    match raw {
        Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Str(_)
        | Value::None
        | Value::Scalar(_) => Ok(Value::Array(broadcast_to(
            raw,
            index.len(),
            Some(index.clone()),
        )?)),
        other => Ok(other.clone()),
    }
}

/// Evaluate a whole annotation spec. Returns the output frame and each
/// row's raw result.
pub fn assign_variables(
    host: &mut dyn Host,
    rows: &[AssignRow],
    df: Rc<Frame>,
    df_alias: Option<&str>,
) -> Result<(Frame, Vec<Value>)> {
    let mut a = Assigner::new(host, rows, df, df_alias)?;
    let mut raws = Vec::with_capacity(rows.len());
    for i in 0..rows.len() {
        let raw = a.eval_row(i).map_err(|e| EvalError {
            message: format!(
                "row {} ({} = {}): {}",
                rows[i].spec_row, rows[i].target, rows[i].expression, e.message
            ),
            ..e
        })?;
        a.store(i, raw.clone())?;
        raws.push(raw);
    }
    Ok((a.finish()?, raws))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_kinds() {
        assert_eq!(target_kind("_"), TargetKind::Throwaway);
        assert_eq!(target_kind("_MIN_VOT"), TargetKind::TempScalar);
        assert_eq!(target_kind("_DF_IS_TOUR"), TargetKind::TempScalar);
        assert_eq!(target_kind("_decay"), TargetKind::TempColumn);
        assert_eq!(target_kind("_hh_vot"), TargetKind::TempColumn);
        assert_eq!(target_kind("income"), TargetKind::Column);
        // "_1" has no cased character, so it is not upper case.
        assert_eq!(target_kind("_1"), TargetKind::TempColumn);
    }

    #[test]
    fn lognormal_rewrite_numbers_in_spec_order() {
        let rows = vec![
            AssignRow {
                spec_row: 0,
                target: "a".into(),
                expression: "rng.lognormal_for_df(df, mu=1, sigma=2)".into(),
            },
            AssignRow {
                spec_row: 1,
                target: "b".into(),
                expression: "x + 1".into(),
            },
            AssignRow {
                spec_row: 2,
                target: "c".into(),
                expression: "rng.lognormal_for_df(df, mu=m, sigma=s, broadcast=True)".into(),
            },
        ];
        let (e, n) = rewrite_lognormal(&rows);
        assert_eq!(n, 2);
        assert_eq!(e[0], "rng_lognormal(random_draws[0], mu=1, sigma=2)");
        assert_eq!(e[1], "x + 1");
        assert_eq!(
            e[2],
            "rng_lognormal(random_draws[1], mu=m, sigma=s, broadcast=True)"
        );
    }
}

//! Destination size terms (`abm/tables/size_terms.py`) as the destination
//! choice models use them.
//!
//! - The size term coefficients and `tour_destination_size_terms` live in
//!   [`crate::steps::size_tables`], because `initialize_households` writes
//!   the school and workplace size tables; they are re-exported here.
//! - [`SizeTermCalculator`] is upstream's `SizeTermCalculator`
//!   (`abm/models/util/tour_destination.py:36-75`): the size terms of one
//!   selector (`non_mandatory`, `atwork`, `trip`, ...) computed once, handed
//!   out one segment at a time.
//! - [`DataFrameMatrix`] is upstream's `DataFrameMatrix`
//!   (`core/skim_dictionary.py:889-971`): a table read as a two-dimensional
//!   array by row ID and column name. Trip destination binds one as
//!   `size_terms`, so spec rows can call `size_terms.get(df.dest_taz,
//!   df.purpose)` and `size_terms.get_cols(df.purpose)`; the expression host
//!   dispatches those calls to [`DataFrameMatrix::call_method`] (see
//!   [`crate::host::ModelHost::bind_size_terms`]).

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::error::{EvalError, Result as EvalResult};
use tm_expr::value::{Frame, Index, Series, Value};

use crate::error::{Error, Result, bail};
use crate::location::frames::frame_with;
use crate::pipeline::Pipeline;

pub use crate::steps::size_tables::{
    SizeTermRow, SizeTerms, add_size_tables, size_table_name, tour_destination_size_terms,
};

/// `SizeTermCalculator(state, size_term_selector)`
/// (`abm/models/util/tour_destination.py:36-75`).
#[derive(Clone, Debug)]
pub struct SizeTermCalculator {
    /// One float64 column per segment of the selector, in file order,
    /// indexed by zone ID in increasing order.
    pub destination_size_terms: Table,
}

impl SizeTermCalculator {
    /// `tour_destination_size_terms(land_use, size_terms, selector)`, with
    /// the check that no value is NaN (`tour_destination.py:43-51`).
    pub fn new(p: &mut Pipeline, size_term_selector: &str) -> Result<SizeTermCalculator> {
        let land_use = p.dataframe("land_use")?;
        let size_terms = SizeTerms::read(p)?;
        // tour_destination_size_terms itself refuses NaN values
        // (abm/tables/size_terms.py:110-113), which covers the assert at :51.
        let t = tour_destination_size_terms(&land_use, &size_terms, size_term_selector)?;
        Ok(SizeTermCalculator {
            destination_size_terms: t,
        })
    }

    /// The segment's size terms as a frame with one column, `size_term`,
    /// indexed by zone (`destination_size_terms[[segment_name]]` renamed).
    pub fn full_segment(&self, segment_name: &str) -> Result<Frame> {
        let t = &self.destination_size_terms;
        if !t.has(segment_name) {
            bail!(
                "size terms of {} have no segment '{segment_name}' (pandas raises KeyError)",
                t.name()
            );
        }
        let index = Index::new(Some(t.index_name()), t.index().to_vec());
        Ok(frame_with(
            index,
            vec![("size_term", t.column(segment_name)?.clone())],
        ))
    }

    /// `dest_size_terms_df(segment_name, trace_label)`
    /// (`tour_destination.py:56-75`): [`SizeTermCalculator::full_segment`]
    /// without the zones whose size term is not positive (`:68`). An empty
    /// result is only a warning upstream; the caller's sample refuses it.
    pub fn dest_size_terms_df(&self, segment_name: &str) -> Result<Frame> {
        let full = self.full_segment(segment_name)?;
        let size = full
            .column("size_term")
            .and_then(Column::to_f64)
            .ok_or_else(|| Error::new("size_term is not numeric"))?;
        let keep: Vec<usize> = (0..size.len()).filter(|&i| size[i] > 0.0).collect();
        Ok(full.take(&keep))
    }
}

/// `DataFrameMatrix(df)` (`core/skim_dictionary.py:889-971`) for a table of
/// one float type, such as a size term table: values by row ID and column
/// name.
#[derive(Clone, Debug, PartialEq)]
pub struct DataFrameMatrix {
    /// Row IDs (the table's index), in order.
    pub row_ids: Vec<i64>,
    /// Column names, in order (`cols_to_indexes`).
    pub columns: Vec<String>,
    /// `df.values`, column-major: `data[column][row]`.
    pub data: Vec<Vec<f64>>,
}

impl DataFrameMatrix {
    /// A matrix over a table whose columns are all float64
    /// (`self.data = df.values`, `:917-918`; a table of mixed types would
    /// make `df.values` an object array, which is not supported).
    pub fn new(t: &Table) -> Result<DataFrameMatrix> {
        let mut data = Vec::with_capacity(t.column_names().len());
        for c in t.column_names() {
            match t.column(c)? {
                Column::F64(v) => data.push(v.clone()),
                other => bail!(
                    "DataFrameMatrix over {}: column {c} is {}, expected float64",
                    t.name(),
                    other.dtype()
                ),
            }
        }
        Ok(DataFrameMatrix {
            row_ids: t.index().to_vec(),
            columns: t.column_names().to_vec(),
            data,
        })
    }

    /// `OffsetMapper.set_offset_list(list(df.index))` then `map(row_ids)`
    /// (`:920-921`, `:944`): each ID's row. An ID that is not a row is an
    /// error, as upstream raises `TableIndexError` (or `IndexError`) for it
    /// (`:946-958`).
    pub fn get_rows(&self, row_ids: &[i64]) -> std::result::Result<Vec<usize>, String> {
        let at: HashMap<i64, usize> = self
            .row_ids
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, i))
            .collect();
        let mut out = Vec::with_capacity(row_ids.len());
        let mut missing = 0usize;
        for id in row_ids {
            match at.get(id) {
                Some(&r) => out.push(r),
                None => missing += 1,
            }
        }
        if missing > 0 {
            return Err(format!(
                "DataFrameMatrix: {missing} row_ids of {} not in skim.",
                row_ids.len()
            ));
        }
        Ok(out)
    }

    /// `get_cols(col_ids)` (`:970-971`): `np.vectorize(cols_to_indexes.get)`,
    /// the position of each column name. A name that is not a column gives
    /// `None` upstream, which NumPy cannot put in the integer result; it is
    /// an error here.
    pub fn get_cols(&self, col_ids: &[Option<String>]) -> std::result::Result<Vec<i64>, String> {
        col_ids
            .iter()
            .map(|c| {
                c.as_ref()
                    .and_then(|name| self.columns.iter().position(|k| k == name))
                    .map(|p| p as i64)
                    .ok_or_else(|| format!("DataFrameMatrix: no column {c:?}"))
            })
            .collect()
    }

    /// `get(row_ids, col_ids)` (`:925-966`): `data[row_indexes,
    /// col_indexes]`, one value per row ID from the column named beside it.
    pub fn get(
        &self,
        row_ids: &[i64],
        col_ids: &[Option<String>],
    ) -> std::result::Result<Vec<f64>, String> {
        if row_ids.len() != col_ids.len() {
            return Err(format!(
                "DataFrameMatrix.get: {} row_ids and {} col_ids",
                row_ids.len(),
                col_ids.len()
            ));
        }
        let cols = self.get_cols(col_ids)?;
        let rows = self.get_rows(row_ids)?;
        Ok(rows
            .iter()
            .zip(&cols)
            .map(|(&r, &c)| self.data[c as usize][r])
            .collect())
    }

    /// A method call from a spec row: `get(row_ids, col_ids)` returns a
    /// float64 Series with `row_ids`' index when `row_ids` is a Series and an
    /// array otherwise (`:962-964`); `get_cols(col_ids)` and
    /// `get_rows(row_ids)` return int64 arrays (`np.vectorize` of Python
    /// ints, and the offset mapper).
    pub fn call_method(
        &self,
        method: &str,
        args: &[Value],
        kwargs: &[(String, Value)],
    ) -> EvalResult<Value> {
        let arg = |name: &str, pos: usize| -> EvalResult<&Value> {
            kwargs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v)
                .or_else(|| args.get(pos))
                .ok_or_else(|| {
                    EvalError::type_error(format!(
                        "DataFrameMatrix.{method}() missing argument '{name}'"
                    ))
                })
        };
        let n_expected = match method {
            "get" => 2,
            "get_cols" | "get_rows" => 1,
            other => {
                return Err(EvalError::unsupported(format!(
                    "method size_terms.{other} (DataFrameMatrix has get, get_cols, get_rows)"
                )));
            }
        };
        if args.len() + kwargs.len() != n_expected {
            return Err(EvalError::type_error(format!(
                "DataFrameMatrix.{method}() takes {n_expected} arguments"
            )));
        }
        match method {
            "get" => {
                let rows = arg("row_ids", 0)?;
                let (ids, index) = int_ids(rows, "row_ids")?;
                let cols = labels_of(arg("col_ids", 1)?, "col_ids")?;
                let v = self.get(&ids, &cols).map_err(EvalError::host)?;
                Ok(match index {
                    Some(ix) => Value::series(Column::F64(v), ix),
                    None => Value::array(Column::F64(v)),
                })
            }
            "get_cols" => {
                let cols = labels_of(arg("col_ids", 0)?, "col_ids")?;
                let v = self.get_cols(&cols).map_err(EvalError::host)?;
                Ok(Value::array(Column::I64(v)))
            }
            _ => {
                let (ids, _) = int_ids(arg("row_ids", 0)?, "row_ids")?;
                let v = self.get_rows(&ids).map_err(EvalError::host)?;
                Ok(Value::array(Column::I64(
                    v.into_iter().map(|r| r as i64).collect(),
                )))
            }
        }
    }
}

/// Integer IDs of a Series, array, or list, with the Series' index when
/// there is one. Floats must be whole numbers (`np.asanyarray(...).astype(int)`
/// would truncate; upstream only passes integer zone columns).
fn int_ids(v: &Value, what: &str) -> EvalResult<(Vec<i64>, Option<Rc<Index>>)> {
    let s: Series = match v {
        Value::Array(s) => s.clone(),
        Value::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for x in items.iter() {
                match x {
                    Value::Int(i) => out.push(*i),
                    other => {
                        return Err(EvalError::type_error(format!(
                            "{what} must hold integers, got {}",
                            other.type_name()
                        )));
                    }
                }
            }
            Series::array(Column::I64(out))
        }
        other => {
            return Err(EvalError::type_error(format!(
                "{what} must be a Series, array, or list, got {}",
                other.type_name()
            )));
        }
    };
    let ids = match s.data.to_i64() {
        Some(v) => v,
        None => {
            let f = s
                .data
                .to_f64()
                .ok_or_else(|| EvalError::type_error(format!("{what} is not numeric")))?;
            let mut out = Vec::with_capacity(f.len());
            for x in f {
                if !x.is_finite() || x.fract() != 0.0 {
                    return Err(EvalError::type_error(format!(
                        "{what} holds a non-integral value {x}"
                    )));
                }
                out.push(x as i64);
            }
            out
        }
    };
    let index = if s.is_series() { s.index.clone() } else { None };
    Ok((ids, index))
}

/// Column names of a Series, array, or list of strings (categorical or
/// object).
fn labels_of(v: &Value, what: &str) -> EvalResult<Vec<Option<String>>> {
    match v {
        Value::Array(s) => tm_expr::array::labels(&s.data),
        Value::List(items) => items
            .iter()
            .map(|x| match x.as_str() {
                Some(s) => Ok(Some(s.to_string())),
                None => Err(EvalError::type_error(format!(
                    "{what} must hold column names, got {}",
                    x.type_name()
                ))),
            })
            .collect(),
        other => Err(EvalError::type_error(format!(
            "{what} must be a Series, array, or list of names, got {}",
            other.type_name()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> DataFrameMatrix {
        // The docstring example (core/skim_dictionary.py:899-905).
        let mut t = Table::new("df", "", vec![100, 101, 102, 103, 104]);
        t.set("a", Column::F64(vec![1.0, 2.0, 3.0, 4.0, 5.0]))
            .unwrap();
        t.set("b", Column::F64(vec![10.0, 20.0, 30.0, 40.0, 50.0]))
            .unwrap();
        DataFrameMatrix::new(&t).unwrap()
    }

    fn names(v: &[&str]) -> Vec<Option<String>> {
        v.iter().map(|s| Some(s.to_string())).collect()
    }

    #[test]
    fn get_follows_the_docstring_example() {
        let m = example();
        assert_eq!(
            m.get(&[100, 100, 103], &names(&["a", "b", "a"])).unwrap(),
            vec![1.0, 10.0, 4.0]
        );
        assert_eq!(m.get_cols(&names(&["b", "a"])).unwrap(), vec![1, 0]);
        assert!(m.get(&[99], &names(&["a"])).is_err());
        assert!(m.get_cols(&names(&["c"])).is_err());
    }

    #[test]
    fn method_calls_keep_the_series_index() {
        let m = example();
        let ix = Index::new(Some("trip_id"), vec![7, 8]);
        let rows = Value::series(Column::I64(vec![104, 101]), ix.clone());
        let cols = Value::series(Column::Str(names(&["b", "a"])), ix.clone());
        let got = m.call_method("get", &[rows, cols.clone()], &[]).unwrap();
        match got {
            Value::Array(s) => {
                assert_eq!(s.data, Column::F64(vec![50.0, 2.0]));
                assert_eq!(s.index.as_deref(), Some(ix.as_ref()));
            }
            other => panic!("{other:?}"),
        }
        match m.call_method("get_cols", &[cols], &[]).unwrap() {
            Value::Array(s) => {
                assert_eq!(s.data, Column::I64(vec![1, 0]));
                assert!(!s.is_series());
            }
            other => panic!("{other:?}"),
        }
        assert!(m.call_method("lookup", &[], &[]).is_err());
    }
}

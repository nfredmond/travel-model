//! Annotation specs run against pipeline tables: `compute_columns`,
//! `assign_columns`, `annotate_preprocessors`, and `annotate_tables`
//! (`core/expressions.py`), and `assign_in_place` (`core/util.py:319-399`),
//! which merges the results into a table with pandas' dtype rules.

use std::rc::Rc;

use tm_core::table::{Column, DType, Table};
use tm_expr::array;
use tm_expr::assign;
use tm_expr::spec::AssignRow;
use tm_expr::value::Frame;
use tm_expr::{Index, Value};

use crate::config::Preprocessor;
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::steps::{school_escort_expressions, vehicle_expressions};

/// The rows of an annotation spec as the evaluator takes them. A row
/// without a target or expression is an error, as upstream asserts
/// (`core/assign.py:354-358`).
pub fn assignment_rows(p: &Pipeline, spec_name: &str) -> Result<Vec<AssignRow>> {
    let spec = p.config().assignment_spec(spec_name)?;
    if spec.rows.is_empty() {
        bail!("Expected to find some assignment expressions in {spec_name}");
    }
    spec.rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let (Some(t), Some(e)) = (&r.target, &r.expression) else {
                bail!(
                    "{}: row {i} has no target or no expression ({:?} = {:?})",
                    spec.file,
                    r.target,
                    r.expression
                );
            };
            Ok(AssignRow {
                spec_row: i,
                target: t.clone(),
                expression: e.clone(),
            })
        })
        .collect()
}

/// `compute_columns` (`core/expressions.py:20-153`): evaluate the spec in
/// `pre` over `df`, with the tables in `pre.tables`, `df` under its alias
/// `pre.df` and as `df`, `skim_dict`, and the caller's `locals` (bound in
/// order, after the global constants). Returns the non-temporary targets.
///
/// Rows of the vehicles and school escorting options that the evaluator
/// cannot run are computed by [`crate::steps::vehicle_expressions`] and
/// [`crate::steps::school_escort_expressions`], in their place in the row
/// order; the other rows run through the evaluator as before.
pub fn compute_columns(
    p: &mut Pipeline,
    df: Rc<Frame>,
    pre: &Preprocessor,
    locals: &[(String, Value)],
) -> Result<Frame> {
    let rows = assignment_rows(p, &pre.spec)?;
    compute_rows(p, df, pre, locals, rows)
}

/// Disaggregate accessibility prefixes table references in the annotation
/// rows before evaluation (core/expressions.py:104-105).
pub(crate) fn compute_rows(
    p: &mut Pipeline,
    df: Rc<Frame>,
    pre: &Preprocessor,
    locals: &[(String, Value)],
    rows: Vec<AssignRow>,
) -> Result<Frame> {
    let mut tables = Vec::new();
    for t in &pre.tables {
        if *t == pre.df {
            bail!("Did not expect to find df '{t}' in TABLES");
        }
        tables.push((t.clone(), p.frame(t)?));
    }
    let has_skims = p.skims().is_some();
    let mut host = p.host();
    for (k, v) in locals {
        host.bind(k, v.clone());
    }
    let native: Vec<Option<NativeRow>> = rows
        .iter()
        .map(|r| NativeRow::recognize(&r.expression))
        .collect();
    let native_tables = if native.iter().any(Option::is_some) {
        tables.clone()
    } else {
        Vec::new()
    };
    for (k, f) in tables {
        host.bind_frame(&k, f);
    }
    host.bind_frame(&pre.df, df.clone());
    if has_skims {
        host.bind("skim_dict", Value::SkimDict);
    }
    if native.iter().all(Option::is_none) {
        let (out, _) = assign::assign_variables(&mut host, &rows, df, None)
            .map_err(|e| Error::new(e.to_string()).context(pre.spec_file()))?;
        return Ok(out);
    }
    // assign_variables (core/assign.py:197-436) row by row, as
    // tm_expr::assign::assign_variables runs it, with the native rows
    // computed here.
    let ctx = vehicle_expressions::Context {
        df: &df,
        tables: &native_tables,
    };
    assign_with_native(&mut host, &rows, df.clone(), &native, &ctx)
        .map_err(|e| Error::new(e.to_string()).context(pre.spec_file()))
}

/// A row computed natively instead of by the evaluator.
enum NativeRow {
    Vehicle(vehicle_expressions::Native),
    SchoolEscort(school_escort_expressions::Native),
}

impl NativeRow {
    fn recognize(expression: &str) -> Option<NativeRow> {
        vehicle_expressions::recognize(expression)
            .map(NativeRow::Vehicle)
            .or_else(|| {
                school_escort_expressions::recognize(expression).map(NativeRow::SchoolEscort)
            })
    }
}

/// `assign_variables` (`core/assign.py:197-436`) row by row, as
/// `tm_expr::assign::assign_variables` runs it, with the rows in `native`
/// computed by [`vehicle_expressions::eval`] or
/// [`school_escort_expressions::eval`].
fn assign_with_native(
    host: &mut dyn tm_expr::Host,
    rows: &[AssignRow],
    df: Rc<Frame>,
    native: &[Option<NativeRow>],
    ctx: &vehicle_expressions::Context<'_>,
) -> std::result::Result<Frame, tm_expr::EvalError> {
    let mut a = assign::Assigner::new(host, rows, df, None)?;
    for (i, row) in rows.iter().enumerate() {
        let raw = match &native[i] {
            Some(NativeRow::Vehicle(n)) => vehicle_expressions::eval(n, ctx, &mut a.interp),
            Some(NativeRow::SchoolEscort(n)) => {
                school_escort_expressions::eval(n, ctx.df, ctx.tables, &mut a.interp)
            }
            None => a.eval_row(i),
        }
        .map_err(|e| tm_expr::EvalError {
            message: format!(
                "row {} ({} = {}): {}",
                row.spec_row, row.target, row.expression, e.message
            ),
            ..e
        })?;
        a.store(i, raw)?;
    }
    a.finish()
}

/// `assign_columns` (`core/expressions.py:156-177`): [`compute_columns`]
/// over `table`, then [`assign_in_place`].
pub fn assign_columns(
    p: &mut Pipeline,
    table: &mut Table,
    pre: &Preprocessor,
    locals: &[(String, Value)],
) -> Result<()> {
    let df = Rc::new(Frame::from_table(table));
    let results = compute_columns(p, df, pre, locals)?;
    assign_in_place(table, &results)
}

/// `annotate_preprocessors` (`core/expressions.py:185-253`) for one
/// preprocessor setting, without skims.
pub fn annotate_preprocessor(
    p: &mut Pipeline,
    df: &mut Table,
    pre: Option<&Preprocessor>,
    locals: &[(String, Value)],
) -> Result<()> {
    match pre {
        Some(pre) => assign_columns(p, df, pre, locals),
        None => Ok(()),
    }
}

/// `annotate_tables` (`core/expressions.py:256-330`) without skims: for
/// trips, tours, vehicles, persons, households in that order, annotate the
/// pipeline table when its setting is present, and write it back.
pub fn annotate_tables(
    p: &mut Pipeline,
    settings: &[(&str, Option<&Preprocessor>)],
    locals: &[(String, Value)],
) -> Result<()> {
    for table_name in ["trips", "tours", "vehicles", "persons", "households"] {
        let Some((_, Some(pre))) = settings.iter().find(|(n, _)| *n == table_name) else {
            continue;
        };
        let mut df = p.dataframe(table_name)?;
        assign_columns(p, &mut df, pre, locals)?;
        p.add_table(df)?;
    }
    Ok(())
}

/// `util.assign_in_place(df, df2)` (`core/util.py:319-399`) with
/// `downcast_int` and `downcast_float` off (their defaults): update the
/// columns both frames have with `DataFrame.update`, put back the old
/// dtype where upstream does, and append the new columns in `df2`'s order.
pub fn assign_in_place(df: &mut Table, df2: &Frame) -> Result<()> {
    // core/util.py:339: no rows in df2 that are not in df.
    let row_map = align_rows(df, &df2.index)?;
    for (name, new) in df2.names.iter().zip(&df2.columns) {
        if !df.has(name) {
            continue;
        }
        let old = df.column(name)?.clone();
        let updated = update_column(&old, new, &row_map)
            .map_err(|e| e.context(format!("updating column '{name}' of {}", df.name())))?;
        let updated = restore_dtype(&old, new, updated)?;
        df.set(name, updated)?;
    }
    // core/util.py:397-399: new columns in the order they appear in df2.
    for (name, new) in df2.names.iter().zip(&df2.columns) {
        if df.has(name) {
            continue;
        }
        if row_map.iter().any(Option::is_none) {
            bail!(
                "new column '{name}' does not cover every row of {} (pandas would fill NaN)",
                df.name()
            );
        }
        let positions: Vec<usize> = row_map.iter().map(|r| r.expect("checked")).collect();
        let col = if is_identity(&positions) {
            new.clone()
        } else {
            new.take(&positions)
        };
        // core/util.py:401-403: a new object column becomes categorical,
        // its categories the distinct values, sorted.
        let col = match col {
            Column::Str(l) => crate::tours::table::infer_categorical(&l),
            other => other,
        };
        df.set(name, col)?;
    }
    Ok(())
}

fn is_identity(positions: &[usize]) -> bool {
    positions.iter().enumerate().all(|(i, &p)| i == p)
}

/// For each row of `df`, the row of `df2` with the same ID (`other.reindex(
/// self.index)`), after checking that `df2` has no IDs `df` lacks.
fn align_rows(df: &Table, index: &Index) -> Result<Vec<Option<usize>>> {
    if index.values.as_slice() == df.index() {
        return Ok((0..df.len()).map(Some).collect());
    }
    let by_id = df.positions_by_id()?;
    let mut map = vec![None; df.len()];
    for (j, id) in index.values.iter().enumerate() {
        match by_id.get(id) {
            Some(&i) => {
                if map[i].is_some() {
                    bail!("assign_in_place: id {id} appears twice in the new columns");
                }
                map[i] = Some(j);
            }
            None => bail!(
                "assign_in_place: id {id} of the new columns is not in {}",
                df.name()
            ),
        }
    }
    Ok(map)
}

/// The values `DataFrame.update` writes (`pandas/core/frame.py:9012-9044`):
/// `self[col].where(isna(that), that)` set back with `loc[:, col]`.
///
/// Without missing values in `that`, the column takes `that`'s values; it
/// keeps its dtype when pandas' `np_can_hold_element` says the old dtype
/// holds them losslessly, and takes `that`'s dtype otherwise. With missing
/// values (NaN, or rows `that` lacks), old values stay there and the result
/// type follows `where` and then the same `loc` rule.
fn update_column(old: &Column, that: &Column, rows: &[Option<usize>]) -> Result<Column> {
    if let Column::Cat { .. } = old {
        return update_categorical(old, that, rows);
    }
    if let Column::Str(o) = old {
        let labels = match that {
            Column::Str(_) | Column::Cat { .. } => array::labels(that).map_err(ee)?,
            other => bail!("updating a string column with {} values", other.dtype()),
        };
        let mut out = o.clone();
        for (i, r) in rows.iter().enumerate() {
            if let Some(j) = r
                && let Some(s) = &labels[*j]
            {
                out[i] = Some(s.clone());
            }
        }
        return Ok(Column::Str(out));
    }
    if matches!(that, Column::Str(_) | Column::Cat { .. }) {
        bail!(
            "updating a {} column with {} values is not supported",
            old.dtype(),
            that.dtype()
        );
    }
    let nan = array::isnan(that);
    let mask: Vec<bool> = rows.iter().map(|r| r.is_none_or(|j| nan[j])).collect();
    if mask.iter().all(|&m| m) {
        return Ok(old.clone());
    }
    let reindexed = if rows.iter().enumerate().all(|(i, r)| *r == Some(i)) {
        that.clone()
    } else if mask.iter().any(|&m| m) {
        // Rows that are missing are masked; fill them with any position so
        // the column can be taken, and keep the old value there.
        let pos: Vec<usize> = rows.iter().map(|r| r.unwrap_or(0)).collect();
        that.take(&pos)
    } else {
        let pos: Vec<usize> = rows.iter().map(|r| r.expect("unmasked")).collect();
        that.take(&pos)
    };
    if !mask.iter().any(|&m| m) {
        if can_hold(old.dtype(), &reindexed) {
            return array::cast(&reindexed, old.dtype()).map_err(ee);
        }
        return Ok(reindexed);
    }
    // Some values missing: where() first.
    let od = old.dtype();
    let td = reindexed.dtype();
    // bool updated from bool for some rows (`trips.loc[ids, "failed"] = ...`
    // through assign_in_place): pandas reindexes `that` to object, `where`
    // and `loc` give an object column, and assign_in_place casts it back to
    // bool because both sides were bool (core/util.py:369-380). The values
    // are the new ones where `that` has a row, the old ones elsewhere.
    if let (Column::Bool(o), Column::Bool(t)) = (old, &reindexed) {
        return Ok(Column::Bool(
            (0..o.len())
                .map(|i| if mask[i] { o[i] } else { t[i] })
                .collect(),
        ));
    }
    if od == DType::Bool || td == DType::Bool {
        bail!("updating with missing values between bool and {td}/{od} is not supported");
    }
    let where_dtype = if can_hold(od, &reindexed) {
        od
    } else {
        tm_expr::dtype::promote(od, td).map_err(ee)?
    };
    let a = array::cast(old, where_dtype).map_err(ee)?;
    let b = array::cast(&reindexed, where_dtype)
        .or_else(|_| {
            // NaN into an integer type: those rows are masked anyway.
            let v = array::f64s(&reindexed)?;
            array::cast(
                &Column::F64(
                    v.into_iter()
                        .map(|x| if x.is_nan() { 0.0 } else { x })
                        .collect(),
                ),
                where_dtype,
            )
        })
        .map_err(ee)?;
    let keep_old: Vec<bool> = mask.clone();
    let merged = array::select(&keep_old, &a, &b, where_dtype).map_err(ee)?;
    if can_hold(od, &merged) {
        array::cast(&merged, od).map_err(ee)
    } else {
        Ok(merged)
    }
}

fn ee(e: tm_expr::EvalError) -> Error {
    Error::new(e.message)
}

/// `union_categoricals([df[c], df2[c]], sort_categories=True)` then
/// `DataFrame.update` (`core/util.py:349-361`).
fn update_categorical(old: &Column, that: &Column, rows: &[Option<usize>]) -> Result<Column> {
    let Column::Cat {
        categories: old_cats,
        ordered,
        ..
    } = old
    else {
        unreachable!("checked by the caller");
    };
    let old_labels = array::labels(old).map_err(ee)?;
    let new_labels = match that {
        Column::Cat { .. } | Column::Str(_) => array::labels(that).map_err(ee)?,
        other => bail!(
            "updating a categorical column with {} values is not supported",
            other.dtype()
        ),
    };
    let mut cats: Vec<String> = old_cats.clone();
    for l in new_labels.iter().flatten() {
        if !cats.contains(l) {
            cats.push(l.clone());
        }
    }
    cats.sort();
    let code = |l: &Option<String>| -> i32 {
        l.as_ref()
            .map_or(-1, |s| cats.binary_search(s).expect("in union") as i32)
    };
    let mut codes: Vec<i32> = old_labels.iter().map(code).collect();
    for (i, r) in rows.iter().enumerate() {
        if let Some(j) = r
            && new_labels[*j].is_some()
        {
            codes[i] = code(&new_labels[*j]);
        }
    }
    Ok(Column::Cat {
        codes,
        categories: cats,
        ordered: *ordered,
    })
}

/// pandas `np_can_hold_element(dtype, array)`
/// (`pandas/core/dtypes/cast.py:1778-1940`) for NumPy arrays.
pub fn can_hold(dtype: DType, element: &Column) -> bool {
    let tipo = element.dtype();
    let size = |t: DType| -> usize {
        match t {
            DType::Bool | DType::I8 | DType::U8 => 1,
            DType::I16 | DType::U16 | DType::F16 => 2,
            DType::I32 | DType::U32 | DType::F32 => 4,
            _ => 8,
        }
    };
    let unsigned = |t: DType| matches!(t, DType::U8 | DType::U16 | DType::U32 | DType::U64);
    if dtype.is_integer() {
        if tipo.is_float() {
            // Lossless only if every value casts back to itself.
            let Ok(v) = array::f64s(element) else {
                return false;
            };
            if v.iter().any(|x| !x.is_finite()) {
                return false;
            }
            let Ok(c) = array::cast(element, dtype) else {
                return false;
            };
            let Some(back) = c.to_f64() else { return false };
            return back == v;
        }
        if !tipo.is_integer() {
            return false;
        }
        if unsigned(dtype) && !unsigned(tipo) {
            return element.to_i64().is_some_and(|v| {
                let max = match dtype {
                    DType::U8 => i64::from(u8::MAX),
                    DType::U16 => i64::from(u16::MAX),
                    DType::U32 => i64::from(u32::MAX),
                    _ => i64::MAX,
                };
                v.iter().all(|&x| (0..=max).contains(&x))
            });
        }
        return size(dtype) >= size(tipo);
    }
    if dtype.is_float() {
        if !(tipo.is_float() || tipo.is_integer()) {
            return false;
        }
        if size(tipo) > size(dtype) || tipo.is_float() != dtype.is_float() {
            let Ok(c) = array::cast(element, dtype) else {
                return false;
            };
            let (Some(a), Some(b)) = (c.to_f64(), element.to_f64()) else {
                return false;
            };
            return a
                .iter()
                .zip(&b)
                .all(|(x, y)| x == y || (x.is_nan() && y.is_nan()));
        }
        return true;
    }
    if dtype == DType::Bool {
        return tipo == DType::Bool;
    }
    // object columns hold anything.
    dtype == DType::Str
}

/// The dtype repairs after `df.update` (`core/util.py:363-395`).
fn restore_dtype(old: &Column, new: &Column, result: Column) -> Result<Column> {
    let (od, nd, rd) = (old.dtype(), new.dtype(), result.dtype());
    if od == DType::Cat {
        return Ok(result);
    }
    // core/util.py:369-380: both sides had the same type but the result does not.
    if od == nd && rd != od {
        return array::cast(&result, od).map_err(ee);
    }
    // core/util.py:382-395: both sides were integers but the result is not.
    if od.is_integer() && nd.is_integer() && !rd.is_integer() {
        return array::cast(&result, od).map_err(ee);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ids: Vec<i64>, name: &str, c: Column) -> Frame {
        let mut f = Frame::new(Index::new(Some("id"), ids));
        f.set(name, c);
        f
    }

    fn table(c: Column) -> Table {
        let mut t = Table::new("t", "id", vec![1, 2, 3]);
        t.set("a", c).unwrap();
        t
    }

    /// Each case was run through pandas 2.3.2 `DataFrame.update` in the
    /// reference environment (old column [7, 8, 9]).
    #[test]
    fn update_dtypes_match_pandas() {
        let cases: Vec<(Column, Column, DType)> = vec![
            (
                Column::I64(vec![7, 8, 9]),
                Column::I64(vec![1, 2, 3]),
                DType::I64,
            ),
            (
                Column::I8(vec![7, 8, 9]),
                Column::I64(vec![1, 2, 3]),
                DType::I64,
            ),
            (
                Column::I64(vec![7, 8, 9]),
                Column::F64(vec![1.5, 2.0, 3.0]),
                DType::F64,
            ),
            (
                Column::I64(vec![7, 8, 9]),
                Column::F64(vec![1.0, 2.0, 3.0]),
                DType::I64,
            ),
            (
                Column::F32(vec![7.0, 8.0, 9.0]),
                Column::F64(vec![1.5, 2.0, 3.0]),
                DType::F32,
            ),
            (
                Column::F64(vec![7.0, 8.0, 9.0]),
                Column::F32(vec![1.5, 2.0, 3.0]),
                DType::F64,
            ),
            (
                Column::I64(vec![7, 8, 9]),
                Column::Bool(vec![true, false, true]),
                DType::Bool,
            ),
            (
                Column::Bool(vec![true, true, true]),
                Column::I64(vec![1, 0, 1]),
                DType::I64,
            ),
            (
                Column::F32(vec![7.0, 8.0, 9.0]),
                Column::F64(vec![0.1, 0.2, 0.3]),
                DType::F64,
            ),
            (
                Column::I32(vec![7, 8, 9]),
                Column::I8(vec![1, 2, 3]),
                DType::I32,
            ),
        ];
        for (old, new, want) in cases {
            let mut t = table(old.clone());
            assign_in_place(&mut t, &frame(vec![1, 2, 3], "a", new.clone())).unwrap();
            // assign_in_place may restore the old dtype on top of update.
            let got = t.column("a").unwrap().dtype();
            let expect = if old.dtype() == new.dtype()
                || (old.dtype().is_integer() && new.dtype().is_integer() && !want.is_integer())
            {
                old.dtype()
            } else {
                want
            };
            assert_eq!(got, expect, "{} <- {}", old.dtype(), new.dtype());
        }
        // NaN keeps the old value; integral result goes back to int64.
        let mut t = table(Column::I64(vec![7, 8, 9]));
        assign_in_place(
            &mut t,
            &frame(vec![1, 2, 3], "a", Column::F64(vec![1.0, f64::NAN, 3.0])),
        )
        .unwrap();
        assert_eq!(t.column("a").unwrap(), &Column::I64(vec![1, 8, 3]));
    }

    #[test]
    fn new_columns_follow_and_align() {
        let mut t = table(Column::I64(vec![7, 8, 9]));
        assign_in_place(
            &mut t,
            &frame(vec![3, 1, 2], "b", Column::I8(vec![30, 10, 20])),
        )
        .unwrap();
        assert_eq!(t.column_names(), ["a", "b"]);
        assert_eq!(t.column("b").unwrap(), &Column::I8(vec![10, 20, 30]));
        assert!(assign_in_place(&mut t, &frame(vec![4], "c", Column::I8(vec![1]))).is_err());
    }

    /// A bool column updated from bool values for some rows keeps bool and
    /// the old values elsewhere (pandas 2.3.2: `df.update` gives object,
    /// assign_in_place casts back to bool).
    #[test]
    fn partial_bool_update_stays_bool() {
        let mut t = table(Column::Bool(vec![false, false, true]));
        assign_in_place(&mut t, &frame(vec![2], "a", Column::Bool(vec![true]))).unwrap();
        assert_eq!(
            t.column("a").unwrap(),
            &Column::Bool(vec![false, true, true])
        );
        // bool with a partial int update stays unsupported (pandas gives object).
        let mut t = table(Column::Bool(vec![false, false, true]));
        assert!(assign_in_place(&mut t, &frame(vec![2], "a", Column::I64(vec![1]))).is_err());
    }
}

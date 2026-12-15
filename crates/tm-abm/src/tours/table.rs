//! pandas operations the tour models rely on, with pandas' dtype rules:
//! the merge on a right-hand index, `reindex`, categorical conversion, and
//! `State.extend_table` (`core/workflow/state.py:1244-1305`), which appends
//! new tours to the tours table.

use std::collections::HashMap;

use tm_core::table::{Column, DType, Table};

use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;

/// Row positions of each ID of a table's index. Fails when an ID repeats,
/// because the callers rely on a unique right-hand index.
fn unique_positions(t: &Table, what: &str) -> Result<HashMap<i64, usize>> {
    t.positions_by_id()
        .map_err(|e| Error::new(e.to_string()).context(format!("{what} index")))
}

/// `pd.merge(left, right, left_on=key, right_index=True, how="inner",
/// suffixes=suffixes)` for a right table with a unique index.
///
/// Rows keep the left order and the left index values (pandas'
/// `_create_join_index` takes the left index when `right_index` is set);
/// left rows whose key is not in the right index are dropped. Columns are
/// the left columns, then every right column; a name both sides have gets
/// `suffixes.0` on the left and `suffixes.1` on the right (an empty suffix
/// leaves the name as it is).
pub fn merge_on_right_index(
    left: &Table,
    key: &str,
    right: &Table,
    suffixes: (&str, &str),
) -> Result<Table> {
    let Some(keys) = left.column(key)?.to_i64() else {
        bail!("merge key {}.{key} is not an integer column", left.name());
    };
    let by_id = unique_positions(right, right.name())?;
    let mut lrows = Vec::with_capacity(keys.len());
    let mut rrows = Vec::with_capacity(keys.len());
    for (i, k) in keys.iter().enumerate() {
        if let Some(&j) = by_id.get(k) {
            lrows.push(i);
            rrows.push(j);
        }
    }
    let index: Vec<i64> = lrows.iter().map(|&i| left.index()[i]).collect();
    let mut out = Table::new(left.name(), left.index_name(), index);
    let overlap = |c: &String| left.has(c) && right.has(c);
    for c in left.column_names() {
        let name = if overlap(c) {
            format!("{c}{}", suffixes.0)
        } else {
            c.clone()
        };
        let col = left.column(c)?;
        let col = if lrows.len() == left.len() {
            col.clone()
        } else {
            col.take(&lrows)
        };
        if out.has(&name) {
            bail!("merge suffixes give two columns named '{name}'");
        }
        out.set(&name, col)?;
    }
    for c in right.column_names() {
        let name = if overlap(c) {
            format!("{c}{}", suffixes.1)
        } else {
            c.clone()
        };
        if out.has(&name) {
            bail!("merge suffixes give two columns named '{name}'");
        }
        out.set(&name, right.column(c)?.take(&rrows))?;
    }
    Ok(out)
}

/// `reindex(table[column], ids)` (`core/util.py` `reindex`): the column's
/// value for each ID of `ids`, keeping the column's dtype. A missing ID
/// would give NaN upstream; it is an error here.
pub fn reindex_column(table: &Table, column: &str, ids: &[i64]) -> Result<Column> {
    let by_id = unique_positions(table, table.name())?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        match by_id.get(id) {
            Some(&r) => rows.push(r),
            None => bail!(
                "reindex({}.{column}, ...): ID {id} is not in {} (pandas would give NaN)",
                table.name(),
                table.name()
            ),
        }
    }
    Ok(table.column(column)?.take(&rows))
}

/// A column's values as labels (strings and categoricals).
pub fn labels(c: &Column, what: &str) -> Result<Vec<Option<String>>> {
    tm_expr::array::labels(c).map_err(|e| Error::new(e.message).context(what))
}

/// `astype(pd.CategoricalDtype(categories, ordered=False))` of string or
/// categorical values: each label's position, -1 (NaN) for a label that is
/// not a category, as pandas does.
pub fn to_categorical(c: &Column, categories: &[String], what: &str) -> Result<Column> {
    let l = labels(c, what)?;
    Ok(Column::Cat {
        codes: l
            .iter()
            .map(|x| {
                x.as_ref()
                    .and_then(|s| categories.iter().position(|c| c == s))
                    .map_or(-1, |p| p as i32)
            })
            .collect(),
        categories: categories.to_vec(),
        ordered: false,
    })
}

/// `astype("category")` of labels: categories are the distinct non-missing
/// labels, sorted.
pub fn infer_categorical(l: &[Option<String>]) -> Column {
    let mut cats: Vec<String> = l.iter().flatten().cloned().collect();
    cats.sort();
    cats.dedup();
    Column::Cat {
        codes: l
            .iter()
            .map(|x| {
                x.as_ref()
                    .map_or(-1, |s| cats.binary_search(s).expect("collected") as i32)
            })
            .collect(),
        categories: cats,
        ordered: false,
    }
}

/// `union_categoricals([a, b], sort_categories=True)` categories.
fn union_categories(a: &[String], b: &[String]) -> Vec<String> {
    let mut cats: Vec<String> = a.iter().chain(b).cloned().collect();
    cats.sort();
    cats.dedup();
    cats
}

/// pandas' `ensure_dtype_can_hold_na` for the dtypes tables carry.
fn can_hold_na(t: DType) -> Option<DType> {
    match t {
        DType::F16 | DType::F32 | DType::F64 | DType::Str | DType::Cat => Some(t),
        t if t.is_integer() => Some(DType::F64),
        // bool becomes object, which these tables cannot hold.
        _ => None,
    }
}

/// A column of `n` missing values of a dtype that can hold them.
fn missing(t: DType, n: usize, categories: &[String]) -> Result<Column> {
    Ok(match t {
        DType::F16 => Column::F16(vec![f32::NAN; n]),
        DType::F32 => Column::F32(vec![f32::NAN; n]),
        DType::F64 => Column::F64(vec![f64::NAN; n]),
        DType::Str => Column::Str(vec![None; n]),
        DType::Cat => Column::Cat {
            codes: vec![-1; n],
            categories: categories.to_vec(),
            ordered: false,
        },
        other => bail!("no missing value for a {other} column"),
    })
}

fn cast(c: &Column, t: DType) -> Result<Column> {
    if c.dtype() == t {
        return Ok(c.clone());
    }
    tm_expr::array::cast(c, t).map_err(|e| Error::new(e.message))
}

/// Concatenate two parts of one column, as `pd.concat([a, b])` types it.
fn concat_parts(a: &Column, b: &Column, name: &str) -> Result<Column> {
    match (a, b) {
        (
            Column::Cat {
                codes: ca,
                categories: ka,
                ordered: oa,
            },
            Column::Cat {
                codes: cb,
                categories: kb,
                ..
            },
        ) if ka == kb => {
            let mut codes = ca.clone();
            codes.extend(cb);
            return Ok(Column::Cat {
                codes,
                categories: ka.clone(),
                ordered: *oa,
            });
        }
        // Different categories, or categorical with strings: object.
        (Column::Cat { .. } | Column::Str(_), Column::Cat { .. } | Column::Str(_)) => {
            let mut l = labels(a, name)?;
            l.extend(labels(b, name)?);
            return Ok(Column::Str(l));
        }
        _ => {}
    }
    let (ta, tb) = (a.dtype(), b.dtype());
    if ta == tb {
        let mut out = a.clone();
        append(&mut out, b)?;
        return Ok(out);
    }
    let numeric = |t: DType| t.is_integer() || t.is_float();
    if !(numeric(ta) && numeric(tb)) {
        bail!(
            "concatenating {name} parts of types {ta} and {tb} (pandas gives object) is not supported"
        );
    }
    let t = tm_expr::dtype::promote(ta, tb).map_err(|e| Error::new(e.message))?;
    let mut out = cast(a, t)?;
    append(&mut out, &cast(b, t)?)?;
    Ok(out)
}

fn append(a: &mut Column, b: &Column) -> Result<()> {
    macro_rules! ext {
        ($($v:ident),*) => {
            match (a, b) {
                $((Column::$v(x), Column::$v(y)) => x.extend(y.iter().cloned()),)*
                (x, y) => bail!("cannot append a {} column to a {} column", y.dtype(), x.dtype()),
            }
        };
    }
    ext!(
        Bool, I8, I16, I32, I64, U8, U16, U32, U64, F16, F32, F64, Str
    );
    Ok(())
}

/// `pd.concat([table_df, df], sort=False)` along rows (the core of
/// `extend_table`, `core/workflow/state.py:1296`): columns of `table_df`
/// first, then new columns of `df` in its order. A column one side lacks is
/// missing (NaN) there, so its dtype becomes one that can hold NaN
/// (integers become float64, as pandas' `ensure_dtype_can_hold_na` does).
/// Categorical columns both sides have were given the union of their
/// categories first (`:1274-1287`).
pub fn concat_rows(table_df: &Table, df: &Table) -> Result<Table> {
    let mut index = table_df.index().to_vec();
    index.extend_from_slice(df.index());
    let mut out = Table::new(table_df.name(), table_df.index_name(), index);
    let mut names: Vec<String> = table_df.column_names().to_vec();
    for c in df.column_names() {
        if !table_df.has(c) {
            names.push(c.clone());
        }
    }
    for c in &names {
        let col = match (table_df.has(c), df.has(c)) {
            (true, true) => concat_parts(table_df.column(c)?, df.column(c)?, c)?,
            (true, false) | (false, true) => {
                let (present, first) = if table_df.has(c) {
                    (table_df.column(c)?, true)
                } else {
                    (df.column(c)?, false)
                };
                let n_missing = if first { df.len() } else { table_df.len() };
                let Some(t) = can_hold_na(present.dtype()) else {
                    bail!(
                        "column '{c}' ({}) is missing from one part; pandas would make it object",
                        present.dtype()
                    );
                };
                let cats = match present {
                    Column::Cat { categories, .. } => categories.clone(),
                    _ => Vec::new(),
                };
                let p = cast(present, t)?;
                let m = missing(t, n_missing, &cats)?;
                if first {
                    concat_parts(&p, &m, c)?
                } else {
                    concat_parts(&m, &p, c)?
                }
            }
            (false, false) => unreachable!("listed"),
        };
        out.set(c, col)?;
    }
    Ok(out)
}

/// `fillna("")` of a string or categorical column (the category must exist).
fn fill_empty_string(c: &Column) -> Column {
    match c {
        Column::Str(v) => Column::Str(
            v.iter()
                .map(|x| Some(x.clone().unwrap_or_default()))
                .collect(),
        ),
        Column::Cat {
            codes,
            categories,
            ordered,
        } => {
            let e = categories
                .iter()
                .position(|c| c.is_empty())
                .map(|p| p as i32);
            Column::Cat {
                codes: codes
                    .iter()
                    .map(|&k| if k < 0 { e.unwrap_or(-1) } else { k })
                    .collect(),
                categories: categories.clone(),
                ordered: *ordered,
            }
        }
        other => other.clone(),
    }
}

/// `State.extend_table(table_name, df)` along rows
/// (`core/workflow/state.py:1244-1305`): add `df` as the table when it does
/// not exist yet; otherwise check that no ID repeats (`:1260-1261`), give
/// shared categorical columns the sorted union of their categories
/// (`:1274-1287`), concatenate (`:1296`), and fill the rows of `df` with ""
/// in string columns `df` lacks and in categorical columns that have ""
/// among their categories (`:1262-1266`, `:1288-1293`, `:1298-1301`).
/// Returns the stored table.
pub fn extend_table(p: &mut Pipeline, table_name: &str, df: Table) -> Result<Table> {
    let mut df = df;
    if df.name() != table_name {
        crate::pipeline::rename_table(&mut df, table_name);
    }
    if !p.has_table(table_name) {
        p.add_table(df.clone())?;
        return Ok(df);
    }
    let mut table_df = p.dataframe(table_name)?;
    // state.py:1261
    let existing: std::collections::HashSet<i64> = table_df.index().iter().copied().collect();
    if df.index().iter().any(|id| existing.contains(id)) {
        bail!("extend_table({table_name}): new rows repeat existing IDs");
    }
    // state.py:1262-1266
    let mut missing_str: Vec<String> = table_df
        .column_names()
        .iter()
        .filter(|c| !df.has(c) && table_df.column(c).is_ok_and(|x| x.dtype() == DType::Str))
        .cloned()
        .collect();
    // state.py:1274-1293
    for c in table_df.column_names().to_vec() {
        if df.has(&c) {
            if let (Column::Cat { categories: ka, .. }, Column::Cat { categories: kb, .. }) =
                (table_df.column(&c)?.clone(), df.column(&c)?.clone())
            {
                let cats = union_categories(&ka, &kb);
                let a = to_categorical(table_df.column(&c)?, &cats, &c)?;
                let b = to_categorical(df.column(&c)?, &cats, &c)?;
                table_df.set(&c, a)?;
                df.set(&c, b)?;
            }
        } else if let Column::Cat { categories, .. } = table_df.column(&c)?
            && categories.iter().any(|k| k.is_empty())
        {
            missing_str.push(c.clone());
        }
    }
    let mut out = concat_rows(&table_df, &df)?;
    // state.py:1298-1301: fillna("") over the whole column.
    for c in &missing_str {
        let filled = fill_empty_string(out.column(c)?);
        out.set(c, filled)?;
    }
    p.add_table(out.clone())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat(codes: Vec<i32>, cats: &[&str]) -> Column {
        Column::Cat {
            codes,
            categories: cats.iter().map(|s| s.to_string()).collect(),
            ordered: false,
        }
    }

    #[test]
    fn merge_keeps_left_order_and_suffixes() {
        let mut l = Table::new("tours", "tour_id", vec![30, 10, 20]);
        l.set("person_id", Column::I64(vec![2, 1, 9])).unwrap();
        l.set("household_id", Column::I64(vec![7, 7, 8])).unwrap();
        let mut r = Table::new("persons", "person_id", vec![1, 2]);
        r.set("household_id", Column::I64(vec![7, 7])).unwrap();
        r.set("age", Column::I8(vec![40, 9])).unwrap();
        let m = merge_on_right_index(&l, "person_id", &r, ("", "_y")).unwrap();
        assert_eq!(m.index(), [30, 10]);
        assert_eq!(
            m.column_names(),
            ["person_id", "household_id", "household_id_y", "age"]
        );
        assert_eq!(m.column("age").unwrap(), &Column::I8(vec![9, 40]));
    }

    /// Dtypes as pandas 2.3 `pd.concat` gives them: an int8 column missing
    /// from the new rows becomes float64 (as `start` does at
    /// joint_tour_frequency, `docs/dtype-census.md` section 6); float32 stays
    /// float32; categoricals with equal categories stay categorical.
    #[test]
    fn concat_follows_pandas_dtypes() {
        let mut a = Table::new("tours", "tour_id", vec![1, 2]);
        a.set("start", Column::I8(vec![5, 6])).unwrap();
        a.set("f", Column::F32(vec![1.0, 2.0])).unwrap();
        a.set("t", cat(vec![0, 1], &["a", "b"])).unwrap();
        a.set("n", Column::I8(vec![1, 1])).unwrap();
        let mut b = Table::new("tours", "tour_id", vec![3]);
        b.set("t", cat(vec![1], &["a", "b"])).unwrap();
        b.set("n", Column::I64(vec![2])).unwrap();
        b.set("new", Column::I64(vec![4])).unwrap();
        let c = concat_rows(&a, &b).unwrap();
        assert_eq!(c.column_names(), ["start", "f", "t", "n", "new"]);
        assert_eq!(c.index(), [1, 2, 3]);
        match c.column("start").unwrap() {
            Column::F64(v) => assert!(v[0] == 5.0 && v[2].is_nan()),
            other => panic!("{other:?}"),
        }
        assert_eq!(c.column("f").unwrap().dtype(), DType::F32);
        assert_eq!(c.column("t").unwrap(), &cat(vec![0, 1, 1], &["a", "b"]));
        assert_eq!(c.column("n").unwrap(), &Column::I64(vec![1, 1, 2]));
        match c.column("new").unwrap() {
            Column::F64(v) => assert!(v[0].is_nan() && v[2] == 4.0),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn categoricals_convert() {
        let cats: Vec<String> = ["work", "school", "univ"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let c = to_categorical(
            &Column::Str(vec![Some("school".into()), Some("x".into()), None]),
            &cats,
            "t",
        )
        .unwrap();
        assert_eq!(c, cat(vec![1, -1, -1], &["work", "school", "univ"]));
        let i = infer_categorical(&[Some("b".into()), None, Some("a".into())]);
        assert_eq!(i, cat(vec![1, -1, 0], &["a", "b"]));
        assert_eq!(
            fill_empty_string(&cat(vec![-1, 0], &["", "x"])),
            cat(vec![0, 0], &["", "x"])
        );
    }
}

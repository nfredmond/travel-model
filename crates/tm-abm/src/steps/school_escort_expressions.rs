//! Rows of the school escorting option's preprocessors that the expression
//! evaluator (`tm-expr`) does not run, evaluated here with pandas' rules.
//!
//! `prototype_mtc_extended`'s school escorting preprocessors
//! (`school_escorting_preprocessor_outbound.csv`,
//! `school_escorting_preprocessor_inbound.csv`) and the trip mode choice
//! preprocessor row the option adds use pandas constructs the evaluator
//! has no counterpart for. Each such row is recognized here by a fixed
//! template with named parts and computed natively; every other row still
//! runs through the evaluator. A row whose text differs from the forms
//! below is not recognized and goes to the evaluator, which refuses the
//! construct by name; nothing is guessed.
//!
//! | Form | Upstream rows |
//! |---|---|
//! | `reindex(tours[(tours.F == 'V') & (tours.tour_num == N)].set_index('person_id').C, df.K)` | `school_escorting_preprocessor_outbound.csv:14-18`, `:104-108`; the same rows of `school_escorting_preprocessor_inbound.csv`, and its rows for second mandatory tours |
//! | `X.fillna(T[T.C > 0].C.mode()[0])` | `school_escorting_preprocessor_outbound.csv:30-34`; the same rows of `school_escorting_preprocessor_inbound.csv` |
//! | `df.C.fillna('').apply(lambda x: len(x.split('_')))` | `trip_mode_choice_annotate_trips_preprocessor.csv:95` of `prototype_mtc_extended` |
//!
//! Utility rows of the three school escorting specs compare an absolute
//! difference with a constant, `(np.abs(A) > K)`, and the evaluator has no
//! `np.abs`. [`utility_expression`] rewrites each such term as
//! `(((A) > K) | ((-(A)) > K))`, which is the same test for every value:
//! negation is exact in floating point, so `-(A)` is `A` with its sign
//! flipped, and NaN fails both comparisons as it fails `np.abs(NaN) > K`.
//! The terms are in `school_escorting_outbound.csv:13-18`, `:25-33`,
//! `school_escorting_inbound.csv:13-18`, and
//! `school_escorting_outbound_cond.csv:13-18`, `:25-33`.
//!
//! Four more utility rows run in an equivalent form ([`REWRITTEN_ROWS`]):
//!
//! - Two rows, in all three school escorting specs, take a remainder (`%`)
//!   in pandas' expression dialect, which the evaluator does not take
//!   there. They run in their `@` (Python) form: every name is a column of
//!   the interaction frame and every operator is inside parentheses, so the
//!   two forms give the same values.
//! - The two rows the option adds to `tour_mode_choice.csv` read
//!   `df.get('num_escortees', 0)` through `np.where(np.isnan(x), 0, x)`,
//!   which is `x.fillna(0)` when the column exists and 0 when it does not
//!   (`np.isnan(0)` is false). They run as `(df.num_escortees.fillna(0) if
//!   'num_escortees' in df.columns else 0)`, compared with the same bound.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::eval::Interp;
use tm_expr::value::Frame;
use tm_expr::{EvalError, Series, Value};

type R<T> = std::result::Result<T, EvalError>;

/// A recognized row.
#[derive(Clone, Debug, PartialEq)]
pub enum Native {
    /// `reindex(tours[(tours.<filter> == '<value>') & (tours.tour_num ==
    /// <tour_num>)].set_index('person_id').<column>, df.<key>)`: the column
    /// of each person's tour of that type or category and number, by
    /// person ID.
    FirstTourColumn {
        filter: String,
        value: String,
        tour_num: i64,
        column: String,
        key: String,
    },
    /// `<name>.fillna(<table>[<table>.<column> > 0].<column>.mode()[0])`:
    /// missing values replaced by the most common positive value of the
    /// column (the smallest, when several are equally common).
    FillWithMode {
        name: String,
        table: String,
        column: String,
    },
    /// `df.<column>.fillna('').apply(lambda x: len(x.split('_')))`: the
    /// number of `_`-separated parts of each value, 1 for a missing or
    /// empty one.
    SplitCount { column: String },
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Match `text` against `template`, where each `{}` stands for a name
/// (letters, digits, underscores) or, when `quoted` lists its position, any
/// text without a quote. Returns the parts in order.
fn match_template(text: &str, template: &str) -> Option<Vec<String>> {
    let pieces: Vec<&str> = template.split("{}").collect();
    let mut rest = text.strip_prefix(pieces[0])?;
    let mut parts = Vec::new();
    for (i, piece) in pieces.iter().enumerate().skip(1) {
        // The part runs to the next occurrence of the following literal
        // (or to the end for the last part).
        let end = if piece.is_empty() {
            if i + 1 == pieces.len() {
                rest.len()
            } else {
                return None;
            }
        } else {
            rest.find(piece)?
        };
        let part = &rest[..end];
        if !is_name(part) {
            return None;
        }
        parts.push(part.to_string());
        rest = &rest[end + piece.len()..];
    }
    rest.is_empty().then_some(parts)
}

/// The form a row's expression takes, if it is one of the forms above.
pub fn recognize(expression: &str) -> Option<Native> {
    let e = expression.trim();
    let t = "reindex(tours[(tours.{} == '{}') & (tours.tour_num == {})].set_index('person_id').{}, df.{})";
    if let Some(p) = match_template(e, t)
        && let Ok(tour_num) = p[2].parse::<i64>()
    {
        return Some(Native::FirstTourColumn {
            filter: p[0].clone(),
            value: p[1].clone(),
            tour_num,
            column: p[3].clone(),
            key: p[4].clone(),
        });
    }
    let t = "df.{}.fillna('').apply(lambda x: len(x.split('_')))";
    if let Some(p) = match_template(e, t) {
        return Some(Native::SplitCount {
            column: p[0].clone(),
        });
    }
    let t = "{}.fillna({}[{}.{} > 0].{}.mode()[0])";
    if let Some(p) = match_template(e, t)
        && p[1] == p[2]
        && p[3] == p[4]
    {
        return Some(Native::FillWithMode {
            name: p[0].clone(),
            table: p[1].clone(),
            column: p[3].clone(),
        });
    }
    None
}

/// Utility rows and the equivalent form they run in (see the module
/// documentation): `util_cars_lt_workers_rs` and `util_cars_lt_workers_pe`
/// of `school_escorting_outbound.csv`, `school_escorting_inbound.csv`, and
/// `school_escorting_outbound_cond.csv`; `util_one_or_more_school_escort`
/// and `util_two_or_more_school_escort` of the option's
/// `tour_mode_choice.csv` (`prototype_mtc_extended/configs/tour_mode_choice.csv:346-347`).
pub const REWRITTEN_ROWS: [(&str, &str); 4] = [
    (
        "(auto_ownership < num_workers) & ((chauf1 % 2 == 1) | (chauf2 % 2 == 1) | (chauf3 % 2 == 1))",
        "@(df.auto_ownership < df.num_workers) & ((df.chauf1 % 2 == 1) | (df.chauf2 % 2 == 1) | (df.chauf3 % 2 == 1))",
    ),
    (
        "(auto_ownership < num_workers) & ((chauf1 % 2 == 0) | (chauf2 % 2 == 0) | (chauf3 % 2 == 0))",
        "@(df.auto_ownership < df.num_workers) & ((df.chauf1 % 2 == 0) | (df.chauf2 % 2 == 0) | (df.chauf3 % 2 == 0))",
    ),
    (
        "@(np.where(np.isnan(df.get('num_escortees', 0)), 0 , df.get('num_escortees', 0)) >= 1)",
        "@((df.num_escortees.fillna(0) if 'num_escortees' in df.columns else 0) >= 1)",
    ),
    (
        "@(np.where(np.isnan(df.get('num_escortees', 0)), 0 , df.get('num_escortees', 0)) >= 2)",
        "@((df.num_escortees.fillna(0) if 'num_escortees' in df.columns else 0) >= 2)",
    ),
];

/// Find the parenthesis closing the one opened just before `from`.
fn closing(s: &str, from: usize) -> Option<usize> {
    let mut depth = 1i32;
    for (i, ch) in s[from..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(from + i);
                }
            }
            '\'' | '"' => return None,
            _ => {}
        }
    }
    None
}

/// A utility row's expression as the evaluator takes it: the `@` form of
/// one of [`REWRITTEN_ROWS`], or the row with each `(np.abs(A) > K)` term, where `K`
/// is a name or number, written as `(((A) > K) | ((-(A)) > K))` (see the
/// module documentation). A row with `np.abs` in any other form is left as
/// it is, and the evaluator refuses it by name.
pub fn utility_expression(expression: &str) -> std::borrow::Cow<'_, str> {
    if let Some((_, python)) = REWRITTEN_ROWS
        .iter()
        .find(|(upstream, _)| *upstream == expression.trim())
    {
        return std::borrow::Cow::Borrowed(python);
    }
    const OPEN: &str = "(np.abs(";
    if !expression.contains(OPEN) {
        return std::borrow::Cow::Borrowed(expression);
    }
    let mut out = String::new();
    let mut rest = expression;
    while let Some(at) = rest.find(OPEN) {
        let inner_start = at + OPEN.len();
        let Some(inner_end) = closing(rest, inner_start) else {
            return std::borrow::Cow::Borrowed(expression);
        };
        let a = &rest[inner_start..inner_end];
        let after = &rest[inner_end + 1..];
        let Some(k_text) = after.strip_prefix(" > ") else {
            return std::borrow::Cow::Borrowed(expression);
        };
        let Some(k_end) = k_text.find(')') else {
            return std::borrow::Cow::Borrowed(expression);
        };
        let k = &k_text[..k_end];
        if !(is_name(k) || k.parse::<f64>().is_ok()) {
            return std::borrow::Cow::Borrowed(expression);
        }
        out.push_str(&rest[..at]);
        out.push_str(&format!("((({a}) > {k}) | ((-({a})) > {k}))"));
        rest = &k_text[k_end + 1..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

fn table<'a>(tables: &'a [(String, Rc<Frame>)], name: &str) -> R<&'a Rc<Frame>> {
    tables
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, f)| f)
        .ok_or_else(|| EvalError::name(name))
}

fn column<'a>(f: &'a Frame, name: &str, what: &str) -> R<&'a Column> {
    f.column(name).ok_or_else(|| {
        EvalError::type_error(format!("KeyError: '{name}' is not a column of {what}"))
    })
}

fn labels(c: &Column, what: &str) -> R<Vec<Option<String>>> {
    tm_expr::array::labels(c).map_err(|e| EvalError::type_error(format!("{what}: {}", e.message)))
}

/// Keys as pandas matches them against an integer index: integers, and
/// floats equal to an integer; NaN matches nothing.
fn keys(c: &Column, what: &str) -> R<Vec<Option<i64>>> {
    if let Some(v) = c.to_i64() {
        return Ok(v.into_iter().map(Some).collect());
    }
    match c.to_f64() {
        Some(v) => Ok(v
            .into_iter()
            .map(|x| (x.is_finite() && x.fract() == 0.0).then_some(x as i64))
            .collect()),
        None => Err(EvalError::type_error(format!(
            "{what} is not a numeric key column"
        ))),
    }
}

/// `series1.reindex(keys)`: the source dtype when every key is found,
/// otherwise float64 with NaN for numbers, NaN codes for categoricals, and
/// missing strings.
fn reindex(c: &Column, rows: &[Option<usize>]) -> R<Column> {
    if rows.iter().all(Option::is_some) {
        let pos: Vec<usize> = rows.iter().map(|r| r.expect("checked")).collect();
        return Ok(c.take(&pos));
    }
    Ok(match c {
        Column::Cat {
            codes,
            categories,
            ordered,
        } => Column::Cat {
            codes: rows.iter().map(|r| r.map_or(-1, |i| codes[i])).collect(),
            categories: categories.clone(),
            ordered: *ordered,
        },
        Column::Str(v) => Column::Str(rows.iter().map(|r| r.and_then(|i| v[i].clone())).collect()),
        other => {
            let Some(v) = other.to_f64() else {
                return Err(EvalError::unsupported(format!(
                    "reindex of a {} column with missing keys",
                    other.dtype()
                )));
            };
            Column::F64(rows.iter().map(|r| r.map_or(f64::NAN, |i| v[i])).collect())
        }
    })
}

/// Evaluate a recognized row over `df`, with the preprocessor's tables;
/// `interp` holds the names earlier rows bound.
pub fn eval(
    n: &Native,
    df: &Rc<Frame>,
    tables: &[(String, Rc<Frame>)],
    interp: &mut Interp<'_>,
) -> R<Value> {
    let index = df.index.clone();
    match n {
        Native::FirstTourColumn {
            filter,
            value,
            tour_num,
            column: col,
            key,
        } => {
            let tours = table(tables, "tours")?;
            let f = labels(column(tours, filter, "tours")?, filter)?;
            let num = column(tours, "tour_num", "tours")?
                .to_i64()
                .ok_or_else(|| EvalError::type_error("tours.tour_num is not an integer column"))?;
            let person = column(tours, "person_id", "tours")?
                .to_i64()
                .ok_or_else(|| EvalError::type_error("tours.person_id is not an integer column"))?;
            let mut row_of: HashMap<i64, usize> = HashMap::new();
            let mut rows = Vec::new();
            for i in 0..tours.len() {
                if f[i].as_deref() == Some(value.as_str()) && num[i] == *tour_num {
                    // reindex needs a unique index.
                    if row_of.insert(person[i], rows.len()).is_some() {
                        return Err(EvalError::type_error(format!(
                            "cannot reindex on an axis with duplicate labels (person {})",
                            person[i]
                        )));
                    }
                    rows.push(i);
                }
            }
            let source = column(tours, col, "tours")?.take(&rows);
            let k = keys(column(df, key, "df")?, key)?;
            let at: Vec<Option<usize>> = k
                .iter()
                .map(|x| x.and_then(|x| row_of.get(&x).copied()))
                .collect();
            Ok(Value::Array(Series::new(
                reindex(&source, &at)?,
                Some(index),
            )))
        }
        Native::FillWithMode {
            name,
            table: t,
            column: col,
        } => {
            // Series.mode (pandas/core/algorithms.py `mode`): the most
            // common values, NaN dropped, sorted; [0] takes the smallest.
            let frame = table(tables, t)?;
            let c = column(frame, col, t)?;
            let v = c.to_i64().ok_or_else(|| {
                EvalError::unsupported(format!("mode of {t}.{col}, a {} column", c.dtype()))
            })?;
            let mut counts: HashMap<i64, usize> = HashMap::new();
            for x in v.into_iter().filter(|&x| x > 0) {
                *counts.entry(x).or_default() += 1;
            }
            let Some(best) = counts.values().copied().max() else {
                return Err(EvalError::type_error(format!(
                    "IndexError: {t}.{col} has no value above 0, so mode()[0] fails"
                )));
            };
            let mode = counts
                .iter()
                .filter(|(_, n)| **n == best)
                .map(|(&k, _)| k)
                .min()
                .expect("a mode");
            interp.eval_str(&format!("{name}.fillna({mode})"))
        }
        Native::SplitCount { column: col } => {
            let l = labels(column(df, col, "df")?, col)?;
            let n: Vec<i64> = l
                .iter()
                .map(|v| v.as_deref().unwrap_or("").split('_').count() as i64)
                .collect();
            Ok(Value::Array(Series::new(Column::I64(n), Some(index))))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_absolute_differences() {
        let e = "@(df.bundle1 > 0) & (np.abs(df.a - df.b) > max_bin) & (np.abs(df.c + ((df.d + df.e) / m) - df.f) > 1)";
        assert_eq!(
            utility_expression(e),
            "@(df.bundle1 > 0) & (((df.a - df.b) > max_bin) | ((-(df.a - df.b)) > max_bin)) & (((df.c + ((df.d + df.e) / m) - df.f) > 1) | ((-(df.c + ((df.d + df.e) / m) - df.f)) > 1))"
        );
        // Other forms stay as they are.
        assert_eq!(utility_expression("np.abs(x)"), "np.abs(x)");
        assert_eq!(utility_expression("(np.abs(x) < k)"), "(np.abs(x) < k)");
        assert_eq!(utility_expression("(x > 1)"), "(x > 1)");
    }

    #[test]
    fn recognizes_first_tour_rows() {
        let e = "reindex(tours[(tours.tour_type == 'school') & (tours.tour_num == 1)].set_index('person_id').start, df.child_id1)";
        assert_eq!(
            recognize(e),
            Some(Native::FirstTourColumn {
                filter: "tour_type".into(),
                value: "school".into(),
                tour_num: 1,
                column: "start".into(),
                key: "child_id1".into()
            })
        );
        let e = "reindex(tours[(tours.tour_category == 'mandatory') & (tours.tour_num == 1)].set_index('person_id').end, df.chauf_id2)";
        assert!(matches!(
            recognize(e),
            Some(Native::FirstTourColumn { ref value, ref key, .. }) if value == "mandatory" && key == "chauf_id2"
        ));
        assert!(matches!(
            recognize(
                "reindex(tours[(tours.tour_category == 'mandatory') & (tours.tour_num == 2)].set_index('person_id').end, df.chauf_id1)"
            ),
            Some(Native::FirstTourColumn { tour_num: 2, .. })
        ));
        // A different filter is not this form.
        assert_eq!(
            recognize(
                "reindex(tours[(tours.tour_num == 2)].set_index('person_id').start, df.child_id1)"
            ),
            None
        );
        assert_eq!(recognize("reindex(persons.ptype, df.chauf_id1)"), None);
        assert_eq!(
            recognize(
                "school_location_child1.fillna(persons[persons.school_zone_id > 0].school_zone_id.mode()[0])"
            ),
            Some(Native::FillWithMode {
                name: "school_location_child1".into(),
                table: "persons".into(),
                column: "school_zone_id".into()
            })
        );
        assert_eq!(
            recognize("df.escort_participants.fillna('').apply(lambda x: len(x.split('_')))"),
            Some(Native::SplitCount {
                column: "escort_participants".into()
            })
        );
        // The filter and the mode must read the same column.
        assert_eq!(
            recognize("x.fillna(persons[persons.school_zone_id > 0].workplace_zone_id.mode()[0])"),
            None
        );
    }
}

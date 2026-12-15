//! pandas, NumPy, Python, and ActivitySim functions and methods.
//!
//! Each function mirrors the named upstream function for the inputs the
//! specs give it. Anything outside that is an "unsupported" error that names
//! the construct.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use tm_core::table::{Column, DType};

use crate::array::{self, UFunc};
use crate::ast::CmpOp;
use crate::dtype::{self, Operand};
use crate::error::{EvalError, Result, type_err, unsupported};
use crate::eval::{self, Interp, iterate, to_column, wrap};
use crate::host::SkimKey;
use crate::numexpr;
use crate::value::{
    Builtin, Dict, Frame, Func, GroupBy, GroupSource, Index, Module, Series, SkimWrapper, Value,
    key_eq,
};

type Kwargs = Vec<(String, Value)>;

/// Arguments bound to parameter names, Python style.
struct Args {
    values: Vec<Option<Value>>,
    names: &'static [&'static str],
}

impl Args {
    fn bind(
        what: &str,
        names: &'static [&'static str],
        args: Vec<Value>,
        kwargs: Kwargs,
    ) -> Result<Args> {
        if args.len() > names.len() {
            return type_err(format!(
                "{what} takes at most {} arguments ({} given)",
                names.len(),
                args.len()
            ));
        }
        let mut values: Vec<Option<Value>> = vec![None; names.len()];
        for (i, a) in args.into_iter().enumerate() {
            values[i] = Some(a);
        }
        for (k, v) in kwargs {
            match names.iter().position(|n| *n == k) {
                Some(i) => {
                    if values[i].is_some() {
                        return type_err(format!("{what} got multiple values for argument '{k}'"));
                    }
                    values[i] = Some(v);
                }
                None => return unsupported(format!("keyword argument '{k}' to {what}")),
            }
        }
        Ok(Args { values, names })
    }

    fn get(&self, name: &str) -> Option<&Value> {
        let i = self
            .names
            .iter()
            .position(|n| *n == name)
            .expect("known parameter");
        match &self.values[i] {
            Some(Value::None) | None => None,
            Some(v) => Some(v),
        }
    }

    fn req(&self, name: &str) -> Result<&Value> {
        self.get(name)
            .ok_or_else(|| EvalError::type_error(format!("missing required argument '{name}'")))
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Elements of a column as Python scalars (what iterating a Series gives).
pub fn column_values(c: &Column) -> Vec<Value> {
    match c {
        Column::Bool(v) => v.iter().map(|&x| Value::Bool(x)).collect(),
        Column::F64(v) => v.iter().map(|&x| Value::Float(x)).collect(),
        Column::F32(v) | Column::F16(v) => v.iter().map(|&x| Value::Float(f64::from(x))).collect(),
        Column::Str(v) => v
            .iter()
            .map(|x| x.as_deref().map_or(Value::None, Value::str))
            .collect(),
        Column::Cat { .. } => array::labels(c)
            .expect("categorical labels")
            .into_iter()
            .map(|x| x.as_deref().map_or(Value::None, Value::str))
            .collect(),
        other => other.to_i64().map_or_else(
            || {
                other
                    .to_f64()
                    .unwrap_or_default()
                    .into_iter()
                    .map(Value::Float)
                    .collect()
            },
            |v| v.into_iter().map(Value::Int).collect(),
        ),
    }
}

fn as_series(v: &Value, what: &str) -> Result<Series> {
    match v {
        Value::Array(s) => Ok(s.clone()),
        Value::Index(ix) => Ok(Series::array(Column::I64(ix.values.clone()))),
        other => type_err(format!(
            "{what}: expected a Series or array, found {}",
            other.type_name()
        )),
    }
}

/// Labels to look up in an integer index. Float labels match by value
/// (pandas' `get_indexer` compares 5.0 equal to 5); a NaN or fractional label
/// matches nothing (`None`).
fn labels_of(v: &Value) -> Result<Vec<Option<i64>>> {
    let from_floats = |f: Vec<f64>| -> Vec<Option<i64>> {
        f.into_iter()
            .map(|x| {
                if x.is_finite() && x.fract() == 0.0 {
                    Some(x as i64)
                } else {
                    None
                }
            })
            .collect()
    };
    match v {
        Value::Index(ix) => Ok(ix.values.iter().map(|&x| Some(x)).collect()),
        Value::Array(s) => match s.data.to_i64() {
            Some(v) => Ok(v.into_iter().map(Some).collect()),
            None if s.dtype().is_float() => Ok(from_floats(array::f64s(&s.data)?)),
            // An empty object column (pandas types the columns of an empty
            // `DataFrame(columns=...)` as object) holds no labels.
            None if s.is_empty() => Ok(Vec::new()),
            None => unsupported(format!("labels of type {}", s.dtype())),
        },
        Value::List(items) | Value::Tuple(items) => items
            .iter()
            .map(|x| match x {
                Value::Int(i) => Ok(Some(*i)),
                Value::Bool(b) => Ok(Some(i64::from(*b))),
                Value::Float(f) => Ok(from_floats(vec![*f])[0]),
                other => unsupported(format!("label {other}")),
            })
            .collect(),
        Value::Int(i) => Ok(vec![Some(*i)]),
        other => unsupported(format!("labels from a {}", other.type_name())),
    }
}

/// Labels that must all be integers (to become a new index).
fn int_labels(v: &Value) -> Result<Vec<i64>> {
    labels_of(v)?
        .into_iter()
        .map(|x| {
            x.ok_or_else(|| EvalError::unsupported("a reindexed result with a float or NaN index"))
        })
        .collect()
}

fn dtype_arg(v: &Value) -> Result<DType> {
    match v {
        Value::DType(t) => Ok(*t),
        Value::Str(s) => Ok(match s.as_ref() {
            "int" | "int64" => DType::I64,
            "int8" => DType::I8,
            "int16" => DType::I16,
            "int32" => DType::I32,
            "uint8" => DType::U8,
            "uint16" => DType::U16,
            "uint32" => DType::U32,
            "uint64" => DType::U64,
            "float" | "float64" => DType::F64,
            "float32" => DType::F32,
            "float16" => DType::F16,
            "bool" => DType::Bool,
            "str" | "object" => DType::Str,
            "category" => DType::Cat,
            other => return unsupported(format!("dtype '{other}'")),
        }),
        other => unsupported(format!("dtype given as {}", other.type_name())),
    }
}

/// Positions of `labels` in a unique index; `None` for a missing label.
fn label_positions(index: &Index, labels: &[Option<i64>]) -> Result<Vec<Option<usize>>> {
    let mut map: HashMap<i64, usize> = HashMap::with_capacity(index.len());
    for (p, &v) in index.values.iter().enumerate() {
        if map.insert(v, p).is_some() {
            return type_err("cannot reindex on an axis with duplicate labels");
        }
    }
    Ok(labels
        .iter()
        .map(|l| l.and_then(|l| map.get(&l).copied()))
        .collect())
}

/// Take rows by optional position; missing rows become NaN (pandas
/// upcasts integers to float64 to hold it).
fn take_optional(c: &Column, pos: &[Option<usize>]) -> Result<Column> {
    if pos.iter().all(Option::is_some) {
        let p: Vec<usize> = pos.iter().map(|x| x.expect("checked")).collect();
        return Ok(c.take(&p));
    }
    Ok(match c {
        Column::F64(v) => Column::F64(pos.iter().map(|p| p.map_or(f64::NAN, |i| v[i])).collect()),
        Column::F32(v) => Column::F32(pos.iter().map(|p| p.map_or(f32::NAN, |i| v[i])).collect()),
        Column::F16(v) => Column::F16(pos.iter().map(|p| p.map_or(f32::NAN, |i| v[i])).collect()),
        Column::Str(v) => Column::Str(pos.iter().map(|p| p.and_then(|i| v[i].clone())).collect()),
        Column::Cat {
            codes,
            categories,
            ordered,
        } => Column::Cat {
            codes: pos.iter().map(|p| p.map_or(-1, |i| codes[i])).collect(),
            categories: categories.clone(),
            ordered: *ordered,
        },
        Column::Bool(_) => {
            return unsupported(
                "reindexing a boolean Series with missing labels (pandas gives object dtype)",
            );
        }
        other => {
            let v = array::f64s(other)?;
            Column::F64(pos.iter().map(|p| p.map_or(f64::NAN, |i| v[i])).collect())
        }
    })
}

/// `Series.reindex(labels)`: values at the labels, NaN where missing.
pub fn reindex_values(s: &Series, labels: &[Option<i64>]) -> Result<Column> {
    let index = s
        .index
        .as_ref()
        .ok_or_else(|| EvalError::type_error("reindex needs a Series with an index"))?;
    let pos = label_positions(index, labels)?;
    take_optional(&s.data, &pos)
}

/// Can a column of `t` hold the Python number `v` without loss
/// (`pandas.core.dtypes.cast.np_can_hold_element`)?
fn can_hold_scalar(t: DType, v: &Value) -> bool {
    match (t, v) {
        (DType::Bool, Value::Bool(_)) => true,
        (DType::Bool, _) => false,
        (t, Value::Bool(_)) if t.is_integer() || t.is_float() => false,
        (t, Value::Int(i)) if t.is_integer() => array::weak_scalar(*i as f64, true, *i, t).is_ok(),
        (t, Value::Float(f)) if t.is_integer() => {
            f.fract() == 0.0 && f.is_finite() && array::weak_scalar(*f, true, *f as i64, t).is_ok()
        }
        (DType::F64, Value::Int(_) | Value::Float(_)) => true,
        (t, Value::Int(i)) if t.is_float() => {
            let c = array::cast(&Column::I64(vec![*i]), t).expect("float cast");
            array::f64s(&c).expect("float")[0] == *i as f64
        }
        (t, Value::Float(f)) if t.is_float() => {
            if f.is_nan() {
                return true;
            }
            let c = array::cast(&Column::F64(vec![*f]), t).expect("float cast");
            array::f64s(&c).expect("float")[0] == *f
        }
        _ => false,
    }
}

/// The dtype pandas moves to when a column of `t` must hold scalar `v`
/// (`pandas.core.dtypes.cast.find_result_type`).
fn upcast_for_scalar(t: DType, v: &Value) -> Result<DType> {
    if t.is_integer() {
        return match v {
            Value::Int(i) => {
                // np.result_type(dtype, int) under NEP 50 keeps the dtype when it
                // fits; pandas widens to hold the value.
                for cand in [DType::I8, DType::I16, DType::I32, DType::I64] {
                    if array::weak_scalar(*i as f64, true, *i, cand).is_ok() {
                        return dtype::promote(t, cand);
                    }
                }
                Ok(DType::F64)
            }
            Value::Float(f) if f.fract() == 0.0 && f.is_finite() => {
                upcast_for_scalar(t, &Value::Int(*f as i64))
            }
            Value::Float(_) => Ok(DType::F64),
            _ => unsupported(format!("filling a {t} Series with {}", v.type_name())),
        };
    }
    if t.is_float() {
        return match v {
            Value::Int(_) | Value::Float(_) => Ok(DType::F64),
            _ => unsupported(format!("filling a {t} Series with {}", v.type_name())),
        };
    }
    unsupported(format!(
        "filling a {t} Series with {} (pandas gives object dtype)",
        v.type_name()
    ))
}

/// `Series.where` on a categorical with a string `other`
/// (`pandas/core/internals/blocks.py`, `EABackedBlock.where`): nothing to
/// replace keeps the column as is; a value already among the categories is
/// set by code; a new value makes `Categorical._where` raise, and pandas
/// falls back to object dtype.
fn categorical_where(s: &Series, cond: &[bool], other: &str) -> Result<Series> {
    let Column::Cat {
        codes,
        categories,
        ordered,
    } = &s.data
    else {
        unreachable!()
    };
    if cond.iter().all(|&c| c) {
        return Ok(s.clone());
    }
    if let Some(k) = categories.iter().position(|c| c == other) {
        let codes = codes
            .iter()
            .zip(cond)
            .map(|(&x, &c)| if c { x } else { k as i32 })
            .collect();
        return Ok(s.with_data(Column::Cat {
            codes,
            categories: categories.clone(),
            ordered: *ordered,
        }));
    }
    let labels = array::labels(&s.data)?;
    Ok(s.with_data(Column::Str(
        labels
            .into_iter()
            .zip(cond)
            .map(|(l, &c)| if c { l } else { Some(other.to_string()) })
            .collect(),
    )))
}

/// pandas `Series.where(cond, other)` with a scalar or array `other`.
fn series_where(s: &Series, cond: &[bool], other: &Value) -> Result<Series> {
    if cond.len() != s.len() {
        return type_err("where: condition length does not match");
    }
    let t = s.dtype();
    if let (DType::Cat, Value::Str(o)) = (t, other) {
        return categorical_where(s, cond, o);
    }
    let out_t = match other {
        Value::Array(o) => {
            let ot = o.dtype();
            if ot == t {
                t
            } else if t.is_float() || t.is_integer() {
                // pandas checks whether the other values fit losslessly.
                let casted = array::cast(&o.data, t);
                let fits = match casted {
                    Ok(c) => {
                        array::f64s(&c)? == array::f64s(&o.data)?
                            || array::f64s(&c)?
                                .iter()
                                .zip(array::f64s(&o.data)?)
                                .all(|(a, b)| a == &b || (a.is_nan() && b.is_nan()))
                    }
                    Err(_) => false,
                };
                if fits { t } else { dtype::promote(t, ot)? }
            } else if t == DType::Str || t == DType::Cat {
                return unsupported("Series.where on strings with an array other");
            } else {
                dtype::promote(t, ot)?
            }
        }
        Value::Str(_) | Value::None if matches!(t, DType::Str) => DType::Str,
        v if v.as_py_number().is_some() => {
            if can_hold_scalar(t, v) {
                t
            } else {
                upcast_for_scalar(t, v)?
            }
        }
        other => {
            return unsupported(format!(
                "Series.where with other of type {}",
                other.type_name()
            ));
        }
    };
    let other_col = match other {
        Value::Array(o) => o.data.clone(),
        Value::Str(x) => Column::Str(vec![Some(x.to_string())]),
        Value::None => Column::Str(vec![None]),
        v => to_column(v, out_t)?,
    };
    let data = array::select(cond, &s.data, &other_col, out_t)?;
    Ok(s.with_data(data))
}

/// NumPy string choices use the same label representation as period
/// skims. Width metadata on fixed-width unicode arrays is not retained.
fn text_choice(v: &Value) -> Option<std::borrow::Cow<'_, Column>> {
    use std::borrow::Cow;
    match v {
        Value::Str(label) => Some(Cow::Owned(Column::Str(vec![Some(label.to_string())]))),
        Value::Array(s) if matches!(s.dtype(), DType::Str | DType::Cat) => {
            Some(Cow::Borrowed(&s.data))
        }
        Value::Scalar(c @ Column::Str(_)) => Some(Cow::Borrowed(c)),
        _ => None,
    }
}

fn bool_values(v: &Value, n: usize) -> Result<Vec<bool>> {
    match v {
        Value::Array(s) => match &s.data {
            Column::Bool(b) => Ok(b.clone()),
            other => array::bools(other),
        },
        Value::Bool(b) => Ok(vec![*b; n]),
        Value::Scalar(c) => Ok(vec![array::bools(c)?[0]; n]),
        other => type_err(format!(
            "expected a boolean condition, found {}",
            other.type_name()
        )),
    }
}

/// Kahan-compensated sum in f64, as pandas' `group_sum` does
/// (`pandas/_libs/groupby.pyx`).
fn kahan_f64(values: impl Iterator<Item = f64>) -> f64 {
    let (mut sum, mut comp) = (0.0f64, 0.0f64);
    for v in values {
        if v.is_nan() {
            continue;
        }
        let y = v - comp;
        let t = sum + y;
        comp = t - sum - y;
        if comp.is_nan() {
            comp = 0.0;
        }
        sum = t;
    }
    sum
}

fn kahan_f32(values: impl Iterator<Item = f32>) -> f32 {
    let (mut sum, mut comp) = (0.0f32, 0.0f32);
    for v in values {
        if v.is_nan() {
            continue;
        }
        let y = v - comp;
        let t = sum + y;
        comp = t - sum - y;
        if comp.is_nan() {
            comp = 0.0;
        }
        sum = t;
    }
    sum
}

// ---------------------------------------------------------------------------
// attributes and subscripts
// ---------------------------------------------------------------------------

const FRAME_METHODS: &[&str] = &[
    "query",
    "groupby",
    "merge",
    "reset_index",
    "rename",
    "sort_index",
    "drop_duplicates",
    "copy",
    "get",
    "set_index",
    "isin",
    "sum",
    "any",
    "all",
    "unstack",
    "stack",
    "apply",
    "astype",
    "fillna",
];

pub fn get_attr(me: &mut Interp<'_>, v: &Value, attr: &str) -> Result<Value> {
    let bound = || {
        Ok(Value::Func(Rc::new(Func::Method(
            v.clone(),
            attr.to_string(),
        ))))
    };
    match v {
        Value::Module(Module::Numpy) => numpy_attr(attr),
        Value::Module(Module::Pandas) => match attr {
            "cut" | "isnull" | "isna" | "notnull" | "notna" | "Series" | "concat" | "merge" => {
                Ok(Value::builtin(Builtin::Pd(pd_name(attr))))
            }
            other => unsupported(format!("pd.{other}")),
        },
        Value::Frame(f) => match attr {
            "index" => Ok(Value::Index(f.index.clone())),
            "columns" => Ok(Value::list(f.names.iter().map(|n| Value::str(n)).collect())),
            "empty" => Ok(Value::Bool(f.is_empty())),
            a if FRAME_METHODS.contains(&a) => bound(),
            a => match f.series(a) {
                Some(s) => Ok(Value::Array(s)),
                None => type_err(format!("'DataFrame' object has no attribute '{a}'")),
            },
        },
        Value::Array(s) => match attr {
            "values" => Ok(Value::array(s.data.clone())),
            "index" => match &s.index {
                Some(ix) => Ok(Value::Index(ix.clone())),
                None => type_err("'numpy.ndarray' object has no attribute 'index'"),
            },
            "empty" => Ok(Value::Bool(s.is_empty())),
            "dtype" => Ok(Value::DType(s.dtype())),
            "str" if s.is_series() && matches!(s.dtype(), DType::Str | DType::Cat) => {
                Ok(Value::StringMethods(Rc::new(s.clone())))
            }
            "str" => type_err(".str requires a string or categorical Series"),
            "cat" | "dt" | "loc" | "iloc" | "at" | "iat" => unsupported(format!("Series.{attr}")),
            _ => bound(),
        },
        Value::Index(ix) => match attr {
            "values" => Ok(Value::array(Column::I64(ix.values.clone()))),
            "name" => Ok(ix.name.as_deref().map_or(Value::None, Value::str)),
            _ => bound(),
        },
        Value::Dict(_)
        | Value::Str(_)
        | Value::List(_)
        | Value::Skim(_)
        | Value::SkimDict
        | Value::StringMethods(_)
        | Value::GroupBy(_) => bound(),
        Value::Host(obj) => {
            let _ = me;
            Ok(Value::Func(Rc::new(Func::Method(
                Value::Host(obj.clone()),
                attr.to_string(),
            ))))
        }
        other => type_err(format!(
            "'{}' object has no attribute '{attr}'",
            other.type_name()
        )),
    }
}

fn pd_name(attr: &str) -> &'static str {
    match attr {
        "cut" => "cut",
        "isnull" | "isna" => "isnull",
        "notnull" | "notna" => "notnull",
        "Series" => "Series",
        "concat" => "concat",
        _ => "merge",
    }
}

fn numpy_attr(attr: &str) -> Result<Value> {
    const FUNCS: &[&str] = &[
        "where",
        "minimum",
        "maximum",
        "log",
        "exp",
        "log1p",
        "sqrt",
        "isnan",
        "abs",
        "absolute",
        "clip",
        "logical_and",
        "logical_or",
        "logical_not",
        "array",
        "asarray",
        "ceil",
        "floor",
        "round",
        "fmin",
        "fmax",
        "power",
        "isin",
        "select",
        "zeros",
        "ones",
        "full",
        "nan_to_num",
        "sign",
    ];
    if let Some(f) = FUNCS.iter().find(|f| **f == attr) {
        return Ok(Value::builtin(Builtin::Np(f)));
    }
    Ok(match attr {
        "nan" | "NaN" | "NAN" => Value::Float(f64::NAN),
        "inf" | "Inf" | "infty" => Value::Float(f64::INFINITY),
        "pi" => Value::Float(std::f64::consts::PI),
        "e" => Value::Float(std::f64::consts::E),
        "int8" => Value::DType(DType::I8),
        "int16" => Value::DType(DType::I16),
        "int32" => Value::DType(DType::I32),
        "int64" | "int_" => Value::DType(DType::I64),
        "uint8" => Value::DType(DType::U8),
        "uint16" => Value::DType(DType::U16),
        "uint32" => Value::DType(DType::U32),
        "uint64" => Value::DType(DType::U64),
        "float16" => Value::DType(DType::F16),
        "float32" => Value::DType(DType::F32),
        "float64" | "float_" | "double" => Value::DType(DType::F64),
        "bool_" | "bool" => Value::DType(DType::Bool),
        other => return unsupported(format!("np.{other}")),
    })
}

pub fn subscript(me: &mut Interp<'_>, v: &Value, key: &Value) -> Result<Value> {
    match (v, key) {
        (Value::Frame(f), Value::Str(name)) => f
            .series(name)
            .map(Value::Array)
            .ok_or_else(|| EvalError::type_error(format!("KeyError: '{name}' is not a column"))),
        (Value::Frame(f), Value::Int(k)) => f
            .series(&k.to_string())
            .map(Value::Array)
            .ok_or_else(|| EvalError::type_error(format!("KeyError: {k}"))),
        (Value::Frame(f), Value::List(names)) => {
            let mut out = Frame::new(f.index.clone());
            for n in names.iter() {
                let n = n.as_str().ok_or_else(|| {
                    EvalError::unsupported("column selection by non-string labels")
                })?;
                let c = f.column(n).ok_or_else(|| {
                    EvalError::type_error(format!("KeyError: '{n}' is not a column"))
                })?;
                out.set(n, c.clone());
            }
            Ok(Value::Frame(Rc::new(out)))
        }
        (Value::Frame(f), Value::Array(mask)) if mask.dtype() == DType::Bool => {
            let Column::Bool(m) = &mask.data else {
                unreachable!()
            };
            let pos: Vec<usize> = m
                .iter()
                .enumerate()
                .filter(|(_, b)| **b)
                .map(|(i, _)| i)
                .collect();
            Ok(Value::Frame(Rc::new(f.take(&pos))))
        }
        (Value::Array(s), Value::Array(mask)) if mask.dtype() == DType::Bool => {
            let Column::Bool(m) = &mask.data else {
                unreachable!()
            };
            if m.len() != s.len() {
                return type_err("boolean index length does not match");
            }
            let pos: Vec<usize> = m
                .iter()
                .enumerate()
                .filter(|(_, b)| **b)
                .map(|(i, _)| i)
                .collect();
            let index = s.index.as_ref().map(|ix| {
                Rc::new(Index {
                    name: ix.name.clone(),
                    values: pos.iter().map(|&p| ix.values[p]).collect(),
                })
            });
            Ok(Value::Array(Series::new(s.data.take(&pos), index)))
        }
        (Value::Dict(d), k) => d
            .get(k)
            .cloned()
            .ok_or_else(|| EvalError::type_error(format!("KeyError: {k}"))),
        (Value::List(items) | Value::Tuple(items), Value::Int(i)) => {
            let n = items.len() as i64;
            let j = if *i < 0 { i + n } else { *i };
            if j < 0 || j >= n {
                return type_err("list index out of range");
            }
            Ok(items[j as usize].clone())
        }
        (Value::Skim(w), k) => skim_wrapper_lookup(me, w, k, false),
        (other, k) => unsupported(format!(
            "subscript of a {} with a {}",
            other.type_name(),
            k.type_name()
        )),
    }
}

// ---------------------------------------------------------------------------
// skims
// ---------------------------------------------------------------------------

fn skim_key(k: &Value) -> Result<SkimKey> {
    match k {
        Value::Str(s) => Ok(SkimKey::new(s, None)),
        Value::Tuple(items) if items.len() == 2 => match (&items[0], &items[1]) {
            (Value::Str(a), Value::Str(b)) => Ok(SkimKey::new(a, Some(b))),
            _ => unsupported("a skim key tuple that is not two strings"),
        },
        other => unsupported(format!("skim key of type {}", other.type_name())),
    }
}

/// Zone IDs as ActivitySim passes them to `SkimDict._lookup`:
/// `np.asanyarray(x).astype(int)` after asserting there are no NaNs.
fn zone_ids(c: &Column) -> Result<Vec<i64>> {
    if let Some(v) = c.to_i64() {
        return Ok(v);
    }
    let f = array::f64s(c)?;
    if f.iter().any(|x| x.is_nan()) {
        return type_err("skim lookup with NaN zone IDs (ActivitySim asserts there are none)");
    }
    Ok(f.into_iter().map(|x| x.trunc() as i64).collect())
}

fn wrapper_frame(me: &Interp<'_>, w: &SkimWrapper) -> Result<Rc<Frame>> {
    match (&w.frame, &me.df) {
        (Some(f), _) | (None, Some(f)) => Ok(f.clone()),
        (None, None) => type_err("skim wrapper used with no frame bound (call set_df first)"),
    }
}

fn frame_col<'a>(f: &'a Frame, name: &str) -> Result<&'a Column> {
    f.column(name).ok_or_else(|| {
        EvalError::type_error(format!("skim key column '{name}' is not in the frame"))
    })
}

/// `wrapper[key]`, `wrapper.reverse(key)`: a Series with the frame's index.
fn skim_wrapper_lookup(
    me: &mut Interp<'_>,
    w: &SkimWrapper,
    k: &Value,
    reverse: bool,
) -> Result<Value> {
    let f = wrapper_frame(me, w)?;
    let (ok, dk) = if reverse {
        (&w.dest_key, &w.orig_key)
    } else {
        (&w.orig_key, &w.dest_key)
    };
    let orig = zone_ids(frame_col(&f, ok)?)?;
    let dest = zone_ids(frame_col(&f, dk)?)?;
    let skims = me
        .host
        .skims()
        .ok_or_else(|| EvalError::host("no skims are available to this expression"))?;
    let values = match &w.dim3_key {
        None => skims.lookup(&skim_key(k)?, &orig, &dest)?,
        Some(d3) => {
            if reverse {
                return unsupported("reverse() on a 3-D skim wrapper");
            }
            let name = k
                .as_str()
                .ok_or_else(|| EvalError::unsupported("3-D skim key that is not a string"))?;
            let periods: Vec<String> = array::labels(frame_col(&f, d3)?)
                .map_err(|_| EvalError::unsupported("time period column that is not strings"))?
                .into_iter()
                .map(Option::unwrap_or_default)
                .collect();
            skims.lookup_3d(name, &orig, &dest, &periods)?
        }
    };
    Ok(Value::series(Column::F32(values), f.index.clone()))
}

// ---------------------------------------------------------------------------
// calls
// ---------------------------------------------------------------------------

pub fn call_dtype(t: DType, args: Vec<Value>) -> Result<Value> {
    if args.len() != 1 {
        return type_err("type conversion takes one argument");
    }
    let a = &args[0];
    match (t, a) {
        (DType::I64, Value::Float(f)) => {
            if !f.is_finite() {
                return type_err("cannot convert float NaN or infinity to integer");
            }
            Ok(Value::Int(f.trunc() as i64))
        }
        (DType::I64, Value::Int(i)) => Ok(Value::Int(*i)),
        (DType::I64, Value::Bool(b)) => Ok(Value::Int(i64::from(*b))),
        (DType::I64, Value::Str(s)) => s
            .trim()
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| EvalError::type_error(format!("invalid literal for int(): '{s}'"))),
        (DType::F64, v) if v.as_py_number().is_some() => {
            Ok(Value::Float(v.as_py_number().expect("num")))
        }
        (DType::F64, Value::Str(s)) => s.trim().parse::<f64>().map(Value::Float).map_err(|_| {
            EvalError::type_error(format!("could not convert string to float: '{s}'"))
        }),
        (DType::Bool, v) => Ok(Value::Bool(v.truthy()?)),
        (DType::Str, Value::Str(s)) => Ok(Value::Str(s.clone())),
        (DType::Str, Value::Int(i)) => Ok(Value::str(&i.to_string())),
        (DType::Str, v) => Ok(Value::str(&v.to_string())),
        (t, v) if v.as_py_number().is_some() || matches!(v, Value::Scalar(_)) => {
            // np.float32(x) and friends: a NumPy scalar.
            let c = to_column(
                v,
                if matches!(v, Value::Scalar(_)) {
                    t
                } else {
                    weak_target(v, t)
                },
            )?;
            Ok(Value::Scalar(array::cast(&c, t)?))
        }
        (t, Value::Array(s)) => Ok(Value::Array(s.with_data(array::cast(&s.data, t)?))),
        (t, v) => unsupported(format!("converting a {} to {t}", v.type_name())),
    }
}

fn weak_target(v: &Value, t: DType) -> DType {
    match v {
        Value::Float(_) => DType::F64,
        Value::Int(_) => DType::I64,
        Value::Bool(_) => DType::Bool,
        _ => t,
    }
}

pub fn call_builtin(
    me: &mut Interp<'_>,
    b: &Builtin,
    args: Vec<Value>,
    kwargs: Kwargs,
) -> Result<Value> {
    match b {
        // NumPy dispatches clip on a pandas Series to Series.clip. Its
        // scalar bounds preserve labels, NaNs and the Series integer type.
        Builtin::Np("clip") => {
            let bound = Args::bind("np.clip", &["a", "a_min", "a_max"], args, kwargs)?;
            let Value::Array(s) = bound.req("a")? else {
                return unsupported("np.clip requires a Series");
            };
            if !s.is_series() {
                return unsupported("np.clip requires a Series");
            }
            series_method(
                me,
                s,
                "clip",
                vec![bound.req("a_min")?.clone(), bound.req("a_max")?.clone()],
                Vec::new(),
            )
        }
        Builtin::Np(name) => call_numpy(name, args, kwargs),
        Builtin::Pd(name) => call_pandas(me, name, args, kwargs),
        Builtin::Py(name) => call_python(name, args, kwargs),
        Builtin::Reindex => {
            let a = Args::bind("reindex", &["series1", "series2"], args, kwargs)?;
            let s1 = as_series(a.req("series1")?, "reindex")?;
            let s2 = a.req("series2")?;
            let labels = labels_of(s2)?;
            let data = reindex_values(&s1, &labels)?;
            // util.reindex: result.index = series2.index when it has one.
            let index = match s2 {
                Value::Array(s) => s.index.clone(),
                Value::Index(ix) => Some(ix.clone()),
                _ => None,
            };
            let index = match index {
                Some(ix) => ix,
                None => Rc::new(Index {
                    name: None,
                    values: int_labels(s2)?,
                }),
            };
            Ok(Value::Array(Series::new(data, Some(index))))
        }
        Builtin::ReindexI => {
            let a = Args::bind("reindex_i", &["series1", "series2", "dtype"], args, kwargs)?;
            let r = call_builtin(
                me,
                &Builtin::Reindex,
                vec![a.req("series1")?.clone(), a.req("series2")?.clone()],
                Vec::new(),
            )?;
            let t = match a.get("dtype") {
                Some(d) => dtype_arg(d)?,
                None => DType::I8,
            };
            let filled = call_method(me, &r, "fillna", vec![Value::Int(0)], Vec::new())?;
            call_method(me, &filled, "astype", vec![Value::DType(t)], Vec::new())
        }
        Builtin::OtherThan => {
            let a = Args::bind("other_than", &["groups", "bools"], args, kwargs)?;
            other_than(a.req("groups")?, a.req("bools")?)
        }
        Builtin::Setting => {
            let a = Args::bind("setting", &["name", "default"], args, kwargs)?;
            let name = a
                .req("name")?
                .as_str()
                .ok_or_else(|| EvalError::type_error("setting() needs a string name"))?
                .to_string();
            match me.host.setting(&name) {
                Some(v) => Ok(v),
                None => match a.get("default") {
                    Some(d) => Ok(d.clone()),
                    None => Err(EvalError::host(format!("setting '{name}' is not set"))),
                },
            }
        }
        Builtin::RngLognormal => rng_lognormal(args, kwargs),
    }
}

/// `rng_lognormal` from `core/assign.py:330-337`.
fn rng_lognormal(args: Vec<Value>, kwargs: Kwargs) -> Result<Value> {
    let a = Args::bind(
        "rng_lognormal",
        &["random_draws", "mu", "sigma", "broadcast", "scale"],
        args,
        kwargs,
    )?;
    let draws = a.req("random_draws")?.clone();
    let mut mu = a.req("mu")?.clone();
    let mut sigma = a.req("sigma")?.clone();
    let scale = match a.get("scale") {
        Some(v) => v.truthy()?,
        None => false,
    };
    if let Some(b) = a.get("broadcast")
        && !b.truthy()?
    {
        return type_err("rng_lognormal asserts broadcast=True");
    }
    use crate::ast::BinOp::*;
    if scale {
        // x = 1 + ((sigma * sigma) / (mu * mu))
        let ss = eval::binary(Mul, &sigma, &sigma)?;
        let mm = eval::binary(Mul, &mu, &mu)?;
        let x = eval::binary(Add, &Value::Int(1), &eval::binary(Div, &ss, &mm)?)?;
        // mu = np.log(mu / (np.sqrt(x)))
        let sq = numpy_ufunc(UFunc::Sqrt, &x)?;
        mu = numpy_ufunc(UFunc::Log, &eval::binary(Div, &mu, &sq)?)?;
        // sigma = np.sqrt(np.log(x))
        sigma = numpy_ufunc(UFunc::Sqrt, &numpy_ufunc(UFunc::Log, &x)?)?;
    }
    // np.exp(random_draws * sigma + mu)
    let z = eval::binary(Add, &eval::binary(Mul, &draws, &sigma)?, &mu)?;
    numpy_ufunc(UFunc::Exp, &z)
}

/// ActivitySim's `util.other_than` (`core/util.py:202-242`): for each row,
/// whether another row of the same group has the property.
fn other_than(groups: &Value, bools: &Value) -> Result<Value> {
    let g = as_series(groups, "other_than")?;
    let keys = g
        .data
        .to_i64()
        .ok_or_else(|| EvalError::unsupported("other_than with non-integer groups"))?;
    let b = bool_values(bools, g.len())?;
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for (k, &t) in keys.iter().zip(&b) {
        if t {
            *counts.entry(*k).or_insert(0) += 1;
        }
    }
    let out: Vec<bool> = keys
        .iter()
        .zip(&b)
        .map(|(k, &t)| {
            let c = counts.get(k).copied().unwrap_or(0);
            if t { c > 1 } else { c > 0 }
        })
        .collect();
    Ok(Value::Array(Series::new(
        Column::Bool(out),
        g.index.clone(),
    )))
}

/// A NumPy float ufunc on any numeric value.
pub fn numpy_ufunc(f: UFunc, v: &Value) -> Result<Value> {
    match v {
        Value::Bool(_) | Value::Int(_) | Value::Float(_) => {
            let x = v.as_py_number().expect("number");
            let c = array::ufunc(f, &Column::F64(vec![x]), DType::F64)?;
            Ok(Value::Scalar(c))
        }
        Value::Scalar(c) => {
            let t = dtype::float_ufunc_type(c.dtype())?;
            Ok(Value::Scalar(array::ufunc(f, c, t)?))
        }
        Value::Array(s) => {
            let t = dtype::float_ufunc_type(s.dtype())?;
            Ok(Value::Array(s.with_data(array::ufunc(f, &s.data, t)?)))
        }
        other => type_err(format!("ufunc on a {}", other.type_name())),
    }
}

fn ufunc_of(name: &str) -> Option<UFunc> {
    Some(match name {
        "log" => UFunc::Log,
        "exp" => UFunc::Exp,
        "log1p" => UFunc::Log1p,
        "sqrt" => UFunc::Sqrt,
        _ => return None,
    })
}

fn call_numpy(name: &str, args: Vec<Value>, kwargs: Kwargs) -> Result<Value> {
    if let Some(f) = ufunc_of(name) {
        let a = Args::bind(name, &["x"], args, kwargs)?;
        return numpy_ufunc(f, a.req("x")?);
    }
    match name {
        "where" => {
            let a = Args::bind("np.where", &["condition", "x", "y"], args, kwargs)?;
            let (x, y) = (a.req("x")?, a.req("y")?);
            let c = a.req("condition")?;
            let n = [c, x, y]
                .iter()
                .filter_map(|v| match v {
                    Value::Array(s) => Some(s.len()),
                    _ => None,
                })
                .max()
                .unwrap_or(1);
            let cond = bool_values(c, n)?;
            // np.where returns an ndarray even for Series inputs.
            let out = match (text_choice(x), text_choice(y)) {
                (Some(left), Some(right)) => array::select(&cond, &left, &right, DType::Str)?,
                (Some(_), _) | (_, Some(_)) => {
                    return unsupported("np.where mixing text and non-text values");
                }
                (None, None) if matches!(x, Value::None) || matches!(y, Value::None) => {
                    return unsupported("np.where with a missing scalar branch");
                }
                (None, None) => {
                    let (ox, oy) = (
                        x.operand()
                            .ok_or_else(|| EvalError::type_error("np.where x is not numeric"))?,
                        y.operand()
                            .ok_or_else(|| EvalError::type_error("np.where y is not numeric"))?,
                    );
                    let t = dtype::promote_many(&[ox, oy])?;
                    let cx = to_column(x, t)?;
                    let cy = to_column(y, t)?;
                    array::select(&cond, &cx, &cy, t)?
                }
            };
            if !matches!(c, Value::Array(_))
                && !matches!(x, Value::Array(_))
                && !matches!(y, Value::Array(_))
            {
                return Ok(Value::Scalar(out));
            }
            Ok(Value::array(out))
        }
        "minimum" | "maximum" | "fmin" | "fmax" => {
            let a = Args::bind(name, &["x1", "x2"], args, kwargs)?;
            let (x, y) = (a.req("x1")?, a.req("x2")?);
            let (ox, oy) = (
                x.operand()
                    .ok_or_else(|| EvalError::type_error(format!("np.{name} of a non-number")))?,
                y.operand()
                    .ok_or_else(|| EvalError::type_error(format!("np.{name} of a non-number")))?,
            );
            if name.starts_with('f') {
                return unsupported(format!("np.{name}"));
            }
            let t = dtype::promote_operands(ox, oy)?;
            let index = eval::result_index(x, y)?;
            let col = array::min_max(name == "maximum", &to_column(x, t)?, &to_column(y, t)?, t)?;
            Ok(wrap(col, eval::is_array(x) || eval::is_array(y), index))
        }
        "isnan" => {
            let a = Args::bind(name, &["x"], args, kwargs)?;
            match a.req("x")? {
                Value::Array(s) => Ok(Value::Array(
                    s.with_data(Column::Bool(array::isnan(&s.data))),
                )),
                v => Ok(Value::Bool(v.as_py_number().is_some_and(f64::is_nan))),
            }
        }
        other => unsupported(format!("np.{other}")),
    }
}

fn call_pandas(
    _me: &mut Interp<'_>,
    name: &str,
    args: Vec<Value>,
    kwargs: Kwargs,
) -> Result<Value> {
    match name {
        "cut" => {
            let a = Args::bind(
                "pd.cut",
                &[
                    "x",
                    "bins",
                    "right",
                    "labels",
                    "retbins",
                    "precision",
                    "include_lowest",
                ],
                args,
                kwargs,
            )?;
            let s = as_series(a.req("x")?, "pd.cut")?;
            let bins: Vec<f64> = iterate(a.req("bins")?)?
                .iter()
                .map(|b| {
                    b.as_py_number()
                        .ok_or_else(|| EvalError::unsupported("pd.cut bins that are not numbers"))
                })
                .collect::<Result<_>>()?;
            let right = match a.get("right") {
                Some(v) => v.truthy()?,
                None => true,
            };
            if a.get("include_lowest")
                .map(Value::truthy)
                .transpose()?
                .unwrap_or(false)
            {
                return unsupported("pd.cut(include_lowest=True)");
            }
            let labels: Vec<String> = match a.get("labels") {
                Some(l) => iterate(l)?
                    .iter()
                    .map(|x| match x {
                        Value::Int(i) => Ok(i.to_string()),
                        Value::Str(s) => Ok(s.to_string()),
                        other => unsupported(format!("pd.cut label {other}")),
                    })
                    .collect::<Result<_>>()?,
                None => return unsupported("pd.cut without labels (interval categories)"),
            };
            if labels.len() + 1 != bins.len() {
                return type_err(
                    "pd.cut: bin labels must be one fewer than the number of bin edges",
                );
            }
            if bins.windows(2).any(|w| w[0] >= w[1]) {
                return type_err("pd.cut: bins must increase monotonically");
            }
            let x = array::f64s(&s.data)?;
            let codes = x
                .iter()
                .map(|&v| {
                    if v.is_nan() {
                        return -1;
                    }
                    for i in 0..labels.len() {
                        let inside = if right {
                            bins[i] < v && v <= bins[i + 1]
                        } else {
                            bins[i] <= v && v < bins[i + 1]
                        };
                        if inside {
                            return i as i32;
                        }
                    }
                    -1
                })
                .collect();
            Ok(Value::Array(s.with_data(Column::Cat {
                codes,
                categories: labels,
                ordered: true,
            })))
        }
        "isnull" | "notnull" => {
            let a = Args::bind(name, &["obj"], args, kwargs)?;
            match a.req("obj")? {
                Value::Array(s) => {
                    let mut m = array::isnan(&s.data);
                    if name == "notnull" {
                        m.iter_mut().for_each(|x| *x = !*x);
                    }
                    Ok(Value::Array(s.with_data(Column::Bool(m))))
                }
                v => {
                    let null =
                        matches!(v, Value::None) || v.as_py_number().is_some_and(f64::is_nan);
                    Ok(Value::Bool(if name == "isnull" { null } else { !null }))
                }
            }
        }
        "merge" => {
            let a = Args::bind(
                "pd.merge",
                &[
                    "left",
                    "right",
                    "how",
                    "on",
                    "left_on",
                    "right_on",
                    "left_index",
                    "right_index",
                ],
                args,
                kwargs,
            )?;
            let (Value::Frame(left), Value::Frame(right)) = (a.req("left")?, a.req("right")?)
            else {
                return unsupported("pd.merge of objects other than two DataFrames");
            };
            let how = a.get("how").and_then(Value::as_str).unwrap_or("inner");
            let right_index = a
                .get("right_index")
                .map(Value::truthy)
                .transpose()?
                .unwrap_or(false);
            let left_on = a.get("left_on").and_then(Value::as_str);
            let (Some(key), true, "left", None, None) =
                (left_on, right_index, how, a.get("on"), a.get("right_on"))
            else {
                return unsupported(
                    "pd.merge other than how='left' with left_on=<column> and right_index=True",
                );
            };
            if a.get("left_index")
                .map(Value::truthy)
                .transpose()?
                .unwrap_or(false)
            {
                return unsupported("pd.merge with left_index=True");
            }
            if right.names.iter().any(|n| left.has(n)) {
                return unsupported(
                    "pd.merge with overlapping column names (pandas adds suffixes)",
                );
            }
            let keys = left
                .column(key)
                .ok_or_else(|| EvalError::type_error(format!("KeyError: '{key}'")))?;
            let labels = labels_of(&Value::array(keys.clone()))?;
            // A left join on the right index keeps the left rows and index
            // (pandas `_left_join_on_index`); the right index must be unique.
            let pos = label_positions(&right.index, &labels)?;
            let mut out = (**left).clone();
            for (n, c) in right.names.iter().zip(&right.columns) {
                out.set(n, take_optional(c, &pos)?);
            }
            Ok(Value::Frame(Rc::new(out)))
        }
        other => unsupported(format!("pd.{other}")),
    }
}

fn call_python(name: &str, args: Vec<Value>, kwargs: Kwargs) -> Result<Value> {
    if !kwargs.is_empty() {
        return unsupported(format!("keyword arguments to {name}()"));
    }
    match name {
        "len" => match args.as_slice() {
            [Value::Array(s)] => Ok(Value::Int(s.len() as i64)),
            [Value::Frame(f)] => Ok(Value::Int(f.len() as i64)),
            [Value::Index(ix)] => Ok(Value::Int(ix.len() as i64)),
            [Value::List(v) | Value::Tuple(v)] => Ok(Value::Int(v.len() as i64)),
            [Value::Dict(d)] => Ok(Value::Int(d.items.len() as i64)),
            [Value::Str(s)] => Ok(Value::Int(s.chars().count() as i64)),
            _ => type_err("len() of an unsized object"),
        },
        "abs" => match args.as_slice() {
            [Value::Int(i)] => Ok(Value::Int(i.abs())),
            [Value::Float(f)] => Ok(Value::Float(f.abs())),
            [Value::Bool(b)] => Ok(Value::Int(i64::from(*b))),
            _ => unsupported("abs() of an array"),
        },
        "min" | "max" => {
            let items = if args.len() == 1 {
                iterate(&args[0])?
            } else {
                args
            };
            if items.is_empty() {
                return type_err(format!("{name}() arg is an empty sequence"));
            }
            let mut best = items[0].clone();
            for x in &items[1..] {
                let better =
                    eval::compare(if name == "min" { CmpOp::Lt } else { CmpOp::Gt }, x, &best)?;
                if better.truthy()? {
                    best = x.clone();
                }
            }
            Ok(best)
        }
        "list" => match args.as_slice() {
            [] => Ok(Value::list(Vec::new())),
            [v] => Ok(Value::list(iterate(v)?)),
            _ => type_err("list() takes at most 1 argument"),
        },
        "range" => {
            let ints: Vec<i64> = args
                .iter()
                .map(|a| match a {
                    Value::Int(i) => Ok(*i),
                    _ => type_err("range() needs integers"),
                })
                .collect::<Result<_>>()?;
            let (start, stop, step) = match ints.as_slice() {
                [s] => (0, *s, 1),
                [a, b] => (*a, *b, 1),
                [a, b, c] if *c != 0 => (*a, *b, *c),
                _ => return type_err("bad range() arguments"),
            };
            let mut out = Vec::new();
            let mut i = start;
            while (step > 0 && i < stop) || (step < 0 && i > stop) {
                out.push(Value::Int(i));
                i += step;
            }
            Ok(Value::list(out))
        }
        other => unsupported(format!("{other}()")),
    }
}

// ---------------------------------------------------------------------------
// methods
// ---------------------------------------------------------------------------

pub fn call_method(
    me: &mut Interp<'_>,
    recv: &Value,
    name: &str,
    args: Vec<Value>,
    kwargs: Kwargs,
) -> Result<Value> {
    match recv {
        Value::StringMethods(s) => {
            // pandas returns object labels with the same index, including
            // missing rows, even for an ordered categorical input.
            let convert = match name {
                "lower" => str::to_lowercase,
                "upper" => str::to_uppercase,
                other => return unsupported(format!("Series.str.{other}")),
            };
            Args::bind(name, &[], args, kwargs)?;
            let labels = array::labels(&s.data)?
                .into_iter()
                .map(|label| label.as_deref().map(convert))
                .collect();
            Ok(Value::Array(s.with_data(Column::Str(labels))))
        }
        Value::Array(s) if s.is_series() => series_method(me, s, name, args, kwargs),
        Value::Array(s) => ndarray_method(me, s, name, args, kwargs),
        Value::Frame(f) => frame_method(me, f, name, args, kwargs),
        Value::Dict(d) => dict_method(d, name, args, kwargs),
        Value::GroupBy(g) => groupby_method(g, name, args, kwargs),
        Value::Skim(w) => match name {
            "reverse" => {
                let a = Args::bind("reverse", &["key"], args, kwargs)?;
                skim_wrapper_lookup(me, w, a.req("key")?, true)
            }
            "max" => {
                let a = Args::bind("max", &["key"], args, kwargs)?;
                let k = a.req("key")?.clone();
                // np.maximum(lookup(dest, orig), lookup(orig, dest))
                let r = skim_wrapper_lookup(me, w, &k, true)?;
                let f = skim_wrapper_lookup(me, w, &k, false)?;
                call_numpy("maximum", vec![r, f], Vec::new())
            }
            "lookup" => {
                let a = Args::bind("lookup", &["key", "reverse"], args, kwargs)?;
                let rev = a
                    .get("reverse")
                    .map(Value::truthy)
                    .transpose()?
                    .unwrap_or(false);
                skim_wrapper_lookup(me, w, a.req("key")?, rev)
            }
            other => unsupported(format!("SkimWrapper.{other}")),
        },
        Value::SkimDict => match name {
            "lookup" => {
                let a = Args::bind("SkimDict.lookup", &["orig", "dest", "key"], args, kwargs)?;
                let orig = zone_ids(&as_series(a.req("orig")?, "lookup")?.data)?;
                let dest = zone_ids(&as_series(a.req("dest")?, "lookup")?.data)?;
                let key = skim_key(a.req("key")?)?;
                let skims = me
                    .host
                    .skims()
                    .ok_or_else(|| EvalError::host("no skims are available to this expression"))?;
                // SkimDict.lookup returns a plain ndarray.
                Ok(Value::array(Column::F32(skims.lookup(&key, &orig, &dest)?)))
            }
            other => unsupported(format!("SkimDict.{other}")),
        },
        Value::Host(obj) => {
            let obj = obj.to_string();
            me.host.call_method(&obj, name, args, kwargs)
        }
        Value::Str(s) => str_method(s, name, args, kwargs),
        Value::Index(ix) => match name {
            "isin" => {
                let s = Series::new(Column::I64(ix.values.clone()), None);
                let r = isin(&s, args, kwargs)?;
                Ok(Value::array(r))
            }
            other => unsupported(format!("Index.{other}")),
        },
        other => unsupported(format!("method {name} of {}", other.type_name())),
    }
}

/// Python `str` methods the specs use.
fn str_method(s: &str, name: &str, args: Vec<Value>, kwargs: Kwargs) -> Result<Value> {
    match name {
        // "{}".format(x): positional `{}` and `{0}` fields.
        "format" => {
            if !kwargs.is_empty() {
                return unsupported("str.format with keyword fields");
            }
            let mut out = String::new();
            let mut auto = 0usize;
            let mut rest = s;
            while let Some(i) = rest.find(['{', '}']) {
                out.push_str(&rest[..i]);
                let tail = &rest[i..];
                if tail.starts_with("{{") || tail.starts_with("}}") {
                    out.push(tail.chars().next().expect("brace"));
                    rest = &tail[2..];
                    continue;
                }
                if tail.starts_with('}') {
                    return type_err("single '}' encountered in format string");
                }
                let close = tail
                    .find('}')
                    .ok_or_else(|| EvalError::type_error("unmatched '{' in format string"))?;
                let field = &tail[1..close];
                let k = if field.is_empty() {
                    auto += 1;
                    auto - 1
                } else {
                    field.parse::<usize>().map_err(|_| {
                        EvalError::unsupported(format!("str.format field '{{{field}}}'"))
                    })?
                };
                let v = args
                    .get(k)
                    .ok_or_else(|| EvalError::type_error("format index out of range"))?;
                out.push_str(&eval::py_str(v)?);
                rest = &tail[close + 1..];
            }
            out.push_str(rest);
            Ok(Value::str(&out))
        }
        "upper" if args.is_empty() => Ok(Value::str(&s.to_uppercase())),
        "lower" if args.is_empty() => Ok(Value::str(&s.to_lowercase())),
        "strip" if args.is_empty() => Ok(Value::str(s.trim())),
        other => unsupported(format!("str.{other}")),
    }
}

fn isin(s: &Series, args: Vec<Value>, kwargs: Kwargs) -> Result<Column> {
    let a = Args::bind("isin", &["values"], args, kwargs)?;
    let values = iterate(a.req("values")?)?;
    let out: Vec<bool> = match &s.data {
        Column::Str(_) | Column::Cat { .. } => {
            let wanted: Vec<&str> = values.iter().filter_map(Value::as_str).collect();
            array::labels(&s.data)?
                .iter()
                .map(|l| l.as_deref().is_some_and(|x| wanted.contains(&x)))
                .collect()
        }
        data => {
            let wanted: Vec<f64> = values.iter().filter_map(Value::as_py_number).collect();
            if let Some(ints) = data.to_i64() {
                ints.iter().map(|&x| wanted.contains(&(x as f64))).collect()
            } else {
                array::f64s(data)?
                    .iter()
                    .map(|&x| wanted.contains(&x))
                    .collect()
            }
        }
    };
    Ok(Column::Bool(out))
}

/// Bounds for `clip`, as `(lower, upper)`.
fn clip_bounds(args: Vec<Value>, kwargs: Kwargs) -> Result<(Option<Value>, Option<Value>)> {
    let mut kw = Vec::new();
    for (k, v) in kwargs {
        let k = match k.as_str() {
            "min" | "a_min" => "lower".to_string(),
            "max" | "a_max" => "upper".to_string(),
            _ => k,
        };
        kw.push((k, v));
    }
    let a = Args::bind("clip", &["lower", "upper"], args, kw)?;
    let get = |n: &str| -> Result<Option<Value>> {
        match a.get(n) {
            None => Ok(None),
            Some(v) if v.as_py_number().is_some_and(f64::is_nan) => Ok(None),
            Some(v) if v.as_py_number().is_some() => Ok(Some(v.clone())),
            Some(v) => unsupported(format!("clip with a {} bound", v.type_name())),
        }
    };
    let (mut lo, mut hi) = (get("lower")?, get("upper")?);
    if let (Some(l), Some(h)) = (&lo, &hi) {
        // pandas swaps reversed scalar bounds (GH 2747).
        if l.as_py_number() > h.as_py_number() {
            std::mem::swap(&mut lo, &mut hi);
        }
    }
    Ok((lo, hi))
}

fn series_method(
    me: &mut Interp<'_>,
    s: &Series,
    name: &str,
    args: Vec<Value>,
    kwargs: Kwargs,
) -> Result<Value> {
    let n = s.len();
    match name {
        "clip" => {
            // pandas _clip_with_scalar: where(isna | (self >= lower), lower),
            // then where(isna | (self <= upper), upper), comparing the
            // original values each time.
            let (lo, hi) = clip_bounds(args, kwargs)?;
            let nan = array::isnan(&s.data);
            let mut result = s.clone();
            let me_v = Value::Array(s.clone());
            if let Some(l) = lo {
                let ge = eval::compare(CmpOp::Ge, &me_v, &l)?;
                let ge = bool_values(&ge, n)?;
                let cond: Vec<bool> = ge.iter().zip(&nan).map(|(a, b)| *a || *b).collect();
                result = series_where(&result, &cond, &l)?;
            }
            if let Some(h) = hi {
                let le = eval::compare(CmpOp::Le, &me_v, &h)?;
                let le = bool_values(&le, n)?;
                let cond: Vec<bool> = le.iter().zip(&nan).map(|(a, b)| *a || *b).collect();
                result = series_where(&result, &cond, &h)?;
            }
            Ok(Value::Array(result))
        }
        "where" | "mask" => {
            let a = Args::bind(name, &["cond", "other"], args, kwargs)?;
            let mut cond = bool_values(a.req("cond")?, n)?;
            if name == "mask" {
                cond.iter_mut().for_each(|c| *c = !*c);
            }
            let other = a.get("other").cloned().unwrap_or(Value::Float(f64::NAN));
            Ok(Value::Array(series_where(s, &cond, &other)?))
        }
        "isin" => Ok(Value::Array(s.with_data(isin(s, args, kwargs)?))),
        "between" => {
            let a = Args::bind("between", &["left", "right", "inclusive"], args, kwargs)?;
            let inclusive = a
                .get("inclusive")
                .and_then(Value::as_str)
                .unwrap_or("both")
                .to_string();
            let me_v = Value::Array(s.clone());
            let (lop, rop) = match inclusive.as_str() {
                "both" => (CmpOp::Ge, CmpOp::Le),
                "left" => (CmpOp::Ge, CmpOp::Lt),
                "right" => (CmpOp::Gt, CmpOp::Le),
                "neither" => (CmpOp::Gt, CmpOp::Lt),
                other => return type_err(format!("between: bad inclusive '{other}'")),
            };
            let l = eval::compare(lop, &me_v, a.req("left")?)?;
            let r = eval::compare(rop, &me_v, a.req("right")?)?;
            eval::binary(crate::ast::BinOp::BitAnd, &l, &r)
        }
        "map" => {
            let a = Args::bind("map", &["arg", "na_action"], args, kwargs)?;
            // na_action='ignore' leaves missing values unmapped; with a dict
            // that has no NaN key the result is the same as mapping them.
            match a.get("na_action").map(|v| v.as_str()) {
                None | Some(Some("ignore")) => {}
                Some(_) => return unsupported("Series.map with this na_action"),
            }
            if let Value::Dict(d) = a.req("arg")?
                && d.items.iter().any(|(k, _)| {
                    k.as_py_number().is_some_and(f64::is_nan) || matches!(k, Value::None)
                })
            {
                return unsupported("Series.map with a dict that has a NaN or None key");
            }
            match (a.req("arg")?, &s.data) {
                (Value::Dict(d), Column::Cat { .. }) => {
                    Ok(Value::Array(s.with_data(map_categorical(&s.data, d)?)))
                }
                (Value::Dict(d), _) => Ok(Value::Array(s.with_data(map_dict(&s.data, d)?))),
                // pandas `algorithms.map_array` with a Series mapper:
                // `mapper.index.get_indexer(values)` then `take_nd`, so NaN
                // (int upcast to float64) where a value is not in the index,
                // and an error for a non-unique index. Integer and float
                // values only; categoricals map through `Categorical.map`.
                (Value::Array(m), data)
                    if m.is_series() && (data.dtype().is_integer() || data.dtype().is_float()) =>
                {
                    let labels = labels_of(&Value::Array(s.clone()))?;
                    Ok(Value::Array(s.with_data(reindex_values(m, &labels)?)))
                }
                (other, _) => unsupported(format!("Series.map with a {}", other.type_name())),
            }
        }
        "apply" => {
            let a = Args::bind("apply", &["func"], args, kwargs)?;
            match a.req("func")? {
                Value::Func(f) => match f.as_ref() {
                    Func::Builtin(Builtin::Np(u)) if ufunc_of(u).is_some() => {
                        numpy_ufunc(ufunc_of(u).expect("checked"), &Value::Array(s.clone()))
                    }
                    Func::Lambda { .. } => {
                        let f = Value::Func(f.clone());
                        let mut out = Vec::with_capacity(n);
                        for x in column_values(&s.data) {
                            out.push(me.call(&f, vec![x], Vec::new())?);
                        }
                        Ok(Value::Array(s.with_data(infer_column(&out)?)))
                    }
                    _ => unsupported("Series.apply with this function"),
                },
                other => unsupported(format!("Series.apply with a {}", other.type_name())),
            }
        }
        "astype" => {
            let a = Args::bind("astype", &["dtype"], args, kwargs)?;
            let t = dtype_arg(a.req("dtype")?)?;
            Ok(Value::Array(s.with_data(astype(&s.data, t)?)))
        }
        "fillna" => {
            let a = Args::bind("fillna", &["value"], args, kwargs)?;
            let v = a.req("value")?;
            let nan = array::isnan(&s.data);
            if !nan.iter().any(|&x| x) {
                return Ok(Value::Array(s.clone()));
            }
            let keep: Vec<bool> = nan.iter().map(|x| !x).collect();
            Ok(Value::Array(series_where(s, &keep, v)?))
        }
        "reindex" => {
            let a = Args::bind("reindex", &["index"], args, kwargs)?;
            let target = a.req("index")?;
            let labels = labels_of(target)?;
            let data = reindex_values(s, &labels)?;
            let name = match target {
                Value::Index(ix) => ix.name.clone(),
                _ => None,
            };
            let values = int_labels(target)?;
            Ok(Value::Array(Series::new(
                data,
                Some(Rc::new(Index { name, values })),
            )))
        }
        "groupby" => {
            let a = Args::bind("groupby", &["by"], args, kwargs)?;
            let by = as_series(a.req("by")?, "groupby")?;
            if by.len() != n {
                return unsupported(
                    "groupby with a key of a different length (pandas would align it)",
                );
            }
            Ok(Value::GroupBy(Rc::new(GroupBy {
                source: GroupSource::Series(s.clone()),
                keys: by.data,
                key_name: None,
            })))
        }
        "isnull" | "isna" | "notnull" | "notna" => {
            let mut m = array::isnan(&s.data);
            if name.starts_with("not") {
                m.iter_mut().for_each(|x| *x = !*x);
            }
            Ok(Value::Array(s.with_data(Column::Bool(m))))
        }
        "copy" => Ok(Value::Array(s.clone())),
        "abs" => match &s.data {
            Column::F64(v) => Ok(Value::Array(
                s.with_data(Column::F64(v.iter().map(|x| x.abs()).collect())),
            )),
            Column::F32(v) => Ok(Value::Array(
                s.with_data(Column::F32(v.iter().map(|x| x.abs()).collect())),
            )),
            _ => unsupported(format!("Series.abs on {}", s.dtype())),
        },
        other => unsupported(format!("Series.{other}")),
    }
}

fn ndarray_method(
    _me: &mut Interp<'_>,
    s: &Series,
    name: &str,
    args: Vec<Value>,
    kwargs: Kwargs,
) -> Result<Value> {
    match name {
        "clip" => {
            // np.clip: maximum(minimum(x, upper), lower) with NEP 50 types.
            let (lo, hi) = clip_bounds(args, kwargs)?;
            let mut ops = vec![Operand::Strong(s.dtype())];
            for b in [&lo, &hi].into_iter().flatten() {
                ops.push(b.operand().expect("numeric bound"));
            }
            let t = dtype::promote_many(&ops)?;
            let mut col = array::cast(&s.data, t)?;
            if let Some(l) = &lo {
                col = array::min_max(true, &col, &to_column(l, t)?, t)?;
            }
            if let Some(h) = &hi {
                col = array::min_max(false, &col, &to_column(h, t)?, t)?;
            }
            Ok(Value::array(col))
        }
        "astype" => {
            let a = Args::bind("astype", &["dtype"], args, kwargs)?;
            let t = dtype_arg(a.req("dtype")?)?;
            Ok(Value::array(astype(&s.data, t)?))
        }
        "isin" => Ok(Value::array(isin(s, args, kwargs)?)),
        "copy" => Ok(Value::Array(s.clone())),
        other => unsupported(format!("ndarray.{other}")),
    }
}

/// `astype` for Series and arrays, including categoricals.
fn astype(c: &Column, t: DType) -> Result<Column> {
    match (c, t) {
        (Column::Cat { .. }, t) if t.is_integer() || t.is_float() => {
            let labels = array::labels(c)?;
            let mut v = Vec::with_capacity(labels.len());
            for l in labels {
                let l = l.ok_or_else(|| {
                    EvalError::type_error("cannot convert NaN categories to integer")
                })?;
                let x: f64 = l.parse().map_err(|_| {
                    EvalError::type_error(format!("cannot convert category '{l}' to a number"))
                })?;
                v.push(x);
            }
            array::cast(&Column::F64(v), t)
        }
        (Column::Str(_), DType::Str) => Ok(c.clone()),
        (_, DType::Str) | (_, DType::Cat) | (Column::Str(_), _) | (Column::Cat { .. }, _) => {
            unsupported(format!("astype from {} to {t}", c.dtype()))
        }
        _ => array::cast(c, t),
    }
}

/// Infer a column from Python values (`Series.apply` with a Python
/// function).
fn infer_column(values: &[Value]) -> Result<Column> {
    if values.iter().all(|v| matches!(v, Value::Bool(_))) {
        return Ok(Column::Bool(
            values
                .iter()
                .map(|v| matches!(v, Value::Bool(true)))
                .collect(),
        ));
    }
    if values
        .iter()
        .all(|v| matches!(v, Value::Int(_) | Value::Bool(_)))
    {
        return Ok(Column::I64(
            values
                .iter()
                .map(|v| v.as_py_number().expect("num") as i64)
                .collect(),
        ));
    }
    if values.iter().all(|v| v.as_py_number().is_some()) {
        return Ok(Column::F64(
            values
                .iter()
                .map(|v| v.as_py_number().expect("num"))
                .collect(),
        ));
    }
    unsupported("Series.apply returning non-numeric values")
}

/// `Series.map(dict)`: values from the dict's values, NaN where missing.
/// `Categorical.map(dict)` (pandas `core/arrays/categorical.py`): map the
/// categories. If the new categories are unique and have no NaN, the
/// result stays categorical; otherwise it is `np.take(new_categories,
/// codes)`, with NaN appended for missing codes, in the new categories'
/// dtype.
fn map_categorical(c: &Column, d: &Dict) -> Result<Column> {
    let Column::Cat {
        codes,
        categories,
        ordered,
    } = c
    else {
        unreachable!()
    };
    let cat_col = Column::Str(categories.iter().map(|x| Some(x.clone())).collect());
    let new_cats = map_dict(&cat_col, d)?;
    let has_nan_cat = array::isnan(&new_cats).iter().any(|&x| x);
    let labels = column_values(&new_cats);
    let unique = labels
        .iter()
        .enumerate()
        .all(|(i, x)| !labels[..i].iter().any(|y| key_eq(x, y)));
    if unique && !has_nan_cat {
        let names = labels
            .iter()
            .map(eval::py_str)
            .collect::<Result<Vec<_>>>()?;
        return Ok(Column::Cat {
            codes: codes.clone(),
            categories: names,
            ordered: *ordered,
        });
    }
    let has_missing = codes.iter().any(|&k| k < 0);
    let pos: Vec<Option<usize>> = codes
        .iter()
        .map(|&k| if k < 0 { None } else { Some(k as usize) })
        .collect();
    if has_missing && matches!(new_cats, Column::Str(_)) {
        return unsupported("Categorical.map to strings with missing values");
    }
    take_optional(&new_cats, &pos)
}

fn map_dict(c: &Column, d: &Dict) -> Result<Column> {
    let keys: Vec<Value> = column_values(c);
    let found: Vec<Option<&Value>> = keys.iter().map(|k| d.get(k)).collect();
    let vals: Vec<&Value> = d.items.iter().map(|(_, v)| v).collect();
    // The mapper Series takes its dtype from all the dict's values.
    let all_int = vals.iter().all(|v| matches!(v, Value::Int(_)));
    let all_num = vals
        .iter()
        .all(|v| matches!(v, Value::Int(_) | Value::Float(_)));
    let missing = found.iter().any(Option::is_none);
    if all_int && !missing {
        return Ok(Column::I64(
            found
                .iter()
                .map(|v| match v {
                    Some(Value::Int(i)) => *i,
                    _ => unreachable!(),
                })
                .collect(),
        ));
    }
    if all_num {
        return Ok(Column::F64(
            found
                .iter()
                .map(|v| v.and_then(Value::as_py_number).unwrap_or(f64::NAN))
                .collect(),
        ));
    }
    if vals.iter().all(|v| matches!(v, Value::Str(_))) {
        return Ok(Column::Str(
            found
                .iter()
                .map(|v| v.and_then(Value::as_str).map(str::to_string))
                .collect(),
        ));
    }
    unsupported("Series.map with a dict of mixed value types")
}

fn dict_method(d: &Dict, name: &str, args: Vec<Value>, kwargs: Kwargs) -> Result<Value> {
    match name {
        "items" => Ok(Value::list(
            d.items
                .iter()
                .map(|(k, v)| Value::Tuple(Rc::new(vec![k.clone(), v.clone()])))
                .collect(),
        )),
        "keys" => Ok(Value::list(
            d.items.iter().map(|(k, _)| k.clone()).collect(),
        )),
        "values" => Ok(Value::list(
            d.items.iter().map(|(_, v)| v.clone()).collect(),
        )),
        "get" => {
            let a = Args::bind("dict.get", &["key", "default"], args, kwargs)?;
            Ok(d.get(a.req("key")?)
                .cloned()
                .unwrap_or_else(|| a.get("default").cloned().unwrap_or(Value::None)))
        }
        other => unsupported(format!("dict.{other}")),
    }
}

fn frame_method(
    me: &mut Interp<'_>,
    f: &Rc<Frame>,
    name: &str,
    args: Vec<Value>,
    kwargs: Kwargs,
) -> Result<Value> {
    match name {
        "query" => {
            let a = Args::bind("query", &["expr"], args, kwargs)?;
            let q = a
                .req("expr")?
                .as_str()
                .ok_or_else(|| EvalError::type_error("query() needs a string"))?
                .to_string();
            let mask = numexpr::eval_query(me, f, &q)?;
            let pos: Vec<usize> = mask
                .iter()
                .enumerate()
                .filter(|(_, b)| **b)
                .map(|(i, _)| i)
                .collect();
            Ok(Value::Frame(Rc::new(f.take(&pos))))
        }
        "groupby" => {
            let a = Args::bind("groupby", &["by"], args, kwargs)?;
            let (keys, key_name) = match a.req("by")? {
                Value::Str(col) => (
                    f.column(col)
                        .ok_or_else(|| EvalError::type_error(format!("KeyError: '{col}'")))?
                        .clone(),
                    Some(col.to_string()),
                ),
                Value::Array(s) if s.len() == f.len() => (s.data.clone(), None),
                other => {
                    return unsupported(format!("DataFrame.groupby by a {}", other.type_name()));
                }
            };
            Ok(Value::GroupBy(Rc::new(GroupBy {
                source: GroupSource::Frame(f.clone()),
                keys,
                key_name,
            })))
        }
        "copy" => Ok(Value::Frame(f.clone())),
        other => unsupported(format!("DataFrame.{other}")),
    }
}

/// Group positions by sorted key (pandas `groupby(sort=True)`).
fn group_positions(keys: &Column) -> Result<(Vec<i64>, Vec<Vec<usize>>)> {
    // No rows, no groups, whatever the key dtype: pandas groups an empty
    // object column (the empty joint_tour_participants table ActivitySim's
    // joint_tour_participation.py:325-329 writes) into zero groups.
    if keys.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let k = keys
        .to_i64()
        .ok_or_else(|| EvalError::unsupported(format!("groupby on {} keys", keys.dtype())))?;
    let mut groups: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, key) in k.into_iter().enumerate() {
        groups.entry(key).or_default().push(i);
    }
    let labels = groups.keys().copied().collect();
    Ok((labels, groups.into_values().collect()))
}

fn groupby_method(g: &GroupBy, name: &str, args: Vec<Value>, kwargs: Kwargs) -> Result<Value> {
    if !args.is_empty() || !kwargs.is_empty() {
        return unsupported(format!("arguments to GroupBy.{name}"));
    }
    let (labels, groups) = group_positions(&g.keys)?;
    let index = Rc::new(Index {
        name: g.key_name.clone(),
        values: labels,
    });
    match (name, &g.source) {
        ("size", _) => Ok(Value::series(
            Column::I64(groups.iter().map(|p| p.len() as i64).collect()),
            index,
        )),
        ("sum", GroupSource::Series(s)) => {
            let data = match &s.data {
                Column::F64(v) => Column::F64(
                    groups
                        .iter()
                        .map(|p| kahan_f64(p.iter().map(|&i| v[i])))
                        .collect(),
                ),
                Column::F32(v) => Column::F32(
                    groups
                        .iter()
                        .map(|p| kahan_f32(p.iter().map(|&i| v[i])))
                        .collect(),
                ),
                c if c.dtype().is_integer() || c.dtype() == DType::Bool => {
                    let v = c
                        .to_i64()
                        .ok_or_else(|| EvalError::unsupported("uint64 groupby sum"))?;
                    Column::I64(
                        groups
                            .iter()
                            .map(|p| p.iter().map(|&i| v[i]).sum())
                            .collect(),
                    )
                }
                c => return unsupported(format!("GroupBy.sum of {}", c.dtype())),
            };
            Ok(Value::series(data, index))
        }
        (other, _) => unsupported(format!("GroupBy.{other}")),
    }
}

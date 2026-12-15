//! Values an expression can produce or see.
//!
//! Python scalars (`bool`, `int`, `float`, `str`, `None`) are kept apart from
//! NumPy scalars and arrays, because NumPy 2 promotes them differently:
//! Python scalars are "weak" and adapt to the array they meet.

use std::fmt;
use std::rc::Rc;

use tm_core::table::{Column, DType, Table};

use crate::ast::Expr;
use crate::dtype::Operand;
use crate::error::{EvalError, Result, type_err};

/// A pandas index: integer labels and an optional name.
#[derive(Clone, Debug, PartialEq)]
pub struct Index {
    pub name: Option<String>,
    pub values: Vec<i64>,
}

impl Index {
    pub fn new(name: Option<&str>, values: Vec<i64>) -> Rc<Index> {
        Rc::new(Index {
            name: name.map(str::to_string),
            values,
        })
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// A pandas Series (with an index) or a 1-D NumPy array (without one).
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub data: Column,
    pub index: Option<Rc<Index>>,
}

impl Series {
    pub fn new(data: Column, index: Option<Rc<Index>>) -> Self {
        Series { data, index }
    }

    pub fn array(data: Column) -> Self {
        Series { data, index: None }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn dtype(&self) -> DType {
        self.data.dtype()
    }

    pub fn is_series(&self) -> bool {
        self.index.is_some()
    }

    pub fn with_data(&self, data: Column) -> Series {
        Series {
            data,
            index: self.index.clone(),
        }
    }
}

/// A pandas DataFrame: an integer index and named columns in order.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub index: Rc<Index>,
    pub names: Vec<String>,
    pub columns: Vec<Column>,
}

impl Frame {
    pub fn new(index: Rc<Index>) -> Self {
        Frame {
            index,
            names: Vec::new(),
            columns: Vec::new(),
        }
    }

    /// A frame from a `tm_core` table. An empty index name means an unnamed
    /// index (a pandas RangeIndex or similar).
    pub fn from_table(table: &Table) -> Self {
        let name = table.index_name();
        let index = Index::new(
            if name.is_empty() { None } else { Some(name) },
            table.index().to_vec(),
        );
        let mut f = Frame::new(index);
        for n in table.column_names() {
            let c = table.column(n).expect("listed column exists").clone();
            f.names.push(n.clone());
            f.columns.push(c);
        }
        f
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    pub fn column(&self, name: &str) -> Option<&Column> {
        self.names
            .iter()
            .position(|n| n == name)
            .map(|i| &self.columns[i])
    }

    /// A column as a Series with the frame's index.
    pub fn series(&self, name: &str) -> Option<Series> {
        self.column(name)
            .map(|c| Series::new(c.clone(), Some(self.index.clone())))
    }

    /// Add or replace a column (replacing keeps the position).
    pub fn set(&mut self, name: &str, column: Column) {
        match self.names.iter().position(|n| n == name) {
            Some(i) => self.columns[i] = column,
            None => {
                self.names.push(name.to_string());
                self.columns.push(column);
            }
        }
    }

    pub fn take(&self, positions: &[usize]) -> Frame {
        Frame {
            index: Rc::new(Index {
                name: self.index.name.clone(),
                values: positions.iter().map(|&p| self.index.values[p]).collect(),
            }),
            names: self.names.clone(),
            columns: self.columns.iter().map(|c| c.take(positions)).collect(),
        }
    }
}

/// A skim wrapper (`SkimWrapper` or `Skim3dWrapper` in
/// `core/skim_dictionary.py`): looks up skims for the origin, destination,
/// and (for 3-D wrappers) time period columns of a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct SkimWrapper {
    pub orig_key: String,
    pub dest_key: String,
    pub dim3_key: Option<String>,
    /// The frame given to `set_df`. `None` means the frame bound to `df` in
    /// the expression's call.
    pub frame: Option<Rc<Frame>>,
}

/// A pending `groupby`.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupBy {
    pub source: GroupSource,
    /// Group key for each row, in row order.
    pub keys: Column,
    pub key_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GroupSource {
    Series(Series),
    Frame(Rc<Frame>),
}

/// Functions known to the evaluator. Their behavior mirrors the named
/// NumPy, pandas, Python, or ActivitySim function.
#[derive(Clone, Debug, PartialEq)]
pub enum Builtin {
    /// `np.<name>`
    Np(&'static str),
    /// `pd.<name>`
    Pd(&'static str),
    /// Python built-ins: `len`, `int`, `float`, `str`, `bool`, `abs`, `min`,
    /// `max`, `list`, `dict`, `range`, `sum`, `round`.
    Py(&'static str),
    /// `activitysim.core.util.reindex`
    Reindex,
    /// `activitysim.core.util.reindex_i`
    ReindexI,
    /// `activitysim.core.util.other_than`
    OtherThan,
    /// `setting(name)`: `state.settings._get_attr` (`core/assign.py:183`)
    Setting,
    /// `rng_lognormal`, defined by `assign_variables` when it rewrites
    /// `rng.lognormal_for_df(df, ...)` (`core/assign.py:330-337`).
    RngLognormal,
}

/// A Python function value.
#[derive(Clone, Debug, PartialEq)]
pub enum Func {
    Builtin(Builtin),
    Lambda {
        params: Vec<String>,
        body: Rc<Expr>,
    },
    /// A method bound to its receiver.
    Method(Value, String),
    /// A function supplied by the host, called through [`crate::Host::call`].
    Host(String),
}

/// An ordered Python dict.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Dict {
    pub items: Vec<(Value, Value)>,
}

impl Dict {
    pub fn get(&self, key: &Value) -> Option<&Value> {
        self.items
            .iter()
            .find(|(k, _)| key_eq(k, key))
            .map(|(_, v)| v)
    }

    pub fn insert(&mut self, key: Value, value: Value) {
        match self.items.iter_mut().find(|(k, _)| key_eq(k, &key)) {
            Some(slot) => slot.1 = value,
            None => self.items.push((key, value)),
        }
    }
}

/// Python equality of hashable scalar keys (`1 == 1.0 == True`).
pub fn key_eq(a: &Value, b: &Value) -> bool {
    match (a.as_py_number(), b.as_py_number()) {
        (Some(x), Some(y)) => x == y,
        _ => match (a, b) {
            (Value::Str(x), Value::Str(y)) => x == y,
            (Value::None, Value::None) => true,
            (Value::Tuple(x), Value::Tuple(y)) => {
                x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| key_eq(p, q))
            }
            _ => false,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Module {
    Numpy,
    Pandas,
}

/// Any value an expression can see or produce.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    None,
    /// Python `bool` (weak in NumPy promotion).
    Bool(bool),
    /// Python `int` (weak).
    Int(i64),
    /// Python `float` (weak).
    Float(f64),
    Str(Rc<str>),
    /// A NumPy scalar such as `np.float64(1.5)`: a one-element column,
    /// strong in promotion.
    Scalar(Column),
    /// A Series or 1-D array.
    Array(Series),
    /// pandas Series.str, available only on string and categorical Series.
    StringMethods(Rc<Series>),
    Frame(Rc<Frame>),
    /// A pandas Index (for example `households.index`).
    Index(Rc<Index>),
    List(Rc<Vec<Value>>),
    Tuple(Rc<Vec<Value>>),
    Dict(Rc<Dict>),
    Func(Rc<Func>),
    Module(Module),
    /// A type used as a dtype argument: `np.int8`, `int`, `float`, `str`,
    /// `bool`, or the string `'category'`.
    DType(DType),
    Skim(Rc<SkimWrapper>),
    /// The default `SkimDict` (`skim_dict` in specs).
    SkimDict,
    GroupBy(Rc<GroupBy>),
    /// An object supplied by the host (for example the timetable `tt` or
    /// `network_los`). Attribute calls go to [`crate::Host::call_method`].
    Host(Rc<str>),
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Str(Rc::from(s))
    }

    pub fn series(data: Column, index: Rc<Index>) -> Value {
        Value::Array(Series::new(data, Some(index)))
    }

    pub fn array(data: Column) -> Value {
        Value::Array(Series::array(data))
    }

    pub fn list(items: Vec<Value>) -> Value {
        Value::List(Rc::new(items))
    }

    pub fn builtin(b: Builtin) -> Value {
        Value::Func(Rc::new(Func::Builtin(b)))
    }

    pub fn host_fn(name: &str) -> Value {
        Value::Func(Rc::new(Func::Host(name.to_string())))
    }

    /// Python type name, for messages and the trace's `result_type`.
    pub fn type_name(&self) -> String {
        match self {
            Value::None => "NoneType".into(),
            Value::Bool(_) => "bool".into(),
            Value::Int(_) => "int".into(),
            Value::Float(_) => "float".into(),
            Value::Str(_) => "str".into(),
            Value::Scalar(c) => format!("numpy.{}", c.dtype().numpy_name()),
            Value::Array(s) if s.is_series() => "Series".into(),
            Value::Array(_) => "ndarray".into(),
            Value::StringMethods(_) => "StringMethods".into(),
            Value::Frame(_) => "DataFrame".into(),
            Value::Index(_) => "Index".into(),
            Value::List(_) => "list".into(),
            Value::Tuple(_) => "tuple".into(),
            Value::Dict(_) => "dict".into(),
            Value::Func(_) => "function".into(),
            Value::Module(_) => "module".into(),
            Value::DType(_) => "type".into(),
            Value::Skim(_) => "SkimWrapper".into(),
            Value::SkimDict => "SkimDict".into(),
            Value::GroupBy(_) => "GroupBy".into(),
            Value::Host(n) => format!("host object {n}"),
        }
    }

    /// The operand class for NumPy promotion, if numeric or boolean.
    pub fn operand(&self) -> Option<Operand> {
        match self {
            Value::Bool(_) => Some(Operand::WeakBool),
            Value::Int(_) => Some(Operand::WeakInt),
            Value::Float(_) => Some(Operand::WeakFloat),
            Value::Scalar(c) => Some(Operand::Strong(c.dtype())),
            Value::Array(s) => Some(Operand::Strong(s.dtype())),
            _ => None,
        }
    }

    /// A Python number as f64 (`bool` and `int` included).
    pub fn as_py_number(&self) -> Option<f64> {
        match self {
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Python truthiness, for `if`, `and`, `or`, `not`. Arrays have none.
    pub fn truthy(&self) -> Result<bool> {
        Ok(match self {
            Value::None => false,
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Float(f) => *f != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::Scalar(c) => match c.to_f64() {
                Some(v) => v[0] != 0.0,
                None => return type_err("truth value of a non-numeric NumPy scalar"),
            },
            Value::List(v) | Value::Tuple(v) => !v.is_empty(),
            Value::Dict(d) => !d.items.is_empty(),
            Value::Array(_) | Value::Frame(_) | Value::Index(_) => {
                return type_err(
                    "the truth value of a Series or array is ambiguous (Python would raise ValueError)",
                );
            }
            _ => true,
        })
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::None => f.write_str("None"),
            Value::Bool(b) => f.write_str(if *b { "True" } else { "False" }),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x:?}"),
            Value::Str(s) => write!(f, "'{s}'"),
            other => f.write_str(&other.type_name()),
        }
    }
}

/// Convert a value to a Series of `n` rows: a scalar is repeated, a Series or
/// array is taken as is (after a length check).
pub fn broadcast_to(v: &Value, n: usize, index: Option<Rc<Index>>) -> Result<Series> {
    let col = match v {
        Value::Bool(b) => Column::Bool(vec![*b; n]),
        Value::Int(i) => Column::I64(vec![*i; n]),
        Value::Float(x) => Column::F64(vec![*x; n]),
        Value::Str(s) => Column::Str(vec![Some(s.to_string()); n]),
        Value::None => Column::Str(vec![None; n]),
        Value::Scalar(c) => repeat_first(c, n),
        Value::Array(s) => {
            if s.len() != n {
                return Err(EvalError::type_error(format!(
                    "length {} does not match {n} rows",
                    s.len()
                )));
            }
            return Ok(Series::new(s.data.clone(), s.index.clone().or(index)));
        }
        other => {
            return type_err(format!("cannot make a column from a {}", other.type_name()));
        }
    };
    Ok(Series::new(col, index))
}

/// A column of `n` copies of the first element of `c`.
pub fn repeat_first(c: &Column, n: usize) -> Column {
    c.take(&vec![0; n])
}

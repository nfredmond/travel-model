//! The Python `eval` evaluator.
//!
//! Annotation rows and simulate or interaction rows with a leading `@` run
//! through Python's `eval` in ActivitySim. Operators on arrays follow NumPy 2
//! (NEP 50) promotion; operators on Python scalars follow Python.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::{Column, DType};

use crate::array::{self, Arith, Cmp, Logic};
use crate::ast::{BinOp, BoolOp, CmpOp, Comprehension, Expr, ExprKind, UnaryOp};
use crate::dtype::{self, Operand};
use crate::error::{EvalError, Result, type_err, unsupported};
use crate::host::Host;
use crate::methods;
use crate::parser::{Dialect, parse};
use crate::value::{Builtin, Dict, Frame, Func, Index, Module, Series, Value, key_eq};

/// Names the spec has bound (targets and temporaries), in binding order.
#[derive(Clone, Debug, Default)]
pub struct Locals {
    names: Vec<String>,
    values: Vec<Value>,
    by_name: HashMap<String, usize>,
}

impl Locals {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.by_name.get(name).map(|&i| &self.values[i])
    }

    pub fn set(&mut self, name: &str, value: Value) {
        match self.by_name.get(name) {
            Some(&i) => self.values[i] = value,
            None => {
                self.by_name.insert(name.to_string(), self.values.len());
                self.names.push(name.to_string());
                self.values.push(value);
            }
        }
    }

    /// Names in the order they were first bound.
    pub fn names(&self) -> &[String] {
        &self.names
    }
}

/// An evaluation context: the host, the spec's own names, and the frame
/// bound to `df`.
pub struct Interp<'h> {
    pub host: &'h mut dyn Host,
    pub locals: Locals,
    /// The frame skim wrappers read when they were not given one.
    pub df: Option<Rc<Frame>>,
    /// Bind ActivitySim's `local_utilities` names (`reindex`, `reindex_i`,
    /// `setting`, `other_than`) when the host does not (`core/assign.py:170`).
    /// Annotation and simulate calls have them; interaction calls do not.
    pub local_utilities: bool,
    scopes: Vec<Vec<(String, Value)>>,
}

impl<'h> Interp<'h> {
    pub fn new(host: &'h mut dyn Host) -> Self {
        Interp {
            host,
            locals: Locals::new(),
            df: None,
            local_utilities: true,
            scopes: Vec::new(),
        }
    }

    /// Parse and evaluate a Python-dialect expression.
    pub fn eval_str(&mut self, src: &str) -> Result<Value> {
        let e = parse(src, Dialect::Python)?;
        self.eval(&e)
    }

    /// Resolve a name: comprehension and lambda variables, then the spec's
    /// locals, then the host, then defaults (`np`, `pd`, Python built-ins).
    pub fn lookup(&self, name: &str) -> Result<Value> {
        for scope in self.scopes.iter().rev() {
            if let Some((_, v)) = scope.iter().rev().find(|(n, _)| n == name) {
                return Ok(v.clone());
            }
        }
        if let Some(v) = self.locals.get(name) {
            return Ok(v.clone());
        }
        if let Some(v) = self.host.resolve(name) {
            return Ok(v);
        }
        default_name(name, self.local_utilities).ok_or_else(|| EvalError::name(name))
    }

    /// A name bound by a scope, the spec, or the host (no defaults). pandas
    /// resolvers see only these.
    pub fn lookup_bound(&self, name: &str) -> Option<Value> {
        for scope in self.scopes.iter().rev() {
            if let Some((_, v)) = scope.iter().rev().find(|(n, _)| n == name) {
                return Some(v.clone());
            }
        }
        if let Some(v) = self.locals.get(name) {
            return Some(v.clone());
        }
        self.host.resolve(name)
    }

    pub fn eval(&mut self, e: &Expr) -> Result<Value> {
        self.eval_inner(e).map_err(|err| err.at(e.span))
    }

    fn eval_inner(&mut self, e: &Expr) -> Result<Value> {
        match &e.kind {
            ExprKind::Name(n) => self.lookup(n),
            ExprKind::Int(i) => Ok(Value::Int(*i)),
            ExprKind::Float(f) => Ok(Value::Float(*f)),
            ExprKind::Str(s) => Ok(Value::str(s)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::NoneLit => Ok(Value::None),
            ExprKind::Attribute(obj, attr) => {
                let v = self.eval(obj)?;
                self.get_attr(&v, attr)
            }
            ExprKind::Subscript(obj, key) => {
                let v = self.eval(obj)?;
                let k = self.eval(key)?;
                self.subscript(&v, &k)
            }
            ExprKind::Slice(..) => unsupported("slices"),
            ExprKind::Call { func, args, kwargs } => {
                let f = self.eval(func)?;
                let mut a = Vec::with_capacity(args.len());
                for x in args {
                    a.push(self.eval(x)?);
                }
                let mut k = Vec::with_capacity(kwargs.len());
                for (n, x) in kwargs {
                    k.push((n.clone(), self.eval(x)?));
                }
                self.call(&f, a, k)
            }
            ExprKind::Unary(op, x) => {
                let v = self.eval(x)?;
                unary(*op, &v)
            }
            ExprKind::Binary(op, l, r) => {
                let a = self.eval(l)?;
                let b = self.eval(r)?;
                binary(*op, &a, &b)
            }
            ExprKind::Compare(first, rest) => {
                let mut left = self.eval(first)?;
                let mut result = Value::Bool(true);
                for (i, (op, right_e)) in rest.iter().enumerate() {
                    let right = self.eval(right_e)?;
                    let r = compare(*op, &left, &right)?;
                    if i + 1 == rest.len() {
                        return Ok(r);
                    }
                    // Python's chained comparison is `and`: needs a truth value.
                    if !r.truthy()? {
                        return Ok(r);
                    }
                    result = r;
                    left = right;
                }
                Ok(result)
            }
            ExprKind::BoolOp(op, values) => {
                let mut last = Value::None;
                for (i, x) in values.iter().enumerate() {
                    last = self.eval(x)?;
                    if i + 1 == values.len() {
                        break;
                    }
                    let t = last.truthy()?;
                    match op {
                        BoolOp::And if !t => return Ok(last),
                        BoolOp::Or if t => return Ok(last),
                        _ => {}
                    }
                }
                Ok(last)
            }
            ExprKind::IfExp { test, body, orelse } => {
                let t = self.eval(test)?;
                if t.truthy()? {
                    self.eval(body)
                } else {
                    self.eval(orelse)
                }
            }
            ExprKind::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for x in items {
                    out.push(self.eval(x)?);
                }
                Ok(Value::list(out))
            }
            ExprKind::Tuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for x in items {
                    out.push(self.eval(x)?);
                }
                Ok(Value::Tuple(Rc::new(out)))
            }
            ExprKind::Dict(items) => {
                let mut d = Dict::default();
                for (k, v) in items {
                    let k = self.eval(k)?;
                    let v = self.eval(v)?;
                    d.insert(k, v);
                }
                Ok(Value::Dict(Rc::new(d)))
            }
            ExprKind::Lambda { params, body } => Ok(Value::Func(Rc::new(Func::Lambda {
                params: params.clone(),
                body: body.clone(),
            }))),
            ExprKind::DictComp {
                key,
                value,
                generators,
            } => {
                let mut d = Dict::default();
                let mut pairs = Vec::new();
                self.comprehension(generators, 0, &mut |me| {
                    let k = me.eval(key)?;
                    let v = me.eval(value)?;
                    pairs.push((k, v));
                    Ok(())
                })?;
                for (k, v) in pairs {
                    d.insert(k, v);
                }
                Ok(Value::Dict(Rc::new(d)))
            }
            ExprKind::ListComp {
                element,
                generators,
            } => {
                let mut out = Vec::new();
                self.comprehension(generators, 0, &mut |me| {
                    out.push(me.eval(element)?);
                    Ok(())
                })?;
                Ok(Value::list(out))
            }
        }
    }

    fn comprehension(
        &mut self,
        generators: &[Comprehension],
        level: usize,
        body: &mut dyn FnMut(&mut Interp<'h>) -> Result<()>,
    ) -> Result<()> {
        if level == generators.len() {
            return body(self);
        }
        let g = &generators[level];
        let iterable = self.eval(&g.iter)?;
        let items = iterate(&iterable)?;
        for item in items {
            let mut scope = Vec::new();
            if g.targets.len() == 1 {
                scope.push((g.targets[0].clone(), item));
            } else {
                let parts = iterate(&item)?;
                if parts.len() != g.targets.len() {
                    return type_err(format!(
                        "cannot unpack {} values into {} names",
                        parts.len(),
                        g.targets.len()
                    ));
                }
                for (n, v) in g.targets.iter().zip(parts) {
                    scope.push((n.clone(), v));
                }
            }
            self.scopes.push(scope);
            let mut keep = true;
            for cond in &g.ifs {
                let c = self.eval(cond);
                match c.and_then(|c| c.truthy()) {
                    Ok(t) => keep &= t,
                    Err(err) => {
                        self.scopes.pop();
                        return Err(err);
                    }
                }
            }
            let r = if keep {
                self.comprehension(generators, level + 1, body)
            } else {
                Ok(())
            };
            self.scopes.pop();
            r?;
        }
        Ok(())
    }

    /// Call a function value.
    pub fn call(
        &mut self,
        f: &Value,
        args: Vec<Value>,
        kwargs: Vec<(String, Value)>,
    ) -> Result<Value> {
        match f {
            Value::Func(func) => match func.as_ref() {
                Func::Lambda { params, body } => {
                    if !kwargs.is_empty() {
                        return unsupported("keyword arguments to a lambda");
                    }
                    if params.len() != args.len() {
                        return type_err(format!(
                            "lambda takes {} arguments but {} were given",
                            params.len(),
                            args.len()
                        ));
                    }
                    let scope = params.iter().cloned().zip(args).collect();
                    self.scopes.push(scope);
                    let r = self.eval(body);
                    self.scopes.pop();
                    r
                }
                Func::Builtin(b) => methods::call_builtin(self, b, args, kwargs),
                Func::Method(recv, name) => methods::call_method(self, recv, name, args, kwargs),
                Func::Host(name) => self.host.call(name, args, kwargs),
            },
            Value::DType(t) => {
                // np.float32(x), int(x), and so on.
                methods::call_dtype(*t, args)
            }
            other => type_err(format!("'{}' object is not callable", other.type_name())),
        }
    }

    pub fn get_attr(&mut self, v: &Value, attr: &str) -> Result<Value> {
        methods::get_attr(self, v, attr)
    }

    pub fn subscript(&mut self, v: &Value, key: &Value) -> Result<Value> {
        methods::subscript(self, v, key)
    }
}

/// Names every Python `eval` in ActivitySim can see without the host.
pub fn default_name(name: &str, local_utilities: bool) -> Option<Value> {
    Some(match name {
        "np" | "numpy" => Value::Module(Module::Numpy),
        "pd" | "pandas" => Value::Module(Module::Pandas),
        "int" => Value::DType(DType::I64),
        "float" => Value::DType(DType::F64),
        "bool" => Value::DType(DType::Bool),
        "str" => Value::DType(DType::Str),
        "len" => Value::builtin(Builtin::Py("len")),
        "abs" => Value::builtin(Builtin::Py("abs")),
        "min" => Value::builtin(Builtin::Py("min")),
        "max" => Value::builtin(Builtin::Py("max")),
        "list" => Value::builtin(Builtin::Py("list")),
        "dict" => Value::builtin(Builtin::Py("dict")),
        "range" => Value::builtin(Builtin::Py("range")),
        "sum" => Value::builtin(Builtin::Py("sum")),
        "round" => Value::builtin(Builtin::Py("round")),
        "reindex" if local_utilities => Value::builtin(Builtin::Reindex),
        "reindex_i" if local_utilities => Value::builtin(Builtin::ReindexI),
        "setting" if local_utilities => Value::builtin(Builtin::Setting),
        "other_than" if local_utilities => Value::builtin(Builtin::OtherThan),
        _ => return None,
    })
}

/// Iterate a Python iterable into values.
pub fn iterate(v: &Value) -> Result<Vec<Value>> {
    Ok(match v {
        Value::List(items) | Value::Tuple(items) => items.as_ref().clone(),
        Value::Dict(d) => d.items.iter().map(|(k, _)| k.clone()).collect(),
        Value::Str(s) => s.chars().map(|c| Value::str(&c.to_string())).collect(),
        Value::Array(s) => methods::column_values(&s.data),
        Value::Index(ix) => ix.values.iter().map(|&x| Value::Int(x)).collect(),
        Value::Frame(f) => f.names.iter().map(|n| Value::str(n)).collect(),
        other => return type_err(format!("'{}' object is not iterable", other.type_name())),
    })
}

/// Whether a value is an array or Series (as opposed to a scalar).
pub fn is_array(v: &Value) -> bool {
    matches!(v, Value::Array(_))
}

/// The index a binary operation's result carries, checking alignment.
pub fn result_index(a: &Value, b: &Value) -> Result<Option<Rc<Index>>> {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => match (&x.index, &y.index) {
            (Some(i), Some(j)) => {
                if Rc::ptr_eq(i, j) || i.values == j.values {
                    Ok(Some(i.clone()))
                } else {
                    unsupported(
                        "arithmetic between Series with different indexes (pandas would align them)",
                    )
                }
            }
            (Some(i), None) | (None, Some(i)) => Ok(Some(i.clone())),
            (None, None) => Ok(None),
        },
        (Value::Array(x), _) | (_, Value::Array(x)) => Ok(x.index.clone()),
        _ => Ok(None),
    }
}

/// A numeric value as a column of type `t` (weak scalars cast per NEP 50).
pub fn to_column(v: &Value, t: DType) -> Result<Column> {
    match v {
        Value::Bool(b) => array::cast(&Column::Bool(vec![*b]), t),
        Value::Int(i) => array::weak_scalar(*i as f64, true, *i, t),
        Value::Float(f) => array::weak_scalar(*f, false, 0, t),
        Value::Scalar(c) => Ok(c.clone()),
        Value::Array(s) => Ok(s.data.clone()),
        other => type_err(format!(
            "expected a number or array, found {}",
            other.type_name()
        )),
    }
}

/// Wrap a result: a Series/array if either operand was one, else a NumPy
/// scalar.
pub fn wrap(col: Column, any_array: bool, index: Option<Rc<Index>>) -> Value {
    if any_array {
        Value::Array(Series::new(col, index))
    } else {
        Value::Scalar(col)
    }
}

fn arith_of(op: BinOp) -> Option<Arith> {
    Some(match op {
        BinOp::Add => Arith::Add,
        BinOp::Sub => Arith::Sub,
        BinOp::Mul => Arith::Mul,
        BinOp::Div => Arith::Div,
        BinOp::FloorDiv => Arith::FloorDiv,
        BinOp::Mod => Arith::Mod,
        BinOp::Pow => Arith::Pow,
        _ => return None,
    })
}

fn is_py_scalar(v: &Value) -> bool {
    matches!(v, Value::Bool(_) | Value::Int(_) | Value::Float(_))
}

/// `a op b` with NumPy semantics for arrays and Python semantics for
/// Python scalars.
pub fn binary(op: BinOp, a: &Value, b: &Value) -> Result<Value> {
    if is_py_scalar(a) && is_py_scalar(b) {
        return py_binary(op, a, b);
    }
    match (a, b) {
        (Value::Str(x), Value::Str(y)) if op == BinOp::Add => {
            return Ok(Value::str(&format!("{x}{y}")));
        }
        (Value::Str(fmt), args) if op == BinOp::Mod => return percent_format(fmt, args),
        (Value::List(x), Value::List(y)) if op == BinOp::Add => {
            let mut v = x.as_ref().clone();
            v.extend(y.iter().cloned());
            return Ok(Value::list(v));
        }
        _ => {}
    }
    let (Some(oa), Some(ob)) = (a.operand(), b.operand()) else {
        return type_err(format!(
            "unsupported operand type(s) for {}: '{}' and '{}'",
            op.symbol(),
            a.type_name(),
            b.type_name()
        ));
    };
    for o in [oa, ob] {
        if matches!(o, Operand::Strong(DType::Str | DType::Cat)) {
            return unsupported(format!(
                "operator {} on string or categorical arrays",
                op.symbol()
            ));
        }
    }
    let index = result_index(a, b)?;
    let any_array = is_array(a) || is_array(b);
    let t = dtype::promote_operands(oa, ob)?;
    if let Some(ar) = arith_of(op) {
        let out = match ar {
            Arith::Div if !t.is_float() => DType::F64,
            Arith::FloorDiv | Arith::Mod | Arith::Pow if t == DType::Bool => DType::I8,
            _ => t,
        };
        // A weak scalar takes the promoted type (NEP 50), then the kernel
        // casts both operands to the computation type.
        let ca = to_column(a, if is_py_scalar(a) { t_for_weak(t) } else { t })?;
        let cb = to_column(b, if is_py_scalar(b) { t_for_weak(t) } else { t })?;
        let col = array::arith(ar, &ca, &cb, out)?;
        return Ok(wrap(col, any_array, index));
    }
    let lg = match op {
        BinOp::BitAnd => Logic::And,
        BinOp::BitOr => Logic::Or,
        BinOp::BitXor => Logic::Xor,
        _ => unreachable!("all arithmetic operators handled above"),
    };
    if t.is_float() {
        return type_err(format!(
            "ufunc 'bitwise_{lg:?}' not supported for float inputs"
        ));
    }
    let ca = to_column(a, t)?;
    let cb = to_column(b, t)?;
    Ok(wrap(array::logic(lg, &ca, &cb, t)?, any_array, index))
}

/// The type a weak scalar is converted to before a kernel runs.
fn t_for_weak(t: DType) -> DType {
    t
}

/// Python's `str(x)` for the values specs format into strings.
pub fn py_str(v: &Value) -> Result<String> {
    Ok(match v {
        Value::Str(s) => s.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Value::None => "None".to_string(),
        Value::Float(f) => py_float_repr(*f),
        other => return unsupported(format!("str() of a {}", other.type_name())),
    })
}

/// Python's `repr(x)` for the same values.
pub fn py_repr(v: &Value) -> Result<String> {
    match v {
        Value::Str(s) => Ok(format!("'{s}'")),
        other => py_str(other),
    }
}

/// Python's shortest round-trip float text (`repr(1.0) == '1.0'`).
pub fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let s = format!("{f:?}");
    // Rust writes 1e-7 where Python writes 1e-07.
    match s.split_once('e') {
        Some((m, e)) => {
            let (sign, digits) = match e.strip_prefix('-') {
                Some(d) => ("-", d),
                None => ("+", e),
            };
            format!("{m}e{sign}{digits:0>2}")
        }
        None => s,
    }
}

/// `fmt % args`: printf-style formatting with `%s`, `%r`, `%d`, `%i`, and
/// `%%` (the conversions the specs use).
fn percent_format(fmt: &str, args: &Value) -> Result<Value> {
    let items: Vec<Value> = match args {
        Value::Tuple(t) => t.as_ref().clone(),
        other => vec![other.clone()],
    };
    let mut out = String::new();
    let mut next = items.iter();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some(conv @ ('s' | 'r' | 'd' | 'i')) => {
                let v = next.next().ok_or_else(|| {
                    EvalError::type_error("not enough arguments for format string")
                })?;
                out.push_str(&match conv {
                    's' => py_str(v)?,
                    'r' => py_repr(v)?,
                    _ => match v {
                        Value::Int(i) => i.to_string(),
                        Value::Bool(b) => i64::from(*b).to_string(),
                        Value::Float(f) => (f.trunc() as i64).to_string(),
                        other => {
                            return type_err(format!(
                                "%d format: a number is required, not {}",
                                other.type_name()
                            ));
                        }
                    },
                });
            }
            Some(other) => return unsupported(format!("string formatting conversion '%{other}'")),
            None => return type_err("incomplete format"),
        }
    }
    if next.next().is_some() {
        return type_err("not all arguments converted during string formatting");
    }
    Ok(Value::str(&out))
}

fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Int(i) => Some(*i),
        _ => None,
    }
}

fn py_binary(op: BinOp, a: &Value, b: &Value) -> Result<Value> {
    if let (Some(x), Some(y)) = (py_int(a), py_int(b)) {
        let both_bool = matches!((a, b), (Value::Bool(_), Value::Bool(_)));
        let overflow = || EvalError::unsupported("Python integer arithmetic beyond 64 bits");
        return Ok(match op {
            BinOp::Add => Value::Int(x.checked_add(y).ok_or_else(overflow)?),
            BinOp::Sub => Value::Int(x.checked_sub(y).ok_or_else(overflow)?),
            BinOp::Mul => Value::Int(x.checked_mul(y).ok_or_else(overflow)?),
            BinOp::Div => {
                if y == 0 {
                    return type_err("division by zero");
                }
                Value::Float(x as f64 / y as f64)
            }
            BinOp::FloorDiv => {
                if y == 0 {
                    return type_err("integer division or modulo by zero");
                }
                Value::Int(x.div_euclid(y) - if y < 0 && x.rem_euclid(y) != 0 { 1 } else { 0 })
            }
            BinOp::Mod => {
                if y == 0 {
                    return type_err("integer division or modulo by zero");
                }
                let m = x % y;
                Value::Int(if m != 0 && ((m < 0) != (y < 0)) {
                    m + y
                } else {
                    m
                })
            }
            BinOp::Pow => {
                if y >= 0 {
                    let e = u32::try_from(y).map_err(|_| overflow())?;
                    Value::Int(x.checked_pow(e).ok_or_else(overflow)?)
                } else {
                    Value::Float(tm_core::math::pow(x as f64, y as f64))
                }
            }
            BinOp::BitAnd if both_bool => Value::Bool(x & y != 0),
            BinOp::BitOr if both_bool => Value::Bool((x | y) != 0),
            BinOp::BitXor if both_bool => Value::Bool((x ^ y) != 0),
            BinOp::BitAnd => Value::Int(x & y),
            BinOp::BitOr => Value::Int(x | y),
            BinOp::BitXor => Value::Int(x ^ y),
        });
    }
    let x = a.as_py_number().expect("python number");
    let y = b.as_py_number().expect("python number");
    Ok(Value::Float(match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        BinOp::Div => {
            if y == 0.0 {
                return type_err("float division by zero");
            }
            x / y
        }
        BinOp::FloorDiv => {
            if y == 0.0 {
                return type_err("float floor division by zero");
            }
            (x / y).floor()
        }
        BinOp::Mod => {
            if y == 0.0 {
                return type_err("float modulo");
            }
            let m = x % y;
            if m != 0.0 && ((m < 0.0) != (y < 0.0)) {
                m + y
            } else {
                m
            }
        }
        BinOp::Pow => tm_core::math::pow(x, y),
        _ => {
            return type_err(format!(
                "unsupported operand type(s) for {}: 'float'",
                op.symbol()
            ));
        }
    }))
}

fn cmp_of(op: CmpOp) -> Option<Cmp> {
    Some(match op {
        CmpOp::Eq => Cmp::Eq,
        CmpOp::Ne => Cmp::Ne,
        CmpOp::Lt => Cmp::Lt,
        CmpOp::Le => Cmp::Le,
        CmpOp::Gt => Cmp::Gt,
        CmpOp::Ge => Cmp::Ge,
        _ => return None,
    })
}

/// `a op b` for one comparison operator.
pub fn compare(op: CmpOp, a: &Value, b: &Value) -> Result<Value> {
    match op {
        CmpOp::In | CmpOp::NotIn => {
            let found = contains(b, a)?;
            return Ok(Value::Bool(if op == CmpOp::In { found } else { !found }));
        }
        CmpOp::Is | CmpOp::IsNot => {
            let same = match (a, b) {
                (Value::None, Value::None) => true,
                (Value::Bool(x), Value::Bool(y)) => x == y,
                (Value::None, _) | (_, Value::None) => false,
                _ => return unsupported("'is' between values other than None, True, and False"),
            };
            return Ok(Value::Bool(if op == CmpOp::Is { same } else { !same }));
        }
        _ => {}
    }
    let c = cmp_of(op).expect("ordering comparison");
    // Python scalars and strings: Python semantics.
    if is_py_scalar(a) && is_py_scalar(b) {
        let (x, y) = (
            a.as_py_number().expect("num"),
            b.as_py_number().expect("num"),
        );
        return Ok(Value::Bool(match c {
            Cmp::Eq => x == y,
            Cmp::Ne => x != y,
            Cmp::Lt => x < y,
            Cmp::Le => x <= y,
            Cmp::Gt => x > y,
            Cmp::Ge => x >= y,
        }));
    }
    match (a, b) {
        (Value::Str(x), Value::Str(y)) => {
            return Ok(Value::Bool(match c {
                Cmp::Eq => x == y,
                Cmp::Ne => x != y,
                Cmp::Lt => x < y,
                Cmp::Le => x <= y,
                Cmp::Gt => x > y,
                Cmp::Ge => x >= y,
            }));
        }
        (Value::None, Value::None) => {
            return Ok(Value::Bool(matches!(c, Cmp::Eq | Cmp::Le | Cmp::Ge)));
        }
        (Value::Array(s), Value::Str(x)) => {
            let col = str_compare(c, &s.data, x, false)?;
            return Ok(Value::Array(s.with_data(col)));
        }
        (Value::Str(x), Value::Array(s)) => {
            let col = str_compare(c, &s.data, x, true)?;
            return Ok(Value::Array(s.with_data(col)));
        }
        _ => {}
    }
    if !(is_array(a)
        || is_array(b)
        || matches!(a, Value::Scalar(_))
        || matches!(b, Value::Scalar(_)))
    {
        // Python equality of other objects.
        return match c {
            Cmp::Eq => Ok(Value::Bool(key_eq(a, b))),
            Cmp::Ne => Ok(Value::Bool(!key_eq(a, b))),
            _ => type_err(format!(
                "'{}' not supported between '{}' and '{}'",
                op.symbol(),
                a.type_name(),
                b.type_name()
            )),
        };
    }
    let (Some(oa), Some(ob)) = (a.operand(), b.operand()) else {
        return type_err(format!(
            "cannot compare '{}' with '{}'",
            a.type_name(),
            b.type_name()
        ));
    };
    for o in [oa, ob] {
        if matches!(o, Operand::Strong(DType::Str | DType::Cat)) {
            return unsupported("ordering or numeric comparison of string or categorical arrays");
        }
    }
    let index = result_index(a, b)?;
    let any_array = is_array(a) || is_array(b);
    let t = dtype::promote_operands(oa, ob)?;
    let ca = cmp_column(a, t)?;
    let cb = cmp_column(b, t)?;
    let r = array::compare(c, &ca, &cb, t)?;
    Ok(wrap(Column::Bool(r), any_array, index))
}

/// A comparison operand as a column. Python ints keep their exact value
/// (NumPy 2 compares out-of-range Python ints correctly).
fn cmp_column(v: &Value, t: DType) -> Result<Column> {
    match v {
        Value::Int(i) if !t.is_float() => Ok(Column::I64(vec![*i])),
        Value::Bool(b) => Ok(Column::Bool(vec![*b])),
        _ => to_column(v, t),
    }
}

fn str_compare(c: Cmp, col: &Column, s: &str, reversed: bool) -> Result<Column> {
    if matches!(col, Column::Str(_) | Column::Cat { .. }) {
        let c = if reversed {
            match c {
                Cmp::Lt => Cmp::Gt,
                Cmp::Le => Cmp::Ge,
                Cmp::Gt => Cmp::Lt,
                Cmp::Ge => Cmp::Le,
                other => other,
            }
        } else {
            c
        };
        return Ok(Column::Bool(array::compare_str(c, col, s)?));
    }
    // A numeric array never equals a string.
    match c {
        Cmp::Eq => Ok(Column::Bool(vec![false; col.len()])),
        Cmp::Ne => Ok(Column::Bool(vec![true; col.len()])),
        _ => type_err(format!(
            "'<' not supported between {} and 'str'",
            col.dtype()
        )),
    }
}

/// Python `needle in haystack`.
pub fn contains(haystack: &Value, needle: &Value) -> Result<bool> {
    Ok(match haystack {
        Value::List(items) | Value::Tuple(items) => items.iter().any(|x| key_eq(x, needle)),
        Value::Dict(d) => d.get(needle).is_some(),
        Value::Str(s) => match needle {
            Value::Str(n) => s.contains(n.as_ref()),
            _ => return type_err("'in <string>' requires string as left operand"),
        },
        // DataFrame.__contains__ checks the column labels.
        Value::Frame(f) => match needle {
            Value::Str(n) => f.has(n),
            _ => false,
        },
        // Series.__contains__ and Index.__contains__ check index labels.
        Value::Array(s) => match (&s.index, needle.as_py_number()) {
            (Some(ix), Some(x)) => ix.values.iter().any(|&v| v as f64 == x),
            (None, _) => return unsupported("'in' on a NumPy array"),
            _ => false,
        },
        Value::Index(ix) => match needle.as_py_number() {
            Some(x) => ix.values.iter().any(|&v| v as f64 == x),
            None => false,
        },
        other => {
            return type_err(format!(
                "argument of type '{}' is not iterable",
                other.type_name()
            ));
        }
    })
}

pub fn unary(op: UnaryOp, v: &Value) -> Result<Value> {
    match op {
        UnaryOp::Not => Ok(Value::Bool(!v.truthy()?)),
        UnaryOp::Pos => match v {
            Value::Bool(b) => Ok(Value::Int(i64::from(*b))),
            Value::Int(_) | Value::Float(_) | Value::Scalar(_) | Value::Array(_) => Ok(v.clone()),
            other => type_err(format!(
                "bad operand type for unary +: '{}'",
                other.type_name()
            )),
        },
        UnaryOp::Neg => match v {
            Value::Bool(b) => Ok(Value::Int(-i64::from(*b))),
            Value::Int(i) => Ok(Value::Int(i.checked_neg().ok_or_else(|| {
                EvalError::unsupported("Python integer arithmetic beyond 64 bits")
            })?)),
            Value::Float(f) => Ok(Value::Float(-f)),
            Value::Scalar(c) => Ok(Value::Scalar(array::neg(c)?)),
            Value::Array(s) => Ok(Value::Array(s.with_data(array::neg(&s.data)?))),
            other => type_err(format!(
                "bad operand type for unary -: '{}'",
                other.type_name()
            )),
        },
        UnaryOp::Invert => match v {
            // Python: ~True == -2 (an int).
            Value::Bool(b) => Ok(Value::Int(!i64::from(*b))),
            Value::Int(i) => Ok(Value::Int(!i)),
            Value::Scalar(c) => Ok(Value::Scalar(array::invert(c)?)),
            Value::Array(s) => Ok(Value::Array(s.with_data(array::invert(&s.data)?))),
            other => type_err(format!(
                "bad operand type for unary ~: '{}'",
                other.type_name()
            )),
        },
    }
}

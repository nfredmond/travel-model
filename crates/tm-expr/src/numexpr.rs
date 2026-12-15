//! The pandas-`eval` evaluator: simulate and interaction rows without `@`,
//! and `DataFrame.query` strings.
//!
//! ActivitySim calls `pandas.eval` (through `core/fast_eval.py`), which hands
//! the expression to numexpr. Two type systems meet here
//! (`docs/dtype-census.md` section 3):
//!
//! 1. numexpr computes in its own kinds: bool, int (32-bit), long (64-bit),
//!    float (32-bit), double. int8 and int16 arrays become int32, float16
//!    becomes float32, a Python int literal is int32 if it fits, a Python
//!    float literal is double, and an operation runs in the highest kind of
//!    its operands (`numexpr/expressions.py`, `commonKind`), so int64 times
//!    float32 is float32.
//! 2. pandas computes a return type from the expression's leaves
//!    (`pandas/core/computation/ops.py`, `Op.return_type`): bool for a
//!    comparison or boolean operator, otherwise `np.result_type` of every
//!    leaf's type, where a Python int literal counts as int64. The final
//!    dtype is `np.result_type(numexpr_result, return_type)`
//!    (`pandas/core/computation/align.py`, `reconstruct_object`).
//!
//! pandas also rounds a scalar to float32 when the other operand of an
//! arithmetic or comparison operator is a float32 array
//! (`pandas/core/computation/expr.py`, `_maybe_downcast_constants`), and
//! evaluates `==`/`!=` against strings in Python as `isin`.

use std::rc::Rc;

use tm_core::table::{Column, DType};

use crate::array::{self, Arith, Cmp};
use crate::ast::{BinOp, BoolOp, CmpOp, Expr, ExprKind, UnaryOp};
use crate::dtype::{self, NeKind};
use crate::error::{EvalError, Result, type_err, unsupported};
use crate::eval::Interp;
use crate::parser::{Dialect, parse};
use crate::value::{Frame, Index, Value};

/// A scalar in numexpr's world.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Num {
    Bool(bool),
    Int(i64),
    Float(f64),
}

impl Num {
    fn as_f64(self) -> f64 {
        match self {
            Num::Bool(b) => f64::from(u8::from(b)),
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }

    /// numexpr's kind for a literal constant (`getKind`): ints that fit in
    /// 32 bits are `int`, Python floats are `double`.
    fn literal_kind(self) -> NeKind {
        match self {
            Num::Bool(_) => NeKind::Bool,
            Num::Int(i) if i32::try_from(i).is_ok() => NeKind::Int,
            Num::Int(_) => NeKind::Long,
            Num::Float(_) => NeKind::Double,
        }
    }

    fn column(self) -> Column {
        match self {
            Num::Bool(b) => Column::Bool(vec![b]),
            Num::Int(i) => Column::I64(vec![i]),
            Num::Float(f) => Column::F64(vec![f]),
        }
    }
}

/// How pandas classifies a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PKind {
    Term,
    /// A comparison or boolean operator: returns bool.
    CmpBool,
    Arith,
    Unary,
}

#[derive(Clone, Debug)]
enum Data {
    /// A numexpr constant (a literal, folded in Python).
    Const(Num),
    /// An array (or a named scalar, held as one element) in the node's kind.
    Arr(Column),
}

#[derive(Clone, Debug)]
struct Node {
    kind: NeKind,
    data: Data,
    pkind: PKind,
    /// pandas `is_scalar`.
    scalar: bool,
    /// For a pandas Term holding a Python number: that number (the
    /// float32-downcast rule replaces such terms).
    term_num: Option<Num>,
    /// Types of the pandas leaf terms under this node, flattened.
    leaves: Vec<DType>,
    /// pandas `return_type`.
    ret: DType,
}

impl Node {
    fn term_array(col: Column) -> Result<Node> {
        let t = col.dtype();
        let kind = NeKind::of_array(t)?;
        let data = Data::Arr(array::cast(&col, kind.dtype())?);
        Ok(Node {
            kind,
            data,
            pkind: PKind::Term,
            scalar: false,
            term_num: None,
            leaves: vec![t],
            ret: t,
        })
    }

    /// A literal constant in the expression text.
    fn literal(n: Num) -> Node {
        let t = py_type(n);
        Node {
            kind: n.literal_kind(),
            data: Data::Const(n),
            pkind: PKind::Term,
            scalar: true,
            term_num: Some(n),
            leaves: vec![t],
            ret: t,
        }
    }

    /// A named scalar (a local variable): numexpr sees `np.asarray(x)`, so a
    /// Python int is int64 and a Python float is double.
    fn named_scalar(n: Num) -> Node {
        let t = py_type(n);
        Node {
            kind: NeKind::of_array(t).expect("numeric"),
            data: Data::Arr(array::cast(&n.column(), t).expect("numeric")),
            pkind: PKind::Term,
            scalar: true,
            term_num: Some(n),
            leaves: vec![t],
            ret: t,
        }
    }

    /// A pandas temporary holding `np.float32(x)` (the downcast rule).
    fn float32_tmp(x: f64) -> Node {
        Node {
            kind: NeKind::Float,
            data: Data::Arr(Column::F32(vec![x as f32])),
            pkind: PKind::Term,
            scalar: true,
            term_num: None,
            leaves: vec![DType::F32],
            ret: DType::F32,
        }
    }

    /// The node's values as a column of `kind` (constants as one element,
    /// cast the way numexpr casts a constant into a wider kind).
    fn column_in(&self, kind: NeKind) -> Result<Column> {
        match &self.data {
            Data::Const(n) => array::cast(&n.column(), kind.dtype()),
            Data::Arr(c) => array::cast(c, kind.dtype()),
        }
    }
}

/// `type(x)` of a Python number as NumPy sees it in `np.result_type`.
fn py_type(n: Num) -> DType {
    match n {
        Num::Bool(_) => DType::Bool,
        Num::Int(_) => DType::I64,
        Num::Float(_) => DType::F64,
    }
}

/// Where names come from.
pub trait Resolver {
    /// A bare name: a column, the index name, or (interaction rows) a local.
    fn name(&mut self, name: &str) -> Result<Value>;
    /// `@name` (query strings).
    fn local(&mut self, name: &str) -> Result<Value>;
}

/// The result of a pandas-eval row.
#[derive(Clone, Debug)]
pub struct Evaluated {
    /// The values, cast to the final dtype; one element if the expression
    /// had no arrays.
    pub values: Column,
    /// numexpr's own result type (the trace records it as `numexpr_dtype`).
    pub numexpr_dtype: DType,
}

/// Evaluate a pandas-dialect expression.
pub fn evaluate(src: &str, resolver: &mut dyn Resolver) -> Result<Evaluated> {
    let e = parse(src, Dialect::Pandas)?;
    let mut ev = NeEval { resolver };
    let node = ev.visit(&e)?;
    let ne_dtype = node.kind.dtype();
    let out = match &node.data {
        Data::Const(n) => array::cast(&n.column(), ne_dtype)?,
        Data::Arr(c) => c.clone(),
    };
    let final_t = dtype::promote(ne_dtype, node.ret)?;
    Ok(Evaluated {
        values: array::cast(&out, final_t)?,
        numexpr_dtype: ne_dtype,
    })
}

struct NeEval<'r> {
    resolver: &'r mut dyn Resolver,
}

fn num_of(v: &Value) -> Option<Num> {
    match v {
        Value::Bool(b) => Some(Num::Bool(*b)),
        Value::Int(i) => Some(Num::Int(*i)),
        Value::Float(f) => Some(Num::Float(*f)),
        _ => None,
    }
}

/// A leaf that pandas evaluates in Python before numexpr (strings and lists
/// for membership tests).
#[derive(Clone, Debug)]
enum Leaf {
    Node(Node),
    Str(String),
    List(Vec<Value>),
    /// A string or categorical column (only usable in membership tests).
    Strings(Column),
}

impl<'r> NeEval<'r> {
    fn visit(&mut self, e: &Expr) -> Result<Node> {
        match self.leaf(e)? {
            Leaf::Node(n) => Ok(n),
            Leaf::Str(_) | Leaf::List(_) | Leaf::Strings(_) => {
                unsupported("a string or list outside a comparison in a pandas expression")
            }
        }
        .map_err(|err| err.at(e.span))
    }

    fn leaf(&mut self, e: &Expr) -> Result<Leaf> {
        Ok(match &e.kind {
            ExprKind::Int(i) => Leaf::Node(Node::literal(Num::Int(*i))),
            ExprKind::Float(f) => Leaf::Node(Node::literal(Num::Float(*f))),
            ExprKind::Bool(b) => Leaf::Node(Node::literal(Num::Bool(*b))),
            ExprKind::Str(s) => Leaf::Str(s.clone()),
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                let mut vals = Vec::new();
                for x in items {
                    vals.push(match &x.kind {
                        ExprKind::Int(i) => Value::Int(*i),
                        ExprKind::Float(f) => Value::Float(*f),
                        ExprKind::Str(s) => Value::str(s),
                        ExprKind::Bool(b) => Value::Bool(*b),
                        _ => {
                            return unsupported(
                                "a list with non-literal items in a pandas expression",
                            );
                        }
                    });
                }
                Leaf::List(vals)
            }
            ExprKind::Name(n) => {
                let v = match n.strip_prefix('@') {
                    Some(local) => self.resolver.local(local)?,
                    None => self.resolver.name(n)?,
                };
                self.value_leaf(v)?
            }
            ExprKind::Unary(op, x) => Leaf::Node(self.unary(*op, x)?),
            ExprKind::Binary(op, l, r) => Leaf::Node(self.binop(*op, l, r)?),
            ExprKind::Compare(first, rest) => {
                // a < b < c is (a < b) & (b < c) (pandas visit_Compare).
                let mut parts = Vec::new();
                let mut left: &Expr = first;
                for (op, right) in rest {
                    parts.push(self.compare(*op, left, right)?);
                    left = right;
                }
                let mut acc = parts.remove(0);
                for p in parts {
                    acc = self.bool_op(BoolOp::And, acc, p)?;
                }
                Leaf::Node(acc)
            }
            ExprKind::BoolOp(op, values) => {
                let mut acc = self.visit(&values[0])?;
                for v in &values[1..] {
                    let rhs = self.visit(v)?;
                    acc = self.bool_op(*op, acc, rhs)?;
                }
                Leaf::Node(acc)
            }
            other => {
                let e2 = Expr::new(other.clone(), e.span);
                return unsupported(format!("{} in a pandas expression", e2.node_name()));
            }
        })
    }

    fn value_leaf(&mut self, v: Value) -> Result<Leaf> {
        Ok(match v {
            Value::Array(s) => match s.data {
                Column::Str(_) | Column::Cat { .. } => Leaf::Strings(s.data),
                col => Leaf::Node(Node::term_array(col)?),
            },
            Value::Index(ix) => Leaf::Node(Node::term_array(Column::I64(ix.values.clone()))?),
            Value::Str(s) => Leaf::Str(s.to_string()),
            Value::List(items) | Value::Tuple(items) => Leaf::List(items.as_ref().clone()),
            Value::Scalar(c) => {
                // A NumPy scalar: a named 0-d array of its own type.
                let t = c.dtype();
                Leaf::Node(Node {
                    kind: NeKind::of_array(t)?,
                    data: Data::Arr(array::cast(&c, NeKind::of_array(t)?.dtype())?),
                    pkind: PKind::Term,
                    scalar: true,
                    term_num: array::f64s(&c).ok().map(|v| Num::Float(v[0])),
                    leaves: vec![t],
                    ret: t,
                })
            }
            other => match num_of(&other) {
                Some(n) => Leaf::Node(Node::named_scalar(n)),
                None => {
                    return unsupported(format!("a {} in a pandas expression", other.type_name()));
                }
            },
        })
    }

    fn unary(&mut self, op: UnaryOp, x: &Expr) -> Result<Node> {
        let operand = self.visit(x)?;
        let ret = if operand.ret == DType::Bool || operand.pkind == PKind::CmpBool {
            DType::Bool
        } else {
            DType::I64
        };
        let (kind, data) = match (op, &operand.data) {
            (UnaryOp::Pos, _) => (operand.kind, operand.data.clone()),
            (UnaryOp::Neg, Data::Const(n)) => (
                operand.kind,
                Data::Const(match n {
                    Num::Int(i) => Num::Int(-i),
                    Num::Float(f) => Num::Float(-f),
                    Num::Bool(_) => return unsupported("negating a boolean constant in numexpr"),
                }),
            ),
            (UnaryOp::Neg, Data::Arr(c)) => {
                if operand.kind == NeKind::Bool {
                    return unsupported("negating booleans in numexpr");
                }
                (operand.kind, Data::Arr(array::neg(c)?))
            }
            (UnaryOp::Invert | UnaryOp::Not, Data::Const(Num::Bool(b))) => {
                (NeKind::Bool, Data::Const(Num::Bool(!b)))
            }
            (UnaryOp::Invert | UnaryOp::Not, Data::Arr(c)) if operand.kind == NeKind::Bool => {
                (NeKind::Bool, Data::Arr(array::invert(c)?))
            }
            (UnaryOp::Invert | UnaryOp::Not, _) => {
                return unsupported("~ on a non-boolean value in numexpr");
            }
        };
        Ok(Node {
            kind,
            data,
            pkind: PKind::Unary,
            scalar: operand.scalar,
            term_num: None,
            leaves: operand.leaves,
            ret,
        })
    }

    /// pandas `_maybe_downcast_constants`: a scalar Term next to a float32
    /// array becomes `np.float32(value)`.
    fn downcast(left: Node, right: Node) -> (Node, Node) {
        let f32_array = |n: &Node| !n.scalar && n.ret == DType::F32;
        let mut left = left;
        let mut right = right;
        if left.pkind == PKind::Term
            && left.scalar
            && f32_array(&right)
            && let Some(n) = left.term_num
        {
            left = Node::float32_tmp(n.as_f64());
        }
        if right.pkind == PKind::Term
            && right.scalar
            && f32_array(&left)
            && let Some(n) = right.term_num
        {
            right = Node::float32_tmp(n.as_f64());
        }
        (left, right)
    }

    fn binop(&mut self, op: BinOp, l: &Expr, r: &Expr) -> Result<Node> {
        let a = self.visit(l)?;
        let b = self.visit(r)?;
        let (a, b) = Self::downcast(a, b);
        let ar = match op {
            BinOp::Add => Arith::Add,
            BinOp::Sub => Arith::Sub,
            BinOp::Mul => Arith::Mul,
            BinOp::Div => Arith::Div,
            BinOp::Pow => Arith::Pow,
            BinOp::FloorDiv | BinOp::Mod => {
                return unsupported(format!("operator {} in a pandas expression", op.symbol()));
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                return unsupported(format!("operator {} in a pandas expression", op.symbol()));
            }
        };
        let mut leaves = a.leaves.clone();
        leaves.extend(b.leaves.iter().copied());
        let ret = promote_all(&leaves)?;
        let scalar = a.scalar && b.scalar;
        // numexpr folds operations on two literal constants in Python.
        if let (Data::Const(x), Data::Const(y)) = (&a.data, &b.data) {
            let n = fold(ar, *x, *y)?;
            return Ok(Node {
                kind: n.literal_kind(),
                data: Data::Const(n),
                pkind: PKind::Arith,
                scalar,
                term_num: None,
                leaves,
                ret,
            });
        }
        let common = a.kind.max(b.kind);
        let (kind, data) = match ar {
            Arith::Div => {
                // truediv_op: integer kinds divide in double. With numexpr's
                // default "aggressive" optimization, dividing a float or
                // double by a constant of the same kind multiplies by its
                // reciprocal.
                if let Data::Const(c) = &b.data
                    && a.kind == b.kind
                    && matches!(a.kind, NeKind::Float | NeKind::Double)
                {
                    let recip = Node::literal(Num::Float(1.0 / c.as_f64()));
                    let col = array::arith(
                        Arith::Mul,
                        &a.column_in(a.kind)?,
                        &recip.column_in(a.kind)?,
                        a.kind.dtype(),
                    )?;
                    return Ok(Node {
                        kind: a.kind,
                        data: Data::Arr(col),
                        pkind: PKind::Arith,
                        scalar,
                        term_num: None,
                        leaves,
                        ret,
                    });
                }
                let k = if common <= NeKind::Long {
                    NeKind::Double
                } else {
                    common
                };
                (
                    k,
                    array::arith(Arith::Div, &a.column_in(k)?, &b.column_in(k)?, k.dtype())?,
                )
            }
            Arith::Pow => {
                if let Data::Const(c) = &b.data {
                    let x = c.as_f64();
                    if x == 1.0 {
                        (a.kind, a.column_in(a.kind)?)
                    } else if x == 2.0 {
                        let col = a.column_in(a.kind)?;
                        (
                            a.kind,
                            array::arith(Arith::Mul, &col, &col, a.kind.dtype())?,
                        )
                    } else {
                        return unsupported(format!(
                            "** {x} in a pandas expression (numexpr rewrites constant powers)"
                        ));
                    }
                } else {
                    return unsupported("** with a non-constant exponent in a pandas expression");
                }
            }
            _ => (
                common,
                array::arith(
                    ar,
                    &a.column_in(common)?,
                    &b.column_in(common)?,
                    common.dtype(),
                )?,
            ),
        };
        Ok(Node {
            kind,
            data: Data::Arr(data),
            pkind: PKind::Arith,
            scalar,
            term_num: None,
            leaves,
            ret,
        })
    }

    fn compare(&mut self, op: CmpOp, l: &Expr, r: &Expr) -> Result<Node> {
        let a = self.leaf(l)?;
        let b = self.leaf(r)?;
        // pandas evaluates ==, !=, in, and not in against strings and lists
        // in Python (as isin), giving a boolean temporary.
        let membership = matches!(op, CmpOp::Eq | CmpOp::Ne | CmpOp::In | CmpOp::NotIn);
        let stringy = |x: &Leaf| matches!(x, Leaf::Str(_) | Leaf::List(_) | Leaf::Strings(_));
        if stringy(&a) || stringy(&b) {
            if !membership {
                return unsupported(format!(
                    "'{}' with strings in a pandas expression",
                    op.symbol()
                ));
            }
            let negate = matches!(op, CmpOp::Ne | CmpOp::NotIn);
            let mask = membership_mask(&a, &b)?;
            let mask: Vec<bool> = if negate {
                mask.into_iter().map(|x| !x).collect()
            } else {
                mask
            };
            return Ok(Node {
                kind: NeKind::Bool,
                data: Data::Arr(Column::Bool(mask)),
                pkind: PKind::Term,
                scalar: false,
                term_num: None,
                leaves: vec![DType::Bool],
                ret: DType::Bool,
            });
        }
        let (Leaf::Node(a), Leaf::Node(b)) = (a, b) else {
            unreachable!()
        };
        let (a, b) = Self::downcast(a, b);
        let c = match op {
            CmpOp::Eq => Cmp::Eq,
            CmpOp::Ne => Cmp::Ne,
            CmpOp::Lt => Cmp::Lt,
            CmpOp::Le => Cmp::Le,
            CmpOp::Gt => Cmp::Gt,
            CmpOp::Ge => Cmp::Ge,
            other => return unsupported(format!("'{}' in a pandas expression", other.symbol())),
        };
        let mut leaves = a.leaves.clone();
        leaves.extend(b.leaves.iter().copied());
        let scalar = a.scalar && b.scalar;
        let data = if let (Data::Const(x), Data::Const(y)) = (&a.data, &b.data) {
            let r = array::compare(c, &x.column(), &y.column(), DType::F64)?;
            Data::Const(Num::Bool(r[0]))
        } else {
            let k = a.kind.max(b.kind);
            Data::Arr(Column::Bool(array::compare(
                c,
                &a.column_in(k)?,
                &b.column_in(k)?,
                k.dtype(),
            )?))
        };
        Ok(Node {
            kind: NeKind::Bool,
            data,
            pkind: PKind::CmpBool,
            scalar,
            term_num: None,
            leaves,
            ret: DType::Bool,
        })
    }

    fn bool_op(&mut self, op: BoolOp, a: Node, b: Node) -> Result<Node> {
        if a.kind != NeKind::Bool || b.kind != NeKind::Bool {
            return unsupported("& or | on non-boolean values in a pandas expression");
        }
        let mut leaves = a.leaves.clone();
        leaves.extend(b.leaves.iter().copied());
        let scalar = a.scalar && b.scalar;
        let lg = match op {
            BoolOp::And => array::Logic::And,
            BoolOp::Or => array::Logic::Or,
        };
        let data =
            if let (Data::Const(Num::Bool(x)), Data::Const(Num::Bool(y))) = (&a.data, &b.data) {
                Data::Const(Num::Bool(match op {
                    BoolOp::And => *x && *y,
                    BoolOp::Or => *x || *y,
                }))
            } else {
                Data::Arr(array::logic(
                    lg,
                    &a.column_in(NeKind::Bool)?,
                    &b.column_in(NeKind::Bool)?,
                    DType::Bool,
                )?)
            };
        Ok(Node {
            kind: NeKind::Bool,
            data,
            pkind: PKind::CmpBool,
            scalar,
            term_num: None,
            leaves,
            ret: DType::Bool,
        })
    }
}

fn promote_all(leaves: &[DType]) -> Result<DType> {
    let mut t = leaves[0];
    for &x in &leaves[1..] {
        t = dtype::promote(t, x)?;
    }
    Ok(t)
}

/// Python arithmetic on two constants (numexpr folds them before compiling).
fn fold(op: Arith, x: Num, y: Num) -> Result<Num> {
    let ints = |n: Num| match n {
        Num::Bool(b) => Some(i64::from(b)),
        Num::Int(i) => Some(i),
        Num::Float(_) => None,
    };
    if let (Some(a), Some(b)) = (ints(x), ints(y)) {
        let overflow = || EvalError::unsupported("constant arithmetic beyond 64 bits");
        return Ok(match op {
            Arith::Add => Num::Int(a.checked_add(b).ok_or_else(overflow)?),
            Arith::Sub => Num::Int(a.checked_sub(b).ok_or_else(overflow)?),
            Arith::Mul => Num::Int(a.checked_mul(b).ok_or_else(overflow)?),
            Arith::Div => {
                if b == 0 {
                    return type_err("division by zero");
                }
                Num::Float(a as f64 / b as f64)
            }
            Arith::Pow if b >= 0 => Num::Int(
                a.checked_pow(u32::try_from(b).map_err(|_| overflow())?)
                    .ok_or_else(overflow)?,
            ),
            Arith::Pow => Num::Float(tm_core::math::pow(a as f64, b as f64)),
            _ => return unsupported("// or % on constants in a pandas expression"),
        });
    }
    let (a, b) = (x.as_f64(), y.as_f64());
    Ok(Num::Float(match op {
        Arith::Add => a + b,
        Arith::Sub => a - b,
        Arith::Mul => a * b,
        Arith::Div => {
            if b == 0.0 {
                return type_err("float division by zero");
            }
            a / b
        }
        Arith::Pow => tm_core::math::pow(a, b),
        _ => return unsupported("// or % on constants in a pandas expression"),
    }))
}

fn membership_mask(a: &Leaf, b: &Leaf) -> Result<Vec<bool>> {
    let (col, wanted): (&Column, Vec<Value>) = match (a, b) {
        (Leaf::Strings(c), Leaf::Str(s)) | (Leaf::Str(s), Leaf::Strings(c)) => {
            (c, vec![Value::str(s)])
        }
        (Leaf::Strings(c), Leaf::List(v)) | (Leaf::List(v), Leaf::Strings(c)) => (c, v.clone()),
        (Leaf::Node(n), Leaf::List(v)) | (Leaf::List(v), Leaf::Node(n)) => match &n.data {
            Data::Arr(c) => {
                let x = array::f64s(c)?;
                let w: Vec<f64> = v.iter().filter_map(Value::as_py_number).collect();
                return Ok(x.iter().map(|v| w.contains(v)).collect());
            }
            Data::Const(_) => return unsupported("membership test of a constant"),
        },
        (Leaf::Node(n), Leaf::Str(_)) | (Leaf::Str(_), Leaf::Node(n)) => {
            // A numeric column never equals a string.
            let len = match &n.data {
                Data::Arr(c) => c.len(),
                Data::Const(_) => 1,
            };
            return Ok(vec![false; len]);
        }
        _ => return unsupported("this membership test in a pandas expression"),
    };
    let labels = array::labels(col)?;
    let wanted: Vec<&str> = wanted.iter().filter_map(Value::as_str).collect();
    Ok(labels
        .iter()
        .map(|l| l.as_deref().is_some_and(|x| wanted.contains(&x)))
        .collect())
}

/// Names for a frame's pandas-eval rows: columns, then the index name, then
/// (optionally) locals from the interpreter, which interaction rows put
/// first (`core/interaction_simulate.py:313`, `resolvers=[locals_d]`).
pub struct FrameResolver<'a, 'h> {
    pub frame: &'a Frame,
    pub interp: Option<&'a mut Interp<'h>>,
    pub locals_first: bool,
}

impl FrameResolver<'_, '_> {
    fn column(&self, name: &str) -> Option<Value> {
        if let Some(c) = self.frame.column(name) {
            return Some(Value::array(c.clone()));
        }
        if self.frame.index.name.as_deref() == Some(name) {
            return Some(Value::Index(Rc::new(Index {
                name: self.frame.index.name.clone(),
                values: self.frame.index.values.clone(),
            })));
        }
        None
    }
}

impl Resolver for FrameResolver<'_, '_> {
    fn name(&mut self, name: &str) -> Result<Value> {
        if name == "True" || name == "False" {
            return Ok(Value::Bool(name == "True"));
        }
        if self.locals_first
            && let Some(me) = self.interp.as_ref()
            && let Some(v) = me.lookup_bound(name)
        {
            return Ok(v);
        }
        self.column(name).ok_or_else(|| EvalError::name(name))
    }

    fn local(&mut self, name: &str) -> Result<Value> {
        match self.interp.as_mut() {
            Some(me) => me.lookup(name),
            None => Err(EvalError::name(name)),
        }
    }
}

/// `DataFrame.query(q)`: the boolean mask of rows to keep.
pub fn eval_query(me: &mut Interp<'_>, frame: &Frame, q: &str) -> Result<Vec<bool>> {
    let mut r = FrameResolver {
        frame,
        interp: Some(me),
        locals_first: false,
    };
    let out = evaluate(q, &mut r)?;
    let mask = match out.values {
        Column::Bool(b) => b,
        other => {
            return type_err(format!(
                "query expression gave {} values, not booleans",
                other.dtype()
            ));
        }
    };
    if mask.len() == 1 && frame.len() != 1 {
        return Ok(vec![mask[0]; frame.len()]);
    }
    Ok(mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Frame;

    fn frame() -> Frame {
        let mut f = Frame::new(Index::new(Some("person_id"), vec![1, 2, 3]));
        f.set("ptype", Column::I8(vec![1, 2, 1]));
        f.set("kids", Column::I8(vec![0, 3, 1]));
        f.set("time", Column::F32(vec![10.5, 20.25, 1.0]));
        f.set("overlap", Column::F16(vec![0.0, 1.0, 2.0]));
        f.set("big", Column::I64(vec![5, 6, 7]));
        f.set("flag", Column::Bool(vec![true, false, true]));
        f.set(
            "kind",
            Column::Str(vec![Some("work".into()), Some("school".into()), None]),
        );
        f
    }

    fn run(src: &str) -> Evaluated {
        let f = frame();
        let mut r = FrameResolver {
            frame: &f,
            interp: None,
            locals_first: false,
        };
        evaluate(src, &mut r).unwrap_or_else(|e| panic!("{src}: {e}"))
    }

    #[test]
    fn census_section_3_patterns() {
        // bool * int8 -> numexpr int32, pandas int64 (the literal 1 is int64).
        let e = run("(ptype == 1) * (kids)");
        assert_eq!(e.numexpr_dtype, DType::I32);
        assert_eq!(e.values, Column::I64(vec![0, 0, 1]));
        // A bare int8 column -> int32.
        let e = run("kids");
        assert_eq!(e.values.dtype(), DType::I32);
        // float16 -> float32.
        let e = run("overlap");
        assert_eq!(e.values.dtype(), DType::F32);
        // bool * float32 -> numexpr float32, pandas float64.
        let e = run("(ptype == 1) * time");
        assert_eq!(e.numexpr_dtype, DType::F32);
        assert_eq!(e.values.dtype(), DType::F64);
        // The literal 1: numexpr int32, pandas int64.
        let e = run("1");
        assert_eq!(e.numexpr_dtype, DType::I32);
        assert_eq!(e.values, Column::I64(vec![1]));
    }

    #[test]
    fn float_constant_rounds_to_float32() {
        let e = run("time * 2.1");
        assert_eq!(
            e.values,
            Column::F32(vec![10.5f32 * 2.1f32, 20.25f32 * 2.1f32, 2.1f32])
        );
        // Without a float32 array the constant stays double.
        let e = run("big * 2.1");
        assert_eq!(e.values.dtype(), DType::F64);
    }

    #[test]
    fn int64_times_float32_is_float32_in_numexpr() {
        // numexpr's kind order puts float above long; pandas then widens.
        let e = run("big * time");
        assert_eq!(e.numexpr_dtype, DType::F32);
        assert_eq!(e.values.dtype(), DType::F64);
        assert_eq!(
            e.values,
            Column::F64(vec![
                f64::from(5.0f32 * 10.5),
                f64::from(6.0f32 * 20.25),
                7.0
            ])
        );
    }

    #[test]
    fn ampersand_has_boolean_precedence() {
        let e = run("flag & ptype == 1");
        assert_eq!(e.values, Column::Bool(vec![true, false, true]));
    }

    #[test]
    fn string_equality_is_membership() {
        let e = run("kind == 'work'");
        assert_eq!(e.values, Column::Bool(vec![true, false, false]));
        let e = run("kind != 'work'");
        assert_eq!(e.values, Column::Bool(vec![false, true, true]));
    }

    #[test]
    fn chained_comparison() {
        let e = run("1 <= kids <= 3");
        assert_eq!(e.values, Column::Bool(vec![false, true, true]));
    }
}

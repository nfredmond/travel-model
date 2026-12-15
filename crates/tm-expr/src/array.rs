//! Element-wise kernels on typed columns, computed in the type NumPy would
//! use.
//!
//! The caller decides the computation type (see [`crate::dtype`]); these
//! functions cast the operands to it and compute. A one-element operand is
//! broadcast. Float16 values are computed in float32 and rounded back to
//! half precision after every operation, as NumPy's half loops do.

use tm_core::math;
use tm_core::table::{Column, DType, round_f64_to_f16, round_to_f16};

use crate::error::{EvalError, Result, type_err};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Logic {
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    #[inline]
    fn on<T: PartialOrd>(self, a: T, b: T) -> bool {
        match self {
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
            Cmp::Lt => a < b,
            Cmp::Le => a <= b,
            Cmp::Gt => a > b,
            Cmp::Ge => a >= b,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UFunc {
    Exp,
    Log,
    Log1p,
    Sqrt,
}

/// Length after broadcasting two operands.
pub fn broadcast_len(a: usize, b: usize) -> Result<usize> {
    if a == b || b == 1 {
        Ok(a)
    } else if a == 1 {
        Ok(b)
    } else {
        type_err(format!(
            "operands could not be broadcast together with shapes ({a},) ({b},)"
        ))
    }
}

#[inline]
fn at<T: Copy>(v: &[T], i: usize) -> T {
    if v.len() == 1 { v[0] } else { v[i] }
}

/// Values as f64 (exact for every type except int64 beyond 2^53).
pub fn f64s(c: &Column) -> Result<Vec<f64>> {
    c.to_f64()
        .ok_or_else(|| EvalError::type_error(format!("expected numbers, found {}", c.dtype())))
}

/// Values cast to float32 as NumPy's `astype(float32)` does.
pub fn f32s(c: &Column) -> Result<Vec<f32>> {
    Ok(match c {
        Column::F32(v) | Column::F16(v) => v.clone(),
        Column::F64(v) => v.iter().map(|&x| x as f32).collect(),
        Column::I64(v) => v.iter().map(|&x| x as f32).collect(),
        Column::U64(v) => v.iter().map(|&x| x as f32).collect(),
        Column::I32(v) => v.iter().map(|&x| x as f32).collect(),
        Column::U32(v) => v.iter().map(|&x| x as f32).collect(),
        other => f64s(other)?.into_iter().map(|x| x as f32).collect(),
    })
}

/// Values cast to float16 (held as f32).
fn f16s(c: &Column) -> Result<Vec<f32>> {
    Ok(match c {
        Column::F16(v) => v.clone(),
        Column::F32(v) => v.iter().map(|&x| round_to_f16(x)).collect(),
        other => f64s(other)?.into_iter().map(round_f64_to_f16).collect(),
    })
}

/// Integer and boolean values as i128 (no loss for any integer type).
fn i128s(c: &Column) -> Option<Vec<i128>> {
    Some(match c {
        Column::Bool(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::I8(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::I16(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::I32(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::I64(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::U8(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::U16(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::U32(v) => v.iter().map(|&x| i128::from(x)).collect(),
        Column::U64(v) => v.iter().map(|&x| i128::from(x)).collect(),
        _ => return None,
    })
}

/// Truth values (`astype(bool)`): nonzero is true, NaN is true.
pub fn bools(c: &Column) -> Result<Vec<bool>> {
    Ok(match c {
        Column::Bool(v) => v.clone(),
        other => match i128s(other) {
            Some(v) => v.into_iter().map(|x| x != 0).collect(),
            None => f64s(other)?.into_iter().map(|x| x != 0.0).collect(),
        },
    })
}

/// Build an integer column of `t` from i128 values, wrapping as C casts do.
fn ints_to(t: DType, v: impl Iterator<Item = i128>) -> Column {
    match t {
        DType::I8 => Column::I8(v.map(|x| x as i8).collect()),
        DType::I16 => Column::I16(v.map(|x| x as i16).collect()),
        DType::I32 => Column::I32(v.map(|x| x as i32).collect()),
        DType::I64 => Column::I64(v.map(|x| x as i64).collect()),
        DType::U8 => Column::U8(v.map(|x| x as u8).collect()),
        DType::U16 => Column::U16(v.map(|x| x as u16).collect()),
        DType::U32 => Column::U32(v.map(|x| x as u32).collect()),
        DType::U64 => Column::U64(v.map(|x| x as u64).collect()),
        _ => unreachable!("ints_to called with {t}"),
    }
}

/// `astype(t)` with NumPy's casting. Casting a NaN or infinity to an integer
/// is an error, as it is in pandas (`IntCastingNaNError`). Strings and
/// categoricals are not cast here.
pub fn cast(c: &Column, t: DType) -> Result<Column> {
    if c.dtype() == t {
        return Ok(c.clone());
    }
    Ok(match t {
        DType::Bool => Column::Bool(bools(c)?),
        DType::F64 => Column::F64(f64s(c)?),
        DType::F32 => Column::F32(f32s(c)?),
        DType::F16 => Column::F16(f16s(c)?),
        t if t.is_integer() => match i128s(c) {
            Some(v) => ints_to(t, v.into_iter()),
            None => {
                let v = f64s(c)?;
                if v.iter().any(|x| !x.is_finite()) {
                    return type_err("cannot convert non-finite values (NA or inf) to integer");
                }
                ints_to(t, v.into_iter().map(|x| x.trunc() as i128))
            }
        },
        _ => return type_err(format!("cannot cast {} to {t}", c.dtype())),
    })
}

fn float_floor_div(a: f64, b: f64) -> f64 {
    // npy_divmod (numpy/_core/src/npymath/npy_math_internal.h.src).
    if b == 0.0 {
        return a / b;
    }
    let m = a % b;
    let mut div = (a - m) / b;
    if m != 0.0 && ((b < 0.0) != (m < 0.0)) {
        div -= 1.0;
    }
    if div != 0.0 {
        let floordiv = div.floor();
        if div - floordiv > 0.5 {
            floordiv + 1.0
        } else {
            floordiv
        }
    } else {
        (0.0f64).copysign(a / b)
    }
}

fn float_mod(a: f64, b: f64) -> f64 {
    if b == 0.0 {
        return a % b;
    }
    let m = a % b;
    if m != 0.0 {
        if (b < 0.0) != (m < 0.0) { m + b } else { m }
    } else {
        (0.0f64).copysign(b)
    }
}

fn arith_f64(op: Arith, x: f64, y: f64) -> f64 {
    match op {
        Arith::Add => x + y,
        Arith::Sub => x - y,
        Arith::Mul => x * y,
        Arith::Div => x / y,
        Arith::FloorDiv => float_floor_div(x, y),
        Arith::Mod => float_mod(x, y),
        Arith::Pow => math::pow(x, y),
    }
}

fn arith_f32(op: Arith, x: f32, y: f32) -> f32 {
    match op {
        Arith::Add => x + y,
        Arith::Sub => x - y,
        Arith::Mul => x * y,
        Arith::Div => x / y,
        Arith::FloorDiv => float_floor_div(f64::from(x), f64::from(y)) as f32,
        Arith::Mod => float_mod(f64::from(x), f64::from(y)) as f32,
        Arith::Pow => math::pow_f32(x, y),
    }
}

fn arith_int(op: Arith, x: i128, y: i128) -> Result<i128> {
    Ok(match op {
        Arith::Add => x.wrapping_add(y),
        Arith::Sub => x.wrapping_sub(y),
        Arith::Mul => x.wrapping_mul(y),
        // NumPy returns 0 (with a warning) for integer division by zero.
        Arith::FloorDiv => {
            if y == 0 {
                0
            } else {
                x.div_euclid(y) - if y < 0 && x.rem_euclid(y) != 0 { 1 } else { 0 }
            }
        }
        Arith::Mod => {
            if y == 0 {
                0
            } else {
                let m = x % y;
                if m != 0 && ((m < 0) != (y < 0)) {
                    m + y
                } else {
                    m
                }
            }
        }
        Arith::Pow => {
            if y < 0 {
                return type_err("integers to negative integer powers are not allowed");
            }
            let mut acc: i128 = 1;
            for _ in 0..y.min(128) {
                acc = acc.wrapping_mul(x);
            }
            acc
        }
        Arith::Div => unreachable!("true division is computed in floating point"),
    })
}

/// `a op b` computed in `out`. For `Div` the caller passes a float type.
pub fn arith(op: Arith, a: &Column, b: &Column, out: DType) -> Result<Column> {
    let n = broadcast_len(a.len(), b.len())?;
    Ok(match out {
        DType::F64 => {
            let (x, y) = (f64s(a)?, f64s(b)?);
            Column::F64(
                (0..n)
                    .map(|i| arith_f64(op, at(&x, i), at(&y, i)))
                    .collect(),
            )
        }
        DType::F32 => {
            let (x, y) = (f32s(a)?, f32s(b)?);
            Column::F32(
                (0..n)
                    .map(|i| arith_f32(op, at(&x, i), at(&y, i)))
                    .collect(),
            )
        }
        DType::F16 => {
            let (x, y) = (f16s(a)?, f16s(b)?);
            Column::F16(
                (0..n)
                    .map(|i| round_to_f16(arith_f32(op, at(&x, i), at(&y, i))))
                    .collect(),
            )
        }
        DType::Bool => {
            let (x, y) = (bools(a)?, bools(b)?);
            match op {
                Arith::Add => Column::Bool((0..n).map(|i| at(&x, i) || at(&y, i)).collect()),
                Arith::Mul => Column::Bool((0..n).map(|i| at(&x, i) && at(&y, i)).collect()),
                Arith::Sub => {
                    return type_err("numpy boolean subtract, the `-` operator, is not supported");
                }
                other => return type_err(format!("{other:?} is not defined for booleans")),
            }
        }
        t if t.is_integer() => {
            let x = i128s(&cast(a, t)?).expect("integer column");
            let y = i128s(&cast(b, t)?).expect("integer column");
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(arith_int(op, at(&x, i), at(&y, i))?);
            }
            ints_to(t, out.into_iter())
        }
        t => return type_err(format!("arithmetic in {t} is not supported")),
    })
}

/// Bitwise or logical `&`, `|`, `^` in `out` (bool or an integer type).
pub fn logic(op: Logic, a: &Column, b: &Column, out: DType) -> Result<Column> {
    let n = broadcast_len(a.len(), b.len())?;
    Ok(match out {
        DType::Bool => {
            let (x, y) = (bools(a)?, bools(b)?);
            Column::Bool(
                (0..n)
                    .map(|i| {
                        let (p, q) = (at(&x, i), at(&y, i));
                        match op {
                            Logic::And => p && q,
                            Logic::Or => p || q,
                            Logic::Xor => p != q,
                        }
                    })
                    .collect(),
            )
        }
        t if t.is_integer() => {
            let x = i128s(&cast(a, t)?).expect("integer column");
            let y = i128s(&cast(b, t)?).expect("integer column");
            ints_to(
                t,
                (0..n).map(|i| {
                    let (p, q) = (at(&x, i), at(&y, i));
                    match op {
                        Logic::And => p & q,
                        Logic::Or => p | q,
                        Logic::Xor => p ^ q,
                    }
                }),
            )
        }
        t => return type_err(format!("bitwise operations are not defined for {t}")),
    })
}

/// Compare in type `t` (the promoted type of the operands). Integer and
/// boolean operands compare exactly; floats compare after both are cast to
/// `t`, so a float32 array meets a Python float in float32.
pub fn compare(op: Cmp, a: &Column, b: &Column, t: DType) -> Result<Vec<bool>> {
    let n = broadcast_len(a.len(), b.len())?;
    if !t.is_float()
        && let (Some(x), Some(y)) = (i128s(a), i128s(b))
    {
        return Ok((0..n).map(|i| op.on(at(&x, i), at(&y, i))).collect());
    }
    let (x, y) = match t {
        DType::F32 => (
            f32s(a)?.into_iter().map(f64::from).collect::<Vec<_>>(),
            f32s(b)?.into_iter().map(f64::from).collect::<Vec<_>>(),
        ),
        DType::F16 => (
            f16s(a)?.into_iter().map(f64::from).collect(),
            f16s(b)?.into_iter().map(f64::from).collect(),
        ),
        _ => (f64s(a)?, f64s(b)?),
    };
    Ok((0..n).map(|i| op.on(at(&x, i), at(&y, i))).collect())
}

/// Compare strings (or categorical labels) with a Python string.
pub fn compare_str(op: Cmp, a: &Column, s: &str) -> Result<Vec<bool>> {
    let labels = labels(a)?;
    match op {
        Cmp::Eq => Ok(labels.iter().map(|l| l.as_deref() == Some(s)).collect()),
        Cmp::Ne => Ok(labels.iter().map(|l| l.as_deref() != Some(s)).collect()),
        _ => Ok(labels
            .iter()
            .map(|l| match l {
                Some(l) => op.on(l.as_str(), s),
                None => false,
            })
            .collect()),
    }
}

/// String labels of a string or categorical column (`None` for missing).
pub fn labels(c: &Column) -> Result<Vec<Option<String>>> {
    match c {
        Column::Str(v) => Ok(v.clone()),
        Column::Cat {
            codes, categories, ..
        } => Ok(codes
            .iter()
            .map(|&k| {
                if k < 0 {
                    None
                } else {
                    Some(categories[k as usize].clone())
                }
            })
            .collect()),
        other => type_err(format!("expected strings, found {}", other.dtype())),
    }
}

/// `-x`.
pub fn neg(c: &Column) -> Result<Column> {
    Ok(match c {
        Column::Bool(_) => {
            return type_err("the numpy boolean negative, the `-` operator, is not supported");
        }
        Column::F64(v) => Column::F64(v.iter().map(|x| -x).collect()),
        Column::F32(v) => Column::F32(v.iter().map(|x| -x).collect()),
        Column::F16(v) => Column::F16(v.iter().map(|x| -x).collect()),
        other if other.dtype().is_integer() => {
            let v = i128s(other).expect("integer column");
            ints_to(other.dtype(), v.into_iter().map(|x| x.wrapping_neg()))
        }
        other => return type_err(format!("bad operand type for unary -: {}", other.dtype())),
    })
}

/// `~x`: logical not for booleans, bitwise not for integers.
pub fn invert(c: &Column) -> Result<Column> {
    Ok(match c {
        Column::Bool(v) => Column::Bool(v.iter().map(|x| !x).collect()),
        other if other.dtype().is_integer() => {
            let v = i128s(other).expect("integer column");
            ints_to(other.dtype(), v.into_iter().map(|x| !x))
        }
        other => return type_err(format!("bad operand type for unary ~: {}", other.dtype())),
    })
}

fn ufunc_f64(f: UFunc, x: f64) -> f64 {
    match f {
        UFunc::Exp => math::exp(x),
        UFunc::Log => math::ln(x),
        UFunc::Log1p => math::log1p(x),
        UFunc::Sqrt => math::sqrt(x),
    }
}

fn ufunc_f32(f: UFunc, x: f32) -> f32 {
    match f {
        UFunc::Exp => math::exp_f32(x),
        UFunc::Log => math::ln_f32(x),
        UFunc::Log1p => math::log1p_f32(x),
        UFunc::Sqrt => math::sqrt_f32(x),
    }
}

/// A float ufunc in output type `out` (see
/// [`crate::dtype::float_ufunc_type`]). Half precision is computed in
/// float32 and rounded, as NumPy's half loops do.
pub fn ufunc(f: UFunc, c: &Column, out: DType) -> Result<Column> {
    Ok(match out {
        DType::F64 => Column::F64(f64s(c)?.into_iter().map(|x| ufunc_f64(f, x)).collect()),
        DType::F32 => Column::F32(f32s(c)?.into_iter().map(|x| ufunc_f32(f, x)).collect()),
        DType::F16 => Column::F16(
            f16s(c)?
                .into_iter()
                .map(|x| round_to_f16(ufunc_f32(f, x)))
                .collect(),
        ),
        t => return type_err(format!("ufunc output type {t} is not a float")),
    })
}

/// Select `a` where `cond`, else `b`, in type `out`.
pub fn select(cond: &[bool], a: &Column, b: &Column, out: DType) -> Result<Column> {
    let n = broadcast_len(broadcast_len(cond.len(), a.len())?, b.len())?;
    let pick: Vec<(bool, usize)> = (0..n).map(|i| (at(cond, i), i)).collect();
    if matches!(out, DType::Str) {
        let (x, y) = (labels(a)?, labels(b)?);
        return Ok(Column::Str(
            pick.iter()
                .map(|&(c, i)| {
                    if c {
                        x[if x.len() == 1 { 0 } else { i }].clone()
                    } else {
                        y[if y.len() == 1 { 0 } else { i }].clone()
                    }
                })
                .collect(),
        ));
    }
    let (x, y) = (cast(a, out)?, cast(b, out)?);
    macro_rules! sel {
        ($v:ident, $p:expr, $q:expr) => {
            Column::$v(
                pick.iter()
                    .map(|&(c, i)| if c { at($p, i) } else { at($q, i) })
                    .collect(),
            )
        };
    }
    Ok(match (&x, &y) {
        (Column::Bool(p), Column::Bool(q)) => sel!(Bool, p, q),
        (Column::I8(p), Column::I8(q)) => sel!(I8, p, q),
        (Column::I16(p), Column::I16(q)) => sel!(I16, p, q),
        (Column::I32(p), Column::I32(q)) => sel!(I32, p, q),
        (Column::I64(p), Column::I64(q)) => sel!(I64, p, q),
        (Column::U8(p), Column::U8(q)) => sel!(U8, p, q),
        (Column::U16(p), Column::U16(q)) => sel!(U16, p, q),
        (Column::U32(p), Column::U32(q)) => sel!(U32, p, q),
        (Column::U64(p), Column::U64(q)) => sel!(U64, p, q),
        (Column::F16(p), Column::F16(q)) => sel!(F16, p, q),
        (Column::F32(p), Column::F32(q)) => sel!(F32, p, q),
        (Column::F64(p), Column::F64(q)) => sel!(F64, p, q),
        _ => {
            return type_err(format!(
                "cannot select between {} and {}",
                a.dtype(),
                b.dtype()
            ));
        }
    })
}

/// `np.minimum` / `np.maximum` in type `out`. NaN propagates.
pub fn min_max(is_max: bool, a: &Column, b: &Column, out: DType) -> Result<Column> {
    let n = broadcast_len(a.len(), b.len())?;
    fn pick(is_max: bool, x: f64, y: f64) -> f64 {
        if x.is_nan() || y.is_nan() {
            return f64::NAN;
        }
        if is_max {
            if x >= y { x } else { y }
        } else if x <= y {
            x
        } else {
            y
        }
    }
    Ok(match out {
        DType::F64 => {
            let (x, y) = (f64s(a)?, f64s(b)?);
            Column::F64((0..n).map(|i| pick(is_max, at(&x, i), at(&y, i))).collect())
        }
        DType::F32 => {
            let (x, y) = (f32s(a)?, f32s(b)?);
            Column::F32(
                (0..n)
                    .map(|i| pick(is_max, f64::from(at(&x, i)), f64::from(at(&y, i))) as f32)
                    .collect(),
            )
        }
        DType::F16 => {
            let (x, y) = (f16s(a)?, f16s(b)?);
            Column::F16(
                (0..n)
                    .map(|i| pick(is_max, f64::from(at(&x, i)), f64::from(at(&y, i))) as f32)
                    .collect(),
            )
        }
        DType::Bool => {
            let (x, y) = (bools(a)?, bools(b)?);
            Column::Bool(
                (0..n)
                    .map(|i| {
                        if is_max {
                            at(&x, i) || at(&y, i)
                        } else {
                            at(&x, i) && at(&y, i)
                        }
                    })
                    .collect(),
            )
        }
        t if t.is_integer() => {
            let x = i128s(&cast(a, t)?).expect("integer column");
            let y = i128s(&cast(b, t)?).expect("integer column");
            ints_to(
                t,
                (0..n).map(|i| {
                    if is_max {
                        at(&x, i).max(at(&y, i))
                    } else {
                        at(&x, i).min(at(&y, i))
                    }
                }),
            )
        }
        t => return type_err(format!("minimum/maximum in {t} is not supported")),
    })
}

/// NaN flags (false for types that cannot hold NaN; `None` for strings).
pub fn isnan(c: &Column) -> Vec<bool> {
    match c {
        Column::F64(v) => v.iter().map(|x| x.is_nan()).collect(),
        Column::F32(v) | Column::F16(v) => v.iter().map(|x| x.is_nan()).collect(),
        Column::Str(v) => v.iter().map(Option::is_none).collect(),
        Column::Cat { codes, .. } => codes.iter().map(|&k| k < 0).collect(),
        other => vec![false; other.len()],
    }
}

/// A one-element column holding a Python number cast to `t` (NEP 50: a weak
/// scalar takes the array's type). Fails when an integer does not fit, as
/// NumPy 2 raises `OverflowError`.
pub fn weak_scalar(v: f64, is_int: bool, int_value: i64, t: DType) -> Result<Column> {
    if t.is_integer() && is_int {
        let fits = match t {
            DType::I8 => i8::try_from(int_value).is_ok(),
            DType::I16 => i16::try_from(int_value).is_ok(),
            DType::I32 => i32::try_from(int_value).is_ok(),
            DType::U8 => u8::try_from(int_value).is_ok(),
            DType::U16 => u16::try_from(int_value).is_ok(),
            DType::U32 => u32::try_from(int_value).is_ok(),
            DType::U64 => int_value >= 0,
            _ => true,
        };
        if !fits {
            return type_err(format!("Python integer {int_value} out of bounds for {t}"));
        }
        return cast(&Column::I64(vec![int_value]), t);
    }
    if is_int && t.is_float() {
        // An int converts to the float type directly (one rounding).
        return cast(&Column::I64(vec![int_value]), t);
    }
    cast(&Column::F64(vec![v]), t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float32_arithmetic_rounds_in_float32() {
        // 0.1 rounded to float32 first, then the product rounded to float32.
        let xs: Vec<f32> = (1..200).map(|i| i as f32 * 0.37).collect();
        let a = Column::F32(xs.clone());
        let b = weak_scalar(0.1, false, 0, DType::F32).unwrap();
        let r = arith(Arith::Mul, &a, &b, DType::F32).unwrap();
        assert_eq!(r, Column::F32(xs.iter().map(|x| x * 0.1f32).collect()));
        // That is not the float64 product rounded to float32 for every value.
        let differ = xs
            .iter()
            .filter(|&&x| x * 0.1f32 != (f64::from(x) * 0.1) as f32)
            .count();
        assert!(differ > 0);
    }

    #[test]
    fn half_precision_rounds_after_each_operation() {
        let a = Column::F16(vec![round_to_f16(1.0009766)]);
        let r = arith(Arith::Add, &a, &a, DType::F16).unwrap();
        if let Column::F16(v) = r {
            assert_eq!(v[0], round_to_f16(2.0 * 1.0009766f32));
        }
    }

    #[test]
    fn integer_wraps_like_c() {
        let a = Column::I8(vec![100]);
        let r = arith(Arith::Add, &a, &a, DType::I8).unwrap();
        assert_eq!(r, Column::I8(vec![-56]));
    }

    #[test]
    fn floor_division_and_modulo_follow_python_signs() {
        let a = Column::I64(vec![-7, 7]);
        let b = Column::I64(vec![2]);
        assert_eq!(
            arith(Arith::FloorDiv, &a, &b, DType::I64).unwrap(),
            Column::I64(vec![-4, 3])
        );
        assert_eq!(
            arith(Arith::Mod, &a, &b, DType::I64).unwrap(),
            Column::I64(vec![1, 1])
        );
        let f = Column::F64(vec![-7.0]);
        assert_eq!(
            arith(Arith::FloorDiv, &f, &Column::F64(vec![2.0]), DType::F64).unwrap(),
            Column::F64(vec![-4.0])
        );
        assert_eq!(
            arith(Arith::Mod, &f, &Column::F64(vec![2.0]), DType::F64).unwrap(),
            Column::F64(vec![1.0])
        );
    }

    #[test]
    fn comparison_in_float32() {
        // 3.0000001 as f64 vs float32 array holding 3.0: in float32 the
        // Python float rounds to 3.0, so they are equal.
        let a = Column::F32(vec![3.0]);
        let b = Column::F64(vec![3.000_000_1]);
        assert_eq!(compare(Cmp::Eq, &a, &b, DType::F32).unwrap(), vec![true]);
        assert_eq!(compare(Cmp::Eq, &a, &b, DType::F64).unwrap(), vec![false]);
    }

    #[test]
    fn casting_rules() {
        assert_eq!(
            cast(&Column::F64(vec![2.9, -2.9]), DType::I64).unwrap(),
            Column::I64(vec![2, -2])
        );
        assert!(cast(&Column::F64(vec![f64::NAN]), DType::I64).is_err());
        assert_eq!(
            cast(&Column::I64(vec![300]), DType::I8).unwrap(),
            Column::I8(vec![44])
        );
        assert!(weak_scalar(300.0, true, 300, DType::I8).is_err());
    }
}

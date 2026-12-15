//! Type promotion: NumPy 2 (NEP 50) for Python `eval` rows, and numexpr's
//! kinds for pandas `eval` rows.
//!
//! NumPy 2 treats Python `bool`, `int`, and `float` scalars as "weak": they
//! take the type of the array they meet instead of widening it. So
//! `float32_array * 0.1` is float32 (0.1 is first rounded to float32), and
//! `int8_array + 1` stays int8. NumPy scalars and arrays are "strong".

use tm_core::table::DType;

use crate::error::{Result, type_err};

/// The type of one operand as promotion sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    /// An array, Series, or NumPy scalar of this dtype.
    Strong(DType),
    /// A Python `bool`.
    WeakBool,
    /// A Python `int`.
    WeakInt,
    /// A Python `float`.
    WeakFloat,
}

fn int_bits(t: DType) -> u32 {
    match t {
        DType::I8 | DType::U8 => 8,
        DType::I16 | DType::U16 => 16,
        DType::I32 | DType::U32 => 32,
        DType::I64 | DType::U64 => 64,
        _ => 0,
    }
}

fn is_signed(t: DType) -> bool {
    matches!(t, DType::I8 | DType::I16 | DType::I32 | DType::I64)
}

fn signed_of_bits(bits: u32) -> DType {
    match bits {
        8 => DType::I8,
        16 => DType::I16,
        32 => DType::I32,
        _ => DType::I64,
    }
}

fn float_bits(t: DType) -> u32 {
    match t {
        DType::F16 => 16,
        DType::F32 => 32,
        DType::F64 => 64,
        _ => 0,
    }
}

/// The smallest float that holds every value of an integer type, as NumPy's
/// promotion table has it: 8-bit ints go with float16, 16-bit with float32,
/// wider with float64.
fn float_for_int(t: DType) -> DType {
    match int_bits(t) {
        8 => DType::F16,
        16 => DType::F32,
        _ => DType::F64,
    }
}

fn max_float(a: DType, b: DType) -> DType {
    if float_bits(a) >= float_bits(b) { a } else { b }
}

/// `np.result_type` of two strong dtypes.
pub fn promote(a: DType, b: DType) -> Result<DType> {
    use DType::*;
    if a == b {
        return Ok(a);
    }
    if matches!(a, Str | Cat) || matches!(b, Str | Cat) {
        return type_err(format!("no common numeric type for {a} and {b}"));
    }
    if a == Bool {
        return Ok(b);
    }
    if b == Bool {
        return Ok(a);
    }
    match (a.is_float(), b.is_float()) {
        (true, true) => Ok(max_float(a, b)),
        (true, false) => Ok(max_float(a, float_for_int(b))),
        (false, true) => Ok(max_float(b, float_for_int(a))),
        (false, false) => {
            let (sa, sb) = (is_signed(a), is_signed(b));
            let (ba, bb) = (int_bits(a), int_bits(b));
            if sa == sb {
                return Ok(if ba >= bb { a } else { b });
            }
            let (s_bits, u_bits) = if sa { (ba, bb) } else { (bb, ba) };
            if u_bits < s_bits {
                Ok(signed_of_bits(s_bits))
            } else if u_bits < 64 {
                Ok(signed_of_bits(u_bits * 2))
            } else {
                Ok(F64)
            }
        }
    }
}

/// NEP 50 promotion of two operands. Two weak operands give the Python
/// default NumPy type of the "larger" kind (int64 or float64), which is what
/// NumPy uses when it must make an array from them (for example `np.where`).
pub fn promote_operands(a: Operand, b: Operand) -> Result<DType> {
    use Operand::*;
    match (a, b) {
        (Strong(x), Strong(y)) => promote(x, y),
        (Strong(x), w) | (w, Strong(x)) => Ok(weak_with(x, w)),
        (WeakFloat, _) | (_, WeakFloat) => Ok(DType::F64),
        (WeakInt, _) | (_, WeakInt) => Ok(DType::I64),
        (WeakBool, WeakBool) => Ok(DType::Bool),
    }
}

/// The dtype a weak Python scalar takes next to a strong dtype.
pub fn weak_with(strong: DType, weak: Operand) -> DType {
    match weak {
        Operand::Strong(t) => t,
        Operand::WeakBool => strong,
        Operand::WeakInt => {
            if strong == DType::Bool {
                DType::I64
            } else {
                strong
            }
        }
        Operand::WeakFloat => {
            if strong.is_float() {
                strong
            } else {
                DType::F64
            }
        }
    }
}

/// Promote any number of operands, left to right.
pub fn promote_many(ops: &[Operand]) -> Result<DType> {
    let strong: Vec<DType> = ops
        .iter()
        .filter_map(|o| match o {
            Operand::Strong(t) => Some(*t),
            _ => None,
        })
        .collect();
    if strong.is_empty() {
        let mut acc = ops[0];
        for &o in &ops[1..] {
            acc = Operand::Strong(promote_operands(acc, o)?);
        }
        return match acc {
            Operand::Strong(t) => Ok(t),
            Operand::WeakBool => Ok(DType::Bool),
            Operand::WeakInt => Ok(DType::I64),
            Operand::WeakFloat => Ok(DType::F64),
        };
    }
    let mut t = strong[0];
    for &s in &strong[1..] {
        t = promote(t, s)?;
    }
    // Weak scalars apply to the promoted strong type (NEP 50 resolves the
    // strong operands first, then lets weak Python scalars adapt).
    for o in ops {
        if !matches!(o, Operand::Strong(_)) {
            t = weak_with(t, *o);
        }
    }
    Ok(t)
}

/// Output type of a float ufunc (`log`, `exp`, `log1p`, `sqrt`) for an
/// input type: NumPy picks the smallest float that holds the input, so
/// `np.log1p(int8)` is float16 and `np.log1p(int64)` is float64.
pub fn float_ufunc_type(t: DType) -> Result<DType> {
    use DType::*;
    Ok(match t {
        Bool | I8 | U8 => F16,
        I16 | U16 => F32,
        I32 | U32 | I64 | U64 => F64,
        F16 | F32 | F64 => t,
        Str | Cat => return type_err(format!("ufunc not supported for the input type {t}")),
    })
}

/// numexpr's value kinds (`numexpr/expressions.py`, `kind_rank`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NeKind {
    Bool,
    Int,
    Long,
    Float,
    Double,
}

impl NeKind {
    pub fn dtype(self) -> DType {
        match self {
            NeKind::Bool => DType::Bool,
            NeKind::Int => DType::I32,
            NeKind::Long => DType::I64,
            NeKind::Float => DType::F32,
            NeKind::Double => DType::F64,
        }
    }

    /// `getType` for an array (`numexpr/necompiler.py:713-735`): small
    /// integers become 32-bit, uint32 and wider become 64-bit, float16 and
    /// float32 become single precision.
    pub fn of_array(t: DType) -> Result<NeKind> {
        use DType::*;
        Ok(match t {
            Bool => NeKind::Bool,
            I8 | I16 | I32 | U8 | U16 => NeKind::Int,
            I64 | U32 | U64 => NeKind::Long,
            F16 | F32 => NeKind::Float,
            F64 => NeKind::Double,
            Str | Cat => return type_err(format!("numexpr does not support {t} columns")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DType::*;
    use Operand::*;

    #[test]
    fn strong_promotion_table() {
        assert_eq!(promote(I8, U8).unwrap(), I16);
        assert_eq!(promote(I64, U64).unwrap(), F64);
        assert_eq!(promote(I32, U16).unwrap(), I32);
        assert_eq!(promote(F32, I64).unwrap(), F64);
        assert_eq!(promote(F32, I8).unwrap(), F32);
        assert_eq!(promote(F32, I16).unwrap(), F32);
        assert_eq!(promote(F32, I32).unwrap(), F64);
        assert_eq!(promote(F16, I8).unwrap(), F16);
        assert_eq!(promote(F16, I16).unwrap(), F32);
        assert_eq!(promote(F32, F64).unwrap(), F64);
        assert_eq!(promote(Bool, F32).unwrap(), F32);
        assert!(promote(Str, I8).is_err());
    }

    #[test]
    fn weak_python_scalars() {
        assert_eq!(promote_operands(Strong(F32), WeakFloat).unwrap(), F32);
        assert_eq!(promote_operands(Strong(F32), WeakInt).unwrap(), F32);
        assert_eq!(promote_operands(Strong(I8), WeakInt).unwrap(), I8);
        assert_eq!(promote_operands(Strong(I8), WeakFloat).unwrap(), F64);
        assert_eq!(promote_operands(Strong(Bool), WeakInt).unwrap(), I64);
        assert_eq!(promote_operands(Strong(Bool), WeakBool).unwrap(), Bool);
        assert_eq!(promote_operands(WeakInt, WeakInt).unwrap(), I64);
        assert_eq!(promote_operands(WeakInt, WeakFloat).unwrap(), F64);
        assert_eq!(
            promote_many(&[WeakBool, Strong(F32), WeakInt]).unwrap(),
            F32
        );
    }

    #[test]
    fn float_ufunc_types() {
        assert_eq!(float_ufunc_type(I8).unwrap(), F16);
        assert_eq!(float_ufunc_type(I64).unwrap(), F64);
        assert_eq!(float_ufunc_type(I16).unwrap(), F32);
        assert_eq!(float_ufunc_type(F32).unwrap(), F32);
    }
}

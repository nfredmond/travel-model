//! Typed columns and tables.
//!
//! The demand model is compared with ActivitySim value by value, and
//! ActivitySim's results depend on the numeric type of every intermediate
//! (see `docs/dtype-census.md`). So a column here carries the same type
//! pandas would give it: 32-bit skims stay 32-bit, `int8` flags stay `int8`,
//! and `np.log1p` of an `int8` column is half precision.
//!
//! A table has one integer index (household, person, tour, trip, or zone ID),
//! as every table in the model does, and columns in insertion order.

use std::collections::HashMap;
use std::fmt;

/// The element type of a column, named as NumPy and pandas name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DType {
    Bool,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F16,
    F32,
    F64,
    /// Python strings (a pandas `object` column of `str`).
    Str,
    /// A pandas categorical.
    Cat,
}

impl DType {
    /// NumPy's name for the type, as it appears in fixtures and messages.
    pub fn numpy_name(self) -> &'static str {
        match self {
            DType::Bool => "bool",
            DType::I8 => "int8",
            DType::I16 => "int16",
            DType::I32 => "int32",
            DType::I64 => "int64",
            DType::U8 => "uint8",
            DType::U16 => "uint16",
            DType::U32 => "uint32",
            DType::U64 => "uint64",
            DType::F16 => "float16",
            DType::F32 => "float32",
            DType::F64 => "float64",
            DType::Str => "object",
            DType::Cat => "category",
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, DType::F16 | DType::F32 | DType::F64)
    }

    pub fn is_integer(self) -> bool {
        matches!(
            self,
            DType::I8
                | DType::I16
                | DType::I32
                | DType::I64
                | DType::U8
                | DType::U16
                | DType::U32
                | DType::U64
        )
    }
}

impl fmt::Display for DType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.numpy_name())
    }
}

/// One column of values.
#[derive(Clone, Debug, PartialEq)]
pub enum Column {
    Bool(Vec<bool>),
    I8(Vec<i8>),
    I16(Vec<i16>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    /// Half-precision values. Rust has no stable `f16`, so each value is held
    /// as the `f32` that equals it exactly. Code that produces this variant
    /// must round to half precision first.
    F16(Vec<f32>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    /// Strings. `None` is a missing value.
    Str(Vec<Option<String>>),
    /// Categorical: a code per row into `categories`, with -1 for missing.
    Cat {
        codes: Vec<i32>,
        categories: Vec<String>,
        ordered: bool,
    },
}

impl Column {
    pub fn len(&self) -> usize {
        match self {
            Column::Bool(v) => v.len(),
            Column::I8(v) => v.len(),
            Column::I16(v) => v.len(),
            Column::I32(v) => v.len(),
            Column::I64(v) => v.len(),
            Column::U8(v) => v.len(),
            Column::U16(v) => v.len(),
            Column::U32(v) => v.len(),
            Column::U64(v) => v.len(),
            Column::F16(v) | Column::F32(v) => v.len(),
            Column::F64(v) => v.len(),
            Column::Str(v) => v.len(),
            Column::Cat { codes, .. } => codes.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dtype(&self) -> DType {
        match self {
            Column::Bool(_) => DType::Bool,
            Column::I8(_) => DType::I8,
            Column::I16(_) => DType::I16,
            Column::I32(_) => DType::I32,
            Column::I64(_) => DType::I64,
            Column::U8(_) => DType::U8,
            Column::U16(_) => DType::U16,
            Column::U32(_) => DType::U32,
            Column::U64(_) => DType::U64,
            Column::F16(_) => DType::F16,
            Column::F32(_) => DType::F32,
            Column::F64(_) => DType::F64,
            Column::Str(_) => DType::Str,
            Column::Cat { .. } => DType::Cat,
        }
    }

    /// Numeric and boolean values widened to `f64`, which is exact for every
    /// type here except 64-bit integers beyond 2^53. Returns `None` for
    /// strings and categoricals.
    pub fn to_f64(&self) -> Option<Vec<f64>> {
        Some(match self {
            Column::Bool(v) => v.iter().map(|&x| f64::from(u8::from(x))).collect(),
            Column::I8(v) => v.iter().map(|&x| f64::from(x)).collect(),
            Column::I16(v) => v.iter().map(|&x| f64::from(x)).collect(),
            Column::I32(v) => v.iter().map(|&x| f64::from(x)).collect(),
            Column::I64(v) => v.iter().map(|&x| x as f64).collect(),
            Column::U8(v) => v.iter().map(|&x| f64::from(x)).collect(),
            Column::U16(v) => v.iter().map(|&x| f64::from(x)).collect(),
            Column::U32(v) => v.iter().map(|&x| f64::from(x)).collect(),
            Column::U64(v) => v.iter().map(|&x| x as f64).collect(),
            Column::F16(v) | Column::F32(v) => v.iter().map(|&x| f64::from(x)).collect(),
            Column::F64(v) => v.clone(),
            Column::Str(_) | Column::Cat { .. } => return None,
        })
    }

    /// Integer and boolean values as `i64`. Returns `None` for floats,
    /// strings, categoricals, and `u64` values that do not fit.
    pub fn to_i64(&self) -> Option<Vec<i64>> {
        Some(match self {
            Column::Bool(v) => v.iter().map(|&x| i64::from(x)).collect(),
            Column::I8(v) => v.iter().map(|&x| i64::from(x)).collect(),
            Column::I16(v) => v.iter().map(|&x| i64::from(x)).collect(),
            Column::I32(v) => v.iter().map(|&x| i64::from(x)).collect(),
            Column::I64(v) => v.clone(),
            Column::U8(v) => v.iter().map(|&x| i64::from(x)).collect(),
            Column::U16(v) => v.iter().map(|&x| i64::from(x)).collect(),
            Column::U32(v) => v.iter().map(|&x| i64::from(x)).collect(),
            Column::U64(v) => {
                let mut out = Vec::with_capacity(v.len());
                for &x in v {
                    out.push(i64::try_from(x).ok()?);
                }
                out
            }
            _ => return None,
        })
    }

    /// The rows at `positions`, in that order. Panics on an out-of-range position.
    pub fn take(&self, positions: &[usize]) -> Column {
        fn pick<T: Clone>(v: &[T], positions: &[usize]) -> Vec<T> {
            positions.iter().map(|&p| v[p].clone()).collect()
        }
        match self {
            Column::Bool(v) => Column::Bool(pick(v, positions)),
            Column::I8(v) => Column::I8(pick(v, positions)),
            Column::I16(v) => Column::I16(pick(v, positions)),
            Column::I32(v) => Column::I32(pick(v, positions)),
            Column::I64(v) => Column::I64(pick(v, positions)),
            Column::U8(v) => Column::U8(pick(v, positions)),
            Column::U16(v) => Column::U16(pick(v, positions)),
            Column::U32(v) => Column::U32(pick(v, positions)),
            Column::U64(v) => Column::U64(pick(v, positions)),
            Column::F16(v) => Column::F16(pick(v, positions)),
            Column::F32(v) => Column::F32(pick(v, positions)),
            Column::F64(v) => Column::F64(pick(v, positions)),
            Column::Str(v) => Column::Str(pick(v, positions)),
            Column::Cat {
                codes,
                categories,
                ordered,
            } => Column::Cat {
                codes: pick(codes, positions),
                categories: categories.clone(),
                ordered: *ordered,
            },
        }
    }
}

/// Round an `f32` to the nearest half-precision value (ties to even) and
/// return it as `f32`. This is what NumPy does when a result is `float16`.
pub fn round_to_f16(x: f32) -> f32 {
    f16_bits_to_f32(f32_to_f16_bits(x))
}

/// Round an `f64` to the nearest half-precision value (ties to even) and
/// return it as `f32`, as NumPy's direct double-to-half cast does
/// (`npy_double_to_half`). Rounding to `f32` first and then to half could
/// round twice; this rounds the `f64` to `f32` by round-to-odd, which keeps
/// the one correct rounding (24 bits is more than 11 + 2).
pub fn round_f64_to_f16(x: f64) -> f32 {
    let nearest = x as f32;
    if x.is_nan() || f64::from(nearest) == x || nearest.is_infinite() {
        return round_to_f16(nearest);
    }
    // The two f32 neighbors of x are `nearest` and the next value toward x.
    // Exactly one has an odd last bit; that one is the round-to-odd result.
    let bits = nearest.to_bits();
    let toward = if f64::from(nearest) < x {
        f32::from_bits(if nearest >= 0.0 { bits + 1 } else { bits - 1 })
    } else {
        f32::from_bits(if nearest > 0.0 { bits - 1 } else { bits + 1 })
    };
    let odd = if bits & 1 == 1 { nearest } else { toward };
    round_to_f16(odd)
}

/// IEEE 754 binary32 to binary16 bits, round to nearest, ties to even.
pub fn f32_to_f16_bits(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;
    if exp == 0xff {
        // Infinity or NaN. Keep NaN as a quiet NaN.
        return sign | 0x7c00 | if frac != 0 { 0x0200 } else { 0 };
    }
    // Value is 1.frac x 2^(exp - 127) for normal inputs.
    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7c00; // overflows to infinity
    }
    if unbiased >= -14 {
        // Normal half: keep 10 fraction bits, round on the 13 dropped.
        let half_exp = (unbiased + 15) as u32;
        let mut out = (half_exp << 10) | (frac >> 13);
        let dropped = frac & 0x1fff;
        if dropped > 0x1000 || (dropped == 0x1000 && (out & 1) == 1) {
            out += 1; // may carry into the exponent, which is correct
        }
        return sign | out as u16;
    }
    if unbiased < -25 || exp == 0 {
        // Too small to round up to the smallest subnormal half (2^-24), or a
        // subnormal f32, which is far below it.
        return sign;
    }
    // Subnormal half: shift the full 24-bit significand into place.
    let significand = frac | 0x0080_0000;
    let shift = (-14 - unbiased) as u32 + 13;
    let mut out = significand >> shift;
    let dropped = significand & ((1u32 << shift) - 1);
    let halfway = 1u32 << (shift - 1);
    if dropped > halfway || (dropped == halfway && (out & 1) == 1) {
        out += 1;
    }
    sign | out as u16
}

/// IEEE 754 binary16 bits to the `f32` with the same value.
pub fn f16_bits_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = u32::from((h >> 10) & 0x1f);
    let frac = u32::from(h & 0x03ff);
    let bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal: normalize.
            let shift = frac.leading_zeros() - 21; // frac has 10 bits; bring its top bit to bit 10
            let frac = (frac << shift) & 0x03ff;
            let exp = 127 - 15 + 1 - shift;
            sign | (exp << 23) | (frac << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (frac << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (frac << 13)
    };
    f32::from_bits(bits)
}

#[derive(Debug, Clone, PartialEq)]
pub enum TableError {
    LengthMismatch {
        column: String,
        expected: usize,
        found: usize,
    },
    NoSuchColumn {
        table: String,
        column: String,
    },
    DuplicateIndex {
        table: String,
        id: i64,
    },
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TableError::LengthMismatch {
                column,
                expected,
                found,
            } => {
                write!(
                    f,
                    "column '{column}' has {found} rows, table has {expected}"
                )
            }
            TableError::NoSuchColumn { table, column } => {
                write!(f, "table '{table}' has no column '{column}'")
            }
            TableError::DuplicateIndex { table, id } => {
                write!(f, "table '{table}' has duplicate index value {id}")
            }
        }
    }
}

impl std::error::Error for TableError {}

/// A table with one integer index and named columns in insertion order.
#[derive(Clone, Debug)]
pub struct Table {
    name: String,
    index_name: String,
    index: Vec<i64>,
    names: Vec<String>,
    columns: Vec<Column>,
    by_name: HashMap<String, usize>,
}

impl Table {
    pub fn new(name: &str, index_name: &str, index: Vec<i64>) -> Table {
        Table {
            name: name.to_string(),
            index_name: index_name.to_string(),
            index,
            names: Vec::new(),
            columns: Vec::new(),
            by_name: HashMap::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn index_name(&self) -> &str {
        &self.index_name
    }

    pub fn index(&self) -> &[i64] {
        &self.index
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Column names in insertion order.
    pub fn column_names(&self) -> &[String] {
        &self.names
    }

    pub fn has(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    pub fn column(&self, name: &str) -> Result<&Column, TableError> {
        match self.by_name.get(name) {
            Some(&i) => Ok(&self.columns[i]),
            None => Err(TableError::NoSuchColumn {
                table: self.name.clone(),
                column: name.to_string(),
            }),
        }
    }

    /// Add a column, or replace one of the same name in place (keeping its
    /// position, as assigning to an existing pandas column does).
    pub fn set(&mut self, name: &str, column: Column) -> Result<(), TableError> {
        if column.len() != self.len() {
            return Err(TableError::LengthMismatch {
                column: name.to_string(),
                expected: self.len(),
                found: column.len(),
            });
        }
        match self.by_name.get(name) {
            Some(&i) => self.columns[i] = column,
            None => {
                self.by_name.insert(name.to_string(), self.columns.len());
                self.names.push(name.to_string());
                self.columns.push(column);
            }
        }
        Ok(())
    }

    /// Remove a column. Later columns keep their order.
    pub fn drop(&mut self, name: &str) -> Result<Column, TableError> {
        let Some(i) = self.by_name.remove(name) else {
            return Err(TableError::NoSuchColumn {
                table: self.name.clone(),
                column: name.to_string(),
            });
        };
        self.names.remove(i);
        let column = self.columns.remove(i);
        for position in self.by_name.values_mut() {
            if *position > i {
                *position -= 1;
            }
        }
        Ok(column)
    }

    /// Map from index value to row position. Fails on a duplicate index value,
    /// because a label lookup would then be ambiguous.
    pub fn positions_by_id(&self) -> Result<HashMap<i64, usize>, TableError> {
        let mut map = HashMap::with_capacity(self.index.len());
        for (row, &id) in self.index.iter().enumerate() {
            if map.insert(id, row).is_some() {
                return Err(TableError::DuplicateIndex {
                    table: self.name.clone(),
                    id,
                });
            }
        }
        Ok(map)
    }

    /// The rows at `positions`, in that order, as a new table.
    pub fn take(&self, positions: &[usize]) -> Table {
        Table {
            name: self.name.clone(),
            index_name: self.index_name.clone(),
            index: positions.iter().map(|&p| self.index[p]).collect(),
            names: self.names.clone(),
            columns: self.columns.iter().map(|c| c.take(positions)).collect(),
            by_name: self.by_name.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_precision_round_trip_of_exact_values() {
        for &(x, bits) in &[
            (0.0f32, 0x0000u16),
            (1.0, 0x3c00),
            (-2.0, 0xc000),
            (0.5, 0x3800),
            (65504.0, 0x7bff),        // largest finite half
            (6.103_515_6e-5, 0x0400), // smallest normal half, 2^-14
            (5.960_464_5e-8, 0x0001), // smallest subnormal half, 2^-24
            (f32::INFINITY, 0x7c00),
        ] {
            assert_eq!(f32_to_f16_bits(x), bits, "to bits {x}");
            assert_eq!(f16_bits_to_f32(bits), x, "from bits {bits:#06x}");
        }
        assert!(round_to_f16(f32::NAN).is_nan());
    }

    #[test]
    fn half_precision_rounds_to_nearest_even() {
        // Spacing of halves near 1 is 2^-10. The midpoint between 1 and 1 + 2^-10 ties to even (1.0).
        let ulp = 2f32.powi(-10);
        assert_eq!(round_to_f16(1.0 + ulp / 2.0), 1.0);
        // The midpoint between 1 + 2^-10 and 1 + 2^-9 ties to even (1 + 2^-9).
        assert_eq!(round_to_f16(1.0 + 1.5 * ulp), 1.0 + 2.0 * ulp);
        // Just above a midpoint rounds up.
        assert_eq!(round_to_f16(1.0 + ulp * 0.500_1), 1.0 + ulp);
        // Overflow and underflow.
        assert_eq!(round_to_f16(70000.0), f32::INFINITY);
        assert_eq!(round_to_f16(1e-9), 0.0);
        // log1p(3) as float16 is 1.3867188 (NumPy: np.log1p(np.int8(3)) == np.float16(1.3867188)).
        assert_eq!(round_to_f16(1.386_294_4), 1.386_718_8);
    }

    #[test]
    fn double_to_half_rounds_once() {
        // 1 + 2^-11 + 2^-40 lies just above the midpoint between 1 and
        // 1 + 2^-10. Correct rounding gives 1 + 2^-10. Rounding to f32 first
        // lands exactly on the midpoint, which ties to even (1.0).
        let x = 1.0 + 2f64.powi(-11) + 2f64.powi(-40);
        assert_eq!(round_to_f16(x as f32), 1.0);
        assert_eq!(round_f64_to_f16(x), 1.0 + 2f32.powi(-10));
        // Exact and simple values.
        assert_eq!(round_f64_to_f16(0.5), 0.5);
        assert_eq!(round_f64_to_f16(-2.0), -2.0);
        assert_eq!(round_f64_to_f16(1e10), f32::INFINITY);
        assert!(round_f64_to_f16(f64::NAN).is_nan());
        // Just below the midpoint rounds down.
        let y = 1.0 + 2f64.powi(-11) - 2f64.powi(-40);
        assert_eq!(round_f64_to_f16(y), 1.0);
        assert_eq!(round_f64_to_f16(-x), -(1.0 + 2f32.powi(-10)));
    }

    #[test]
    fn every_half_round_trips() {
        for bits in 0..=u16::MAX {
            let x = f16_bits_to_f32(bits);
            if x.is_nan() {
                continue;
            }
            assert_eq!(f32_to_f16_bits(x), bits, "bits {bits:#06x} value {x:e}");
        }
    }

    #[test]
    fn table_set_replace_drop_take() {
        let mut t = Table::new("households", "household_id", vec![10, 20, 30]);
        t.set("income", Column::F64(vec![1.0, 2.0, 3.0])).unwrap();
        t.set("hhsize", Column::I8(vec![1, 2, 3])).unwrap();
        t.set("flag", Column::Bool(vec![true, false, true]))
            .unwrap();
        assert_eq!(t.column_names(), ["income", "hhsize", "flag"]);

        // Replacing keeps the position.
        t.set("income", Column::F32(vec![4.0, 5.0, 6.0])).unwrap();
        assert_eq!(t.column_names(), ["income", "hhsize", "flag"]);
        assert_eq!(t.column("income").unwrap().dtype(), DType::F32);

        // Wrong length is refused.
        let err = t.set("bad", Column::I64(vec![1])).unwrap_err();
        assert!(matches!(
            err,
            TableError::LengthMismatch {
                expected: 3,
                found: 1,
                ..
            }
        ));

        // Dropping keeps later columns addressable.
        t.drop("hhsize").unwrap();
        assert_eq!(t.column_names(), ["income", "flag"]);
        assert_eq!(
            t.column("flag").unwrap(),
            &Column::Bool(vec![true, false, true])
        );
        assert!(t.column("hhsize").is_err());

        let picked = t.take(&[2, 0]);
        assert_eq!(picked.index(), [30, 10]);
        assert_eq!(
            picked.column("income").unwrap(),
            &Column::F32(vec![6.0, 4.0])
        );
        assert_eq!(t.positions_by_id().unwrap()[&20], 1);
    }

    #[test]
    fn duplicate_index_is_reported() {
        let t = Table::new("tours", "tour_id", vec![1, 2, 1]);
        assert!(matches!(
            t.positions_by_id(),
            Err(TableError::DuplicateIndex { id: 1, .. })
        ));
    }

    #[test]
    fn widening_conversions() {
        assert_eq!(Column::I8(vec![-1, 2]).to_f64().unwrap(), vec![-1.0, 2.0]);
        assert_eq!(
            Column::Bool(vec![true, false]).to_i64().unwrap(),
            vec![1, 0]
        );
        assert!(Column::F32(vec![1.5]).to_i64().is_none());
        assert!(Column::Str(vec![Some("a".into())]).to_f64().is_none());
        assert!(Column::U64(vec![u64::MAX]).to_i64().is_none());
    }
}

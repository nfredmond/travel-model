//! The accessibility accumulation kernel, ported from ActivitySim 1.6.0
//! `abm/models/accessibility.py:57-69` (`_accumulate_accessibility`, numba).

use tm_core::math;

use crate::error::ChoiceError;

/// For each origin, `log1p` of the sum of its destinations' values.
///
/// `arr` holds `orig_zone_count * dest_zone_count` values, origin-major, as
/// upstream asserts (`:59-60`). The sum starts at zero and adds destinations
/// in order (`:64-67`); every `prototype_mtc` call passes float64 values.
pub fn accumulate_accessibility(
    arr: &[f64],
    orig_zone_count: usize,
    dest_zone_count: usize,
) -> Result<Vec<f64>, ChoiceError> {
    if arr.len() != orig_zone_count * dest_zone_count {
        return Err(ChoiceError::Shape {
            what: "accessibility terms (origins x destinations)",
            expected: orig_zone_count * dest_zone_count,
            got: arr.len(),
        });
    }
    let mut out = Vec::with_capacity(orig_zone_count);
    let mut i = 0;
    for _ in 0..orig_zone_count {
        let mut x = 0.0f64;
        for _ in 0..dest_zone_count {
            x += arr[i];
            i += 1;
        }
        out.push(math::log1p(x));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_rows_then_log1p() {
        let out = accumulate_accessibility(&[1.0, 2.0, 0.0, 0.0], 2, 2).unwrap();
        assert_eq!(out, vec![math::log1p(3.0), 0.0]);
        assert!(accumulate_accessibility(&[1.0], 2, 2).is_err());
    }
}

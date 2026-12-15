//! Tolerance-based and exact comparison of result arrays.

use std::fmt::Debug;

/// Passes when `|actual - expected| <= abs + rel * |expected|`.
///
/// Equal values always pass, which covers matching infinities and signed
/// zeros. Two NaNs pass. A NaN or infinity against anything else fails.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tolerance {
    pub abs: f64,
    pub rel: f64,
}

impl Tolerance {
    /// Bit-for-bit equality (apart from NaN matching NaN).
    pub const EXACT: Tolerance = Tolerance { abs: 0.0, rel: 0.0 };

    pub const fn new(abs: f64, rel: f64) -> Self {
        Self { abs, rel }
    }

    pub const fn rel(rel: f64) -> Self {
        Self { abs: 0.0, rel }
    }

    pub fn allows(&self, actual: f64, expected: f64) -> bool {
        if actual == expected || (actual.is_nan() && expected.is_nan()) {
            return true;
        }
        if !actual.is_finite() || !expected.is_finite() {
            return false;
        }
        (actual - expected).abs() <= self.abs + self.rel * expected.abs()
    }

    /// Plain-language statement of the criterion, for the ledger.
    pub fn describe(&self) -> String {
        match (self.abs == 0.0, self.rel == 0.0) {
            (true, true) => "exact".to_string(),
            (true, false) => format!("within {:e} relative", self.rel),
            (false, true) => format!("within {:e} absolute", self.abs),
            (false, false) => format!("within {:e} + {:e} x reference", self.abs, self.rel),
        }
    }
}

/// Outcome of comparing two arrays element by element.
#[derive(Clone, Debug)]
pub struct Comparison {
    /// Statement of the criterion that was applied.
    pub criterion: String,
    /// Number of elements compared.
    pub count: usize,
    /// Number of elements outside the criterion.
    pub failures: usize,
    /// Largest absolute difference among finite pairs.
    pub max_abs_err: f64,
    /// Largest relative difference among finite pairs with a nonzero reference.
    pub max_rel_err: f64,
    /// The first element outside the criterion, as `(index, actual, expected)` text.
    pub first_failure: Option<(usize, String, String)>,
}

impl Comparison {
    pub fn passed(&self) -> bool {
        self.failures == 0 && self.count > 0
    }
}

/// Compare floats under a tolerance. Panics if the lengths differ, because a
/// length mismatch is a structural failure, not a numerical one.
pub fn compare_f64(actual: &[f64], expected: &[f64], tol: Tolerance) -> Comparison {
    assert_eq!(
        actual.len(),
        expected.len(),
        "length mismatch: actual has {} values, reference has {}",
        actual.len(),
        expected.len()
    );
    let mut out = Comparison {
        criterion: tol.describe(),
        count: actual.len(),
        failures: 0,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: None,
    };
    for (i, (&a, &e)) in actual.iter().zip(expected).enumerate() {
        if a.is_finite() && e.is_finite() {
            let abs = (a - e).abs();
            out.max_abs_err = out.max_abs_err.max(abs);
            if e != 0.0 {
                out.max_rel_err = out.max_rel_err.max(abs / e.abs());
            }
        }
        if !tol.allows(a, e) {
            out.failures += 1;
            if out.first_failure.is_none() {
                out.first_failure = Some((i, format!("{a:e}"), format!("{e:e}")));
            }
        }
    }
    out
}

/// Compare floats for bit-for-bit identity. The criterion is
/// `Tolerance::EXACT`, and on top of it any difference in the IEEE 754 bit
/// pattern counts as a failure, so `0.0` against `-0.0`, or two NaNs with
/// different payloads, fail here although `Tolerance::EXACT` allows them.
pub fn compare_f64_bitwise(actual: &[f64], expected: &[f64]) -> Comparison {
    let mut out = compare_f64(actual, expected, Tolerance::EXACT);
    out.criterion = "exact (bit pattern)".to_string();
    for (i, (&a, &e)) in actual.iter().zip(expected).enumerate() {
        if a.to_bits() != e.to_bits() && Tolerance::EXACT.allows(a, e) {
            out.failures += 1;
            let candidate = (
                i,
                format!("{a:e} (0x{:016x})", a.to_bits()),
                format!("{e:e} (0x{:016x})", e.to_bits()),
            );
            match &out.first_failure {
                Some((j, _, _)) if *j < i => {}
                _ => out.first_failure = Some(candidate),
            }
        }
    }
    out
}

/// Compare floats against a per-value size: passes when
/// `|actual - expected| <= rel * magnitude[i]`.
///
/// Use this where a value is a sum that can nearly cancel, so that its own
/// size says nothing about the precision of its terms. `magnitude` is the size
/// of the terms being added. With `magnitude[i] == |expected[i]|` this is the
/// same test as `Tolerance::rel(rel)`.
pub fn compare_f64_scaled(
    actual: &[f64],
    expected: &[f64],
    magnitude: &[f64],
    rel: f64,
    criterion: &str,
) -> Comparison {
    assert_eq!(actual.len(), magnitude.len(), "one magnitude per value");
    let mut out = compare_f64(actual, expected, Tolerance::EXACT);
    out.criterion = criterion.to_string();
    out.failures = 0;
    out.first_failure = None;
    for (i, ((&a, &e), &m)) in actual.iter().zip(expected).zip(magnitude).enumerate() {
        let ok = a == e
            || (a.is_nan() && e.is_nan())
            || (a.is_finite() && e.is_finite() && (a - e).abs() <= rel * m.abs());
        if !ok {
            out.failures += 1;
            if out.first_failure.is_none() {
                out.first_failure = Some((i, format!("{a:e}"), format!("{e:e}")));
            }
        }
    }
    out
}

/// Compare discrete values (IDs, counts, choices, labels) for equality.
pub fn compare_exact<T: PartialEq + Debug>(actual: &[T], expected: &[T]) -> Comparison {
    assert_eq!(
        actual.len(),
        expected.len(),
        "length mismatch: actual has {} values, reference has {}",
        actual.len(),
        expected.len()
    );
    let mut out = Comparison {
        criterion: "exact".to_string(),
        count: actual.len(),
        failures: 0,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: None,
    };
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        if a != e {
            out.failures += 1;
            if out.first_failure.is_none() {
                out.first_failure = Some((i, format!("{a:?}"), format!("{e:?}")));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerance_boundaries() {
        let t = Tolerance::new(1e-8, 1e-6);
        assert!(t.allows(100.0, 100.0));
        assert!(t.allows(100.0 + 9.0e-5, 100.0)); // 1e-8 + 1e-4 allowed
        assert!(!t.allows(100.0 + 1.1e-4, 100.0));
        assert!(t.allows(5e-9, 0.0));
        assert!(!t.allows(2e-8, 0.0));
    }

    #[test]
    fn exact_tolerance_rejects_one_ulp() {
        let x = 1.0_f64;
        let next = f64::from_bits(x.to_bits() + 1);
        assert!(Tolerance::EXACT.allows(x, x));
        assert!(!Tolerance::EXACT.allows(next, x));
    }

    #[test]
    fn non_finite_values() {
        let t = Tolerance::rel(1e-6);
        assert!(t.allows(f64::INFINITY, f64::INFINITY));
        assert!(!t.allows(f64::INFINITY, f64::NEG_INFINITY));
        assert!(!t.allows(1e300, f64::INFINITY));
        assert!(t.allows(f64::NAN, f64::NAN));
        assert!(!t.allows(f64::NAN, 1.0));
        assert!(!t.allows(1.0, f64::NAN));
    }

    #[test]
    fn comparison_counts_failures_and_reports_first() {
        let c = compare_f64(
            &[1.0, 2.0, 3.5, 4.0],
            &[1.0, 2.0, 3.0, 5.0],
            Tolerance::rel(1e-9),
        );
        assert_eq!(c.count, 4);
        assert_eq!(c.failures, 2);
        assert!(!c.passed());
        assert_eq!(c.first_failure.as_ref().unwrap().0, 2);
        assert_eq!(c.max_abs_err, 1.0);
    }

    #[test]
    fn empty_comparison_does_not_pass() {
        let c = compare_f64(&[], &[], Tolerance::EXACT);
        assert!(!c.passed(), "comparing nothing must not count as a pass");
    }

    #[test]
    fn scaled_comparison_uses_term_size_not_result_size() {
        // 0.87 - 0.8658 nearly cancels: a 1e-15 error is 2e-13 of the result
        // but 6e-16 of the terms.
        let expected = [0.0042];
        let actual = [0.0042 + 1e-15];
        assert!(!compare_f64(&actual, &expected, Tolerance::rel(1e-14)).passed());
        assert!(compare_f64_scaled(&actual, &expected, &[0.87 + 0.8658], 1e-14, "c").passed());
        // Still fails when the error is large against the terms.
        let actual = [0.0042 + 1e-13];
        assert!(!compare_f64_scaled(&actual, &expected, &[0.87 + 0.8658], 1e-14, "c").passed());
        // With the result's own size as the magnitude it is the plain relative test.
        let c = compare_f64_scaled(&[1.0 + 1e-12], &[1.0], &[1.0], 1e-14, "c");
        assert_eq!(c.failures, 1);
    }

    #[test]
    fn exact_comparison() {
        assert!(compare_exact(&[1, 2, 3], &[1, 2, 3]).passed());
        let c = compare_exact(&["a", "b"], &["a", "c"]);
        assert_eq!(c.failures, 1);
    }

    #[test]
    fn bitwise_comparison_catches_signed_zero() {
        assert!(compare_f64_bitwise(&[1.0, 0.0], &[1.0, 0.0]).passed());
        let c = compare_f64_bitwise(&[1.0, -0.0], &[1.0, 0.0]);
        assert_eq!(c.failures, 1);
        assert_eq!(c.first_failure.unwrap().0, 1);
        let next = f64::from_bits(1.0f64.to_bits() + 1);
        assert_eq!(compare_f64_bitwise(&[next], &[1.0]).failures, 1);
    }

    #[test]
    #[should_panic(expected = "length mismatch")]
    fn length_mismatch_panics() {
        compare_f64(&[1.0], &[1.0, 2.0], Tolerance::EXACT);
    }
}

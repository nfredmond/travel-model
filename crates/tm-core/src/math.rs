//! Deterministic math: the same bits on every operating system.
//!
//! The platform math library (the MSVC CRT on Windows, glibc on Linux, the
//! system libm on macOS) is free to round transcendental functions
//! differently, so nothing in the engine may call `f64::exp`, `f64::ln`, and
//! the like. These wrappers route through the `libm` crate, a pure-Rust port
//! of musl's math library, which compiles to the same instructions on every
//! target. Use them everywhere a model computes `exp`, `ln`, or a power.
//!
//! Results still differ from NumPy's in the last bit now and then, because
//! NumPy calls the platform library or its own SIMD kernels. That is why the
//! parity criterion for normal draws is 1e-14 relative, not bit-exact.

/// e^x.
#[inline]
pub fn exp(x: f64) -> f64 {
    libm::exp(x)
}

/// e^x - 1, accurate near zero.
#[inline]
pub fn expm1(x: f64) -> f64 {
    libm::expm1(x)
}

/// Natural logarithm.
#[inline]
pub fn ln(x: f64) -> f64 {
    libm::log(x)
}

/// ln(1 + x), accurate near zero.
#[inline]
pub fn log1p(x: f64) -> f64 {
    libm::log1p(x)
}

/// Square root. IEEE 754 requires `sqrt` to be correctly rounded, and Rust's
/// `f64::sqrt` compiles to the hardware instruction (`sqrtsd` on x86-64,
/// `fsqrt` on AArch64), so it gives identical bits everywhere. No library call
/// is involved.
#[inline]
pub fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

/// x^y.
#[inline]
pub fn pow(x: f64, y: f64) -> f64 {
    libm::pow(x, y)
}

/// Sine of `x` in radians. NumPy 2.2.6 on Windows x86-64 without AVX-512
/// takes the C runtime's `sin` for float64; the explicit error terms of a
/// nested logit choice use it (`core/logit.py:452-479`), and the parity
/// test there checks every value a `prototype_mtc` run passes it.
#[inline]
pub fn sin(x: f64) -> f64 {
    libm::sin(x)
}

/// Cosine of `x` in radians.
#[inline]
pub fn cos(x: f64) -> f64 {
    libm::cos(x)
}

/// e^x in single precision, for `np.exp` on float32 (and, after rounding,
/// float16) arrays. NumPy computes these in 32 bits, so widening to f64 and
/// rounding back would not reproduce its results.
#[inline]
pub fn exp_f32(x: f32) -> f32 {
    libm::expf(x)
}

/// Natural logarithm in single precision.
#[inline]
pub fn ln_f32(x: f32) -> f32 {
    libm::logf(x)
}

/// ln(1 + x) in single precision.
#[inline]
pub fn log1p_f32(x: f32) -> f32 {
    libm::log1pf(x)
}

/// x^y in single precision.
#[inline]
pub fn pow_f32(x: f32, y: f32) -> f32 {
    libm::powf(x, y)
}

/// Square root in single precision. Correctly rounded by IEEE 754, so the
/// hardware instruction gives the same bits everywhere.
#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    x.sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_cases() {
        assert_eq!(exp(0.0), 1.0);
        assert_eq!(ln(1.0), 0.0);
        assert_eq!(sqrt(4.0), 2.0);
        assert_eq!(pow(2.0, 10.0), 1024.0);
        assert_eq!(log1p(0.0), 0.0);
        assert_eq!(expm1(0.0), 0.0);
        assert!(ln(0.0).is_infinite() && ln(0.0) < 0.0);
        assert!(ln(-1.0).is_nan());
    }

    #[test]
    fn sine_and_cosine_test_vectors() {
        assert_eq!(sin(0.0), 0.0);
        assert_eq!(cos(0.0), 1.0);
        // np.sin in NumPy 2.2.6 (Windows, AVX2), as bit patterns. sin(1) is
        // the correctly rounded 0.8414709848078965.
        assert_eq!(sin(1.0).to_bits(), 0x3fea_ed54_8f09_0cee);
        assert_eq!(sin(0.5).to_bits(), 0x3fde_aee8_744b_05f0);
        assert_eq!(sin(2.0).to_bits(), 0x3fed_18f6_ead1_b446);
        assert_eq!(sin(3.0).to_bits(), 0x3fc2_1038_6db6_d55b);
        assert_eq!(sin(std::f64::consts::FRAC_PI_2), 1.0);
        assert_eq!(sin(std::f64::consts::PI).to_bits(), 0x3ca1_a626_3314_5c07);
        assert_eq!(sin(1e-300).to_bits(), 0x01a5_6e1f_c2f8_f359);
        // cos(1) rounded to nearest is 0x3FE14A280FB5068C.
        assert_eq!(cos(1.0).to_bits(), 0x3fe1_4a28_0fb5_068c);
        assert!(sin(f64::INFINITY).is_nan());
    }

    #[test]
    fn single_precision_exact_cases() {
        assert_eq!(exp_f32(0.0), 1.0);
        assert_eq!(ln_f32(1.0), 0.0);
        assert_eq!(log1p_f32(0.0), 0.0);
        assert_eq!(pow_f32(2.0, 10.0), 1024.0);
        assert_eq!(sqrt_f32(9.0), 3.0);
        assert!(ln_f32(-1.0).is_nan());
        // log1p(3) in float32 is 0x3fb17218 (1.3862944), the correctly
        // rounded value of ln(4).
        assert_eq!(log1p_f32(3.0).to_bits(), 0x3fb1_7218);
        // exp(1) rounded to float32 is 0x402df854.
        assert_eq!(exp_f32(1.0).to_bits(), 0x402d_f854);
    }

    #[test]
    fn sqrt_is_correctly_rounded_on_a_hard_case() {
        // sqrt(2) rounded to nearest is 0x3FF6A09E667F3BCD.
        assert_eq!(sqrt(2.0).to_bits(), 0x3FF6_A09E_667F_3BCD);
    }
}

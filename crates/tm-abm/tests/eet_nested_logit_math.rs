//! The math of the nested logit explicit error terms: `sin` and the log of
//! the positive-stable variate (`_log_positive_stable_for_df`,
//! `core/logit.py:452-479`) on every value the three mode choice steps of
//! `prototype_mtc` use in the `eet_seed0` and `eet_seed1` runs.
//!
//! Fixture: `reference/activitysim/build_eet_nl_fixtures.py` writes
//! `fixtures/prototype_mtc/eet_nl_math.csv`: for every chooser of each step
//! and every nest node below the root, the node's coefficient, the chooser's
//! two uniforms (drawn with ActivitySim's own `Random`), `np.sin` of
//! `alpha * u`, `u`, and `(1 - alpha) * u` (NumPy 2.2.6 on Windows x86-64,
//! which calls the C runtime's `sin`), the correctly rounded sine of the
//! same arguments (70-digit `decimal`), and the upstream function's result,
//! all as IEEE 754 bit patterns.
//!
//! What the test establishes, and does not:
//!
//! - `np.sin` is not bit-identical to `tm_core::math::sin` (`libm`) on these
//!   arguments, so the bit-for-bit criterion set for this piece is not met.
//!   The count and the first differing value are printed. Nothing here
//!   records that comparison as a parity pass, and no tolerance is added.
//! - Every difference is one unit in the last place, and neither library is
//!   correctly rounded everywhere: each misrounds some arguments the other
//!   gets right. Both stay within one unit in the last place of the
//!   correctly rounded sine on every argument.
//! - The positive-stable draw also takes four logs, and `libm`'s `log`
//!   misrounds now and then where NumPy's does not (for example
//!   `log(0.1017430770264523)`: `libm` -2.28530449602626, NumPy and the
//!   correctly rounded value -2.2853044960262596). The test prints how many
//!   draws differ from NumPy's and by how much.
//!
//! The choices themselves are compared with ActivitySim's in
//! `explicit_error_terms_parity.rs`.

use tm_parity::fixtures::Table;

struct Rows {
    alpha: Vec<f64>,
    u0: Vec<f64>,
    u1: Vec<f64>,
    /// NumPy's sines, three per row.
    numpy_sin: Vec<f64>,
    /// Correctly rounded sines, three per row.
    cr_sin: Vec<f64>,
    log_stable: Vec<f64>,
}

fn read() -> Rows {
    let t = Table::read("prototype_mtc/eet_nl_math.csv");
    assert!(
        t.len() > 500_000,
        "the fixture covers every chooser and node"
    );
    let interleave = |a: Vec<f64>, b: Vec<f64>, c: Vec<f64>| -> Vec<f64> {
        a.iter()
            .zip(&b)
            .zip(&c)
            .flat_map(|((x, y), z)| [*x, *y, *z])
            .collect()
    };
    Rows {
        alpha: t.f64_bits("alpha"),
        u0: t.f64_bits("u0"),
        u1: t.f64_bits("u1"),
        numpy_sin: interleave(
            t.f64_bits("sin_alpha_u"),
            t.f64_bits("sin_u"),
            t.f64_bits("sin_one_minus_alpha_u"),
        ),
        cr_sin: interleave(
            t.f64_bits("cr_sin_alpha_u"),
            t.f64_bits("cr_sin_u"),
            t.f64_bits("cr_sin_one_minus_alpha_u"),
        ),
        log_stable: t.f64_bits("log_stable"),
    }
}

/// `libm` sines of `alpha * u`, `u`, `(1 - alpha) * u`, with `u` built as
/// `core/logit.py:455-471` builds it.
fn libm_sines(r: &Rows) -> Vec<f64> {
    let eps = f64::EPSILON;
    let mut out = Vec::with_capacity(3 * r.alpha.len());
    for i in 0..r.alpha.len() {
        let a = r.alpha[i];
        let u = eps + (std::f64::consts::PI - 2.0 * eps) * r.u0[i].max(eps).min(1.0 - eps);
        out.extend([
            tm_core::math::sin(a * u),
            tm_core::math::sin(u),
            tm_core::math::sin((1.0 - a) * u),
        ]);
    }
    out
}

#[test]
fn numpy_sin_differs_from_libm_by_one_ulp_at_most() {
    let r = read();
    let libm = libm_sines(&r);
    let n = libm.len();
    let ulps = |x: f64, cr: f64| x.to_bits().abs_diff(cr.to_bits());
    let mut libm_misrounded = 0usize;
    let mut numpy_misrounded = 0usize;
    for j in 0..n {
        let cr = r.cr_sin[j];
        assert!(
            ulps(libm[j], cr) <= 1 && ulps(r.numpy_sin[j], cr) <= 1,
            "argument {j}: a sine is more than one unit in the last place from the correctly rounded value"
        );
        libm_misrounded += usize::from(libm[j].to_bits() != cr.to_bits());
        numpy_misrounded += usize::from(r.numpy_sin[j].to_bits() != cr.to_bits());
    }
    eprintln!(
        "not correctly rounded: libm on {libm_misrounded} of {n} arguments, NumPy on {numpy_misrounded}"
    );
    let mut differ = 0usize;
    let mut first: Option<usize> = None;
    for j in 0..n {
        let (a, e) = (libm[j], r.numpy_sin[j]);
        if a.to_bits() == e.to_bits() {
            continue;
        }
        differ += 1;
        first.get_or_insert(j);
        assert_eq!(
            a.to_bits().abs_diff(e.to_bits()),
            1,
            "argument {j}: NumPy's sine is more than one unit in the last place from libm's"
        );
    }
    if let Some(j) = first {
        let row = j / 3;
        let eps = f64::EPSILON;
        let u = eps + (std::f64::consts::PI - 2.0 * eps) * r.u0[row].max(eps).min(1.0 - eps);
        let x = [r.alpha[row] * u, u, (1.0 - r.alpha[row]) * u][j % 3];
        eprintln!(
            "np.sin differs from libm sin on {differ} of {n} arguments; first: row {row}, sin({x:?}) \
             libm {:?} (0x{:016x}), NumPy {:?} (0x{:016x}), correctly rounded {:?}",
            libm[j],
            libm[j].to_bits(),
            r.numpy_sin[j],
            r.numpy_sin[j].to_bits(),
            r.cr_sin[j]
        );
    }

    // The positive-stable draw, for the record.
    let mut lps_differ = 0usize;
    let mut max_rel = 0.0f64;
    for i in 0..r.alpha.len() {
        let a = tm_abm::eet::log_positive_stable(r.alpha[i], r.u0[i], r.u1[i]);
        let e = r.log_stable[i];
        assert!(
            a.is_finite() && e.is_finite(),
            "row {i}: a draw is not finite"
        );
        if a.to_bits() != e.to_bits() {
            lps_differ += 1;
            max_rel = max_rel.max(((a - e) / e).abs());
        }
    }
    assert!(
        differ > 0,
        "libm and NumPy now agree on every argument; update this test and the ledger"
    );
    eprintln!(
        "log positive-stable draw differs from NumPy's on {lps_differ} of {} rows, at most {max_rel:e} relative",
        r.alpha.len()
    );
}

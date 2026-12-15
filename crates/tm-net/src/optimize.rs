//! The two SciPy 1.18.1 routines AequilibraE calls to pick step sizes, ported
//! so that every branch and tolerance matches.
//!
//! - [`root_scalar_brentq`] ports `scipy.optimize.root_scalar(f, bracket=[a, b], xtol=...)`,
//!   which selects `brentq` (`_root_scalar.py:253-256`). The kernel is
//!   `scipy/optimize/Zeros/brentq.c` by Charles Harris; the wrapper logic is
//!   `_zerosmodule.c` (`call_solver`), `_zeros_py.py` (`brentq`,
//!   `_wrap_nan_raise`) and `_root_scalar.py` (`root_scalar`).
//! - [`minimize_scalar_bounded`] ports `scipy.optimize.minimize_scalar(method="Bounded")`,
//!   which is `_minimize_scalar_bounded` in `scipy/optimize/_optimize.py:2289-2433`.
//!
//! SciPy is distributed under the BSD 3-Clause license,
//! Copyright (c) 2001-2002 Enthought, Inc. 2003, SciPy Developers. The full
//! text is in `licenses/SciPy-BSD-3-Clause.txt`.

/// `_xtol` default of `brentq` (`_zeros_py.py:10`).
pub const BRENTQ_XTOL: f64 = 2e-12;
/// `_rtol` default of `brentq`, `4 * np.finfo(float).eps` (`_zeros_py.py:11`).
pub const BRENTQ_RTOL: f64 = 4.0 * f64::EPSILON;
/// `_iter` default of `brentq` (`_zeros_py.py:9`).
pub const BRENTQ_MAXITER: usize = 100;

/// How a bracketed root search ended (`RootResults.flag`).
#[derive(Clone, Debug, PartialEq)]
pub enum RootFlag {
    /// `CONVERGED`.
    Converged,
    /// `CONVERR`: the iteration cap was reached. `disp=False` in `root_scalar`
    /// turns this into a result instead of an exception.
    ConvergenceError,
    /// The function returned NaN at `root`. SciPy's `_wrap_nan_raise` raises,
    /// and `root_scalar` catches it and reports the NaN point as the root
    /// (`_root_scalar.py:285-296`).
    NanValue,
}

/// `RootResults` as `root_scalar` returns it.
#[derive(Clone, Debug, PartialEq)]
pub struct RootResult {
    pub root: f64,
    pub iterations: usize,
    pub function_calls: usize,
    pub flag: RootFlag,
}

impl RootResult {
    /// `RootResults.converged`.
    pub fn converged(&self) -> bool {
        self.flag == RootFlag::Converged
    }
}

/// `ValueError("f(a) and f(b) must have different signs")`
/// (`_zerosmodule.c`, `call_solver`, SIGNERR branch).
#[derive(Clone, Debug, PartialEq)]
pub struct SignError;

/// `root_scalar(f, bracket=[a, b], xtol=xtol)` with SciPy's defaults
/// (`rtol = 4 eps`, `maxiter = 100`, `full_output=True`, `disp=False`).
pub fn root_scalar_brentq<F: FnMut(f64) -> f64>(
    f: F,
    a: f64,
    b: f64,
    xtol: f64,
) -> Result<RootResult, SignError> {
    brentq(f, a, b, xtol, BRENTQ_RTOL, BRENTQ_MAXITER)
}

/// `brentq` from `scipy/optimize/Zeros/brentq.c`, with the NaN check of
/// `_wrap_nan_raise` applied to every function value and the outcome mapped
/// the way `root_scalar` maps it.
pub fn brentq<F: FnMut(f64) -> f64>(
    mut f: F,
    xa: f64,
    xb: f64,
    xtol: f64,
    rtol: f64,
    iter: usize,
) -> Result<RootResult, SignError> {
    let mut funcalls = 0usize;
    // `_wrap_nan_raise` counts the call, then raises on NaN.
    let mut eval = |x: f64, funcalls: &mut usize| -> Option<f64> {
        let fx = f(x);
        *funcalls += 1;
        if fx.is_nan() { None } else { Some(fx) }
    };
    let nan_at = |x: f64, funcalls: usize| RootResult {
        root: x,
        iterations: 0,
        function_calls: funcalls,
        flag: RootFlag::NanValue,
    };

    let mut xpre = xa;
    let mut xcur = xb;
    let mut xblk = 0.0;
    let mut fblk = 0.0;
    let mut spre = 0.0;
    let mut scur = 0.0;

    let Some(mut fpre) = eval(xpre, &mut funcalls) else {
        return Ok(nan_at(xpre, funcalls));
    };
    let Some(mut fcur) = eval(xcur, &mut funcalls) else {
        return Ok(nan_at(xcur, funcalls));
    };
    if fpre == 0.0 {
        return Ok(RootResult {
            root: xpre,
            iterations: 0,
            function_calls: funcalls,
            flag: RootFlag::Converged,
        });
    }
    if fcur == 0.0 {
        return Ok(RootResult {
            root: xcur,
            iterations: 0,
            function_calls: funcalls,
            flag: RootFlag::Converged,
        });
    }
    if fpre.is_sign_negative() == fcur.is_sign_negative() {
        return Err(SignError);
    }
    let mut iterations = 0usize;
    for _ in 0..iter {
        iterations += 1;
        if fpre != 0.0 && fcur != 0.0 && (fpre.is_sign_negative() != fcur.is_sign_negative()) {
            xblk = xpre;
            fblk = fpre;
            spre = xcur - xpre;
            scur = spre;
        }
        if fblk.abs() < fcur.abs() {
            xpre = xcur;
            xcur = xblk;
            xblk = xpre;

            fpre = fcur;
            fcur = fblk;
            fblk = fpre;
        }

        let delta = (xtol + rtol * xcur.abs()) / 2.0;
        let sbis = (xblk - xcur) / 2.0;
        if fcur == 0.0 || sbis.abs() < delta {
            return Ok(RootResult {
                root: xcur,
                iterations,
                function_calls: funcalls,
                flag: RootFlag::Converged,
            });
        }

        if spre.abs() > delta && fcur.abs() < fpre.abs() {
            let stry = if xpre == xblk {
                // interpolate
                -fcur * (xcur - xpre) / (fcur - fpre)
            } else {
                // extrapolate
                let dpre = (fpre - fcur) / (xpre - xcur);
                let dblk = (fblk - fcur) / (xblk - xcur);
                -fcur * (fblk * dblk - fpre * dpre) / (dblk * dpre * (fblk - fpre))
            };
            // MIN(a, b) is `((a) < (b) ? (a) : (b))`.
            let lim = {
                let a = spre.abs();
                let b = 3.0 * sbis.abs() - delta;
                if a < b { a } else { b }
            };
            if 2.0 * stry.abs() < lim {
                // good short step
                spre = scur;
                scur = stry;
            } else {
                // bisect
                spre = sbis;
                scur = sbis;
            }
        } else {
            // bisect
            spre = sbis;
            scur = sbis;
        }

        xpre = xcur;
        fpre = fcur;
        if scur.abs() > delta {
            xcur += scur;
        } else {
            xcur += if sbis > 0.0 { delta } else { -delta };
        }

        match eval(xcur, &mut funcalls) {
            Some(v) => fcur = v,
            None => return Ok(nan_at(xcur, funcalls)),
        }
    }
    Ok(RootResult {
        root: xcur,
        iterations,
        function_calls: funcalls,
        flag: RootFlag::ConvergenceError,
    })
}

/// `OptimizeResult` of the bounded scalar minimizer.
#[derive(Clone, Debug, PartialEq)]
pub struct BoundedResult {
    /// `x`: best point found.
    pub x: f64,
    /// `fun`: function value at `x`.
    pub fun: f64,
    /// `status`: 0 solution found, 1 maximum function calls reached, 2 NaN met.
    pub status: u8,
    /// `nfev`.
    pub nfev: usize,
}

/// `np.sign`: -1, 0 or 1, and NaN for NaN.
fn np_sign(x: f64) -> f64 {
    if x.is_nan() {
        f64::NAN
    } else if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// `np.maximum`: propagates NaN from either side.
fn np_maximum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a >= b {
        a
    } else {
        b
    }
}

fn bool_f64(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

/// `_minimize_scalar_bounded(func, (x1, x2), xatol=xatol, maxiter=maxiter)`
/// (`scipy/optimize/_optimize.py:2289-2433`). Note `maxfun = maxiter`: the
/// cap counts function evaluations, including the first one.
pub fn minimize_scalar_bounded<F: FnMut(f64) -> f64>(
    mut func: F,
    x1: f64,
    x2: f64,
    xatol: f64,
    maxiter: usize,
) -> BoundedResult {
    assert!(
        x1.is_finite() && x2.is_finite(),
        "Optimization bounds must be finite scalars."
    );
    assert!(x1 <= x2, "The lower bound exceeds the upper bound.");
    let maxfun = maxiter;
    let mut flag = 0u8;

    let sqrt_eps = (2.2e-16f64).sqrt();
    let golden_mean = 0.5 * (3.0 - 5.0f64.sqrt());
    let (mut a, mut b) = (x1, x2);
    let mut fulc = a + golden_mean * (b - a);
    let mut nfc = fulc;
    let mut xf = fulc;
    let mut rat = 0.0f64;
    let mut e = 0.0f64;
    let mut x = xf;
    let mut fx = func(x);
    let mut num = 1usize;
    let mut fu = f64::INFINITY;

    let mut ffulc = fx;
    let mut fnfc = fx;
    let mut xm = 0.5 * (a + b);
    let mut tol1 = sqrt_eps * xf.abs() + xatol / 3.0;
    let mut tol2 = 2.0 * tol1;

    while (xf - xm).abs() > (tol2 - 0.5 * (b - a)) {
        let mut golden = true;
        // Check for parabolic fit
        if e.abs() > tol1 {
            golden = false;
            let mut r = (xf - nfc) * (fx - ffulc);
            let mut q = (xf - fulc) * (fx - fnfc);
            let mut p = (xf - fulc) * q - (xf - nfc) * r;
            q = 2.0 * (q - r);
            if q > 0.0 {
                p = -p;
            }
            q = q.abs();
            r = e;
            e = rat;

            // Check for acceptability of parabola
            if (p.abs() < (0.5 * q * r).abs()) && (p > q * (a - xf)) && (p < q * (b - xf)) {
                rat = (p + 0.0) / q;
                x = xf + rat;
                if ((x - a) < tol2) || ((b - x) < tol2) {
                    let si = np_sign(xm - xf) + bool_f64((xm - xf) == 0.0);
                    rat = tol1 * si;
                }
            } else {
                // do a golden-section step
                golden = true;
            }
        }

        if golden {
            // do a golden-section step
            if xf >= xm {
                e = a - xf;
            } else {
                e = b - xf;
            }
            rat = golden_mean * e;
        }

        let si = np_sign(rat) + bool_f64(rat == 0.0);
        x = xf + si * np_maximum(rat.abs(), tol1);
        fu = func(x);
        num += 1;

        if fu <= fx {
            if x >= xf {
                a = xf;
            } else {
                b = xf;
            }
            fulc = nfc;
            ffulc = fnfc;
            nfc = xf;
            fnfc = fx;
            xf = x;
            fx = fu;
        } else {
            if x < xf {
                a = x;
            } else {
                b = x;
            }
            if (fu <= fnfc) || (nfc == xf) {
                fulc = nfc;
                ffulc = fnfc;
                nfc = x;
                fnfc = fu;
            } else if (fu <= ffulc) || (fulc == xf) || (fulc == nfc) {
                fulc = x;
                ffulc = fu;
            }
        }

        xm = 0.5 * (a + b);
        tol1 = sqrt_eps * xf.abs() + xatol / 3.0;
        tol2 = 2.0 * tol1;

        if num >= maxfun {
            flag = 1;
            break;
        }
    }

    if xf.is_nan() || fx.is_nan() || fu.is_nan() {
        flag = 2;
    }
    BoundedResult {
        x: xf,
        fun: fx,
        status: flag,
        nfev: num,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brentq_finds_simple_roots() {
        // SciPy docstring example: f(x) = x^2 - 1 on [-2, 0] and [0, 2].
        let r = brentq(
            |x| x * x - 1.0,
            -2.0,
            0.0,
            BRENTQ_XTOL,
            BRENTQ_RTOL,
            BRENTQ_MAXITER,
        )
        .unwrap();
        assert_eq!(r.root, -1.0);
        let r = brentq(
            |x| x * x - 1.0,
            0.0,
            2.0,
            BRENTQ_XTOL,
            BRENTQ_RTOL,
            BRENTQ_MAXITER,
        )
        .unwrap();
        assert_eq!(r.root, 1.0);
        assert!(r.converged());
    }

    #[test]
    fn brentq_sign_error_and_nan() {
        assert_eq!(
            brentq(|x| x * x + 1.0, -1.0, 1.0, 1e-6, BRENTQ_RTOL, 100),
            Err(SignError)
        );
        let r = brentq(|_| f64::NAN, 0.0, 1.0, 1e-6, BRENTQ_RTOL, 100).unwrap();
        assert_eq!((r.root, r.flag), (0.0, RootFlag::NanValue));
    }

    #[test]
    fn bounded_minimizer_matches_scipy_docstring() {
        // minimize_scalar(f, bounds=(-3, -1), method='bounded') with
        // f(x) = (x - 2) x (x + 2)^2 gives x = -2.0000002026 in SciPy's docs.
        let r = minimize_scalar_bounded(
            |x| (x - 2.0) * x * (x + 2.0) * (x + 2.0),
            -3.0,
            -1.0,
            1e-5,
            500,
        );
        assert!((r.x - -2.0000002026).abs() < 1e-9, "{}", r.x);
        assert_eq!(r.status, 0);
    }

    #[test]
    fn bounded_minimizer_counts_the_first_evaluation() {
        let mut calls = 0;
        let r = minimize_scalar_bounded(
            |x| {
                calls += 1;
                (x - 0.3).powi(2)
            },
            0.0,
            1.0,
            1e-12,
            3,
        );
        // maxfun = maxiter counts the initial evaluation: 1 + 2 loop steps.
        assert_eq!(calls, 3);
        assert_eq!(r.nfev, 3);
        assert_eq!(r.status, 1);
    }
}

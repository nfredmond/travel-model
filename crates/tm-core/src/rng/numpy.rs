//! The subset of NumPy's legacy `RandomState` that ActivitySim 1.6.0 calls,
//! bit-compatible with NumPy 2.2.6.
//!
//! Ported from NumPy v2.2.6: `numpy/random/mtrand.pyx` (seeding, `random_sample`,
//! `normal`, `lognormal`, `choice`, `permutation`, `shuffle`),
//! `numpy/random/_mt19937.pyx` (`_legacy_seeding`),
//! `numpy/random/src/legacy/legacy-distributions.c` (`legacy_gauss`,
//! `legacy_normal`, `legacy_lognormal`), and
//! `numpy/random/src/distributions/distributions.c` (`random_interval`).
//!
//! ```text
//! Copyright (c) 2005-2024, NumPy Developers.
//! All rights reserved.
//! Copyright (c) 2019 Kevin Sheppard. All rights reserved. (numpy/random)
//! ```
//!
//! Distributed under the BSD 3-Clause license; the texts are in
//! `licenses/NumPy-BSD-3-Clause.txt` and `licenses/NumPy-random-NCSA-BSD-3-Clause.txt`.
//! The bounded-integer rejection in `random_interval` descends from Richard J.
//! Wagner's Mersenne Twister, optimised by Magnus Jonsson, whose MIT-style
//! notice NumPy carries in `numpy/random/src/mt19937/LICENSE.md`
//! (`licenses/NumPy-random-mt19937-notice.txt`).
//!
//! What ActivitySim needs, and why (see `docs/research-notes.md`):
//!
//! | Method | ActivitySim call site |
//! |---|---|
//! | `RandomState(int)` / `seed(int)` | `core/random.py:202-204`, one stream per row |
//! | `RandomState([a, b])` | `core/random.py:731-732, 893-894`, global and external streams |
//! | `rand(n)` | `core/random.py:208` (offset skip) and `:248` (`random_for_df`) |
//! | `normal(loc, scale, size)` | `core/random.py:581` (`normal_for_df`) |
//! | `lognormal(mean, sigma)` | `core/random.py:574` (non-broadcast `lognormal_for_df`) |
//! | `choice(a, size, replace=False)` | `core/random.py:638` (`choice_for_df` via `core/logit.py:853`), `abm/tables/households.py:75`, `core/simulate.py:90` |
//!
//! Not implemented: `choice` with `replace=True` or with `p` (only ActivitySim's
//! own unit test calls the former; nothing calls the latter), `randint`, and
//! every other distribution.

use super::mt19937::Mt19937;
use crate::math;

/// A distribution parameter outside the range NumPy accepts.
#[derive(Debug, Clone, PartialEq)]
pub enum NumpyError {
    /// NumPy raises `ValueError: <name> < 0` for a negative scale. Like NumPy,
    /// this includes `-0.0` (the check is on the sign bit) and excludes NaN.
    NegativeParameter { name: &'static str, value: f64 },
    /// `choice(..., replace=False)` with a sample larger than the population.
    SampleLargerThanPopulation { population: usize, size: usize },
    /// `choice` from an empty population with a nonzero sample.
    EmptyPopulation,
}

impl std::fmt::Display for NumpyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NumpyError::NegativeParameter { name, value } => write!(f, "{name} < 0 (got {value})"),
            NumpyError::SampleLargerThanPopulation { population, size } => write!(
                f,
                "Cannot take a larger sample than population when 'replace=False' ({size} > {population})"
            ),
            NumpyError::EmptyPopulation => {
                write!(f, "a must be greater than 0 unless no samples are taken")
            }
        }
    }
}

impl std::error::Error for NumpyError {}

/// `CONS_NON_NEGATIVE` in `_common.pyx:433-435`: reject a set sign bit unless NaN.
fn check_non_negative(name: &'static str, value: f64) -> Result<(), NumpyError> {
    if !value.is_nan() && value.is_sign_negative() {
        Err(NumpyError::NegativeParameter { name, value })
    } else {
        Ok(())
    }
}

/// NumPy's legacy `RandomState` over MT19937: the generator plus the cached
/// second normal draw of the polar method.
#[derive(Clone, Debug)]
pub struct RandomState {
    mt: Mt19937,
    has_gauss: bool,
    gauss: f64,
}

impl RandomState {
    /// `np.random.RandomState(seed)` for an integer seed. NumPy accepts
    /// integers in [0, 2^32 - 1]; the type enforces that range here.
    pub fn new(seed: u32) -> Self {
        RandomState {
            mt: Mt19937::new(seed),
            has_gauss: false,
            gauss: 0.0,
        }
    }

    /// `np.random.RandomState([a, b, ...])`, which seeds with `init_by_array`
    /// (`_mt19937.pyx:184-194`).
    ///
    /// # Panics
    /// If `seed` is empty, as NumPy raises "Seed must be non-empty".
    pub fn from_array(seed: &[u32]) -> Self {
        RandomState {
            mt: Mt19937::from_array(seed),
            has_gauss: false,
            gauss: 0.0,
        }
    }

    /// `RandomState.seed(int)`. Reseeding also clears the cached normal draw
    /// (`mtrand.pyx:255-256`, `_reset_gauss`).
    pub fn seed(&mut self, seed: u32) {
        self.mt.init_genrand(seed);
        self.reset_gauss();
    }

    /// `RandomState.seed([a, b, ...])`.
    pub fn seed_array(&mut self, seed: &[u32]) {
        self.mt.init_by_array(seed);
        self.reset_gauss();
    }

    fn reset_gauss(&mut self) {
        self.has_gauss = false;
        self.gauss = 0.0;
    }

    /// Whether a second polar-method normal is cached for the next normal call.
    pub fn has_gauss(&self) -> bool {
        self.has_gauss
    }

    /// The underlying generator.
    pub fn bit_generator(&self) -> &Mt19937 {
        &self.mt
    }

    /// One `random_sample()` / `rand()` draw: a 53-bit double in [0, 1).
    #[inline]
    pub fn random_sample(&mut self) -> f64 {
        self.mt.next_f64()
    }

    /// `rand(n)` written into `out`.
    pub fn random_sample_fill(&mut self, out: &mut [f64]) {
        for v in out {
            *v = self.mt.next_f64();
        }
    }

    /// `rand(n)`.
    pub fn rand(&mut self, n: usize) -> Vec<f64> {
        let mut out = vec![0.0; n];
        self.random_sample_fill(&mut out);
        out
    }

    /// Discard `n` doubles, exactly as `rand(n)` would consume them (two words
    /// each). The cached normal draw is untouched, as in NumPy.
    pub fn skip_doubles(&mut self, n: u64) {
        self.mt
            .skip_u32(n.checked_mul(2).expect("skip count overflows u64"));
    }

    /// `legacy_gauss` (`legacy-distributions.c:18-40`): the Marsaglia polar
    /// method. Each pass yields two normals; the second is cached and returned
    /// by the next call, until a reseed clears it.
    pub fn standard_normal(&mut self) -> f64 {
        if self.has_gauss {
            let temp = self.gauss;
            self.has_gauss = false;
            self.gauss = 0.0;
            return temp;
        }
        let (mut x1, mut x2, mut r2);
        loop {
            x1 = 2.0 * self.mt.next_f64() - 1.0;
            x2 = 2.0 * self.mt.next_f64() - 1.0;
            r2 = x1 * x1 + x2 * x2;
            if !(r2 >= 1.0 || r2 == 0.0) {
                break;
            }
        }
        // f = sqrt(-2.0 * log(r2) / r2), evaluated left to right as in C.
        let f = math::sqrt(-2.0 * math::ln(r2) / r2);
        self.gauss = f * x1;
        self.has_gauss = true;
        f * x2
    }

    /// `normal(loc, scale)` for one draw: `loc + scale * gauss`
    /// (`legacy-distributions.c:163-165`).
    pub fn normal(&mut self, loc: f64, scale: f64) -> Result<f64, NumpyError> {
        check_non_negative("scale", scale)?;
        Ok(loc + scale * self.standard_normal())
    }

    /// `normal(loc, scale, size=out.len())` with scalar `loc` and `scale`.
    pub fn normal_fill(&mut self, loc: f64, scale: f64, out: &mut [f64]) -> Result<(), NumpyError> {
        check_non_negative("scale", scale)?;
        for v in out {
            *v = loc + scale * self.standard_normal();
        }
        Ok(())
    }

    /// `lognormal(mean, sigma)` for one draw: `exp(mean + sigma * gauss)`
    /// (`legacy-distributions.c:167-169`).
    pub fn lognormal(&mut self, mean: f64, sigma: f64) -> Result<f64, NumpyError> {
        check_non_negative("sigma", sigma)?;
        Ok(math::exp(mean + sigma * self.standard_normal()))
    }

    /// `lognormal(mean, sigma, size=out.len())` with scalar parameters.
    pub fn lognormal_fill(
        &mut self,
        mean: f64,
        sigma: f64,
        out: &mut [f64],
    ) -> Result<(), NumpyError> {
        check_non_negative("sigma", sigma)?;
        for v in out {
            *v = math::exp(mean + sigma * self.standard_normal());
        }
        Ok(())
    }

    /// `random_interval(bitgen, max)` (`distributions.c:1075-1100`): a uniform
    /// integer in [0, max] by masked rejection on 32-bit words.
    ///
    /// # Panics
    /// If `max > 2^32 - 1`. NumPy then draws 64-bit words, built as
    /// `(next << 32) | next` with an unspecified C evaluation order, so that
    /// branch is left out rather than guessed.
    pub fn random_interval(&mut self, max: u64) -> u64 {
        if max == 0 {
            return 0;
        }
        assert!(
            max <= 0xffff_ffff,
            "random_interval above 2^32 - 1 is not implemented"
        );
        let mut mask = max;
        mask |= mask >> 1;
        mask |= mask >> 2;
        mask |= mask >> 4;
        mask |= mask >> 8;
        mask |= mask >> 16;
        mask |= mask >> 32;
        loop {
            let value = u64::from(self.mt.next_u32()) & mask;
            if value <= max {
                return value;
            }
        }
    }

    /// `shuffle(x)` for a one-dimensional array: a Fisher-Yates pass from the
    /// last element down to index 1 (`mtrand.pyx`, `_shuffle_raw`).
    pub fn shuffle<T>(&mut self, x: &mut [T]) {
        let n = x.len();
        for i in (1..n).rev() {
            let j = self.random_interval(i as u64) as usize;
            x.swap(i, j);
        }
    }

    /// `permutation(n)` for an integer `n`: `arange(n)` shuffled. NumPy builds
    /// the array as `np.long`, which is 32 bits on Windows and 64 bits
    /// elsewhere; the draws do not depend on the element type.
    pub fn permutation(&mut self, n: usize) -> Vec<i64> {
        let mut arr: Vec<i64> = (0..n as i64).collect();
        self.shuffle(&mut arr);
        arr
    }

    /// `choice(a, size, replace=False)` with no probabilities, returning
    /// positions in [0, population). For an array `a`, the result is `a[idx]`.
    ///
    /// NumPy takes the first `size` entries of `permutation(population)`
    /// (`mtrand.pyx`, `choice`), so it shuffles the whole population even when
    /// `size` is small or zero.
    pub fn choice_without_replacement(
        &mut self,
        population: usize,
        size: usize,
    ) -> Result<Vec<i64>, NumpyError> {
        if population == 0 && size != 0 {
            return Err(NumpyError::EmptyPopulation);
        }
        if size > population {
            return Err(NumpyError::SampleLargerThanPopulation { population, size });
        }
        let mut idx = self.permutation(population);
        idx.truncate(size);
        Ok(idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reseed_clears_cached_normal() {
        let mut a = RandomState::new(7);
        a.standard_normal();
        assert!(a.has_gauss());
        a.seed(7);
        assert!(!a.has_gauss());
        let mut b = RandomState::new(7);
        assert_eq!(a.standard_normal().to_bits(), b.standard_normal().to_bits());
    }

    #[test]
    fn skip_does_not_touch_cache() {
        let mut a = RandomState::new(3);
        let first = a.standard_normal();
        a.skip_doubles(5);
        let cached = a.standard_normal();
        let mut b = RandomState::new(3);
        assert_eq!(first.to_bits(), b.standard_normal().to_bits());
        assert_eq!(cached.to_bits(), b.standard_normal().to_bits());
    }

    #[test]
    fn negative_zero_scale_is_rejected_like_numpy() {
        let mut r = RandomState::new(0);
        assert!(r.normal(0.0, -0.0).is_err());
        assert!(r.normal(0.0, f64::NAN).is_ok());
        assert!(r.normal(0.0, 0.0).is_ok());
    }

    #[test]
    fn choice_checks_sizes() {
        let mut r = RandomState::new(0);
        assert!(r.choice_without_replacement(3, 4).is_err());
        assert!(r.choice_without_replacement(0, 1).is_err());
        assert_eq!(
            r.choice_without_replacement(0, 0).unwrap(),
            Vec::<i64>::new()
        );
        let mut p = r.choice_without_replacement(10, 10).unwrap();
        p.sort_unstable();
        assert_eq!(p, (0..10).collect::<Vec<_>>());
    }
}

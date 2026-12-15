//! Shared foundations for the demand model, ported from ActivitySim 1.6.0 and
//! NumPy where a source exists. See `docs/plan.md` and `docs/research-notes.md`.
//!
//! - [`math`]: `exp`, `ln`, and friends with identical results on every platform.
//! - [`hash`]: MD5 and ActivitySim's `hash32`.
//! - [`rng`]: MT19937, NumPy's legacy `RandomState`, and ActivitySim's per-row
//!   random streams.
//! - [`table`]: typed columns and tables that carry pandas' numeric types.

pub mod hash;
pub mod math;
pub mod rng;
pub mod table;

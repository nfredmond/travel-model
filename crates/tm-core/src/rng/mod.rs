//! Random numbers that match ActivitySim 1.6.0 draw for draw.
//!
//! - [`mt19937`]: the Mersenne Twister generator.
//! - [`numpy`]: the part of NumPy's legacy `RandomState` that ActivitySim uses.
//! - [`streams`]: ActivitySim's per-row random streams (`core/random.py`).

pub mod mt19937;
pub mod numpy;
pub mod streams;

pub use mt19937::Mt19937;
pub use numpy::{NumpyError, RandomState};
pub use streams::{Channel, Param, Random, StreamError};

//! Choice kernels ported from ActivitySim 1.6.0: the numerical core that turns
//! utilities into probabilities and probabilities into choices.
//!
//! - [`logit`]: `utils_to_probs`, `make_choices` (`choice_maker`), MNL
//!   logsums, and the draw in `interaction_dataset`.
//! - [`nested`]: the nest tree and the nested logit helpers.
//! - [`sample`]: inverse-CDF sampling of alternatives, pick counts, and the
//!   sample's row order.
//! - [`sampled_choice`]: the choice among sampled alternatives.
//! - [`accessibility`]: the accessibility accumulation kernel.
//! - [`numsum`]: NumPy's pairwise row sum (BSD 3-Clause, NumPy Developers),
//!   which `utils_to_probs` and the MNL logsum use to match NumPy's bits.
//!
//! Kernels take plain row-major arrays ([`MatrixRef`]) and return plain
//! arrays. They do not know about tables or expressions. Dtypes follow
//! upstream (`docs/dtype-census.md` section 6), and every `exp`, `ln`, and
//! `log1p` goes through `tm_core::math`.
//!
//! `skip_failed_choices` is ActivitySim's setting of that name, on by
//! default in 1.6. With it on, rows ActivitySim reports as bad come back in a
//! `failed` list; with it off they are an error.

pub mod accessibility;
pub mod error;
pub mod logit;
pub mod matrix;
pub mod nested;
pub mod numsum;
pub mod sample;
pub mod sampled_choice;

pub use error::{ChoiceError, FailedRows, FailureReason};
pub use matrix::{LabeledMatrix, MatrixRef};

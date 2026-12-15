//! Errors from the choice kernels.

use tm_core::rng::StreamError;

/// Why ActivitySim's `report_bad_choices` (`core/logit.py:70-172`) was called
/// for a set of rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureReason {
    /// Every exponentiated utility in the row is zero (`core/logit.py:395-406`).
    AllProbabilitiesZero,
    /// The row sum of exponentiated utilities is infinite (`core/logit.py:408-418`).
    InfiniteExpUtilities,
    /// The row sum of exponentiated utilities is NaN (`core/logit.py:420-431`).
    NanExpUtilities,
    /// Probabilities differ from 1 by more than 0.001 (`core/logit.py:778-794`,
    /// `core/simulate.py` `eval_nl`).
    ProbabilitiesDoNotSumToOne,
}

impl FailureReason {
    /// The message ActivitySim logs.
    pub fn message(self) -> &'static str {
        match self {
            FailureReason::AllProbabilitiesZero => "all probabilities are zero",
            FailureReason::InfiniteExpUtilities => "infinite exponentiated utilities",
            FailureReason::NanExpUtilities => "nan exponentiated utilities",
            FailureReason::ProbabilitiesDoNotSumToOne => "probabilities do not add up to 1",
        }
    }
}

/// Rows that failed one check. With `skip_failed_choices` on (the 1.6
/// default) ActivitySim logs these, counts the households as skipped, and
/// carries on; the kernels here return them in their output for the caller to
/// act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedRows {
    pub reason: FailureReason,
    /// Row positions in the input, ascending.
    pub rows: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChoiceError {
    /// A data slice does not match the stated shape.
    Shape {
        what: &'static str,
        expected: usize,
        got: usize,
    },
    /// `report_bad_choices` with `skip_failed_choices` off raises
    /// `InvalidTravelError` (`core/logit.py:171-172`).
    BadChoices(FailedRows),
    /// Overflow protection needs a row maximum, and NumPy raises on an empty
    /// row (`np.max` of a zero-size axis).
    EmptyRows,
    /// A nest name appears more than once (`core/logit.py:932-948`).
    DuplicateNests(Vec<String>),
    /// A named nest coefficient is not in the coefficients table
    /// (`core/simulate.py:496-499`).
    UnknownNestCoefficient(String),
    /// A leaf of the nest tree has no utility column, or a spec column has no
    /// leaf (pandas `KeyError`, `core/simulate.py:1300`).
    MissingAlternative(String),
    /// Leaves of the nest tree and spec columns are different sets
    /// (`core/simulate.py:1300`).
    AlternativesMismatch,
    /// Chooser IDs of sampled alternatives must be grouped and ascending
    /// (`core/interaction_sample_simulate.py` asserts
    /// `is_monotonic_increasing`).
    ChoosersNotSorted,
    /// The sampler needs at least one alternative.
    NoAlternatives,
    /// A random stream call failed.
    Random(StreamError),
}

impl std::fmt::Display for ChoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChoiceError::Shape {
                what,
                expected,
                got,
            } => write!(f, "{what}: expected {expected} values, got {got}"),
            ChoiceError::BadChoices(failed) => write!(
                f,
                "{} for {} rows (first row {:?})",
                failed.reason.message(),
                failed.rows.len(),
                failed.rows.first()
            ),
            ChoiceError::EmptyRows => write!(f, "rows have no alternatives"),
            ChoiceError::DuplicateNests(names) => {
                write!(f, "duplicate nest key/s {names:?} in nest spec")
            }
            ChoiceError::UnknownNestCoefficient(name) => {
                write!(f, "{name} not in nest coefficients")
            }
            ChoiceError::MissingAlternative(name) => write!(f, "no column for alternative {name}"),
            ChoiceError::AlternativesMismatch => {
                write!(f, "nest leaves and spec columns are different sets")
            }
            ChoiceError::ChoosersNotSorted => {
                write!(f, "chooser IDs of sampled alternatives are not ascending")
            }
            ChoiceError::NoAlternatives => write!(f, "no alternatives to sample from"),
            ChoiceError::Random(e) => write!(f, "random stream: {e}"),
        }
    }
}

impl std::error::Error for ChoiceError {}

impl From<StreamError> for ChoiceError {
    fn from(e: StreamError) -> Self {
        ChoiceError::Random(e)
    }
}

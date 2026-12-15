//! Errors and planner notices.

use std::fmt;

use tm_data::provenance::Severity;
use tm_data::{DataError, Notice};

/// Why synthesis could not run.
#[derive(Debug)]
pub enum SynthError {
    /// Fetching or reading public data failed.
    Data(DataError),
    /// The inputs are inconsistent (for example a zone outside the region).
    Invalid(String),
    /// Writing an output file failed.
    Io { path: String, message: String },
}

impl fmt::Display for SynthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SynthError::Data(e) => write!(f, "{e}"),
            SynthError::Invalid(m) => f.write_str(m),
            SynthError::Io { path, message } => write!(f, "could not write {path}: {message}"),
        }
    }
}

impl std::error::Error for SynthError {}

impl From<DataError> for SynthError {
    fn from(e: DataError) -> Self {
        SynthError::Data(e)
    }
}

pub type Result<T> = std::result::Result<T, SynthError>;

/// Dataset ID used on every notice this crate adds.
pub const NOTICE_ID: &str = "synthetic-population";

pub(crate) fn info(message: impl Into<String>) -> Notice {
    Notice {
        dataset_id: NOTICE_ID.into(),
        severity: Severity::Info,
        message: message.into(),
    }
}

pub(crate) fn warning(message: impl Into<String>) -> Notice {
    Notice {
        dataset_id: NOTICE_ID.into(),
        severity: Severity::Warning,
        message: message.into(),
    }
}

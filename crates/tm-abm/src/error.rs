//! One error type for everything this crate reads.

use std::fmt;
use std::path::Path;

/// A failure to read or interpret a model pack, with enough context (file,
/// row, key) to find the cause.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub message: String,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
        }
    }

    /// Prefix the message with a file path.
    pub fn in_file(self, path: &Path) -> Error {
        Error {
            message: format!("{}: {}", path.display(), self.message),
        }
    }

    /// Prefix the message with any other context.
    pub fn context(self, what: impl fmt::Display) -> Error {
        Error {
            message: format!("{what}: {}", self.message),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<tm_core::table::TableError> for Error {
    fn from(e: tm_core::table::TableError) -> Error {
        Error::new(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Return early with an [`Error`] built from a format string.
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::error::Error::new(format!($($arg)*)))
    };
}
pub(crate) use bail;

/// Read a whole file as UTF-8 text, naming the file on failure.
pub(crate) fn read_text(path: &Path) -> Result<String> {
    let bytes =
        std::fs::read(path).map_err(|e| Error::new(format!("cannot read: {e}")).in_file(path))?;
    String::from_utf8(bytes).map_err(|e| Error::new(format!("not UTF-8 text: {e}")).in_file(path))
}

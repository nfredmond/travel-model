//! Errors. Every URL stored in an error has already been passed through
//! [`crate::secret::redact_url`], and every message from the HTTP transport
//! through the fetcher's scrubber, so no error can carry the API key.

use std::fmt;

/// A file the offline mode needed but did not find in the cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingItem {
    /// What the file is, in plain language.
    pub what: String,
    /// Where it would be downloaded from (redacted).
    pub url: String,
    /// Where it was expected in the cache.
    pub cache_path: String,
    /// Why the cached copy could not be used, when one exists.
    pub reason: Option<String>,
}

/// Errors from fetching, caching, and reading public data.
#[derive(Debug)]
pub enum DataError {
    /// The server answered with an HTTP status that is not success.
    Http { url: String, status: u16 },
    /// The connection failed after every retry.
    Transport { url: String, message: String },
    /// The server sent a web page where a data file was expected.
    HtmlInsteadOfData { url: String },
    /// The download was cancelled.
    Cancelled,
    /// Offline mode found files missing from the cache.
    MissingFromCache { items: Vec<MissingItem> },
    /// A downloaded file did not match the publisher's checksum.
    ChecksumMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    /// A file could not be parsed.
    Parse { file: String, message: String },
    /// The Census Data API path was requested with no key.
    NoApiKey,
    /// An API key was supplied but is malformed. The message never contains it.
    InvalidApiKey(String),
    /// No vintage of a dataset was found.
    VintageNotFound { what: String, looked_in: String },
    /// A file-system error.
    Io { path: String, message: String },
    /// A request the crate cannot satisfy, explained in the message.
    Invalid(String),
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataError::Http { url, status } => {
                write!(f, "the server returned HTTP {status} for {url}")
            }
            DataError::Transport { url, message } => {
                write!(f, "could not download {url}: {message}")
            }
            DataError::HtmlInsteadOfData { url } => write!(
                f,
                "the server returned a web page instead of the data file at {url}; \
                 the file may have moved or the site may be down"
            ),
            DataError::Cancelled => write!(f, "the download was cancelled"),
            DataError::MissingFromCache { items } => {
                write!(
                    f,
                    "offline mode: {} file(s) needed are not in the cache:",
                    items.len()
                )?;
                for it in items {
                    write!(
                        f,
                        "\n  - {} (expected at {}; source {})",
                        it.what, it.cache_path, it.url
                    )?;
                    if let Some(r) = &it.reason {
                        write!(f, "; {r}")?;
                    }
                }
                Ok(())
            }
            DataError::ChecksumMismatch {
                url,
                expected,
                actual,
            } => write!(
                f,
                "the file from {url} does not match the publisher's SHA-256 checksum \
                 (expected {expected}, got {actual})"
            ),
            DataError::Parse { file, message } => write!(f, "could not read {file}: {message}"),
            DataError::NoApiKey => write!(
                f,
                "the Census Data API path needs an API key, and none was found. Set the \
                 CENSUS_API_KEY environment variable, or use the summary-file path, which \
                 needs no key"
            ),
            DataError::InvalidApiKey(m) => write!(f, "{m}"),
            DataError::VintageNotFound { what, looked_in } => {
                write!(f, "no published vintage of {what} was found in {looked_in}")
            }
            DataError::Io { path, message } => write!(f, "file error at {path}: {message}"),
            DataError::Invalid(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for DataError {}

impl DataError {
    pub(crate) fn io(path: &std::path::Path, e: &std::io::Error) -> Self {
        DataError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        }
    }

    pub(crate) fn parse(file: impl Into<String>, message: impl Into<String>) -> Self {
        DataError::Parse {
            file: file.into(),
            message: message.into(),
        }
    }
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, DataError>;

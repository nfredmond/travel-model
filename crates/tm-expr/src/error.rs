//! Errors from parsing and evaluation.

use std::fmt;

use crate::ast::Span;

#[derive(Clone, Debug, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

impl ParseError {
    pub fn new(message: &str, span: Span) -> Self {
        ParseError {
            message: message.to_string(),
            span,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at {}..{}",
            self.message, self.span.start, self.span.end
        )
    }
}

impl std::error::Error for ParseError {}

/// What went wrong while evaluating.
#[derive(Clone, Debug, PartialEq)]
pub enum ErrorKind {
    /// The expression uses something this evaluator does not implement. The
    /// payload names the construct (for example `method Series.unstack`).
    Unsupported(String),
    /// A name is not bound.
    Name(String),
    /// Python or NumPy would raise here (a type or value error).
    Type,
    /// The host (data, skims, random draws, helpers) reported a problem.
    Host,
    /// The text did not parse.
    Parse,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EvalError {
    pub kind: ErrorKind,
    pub message: String,
    pub span: Option<Span>,
}

impl EvalError {
    pub fn unsupported(construct: impl Into<String>) -> Self {
        let construct = construct.into();
        EvalError {
            message: format!("not supported: {construct}"),
            kind: ErrorKind::Unsupported(construct),
            span: None,
        }
    }

    pub fn name(name: &str) -> Self {
        EvalError {
            kind: ErrorKind::Name(name.to_string()),
            message: format!("name '{name}' is not defined"),
            span: None,
        }
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        EvalError {
            kind: ErrorKind::Type,
            message: message.into(),
            span: None,
        }
    }

    pub fn host(message: impl Into<String>) -> Self {
        EvalError {
            kind: ErrorKind::Host,
            message: message.into(),
            span: None,
        }
    }

    pub fn at(mut self, span: Span) -> Self {
        if self.span.is_none() {
            self.span = Some(span);
        }
        self
    }

    /// The name of the unsupported construct, if that is what this is.
    pub fn unsupported_construct(&self) -> Option<&str> {
        match &self.kind {
            ErrorKind::Unsupported(c) => Some(c),
            _ => None,
        }
    }
}

impl From<ParseError> for EvalError {
    fn from(e: ParseError) -> Self {
        EvalError {
            kind: ErrorKind::Parse,
            message: e.message,
            span: Some(e.span),
        }
    }
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.span {
            Some(s) => write!(f, "{} (at {}..{})", self.message, s.start, s.end),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for EvalError {}

pub type Result<T> = std::result::Result<T, EvalError>;

/// Shorthand for an unsupported-construct error.
pub fn unsupported<T>(construct: impl Into<String>) -> Result<T> {
    Err(EvalError::unsupported(construct))
}

/// Shorthand for a type error.
pub fn type_err<T>(message: impl Into<String>) -> Result<T> {
    Err(EvalError::type_error(message))
}

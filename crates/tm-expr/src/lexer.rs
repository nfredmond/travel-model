//! Tokenizer for single Python expressions.

use crate::ast::Span;
use crate::error::ParseError;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Name(String),
    Int(i64),
    Float(f64),
    Str(String),
    /// Operators and punctuation, including keywords such as `and`.
    Op(&'static str),
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}

const KEYWORDS: &[&str] = &[
    "and", "or", "not", "in", "is", "if", "else", "lambda", "for", "True", "False", "None",
];

/// Operators, longest first so that `**` wins over `*`.
const OPERATORS: &[&str] = &[
    "**", "//", "==", "!=", "<=", ">=", "<", ">", "+", "-", "*", "/", "%", "&", "|", "^", "~", "(",
    ")", "[", "]", "{", "}", ",", ":", ".", "=", "@",
];

pub fn tokenize(src: &str) -> Result<Vec<Token>, ParseError> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // A comment runs to the end of the line. ActivitySim appends
        // " # (2)" to duplicate simulate expressions (core/simulate.py
        // uniquify_spec_index), and Python's eval ignores it.
        if c == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            // A string prefix such as r'...' or b"...".
            if (c == b'r' || c == b'R' || c == b'b' || c == b'B' || c == b'u' || c == b'U')
                && i + 1 < bytes.len()
                && (bytes[i + 1] == b'\'' || bytes[i + 1] == b'"')
            {
                let raw = c == b'r' || c == b'R';
                let (s, end) = read_string(src, i + 1, raw)?;
                out.push(Token {
                    tok: Tok::Str(s),
                    span: Span::new(start, end),
                });
                i = end;
                continue;
            }
            if (c == b'f' || c == b'F')
                && i + 1 < bytes.len()
                && (bytes[i + 1] == b'\'' || bytes[i + 1] == b'"')
            {
                return Err(ParseError::new(
                    "f-strings are not supported",
                    Span::new(i, i + 2),
                ));
            }
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] >= 0x80)
            {
                i += 1;
            }
            let word = &src[start..i];
            let tok = match KEYWORDS.iter().find(|k| **k == word) {
                Some(k) => Tok::Op(k),
                None => Tok::Name(word.to_string()),
            };
            out.push(Token {
                tok,
                span: Span::new(start, i),
            });
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let (tok, end) = read_number(src, i)?;
            out.push(Token {
                tok,
                span: Span::new(start, end),
            });
            i = end;
            continue;
        }
        if c == b'\'' || c == b'"' {
            let (s, end) = read_string(src, i, false)?;
            out.push(Token {
                tok: Tok::Str(s),
                span: Span::new(start, end),
            });
            i = end;
            continue;
        }
        let rest = &src[i..];
        match OPERATORS.iter().find(|op| rest.starts_with(**op)) {
            Some(op) => {
                out.push(Token {
                    tok: Tok::Op(op),
                    span: Span::new(i, i + op.len()),
                });
                i += op.len();
            }
            None => {
                let ch = rest.chars().next().unwrap_or('?');
                return Err(ParseError::new(
                    &format!("unexpected character '{ch}'"),
                    Span::new(i, i + ch.len_utf8()),
                ));
            }
        }
    }
    out.push(Token {
        tok: Tok::End,
        span: Span::new(src.len(), src.len()),
    });
    Ok(out)
}

fn read_number(src: &str, start: usize) -> Result<(Tok, usize), ParseError> {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut is_float = false;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        is_float = true;
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        if j < bytes.len() && bytes[j].is_ascii_digit() {
            is_float = true;
            i = j;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    if i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return Err(ParseError::new(
            "invalid number literal",
            Span::new(start, i + 1),
        ));
    }
    let text: String = src[start..i].chars().filter(|&c| c != '_').collect();
    let span = Span::new(start, i);
    if is_float {
        // Rust's parser rounds decimal text correctly, as CPython's does.
        let v: f64 = text
            .parse()
            .map_err(|_| ParseError::new("invalid float literal", span))?;
        Ok((Tok::Float(v), i))
    } else {
        match text.parse::<i64>() {
            Ok(v) => Ok((Tok::Int(v), i)),
            Err(_) => Err(ParseError::new(
                "integer literal does not fit in 64 bits (Python big integers are not supported)",
                span,
            )),
        }
    }
}

fn read_string(src: &str, start: usize, raw: bool) -> Result<(String, usize), ParseError> {
    let bytes = src.as_bytes();
    let quote = bytes[start];
    if start + 2 < bytes.len() && bytes[start + 1] == quote && bytes[start + 2] == quote {
        return Err(ParseError::new(
            "triple-quoted strings are not supported",
            Span::new(start, start + 3),
        ));
    }
    let mut out = String::new();
    let mut chars = src[start + 1..].char_indices();
    while let Some((k, ch)) = chars.next() {
        let pos = start + 1 + k;
        if ch as u32 == u32::from(quote) {
            return Ok((out, pos + 1));
        }
        if ch == '\\' && !raw {
            match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 't')) => out.push('\t'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, '0')) => out.push('\0'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, '\'')) => out.push('\''),
                Some((_, '"')) => out.push('"'),
                Some((_, other)) => {
                    // Python keeps unknown escapes as written.
                    out.push('\\');
                    out.push(other);
                }
                None => break,
            }
            continue;
        }
        if ch == '\\' && raw {
            out.push('\\');
            if let Some((_, next)) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if ch == '\n' {
            break;
        }
        out.push(ch);
    }
    Err(ParseError::new(
        "unterminated string literal",
        Span::new(start, src.len()),
    ))
}

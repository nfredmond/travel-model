//! CSV read the way `pandas.read_csv(path, comment="#")` reads it.
//!
//! ActivitySim reads every spec, coefficient, alternatives, and input table
//! with pandas' C parser, and what it gets depends on that parser's rules: a
//! `#` outside quotes ends the line, blank and whitespace-only lines vanish,
//! short rows are padded with missing values, certain strings mean NaN, and
//! each column's type is inferred (int64, then float64, then bool, then
//! strings). Floats come from pandas' own `precise_xstrtod`, which is not
//! correctly rounded for long digit strings: in this pack, 29 values in the
//! stop frequency coefficient files parse to a different double than
//! Python's `float()` gives (none of them changes after the float32 cast),
//! and the example land_use.csv has 22 more. So this module ports the
//! parser, not just the format.
//!
//! Ported from pandas 2.3.2, `pandas/_libs/src/parser/tokenizer.c`
//! (`tokenize_bytes`, `end_line`, `str_to_int64`, `precise_xstrtod`) and
//! `pandas/_libs/parsers.pyx` (`_get_header`, `_convert_tokens`, `_try_double`).
//! Copyright (c) 2008-2011, AQR Capital Management, LLC, Lambda Foundry, Inc.
//! and PyData Development Team; Copyright (c) 2011-2023, Open source
//! contributors. BSD 3-Clause; see `licenses/pandas-BSD-3-Clause.txt`.
//! pandas' tokenizer.c (Copyright (c) 2012, Lambda Foundry, Inc.) states that
//! it combines elements of Python's built-in csv module (Python Software
//! Foundation License, `licenses/pandas-PSF-LICENSE.txt`) and Warren
//! Weckesser's textreader (BSD 3-Clause).
//!
//! Only the options ActivitySim uses are supported: comma delimiter, double
//! quote with `""` escapes, `#` comments, header on the first row, no index
//! inference, UTF-8 text (a leading byte-order mark is dropped, as pandas does).

use crate::error::{Result, bail};

/// pandas' default missing-value strings (`pandas/_libs/parsers.pyx`,
/// `STR_NA_VALUES`), which `read_csv` uses unless told otherwise.
pub const DEFAULT_NA: [&str; 19] = [
    "", "#N/A", "#N/A N/A", "#NA", "-1.#IND", "-1.#QNAN", "-NaN", "-nan", "1.#IND", "1.#QNAN",
    "<NA>", "N/A", "NA", "NULL", "NaN", "None", "n/a", "nan", "null",
];

/// The explicit list `assign.read_assignment_spec` passes (pandas 1.5's
/// defaults, without "None"), with `keep_default_na=False`
/// (`core/assign.py:104-128`).
pub const ASSIGNMENT_NA: [&str; 18] = [
    "", "#N/A", "#N/A N/A", "#NA", "-1.#IND", "-1.#QNAN", "-NaN", "-nan", "1.#IND", "1.#QNAN",
    "<NA>", "N/A", "NA", "NULL", "NaN", "n/a", "nan", "null",
];

/// A column as pandas types it.
#[derive(Clone, Debug, PartialEq)]
pub enum CsvColumn {
    /// int64, no missing values.
    Int(Vec<i64>),
    /// float64; missing values are NaN.
    Float(Vec<f64>),
    /// bool, no missing values.
    Bool(Vec<bool>),
    /// object (Python `str`); `None` is NaN.
    Str(Vec<Option<String>>),
}

impl CsvColumn {
    pub fn len(&self) -> usize {
        match self {
            CsvColumn::Int(v) => v.len(),
            CsvColumn::Float(v) => v.len(),
            CsvColumn::Bool(v) => v.len(),
            CsvColumn::Str(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// NumPy's name for the column's dtype.
    pub fn dtype_name(&self) -> &'static str {
        match self {
            CsvColumn::Int(_) => "int64",
            CsvColumn::Float(_) => "float64",
            CsvColumn::Bool(_) => "bool",
            CsvColumn::Str(_) => "object",
        }
    }

    /// One cell.
    pub fn cell(&self, row: usize) -> Cell {
        match self {
            CsvColumn::Int(v) => Cell::Int(v[row]),
            CsvColumn::Float(v) => Cell::Float(v[row]),
            CsvColumn::Bool(v) => Cell::Bool(v[row]),
            CsvColumn::Str(v) => match &v[row] {
                Some(s) => Cell::Str(s.clone()),
                None => Cell::Float(f64::NAN),
            },
        }
    }

    /// Rows at `positions`, in that order.
    pub fn take(&self, positions: &[usize]) -> CsvColumn {
        fn pick<T: Clone>(v: &[T], p: &[usize]) -> Vec<T> {
            p.iter().map(|&i| v[i].clone()).collect()
        }
        match self {
            CsvColumn::Int(v) => CsvColumn::Int(pick(v, positions)),
            CsvColumn::Float(v) => CsvColumn::Float(pick(v, positions)),
            CsvColumn::Bool(v) => CsvColumn::Bool(pick(v, positions)),
            CsvColumn::Str(v) => CsvColumn::Str(pick(v, positions)),
        }
    }
}

/// One cell as Python sees it after `read_csv`.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
}

impl Cell {
    pub fn is_nan(&self) -> bool {
        matches!(self, Cell::Float(f) if f.is_nan())
    }
}

/// A parsed CSV file: column names (deduplicated as pandas does) and typed
/// columns, plus each data row's 0-based position among the tokenized rows.
#[derive(Clone, Debug)]
pub struct CsvFrame {
    pub names: Vec<String>,
    pub columns: Vec<CsvColumn>,
}

impl CsvFrame {
    pub fn len(&self) -> usize {
        self.columns.first().map_or(0, CsvColumn::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn position(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    pub fn column(&self, name: &str) -> Option<&CsvColumn> {
        self.position(name).map(|i| &self.columns[i])
    }
}

/// Options for [`read_str`].
#[derive(Clone, Copy, Debug)]
pub struct CsvOptions<'a> {
    pub na_values: &'a [&'a str],
}

impl Default for CsvOptions<'_> {
    fn default() -> Self {
        CsvOptions {
            na_values: &DEFAULT_NA,
        }
    }
}

/// Split text into records as pandas' tokenizer does with `comment='#'`,
/// `skip_blank_lines=True`. The first record is the header. Rows longer than
/// the row before them are an error (as `on_bad_lines='error'`); shorter rows
/// are padded with empty fields.
pub fn tokenize(text: &str) -> Result<Vec<Vec<String>>> {
    records(text, CsvMode::Spec)
}

#[derive(Clone, Copy, PartialEq)]
enum CsvMode {
    Spec,
    PlainTable,
    RawRecords,
}

/// csv.reader used by the extended skim-name check reads comment rows too.
pub(crate) fn raw_records(text: &str) -> Result<Vec<Vec<String>>> {
    records(text, CsvMode::RawRecords)
}

fn records(text: &str, mode: CsvMode) -> Result<Vec<Vec<String>>> {
    let is_comment = |c| mode == CsvMode::Spec && c == '#';
    const QUOTE: char = '"';
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let chars: Vec<char> = text.chars().collect();

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum S {
        StartRecord,
        StartField,
        InField,
        InQuoted,
        QuoteInQuoted,
        EatComment,
        EatLineComment,
        WhitespaceLine,
        EatCrnl,
        EatCrnlNop,
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut state = S::StartRecord;
    let mut file_line = 1usize;

    // end_line (tokenizer.c:385): pad short rows; refuse long ones after the first data row.
    let end_line = |rows: &mut Vec<Vec<String>>,
                    row: &mut Vec<String>,
                    file_line: usize|
     -> Result<()> {
        let mut r = std::mem::take(row);
        if mode != CsvMode::RawRecords
            && let Some(prev) = rows.last()
        {
            let expected = prev.len();
            if r.len() > expected {
                if rows.len() == 1 {
                    bail!(
                        "line {file_line}: the first data row has {} fields but the header has {expected}; \
                         pandas would use the extra leading fields as an index, which this reader does not support",
                        r.len()
                    );
                }
                bail!(
                    "line {file_line}: expected {expected} fields, saw {}",
                    r.len()
                );
            }
            while r.len() < expected {
                r.push(String::new());
            }
        }
        rows.push(r);
        Ok(())
    };

    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match state {
            S::WhitespaceLine => {
                if c == '\n' {
                    file_line += 1;
                    state = S::StartRecord;
                } else if c == '\r' {
                    file_line += 1;
                    state = S::EatCrnlNop;
                } else if c == ' ' || c == '\t' {
                } else {
                    // Backtrack to the start of the line and read it as a record.
                    i -= 1;
                    while i > 0 && chars[i - 1] != '\n' {
                        i -= 1;
                    }
                    state = S::StartField;
                }
            }
            S::StartRecord => {
                if c == '\n' {
                    file_line += 1;
                } else if c == '\r' {
                    file_line += 1;
                    state = S::EatCrnlNop;
                } else if is_comment(c) {
                    state = S::EatLineComment;
                } else if c == ' ' || c == '\t' {
                    state = S::WhitespaceLine;
                } else {
                    state = S::StartField;
                    i -= 1;
                }
            }
            S::StartField => {
                if c == '\n' {
                    row.push(std::mem::take(&mut field));
                    end_line(&mut rows, &mut row, file_line)?;
                    file_line += 1;
                    state = S::StartRecord;
                } else if c == '\r' {
                    row.push(std::mem::take(&mut field));
                    state = S::EatCrnl;
                } else if c == QUOTE {
                    state = S::InQuoted;
                } else if c == ',' {
                    row.push(std::mem::take(&mut field));
                } else if is_comment(c) {
                    row.push(std::mem::take(&mut field));
                    state = S::EatComment;
                } else {
                    field.push(c);
                    state = S::InField;
                }
            }
            S::EatLineComment => {
                if c == '\n' {
                    file_line += 1;
                    state = S::StartRecord;
                } else if c == '\r' {
                    file_line += 1;
                    state = S::EatCrnlNop;
                }
            }
            S::InField => {
                if c == '\n' {
                    row.push(std::mem::take(&mut field));
                    end_line(&mut rows, &mut row, file_line)?;
                    file_line += 1;
                    state = S::StartRecord;
                } else if c == '\r' {
                    row.push(std::mem::take(&mut field));
                    state = S::EatCrnl;
                } else if c == ',' {
                    row.push(std::mem::take(&mut field));
                    state = S::StartField;
                } else if is_comment(c) {
                    row.push(std::mem::take(&mut field));
                    state = S::EatComment;
                } else {
                    field.push(c);
                }
            }
            S::InQuoted => {
                if c == QUOTE {
                    state = S::QuoteInQuoted;
                } else {
                    if c == '\n' {
                        file_line += 1;
                    }
                    field.push(c);
                }
            }
            S::QuoteInQuoted => {
                if c == QUOTE {
                    field.push(c);
                    state = S::InQuoted;
                } else if c == ',' {
                    row.push(std::mem::take(&mut field));
                    state = S::StartField;
                } else if c == '\n' {
                    row.push(std::mem::take(&mut field));
                    end_line(&mut rows, &mut row, file_line)?;
                    file_line += 1;
                    state = S::StartRecord;
                } else if c == '\r' {
                    row.push(std::mem::take(&mut field));
                    state = S::EatCrnl;
                } else {
                    field.push(c);
                    state = S::InField;
                }
            }
            S::EatComment => {
                if c == '\n' {
                    end_line(&mut rows, &mut row, file_line)?;
                    file_line += 1;
                    state = S::StartRecord;
                } else if c == '\r' {
                    state = S::EatCrnl;
                }
            }
            S::EatCrnl => {
                if c == '\n' {
                    end_line(&mut rows, &mut row, file_line)?;
                    file_line += 1;
                    state = S::StartRecord;
                } else if c == ',' {
                    // A bare '\r' ended the line and this ',' starts the next one with an empty field.
                    end_line(&mut rows, &mut row, file_line)?;
                    file_line += 1;
                    row.push(String::new());
                    state = S::StartField;
                } else {
                    end_line(&mut rows, &mut row, file_line)?;
                    file_line += 1;
                    state = S::StartRecord;
                    i -= 1;
                }
            }
            S::EatCrnlNop => {
                state = S::StartRecord;
                if c != '\n' && c != ',' {
                    i -= 1;
                }
            }
        }
    }
    // parser_handle_eof (tokenizer.c:1083)
    match state {
        S::StartRecord | S::WhitespaceLine | S::EatCrnlNop | S::EatLineComment => {}
        S::InQuoted => bail!("EOF inside string starting at line {file_line}"),
        S::InField | S::StartField | S::QuoteInQuoted => {
            row.push(field);
            end_line(&mut rows, &mut row, file_line)?;
        }
        S::EatComment | S::EatCrnl => end_line(&mut rows, &mut row, file_line)?,
    }
    Ok(rows)
}

/// Column names from the header row (`parsers.pyx` `_get_header`): an empty
/// name becomes "Unnamed: i", and a repeated name gets ".1", ".2", ... with
/// named columns deduplicated before unnamed ones.
fn header_names(header: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::with_capacity(header.len());
    let mut unnamed = Vec::new();
    for (i, h) in header.iter().enumerate() {
        if h.is_empty() {
            names.push(format!("Unnamed: {i}"));
            unnamed.push(i);
        } else {
            names.push(h.clone());
        }
    }
    let order: Vec<usize> = (0..names.len())
        .filter(|i| !unnamed.contains(i))
        .chain(unnamed.iter().copied())
        .collect();
    // counts keyed by name; a Vec keeps this free of hash ordering.
    let mut counts: Vec<(String, usize)> = Vec::new();
    let get = |counts: &Vec<(String, usize)>, k: &str| {
        counts.iter().find(|(n, _)| n == k).map_or(0, |(_, c)| *c)
    };
    let set = |counts: &mut Vec<(String, usize)>, k: &str, v: usize| match counts
        .iter_mut()
        .find(|(n, _)| n == k)
    {
        Some(slot) => slot.1 = v,
        None => counts.push((k.to_string(), v)),
    };
    for i in order {
        let old = names[i].clone();
        let mut col = old.clone();
        let mut cur = get(&counts, &col);
        if cur > 0 {
            while cur > 0 {
                set(&mut counts, &old, cur + 1);
                col = format!("{old}.{cur}");
                if names.contains(&col) {
                    cur += 1;
                } else {
                    cur = get(&counts, &col);
                }
            }
        }
        names[i] = col.clone();
        let c = get(&counts, &col);
        set(&mut counts, &col, c + 1);
    }
    names
}

/// Parse CSV text into typed columns, as `pd.read_csv(..., comment="#")`.
pub fn read_str(text: &str, opts: CsvOptions<'_>) -> Result<CsvFrame> {
    parse_records(tokenize(text)?, opts)
}

/// Raw data referenced by input_checker.yaml use pd.read_csv without
/// ActivitySim's comment marker. A road name may contain a literal #.
pub(crate) fn read_plain(text: &str) -> Result<CsvFrame> {
    parse_records(records(text, CsvMode::PlainTable)?, CsvOptions::default())
}

fn parse_records(records: Vec<Vec<String>>, opts: CsvOptions<'_>) -> Result<CsvFrame> {
    let Some((header, rows)) = records.split_first() else {
        bail!("no columns to parse from file");
    };
    let names = header_names(header);
    let mut columns = Vec::with_capacity(names.len());
    for (j, name) in names.iter().enumerate() {
        let tokens: Vec<&str> = rows.iter().map(|r| r[j].as_str()).collect();
        columns.push(
            infer_column(&tokens, opts.na_values)
                .map_err(|e| e.context(format!("column '{name}'")))?,
        );
    }
    Ok(CsvFrame { names, columns })
}

/// Read a CSV file.
pub fn read_file(path: &std::path::Path, opts: CsvOptions<'_>) -> Result<CsvFrame> {
    let text = crate::error::read_text(path)?;
    read_str(&text, opts).map_err(|e| e.in_file(path))
}

/// `_convert_tokens` with no user dtype: int64, then float64, then bool, then object.
fn infer_column(tokens: &[&str], na: &[&str]) -> Result<CsvColumn> {
    let is_na = |t: &str| na.contains(&t);
    if tokens.is_empty() {
        return Ok(CsvColumn::Str(Vec::new()));
    }
    // int64 (an NA makes pandas upcast the int64 result to float64 with NaN).
    let mut ints = Vec::with_capacity(tokens.len());
    let mut na_count = 0;
    let mut int_ok = true;
    for t in tokens {
        if is_na(t) {
            na_count += 1;
            ints.push(0);
            continue;
        }
        match str_to_int64(t) {
            IntParse::Ok(v) => ints.push(v),
            IntParse::Overflow => bail!(
                "integer overflow; pandas would try uint64, which this reader does not support"
            ),
            IntParse::Invalid => {
                int_ok = false;
                break;
            }
        }
    }
    if int_ok {
        if na_count == 0 {
            return Ok(CsvColumn::Int(ints));
        }
        let floats = tokens
            .iter()
            .zip(&ints)
            .map(|(t, &v)| if is_na(t) { f64::NAN } else { v as f64 })
            .collect();
        return Ok(CsvColumn::Float(floats));
    }
    // float64
    let mut floats = Vec::with_capacity(tokens.len());
    let mut float_ok = true;
    for t in tokens {
        if is_na(t) {
            floats.push(f64::NAN);
            continue;
        }
        match to_double(t) {
            Some(v) => floats.push(v),
            None => {
                float_ok = false;
                break;
            }
        }
    }
    if float_ok {
        return Ok(CsvColumn::Float(floats));
    }
    // bool
    let truthy = |t: &str| matches!(t, "True" | "TRUE" | "true");
    let falsy = |t: &str| matches!(t, "False" | "FALSE" | "false");
    if tokens.iter().all(|t| is_na(t) || truthy(t) || falsy(t)) {
        if tokens.iter().any(|t| is_na(t)) {
            bail!(
                "a boolean column with missing values (pandas gives object True/False/NaN), which this reader does not support"
            );
        }
        return Ok(CsvColumn::Bool(tokens.iter().map(|t| truthy(t)).collect()));
    }
    Ok(CsvColumn::Str(
        tokens
            .iter()
            .map(|t| {
                if is_na(t) {
                    None
                } else {
                    Some((*t).to_string())
                }
            })
            .collect(),
    ))
}

enum IntParse {
    Ok(i64),
    Overflow,
    Invalid,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

/// `str_to_int64` (tokenizer.c:1838) with no thousands separator.
fn str_to_int64(s: &str) -> IntParse {
    let b = s.as_bytes();
    let mut p = 0;
    while p < b.len() && is_space(b[p]) {
        p += 1;
    }
    let neg = p < b.len() && b[p] == b'-';
    if p < b.len() && (b[p] == b'-' || b[p] == b'+') {
        p += 1;
    }
    if p >= b.len() || !b[p].is_ascii_digit() {
        return IntParse::Invalid;
    }
    let mut n: i64 = 0;
    while p < b.len() && b[p].is_ascii_digit() {
        let d = i64::from(b[p] - b'0');
        let next = if neg {
            n.checked_mul(10).and_then(|x| x.checked_sub(d))
        } else {
            n.checked_mul(10).and_then(|x| x.checked_add(d))
        };
        match next {
            Some(v) => n = v,
            None => return IntParse::Overflow,
        }
        p += 1;
    }
    while p < b.len() && is_space(b[p]) {
        p += 1;
    }
    if p != b.len() {
        IntParse::Invalid
    } else {
        IntParse::Ok(n)
    }
}

/// `_try_double` for one token: `precise_xstrtod`, then the infinity words.
fn to_double(s: &str) -> Option<f64> {
    match precise_xstrtod(s) {
        Some(v) => Some(v),
        None => {
            let l = s.to_ascii_lowercase();
            match l.as_str() {
                "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
                "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
                _ => None,
            }
        }
    }
}

/// Powers of ten 1e0 through 1e308 as C double literals (correctly rounded).
fn pow10(k: usize) -> f64 {
    format!("1e{k}")
        .parse::<f64>()
        .expect("power of ten literal")
}

/// pandas' `precise_xstrtod` (tokenizer.c:1561), the default float converter
/// of `read_csv`: up to 17 significant digits accumulated in a double, then
/// one multiply or divide by a power of ten. Returns `None` where pandas
/// reports an error or leftover characters.
pub fn precise_xstrtod(s: &str) -> Option<f64> {
    const MAX_DIGITS: i32 = 17;
    let b = s.as_bytes();
    let at = |p: usize| b.get(p).copied().unwrap_or(0);
    let mut p = 0usize;
    while is_space(at(p)) {
        p += 1;
    }
    let mut negative = false;
    match at(p) {
        b'-' => {
            negative = true;
            p += 1;
        }
        b'+' => p += 1,
        _ => {}
    }
    let mut number = 0.0f64;
    let mut exponent: i32 = 0;
    let mut num_digits: i32 = 0;
    let mut num_decimals: i32 = 0;
    while at(p).is_ascii_digit() {
        if num_digits < MAX_DIGITS {
            number = number * 10.0 + f64::from(at(p) - b'0');
            num_digits += 1;
        } else {
            exponent += 1;
        }
        p += 1;
    }
    if at(p) == b'.' {
        p += 1;
        while num_digits < MAX_DIGITS && at(p).is_ascii_digit() {
            number = number * 10.0 + f64::from(at(p) - b'0');
            p += 1;
            num_digits += 1;
            num_decimals += 1;
        }
        if num_digits >= MAX_DIGITS {
            while at(p).is_ascii_digit() {
                p += 1;
            }
        }
        exponent -= num_decimals;
    }
    if num_digits == 0 {
        return None;
    }
    if negative {
        number = -number;
    }
    if at(p) == b'E' || at(p) == b'e' {
        let mut neg_exp = false;
        p += 1;
        match at(p) {
            b'-' => {
                neg_exp = true;
                p += 1;
            }
            b'+' => p += 1,
            _ => {}
        }
        let mut n_exp_digits = 0;
        let mut n: i32 = 0;
        while n_exp_digits < MAX_DIGITS && at(p).is_ascii_digit() {
            n = n.wrapping_mul(10).wrapping_add(i32::from(at(p) - b'0'));
            n_exp_digits += 1;
            p += 1;
        }
        exponent = if neg_exp { exponent - n } else { exponent + n };
        if n_exp_digits == 0 {
            p -= 1;
        }
    }
    if exponent > 308 {
        return None; // ERANGE
    } else if exponent > 0 {
        number *= pow10(exponent as usize);
    } else if exponent < -308 {
        if exponent < -616 {
            number = 0.0;
        } else {
            number /= pow10((-308 - exponent) as usize);
            number /= pow10(308);
        }
    } else {
        number /= pow10((-exponent) as usize);
    }
    if number.is_infinite() {
        return None; // ERANGE
    }
    while is_space(at(p)) {
        p += 1;
    }
    if p != b.len() { None } else { Some(number) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precise_xstrtod_matches_pandas_not_correct_rounding() {
        // pandas 2.3.2 parses these (from stop_frequency_coefficients_*.csv) to
        // the shorter neighbour, not the correctly rounded double.
        assert_eq!(precise_xstrtod("-3.3789999999999996"), Some(-3.379));
        assert_eq!(precise_xstrtod("1.4969999999999999"), Some(1.497));
        assert_ne!("-3.3789999999999996".parse::<f64>().unwrap(), -3.379);
        assert_eq!(precise_xstrtod("20.3"), Some(20.3));
        assert_eq!(precise_xstrtod(" 1.5 "), Some(1.5));
        assert_eq!(precise_xstrtod("1e5"), Some(100000.0));
        assert_eq!(precise_xstrtod("1e"), None); // leftover 'e'
        assert_eq!(precise_xstrtod("abc"), None);
        assert_eq!(precise_xstrtod("."), None);
    }

    #[test]
    fn comments_blank_lines_quotes_and_padding() {
        let text = "# leading comment\na,b,c\n1,x,\"q,#\"\n\n   \n2,y # trailing\n3\n";
        let f = read_str(text, CsvOptions::default()).unwrap();
        assert_eq!(f.names, ["a", "b", "c"]);
        assert_eq!(f.columns[0], CsvColumn::Int(vec![1, 2, 3]));
        assert_eq!(
            f.columns[1],
            CsvColumn::Str(vec![Some("x".into()), Some("y ".into()), None])
        );
        assert_eq!(
            f.columns[2],
            CsvColumn::Str(vec![Some("q,#".into()), None, None])
        );
    }

    #[test]
    fn whitespace_then_comment_is_a_row() {
        // WHITESPACE_LINE backtracks when it meets a non-blank character.
        let f = read_str("a,b\n  # note\n1,2\n", CsvOptions::default()).unwrap();
        assert_eq!(
            f.columns[0],
            CsvColumn::Str(vec![Some("  ".into()), Some("1".into())])
        );
        match &f.columns[1] {
            CsvColumn::Float(v) => assert!(v[0].is_nan() && v[1] == 2.0),
            other => panic!("expected float64, got {other:?}"),
        }
    }

    #[test]
    fn type_inference() {
        let f = read_str(
            "i,f,n,b,s,e\n1,1.5,1,True,a,\n2,2,,false,None,\n",
            CsvOptions::default(),
        )
        .unwrap();
        assert_eq!(f.columns[0].dtype_name(), "int64");
        assert_eq!(f.columns[1].dtype_name(), "float64");
        assert_eq!(f.columns[2].dtype_name(), "float64"); // int with NA upcasts
        assert_eq!(f.columns[3].dtype_name(), "bool");
        assert_eq!(f.columns[4], CsvColumn::Str(vec![Some("a".into()), None]));
        assert_eq!(f.columns[5].dtype_name(), "float64"); // all NA
        let g = read_str(
            "s\nNone\n",
            CsvOptions {
                na_values: &ASSIGNMENT_NA,
            },
        )
        .unwrap();
        assert_eq!(g.columns[0], CsvColumn::Str(vec![Some("None".into())]));
    }

    #[test]
    fn header_mangling() {
        assert_eq!(
            header_names(&["a".into(), "a".into(), "".into(), "a.1".into()]),
            ["a", "a.2", "Unnamed: 2", "a.1"]
        );
    }

    #[test]
    fn too_many_fields_is_an_error() {
        assert!(read_str("a,b\n1,2\n1,2,3\n", CsvOptions::default()).is_err());
    }
}

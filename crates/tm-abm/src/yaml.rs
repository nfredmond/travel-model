//! YAML read the way ActivitySim reads it: PyYAML's `SafeLoader`.
//!
//! ActivitySim loads every settings file with `yaml.load(f, Loader=yaml.SafeLoader)`
//! (`core/configuration/filesystem.py:747-748`). PyYAML follows YAML 1.1, so a
//! plain scalar such as `yes`, `off`, `010`, or `1:30` means something other
//! than it does under YAML 1.2. The `saphyr-parser` crate supplies the syntax
//! (events, styles, anchors); the typing of plain scalars here is PyYAML's own
//! implicit resolver (`yaml/resolver.py`, PyYAML 6.0.3) and its constructors
//! (`yaml/constructor.py`, `SafeConstructor`), rule for rule.
//!
//! Supported: block and flow collections, all scalar styles, anchors and
//! aliases, merge keys (`<<`), and the explicit core tags (`!!str`, `!!int`,
//! `!!float`, `!!bool`, `!!null`, `!!seq`, `!!map`) and `!`. A timestamp, a
//! binary, a set, or any other tag is refused with an error rather than read
//! as something else; none appears in the bundled pack.

use saphyr_parser::{Event, Parser, ScalarStyle, Span, Tag};

use crate::error::{Error, Result, bail};

/// A YAML value with Python's types: `None`, `bool`, `int`, `float`, `str`,
/// `list`, `dict`.
#[derive(Clone, Debug)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<Value>),
    Map(Mapping),
}

/// A Python `dict` built from a YAML mapping: keys in first-insertion order,
/// a repeated key keeps its first position and takes its last value.
#[derive(Clone, Debug, Default)]
pub struct Mapping {
    entries: Vec<(Value, Value)>,
}

impl Mapping {
    pub fn new() -> Mapping {
        Mapping::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|(k, _)| k)
    }

    /// Insert as Python's `dict.__setitem__` does: an equal key (by Python's
    /// rules, so `1`, `1.0`, and `True` are the same key) keeps its position
    /// and gets the new value.
    pub fn insert(&mut self, key: Value, value: Value) {
        match self.entries.iter_mut().find(|(k, _)| py_key_eq(k, &key)) {
            Some(slot) => slot.1 = value,
            None => self.entries.push((key, value)),
        }
    }

    /// Look up a value by any key.
    pub fn get_key(&self, key: &Value) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(k, _)| py_key_eq(k, key))
            .map(|(_, v)| v)
    }

    /// Look up a value by a string key.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(k, _)| matches!(k, Value::Str(s) if s == key))
            .map(|(_, v)| v)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Remove a string key, keeping the order of the rest.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let i = self
            .entries
            .iter()
            .position(|(k, _)| matches!(k, Value::Str(s) if s == key))?;
        Some(self.entries.remove(i).1)
    }
}

/// Python equality for hashable keys: numbers compare by value across `bool`,
/// `int`, and `float`.
fn py_key_eq(a: &Value, b: &Value) -> bool {
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Null, Value::Null) => true,
        (Value::Str(x), Value::Str(y)) => x == y,
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
    }
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// An `int` or `float` as `f64` (a Python number used as a float).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_seq(&self) -> Option<&[Value]> {
        match self {
            Value::Seq(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&Mapping> {
        match self {
            Value::Map(m) => Some(m),
            _ => None,
        }
    }

    /// Look up a string key if this is a mapping.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_map().and_then(|m| m.get(key))
    }

    /// Python's type name, for messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "NoneType",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "str",
            Value::Seq(_) => "list",
            Value::Map(_) => "dict",
        }
    }

    /// Strict equality: same type at every node, floats bit for bit (any NaN
    /// equals any NaN), mappings in the same order.
    pub fn same_as(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => {
                a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
            }
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Seq(a), Value::Seq(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.same_as(y))
            }
            (Value::Map(a), Value::Map(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|((ka, va), (kb, vb))| ka.same_as(kb) && va.same_as(vb))
            }
            _ => false,
        }
    }
}

/// Parse one YAML document as `yaml.load(text, Loader=yaml.SafeLoader)`
/// would. An empty document is `Value::Null`.
pub fn load(text: &str) -> Result<Value> {
    let (text, inserted) = split_anchor_names(text)?;
    let mut composer = Composer {
        parser: Parser::new_from_str(&text),
        anchors: Vec::new(),
        inserted,
    };
    composer.document()
}

/// Make anchor and alias names end where PyYAML ends them.
///
/// YAML 1.2 lets an anchor name run to the next space or flow indicator, so
/// `*ptype_full: PTYPE_FULL` (constants.yaml) is the alias "ptype_full:" to
/// a 1.2 parser. PyYAML 1.1 names are `[-_A-Za-z0-9]+`, and the name may be
/// followed by a space, a line break, or one of `?:,]}%@` and a backquote
/// (`yaml/scanner.py`, `scan_anchor`). This inserts a space after a name
/// that one of `?:%@` or a backquote follows directly. It returns the new
/// text and the character positions of the inserted spaces; [`Composer`]
/// checks that no scalar contains one, so a `*` or `&` that was really
/// scalar content is reported as an error, never silently altered.
fn split_anchor_names(text: &str) -> Result<(String, Vec<usize>)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut inserted = Vec::new();
    let mut out_len = 0usize; // in chars
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let token_start =
            i == 0 || matches!(chars[i - 1], ' ' | '\t' | '\n' | '\r' | '[' | '{' | ',');
        if (c == '&' || c == '*') && token_start {
            let mut j = i + 1;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '-' || chars[j] == '_')
            {
                j += 1;
            }
            let next = chars.get(j).copied();
            let ends_ok = matches!(
                next,
                None | Some(
                    ' ' | '\t'
                        | '\r'
                        | '\n'
                        | '\u{85}'
                        | '\u{2028}'
                        | '\u{2029}'
                        | '?'
                        | ':'
                        | ','
                        | ']'
                        | '}'
                        | '%'
                        | '@'
                        | '`'
                )
            );
            if j > i + 1 && ends_ok {
                for &ch in &chars[i..j] {
                    out.push(ch);
                }
                out_len += j - i;
                if matches!(next, Some('?' | ':' | '%' | '@' | '`')) {
                    inserted.push(out_len);
                    out.push(' ');
                    out_len += 1;
                }
                i = j;
                continue;
            }
        }
        out.push(c);
        out_len += 1;
        i += 1;
    }
    Ok((out, inserted))
}

/// Read and parse a YAML file.
pub fn load_file(path: &std::path::Path) -> Result<Value> {
    let text = crate::error::read_text(path)?;
    load(&text).map_err(|e| e.in_file(path))
}

struct Composer<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    /// Constructed values by anchor id (ids start at 1).
    anchors: Vec<Option<Value>>,
    /// Character positions of spaces added by [`split_anchor_names`].
    inserted: Vec<usize>,
}

impl<'a> Composer<'a> {
    fn next(&mut self) -> Result<(Event<'a>, Span)> {
        match self.parser.next_event() {
            Some(Ok(ev)) => Ok(ev),
            Some(Err(e)) => bail!("YAML syntax error: {e}"),
            None => bail!("unexpected end of YAML input"),
        }
    }

    fn document(&mut self) -> Result<Value> {
        let (ev, _) = self.next()?;
        if !matches!(ev, Event::StreamStart) {
            bail!("YAML stream does not start with a stream start");
        }
        let (ev, _) = self.next()?;
        let value = match ev {
            Event::StreamEnd => return Ok(Value::Null),
            Event::DocumentStart(_) => {
                let (ev, span) = self.next()?;
                if matches!(ev, Event::DocumentEnd) {
                    Value::Null
                } else {
                    let v = self.node(ev, span)?;
                    let (end, _) = self.next()?;
                    if !matches!(end, Event::DocumentEnd) {
                        bail!("expected the end of the YAML document");
                    }
                    v
                }
            }
            other => bail!("unexpected YAML event {other:?}"),
        };
        // yaml.load reads a single document (Composer.get_single_node).
        let (ev, span) = self.next()?;
        if !matches!(ev, Event::StreamEnd) {
            bail!(
                "expected a single YAML document, found another at line {}",
                span.start.line()
            );
        }
        Ok(value)
    }

    fn remember(&mut self, anchor: usize, value: &Value) {
        if anchor == 0 {
            return;
        }
        if self.anchors.len() <= anchor {
            self.anchors.resize(anchor + 1, None);
        }
        self.anchors[anchor] = Some(value.clone());
    }

    fn node(&mut self, ev: Event<'a>, span: Span) -> Result<Value> {
        let line = span.start.line();
        match ev {
            Event::Alias(id) => match self.anchors.get(id).and_then(Option::as_ref) {
                Some(v) => Ok(v.clone()),
                None => bail!("line {line}: alias to an unknown or unfinished anchor"),
            },
            Event::Scalar(text, style, anchor, tag) => {
                let (start, end) = (span.start.index(), span.end.index());
                if self.inserted.iter().any(|&p| p >= start && p < end) {
                    bail!(
                        "line {line}: an '&' or '*' inside this scalar is followed by ':' or another YAML 1.1 name terminator; it cannot be read safely"
                    );
                }
                let v = scalar(&text, style, tag.as_deref())
                    .map_err(|e| e.context(format!("line {line}")))?;
                self.remember(anchor, &v);
                Ok(v)
            }
            Event::SequenceStart(anchor, tag) => {
                check_collection_tag(tag.as_deref(), "seq", line)?;
                let mut items = Vec::new();
                loop {
                    let (ev, span) = self.next()?;
                    if matches!(ev, Event::SequenceEnd) {
                        break;
                    }
                    items.push(self.node(ev, span)?);
                }
                let v = Value::Seq(items);
                self.remember(anchor, &v);
                Ok(v)
            }
            Event::MappingStart(anchor, tag) => {
                check_collection_tag(tag.as_deref(), "map", line)?;
                // SafeConstructor.flatten_mapping: merged pairs first (later
                // merge sources before earlier ones), then the mapping's own.
                let mut merged: Vec<(Value, Value)> = Vec::new();
                let mut own: Vec<(Value, Value)> = Vec::new();
                loop {
                    let (kev, kspan) = self.next()?;
                    if matches!(kev, Event::MappingEnd) {
                        break;
                    }
                    let is_merge =
                        matches!(&kev, Event::Scalar(t, ScalarStyle::Plain, _, None) if t == "<<");
                    let key = if is_merge {
                        Value::Null
                    } else {
                        self.node(kev, kspan)?
                    };
                    let (vev, vspan) = self.next()?;
                    let value = self.node(vev, vspan)?;
                    if is_merge {
                        match value {
                            Value::Map(m) => merged.extend(m.entries),
                            Value::Seq(items) => {
                                let mut subs = Vec::new();
                                for item in items {
                                    match item {
                                        Value::Map(m) => subs.push(m.entries),
                                        _ => bail!("line {line}: expected a mapping for merging"),
                                    }
                                }
                                for sub in subs.into_iter().rev() {
                                    merged.extend(sub);
                                }
                            }
                            _ => bail!(
                                "line {line}: expected a mapping or list of mappings for merging"
                            ),
                        }
                    } else {
                        if matches!(key, Value::Seq(_) | Value::Map(_)) {
                            bail!("line {}: found unhashable key", kspan.start.line());
                        }
                        own.push((key, value));
                    }
                }
                let mut map = Mapping::new();
                for (k, v) in merged.into_iter().chain(own) {
                    map.insert(k, v);
                }
                let v = Value::Map(map);
                self.remember(anchor, &v);
                Ok(v)
            }
            other => bail!("line {line}: unexpected YAML event {other:?}"),
        }
    }
}

fn core_tag(tag: &Tag) -> Option<&str> {
    if tag.handle == "tag:yaml.org,2002:" {
        Some(tag.suffix.as_str())
    } else {
        None
    }
}

fn check_collection_tag(tag: Option<&Tag>, want: &str, line: usize) -> Result<()> {
    match tag {
        None => Ok(()),
        Some(t) if t.handle == "!" && t.suffix.is_empty() => Ok(()),
        Some(t) if core_tag(t) == Some(want) => Ok(()),
        Some(t) => bail!("line {line}: tag {t} is not supported by SafeLoader here"),
    }
}

fn scalar(text: &str, style: ScalarStyle, tag: Option<&Tag>) -> Result<Value> {
    let kind = match tag {
        None if style == ScalarStyle::Plain => resolve_plain(text),
        None => "str",
        Some(t) if t.handle == "!" && t.suffix.is_empty() => "str",
        Some(t) => match core_tag(t) {
            Some(s @ ("str" | "int" | "float" | "bool" | "null")) => s,
            _ => bail!("tag {t} is not supported by SafeLoader here"),
        },
    };
    construct(kind, text)
}

/// The tag PyYAML's resolver gives a plain scalar (`Resolver.resolve`): the
/// implicit resolvers registered for its first character, tried in
/// registration order (bool, float, int, merge, null, timestamp, value).
fn resolve_plain(text: &str) -> &'static str {
    let Some(first) = text.chars().next() else {
        return "null"; // the '' resolver list holds only null
    };
    let candidates: &[&str] = match first {
        'y' | 'Y' | 't' | 'T' | 'f' | 'F' | 'o' | 'O' => &["bool"],
        'n' | 'N' => &["bool", "null"],
        '-' | '+' => &["float", "int"],
        '0'..='9' => &["float", "int", "timestamp"],
        '.' => &["float"],
        '<' => &["merge"],
        '~' => &["null"],
        '=' => &["value"],
        _ => &[],
    };
    for &c in candidates {
        let hit = match c {
            "bool" => is_bool(text),
            "float" => is_float(text),
            "int" => is_int(text),
            "merge" => text == "<<",
            "null" => is_null(text),
            "timestamp" => is_timestamp(text),
            "value" => text == "=",
            _ => false,
        };
        if hit {
            return c;
        }
    }
    "str"
}

fn is_bool(s: &str) -> bool {
    matches!(
        s,
        "yes"
            | "Yes"
            | "YES"
            | "no"
            | "No"
            | "NO"
            | "true"
            | "True"
            | "TRUE"
            | "false"
            | "False"
            | "FALSE"
            | "on"
            | "On"
            | "ON"
            | "off"
            | "Off"
            | "OFF"
    )
}

fn is_null(s: &str) -> bool {
    matches!(s, "~" | "null" | "Null" | "NULL" | "")
}

/// A tiny cursor for the hand-written regular expressions below.
struct Cur<'s> {
    b: &'s [u8],
    i: usize,
}

impl Cur<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn eat_if(&mut self, f: impl Fn(u8) -> bool) -> bool {
        match self.peek() {
            Some(c) if f(c) => {
                self.i += 1;
                true
            }
            _ => false,
        }
    }
    /// Zero or more.
    fn many(&mut self, f: impl Fn(u8) -> bool) -> usize {
        let start = self.i;
        while self.eat_if(&f) {}
        self.i - start
    }
    fn sign(&mut self) {
        let _ = self.eat(b'-') || self.eat(b'+');
    }
    fn done(&self) -> bool {
        self.i == self.b.len()
    }
    fn at(s: &str) -> Cur<'_> {
        Cur {
            b: s.as_bytes(),
            i: 0,
        }
    }
}

fn digit(c: u8) -> bool {
    c.is_ascii_digit()
}
fn digit_(c: u8) -> bool {
    c.is_ascii_digit() || c == b'_'
}

/// `(?::[0-5]?[0-9])+`, at least once.
fn sexagesimal_tail(c: &mut Cur<'_>) -> bool {
    let mut n = 0;
    loop {
        let save = c.i;
        if !c.eat(b':') {
            break;
        }
        // [0-5]?[0-9]: one digit, or two digits where the first is 0-5.
        match (c.peek(), c.b.get(c.i + 1).copied()) {
            (Some(a), Some(b)) if (b'0'..=b'5').contains(&a) && digit(b) => c.i += 2,
            (Some(a), _) if digit(a) => c.i += 1,
            _ => {
                c.i = save;
                break;
            }
        }
        n += 1;
    }
    n > 0
}

/// `[eE][-+][0-9]+`, optional. Returns false if it starts but does not finish.
fn exponent(c: &mut Cur<'_>) -> bool {
    let save = c.i;
    if (c.eat(b'e') || c.eat(b'E')) && (!(c.eat(b'-') || c.eat(b'+')) || c.many(digit) == 0) {
        c.i = save;
        return false;
    }
    true
}

/// PyYAML's float pattern:
/// `[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?`
/// `|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?`
/// `|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*`
/// `|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN)`.
fn is_float(s: &str) -> bool {
    // alternative 1
    let mut c = Cur::at(s);
    c.sign();
    if c.eat_if(digit) {
        c.many(digit_);
        if c.eat(b'.') {
            c.many(digit_);
            if exponent(&mut c) && c.done() {
                return true;
            }
        }
    }
    // alternative 2
    let mut c = Cur::at(s);
    if c.eat(b'.') && c.eat_if(digit) {
        c.many(digit_);
        if exponent(&mut c) && c.done() {
            return true;
        }
    }
    // alternative 3
    let mut c = Cur::at(s);
    c.sign();
    if c.eat_if(digit) {
        c.many(digit_);
        if sexagesimal_tail(&mut c) && c.eat(b'.') {
            c.many(digit_);
            if c.done() {
                return true;
            }
        }
    }
    // alternatives 4 and 5
    let rest = s.strip_prefix(['-', '+']).unwrap_or(s);
    matches!(rest, ".inf" | ".Inf" | ".INF") || matches!(s, ".nan" | ".NaN" | ".NAN")
}

/// PyYAML's int pattern:
/// `[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+`
/// `|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+`.
fn is_int(s: &str) -> bool {
    let body = s.strip_prefix(['-', '+']).unwrap_or(s);
    let all = |t: &str, f: fn(u8) -> bool| !t.is_empty() && t.bytes().all(f);
    let binary = body
        .strip_prefix("0b")
        .is_some_and(|t| all(t, |c| c == b'0' || c == b'1' || c == b'_'));
    let octal = body
        .strip_prefix('0')
        .is_some_and(|t| all(t, |c| (b'0'..=b'7').contains(&c) || c == b'_'));
    let decimal = body == "0"
        || body
            .strip_prefix(|c: char| ('1'..='9').contains(&c))
            .is_some_and(|t| t.bytes().all(digit_));
    let hex = body
        .strip_prefix("0x")
        .is_some_and(|t| all(t, |c| c.is_ascii_hexdigit() || c == b'_'));
    if binary || octal || decimal || hex {
        return true;
    }
    let mut c = Cur::at(body);
    if c.eat_if(|x| (b'1'..=b'9').contains(&x)) {
        c.many(digit_);
        if sexagesimal_tail(&mut c) && c.done() {
            return true;
        }
    }
    false
}

/// PyYAML's timestamp pattern (only to refuse timestamps rather than misread them).
fn is_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    let d = |i: usize| b.get(i).is_some_and(|c| c.is_ascii_digit());
    // [0-9]{4}-[0-9]{2}-[0-9]{2}
    if b.len() == 10
        && (0..4).all(d)
        && b[4] == b'-'
        && d(5)
        && d(6)
        && b[7] == b'-'
        && d(8)
        && d(9)
    {
        return true;
    }
    // The long form needs a date, a time separator, and h:mm:ss; a looser
    // check is enough to refuse it.
    b.len() > 10
        && (0..4).all(d)
        && b[4] == b'-'
        && s.contains(':')
        && s[5..]
            .bytes()
            .any(|c| matches!(c, b'T' | b't' | b' ' | b'\t'))
}

/// SafeConstructor for a resolved tag.
fn construct(kind: &str, text: &str) -> Result<Value> {
    Ok(match kind {
        "null" => Value::Null,
        "bool" => match text.to_ascii_lowercase().as_str() {
            "yes" | "true" | "on" => Value::Bool(true),
            "no" | "false" | "off" => Value::Bool(false),
            _ => bail!("'{text}' is not a YAML 1.1 boolean"),
        },
        "int" => Value::Int(construct_int(text)?),
        "float" => Value::Float(construct_float(text)?),
        "str" => Value::Str(text.to_string()),
        "merge" => bail!("a merge key '<<' cannot be used as a value"),
        "timestamp" => bail!("'{text}' is a YAML timestamp, which this loader does not construct"),
        "value" => bail!("'=' (tag:yaml.org,2002:value) has no SafeLoader constructor"),
        other => bail!("unsupported tag {other}"),
    })
}

/// `SafeConstructor.construct_yaml_int`.
fn construct_int(text: &str) -> Result<i64> {
    let v: String = text.chars().filter(|&c| c != '_').collect();
    let (sign, body) = match v.as_bytes().first() {
        Some(b'-') => (-1i128, &v[1..]),
        Some(b'+') => (1, &v[1..]),
        _ => (1, &v[..]),
    };
    let parse = |digits: &str, radix: u32| -> Result<i128> {
        i128::from_str_radix(digits, radix)
            .map_err(|e| Error::new(format!("bad YAML int '{text}': {e}")))
    };
    let magnitude: i128 = if body == "0" {
        0
    } else if let Some(t) = body.strip_prefix("0b") {
        parse(t, 2)?
    } else if let Some(t) = body.strip_prefix("0x") {
        parse(t, 16)?
    } else if body.starts_with('0') {
        parse(body, 8)?
    } else if body.contains(':') {
        let mut value = 0i128;
        let mut base = 1i128;
        for part in body.split(':').rev() {
            value += parse(part, 10)? * base;
            base *= 60;
        }
        value
    } else {
        parse(body, 10)?
    };
    i64::try_from(sign * magnitude)
        .map_err(|_| Error::new(format!("YAML int '{text}' does not fit in 64 bits")))
}

/// `SafeConstructor.construct_yaml_float`.
fn construct_float(text: &str) -> Result<f64> {
    let v: String = text
        .chars()
        .filter(|&c| c != '_')
        .collect::<String>()
        .to_ascii_lowercase();
    let (sign, body) = match v.as_bytes().first() {
        Some(b'-') => (-1.0f64, &v[1..]),
        Some(b'+') => (1.0, &v[1..]),
        _ => (1.0, &v[..]),
    };
    let parse = |t: &str| -> Result<f64> {
        python_float(t).ok_or_else(|| Error::new(format!("bad YAML float '{text}'")))
    };
    Ok(if body == ".inf" {
        sign * f64::INFINITY
    } else if body == ".nan" {
        f64::NAN
    } else if body.contains(':') {
        let mut value = 0.0f64;
        let mut base = 1i64;
        for part in body.split(':').rev() {
            value += parse(part)? * base as f64;
            base *= 60;
        }
        sign * value
    } else {
        sign * parse(body)?
    })
}

/// Python's `float(str)` for the decimal forms PyYAML passes it (digits, one
/// optional '.', optional exponent). Rust's parser is correctly rounded, as
/// Python's is; this normalizes the forms Rust might not accept ("1.", ".5").
pub(crate) fn python_float(t: &str) -> Option<f64> {
    let (mant, exp) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let (int_part, frac_part) = match mant.find('.') {
        Some(i) => (&mant[..i], &mant[i + 1..]),
        None => (mant, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.bytes().all(|c| c.is_ascii_digit())
        || !frac_part.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let mut s = String::with_capacity(t.len() + 3);
    s.push_str(if int_part.is_empty() { "0" } else { int_part });
    s.push('.');
    s.push_str(if frac_part.is_empty() { "0" } else { frac_part });
    if let Some(e) = exp {
        let digits = e.strip_prefix(['-', '+']).unwrap_or(e);
        if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.push('e');
        s.push_str(e);
    }
    s.parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Value {
        load(&format!("x: {text}\n"))
            .unwrap()
            .get("x")
            .unwrap()
            .clone()
    }

    #[test]
    fn yaml_1_1_scalars_resolve_as_pyyaml_does() {
        assert!(matches!(one("yes"), Value::Bool(true)));
        assert!(matches!(one("Off"), Value::Bool(false)));
        assert!(matches!(one("N"), Value::Str(s) if s == "N")); // PyYAML has no y/n booleans
        assert!(matches!(one("y"), Value::Str(_)));
        assert!(matches!(one("010"), Value::Int(8)));
        assert!(matches!(one("08"), Value::Str(_)));
        assert!(matches!(one("0x1F"), Value::Int(31)));
        assert!(matches!(one("0b101"), Value::Int(5)));
        assert!(matches!(one("1_000"), Value::Int(1000)));
        assert!(matches!(one("1:30"), Value::Int(90)));
        assert!(matches!(one("-1:30"), Value::Int(-90)));
        assert!(matches!(one("1e3"), Value::Str(_))); // no dot, so a string in YAML 1.1
        assert!(matches!(one("1.0e3"), Value::Str(_))); // exponent needs a sign
        assert!(matches!(one("1.0e+3"), Value::Float(f) if f == 1000.0));
        assert!(matches!(one("1."), Value::Float(f) if f == 1.0));
        assert!(matches!(one(".5"), Value::Float(f) if f == 0.5));
        assert!(matches!(one("1:30.5"), Value::Float(f) if f == 90.5));
        assert!(matches!(one("-.inf"), Value::Float(f) if f == f64::NEG_INFINITY));
        assert!(matches!(one(".NaN"), Value::Float(f) if f.is_nan()));
        assert!(matches!(one("0o7"), Value::Str(_)));
        assert!(matches!(one("~"), Value::Null));
        assert!(matches!(one(""), Value::Null));
        assert!(matches!(one("'yes'"), Value::Str(s) if s == "yes"));
        assert!(matches!(one("\"1\""), Value::Str(s) if s == "1"));
        assert!(matches!(one("!!str 1"), Value::Str(s) if s == "1"));
        assert!(matches!(one("!!float 1"), Value::Float(f) if f == 1.0));
        assert!(load("x: 2001-01-01\n").is_err());
    }

    #[test]
    fn anchors_aliases_and_merge_keys() {
        let v = load("a: &one 1\nb:\n  *one: first\nbase: &base {k: 1, j: 2}\nderived:\n  <<: *base\n  k: 3\n").unwrap();
        let b = v.get("b").unwrap().as_map().unwrap();
        assert!(matches!(b.get_key(&Value::Int(1)), Some(Value::Str(s)) if s == "first"));
        let d = v.get("derived").unwrap().as_map().unwrap();
        let keys: Vec<_> = d.keys().map(|k| k.as_str().unwrap().to_string()).collect();
        assert_eq!(keys, ["k", "j"]);
        assert!(matches!(d.get("k"), Some(Value::Int(3))));
    }

    #[test]
    fn alias_names_end_where_pyyaml_ends_them() {
        // constants.yaml: an alias used as a key, directly followed by ':'.
        let v =
            load("PTYPE_FULL: &ptype_full 1\nPTYPE_NAME:\n  *ptype_full: PTYPE_FULL\n").unwrap();
        let m = v.get("PTYPE_NAME").unwrap().as_map().unwrap();
        assert!(matches!(m.get_key(&Value::Int(1)), Some(Value::Str(s)) if s == "PTYPE_FULL"));
        // A '*' inside a scalar is content and is never altered.
        assert!(
            matches!(load("x: 'a *b c'\n").unwrap().get("x"), Some(Value::Str(s)) if s == "a *b c")
        );
        assert!(load("x: 'a *b: c'\n").is_err());
    }

    #[test]
    fn duplicate_keys_keep_first_position_and_last_value() {
        let v = load("a: 1\nb: 2\na: 3\n").unwrap();
        let m = v.as_map().unwrap();
        let keys: Vec<_> = m.keys().map(|k| k.as_str().unwrap()).collect();
        assert_eq!(keys, ["a", "b"]);
        assert!(matches!(m.get("a"), Some(Value::Int(3))));
        // Python treats 1, 1.0, and True as one key.
        let v = load("1: a\ntrue: b\n").unwrap();
        assert_eq!(v.as_map().unwrap().len(), 1);
    }

    #[test]
    fn empty_and_multi_documents() {
        assert!(load("").unwrap().is_null());
        assert!(load("# only a comment\n").unwrap().is_null());
        assert!(load("a: 1\n---\nb: 2\n").is_err());
    }
}

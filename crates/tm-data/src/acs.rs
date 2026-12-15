//! ACS 5-year estimates at block-group level, by two interchangeable paths:
//!
//! - **Summary file (default, no key).** The table-based summary file has one
//!   pipe-delimited national file per table, 45 to 200 MB each, with rows
//!   sorted by `GEO_ID` in byte order. When the server supports ranges, the
//!   rows for a county are found by binary search with small range requests
//!   and saved as an extract. A binary search cannot see disorder in parts of
//!   the file it never reads, so the extract is trusted only if (a) every
//!   probe and every scanned row is in order, (b) the server honored every
//!   range and the file did not change, and (c) the block-group GEOIDs found
//!   equal the TIGER/Line block groups for the same year. Otherwise the full
//!   national file is downloaded.
//! - **Census Data API (needs a key).** Returns only the rows asked for.
//!
//! Both paths return estimates and margins of error as published, with the
//! column labels from the Census Bureau's table shells file.
//!
//! [`DataSession::acs_tables`] returns county and block-group rows;
//! [`DataSession::acs_tract_tables`] returns county and tract rows, for
//! tables the Census Bureau does not publish at block group (B08202 in the
//! 2021 to 2024 releases). Tract extracts are checked against the TIGER/Line
//! tracts for the same year, the way block-group extracts are.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader};

use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};
use crate::fetch::{Expect, Fetcher};
use crate::provenance::{
    CENSUS_API_NOTICE, CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta, ExtractSource,
};
use crate::region::{CountyFips, Region, StateFips};
use crate::session::{DataSession, FileSpec};
use crate::tiger::TigerLayer;
use crate::vintage::{Vintage, VintageChoice, YearChoice};

const SF_ROOT: &str = "https://www2.census.gov/programs-surveys/acs/summary_file/";
const API_ROOT: &str = "https://api.census.gov/data/";

/// The six tables the travel model's population synthesis uses.
pub const MODEL_TABLES: [&str; 6] = ["B11016", "B19001", "B08202", "B25044", "B01001", "B11001"];

/// Which path to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AcsSource {
    /// Table-based summary file from www2.census.gov. No key.
    #[default]
    SummaryFile,
    /// Census Data API. Needs a key.
    CensusApi,
}

/// Options for an ACS request.
#[derive(Clone, Copy, Debug)]
pub struct AcsOptions {
    pub year: YearChoice,
    pub source: AcsSource,
    /// Try byte-range extraction before downloading whole national files.
    pub range_requests: bool,
}

impl Default for AcsOptions {
    fn default() -> Self {
        Self {
            year: YearChoice::Latest,
            source: AcsSource::SummaryFile,
            range_requests: true,
        }
    }
}

/// A published cell value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcsValue {
    /// A whole number as published, including the Census Bureau's negative
    /// annotation codes (for example -666666666) where they appear.
    Int(i64),
    /// An empty cell or JSON null.
    Missing,
    /// Anything else, kept as published (for example a decimal).
    Text(String),
}

impl AcsValue {
    pub fn parse(s: &str) -> Self {
        let t = s.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("null") {
            AcsValue::Missing
        } else if let Ok(v) = t.parse::<i64>() {
            AcsValue::Int(v)
        } else {
            AcsValue::Text(t.to_string())
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            AcsValue::Int(v) => Some(*v),
            _ => None,
        }
    }
}

/// One table column, with the label from the table shells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcsColumn {
    /// For example `B11001_001`.
    pub id: String,
    /// For example `Total:`.
    pub label: String,
    pub indent: u8,
}

/// Geography level of a row, from the summary level in `GEO_ID`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcsLevel {
    State,
    County,
    Tract,
    BlockGroup,
    Other,
}

/// The small-area level a request returns beside the county rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SmallArea {
    BlockGroup,
    Tract,
}

impl SmallArea {
    /// GEO_ID prefix of the summary level (150 or 140).
    fn sumlev_prefix(self) -> &'static str {
        match self {
            SmallArea::BlockGroup => "1500000US",
            SmallArea::Tract => "1400000US",
        }
    }
    fn level(self) -> AcsLevel {
        match self {
            SmallArea::BlockGroup => AcsLevel::BlockGroup,
            SmallArea::Tract => AcsLevel::Tract,
        }
    }
    fn tiger(self) -> TigerLayer {
        match self {
            SmallArea::BlockGroup => TigerLayer::BlockGroup,
            SmallArea::Tract => TigerLayer::Tract,
        }
    }
    /// Plural noun for messages.
    fn plural(self) -> &'static str {
        match self {
            SmallArea::BlockGroup => "block groups",
            SmallArea::Tract => "tracts",
        }
    }
    fn singular(self) -> &'static str {
        match self {
            SmallArea::BlockGroup => "block-group",
            SmallArea::Tract => "tract",
        }
    }
    /// Suffix for extract file names and dataset IDs. Block groups keep the
    /// names used before tracts were added, so existing caches stay valid.
    fn tag(self) -> &'static str {
        match self {
            SmallArea::BlockGroup => "",
            SmallArea::Tract => "-tracts",
        }
    }
}

/// One geography's estimates and margins of error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcsRow {
    /// Full Census GEO_ID, for example `1500000US500070001001`.
    pub geo_id: String,
    pub estimates: Vec<AcsValue>,
    pub moes: Vec<AcsValue>,
}

impl AcsRow {
    /// The GEOID after `US`, for example `500070001001`.
    pub fn geoid(&self) -> &str {
        self.geo_id
            .split_once("US")
            .map(|(_, g)| g)
            .unwrap_or(&self.geo_id)
    }

    pub fn level(&self) -> AcsLevel {
        match self.geo_id.get(..3) {
            Some("040") => AcsLevel::State,
            Some("050") => AcsLevel::County,
            Some("140") => AcsLevel::Tract,
            Some("150") => AcsLevel::BlockGroup,
            _ => AcsLevel::Other,
        }
    }
}

/// One ACS table for a set of geographies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcsTable {
    pub table_id: String,
    pub title: String,
    pub universe: String,
    pub vintage: Vintage,
    pub columns: Vec<AcsColumn>,
    /// Sorted by `geo_id`.
    pub rows: Vec<AcsRow>,
    /// How the rows were obtained, in plain language.
    pub obtained_by: String,
}

impl AcsTable {
    pub fn column(&self, id: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.id == id)
    }

    pub fn row(&self, geo_id: &str) -> Option<&AcsRow> {
        self.rows
            .binary_search_by(|r| r.geo_id.as_str().cmp(geo_id))
            .ok()
            .map(|i| &self.rows[i])
    }

    /// Estimate for a geography and column, for example
    /// `("0500000US50007", "B11001_001")`.
    pub fn estimate(&self, geo_id: &str, column_id: &str) -> Option<&AcsValue> {
        let c = self.column(column_id)?;
        self.row(geo_id).map(|r| &r.estimates[c])
    }

    pub fn rows_at(&self, level: AcsLevel) -> impl Iterator<Item = &AcsRow> {
        self.rows.iter().filter(move |r| r.level() == level)
    }
}

/// Result of an ACS request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcsData {
    pub vintage: Vintage,
    pub source: AcsSource,
    pub tables: Vec<AcsTable>,
}

impl AcsData {
    pub fn table(&self, id: &str) -> Option<&AcsTable> {
        self.tables.iter().find(|t| t.table_id == id)
    }
}

/// Title, universe, and columns of one table from the shells file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellTable {
    pub title: String,
    pub universe: String,
    pub columns: Vec<AcsColumn>,
}

/// Parses `ACS<year>5YR_Table_Shells.txt` (pipe-delimited: Table ID, Line,
/// Indent, Unique ID, Label, Title, Universe, Type) for the wanted tables.
pub fn parse_table_shells(text: &str, wanted: &[&str]) -> Result<BTreeMap<String, ShellTable>> {
    let file = "ACS table shells";
    let mut lines = text.lines();
    let header: Vec<&str> = lines
        .next()
        .ok_or_else(|| DataError::parse(file, "the file is empty"))?
        .split('|')
        .map(str::trim)
        .collect();
    let idx = |n: &str| {
        header
            .iter()
            .position(|h| *h == n)
            .ok_or_else(|| DataError::parse(file, format!("no {n:?} column")))
    };
    let (i_t, i_ind, i_id, i_lab, i_title, i_univ) = (
        idx("Table ID")?,
        idx("Indent")?,
        idx("Unique ID")?,
        idx("Label")?,
        idx("Title")?,
        idx("Universe")?,
    );
    let mut out: BTreeMap<String, ShellTable> = BTreeMap::new();
    for line in lines {
        let f: Vec<&str> = line.split('|').collect();
        let Some(t) = f.get(i_t).map(|s| s.trim()) else {
            continue;
        };
        if !wanted.iter().any(|w| w.eq_ignore_ascii_case(t)) {
            continue;
        }
        let get = |i: usize| f.get(i).map(|s| s.trim()).unwrap_or("");
        let id = get(i_id);
        if id.is_empty() {
            continue;
        }
        let e = out.entry(t.to_string()).or_insert_with(|| ShellTable {
            title: get(i_title).to_string(),
            universe: get(i_univ).to_string(),
            columns: Vec::new(),
        });
        e.columns.push(AcsColumn {
            id: id.to_string(),
            label: get(i_lab).to_string(),
            indent: get(i_ind).parse().unwrap_or(0),
        });
    }
    for w in wanted {
        if !out.contains_key(*w) {
            return Err(DataError::parse(
                file,
                format!("table {w} is not in the shells file"),
            ));
        }
    }
    Ok(out)
}

/// Column positions in a summary-file header for a table's columns:
/// `(estimate index, margin index)` per shell column.
fn sf_columns(
    header: &str,
    table: &str,
    shell: &ShellTable,
) -> std::result::Result<Vec<(usize, usize)>, String> {
    let cols: Vec<&str> = header.trim_end_matches(['\r', '\n']).split('|').collect();
    if cols.first() != Some(&"GEO_ID") {
        return Err("the first column is not GEO_ID".into());
    }
    let mut out = Vec::with_capacity(shell.columns.len());
    for c in &shell.columns {
        let line =
            c.id.strip_prefix(&format!("{table}_"))
                .ok_or_else(|| format!("shell column {} does not belong to {table}", c.id))?;
        let (e, m) = (format!("{table}_E{line}"), format!("{table}_M{line}"));
        let ei = cols
            .iter()
            .position(|h| *h == e)
            .ok_or_else(|| format!("no {e} column"))?;
        let mi = cols
            .iter()
            .position(|h| *h == m)
            .ok_or_else(|| format!("no {m} column"))?;
        out.push((ei, mi));
    }
    if cols.len() != 1 + 2 * shell.columns.len() {
        return Err(format!(
            "the header has {} columns; the shells list {} estimates and margins",
            cols.len(),
            2 * shell.columns.len()
        ));
    }
    Ok(out)
}

/// Reads summary-file rows (a national file or an extract) whose GEO_ID
/// starts with one of `prefixes`.
pub fn parse_summary_file<R: BufRead>(
    mut reader: R,
    file: &str,
    table: &str,
    shell: &ShellTable,
    prefixes: &[String],
) -> Result<Vec<AcsRow>> {
    let mut header = String::new();
    reader
        .read_line(&mut header)
        .map_err(|e| DataError::parse(file, e.to_string()))?;
    let cols = sf_columns(&header, table, shell).map_err(|m| DataError::parse(file, m))?;
    let ncols = 1 + 2 * shell.columns.len();
    let mut rows = Vec::new();
    let mut line = String::new();
    let mut n = 1u64;
    loop {
        line.clear();
        let got = reader
            .read_line(&mut line)
            .map_err(|e| DataError::parse(file, e.to_string()))?;
        if got == 0 {
            break;
        }
        n += 1;
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            continue;
        }
        let geo = l.split('|').next().unwrap_or("");
        if !prefixes.iter().any(|p| geo.starts_with(p.as_str())) {
            continue;
        }
        let f: Vec<&str> = l.split('|').collect();
        if f.len() != ncols {
            return Err(DataError::parse(
                file,
                format!("line {n} has {} fields, expected {ncols}", f.len()),
            ));
        }
        rows.push(AcsRow {
            geo_id: geo.to_string(),
            estimates: cols.iter().map(|&(e, _)| AcsValue::parse(f[e])).collect(),
            moes: cols.iter().map(|&(_, m)| AcsValue::parse(f[m])).collect(),
        });
    }
    rows.sort_by(|a, b| a.geo_id.cmp(&b.geo_id));
    rows.dedup_by(|a, b| a.geo_id == b.geo_id);
    Ok(rows)
}

/// Parses a Census Data API response for `get=group(TABLE)`.
pub fn parse_api_json(
    text: &str,
    file: &str,
    table: &str,
    shell: &ShellTable,
) -> Result<Vec<AcsRow>> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| DataError::parse(file, format!("not JSON: {e}")))?;
    let arr = v
        .as_array()
        .ok_or_else(|| DataError::parse(file, "the response is not a JSON array"))?;
    let cell = |c: &serde_json::Value| -> AcsValue {
        match c {
            serde_json::Value::Null => AcsValue::Missing,
            serde_json::Value::String(s) => AcsValue::parse(s),
            serde_json::Value::Number(n) => AcsValue::parse(&n.to_string()),
            other => AcsValue::Text(other.to_string()),
        }
    };
    let header: Vec<String> = arr
        .first()
        .and_then(|h| h.as_array())
        .ok_or_else(|| DataError::parse(file, "no header row"))?
        .iter()
        .map(|c| c.as_str().unwrap_or("").to_string())
        .collect();
    let pos = |n: &str| {
        header
            .iter()
            .position(|h| h == n)
            .ok_or_else(|| DataError::parse(file, format!("no {n} column")))
    };
    let geo = pos("GEO_ID")?;
    let mut cols = Vec::with_capacity(shell.columns.len());
    for c in &shell.columns {
        cols.push((pos(&format!("{}E", c.id))?, pos(&format!("{}M", c.id))?));
    }
    let _ = table;
    let mut rows = Vec::new();
    for r in &arr[1..] {
        let r = r
            .as_array()
            .ok_or_else(|| DataError::parse(file, "a row is not an array"))?;
        if r.len() != header.len() {
            return Err(DataError::parse(
                file,
                "a row's length differs from the header's",
            ));
        }
        rows.push(AcsRow {
            geo_id: r[geo].as_str().unwrap_or("").to_string(),
            estimates: cols.iter().map(|&(e, _)| cell(&r[e])).collect(),
            moes: cols.iter().map(|&(_, m)| cell(&r[m])).collect(),
        });
    }
    rows.sort_by(|a, b| a.geo_id.cmp(&b.geo_id));
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Byte-range extraction from a sorted, line-oriented file.

/// Why a range extraction stopped. `Fallback` means "use the full file".
#[derive(Debug)]
pub(crate) enum RangeFail {
    Fallback(String),
    Hard(DataError),
}

impl From<DataError> for RangeFail {
    fn from(e: DataError) -> Self {
        match e {
            DataError::Cancelled | DataError::MissingFromCache { .. } => RangeFail::Hard(e),
            other => RangeFail::Fallback(other.to_string()),
        }
    }
}

/// Random access to a remote (or in-memory) file.
pub(crate) trait ByteSource {
    fn len(&self) -> u64;
    /// Bytes `start..start+len`, clamped to the end of the file.
    fn read_at(&mut self, start: u64, len: u64) -> std::result::Result<Vec<u8>, RangeFail>;
}

/// A file read with HTTP range requests. Every response must report the
/// same total size and Last-Modified as the first one.
pub(crate) struct HttpSource<'a> {
    fetcher: &'a mut Fetcher,
    url: String,
    total: u64,
    last_modified: Option<String>,
    pub ranges: Vec<[u64; 2]>,
}

impl<'a> HttpSource<'a> {
    pub(crate) fn open(
        fetcher: &'a mut Fetcher,
        url: &str,
        probe: u64,
    ) -> std::result::Result<(Self, Vec<u8>), RangeFail> {
        let first = fetcher
            .get_range(url, 0, probe - 1)?
            .ok_or_else(|| RangeFail::Fallback("the server ignored the range request".into()))?;
        let src = Self {
            fetcher,
            url: url.to_string(),
            total: first.total_len,
            last_modified: first.last_modified.clone(),
            ranges: vec![[0, first.bytes.len() as u64 - 1]],
        };
        Ok((src, first.bytes))
    }

    pub(crate) fn last_modified(&self) -> Option<String> {
        self.last_modified.clone()
    }
}

impl ByteSource for HttpSource<'_> {
    fn len(&self) -> u64 {
        self.total
    }
    fn read_at(&mut self, start: u64, len: u64) -> std::result::Result<Vec<u8>, RangeFail> {
        if start >= self.total || len == 0 {
            return Ok(Vec::new());
        }
        let end = (start + len).min(self.total) - 1;
        let r = self
            .fetcher
            .get_range(&self.url, start, end)?
            .ok_or_else(|| RangeFail::Fallback("the server ignored a range request".into()))?;
        if r.total_len != self.total || r.last_modified != self.last_modified {
            return Err(RangeFail::Fallback(
                "the file changed on the server while it was being read".into(),
            ));
        }
        self.ranges.push([start, end]);
        Ok(r.bytes)
    }
}

/// An in-memory source, for tests.
#[cfg(test)]
pub(crate) struct MemSource {
    pub data: Vec<u8>,
    pub reads: usize,
}

#[cfg(test)]
impl ByteSource for MemSource {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&mut self, start: u64, len: u64) -> std::result::Result<Vec<u8>, RangeFail> {
        self.reads += 1;
        let s = (start as usize).min(self.data.len());
        let e = ((start + len) as usize).min(self.data.len());
        Ok(self.data[s..e].to_vec())
    }
}

/// Bytes read per probe.
const PROBE: u64 = 16 * 1024;

fn first_field(line: &[u8]) -> &[u8] {
    let end = line
        .iter()
        .position(|&b| b == b'|' || b == b'\n' || b == b'\r')
        .unwrap_or(line.len());
    &line[..end]
}

/// Line starts and keys of the complete lines in `buf` (read at `base`),
/// skipping the first partial line unless `base` is itself a line start.
fn lines_in(buf: &[u8], base: u64, at_line_start: bool) -> Vec<(u64, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = if at_line_start {
        0
    } else {
        match buf.iter().position(|&b| b == b'\n') {
            Some(p) => p + 1,
            None => return out,
        }
    };
    while i < buf.len() {
        let rest = &buf[i..];
        // Only lines whose key is complete within the buffer.
        match rest.iter().position(|&b| b == b'|' || b == b'\n') {
            Some(_) => out.push((base + i as u64, first_field(rest).to_vec())),
            None => break,
        }
        match rest.iter().position(|&b| b == b'\n') {
            Some(p) => i += p + 1,
            None => break,
        }
    }
    out
}

/// The result of a range extraction.
#[derive(Debug, Default)]
pub(crate) struct Extract {
    /// Matching lines, each ending in `\n`, in file order.
    pub lines: Vec<Vec<u8>>,
    pub requests: usize,
}

/// Finds every line whose first field starts with `prefix` in a file sorted
/// by first field (byte order). `header_end` is the offset of the first data
/// line. Stops after `limit` matching lines when a limit is given. Returns
/// `Fallback` if the probes see the file out of order.
pub(crate) fn extract_prefix(
    src: &mut dyn ByteSource,
    header_end: u64,
    prefix: &[u8],
    limit: Option<usize>,
) -> std::result::Result<Extract, RangeFail> {
    let len = src.len();
    let mut ex = Extract::default();
    let mut seen: Vec<(u64, Vec<u8>)> = Vec::new();
    let out_of_order = || RangeFail::Fallback("rows are not in GEO_ID order".into());

    // lo: a line start whose key is below the prefix (or header_end).
    // hi: a position at or before the first line whose key is >= prefix.
    let mut lo = header_end;
    let mut hi = len;
    while hi > lo && hi - lo > PROBE {
        let mid = lo + (hi - lo) / 2;
        let buf = src.read_at(mid, PROBE)?;
        ex.requests += 1;
        let ls = lines_in(&buf, mid, false);
        if ls.is_empty() && mid + (buf.len() as u64) < len {
            return Err(RangeFail::Fallback(
                "a line is longer than the probe size".into(),
            ));
        }
        let mut moved = false;
        for (s, k) in ls {
            seen.push((s, k.clone()));
            if s >= hi {
                break;
            }
            moved = true;
            if k.as_slice() < prefix {
                lo = s;
            } else {
                hi = s;
                break;
            }
        }
        if !moved {
            hi = mid;
        }
    }

    // Scan forward from lo, which is always a line start.
    let mut pos = lo;
    let mut carry: Vec<u8> = Vec::new();
    let mut last_key: Option<Vec<u8>> = None;
    'scan: loop {
        if pos >= len && carry.is_empty() {
            break;
        }
        let chunk = if pos < len {
            let b = src.read_at(pos, 64 * 1024)?;
            ex.requests += 1;
            b
        } else {
            Vec::new()
        };
        let base = pos - carry.len() as u64;
        pos += chunk.len() as u64;
        let mut buf = std::mem::take(&mut carry);
        buf.extend_from_slice(&chunk);
        let eof = pos >= len;
        let mut i = 0;
        while i < buf.len() {
            let rest = &buf[i..];
            let nl = rest.iter().position(|&b| b == b'\n');
            let line_end = match nl {
                Some(p) => p + 1,
                None if eof => rest.len(),
                None => {
                    carry = rest.to_vec();
                    break;
                }
            };
            let line = &rest[..line_end];
            let key = first_field(line).to_vec();
            seen.push((base + i as u64, key.clone()));
            if let Some(prev) = &last_key
                && key < *prev
            {
                return Err(out_of_order());
            }
            last_key = Some(key.clone());
            if key.starts_with(prefix) {
                let mut l = line.to_vec();
                if !l.ends_with(b"\n") {
                    l.push(b'\n');
                }
                ex.lines.push(l);
                if limit.is_some_and(|n| ex.lines.len() >= n) {
                    break 'scan;
                }
            } else if key.as_slice() > prefix {
                break 'scan;
            }
            i += line_end;
        }
        if eof {
            // A final line without a newline was handled above.
            break;
        }
    }

    // Every key seen, in file order, must be non-decreasing.
    seen.sort_by_key(|(s, _)| *s);
    seen.dedup_by_key(|(s, _)| *s);
    if seen.windows(2).any(|w| w[1].1 < w[0].1) {
        return Err(out_of_order());
    }
    Ok(ex)
}

// ---------------------------------------------------------------------------

fn sf_meta(table: &str, v: Vintage, method: &str, extract_scope: Option<&str>) -> DatasetMeta {
    DatasetMeta {
        title: match extract_scope {
            None => format!(
                "ACS {} 5-year summary file, table {table} (national)",
                v.describe()
            ),
            Some(s) => format!(
                "ACS {} 5-year summary file, table {table}, rows for {s}",
                v.describe()
            ),
        },
        publisher: CENSUS_PUBLISHER.into(),
        license: CENSUS_TERMS.into(),
        attribution: format!(
            "Source: U.S. Census Bureau, {} American Community Survey 5-Year Estimates, Table {table}.",
            v.describe()
        ),
        vintage: v.label(),
        vintage_method: method.to_string(),
    }
}

fn national_spec(table: &str, y: u16, v: Vintage, method: &str) -> FileSpec {
    let t = table.to_ascii_lowercase();
    let file_name = format!("acsdt5y{y}-{t}.dat");
    FileSpec {
        dataset_id: format!("acs5-sf-{t}"),
        url: format!("{SF_ROOT}{y}/table-based-SF/data/5YRData/{file_name}"),
        file_name,
        with_key: false,
        expect: Expect::Data,
        label: format!("ACS table {table}, national summary file"),
        meta: sf_meta(table, v, method, None),
        checksum: None,
    }
}

fn extract_spec(
    table: &str,
    y: u16,
    v: Vintage,
    method: &str,
    county: &CountyFips,
    area: SmallArea,
) -> FileSpec {
    let t = table.to_ascii_lowercase();
    let tag = area.tag();
    FileSpec {
        dataset_id: format!("acs5-sf-{t}-extract{tag}"),
        file_name: format!("acsdt5y{y}-{t}-{}{tag}.dat", county.geoid()),
        url: format!("{SF_ROOT}{y}/table-based-SF/data/5YRData/acsdt5y{y}-{t}.dat"),
        with_key: false,
        expect: Expect::Data,
        label: format!(
            "ACS table {table}, {} rows for county {}",
            area.singular(),
            county.geoid()
        ),
        meta: sf_meta(
            table,
            v,
            method,
            Some(&format!(
                "county {} and its {}",
                county.geoid(),
                area.plural()
            )),
        ),
        checksum: None,
    }
}

/// Checks a range extract before it is trusted: it must hold small-area
/// rows, and their GEOIDs must equal an independent list. Returns the count.
/// `noun` names the small areas in messages ("block groups" or "tracts").
pub(crate) fn check_extract(
    bytes: &[u8],
    bg_prefix: &str,
    expected: &BTreeSet<String>,
    noun: &str,
) -> std::result::Result<usize, String> {
    let found: BTreeSet<String> = bytes
        .split(|&b| b == b'\n')
        .filter(|l| l.starts_with(bg_prefix.as_bytes()))
        .map(|l| {
            let geo = String::from_utf8_lossy(first_field(l)).into_owned();
            geo.split_once("US")
                .map(|(_, g)| g.to_string())
                .unwrap_or(geo)
        })
        .collect();
    if found.is_empty() {
        return Err(format!("the range search found no {noun}"));
    }
    if &found != expected {
        return Err(format!(
            "the range search found {} {noun}, but the TIGER/Line file for the same year lists {} ({} GEOIDs differ)",
            found.len(),
            expected.len(),
            found.symmetric_difference(expected).count()
        ));
    }
    Ok(found.len())
}

/// Decides whether a range extract can be trusted, returning the note to
/// keep in its provenance record. `prefixes` are the county and small-area
/// prefixes; `bg_published` is false when the national file has no rows at
/// the small-area level at all.
fn accept_extract(
    bytes: &[u8],
    prefixes: &[String],
    bg_published: bool,
    expected: &BTreeSet<String>,
    area: SmallArea,
) -> std::result::Result<String, String> {
    if bg_published {
        let n = check_extract(bytes, &prefixes[1], expected, area.plural())?;
        return Ok(format!(
            "the {n} {} GEOIDs in this extract match the TIGER/Line {} for the same year",
            area.singular(),
            area.plural()
        ));
    }
    let county_rows = bytes
        .split(|&b| b == b'\n')
        .filter(|l| first_field(l) == prefixes[0].as_bytes())
        .count();
    if county_rows == 1 {
        Ok(format!(
            "the national file has no {s} rows (a range search for summary level {lvl} found none), \
             so this table is not published for {p}; the extract holds the county row only",
            s = area.singular(),
            lvl = &area.sumlev_prefix()[..3],
            p = area.plural()
        ))
    } else {
        Err(format!(
            "the range search found neither {} rows nor the county row",
            area.singular()
        ))
    }
}

/// True when every estimate and margin in a row is null or empty.
fn all_missing(r: &AcsRow) -> bool {
    r.estimates
        .iter()
        .chain(&r.moes)
        .all(|v| *v == AcsValue::Missing)
}

fn county_prefixes(c: &CountyFips, area: SmallArea) -> Vec<String> {
    vec![
        format!("0500000US{}", c.geoid()),
        format!("{}{}", area.sumlev_prefix(), c.geoid()),
    ]
}

/// The API geography for a single request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcsGeography {
    State(StateFips),
    County(CountyFips),
    BlockGroupsIn(CountyFips),
    TractsIn(CountyFips),
}

impl AcsGeography {
    fn query(&self) -> String {
        match self {
            AcsGeography::State(s) => format!("for=state:{}", s.code()),
            AcsGeography::County(c) => {
                format!("for=county:{}&in=state:{}", c.county(), c.state.code())
            }
            AcsGeography::BlockGroupsIn(c) => format!(
                "for=block%20group:*&in=state:{}%20county:{}",
                c.state.code(),
                c.county()
            ),
            AcsGeography::TractsIn(c) => format!(
                "for=tract:*&in=state:{}%20county:{}",
                c.state.code(),
                c.county()
            ),
        }
    }
    fn file_tag(&self) -> String {
        match self {
            AcsGeography::State(s) => format!("state-{}", s.code()),
            AcsGeography::County(c) => format!("county-{}", c.geoid()),
            AcsGeography::BlockGroupsIn(c) => format!("bg-{}", c.geoid()),
            AcsGeography::TractsIn(c) => format!("tract-{}", c.geoid()),
        }
    }
}

impl DataSession {
    /// The evidence that the ACS 5-year summary file for `y` lists every
    /// table (names in lowercase), or `None` when the year has no 5-year
    /// folder or lacks one of them.
    fn acs_listing_evidence(&mut self, lower: &[String], y: u16) -> Result<Option<String>> {
        let data_url = format!("{SF_ROOT}{y}/table-based-SF/data/");
        let l = match self.index_text(&data_url, "ACS summary file data listing", Expect::Html) {
            Ok(l) => l,
            Err(DataError::Http { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        if !l.names().iter().any(|n| n == "5YRData/") {
            return Ok(None);
        }
        let five = format!("{data_url}5YRData/");
        let l5 = self.index_text(&five, "ACS 5-year summary file listing", Expect::Html)?;
        let names = l5.names();
        let all = lower
            .iter()
            .all(|t| names.contains(&format!("acsdt5y{y}-{t}.dat")));
        Ok(all.then(|| format!("every requested table is listed at {}", l5.describe())))
    }

    /// The newest ACS 5-year release whose summary file has every table.
    pub fn acs_year(&mut self, tables: &[&str], year: YearChoice) -> Result<VintageChoice> {
        let lower: Vec<String> = tables.iter().map(|t| t.to_ascii_lowercase()).collect();
        self.discover_year(
            year,
            "ACS 5-year summary-file tables",
            SF_ROOT,
            "",
            "/",
            move |s, y| s.acs_listing_evidence(&lower, y),
        )
    }

    /// True when the ACS 5-year summary file ending in `y` lists every table.
    /// Population synthesis uses it to step back to the release the PUMS
    /// files have reached when the summary file is one release ahead.
    pub fn acs_has_year(&mut self, tables: &[&str], y: u16) -> Result<bool> {
        let lower: Vec<String> = tables.iter().map(|t| t.to_ascii_lowercase()).collect();
        Ok(self.acs_listing_evidence(&lower, y)?.is_some())
    }

    fn acs_shells(
        &mut self,
        y: u16,
        v: Vintage,
        method: &str,
        tables: &[&str],
    ) -> Result<BTreeMap<String, ShellTable>> {
        let file_name = format!("ACS{y}5YR_Table_Shells.txt");
        let spec = FileSpec {
            dataset_id: "acs5-table-shells".into(),
            url: format!("{SF_ROOT}{y}/table-based-SF/documentation/{file_name}"),
            file_name,
            with_key: false,
            expect: Expect::Data,
            label: format!("ACS {} table shells (column labels)", v.describe()),
            meta: DatasetMeta {
                title: format!("ACS {} 5-year table shells (column labels)", v.describe()),
                publisher: CENSUS_PUBLISHER.into(),
                license: CENSUS_TERMS.into(),
                attribution: format!(
                    "Source: U.S. Census Bureau, {} American Community Survey 5-Year table shells.",
                    v.describe()
                ),
                vintage: v.label(),
                vintage_method: method.to_string(),
            },
            checksum: None,
        };
        let f = self.ensure_files(&[spec])?;
        let text =
            std::fs::read_to_string(&f[0].path).map_err(|e| DataError::io(&f[0].path, &e))?;
        parse_table_shells(&text, tables)
    }

    /// ACS 5-year tables for the region's block groups and counties.
    pub fn acs_tables(
        &mut self,
        region: &Region,
        tables: &[&str],
        opts: AcsOptions,
    ) -> Result<AcsData> {
        self.acs_tables_at(region, tables, opts, SmallArea::BlockGroup)
    }

    /// ACS 5-year tables for the region's census tracts and counties. Use it
    /// for tables with no block-group estimates (for example B08202 in the
    /// 2021 to 2024 releases). A cached national file serves both levels; a
    /// range extract for tracts is a separate cached file.
    pub fn acs_tract_tables(
        &mut self,
        region: &Region,
        tables: &[&str],
        opts: AcsOptions,
    ) -> Result<AcsData> {
        self.acs_tables_at(region, tables, opts, SmallArea::Tract)
    }

    fn acs_tables_at(
        &mut self,
        region: &Region,
        tables: &[&str],
        opts: AcsOptions,
        area: SmallArea,
    ) -> Result<AcsData> {
        // Online, refuse before sending anything. Offline, cached API
        // responses can be read without a key.
        if opts.source == AcsSource::CensusApi
            && !self.has_api_key()
            && self.mode() == crate::cache::NetworkMode::Online
        {
            return Err(DataError::NoApiKey);
        }
        let choice = self.acs_year(tables, opts.year)?;
        let y = choice.year;
        // A release older than a state's county change lists the former
        // counties, which a region named by current codes does not match.
        crate::county_change::check_release_uses_current_counties(
            region,
            &format!("The ACS 5-year release that ends in {y}"),
            y,
        )?;
        let v = Vintage::span(y - 4, y);
        let shells = self.acs_shells(y, v, &choice.method, tables)?;

        // The range path is trusted only when its small areas match an
        // independent list: the TIGER/Line block groups (or tracts) for the
        // same year. That list is fetched only if some table still needs a
        // range search.
        let needs_range = opts.source == AcsSource::SummaryFile
            && opts.range_requests
            && self.mode() == crate::cache::NetworkMode::Online
            && tables.iter().any(|t| {
                region.counties().any(|c| {
                    self.cached(&national_spec(t, y, v, &choice.method))
                        .is_none()
                        && self
                            .cached(&extract_spec(t, y, v, &choice.method, c, area))
                            .is_none()
                })
            });
        let mut expected: Option<BTreeMap<String, BTreeSet<String>>> = None;
        if needs_range {
            match self.tiger_boundaries(area.tiger(), region, YearChoice::Year(y)) {
                Ok(b) => {
                    let mut m: BTreeMap<String, BTreeSet<String>> =
                        region.counties().map(|c| (c.geoid(), BTreeSet::new())).collect();
                    for f in b.features {
                        m.entry(f.geoid[..5].to_string()).or_default().insert(f.geoid);
                    }
                    expected = Some(m);
                }
                Err(DataError::Cancelled) => return Err(DataError::Cancelled),
                Err(e) => self.add_notice(
                    "acs5-sf",
                    crate::provenance::Severity::Info,
                    format!(
                        "ACS range extraction was not used because the {y} TIGER/Line {}, needed to \
                         check it, could not be read ({e}); whole national files were downloaded instead.",
                        area.plural()
                    ),
                ),
            }
        }

        let mut out = Vec::new();
        for &t in tables {
            let shell = &shells[t];
            let mut rows = Vec::new();
            let mut how = Vec::new();
            for c in region.counties() {
                let (mut r, h) = match opts.source {
                    AcsSource::SummaryFile => {
                        let exp = expected.as_ref().and_then(|m| m.get(&c.geoid()));
                        self.acs_sf_county(t, shell, y, v, &choice.method, c, exp, area)?
                    }
                    AcsSource::CensusApi => {
                        let mut r = self.acs_api_rows(
                            t,
                            shell,
                            y,
                            v,
                            &choice.method,
                            &AcsGeography::County(c.clone()),
                        )?;
                        let small = match area {
                            SmallArea::BlockGroup => AcsGeography::BlockGroupsIn(c.clone()),
                            SmallArea::Tract => AcsGeography::TractsIn(c.clone()),
                        };
                        r.extend(self.acs_api_rows(t, shell, y, v, &choice.method, &small)?);
                        (r, "Census Data API".to_string())
                    }
                };
                rows.append(&mut r);
                if !how.contains(&h) {
                    how.push(h);
                }
            }
            rows.sort_by(|a, b| a.geo_id.cmp(&b.geo_id));
            // The API returns a row for every geography asked for, with every
            // value null where the table is not published; the summary file
            // leaves such rows out. Dropping them makes the two paths agree.
            let before = rows.len();
            rows.retain(|r| !all_missing(r));
            let dropped = before - rows.len();
            let has_small = rows.iter().any(|r| r.level() == area.level());
            if !has_small {
                self.add_notice(
                    &format!("acs5-{}", t.to_ascii_lowercase()),
                    crate::provenance::Severity::Warning,
                    format!(
                        "ACS table {t} ({}) has no {s} estimates in the {} release{}. Only the county \
                         row is returned; {s} values for this table must come from another table or a \
                         larger geography{}.",
                        shell.title,
                        v.describe(),
                        match opts.source {
                            AcsSource::SummaryFile =>
                                format!(": the national summary file has no {} rows for it", area.singular()),
                            AcsSource::CensusApi => format!(
                                ": the Census Data API returns {} rows with every value null",
                                area.singular()
                            ),
                        },
                        match area {
                            SmallArea::BlockGroup => " such as census tracts",
                            SmallArea::Tract => "",
                        },
                        s = area.singular(),
                    ),
                );
            }
            if dropped > 0 {
                how.push(format!("{dropped} rows with every value null were dropped"));
            }
            out.push(AcsTable {
                table_id: t.to_string(),
                title: shell.title.clone(),
                universe: shell.universe.clone(),
                vintage: v,
                columns: shell.columns.clone(),
                rows,
                obtained_by: how.join("; "),
            });
        }
        if opts.source == AcsSource::CensusApi {
            self.add_notice(
                "acs5-api",
                crate::provenance::Severity::Info,
                CENSUS_API_NOTICE.to_string(),
            );
        }
        Ok(AcsData {
            vintage: v,
            source: opts.source,
            tables: out,
        })
    }

    /// One table from the API for one geography (also used for state and
    /// county control totals). Needs a key.
    pub fn acs_api_table(
        &mut self,
        table: &str,
        year: u16,
        geo: &AcsGeography,
    ) -> Result<AcsTable> {
        if !self.has_api_key() && self.mode() == crate::cache::NetworkMode::Online {
            return Err(DataError::NoApiKey);
        }
        let v = Vintage::span(year - 4, year);
        let method = format!("year {year} set by the caller");
        let shells = self.acs_shells(year, v, &method, &[table])?;
        let shell = &shells[table];
        let rows = self.acs_api_rows(table, shell, year, v, &method, geo)?;
        Ok(AcsTable {
            table_id: table.to_string(),
            title: shell.title.clone(),
            universe: shell.universe.clone(),
            vintage: v,
            columns: shell.columns.clone(),
            rows,
            obtained_by: "Census Data API".into(),
        })
    }

    fn acs_api_rows(
        &mut self,
        table: &str,
        shell: &ShellTable,
        y: u16,
        v: Vintage,
        method: &str,
        geo: &AcsGeography,
    ) -> Result<Vec<AcsRow>> {
        let url = format!("{API_ROOT}{y}/acs/acs5?get=group({table})&{}", geo.query());
        let file_name = format!("{}-{}.json", table.to_ascii_lowercase(), geo.file_tag());
        let spec = FileSpec {
            dataset_id: format!("acs5-api-{}", table.to_ascii_lowercase()),
            url,
            file_name: file_name.clone(),
            with_key: true,
            expect: Expect::Json,
            label: format!(
                "ACS table {table} from the Census Data API ({})",
                geo.file_tag()
            ),
            meta: DatasetMeta {
                title: format!(
                    "ACS {} 5-year estimates, table {table}, Census Data API ({})",
                    v.describe(),
                    geo.file_tag()
                ),
                publisher: CENSUS_PUBLISHER.into(),
                license: format!(
                    "{CENSUS_TERMS} Use of the API is subject to the Census Data API Terms of Service."
                ),
                attribution: format!(
                    "Source: U.S. Census Bureau, {} American Community Survey 5-Year Estimates, Table {table}. {CENSUS_API_NOTICE}",
                    v.describe()
                ),
                vintage: v.label(),
                vintage_method: method.to_string(),
            },
            checksum: None,
        };
        // Offline reads need no key; only a download does.
        let files = if self.cached(&spec).is_some() {
            self.ensure_files(&[spec])?
        } else {
            if !self.has_api_key() {
                return Err(DataError::NoApiKey);
            }
            self.ensure_files(&[spec])?
        };
        let text = std::fs::read_to_string(&files[0].path)
            .map_err(|e| DataError::io(&files[0].path, &e))?;
        parse_api_json(&text, &file_name, table, shell)
    }

    #[allow(clippy::too_many_arguments)]
    fn acs_sf_county(
        &mut self,
        table: &str,
        shell: &ShellTable,
        y: u16,
        v: Vintage,
        method: &str,
        county: &CountyFips,
        expected_bgs: Option<&BTreeSet<String>>,
        area: SmallArea,
    ) -> Result<(Vec<AcsRow>, String)> {
        let t = table.to_ascii_lowercase();
        let national = national_spec(table, y, v, method);
        let extract = extract_spec(table, y, v, method, county, area);
        let national_name = national.file_name.clone();
        let national_url = national.url.clone();
        let prefixes = county_prefixes(county, area);
        let read = |path: &std::path::Path, name: &str| -> Result<Vec<AcsRow>> {
            let f = File::open(path).map_err(|e| DataError::io(path, &e))?;
            parse_summary_file(
                BufReader::with_capacity(1 << 20, f),
                name,
                table,
                shell,
                &prefixes,
            )
        };

        // 1. A cached national file serves every county.
        if self.cached(&national).is_some() {
            let f = self.ensure_files(&[national])?;
            return Ok((
                read(&f[0].path, &national_name)?,
                "summary file, full national file".into(),
            ));
        }
        // 2. A cached extract for this county.
        if self.cached(&extract).is_some() {
            let f = self.ensure_files(std::slice::from_ref(&extract))?;
            return Ok((
                read(&f[0].path, &extract.file_name)?,
                "summary file, byte-range extract".into(),
            ));
        }
        // 3. Offline: report both options as missing.
        if self.mode() == crate::cache::NetworkMode::Offline {
            let mut items = Vec::new();
            for s in [&extract, &national] {
                if let Err(DataError::MissingFromCache { items: mut i }) =
                    self.ensure_files(std::slice::from_ref(s))
                {
                    items.append(&mut i);
                }
            }
            return Err(DataError::MissingFromCache { items });
        }
        // 4. Try range requests.
        let mut fallback_reason = None;
        if let Some(exp) = expected_bgs {
            match self.acs_range_extract(&national_url, &prefixes, area) {
                Ok((bytes, source, bg_published)) => {
                    match accept_extract(&bytes, &prefixes, bg_published, exp, area) {
                        Ok(note) => {
                            let f = self.store_extract(&extract, &bytes, source, vec![note])?;
                            return Ok((
                                read(&f.path, &extract.file_name)?,
                                "summary file, byte-range extract".into(),
                            ));
                        }
                        Err(why) => fallback_reason = Some(why),
                    }
                }
                Err(RangeFail::Hard(e)) => return Err(e),
                Err(RangeFail::Fallback(why)) => fallback_reason = Some(why),
            }
        }
        // 5. Full national file.
        let f = self.ensure_files(&[national])?;
        let mut how = "summary file, full national file".to_string();
        if let Some(why) = fallback_reason {
            how.push_str(&format!(" (range extraction not used: {why})"));
            self.add_notice(
                &format!("acs5-sf-{t}"),
                crate::provenance::Severity::Info,
                format!("ACS table {table}: downloaded the full national file because {why}."),
            );
        }
        Ok((read(&f[0].path, &national_name)?, how))
    }

    /// Range-extracts the header plus every line matching the prefixes. The
    /// flag is false when the national file has no rows at the small-area
    /// level at all (the table is not published for it), found with one
    /// more range search for summary level 150 (or 140 for tracts).
    fn acs_range_extract(
        &mut self,
        url: &str,
        prefixes: &[String],
        area: SmallArea,
    ) -> std::result::Result<(Vec<u8>, ExtractSource, bool), RangeFail> {
        let (mut src, first) = HttpSource::open(&mut self.fetcher, url, PROBE)?;
        let nl = first
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(|| RangeFail::Fallback("no header line in the first bytes".into()))?;
        let header = first[..=nl].to_vec();
        let mut body: Vec<Vec<u8>> = Vec::new();
        let mut sorted = prefixes.to_vec();
        sorted.sort();
        for p in &sorted {
            let ex = extract_prefix(&mut src, nl as u64 + 1, p.as_bytes(), None)?;
            body.extend(ex.lines);
        }
        let lvl = area.sumlev_prefix().as_bytes();
        let bg_published = body.iter().any(|l| l.starts_with(lvl))
            || !extract_prefix(&mut src, nl as u64 + 1, lvl, Some(1))?
                .lines
                .is_empty();
        let mut bytes = header;
        for l in &body {
            bytes.extend_from_slice(l);
        }
        let mut ranges = src.ranges.clone();
        ranges.sort();
        let source = ExtractSource {
            source_url: url.to_string(),
            source_size_bytes: src.len(),
            source_last_modified: src.last_modified(),
            byte_ranges: ranges,
            method: format!(
                "binary search over the GEO_ID-sorted national file with HTTP range requests; kept the header \
                 line and every line whose GEO_ID starts with {}; probes and rows were checked for sort order",
                sorted.join(" or ")
            ),
        };
        Ok((bytes, source, bg_published))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> ShellTable {
        let text = "Table ID|Line|Indent|Unique ID|Label|Title|Universe|Type\n\
            B11001|1.0|0|B11001_001|Total:|Household Type|Households|int\n\
            B11001|2.0|1|B11001_002|Family households:|Household Type|Households|int\n\
            B01001|1.0|0|B01001_001|Total:|Sex by Age|Total population|int\n";
        parse_table_shells(text, &["B11001"])
            .unwrap()
            .remove("B11001")
            .unwrap()
    }

    #[test]
    fn shells() {
        let s = shell();
        assert_eq!(s.title, "Household Type");
        assert_eq!(s.columns.len(), 2);
        assert_eq!(s.columns[1].label, "Family households:");
        assert_eq!(s.columns[1].indent, 1);
        assert!(
            parse_table_shells(
                "Table ID|Line|Indent|Unique ID|Label|Title|Universe|Type\n",
                &["B11001"]
            )
            .is_err()
        );
    }

    fn sf_text(n_bg: usize) -> String {
        let mut s = String::from("GEO_ID|B11001_E001|B11001_M001|B11001_E002|B11001_M002\n");
        s.push_str("0100000US|100|1|50|2\n");
        s.push_str("0400000US50|90|3|40|4\n");
        s.push_str("0500000US50001|10|5|5|6\n");
        s.push_str("0500000US50007|71456|541|38961|989\n");
        s.push_str("0500000US50009|7|7|3|3\n");
        for i in 0..2000 {
            s.push_str(&format!("1400000US50007{i:06}|1|1|1|1\n"));
        }
        for i in 0..n_bg {
            s.push_str(&format!(
                "1500000US50007{:06}{}|{}|{}||-555555555\n",
                i / 3,
                i % 3 + 1,
                i,
                i + 1
            ));
        }
        for i in 0..3000 {
            s.push_str(&format!("1500000US50009{i:07}|2|2|2|2\n"));
        }
        s.push_str("1600000US5000100|1|1|1|1\n");
        s
    }

    #[test]
    fn parses_summary_file_rows() {
        let text = sf_text(4);
        let rows = parse_summary_file(
            text.as_bytes(),
            "test.dat",
            "B11001",
            &shell(),
            &county_prefixes(
                &CountyFips::new("50", "007").unwrap(),
                SmallArea::BlockGroup,
            ),
        )
        .unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].geo_id, "0500000US50007");
        assert_eq!(rows[0].level(), AcsLevel::County);
        assert_eq!(
            rows[0].estimates,
            vec![AcsValue::Int(71456), AcsValue::Int(38961)]
        );
        assert_eq!(rows[1].geoid(), "500070000001");
        assert_eq!(rows[1].level(), AcsLevel::BlockGroup);
        assert_eq!(rows[1].estimates[1], AcsValue::Missing);
        assert_eq!(rows[1].moes[1], AcsValue::Int(-555_555_555));
        // A wrong header is refused.
        let bad = text.replacen("B11001_M002", "B11001_X002", 1);
        assert!(
            parse_summary_file(bad.as_bytes(), "t", "B11001", &shell(), &["0".into()]).is_err()
        );
        // A short row is refused.
        let short = format!(
            "{}0500000US50007|1|2|3\n",
            &text[..text.find('\n').unwrap() + 1]
        );
        assert!(
            parse_summary_file(
                short.as_bytes(),
                "t",
                "B11001",
                &shell(),
                &["0500000US50007".into()]
            )
            .is_err()
        );
    }

    #[test]
    fn range_extract_matches_full_scan() {
        let text = sf_text(500);
        let header_end = text.find('\n').unwrap() as u64 + 1;
        let pfx = county_prefixes(
            &CountyFips::new("50", "007").unwrap(),
            SmallArea::BlockGroup,
        );
        for p in &pfx {
            let mut src = MemSource {
                data: text.clone().into_bytes(),
                reads: 0,
            };
            let ex = extract_prefix(&mut src, header_end, p.as_bytes(), None).unwrap();
            let want: Vec<&str> = text.lines().filter(|l| l.starts_with(p.as_str())).collect();
            let got: Vec<String> = ex
                .lines
                .iter()
                .map(|l| String::from_utf8(l.clone()).unwrap().trim_end().to_string())
                .collect();
            assert_eq!(got, want, "prefix {p}");
            assert!(src.reads < 40, "{} reads", src.reads);
        }
        // Prefixes at the very start and end, and one that is absent.
        for p in ["0100000US", "1600000US5000100", "0500000US50008", "9999"] {
            let mut src = MemSource {
                data: text.clone().into_bytes(),
                reads: 0,
            };
            let ex = extract_prefix(&mut src, header_end, p.as_bytes(), None).unwrap();
            let want = text.lines().filter(|l| l.starts_with(p)).count();
            assert_eq!(ex.lines.len(), want, "prefix {p}");
        }
    }

    fn bg_set(text: &str) -> BTreeSet<String> {
        text.lines()
            .filter(|l| l.starts_with("1500000US50007"))
            .map(|l| l.split('|').next().unwrap()[9..].to_string())
            .collect()
    }

    #[test]
    fn range_extract_detects_disorder_it_reads() {
        // Swap two block-group rows inside the run being extracted.
        let text = sf_text(500);
        let mut lines: Vec<&str> = text.lines().collect();
        let a = lines
            .iter()
            .position(|l| l.starts_with("1500000US500070000101"))
            .unwrap();
        lines.swap(a, a + 7);
        let shuffled = lines.join("\n") + "\n";
        let header_end = shuffled.find('\n').unwrap() as u64 + 1;
        let mut src = MemSource {
            data: shuffled.into_bytes(),
            reads: 0,
        };
        let r = extract_prefix(&mut src, header_end, b"1500000US50007", None);
        assert!(
            matches!(r, Err(RangeFail::Fallback(ref m)) if m.contains("not in GEO_ID order")),
            "{r:?}"
        );
    }

    #[test]
    fn independent_list_catches_disorder_the_probes_miss() {
        // Move 50 block-group rows near the top of the file, where no probe
        // looks. The search alone returns an incomplete set...
        let text = sf_text(500);
        let expected = bg_set(&text);
        let mut lines: Vec<&str> = text.lines().collect();
        let start = lines
            .iter()
            .position(|l| l.starts_with("1500000US50007"))
            .unwrap()
            + 100;
        let moved: Vec<&str> = lines.drain(start..start + 50).collect();
        for (i, l) in moved.into_iter().enumerate() {
            lines.insert(3 + i, l);
        }
        let shuffled = lines.join("\n") + "\n";
        let header_end = shuffled.find('\n').unwrap() as u64 + 1;
        let mut src = MemSource {
            data: shuffled.into_bytes(),
            reads: 0,
        };
        let ex = extract_prefix(&mut src, header_end, b"1500000US50007", None).unwrap();
        let bytes: Vec<u8> = ex.lines.concat();
        assert_eq!(ex.lines.len(), 450);
        // ...and the check against the independent list refuses it.
        let e = check_extract(&bytes, "1500000US50007", &expected, "block groups").unwrap_err();
        assert!(
            e.contains("found 450 block groups") && e.contains("lists 500"),
            "{e}"
        );
        // The correct file passes the same check.
        let mut src = MemSource {
            data: text.clone().into_bytes(),
            reads: 0,
        };
        let ex = extract_prefix(
            &mut src,
            text.find('\n').unwrap() as u64 + 1,
            b"1500000US50007",
            None,
        )
        .unwrap();
        assert_eq!(
            check_extract(
                &ex.lines.concat(),
                "1500000US50007",
                &expected,
                "block groups"
            ),
            Ok(500)
        );
        assert!(
            check_extract(
                b"0500000US50007|1\n",
                "1500000US50007",
                &expected,
                "block groups"
            )
            .is_err()
        );
    }

    #[test]
    fn table_not_published_for_block_groups() {
        // A file with tracts but no block groups at all, like B08202 in 2024.
        let text: String = sf_text(500)
            .lines()
            .filter(|l| !l.starts_with("1500000US"))
            .map(|l| format!("{l}\n"))
            .collect();
        let he = text.find('\n').unwrap() as u64 + 1;
        let mut src = MemSource {
            data: text.clone().into_bytes(),
            reads: 0,
        };
        let any_bg = extract_prefix(&mut src, he, b"1500000US", Some(1)).unwrap();
        assert!(any_bg.lines.is_empty());
        // With block groups present, a limit of one returns one line.
        let full = sf_text(500);
        let mut src = MemSource {
            data: full.clone().into_bytes(),
            reads: 0,
        };
        let one = extract_prefix(
            &mut src,
            full.find('\n').unwrap() as u64 + 1,
            b"1500000US",
            Some(1),
        )
        .unwrap();
        assert_eq!(one.lines.len(), 1);

        let pfx = county_prefixes(
            &CountyFips::new("50", "007").unwrap(),
            SmallArea::BlockGroup,
        );
        let expected = bg_set(&full);
        let county_only = b"GEO_ID|x\n0500000US50007|1|2|3|4\n";
        // Not published: the county row alone is accepted.
        let note =
            accept_extract(county_only, &pfx, false, &expected, SmallArea::BlockGroup).unwrap();
        assert!(note.contains("not published for block groups"));
        // Published but none found: refused, so the full file is used.
        assert!(accept_extract(county_only, &pfx, true, &expected, SmallArea::BlockGroup).is_err());
        // Not published and no county row either: refused.
        assert!(
            accept_extract(b"GEO_ID|x\n", &pfx, false, &expected, SmallArea::BlockGroup).is_err()
        );
    }

    #[test]
    fn tract_rows_extract_and_check() {
        // sf_text holds 2,000 tract rows for county 50007 (1400000US50007...).
        let text = sf_text(500);
        let pfx = county_prefixes(&CountyFips::new("50", "007").unwrap(), SmallArea::Tract);
        assert_eq!(pfx[1], "1400000US50007");
        let rows = parse_summary_file(text.as_bytes(), "t", "B11001", &shell(), &pfx).unwrap();
        assert_eq!(rows.len(), 2001);
        assert_eq!(rows[0].level(), AcsLevel::County);
        assert_eq!(rows[1].level(), AcsLevel::Tract);
        assert_eq!(rows[1].geoid(), "50007000000");

        let header_end = text.find('\n').unwrap() as u64 + 1;
        let mut src = MemSource {
            data: text.clone().into_bytes(),
            reads: 0,
        };
        let ex = extract_prefix(&mut src, header_end, pfx[1].as_bytes(), None).unwrap();
        assert_eq!(ex.lines.len(), 2000);
        let mut bytes = b"0500000US50007|1|2|3|4\n".to_vec();
        bytes.extend(ex.lines.concat());
        let expected: BTreeSet<String> = (0..2000).map(|i| format!("50007{i:06}")).collect();
        let note = accept_extract(&bytes, &pfx, true, &expected, SmallArea::Tract).unwrap();
        assert!(note.contains("2000 tract GEOIDs"), "{note}");
        let mut fewer = expected.clone();
        fewer.pop_last();
        let e = accept_extract(&bytes, &pfx, true, &fewer, SmallArea::Tract).unwrap_err();
        assert!(e.contains("found 2000 tracts"), "{e}");
        // Extract names differ by level, so a cache holds both.
        let v = Vintage::span(2020, 2024);
        let c = CountyFips::new("50", "007").unwrap();
        let bg = extract_spec("B08202", 2024, v, "m", &c, SmallArea::BlockGroup);
        let tr = extract_spec("B08202", 2024, v, "m", &c, SmallArea::Tract);
        assert_eq!(bg.file_name, "acsdt5y2024-b08202-50007.dat");
        assert_eq!(tr.file_name, "acsdt5y2024-b08202-50007-tracts.dat");
        assert_ne!(bg.dataset_id, tr.dataset_id);
        assert_eq!(
            AcsGeography::TractsIn(c).query(),
            "for=tract:*&in=state:50%20county:007"
        );
    }

    #[test]
    fn all_null_rows_are_detected() {
        let null_row = AcsRow {
            geo_id: "1500000US500070001001".into(),
            estimates: vec![AcsValue::Missing; 2],
            moes: vec![AcsValue::Missing; 2],
        };
        assert!(all_missing(&null_row));
        let mut zero = null_row.clone();
        zero.estimates[0] = AcsValue::Int(0);
        assert!(!all_missing(&zero));
    }

    #[test]
    fn parses_api_json() {
        let j = r#"[["B11001_001E","B11001_001EA","B11001_001M","B11001_001MA","B11001_002E","B11001_002EA","B11001_002M","B11001_002MA","GEO_ID","NAME","state","county"],
            ["71456",null,"541",null,"38961",null,"989",null,"0500000US50007","Chittenden County, Vermont","50","007"]]"#;
        let rows = parse_api_json(j, "t.json", "B11001", &shell()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].estimates,
            vec![AcsValue::Int(71456), AcsValue::Int(38961)]
        );
        assert_eq!(rows[0].moes, vec![AcsValue::Int(541), AcsValue::Int(989)]);
        assert!(parse_api_json("<html>", "t", "B11001", &shell()).is_err());
        assert!(parse_api_json(r#"[["NAME"]]"#, "t", "B11001", &shell()).is_err());
    }

    #[test]
    fn value_parsing() {
        assert_eq!(AcsValue::parse("12"), AcsValue::Int(12));
        assert_eq!(AcsValue::parse("-666666666"), AcsValue::Int(-666_666_666));
        assert_eq!(AcsValue::parse(""), AcsValue::Missing);
        assert_eq!(AcsValue::parse("12.5"), AcsValue::Text("12.5".into()));
    }
}

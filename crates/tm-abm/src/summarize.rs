//! Native summary tables for ActivitySim 1.6.0.
//!
//! Behavioral reference: ActivitySim, copyright ActivitySim contributors,
//! BSD-3-Clause, `licenses/ActivitySim-BSD-3-Clause.txt` (see third-party notices).
//! `abm/models/summarize.py:245-437`: ordered expressions, temporary names,
//! classification, and CSV output without indexes. This is a separate native
//! interpreter for the bounded *summary* AST, using the existing expression
//! parser. It never invokes Python. Unsupported syntax fails with file and row.
//!
//! [`compute`] accepts already prepared tables, including `trips_merged` and
//! any skim-derived columns. [`step`] prepares merged trips, skim annotations
//! and YAML classifications on private copies. Unsupported settings stop.

mod classify;
mod engine;
mod operations;
mod prepare;
mod sort;

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tm_core::table::{Column, Table};

use crate::{Error, Result};

/// A summary cell. Missing values are explicit; integer IDs never pass through
/// floating point. NaN numeric inputs become `Null`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cell {
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    Null,
}

impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b || (a.is_nan() && b.is_nan()),
            (Self::Int(i), Self::Float(f)) | (Self::Float(f), Self::Int(i)) => {
                int_float_cmp(*i, *f).is_eq()
            }
            _ => false,
        }
    }
}

fn int_float_cmp(i: i64, f: f64) -> Ordering {
    if f.is_nan() || f >= 9223372036854775808. {
        return Ordering::Less;
    }
    if f < i64::MIN as f64 {
        return Ordering::Greater;
    }
    let truncated = f as i64;
    match i.cmp(&truncated) {
        Ordering::Equal => (truncated as f64).partial_cmp(&f).unwrap_or(Ordering::Less),
        other => other,
    }
}

impl Cell {
    pub(crate) fn number(&self) -> Result<f64> {
        match self {
            Self::Int(x) => Ok(*x as f64),
            Self::Float(x) => Ok(*x),
            Self::Bool(x) => Ok(f64::from(u8::from(*x))),
            Self::Null => Ok(f64::NAN),
            _ => Err(Error::new("summary requires numeric data")),
        }
    }
    pub(crate) fn numeric(x: f64) -> Self {
        if x.is_nan() {
            Self::Null
        } else {
            Self::Float(x)
        }
    }
    pub(crate) fn missing(&self) -> bool {
        matches!(self, Self::Null) || matches!(self, Self::Float(x) if x.is_nan())
    }
    pub(crate) fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::Int(a), Self::Float(b)) => int_float_cmp(*a, *b),
            (Self::Float(a), Self::Int(b)) => int_float_cmp(*b, *a).reverse(),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(b).unwrap_or_else(|| a.total_cmp(b)),
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::Null, Self::Null) => Ordering::Equal,
            (Self::Null, _) => Ordering::Greater,
            (_, Self::Null) => Ordering::Less,
            _ => {
                let rank = |c: &Self| match c {
                    Self::Bool(_) => 0,
                    Self::Int(_) | Self::Float(_) => 1,
                    Self::Text(_) => 2,
                    Self::Null => 3,
                };
                rank(self).cmp(&rank(other))
            }
        }
    }
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Int(x) => x.to_string(),
            Self::Float(x) => x.to_string(),
            Self::Text(x) => x.clone(),
            Self::Bool(x) => if *x { "True" } else { "False" }.into(),
            Self::Null => String::new(),
        }
    }
}

/// A table or Series with typed labels and a possibly multi-column index.
/// Indexes remain in memory for alignment, and are omitted by `to_csv`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SummaryTable {
    pub columns: Vec<Cell>,
    pub rows: Vec<Vec<Cell>>,
    pub index: Vec<Vec<Cell>>,
    pub index_names: Vec<Option<String>>,
    #[serde(default)]
    pub series: bool,
    #[serde(default)]
    pub name: Option<String>,
    /// Categorical levels by column position. Used by pandas' default
    /// `groupby(observed=False)`, including zero rows for unused levels.
    #[serde(default)]
    pub categories: BTreeMap<usize, Vec<Cell>>,
    /// Declared category order for index levels after grouping.
    #[serde(default)]
    pub index_categories: BTreeMap<usize, Vec<Cell>>,
}

impl SummaryTable {
    pub fn new(columns: Vec<String>, rows: Vec<Vec<Cell>>) -> Result<Self> {
        let out = Self {
            columns: columns.into_iter().map(Cell::Text).collect(),
            index: (0..rows.len()).map(|i| vec![Cell::Int(i as i64)]).collect(),
            rows,
            index_names: vec![None],
            series: false,
            name: None,
            categories: BTreeMap::new(),
            index_categories: BTreeMap::new(),
        };
        out.validate()?;
        Ok(out)
    }
    pub fn from_table(table: &Table) -> Result<Self> {
        let mut out = Self::new(table.column_names().to_vec(), vec![])?;
        out.index_names = vec![Some(table.index_name().to_string())];
        out.index = table.index().iter().map(|x| vec![Cell::Int(*x)]).collect();
        out.rows = (0..table.len())
            .map(|_| Vec::with_capacity(out.columns.len()))
            .collect();
        for (i, name) in table.column_names().iter().enumerate() {
            let column = table.column(name)?;
            let cells: Vec<Cell> = match column {
                Column::Str(v) => v
                    .iter()
                    .map(|x| x.clone().map_or(Cell::Null, Cell::Text))
                    .collect(),
                Column::Cat {
                    codes, categories, ..
                } => {
                    out.categories
                        .insert(i, categories.iter().cloned().map(Cell::Text).collect());
                    codes
                        .iter()
                        .map(|&c| {
                            usize::try_from(c)
                                .ok()
                                .and_then(|c| categories.get(c))
                                .cloned()
                                .map_or(Cell::Null, Cell::Text)
                        })
                        .collect()
                }
                Column::Bool(v) => v.iter().copied().map(Cell::Bool).collect(),
                _ if column.to_i64().is_some() => column
                    .to_i64()
                    .unwrap()
                    .into_iter()
                    .map(Cell::Int)
                    .collect(),
                Column::U64(_) => {
                    return Err(Error::new(
                        "summary uint64 above i64 maximum is unsupported",
                    ));
                }
                _ => column
                    .to_f64()
                    .ok_or_else(|| Error::new("unsupported summary column type"))?
                    .into_iter()
                    .map(Cell::numeric)
                    .collect(),
            };
            for (row, cell) in out.rows.iter_mut().zip(cells) {
                row.push(cell);
            }
        }
        out.validate()?;
        Ok(out)
    }
    pub fn validate(&self) -> Result<()> {
        if self.rows.len() != self.index.len()
            || self.rows.iter().any(|r| r.len() != self.columns.len())
            || self.index.iter().any(|r| r.len() != self.index_names.len())
            || (self.series && self.columns.len() != 1)
            || self.categories.keys().any(|&c| c >= self.columns.len())
        {
            return Err(Error::new("summary table has inconsistent dimensions"));
        }
        for i in 0..self.columns.len() {
            if self.columns[..i].contains(&self.columns[i]) {
                return Err(Error::new(
                    "summary duplicate column labels are unsupported",
                ));
            }
        }
        Ok(())
    }
    pub(crate) fn position(&self, name: &Cell) -> Result<usize> {
        self.columns
            .iter()
            .position(|x| x == name)
            .ok_or_else(|| Error::new(format!("summary column '{}' not found", name.text())))
    }
    pub(crate) fn take(&self, positions: &[usize]) -> Self {
        Self {
            columns: self.columns.clone(),
            rows: positions.iter().map(|&i| self.rows[i].clone()).collect(),
            index: positions.iter().map(|&i| self.index[i].clone()).collect(),
            index_names: self.index_names.clone(),
            series: self.series,
            name: self.name.clone(),
            categories: self.categories.clone(),
            index_categories: self.index_categories.clone(),
        }
    }
    /// pandas `to_csv(index=False)`. A Series writes its name (or `0`).
    pub fn to_csv(&self) -> String {
        fn escaped(cell: &Cell) -> String {
            let s = cell.text();
            if s.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s
            }
        }
        let headers = if self.series {
            vec![Cell::Text(self.name.clone().unwrap_or_else(|| "0".into()))]
        } else {
            self.columns.clone()
        };
        let mut out = headers.iter().map(escaped).collect::<Vec<_>>().join(",");
        out.push('\n');
        for row in &self.rows {
            out.push_str(&row.iter().map(escaped).collect::<Vec<_>>().join(","));
            out.push('\n');
        }
        out
    }
}

/// One specification row, carrying its parsed CSV row number for diagnostics.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SummaryRow {
    pub line: usize,
    pub output: String,
    pub expression: String,
}

pub fn read_spec(text: &str) -> Result<Vec<SummaryRow>> {
    let rows = crate::pandas_csv::tokenize(text)?;
    let header = rows
        .first()
        .ok_or_else(|| Error::new("empty summary specification"))?;
    let pos = |name: &str| {
        header
            .iter()
            .position(|x| x == name)
            .ok_or_else(|| Error::new(format!("summary specification lacks {name}")))
    };
    let (o, e) = (pos("Output")?, pos("Expression")?);
    rows.iter()
        .skip(1)
        .enumerate()
        .map(|(i, r)| {
            let output = r
                .get(o)
                .filter(|x| !x.is_empty())
                .ok_or_else(|| Error::new(format!("summary row {} lacks Output", i + 2)))?;
            let expression = r
                .get(e)
                .filter(|x| !x.is_empty())
                .ok_or_else(|| Error::new(format!("summary row {} lacks Expression", i + 2)))?;
            Ok(SummaryRow {
                line: i + 2,
                output: output.clone(),
                expression: expression.clone(),
            })
        })
        .collect()
}

/// Evaluate rows in order. Temporary outputs beginning `_` remain local.
/// Results preserve specification order. No files or pipeline tables change.
pub fn compute(
    file: &str,
    rows: &[SummaryRow],
    tables: &BTreeMap<String, SummaryTable>,
) -> Result<Vec<(String, SummaryTable)>> {
    engine::compute(file, rows, tables)
}

/// Prepare the pipeline inputs for summary expressions without replacing any
/// pipeline table. Includes the donor's merged trips, skim annotations and YAML
/// classifications, retaining categorical levels for subsequent groupby.
pub fn prepare_tables(p: &mut crate::pipeline::Pipeline) -> Result<BTreeMap<String, SummaryTable>> {
    let settings = p.config().model_settings("summarize.yaml")?;
    prepare::tables(p, &settings)
}

/// Write evaluated summaries into an explicitly chosen directory.
pub fn write_tables(directory: &Path, tables: &[(String, SummaryTable)]) -> Result<()> {
    // Check every name before making any output files.
    for (name, table) in tables {
        valid_name(name)?;
        table.validate()?;
        reject_link(&directory.join(format!("{name}.csv")))?;
    }
    // Refuse reparse/symbolic-link escapes below the explicitly selected root.
    // Existing ancestors are inspected before create_dir_all can follow them.
    for ancestor in directory.ancestors() {
        reject_link(ancestor)?;
    }
    std::fs::create_dir_all(directory).map_err(|e| Error::new(e.to_string()).in_file(directory))?;
    for (name, table) in tables {
        let path = directory.join(format!("{name}.csv"));
        std::fs::write(&path, table.to_csv())
            .map_err(|e| Error::new(e.to_string()).in_file(&path))?;
    }
    Ok(())
}

fn reject_link(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(Error::new("summary output must not follow symbolic links").in_file(path))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::new(e.to_string()).in_file(path)),
    }
}

fn valid_name(name: &str) -> Result<()> {
    let upper = name.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&upper.as_str())
        || ["COM", "LPT"].iter().any(|prefix| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|s| s.len() == 1 && matches!(s.as_bytes()[0], b'1'..=b'9'))
        });
    if name.is_empty() || reserved || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(Error::new(format!(
            "unsafe summary output name {name:?}; use letters, numbers and underscores"
        )));
    }
    Ok(())
}

/// Run the shipped summary workflow on private copies of pipeline tables.
/// The native assignment engine evaluates preprocessors; YAML classifications
/// run before the ordered summary expressions. No pipeline inputs are replaced.
pub fn step(p: &mut crate::pipeline::Pipeline) -> Result<()> {
    let settings = p.config().model_settings("summarize.yaml")?;
    prepare::validate(&settings)?;
    let spec = settings
        .opt_str("SPECIFICATION")?
        .unwrap_or_else(|| "summarize.csv".into());
    let path = p.config().file_path(&spec)?;
    let rows = read_spec(&crate::error::read_text(&path)?)?;
    let root = p
        .output_dir()
        .ok_or_else(|| {
            Error::new(
                "summarize requires a pipeline output directory; use compute for in-memory results",
            )
        })?
        .to_path_buf();
    let output = settings
        .opt_str("OUTPUT")?
        .unwrap_or_else(|| "summarize".into());
    valid_name(&output)?;
    let export = settings.opt_bool("EXPORT_PIPELINE_TABLES")?.unwrap_or(true);
    let tables = prepare::tables(p, &settings)?;
    let results = compute(&path.display().to_string(), &rows, &tables)?;
    if export {
        let exported = tables
            .iter()
            .map(|(name, table)| Ok((name.clone(), operations::reset_index(table)?)))
            .collect::<Result<Vec<_>>>()?;
        write_tables(&root.join(&output).join("pipeline_tables"), &exported)?;
    }
    write_tables(&root.join(&output), &results)
}

//! The shape every comparison returns, for the app to draw: a titled set of
//! tables with typed cells, plain-language summary lines, notes on how the
//! model and the observed data differ in definition, the sources, and the
//! published guideline ranges that apply. There is no pass or fail field.

use serde::{Deserialize, Serialize};

use crate::guidelines::Guideline;

/// The label every comparison carries.
pub const UNCALIBRATED_LABEL: &str = "Uncalibrated model: coefficients borrowed whole from MTC Travel Model One \
     (San Francisco Bay Area), not estimated or adjusted for this region.";

/// The unit of a column, so the app can format numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// Households, workers, trips, vehicles per day: a count.
    Count,
    /// A share in percent (0 to 100).
    Percent,
    /// A difference between two percentages, in percentage points.
    PercentPoints,
    /// A relative difference in percent.
    PercentDifference,
    Minutes,
    Miles,
    VehicleMiles,
    /// A ratio or coefficient with no unit.
    Ratio,
    Text,
}

/// One cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cell {
    Number(f64),
    Text(String),
    /// No value, with the reason in plain language.
    Missing(String),
}

impl Cell {
    pub fn num(&self) -> Option<f64> {
        match self {
            Cell::Number(v) => Some(*v),
            _ => None,
        }
    }
    /// A number, or `Missing` with the reason when it is not finite.
    pub fn of(v: f64, reason: &str) -> Cell {
        if v.is_finite() {
            Cell::Number(v)
        } else {
            Cell::Missing(reason.to_string())
        }
    }
}

/// A column header.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Column {
    /// Stable key, for example `model_share`.
    pub key: String,
    pub label: String,
    pub unit: Unit,
}

/// One row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row {
    /// Stable key, for example a tract GEOID or a category code.
    pub key: String,
    pub label: String,
    pub cells: Vec<Cell>,
}

/// One table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub key: String,
    pub title: String,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
}

impl Table {
    pub fn new(key: &str, title: &str, columns: &[(&str, &str, Unit)]) -> Table {
        Table {
            key: key.into(),
            title: title.into(),
            columns: columns
                .iter()
                .map(|(k, l, u)| Column {
                    key: (*k).into(),
                    label: (*l).into(),
                    unit: *u,
                })
                .collect(),
            rows: Vec::new(),
        }
    }

    /// Adds a row; panics if the cell count does not match the columns,
    /// which is a programming error.
    pub fn push(&mut self, key: &str, label: &str, cells: Vec<Cell>) {
        assert_eq!(
            cells.len(),
            self.columns.len(),
            "row {key} of table {} has {} cells for {} columns",
            self.key,
            cells.len(),
            self.columns.len()
        );
        // A difference that rounds to nothing can carry a minus sign
        // (`-0.0`), which prints as "-0". A table holds plain zero.
        let cells = cells
            .into_iter()
            .map(|c| match c {
                // `-0.0 == 0.0` is true, so both signs of zero become `0.0`.
                Cell::Number(v) => Cell::Number(if v == 0.0 { 0.0 } else { v }),
                other => other,
            })
            .collect();
        self.rows.push(Row {
            key: key.into(),
            label: label.into(),
            cells,
        });
    }

    pub fn row(&self, key: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.key == key)
    }

    pub fn cell(&self, row: &str, column: &str) -> Option<&Cell> {
        let c = self.columns.iter().position(|x| x.key == column)?;
        // A deserialized earlier report can have a truncated row even
        // though Table::push enforces the column count for new tables.
        self.row(row)?.cells.get(c)
    }

    /// The number in a cell, if there is one.
    pub fn value(&self, row: &str, column: &str) -> Option<f64> {
        self.cell(row, column).and_then(Cell::num)
    }
}

/// A dataset a comparison used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceNote {
    pub dataset: String,
    pub publisher: String,
    /// Data year or span, for example `2020 to 2024`.
    pub vintage: String,
    /// How the data were obtained or filtered, in plain language.
    pub detail: String,
}

/// One comparison for the reality-check panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub key: String,
    pub title: String,
    /// [`UNCALIBRATED_LABEL`], or the run's own label when its constants
    /// were adjusted to local data ([`crate::check::mark_targets`]).
    pub model_label: String,
    /// Plain sentences with the main numbers.
    pub summary: Vec<String>,
    pub tables: Vec<Table>,
    /// How the model and the observed data differ in definition, and other
    /// limits the planner must see.
    pub notes: Vec<String>,
    pub sources: Vec<SourceNote>,
    /// Published ranges that apply, each with its document, table, and page.
    pub guidelines: Vec<Guideline>,
    /// Set when the run adjusted the model's constants to match this
    /// comparison's observed values: what was matched, in a sentence. A
    /// match is then expected and says nothing about the model, so the app
    /// shows the comparison as a target, not as a check
    /// ([`crate::check::mark_targets`]). Absent in a run with borrowed
    /// coefficients alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

impl Comparison {
    pub fn new(key: &str, title: &str) -> Comparison {
        Comparison {
            key: key.into(),
            title: title.into(),
            model_label: UNCALIBRATED_LABEL.into(),
            summary: Vec::new(),
            tables: Vec::new(),
            notes: Vec::new(),
            sources: Vec::new(),
            guidelines: Vec::new(),
            target: None,
        }
    }

    pub fn table(&self, key: &str) -> Option<&Table> {
        self.tables.iter().find(|t| t.key == key)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a comparison serializes")
    }
}

/// Formats a whole number with thousands separators.
pub fn thousands(v: f64) -> String {
    if !v.is_finite() {
        return "not available".into();
    }
    let neg = v < 0.0;
    let s = format!("{:.0}", v.abs());
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if neg { format!("-{out}") } else { out }
}

/// Formats a percentage with one decimal.
pub fn pct(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.1} percent")
    } else {
        "not available".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_lookup_and_formatting() {
        let mut t = Table::new("t", "T", &[("a", "A", Unit::Count), ("b", "B", Unit::Text)]);
        t.push(
            "r1",
            "Row 1",
            vec![Cell::Number(3.0), Cell::Text("x".into())],
        );
        t.push(
            "r2",
            "Row 2",
            vec![Cell::of(f64::NAN, "no data"), Cell::Missing("n".into())],
        );
        assert_eq!(t.value("r1", "a"), Some(3.0));
        assert_eq!(t.value("r2", "a"), None);
        assert_eq!(t.cell("r2", "a"), Some(&Cell::Missing("no data".into())));
        assert_eq!(t.value("r3", "a"), None);
        t.rows[0].cells.pop();
        assert!(t.cell("r1", "b").is_none());
        assert_eq!(thousands(1234567.4), "1,234,567");
        assert_eq!(thousands(-999.0), "-999");
        assert_eq!(thousands(1000.0), "1,000");
        assert_eq!(pct(12.345), "12.3 percent");
        let c = Comparison::new("k", "K");
        assert_eq!(c.model_label, UNCALIBRATED_LABEL);
        assert!(c.to_json().contains("\"key\": \"k\""));
    }

    #[test]
    fn a_table_holds_plain_zero_not_negative_zero() {
        let mut t = Table::new(
            "t",
            "T",
            &[("a", "A", Unit::Count), ("b", "B", Unit::Count)],
        );
        t.push("r", "R", vec![Cell::Number(-0.0), Cell::Number(-2.5)]);
        let zero = t.value("r", "a").unwrap();
        assert!(
            zero == 0.0 && zero.is_sign_positive(),
            "minus zero is stored as zero"
        );
        assert_eq!(
            t.value("r", "b"),
            Some(-2.5),
            "other negatives keep their sign"
        );
        let json = serde_json::to_string(&t).unwrap();
        assert!(!json.contains("-0.0"), "{json}");
    }

    #[test]
    #[should_panic(expected = "has 1 cells for 2 columns")]
    fn wrong_cell_count_panics() {
        let mut t = Table::new("t", "T", &[("a", "A", Unit::Count), ("b", "B", Unit::Text)]);
        t.push("r", "R", vec![Cell::Number(1.0)]);
    }
}

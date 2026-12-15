//! Reading spec CSV files as ActivitySim reads them.
//!
//! ActivitySim reads every spec with `pandas.read_csv(path, comment="#")`
//! (`core/assign.py:102`, `core/simulate.py:174`). With `comment="#"` a `#`
//! outside quotes ends the line's data; a line with no data left is skipped,
//! as are blank lines. Rows keep their position among the data lines that
//! remain, which is what the trace calls `spec_row`.

use std::path::Path;

use crate::error::{EvalError, Result};

/// A CSV file as text cells. An empty cell is `None` (pandas NaN).
#[derive(Clone, Debug, PartialEq)]
pub struct CsvTable {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

impl CsvTable {
    pub fn column_position(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|h| h == name)
    }

    /// Cell text, or `None` when empty or the row is short.
    pub fn cell(&self, row: usize, col: usize) -> Option<&str> {
        self.rows.get(row)?.get(col)?.as_deref()
    }
}

/// Parse CSV text with pandas' `comment="#"` rule.
pub fn parse_csv(text: &str) -> Result<CsvTable> {
    let records = split_records(text)?;
    let mut iter = records.into_iter();
    let headers = match iter.next() {
        Some(r) => r
            .into_iter()
            .map(|c| c.unwrap_or_default().trim().to_string())
            .collect(),
        None => return Err(EvalError::host("spec file has no header line")),
    };
    Ok(CsvTable {
        headers,
        rows: iter.collect(),
    })
}

pub fn read_csv(path: &Path) -> Result<CsvTable> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| EvalError::host(format!("cannot read {}: {e}", path.display())))?;
    parse_csv(&text)
}

/// Split into records of cells. Quotes may contain commas, `#`, doubled
/// quotes, and newlines. A record whose cells are all empty after the comment
/// is cut off is dropped, as pandas drops it.
fn split_records(text: &str) -> Result<Vec<Vec<Option<String>>>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = Vec::new();
    let mut cells: Vec<Option<String>> = Vec::new();
    let mut cell = String::new();
    let mut quoted_cell = false;
    let mut in_quotes = false;
    let mut in_comment = false;
    let mut chars = text.chars().peekable();
    let finish_cell = |cells: &mut Vec<Option<String>>, cell: &mut String, quoted: &mut bool| {
        if cell.is_empty() && !*quoted {
            cells.push(None);
        } else {
            cells.push(Some(std::mem::take(cell)));
        }
        *quoted = false;
    };
    while let Some(c) = chars.next() {
        if in_comment {
            if c == '\n' {
                in_comment = false;
                finish_cell(&mut cells, &mut cell, &mut quoted_cell);
                push_record(&mut out, std::mem::take(&mut cells));
            }
            continue;
        }
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cell.push(c);
            }
            continue;
        }
        match c {
            '"' => {
                in_quotes = true;
                quoted_cell = true;
            }
            ',' => finish_cell(&mut cells, &mut cell, &mut quoted_cell),
            '#' => in_comment = true,
            '\r' => {}
            '\n' => {
                finish_cell(&mut cells, &mut cell, &mut quoted_cell);
                push_record(&mut out, std::mem::take(&mut cells));
            }
            _ => cell.push(c),
        }
    }
    if in_quotes {
        return Err(EvalError::host("unterminated quoted cell in CSV"));
    }
    if !cell.is_empty() || quoted_cell || !cells.is_empty() {
        finish_cell(&mut cells, &mut cell, &mut quoted_cell);
        push_record(&mut out, cells);
    }
    Ok(out)
}

fn push_record(out: &mut Vec<Vec<Option<String>>>, cells: Vec<Option<String>>) {
    // pandas skips lines that are blank or only a comment. A line of empty
    // cells such as ",," is data, but one that is entirely whitespace is not.
    let blank = cells.len() == 1 && cells[0].as_deref().is_none_or(|s| s.trim().is_empty());
    if !blank {
        out.push(cells);
    }
}

/// One row of an annotation (assignment) spec.
#[derive(Clone, Debug, PartialEq)]
pub struct AssignRow {
    /// 0-based position among data rows.
    pub spec_row: usize,
    pub target: String,
    pub expression: String,
}

/// Read an annotation spec (`Description,Target,Expression`). Targets and
/// expressions are stripped (`core/assign.py:151-152`).
pub fn assignment_rows(table: &CsvTable) -> Result<Vec<AssignRow>> {
    let t = table
        .column_position("Target")
        .ok_or_else(|| EvalError::host("assignment spec has no Target column"))?;
    let e = table
        .column_position("Expression")
        .ok_or_else(|| EvalError::host("assignment spec has no Expression column"))?;
    let mut rows = Vec::new();
    for i in 0..table.rows.len() {
        rows.push(AssignRow {
            spec_row: i,
            target: table.cell(i, t).unwrap_or("").trim().to_string(),
            expression: table.cell(i, e).unwrap_or("").trim().to_string(),
        });
    }
    Ok(rows)
}

/// One row of a simulate or interaction spec.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelRow {
    pub spec_row: usize,
    pub label: Option<String>,
    pub expression: String,
    /// One cell per alternative column, as written (a coefficient name, a
    /// number, or an expression such as `2 * coef_x`); empty cells are `None`.
    pub coefficients: Vec<Option<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelSpec {
    pub alternatives: Vec<String>,
    pub rows: Vec<ModelRow>,
}

/// Read a simulate or interaction spec as `read_model_spec` does
/// (`core/simulate.py:134-194`): rows without an expression are dropped, the
/// Description column is ignored, and `Label` is kept when present.
pub fn model_spec(table: &CsvTable) -> Result<ModelSpec> {
    let e = table
        .column_position("Expression")
        .ok_or_else(|| EvalError::host("model spec has no Expression column"))?;
    let label = table.column_position("Label");
    let desc = table.column_position("Description");
    let alt_cols: Vec<usize> = (0..table.headers.len())
        .filter(|&c| c != e && Some(c) != label && Some(c) != desc)
        .collect();
    let mut rows = Vec::new();
    for i in 0..table.rows.len() {
        let Some(expr) = table.cell(i, e) else {
            continue;
        };
        rows.push(ModelRow {
            spec_row: i,
            label: label.and_then(|l| table.cell(i, l)).map(str::to_string),
            expression: expr.trim().to_string(),
            coefficients: alt_cols
                .iter()
                .map(|&c| table.cell(i, c).map(str::to_string))
                .collect(),
        });
    }
    Ok(ModelSpec {
        alternatives: alt_cols.iter().map(|&c| table.headers[c].clone()).collect(),
        rows,
    })
}

/// The kind of a simulate or interaction row, from its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowForm<'a> {
    /// `@expr`: Python `eval`.
    Python(&'a str),
    /// No `@`: `pandas.eval` (numexpr).
    Pandas(&'a str),
    /// `_name@expr` (interaction specs): a temporary, Python `eval`.
    Temp {
        target: &'a str,
        expression: &'a str,
    },
}

/// Classify a row as `core/simulate.py:723-728` and
/// `core/interaction_simulate.py:291-307` do.
pub fn row_form(expression: &str, allow_temps: bool) -> RowForm<'_> {
    if allow_temps
        && expression.starts_with('_')
        && let Some(at) = expression.find('@')
    {
        return RowForm::Temp {
            target: &expression[..at],
            expression: &expression[at + 1..],
        };
    }
    match expression.strip_prefix('@') {
        Some(rest) => RowForm::Python(rest),
        None => RowForm::Pandas(expression),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_quotes_and_blank_lines() {
        let text = "Description,Target,Expression\n#,, a comment\n\nx,a,\"f(1, 2)\"\n,b,c # trailing\n,,\n \n,c,\"'#' in s\"\n";
        let t = parse_csv(text).unwrap();
        assert_eq!(t.headers, ["Description", "Target", "Expression"]);
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.cell(0, 2), Some("f(1, 2)"));
        assert_eq!(t.cell(1, 2), Some("c "));
        assert_eq!(t.cell(2, 1), None);
        assert_eq!(t.cell(3, 2), Some("'#' in s"));
    }

    #[test]
    fn row_forms() {
        assert_eq!(row_form("@df.x", true), RowForm::Python("df.x"));
        assert_eq!(row_form("x > 1", true), RowForm::Pandas("x > 1"));
        assert_eq!(
            row_form("_DIST@skims['DIST']", true),
            RowForm::Temp {
                target: "_DIST",
                expression: "skims['DIST']"
            }
        );
        assert_eq!(row_form("_x@y", false), RowForm::Pandas("_x@y"));
    }
}

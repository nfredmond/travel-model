//! Spec, coefficient, and coefficient template files, and the float32
//! coefficient matrix that the utility code multiplies by.
//!
//! Three spec layouts, all read with pandas' rules (see `pandas_csv`):
//!
//! - **simulate** (`simulate.read_model_spec`, `core/simulate.py:134`):
//!   Description, optional Label, Expression, then one column per alternative
//!   or segment. Rows with no expression are dropped, repeated expressions get
//!   " # (2)", " # (3)", ... appended, and empty cells become 0.
//! - **interaction**: the same file layout and reader. An expression of the
//!   form `_name@expr` assigns a temporary instead of adding a utility term
//!   (`core/interaction_simulate.py:291-307`).
//! - **annotation** (`assign.read_assignment_spec`, `core/assign.py:66`):
//!   Description, Target, Expression; every row kept, targets and expressions
//!   stripped of surrounding whitespace, and "None" kept as text.

use std::path::Path;

use crate::coef_expr::{self, Num};
use crate::error::{Error, Result, bail};
use crate::pandas_csv::{self, ASSIGNMENT_NA, Cell, CsvColumn, CsvFrame, CsvOptions};

/// `simulate_consts.py`
pub const SPEC_DESCRIPTION_NAME: &str = "Description";
pub const SPEC_EXPRESSION_NAME: &str = "Expression";
pub const SPEC_LABEL_NAME: &str = "Label";

/// One row of a simulate or interaction spec.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecRow {
    /// 0-based position among the file's data rows as `pd.read_csv(comment="#")`
    /// returns them, before rows without an expression are dropped.
    pub file_row: usize,
    /// The expression as ActivitySim indexes it, with " # (n)" appended to
    /// the n-th repeat of an expression.
    pub expression: String,
    /// The Label cell, if the file has a Label column. An empty label is the
    /// integer 0 after `fillna(0)`.
    pub label: Option<Cell>,
}

impl SpecRow {
    /// For an interaction spec: the temporary this row assigns, if the
    /// expression has the form `_name@expr`.
    pub fn temp_target(&self) -> Option<&str> {
        let e = &self.expression;
        if e.starts_with('_') {
            e.find('@').map(|i| &e[..i])
        } else {
            None
        }
    }

    /// Whether the expression is evaluated with Python `eval` (leading '@' or
    /// an interaction temporary) rather than `pandas.eval`.
    pub fn is_python(&self) -> bool {
        self.expression.starts_with('@') || self.temp_target().is_some()
    }

    /// The label as text, as the trace records it.
    pub fn label_text(&self) -> Option<String> {
        self.label.as_ref().map(cell_text)
    }
}

/// Text of a cell, as Python's `str()` prints it (floats in repr form).
pub fn cell_text(c: &Cell) -> String {
    match c {
        Cell::Str(s) => s.clone(),
        Cell::Int(i) => i.to_string(),
        Cell::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Cell::Float(f) => python_float_repr(*f),
    }
}

/// Python's `repr(float)`: shortest round-trip digits, with Python's choice
/// between positional and exponent form.
pub fn python_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    // Rust's `{:e}` gives the shortest round-trip digits as d.ddde<exp>.
    let s = format!("{:e}", f.abs());
    let (mant, exp) = s.split_once('e').expect("exponent form");
    let exp: i32 = exp.parse().expect("exponent");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let sign = if f < 0.0 { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let n = digits.len() as i32;
        let body = if exp >= 0 {
            if n > exp + 1 {
                format!(
                    "{}.{}",
                    &digits[..(exp + 1) as usize],
                    &digits[(exp + 1) as usize..]
                )
            } else {
                format!("{}{}.0", digits, "0".repeat((exp + 1 - n) as usize))
            }
        } else {
            format!("0.{}{}", "0".repeat((-exp - 1) as usize), digits)
        };
        format!("{sign}{body}")
    } else {
        let m = if digits.len() > 1 {
            format!("{}.{}", &digits[..1], &digits[1..])
        } else {
            digits.clone()
        };
        format!(
            "{sign}{m}e{}{:02}",
            if exp < 0 { "-" } else { "+" },
            exp.abs()
        )
    }
}

/// A simulate or interaction spec as `read_model_spec` returns it.
#[derive(Clone, Debug)]
pub struct Spec {
    /// File name as found in the config folders.
    pub file: String,
    pub rows: Vec<SpecRow>,
    /// Coefficient columns (alternatives or segments), in file order.
    pub columns: Vec<String>,
    /// `cells[row][column]` after `fillna(0)`.
    pub cells: Vec<Vec<Cell>>,
    pub has_label: bool,
}

/// `uniquify_key` with template "{} # ({})" (`core/assign.py:18`,
/// `core/simulate.py:96`): the second "x" becomes "x # (2)".
fn uniquify(expressions: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::with_capacity(expressions.len());
    for e in expressions {
        let mut n = 1;
        let mut key = e.clone();
        while seen.contains(&key) {
            n += 1;
            key = format!("{e} # ({n})");
        }
        seen.push(key);
    }
    seen
}

/// A text column, refusing anything pandas would not read as strings.
fn text_column<'a>(
    frame: &'a CsvFrame,
    name: &str,
    file: &str,
) -> Result<Option<&'a Vec<Option<String>>>> {
    match frame.column(name) {
        None => Ok(None),
        Some(CsvColumn::Str(v)) => Ok(Some(v)),
        Some(other) => bail!(
            "{file}: column '{name}' is {} in pandas, not text, which this reader does not support",
            other.dtype_name()
        ),
    }
}

impl Spec {
    /// Parse spec text (`read_model_spec`).
    pub fn parse(file: &str, text: &str) -> Result<Spec> {
        let frame =
            pandas_csv::read_str(text, CsvOptions::default()).map_err(|e| e.context(file))?;
        let Some(expr_col) = text_column(&frame, SPEC_EXPRESSION_NAME, file)? else {
            bail!("{file}: no '{SPEC_EXPRESSION_NAME}' column");
        };
        let label_pos = frame.position(SPEC_LABEL_NAME);
        let columns: Vec<String> = frame
            .names
            .iter()
            .filter(|n| {
                *n != SPEC_DESCRIPTION_NAME && *n != SPEC_EXPRESSION_NAME && *n != SPEC_LABEL_NAME
            })
            .cloned()
            .collect();
        let col_pos: Vec<usize> = columns
            .iter()
            .map(|c| frame.position(c).expect("column"))
            .collect();
        let kept: Vec<usize> = (0..frame.len())
            .filter(|&r| expr_col[r].is_some())
            .collect();
        let expressions: Vec<String> = kept
            .iter()
            .map(|&r| expr_col[r].clone().expect("kept"))
            .collect();
        let unique = uniquify(&expressions);
        let fill = |c: Cell| if c.is_nan() { Cell::Int(0) } else { c };
        let mut rows = Vec::with_capacity(kept.len());
        let mut cells = Vec::with_capacity(kept.len());
        for (k, &r) in kept.iter().enumerate() {
            rows.push(SpecRow {
                file_row: r,
                expression: unique[k].clone(),
                label: label_pos.map(|p| fill(frame.columns[p].cell(r))),
            });
            cells.push(
                col_pos
                    .iter()
                    .map(|&p| fill(frame.columns[p].cell(r)))
                    .collect(),
            );
        }
        Ok(Spec {
            file: file.to_string(),
            rows,
            columns,
            cells,
            has_label: label_pos.is_some(),
        })
    }

    pub fn read(path: &Path) -> Result<Spec> {
        let text = crate::error::read_text(path)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        Spec::parse(&name, &text)
    }

    /// Keep only the named columns, in the order given (`spec[[segment]]`).
    pub fn select_columns(&self, names: &[&str]) -> Result<Spec> {
        let mut pos = Vec::with_capacity(names.len());
        for n in names {
            match self.columns.iter().position(|c| c == n) {
                Some(p) => pos.push(p),
                None => bail!("{}: no column '{n}' (have {:?})", self.file, self.columns),
            }
        }
        Ok(Spec {
            file: self.file.clone(),
            rows: self.rows.clone(),
            columns: names.iter().map(|s| s.to_string()).collect(),
            cells: self
                .cells
                .iter()
                .map(|row| pos.iter().map(|&p| row[p].clone()).collect())
                .collect(),
            has_label: self.has_label,
        })
    }

    /// `spec_for_segment` (`core/simulate.py:250`): a spec with several
    /// columns keeps only `segment`; a one-column spec is used as is (its
    /// column must be named "coefficient" or `segment`).
    pub fn for_segment(&self, segment: &str) -> Result<Spec> {
        if self.columns.len() > 1 {
            self.select_columns(&[segment])
        } else if self
            .columns
            .first()
            .is_some_and(|c| c == "coefficient" || c == segment)
        {
            Ok(self.clone())
        } else {
            bail!(
                "{}: single column {:?} is neither 'coefficient' nor '{segment}'",
                self.file,
                self.columns
            )
        }
    }

    /// `eval_coefficients` (`core/simulate.py:530`): evaluate every cell with
    /// the coefficients, cast to float32 (`:550`), and drop rows that are zero
    /// in every column unless `keep_zero_rows` (ActivitySim keeps them when
    /// sharrow is on or in estimation mode, `:553-566`).
    pub fn eval_coefficients(
        &self,
        coefficients: &Coefficients,
        keep_zero_rows: bool,
    ) -> Result<CoefficientMatrix> {
        let lookup = |name: &str| coefficients.get(name);
        let mut rows = Vec::new();
        let mut values = Vec::new();
        for (row, cells) in self.rows.iter().zip(&self.cells) {
            let mut out = Vec::with_capacity(cells.len());
            for (j, cell) in cells.iter().enumerate() {
                let v = eval_cell(cell, &lookup).map_err(|e| {
                    e.context(format!(
                        "{} row {} ({}) column '{}'",
                        self.file, row.file_row, row.expression, self.columns[j]
                    ))
                })?;
                out.push(v);
            }
            // (spec == 0).all(axis=1); -0.0 == 0 and NaN != 0, as in NumPy.
            if keep_zero_rows || out.iter().any(|&v| v != 0.0) {
                rows.push(row.clone());
                values.push(out);
            }
        }
        Ok(CoefficientMatrix {
            file: self.file.clone(),
            rows,
            columns: self.columns.clone(),
            values,
        })
    }
}

/// `eval(str(x), {}, coefficients)` then `.astype(np.float32)`.
pub fn eval_cell(cell: &Cell, lookup: &dyn Fn(&str) -> Option<f64>) -> Result<f32> {
    let num = match cell {
        // str(float) round-trips, so eval(str(x)) is x itself.
        Cell::Float(f) => Num::Float(*f),
        Cell::Int(i) => Num::Int(i128::from(*i)),
        Cell::Bool(b) => Num::Int(i128::from(*b)),
        Cell::Str(s) => coef_expr::eval(s, lookup)?,
    };
    // A Series of Python ints and floats becomes float64, then float32.
    Ok(num.as_f64() as f32)
}

/// The coefficients as the utility code uses them: kept rows, columns, and
/// `values[row][column]` as float32.
#[derive(Clone, Debug)]
pub struct CoefficientMatrix {
    pub file: String,
    pub rows: Vec<SpecRow>,
    pub columns: Vec<String>,
    pub values: Vec<Vec<f32>>,
}

/// A coefficients file (`read_model_coefficients`, `core/simulate.py:199`):
/// `coefficient_name` to `value`, in file order.
#[derive(Clone, Debug, Default)]
pub struct Coefficients {
    pub names: Vec<String>,
    pub values: Vec<f64>,
    /// The `constrain` column, if present (estimation only).
    pub constrain: Option<Vec<Cell>>,
}

impl Coefficients {
    pub fn parse(file: &str, text: &str) -> Result<Coefficients> {
        let frame =
            pandas_csv::read_str(text, CsvOptions::default()).map_err(|e| e.context(file))?;
        let Some(names) = text_column(&frame, "coefficient_name", file)? else {
            bail!("{file}: no 'coefficient_name' column");
        };
        let mut out = Vec::with_capacity(names.len());
        for (i, n) in names.iter().enumerate() {
            match n {
                Some(n) => out.push(n.clone()),
                None => bail!("{file}: data row {i} has no coefficient_name"),
            }
        }
        for (i, n) in out.iter().enumerate() {
            if out[..i].contains(n) {
                bail!("duplicate coefficients in {file}: {n}");
            }
        }
        let values = match frame.column("value") {
            Some(CsvColumn::Float(v)) => v.clone(),
            Some(CsvColumn::Int(v)) => v.iter().map(|&x| x as f64).collect(),
            Some(other) => bail!(
                "{file}: 'value' column is {} in pandas, not numeric",
                other.dtype_name()
            ),
            None => bail!("{file}: no 'value' column"),
        };
        if let Some(i) = values.iter().position(|v| v.is_nan()) {
            bail!("null coefficients in {file}: {}", out[i]);
        }
        let constrain = frame
            .column("constrain")
            .map(|c| (0..c.len()).map(|r| c.cell(r)).collect());
        Ok(Coefficients {
            names: out,
            values,
            constrain,
        })
    }

    pub fn read(path: &Path) -> Result<Coefficients> {
        let text = crate::error::read_text(path)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        Coefficients::parse(&name, &text)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<f64> {
        self.names
            .iter()
            .position(|n| n == name)
            .map(|i| self.values[i])
    }

    /// Build from name and value pairs (for example a segment's coefficients).
    pub fn from_pairs(pairs: Vec<(String, f64)>) -> Coefficients {
        let (names, values) = pairs.into_iter().unzip();
        Coefficients {
            names,
            values,
            constrain: None,
        }
    }
}

/// A coefficient template (`read_model_coefficient_template`,
/// `core/simulate.py:318`): generic names down the side, one column per
/// segment, each cell naming a coefficient. An empty cell means the generic
/// name itself.
#[derive(Clone, Debug)]
pub struct CoefficientTemplate {
    pub file: String,
    pub names: Vec<String>,
    pub segments: Vec<String>,
    /// `cells[row][segment]`.
    pub cells: Vec<Vec<String>>,
}

impl CoefficientTemplate {
    pub fn parse(file: &str, text: &str) -> Result<CoefficientTemplate> {
        let frame =
            pandas_csv::read_str(text, CsvOptions::default()).map_err(|e| e.context(file))?;
        let Some(names) = text_column(&frame, "coefficient_name", file)? else {
            bail!("{file}: no 'coefficient_name' column");
        };
        let names: Vec<String> = names
            .iter()
            .map(|n| n.clone().unwrap_or_default())
            .collect();
        for (i, n) in names.iter().enumerate() {
            if names[..i].contains(n) {
                bail!("duplicate coefficient names in {file}: {n}");
            }
        }
        let segments: Vec<String> = frame
            .names
            .iter()
            .filter(|n| *n != "coefficient_name")
            .cloned()
            .collect();
        let mut cells = vec![Vec::with_capacity(segments.len()); names.len()];
        for seg in &segments {
            let col = frame.column(seg).expect("segment column");
            for (r, row) in cells.iter_mut().enumerate() {
                let text = match col.cell(r) {
                    Cell::Float(f) if f.is_nan() => names[r].clone(),
                    Cell::Str(s) => s,
                    other => bail!(
                        "{file}: segment '{seg}' row {r} holds {other:?}, not a coefficient name"
                    ),
                };
                row.push(text);
            }
        }
        Ok(CoefficientTemplate {
            file: file.to_string(),
            names,
            segments,
            cells,
        })
    }

    pub fn read(path: &Path) -> Result<CoefficientTemplate> {
        let text = crate::error::read_text(path)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        CoefficientTemplate::parse(&name, &text)
    }

    /// `get_segment_coefficients` (`core/simulate.py:385`, non-legacy branch):
    /// each generic name mapped to the value of the coefficient the segment's
    /// column names.
    pub fn segment_coefficients(
        &self,
        coefficients: &Coefficients,
        segment: &str,
    ) -> Result<Coefficients> {
        let Some(j) = self.segments.iter().position(|s| s == segment) else {
            bail!(
                "{}: no segment '{segment}' (have {:?})",
                self.file,
                self.segments
            );
        };
        let mut pairs = Vec::with_capacity(self.names.len());
        for (r, name) in self.names.iter().enumerate() {
            let target = &self.cells[r][j];
            match coefficients.get(target) {
                Some(v) => pairs.push((name.clone(), v)),
                None => bail!(
                    "{}: segment '{segment}': coefficient '{target}' for '{name}' is not in the coefficients file",
                    self.file
                ),
            }
        }
        Ok(Coefficients::from_pairs(pairs))
    }
}

/// One row of an annotation (assignment) spec.
#[derive(Clone, Debug, PartialEq)]
pub struct AssignmentRow {
    pub description: Option<String>,
    /// Stripped target; `None` if the cell was empty.
    pub target: Option<String>,
    /// Stripped expression; `None` if the cell was empty.
    pub expression: Option<String>,
}

impl AssignmentRow {
    /// `_name` targets are temporary columns; `_NAME` targets are temporary scalars.
    pub fn is_temp(&self) -> bool {
        self.target.as_deref().is_some_and(|t| t.starts_with('_'))
    }
}

/// An annotation spec (`read_assignment_spec`, `core/assign.py:66`).
#[derive(Clone, Debug)]
pub struct AssignmentSpec {
    pub file: String,
    pub rows: Vec<AssignmentRow>,
}

impl AssignmentSpec {
    pub fn parse(file: &str, text: &str) -> Result<AssignmentSpec> {
        let frame = pandas_csv::read_str(
            text,
            CsvOptions {
                na_values: &ASSIGNMENT_NA,
            },
        )
        .map_err(|e| e.context(file))?;
        let col = |name: &str| -> Result<Vec<Option<String>>> {
            match frame.column(name) {
                None => Ok(vec![None; frame.len()]),
                Some(CsvColumn::Str(v)) => Ok(v.clone()),
                Some(CsvColumn::Float(v)) if v.iter().all(|x| x.is_nan()) => {
                    Ok(vec![None; v.len()])
                }
                Some(other) => bail!(
                    "{file}: column '{name}' is {} in pandas; .str.strip() needs text",
                    other.dtype_name()
                ),
            }
        };
        if frame.column("Target").is_none() || frame.column("Expression").is_none() {
            bail!("{file}: an assignment spec needs Target and Expression columns");
        }
        let targets = col("Target")?;
        let expressions = col("Expression")?;
        let descriptions = col("Description")?;
        let strip = |s: &Option<String>| s.as_ref().map(|t| python_strip(t).to_string());
        let rows = (0..frame.len())
            .map(|r| AssignmentRow {
                description: descriptions[r].clone(),
                target: strip(&targets[r]),
                expression: strip(&expressions[r]),
            })
            .collect();
        Ok(AssignmentSpec {
            file: file.to_string(),
            rows,
        })
    }

    pub fn read(path: &Path) -> Result<AssignmentSpec> {
        let text = crate::error::read_text(path)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        AssignmentSpec::parse(&name, &text)
    }
}

/// Python's `str.strip()` with no argument (Unicode whitespace).
pub fn python_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// A nest in a nested logit model, with coefficients evaluated
/// (`eval_nest_coefficients`, `core/simulate.py:488`). Nest coefficients are
/// not cast to float32.
#[derive(Clone, Debug, PartialEq)]
pub struct Nest {
    pub name: String,
    pub coefficient: f64,
    pub alternatives: Vec<NestNode>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NestNode {
    Alternative(String),
    Nest(Nest),
}

impl Nest {
    /// Build from a `NESTS` setting, resolving coefficient names.
    pub fn from_value(v: &crate::yaml::Value, coefficients: &Coefficients) -> Result<Nest> {
        let m = v
            .as_map()
            .ok_or_else(|| Error::new("a nest must be a mapping"))?;
        let name = m
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::new("nest without a name"))?
            .to_string();
        let coefficient = match m.get("coefficient") {
            Some(crate::yaml::Value::Str(s)) => match crate::yaml::python_float(s.trim()) {
                // LogitNestSpec.prefer_float_to_str converts numeric text first.
                Some(f) => f,
                None => coefficients
                    .get(s)
                    .ok_or_else(|| Error::new(format!("{s} not in nest coefficients")))?,
            },
            Some(other) => other
                .as_f64()
                .ok_or_else(|| Error::new(format!("nest '{name}': bad coefficient {other:?}")))?,
            None => bail!("nest '{name}' has no coefficient"),
        };
        let alts = m
            .get("alternatives")
            .and_then(|v| v.as_seq())
            .ok_or_else(|| Error::new(format!("nest '{name}' has no alternatives")))?;
        let mut alternatives = Vec::with_capacity(alts.len());
        for a in alts {
            alternatives.push(match a {
                crate::yaml::Value::Str(s) => NestNode::Alternative(s.clone()),
                crate::yaml::Value::Map(_) => NestNode::Nest(Nest::from_value(a, coefficients)?),
                other => bail!("nest '{name}': alternative {other:?} is neither a name nor a nest"),
            });
        }
        Ok(Nest {
            name,
            coefficient,
            alternatives,
        })
    }

    /// Leaf alternative names, depth first.
    pub fn leaves(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for a in &self.alternatives {
            match a {
                NestNode::Alternative(s) => out.push(s.as_str()),
                NestNode::Nest(n) => out.extend(n.leaves()),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_repr_matches_python() {
        assert_eq!(python_float_repr(1.0), "1.0");
        assert_eq!(python_float_repr(-0.0152), "-0.0152");
        assert_eq!(python_float_repr(1e16), "1e+16");
        assert_eq!(python_float_repr(1234567890123456.0), "1234567890123456.0");
        assert_eq!(python_float_repr(0.0001), "0.0001");
        assert_eq!(python_float_repr(0.00001), "1e-05");
        assert_eq!(python_float_repr(-999.0), "-999.0");
        assert_eq!(python_float_repr(2.5e-7), "2.5e-07");
    }

    #[test]
    fn spec_reading_rules() {
        let text = "Label,Description,Expression,a,b\n\
                    l1,d,x == 1,coef_a,\n\
                    l2,d,,coef_a,coef_b\n\
                    l3,d,x == 1,2 * coef_a,0\n\
                    l4,d,y,0,0\n";
        let spec = Spec::parse("t.csv", text).unwrap();
        assert_eq!(spec.columns, ["a", "b"]);
        let exprs: Vec<_> = spec.rows.iter().map(|r| r.expression.as_str()).collect();
        assert_eq!(exprs, ["x == 1", "x == 1 # (2)", "y"]);
        assert_eq!(spec.rows[1].file_row, 2);
        let coefs =
            Coefficients::from_pairs(vec![("coef_a".into(), -0.0152), ("coef_b".into(), 1.0)]);
        let m = spec.eval_coefficients(&coefs, false).unwrap();
        assert_eq!(m.rows.len(), 2); // the all-zero row is dropped
        assert_eq!(m.values[0], [-0.0152f64 as f32, 0.0]);
        assert_eq!(m.values[1], [(2.0 * -0.0152f64) as f32, 0.0]);
        assert_eq!(spec.eval_coefficients(&coefs, true).unwrap().rows.len(), 3);
    }

    #[test]
    fn template_maps_segments() {
        let t = CoefficientTemplate::parse(
            "t.csv",
            "coefficient_name,work,school\ncoef_ivt,coef_ivt_work,\n",
        )
        .unwrap();
        let c = Coefficients::from_pairs(vec![
            ("coef_ivt_work".into(), -0.02),
            ("coef_ivt".into(), -0.01),
        ]);
        assert_eq!(
            t.segment_coefficients(&c, "work").unwrap().get("coef_ivt"),
            Some(-0.02)
        );
        assert_eq!(
            t.segment_coefficients(&c, "school")
                .unwrap()
                .get("coef_ivt"),
            Some(-0.01)
        );
        assert!(t.segment_coefficients(&c, "other").is_err());
    }

    #[test]
    fn assignment_spec_keeps_none_and_strips() {
        let s = AssignmentSpec::parse(
            "a.csv",
            "Description,Target,Expression\nd, _X ,  None \n,y,\n",
        )
        .unwrap();
        assert_eq!(s.rows[0].target.as_deref(), Some("_X"));
        assert_eq!(s.rows[0].expression.as_deref(), Some("None"));
        assert_eq!(s.rows[1].expression, None);
    }
}

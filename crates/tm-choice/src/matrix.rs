//! Row-major matrices: one row per chooser, one column per alternative.

use crate::error::ChoiceError;

/// A borrowed row-major matrix of float64 values (`rows * cols` values).
#[derive(Clone, Copy, Debug)]
pub struct MatrixRef<'a> {
    data: &'a [f64],
    rows: usize,
    cols: usize,
}

impl<'a> MatrixRef<'a> {
    /// Wrap a slice. Fails when `data.len() != rows * cols`.
    pub fn new(data: &'a [f64], rows: usize, cols: usize) -> Result<Self, ChoiceError> {
        if data.len() != rows * cols {
            return Err(ChoiceError::Shape {
                what: "matrix",
                expected: rows * cols,
                got: data.len(),
            });
        }
        Ok(MatrixRef { data, rows, cols })
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn data(&self) -> &'a [f64] {
        self.data
    }

    /// Row `i` as a slice.
    pub fn row(&self, i: usize) -> &'a [f64] {
        &self.data[i * self.cols..(i + 1) * self.cols]
    }
}

/// An owned row-major matrix whose columns carry names, as the nested logit
/// helpers return (pandas frames keyed by nest and alternative names).
#[derive(Clone, Debug, PartialEq)]
pub struct LabeledMatrix {
    /// Column names in column order.
    pub names: Vec<String>,
    /// Number of rows.
    pub rows: usize,
    /// `rows * names.len()` values, row-major.
    pub data: Vec<f64>,
}

impl LabeledMatrix {
    /// Position of a column by name. With repeated names, the first.
    pub fn position(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    /// Value at row `r` and column position `c`.
    pub fn at(&self, r: usize, c: usize) -> f64 {
        self.data[r * self.names.len() + c]
    }

    /// One column copied out, by name.
    pub fn column(&self, name: &str) -> Option<Vec<f64>> {
        let c = self.position(name)?;
        let n = self.names.len();
        Some((0..self.rows).map(|r| self.data[r * n + c]).collect())
    }

    /// A row-major copy of the named columns, in the order given
    /// (`df[[a, b, ...]]`).
    pub fn select(&self, names: &[String]) -> Result<Vec<f64>, ChoiceError> {
        let cols: Vec<usize> = names
            .iter()
            .map(|n| {
                self.position(n)
                    .ok_or_else(|| ChoiceError::MissingAlternative(n.clone()))
            })
            .collect::<Result<_, _>>()?;
        let n = self.names.len();
        let mut out = Vec::with_capacity(self.rows * cols.len());
        for r in 0..self.rows {
            for &c in &cols {
                out.push(self.data[r * n + c]);
            }
        }
        Ok(out)
    }
}

/// pandas `DataFrame.sum(axis=1)` with its default `skipna=True`: NaN values
/// count as zero, and a row of only NaN sums to zero. Terms are added left to
/// right.
pub fn pandas_row_sum(row: &[f64]) -> f64 {
    row.iter()
        .fold(0.0, |acc, &x| if x.is_nan() { acc } else { acc + x })
}

/// NumPy `arr.sum(axis=1)` for one row of a row-contiguous array: NaN
/// propagates, and the terms are added in NumPy's pairwise order (see
/// [`crate::numsum`]).
pub(crate) fn numpy_row_sum(row: &[f64]) -> f64 {
    crate::numsum::np_row_sum(row)
}

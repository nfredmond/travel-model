//! Reading ACS tables for the comparisons: categories found by their
//! published labels (not by position), sums across geographies and columns,
//! and margins of error for derived sums and proportions.
//!
//! MOE formulas are the Census Bureau's, from *Understanding and Using
//! American Community Survey Data: What All Data Users Need to Know* (2020),
//! chapter 8: formula (1) for a sum of estimates, printed p. 59, the square
//! root of the sum of squared MOEs; formula (6) for a proportion, printed p.
//! 63 to 64, `MOE(P) = sqrt(MOE(X)^2 - P^2 MOE(Y)^2) / Y`, with a plus sign
//! under the root when the value there is negative (p. 64). Read 2026-11-15
//! at <https://www.census.gov/content/dam/Census/library/publications/2020/acs/acs_general_handbook_2020.pdf>.
//! Summing MOEs this way treats the parts as independent, which the
//! handbook notes is an approximation.

use std::collections::BTreeMap;

use tm_data::acs::{AcsLevel, AcsRow, AcsTable};

use crate::model::{CheckError, Result};

/// An estimate with its 90 percent margin of error.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Est {
    pub value: f64,
    /// `NaN` when the MOE is not published (an annotation code).
    pub moe: f64,
}

impl Est {
    pub const ZERO: Est = Est {
        value: 0.0,
        moe: 0.0,
    };

    /// Sum with formula (1).
    pub fn plus(self, o: Est) -> Est {
        Est {
            value: self.value + o.value,
            moe: (self.moe * self.moe + o.moe * o.moe).sqrt(),
        }
    }

    /// Difference; the MOE uses formula (1) as for a sum.
    pub fn minus(self, o: Est) -> Est {
        Est {
            value: self.value - o.value,
            moe: (self.moe * self.moe + o.moe * o.moe).sqrt(),
        }
    }
}

/// Proportion `x / y` and its MOE (formula (6)), both as fractions.
pub fn proportion(x: Est, y: Est) -> (f64, f64) {
    if y.value <= 0.0 {
        return (f64::NAN, f64::NAN);
    }
    let p = x.value / y.value;
    let under = x.moe * x.moe - p * p * y.moe * y.moe;
    let under = if under < 0.0 {
        x.moe * x.moe + p * p * y.moe * y.moe
    } else {
        under
    };
    (p, under.sqrt() / y.value)
}

/// A published cell as an estimate. Negative values are Census annotation
/// codes, not data, and give `None`.
fn est_of(row: &AcsRow, i: usize) -> Option<Est> {
    let v = row.estimates[i].as_int()?;
    if v < 0 {
        return None;
    }
    let m = row.moes.get(i).and_then(|m| m.as_int()).filter(|m| *m >= 0);
    Some(Est {
        value: v as f64,
        moe: m.map_or(f64::NAN, |m| m as f64),
    })
}

/// Categories of a table, each a list of column positions to add, found by
/// a classifier on the column label. Columns the classifier leaves out are
/// not used. Errors when a required category matches no column.
pub fn categorize(
    t: &AcsTable,
    classify: &dyn Fn(&str) -> Option<String>,
    required: &[&str],
) -> Result<BTreeMap<String, Vec<usize>>> {
    let mut out: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, c) in t.columns.iter().enumerate() {
        if let Some(k) = classify(c.label.trim()) {
            out.entry(k).or_default().push(i);
        }
    }
    for r in required {
        if !out.contains_key(*r) {
            return Err(CheckError::Invalid(format!(
                "ACS table {} ({}) has no column for \"{r}\"; its labels may have changed",
                t.table_id,
                t.vintage.describe()
            )));
        }
    }
    Ok(out)
}

/// Sum of the given columns for one row. `None` if any cell is an
/// annotation code.
pub fn sum_cols(row: &AcsRow, cols: &[usize]) -> Option<Est> {
    let mut acc = Est::ZERO;
    for &i in cols {
        acc = acc.plus(est_of(row, i)?);
    }
    Some(acc)
}

/// Rows of the region: the county rows (`AcsLevel::County`).
pub fn county_rows(t: &AcsTable) -> Vec<&AcsRow> {
    t.rows_at(AcsLevel::County).collect()
}

/// Region total of columns, summing every county row.
pub fn region_sum(t: &AcsTable, cols: &[usize]) -> Result<Est> {
    let rows = county_rows(t);
    if rows.is_empty() {
        return Err(CheckError::Invalid(format!(
            "ACS table {} has no county rows",
            t.table_id
        )));
    }
    let mut acc = Est::ZERO;
    for r in rows {
        acc = acc.plus(sum_cols(r, cols).ok_or_else(|| {
            CheckError::Invalid(format!(
                "ACS table {} has an annotation code in county {}",
                t.table_id,
                r.geoid()
            ))
        })?);
    }
    Ok(acc)
}

/// Tract rows by 11-digit GEOID.
pub fn tract_rows(t: &AcsTable) -> BTreeMap<String, &AcsRow> {
    t.rows_at(AcsLevel::Tract)
        .map(|r| (r.geoid().to_string(), r))
        .collect()
}

/// A short description of a table for the sources list.
pub fn describe(t: &AcsTable) -> crate::report::SourceNote {
    crate::report::SourceNote {
        dataset: format!(
            "American Community Survey 5-year estimates, table {}: {}",
            t.table_id, t.title
        ),
        publisher: "U.S. Census Bureau".into(),
        vintage: t.vintage.describe(),
        detail: format!("Universe: {}. Obtained by: {}.", t.universe, t.obtained_by),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tm_data::acs::{AcsColumn, AcsValue};
    use tm_data::vintage::Vintage;

    /// A table with the given labels, county rows, and tract rows; values
    /// are (estimate, moe) per column.
    pub(crate) fn acs(id: &str, labels: &[&str], rows: &[(&str, Vec<(i64, i64)>)]) -> AcsTable {
        let mut rs: Vec<AcsRow> = rows
            .iter()
            .map(|(g, v)| AcsRow {
                geo_id: (*g).to_string(),
                estimates: v.iter().map(|x| AcsValue::Int(x.0)).collect(),
                moes: v.iter().map(|x| AcsValue::Int(x.1)).collect(),
            })
            .collect();
        rs.sort_by(|a, b| a.geo_id.cmp(&b.geo_id));
        AcsTable {
            table_id: id.into(),
            title: format!("Test {id}"),
            universe: "test universe".into(),
            vintage: Vintage::span(2020, 2024),
            columns: labels
                .iter()
                .enumerate()
                .map(|(i, l)| AcsColumn {
                    id: format!("{id}_{:03}", i + 1),
                    label: (*l).into(),
                    indent: 0,
                })
                .collect(),
            rows: rs,
            obtained_by: "test".into(),
        }
    }

    #[test]
    fn moe_formulas_match_the_handbook_examples() {
        // Handbook formula (1) as applied in Example 3: MOEs 391, 572, 459
        // give 831 (printed p. 64; the formula itself is on p. 59).
        let s = Est {
            value: 0.0,
            moe: 391.0,
        }
        .plus(Est {
            value: 0.0,
            moe: 572.0,
        })
        .plus(Est {
            value: 0.0,
            moe: 459.0,
        });
        assert_eq!(s.moe.round(), 831.0);
        // Formula (6) example: 203,119 +/- 5,070 of 630,498 +/- 831 gives
        // 32.2 percent +/- 0.8 percent (pp. 63 to 64).
        let (p, m) = proportion(
            Est {
                value: 203_119.0,
                moe: 5_070.0,
            },
            Est {
                value: 630_498.0,
                moe: 831.0,
            },
        );
        assert_eq!((p * 1000.0).round(), 322.0);
        assert_eq!((m * 1000.0).round(), 8.0);
        // Exact value of formula (6) with the minus sign: 50 +/- 10 of
        // 100 +/- 5 gives sqrt(100 - 0.25 x 25) / 100.
        let (_, m1) = proportion(
            Est {
                value: 50.0,
                moe: 10.0,
            },
            Est {
                value: 100.0,
                moe: 5.0,
            },
        );
        assert_eq!(m1, 93.75f64.sqrt() / 100.0);
        // A negative radicand switches to the plus sign.
        let (_, m2) = proportion(
            Est {
                value: 50.0,
                moe: 1.0,
            },
            Est {
                value: 100.0,
                moe: 10.0,
            },
        );
        assert!((m2 - (1.0f64 + 0.25 * 100.0).sqrt() / 100.0).abs() < 1e-12);
        assert!(proportion(Est::ZERO, Est::ZERO).0.is_nan());
    }

    #[test]
    fn categories_and_annotation_codes() {
        let t = acs(
            "B1",
            &[
                "Total:",
                "Owner:",
                "No vehicle available",
                "Renter:",
                "No vehicle available",
            ],
            &[
                (
                    "0500000US50007",
                    vec![(10, 1), (6, 1), (2, 1), (4, 1), (1, 1)],
                ),
                (
                    "1400000US50007000100",
                    vec![(10, 1), (6, 1), (-666666666, -222222222), (4, 1), (1, 1)],
                ),
            ],
        );
        let cats = categorize(
            &t,
            &|l| l.starts_with("No vehicle").then(|| "0".to_string()),
            &["0"],
        )
        .unwrap();
        assert_eq!(cats["0"], vec![2, 4]);
        assert_eq!(region_sum(&t, &cats["0"]).unwrap().value, 3.0);
        let tr = tract_rows(&t);
        assert!(sum_cols(tr["50007000100"], &cats["0"]).is_none());
        assert!(categorize(&t, &|_| None, &["0"]).is_err());
    }
}

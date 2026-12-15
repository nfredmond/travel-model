//! The CDAP interaction specs, built in code from the interaction
//! coefficients file (`abm/models/util/cdap.py:242-549`).
//!
//! `cdap_interaction_coefficients.csv` lists, for an activity (M, N, H) and
//! a set of person types written in increasing order (`13`), the
//! coefficient to add when those household members all do that activity.
//! Stars instead of person types (`***`) mean "every member of a household
//! of exactly that size". [`InteractionCoefficients::read`] maps the
//! coefficient names to values and adds the cardinality and slug columns
//! (`preprocess_interaction_coefficients`), and [`build_cdap_spec`] turns
//! the rules into a simulate spec for one household size
//! (`build_cdap_spec`).

use crate::config::{Coefficients, Config};
use crate::error::{Error, Result, bail};
use crate::pandas_csv::{Cell, CsvColumn};

/// CDAP chooses jointly for at most this many members of a household
/// (`cdap.py:29`); larger households use the size-5 spec.
pub const MAX_HHSIZE: usize = 5;

/// Interaction terms involve at most this many persons (`cdap.py:31`).
pub const MAX_INTERACTION_CARDINALITY: usize = 3;

/// One row of the preprocessed interaction coefficients table.
#[derive(Clone, Debug, PartialEq)]
pub struct InteractionCoefficient {
    /// `M`, `N`, or `H`.
    pub activity: String,
    /// The person types in increasing order (`"13"`), or empty for a
    /// wildcard (all members) rule.
    pub interaction_ptypes: String,
    /// Number of persons in the interaction: the length of the person-type
    /// text as read (`"***"` is 3).
    pub cardinality: usize,
    /// `activity * cardinality + interaction_ptypes` (`"MM13"`, `"HHH"`).
    pub slug: String,
    /// The coefficient value (float64).
    pub coefficient: f64,
}

/// The interaction coefficients after `cdap_simulate` resolves their names
/// (`abm/models/cdap.py:89-110`) and `preprocess_interaction_coefficients`
/// adds `cardinality` and `slug` (`cdap.py:242-289`).
#[derive(Clone, Debug, PartialEq)]
pub struct InteractionCoefficients {
    pub file: String,
    pub rows: Vec<InteractionCoefficient>,
}

/// A cell of the person-type column as `astype(str)` prints it.
fn ptypes_text(col: &CsvColumn, r: usize, file: &str) -> Result<String> {
    Ok(match col.cell(r) {
        Cell::Str(s) => s,
        Cell::Int(i) => i.to_string(),
        other => bail!(
            "{file}: interaction_ptypes in data row {r} is {other:?}; expected person types or stars"
        ),
    })
}

/// `pd.to_numeric(..., errors="coerce")` of a coefficient cell that did not
/// name a coefficient: a number stays a number, text is parsed as a number,
/// anything else is missing.
fn numeric(cell: &Cell) -> Option<f64> {
    match cell {
        Cell::Float(f) if !f.is_nan() => Some(*f),
        Cell::Int(i) => Some(*i as f64),
        Cell::Bool(b) => Some(f64::from(u8::from(*b))),
        Cell::Str(s) => crate::pandas_csv::precise_xstrtod(s.trim()),
        Cell::Float(_) => None,
    }
}

impl InteractionCoefficients {
    /// Read the interaction coefficients file (`pd.read_csv(comment="#")`),
    /// replace coefficient names with values from `coefficients`
    /// (`cdap.py:96-110`: names not found are kept and parsed as numbers;
    /// any that are still missing is an error), and preprocess.
    pub fn read(
        config: &Config,
        file_name: &str,
        coefficients: &Coefficients,
    ) -> Result<InteractionCoefficients> {
        let frame = config.csv(file_name)?;
        let col = |name: &str| -> Result<&CsvColumn> {
            frame
                .column(name)
                .ok_or_else(|| Error::new(format!("{file_name}: no '{name}' column")))
        };
        let activity = col("activity")?;
        let ptypes = col("interaction_ptypes")?;
        let coefficient = col("coefficient")?;
        let mut rows = Vec::with_capacity(frame.len());
        let mut bad = Vec::new();
        for r in 0..frame.len() {
            let act = match activity.cell(r) {
                Cell::Str(s) => s,
                other => format!("{other:?}"),
            };
            // cdap.py:269-274
            if !matches!(act.as_str(), "M" | "N" | "H") {
                bail!(
                    "Error in cdap_interaction_coefficients at row {r}. Expect only M, N, or H! (found '{act}')"
                );
            }
            let cell = coefficient.cell(r);
            // cdap.py:96-102: map names to values, keep the rest, coerce to numbers.
            let value = match &cell {
                Cell::Str(name) => coefficients.get(name).or_else(|| numeric(&cell)),
                other => numeric(other),
            };
            let Some(value) = value else {
                bad.push(format!("row {r}: {cell:?}"));
                continue;
            };
            // cdap.py:276-287
            let mut text = ptypes_text(ptypes, r, file_name)?;
            let cardinality = text.chars().count();
            if text == "*".repeat(cardinality) {
                text = String::new();
            }
            let slug = format!("{}{text}", act.repeat(cardinality));
            rows.push(InteractionCoefficient {
                activity: act,
                interaction_ptypes: text,
                cardinality,
                slug,
                coefficient: value,
            });
        }
        if !bad.is_empty() {
            bail!(
                "bad coefficients in INTERACTION_COEFFICIENTS {file_name}: {}",
                bad.join("; ")
            );
        }
        Ok(InteractionCoefficients {
            file: file_name.to_string(),
            rows,
        })
    }

    /// The coefficient for a slug: `set_index("slug")["coefficient"]
    /// .to_dict()` keeps the last row of a repeated slug (`cdap.py:532`).
    pub fn coefficient_for_slug(&self, slug: &str) -> Option<f64> {
        self.rows
            .iter()
            .rev()
            .find(|r| r.slug == slug)
            .map(|r| r.coefficient)
    }
}

/// The interaction spec for one household size, as `build_cdap_spec`
/// returns it: expressions (the spec's index, made unique) and one float64
/// coefficient per alternative.
#[derive(Clone, Debug, PartialEq)]
pub struct CdapSpec {
    pub hhsize: usize,
    /// `"".join(t) for t in itertools.product("HMN", repeat=hhsize)`.
    pub alternatives: Vec<String>,
    pub expressions: Vec<String>,
    /// `values[row][alternative]`.
    pub values: Vec<Vec<f64>>,
}

/// A spec cell while the spec is built: empty (NaN), the integer 1 of the
/// individual-utility rows, or a coefficient slug.
#[derive(Clone, Debug, PartialEq)]
enum Draft {
    Empty,
    One,
    Slug(String),
}

/// The alternatives for a household size: `itertools.product("HMN",
/// repeat=hhsize)`, the first member varying slowest (`cdap.py:418`).
pub fn alternatives(hhsize: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for _ in 0..hhsize {
        let mut next = Vec::with_capacity(out.len() * 3);
        for prefix in &out {
            for c in ['H', 'M', 'N'] {
                let mut s = prefix.clone();
                s.push(c);
                next.push(s);
            }
        }
        out = next;
    }
    out
}

/// `itertools.combinations(range(1, n + 1), k)` in its lexicographic order.
pub fn combinations(n: usize, k: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    if k > n {
        return out;
    }
    let mut idx: Vec<usize> = (1..=k).collect();
    loop {
        out.push(idx.clone());
        // Rightmost position that can still move up.
        let Some(i) = (0..k).rev().find(|&i| idx[i] < n - k + i + 1) else {
            return out;
        };
        idx[i] += 1;
        for j in i + 1..k {
            idx[j] = idx[j - 1] + 1;
        }
    }
}

/// `uniquify_spec_index` (`core/simulate.py:96-108`): the second
/// occurrence of `x` becomes `x # (2)`, the third `x # (3)`, and so on.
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

/// `build_cdap_spec` (`cdap.py:346-549`) without the joint-tour
/// alternatives. Sizes above [`MAX_HHSIZE`] use the size-5 spec (`:407`).
pub fn build_cdap_spec(coefficients: &InteractionCoefficients, hhsize: usize) -> Result<CdapSpec> {
    let hhsize = hhsize.min(MAX_HHSIZE);
    if hhsize < 2 {
        bail!("the CDAP interaction spec is for households of 2 or more, not {hhsize}");
    }
    let alts = alternatives(hhsize);
    let n_alts = alts.len();
    let alt_bytes: Vec<&[u8]> = alts.iter().map(|a| a.as_bytes()).collect();
    let mut expressions: Vec<String> = Vec::new();
    let mut cells: Vec<Vec<Draft>> = Vec::new();

    // cdap.py:440-450: one row per person and activity carrying that
    // person's individual utility into every pattern where they do it.
    for pnum in 1..=hhsize {
        for &activity in b"MNH" {
            expressions.push(format!("{}_p{pnum}", activity as char));
            cells.push(
                alt_bytes
                    .iter()
                    .map(|a| {
                        if a[pnum - 1] == activity {
                            Draft::One
                        } else {
                            Draft::Empty
                        }
                    })
                    .collect(),
            );
        }
    }

    // cdap.py:453-456: rules whose cardinality fits, in file order.
    for row in coefficients.rows.iter().filter(|r| r.cardinality <= hhsize) {
        // cdap.py:458-471: a wildcard rule applies when its slug is an
        // alternative, i.e. its cardinality equals the household size.
        if row.interaction_ptypes.is_empty() {
            if let Some(j) = alts.iter().position(|a| *a == row.slug) {
                let mut new = vec![Draft::Empty; n_alts];
                new[j] = Draft::Slug(row.slug.clone());
                expressions.push("1".to_string());
                cells.push(new);
            }
            continue;
        }
        // cdap.py:473-477
        if row.cardinality > MAX_INTERACTION_CARDINALITY {
            bail!(
                "Bad row cardinality {} for {}. Try checking that all interaction terms include 3 or fewer person types.",
                row.cardinality,
                row.slug
            );
        }
        let activity = row.activity.as_bytes()[0];
        // cdap.py:482: every combination of members, lexicographic.
        for tup in combinations(hhsize, row.cardinality) {
            // cdap.py:484-492
            let column = if row.cardinality == 1 {
                format!("ptype_p{}", tup[0])
            } else {
                tup.iter()
                    .map(|p| format!("p{p}"))
                    .collect::<Vec<_>>()
                    .join("_")
            };
            let expression = format!("{column}=={}", row.interaction_ptypes);
            // cdap.py:498-502: patterns where every member of the tuple does
            // the rule's activity.
            let columns: Vec<usize> = (0..n_alts)
                .filter(|&j| tup.iter().all(|&p| alt_bytes[j][p - 1] == activity))
                .collect();
            // cdap.py:507-516: rules with the same person types share a row;
            // a later rule overwrites the cells it names.
            let existing: Vec<usize> = (0..expressions.len())
                .filter(|&r| expressions[r] == expression)
                .collect();
            if existing.is_empty() {
                let mut new = vec![Draft::Empty; n_alts];
                for &j in &columns {
                    new[j] = Draft::Slug(row.slug.clone());
                }
                expressions.push(expression);
                cells.push(new);
            } else {
                for r in existing {
                    for &j in &columns {
                        cells[r][j] = Draft::Slug(row.slug.clone());
                    }
                }
            }
        }
    }

    // cdap.py:521
    let expressions = uniquify(&expressions);

    // cdap.py:532-534: `d.get(x, x or 0.0)` then `fillna(0)`: slugs become
    // their coefficients, the 1s stay, empty cells become 0.
    let mut values = Vec::with_capacity(cells.len());
    for row in &cells {
        let mut out = Vec::with_capacity(n_alts);
        for c in row {
            out.push(match c {
                Draft::Empty => 0.0,
                Draft::One => 1.0,
                Draft::Slug(s) => coefficients.coefficient_for_slug(s).ok_or_else(|| {
                    Error::new(format!(
                        "{}: no coefficient for slug {s}",
                        coefficients.file
                    ))
                })?,
            });
        }
        values.push(out);
    }
    Ok(CdapSpec {
        hhsize,
        alternatives: alts,
        expressions,
        values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternatives_follow_itertools_product() {
        assert_eq!(
            alternatives(2),
            ["HH", "HM", "HN", "MH", "MM", "MN", "NH", "NM", "NN"]
        );
        assert_eq!(alternatives(5).len(), 243);
        assert_eq!(alternatives(3)[5], "HMN");
    }

    #[test]
    fn combinations_follow_itertools() {
        assert_eq!(
            combinations(4, 2),
            vec![
                vec![1, 2],
                vec![1, 3],
                vec![1, 4],
                vec![2, 3],
                vec![2, 4],
                vec![3, 4]
            ]
        );
        assert_eq!(combinations(3, 3), vec![vec![1, 2, 3]]);
        assert_eq!(combinations(2, 3), Vec::<Vec<usize>>::new());
        assert_eq!(combinations(5, 3).len(), 10);
    }

    fn rule(activity: &str, ptypes: &str, coefficient: f64) -> InteractionCoefficient {
        let cardinality = ptypes.len();
        let text = if ptypes == "*".repeat(cardinality) {
            String::new()
        } else {
            ptypes.to_string()
        };
        InteractionCoefficient {
            activity: activity.into(),
            slug: format!("{}{text}", activity.repeat(cardinality)),
            interaction_ptypes: text,
            cardinality,
            coefficient,
        }
    }

    #[test]
    fn shared_rows_wildcards_and_duplicates() {
        let c = InteractionCoefficients {
            file: "t".into(),
            rows: vec![
                rule("H", "11", 0.5),
                rule("M", "11", 0.25),
                rule("M", "5", -999.0),
                rule("M", "**", 2.0),
                rule("N", "***", 3.0),
                rule("H", "***", 4.0),
            ],
        };
        let s = build_cdap_spec(&c, 2).unwrap();
        assert_eq!(
            s.expressions,
            [
                "M_p1",
                "N_p1",
                "H_p1",
                "M_p2",
                "N_p2",
                "H_p2",
                "p1_p2==11",
                "ptype_p1==5",
                "ptype_p2==5",
                "1"
            ]
        );
        // HH and MM share the p1_p2==11 row.
        assert_eq!(s.values[6][0], 0.5);
        assert_eq!(s.values[6][4], 0.25);
        assert_eq!(s.values[6][8], 0.0);
        // M for person 2: HM, MM, NM.
        assert_eq!(
            s.values[8],
            [0.0, -999.0, 0.0, 0.0, -999.0, 0.0, 0.0, -999.0, 0.0]
        );
        // The size-3 wildcard does not apply to size 2.
        assert_eq!(s.values[9][4], 2.0);
        let s3 = build_cdap_spec(&c, 3).unwrap();
        let ones: Vec<&String> = s3
            .expressions
            .iter()
            .filter(|e| e.starts_with('1'))
            .collect();
        assert_eq!(ones, ["1", "1 # (2)"]);
    }
}

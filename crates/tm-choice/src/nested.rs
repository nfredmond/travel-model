//! Nested logit: the nest tree, exponentiated utilities of leaves and nests,
//! conditional (nested) probabilities, base probabilities, and logsums.
//! Ported from ActivitySim 1.6.0 `core/logit.py` (`Nest`, `each_nest`,
//! `validate_nest_spec`) and `core/simulate.py` (`eval_nest_coefficients`,
//! `compute_nested_exp_utilities`, `compute_nested_probabilities`,
//! `compute_base_probabilities`, `eval_nl`, `eval_nl_logsums`).
//!
//! Nest coefficients stay float64; they are never narrowed to float32 as spec
//! coefficients are (`docs/dtype-census.md` section 4).

use std::collections::BTreeSet;

use tm_core::math;

use crate::error::{ChoiceError, FailedRows, FailureReason};
use crate::logit::{self, BAD_PROB_THRESHOLD, ProbsOptions};
use crate::matrix::{LabeledMatrix, MatrixRef, pandas_row_sum};

/// A nest coefficient as written in a model's YAML: a number, or the name of
/// a row in the coefficients file.
#[derive(Clone, Debug, PartialEq)]
pub enum Coefficient {
    Value(f64),
    Name(String),
}

impl Coefficient {
    /// `LogitNestSpec.prefer_float_to_str` (`core/configuration/logit.py:36-45`):
    /// text that parses as a float is a number, anything else a name.
    /// Python's `float()` also accepts digit-group underscores (`1_000`);
    /// this does not.
    pub fn from_text(text: &str) -> Coefficient {
        match text.trim().parse::<f64>() {
            Ok(v) => Coefficient::Value(v),
            Err(_) => Coefficient::Name(text.to_string()),
        }
    }
}

/// One entry in a nest's `alternatives` list: an elemental alternative (a
/// leaf, named by its utility column) or a nested nest.
#[derive(Clone, Debug, PartialEq)]
pub enum NestAlternative<C> {
    Leaf(String),
    Nest(NestTree<C>),
}

/// `LogitNestSpec` (`core/configuration/logit.py:14-45`): a named nest with a
/// logsum coefficient and its alternatives.
#[derive(Clone, Debug, PartialEq)]
pub struct NestTree<C> {
    pub name: String,
    pub coefficient: C,
    pub alternatives: Vec<NestAlternative<C>>,
}

/// A nest tree as read from configuration, coefficients possibly by name.
pub type RawNestSpec = NestTree<Coefficient>;

/// A nest tree with every coefficient a number. Build one with
/// [`NestSpec::new`] or [`RawNestSpec::resolve`], which both validate it.
#[derive(Clone, Debug, PartialEq)]
pub struct NestSpec {
    root: NestTree<f64>,
}

impl RawNestSpec {
    /// `simulate.eval_nest_coefficients` (`core/simulate.py:488-527`):
    /// replace named coefficients with values from `lookup`, then validate.
    pub fn resolve(&self, lookup: &impl Fn(&str) -> Option<f64>) -> Result<NestSpec, ChoiceError> {
        fn walk(
            t: &NestTree<Coefficient>,
            lookup: &impl Fn(&str) -> Option<f64>,
        ) -> Result<NestTree<f64>, ChoiceError> {
            let coefficient = match &t.coefficient {
                Coefficient::Value(v) => *v,
                Coefficient::Name(n) => {
                    lookup(n).ok_or_else(|| ChoiceError::UnknownNestCoefficient(n.clone()))?
                }
            };
            let alternatives = t
                .alternatives
                .iter()
                .map(|a| match a {
                    NestAlternative::Leaf(s) => Ok(NestAlternative::Leaf(s.clone())),
                    NestAlternative::Nest(sub) => walk(sub, lookup).map(NestAlternative::Nest),
                })
                .collect::<Result<_, _>>()?;
            Ok(NestTree {
                name: t.name.clone(),
                coefficient,
                alternatives,
            })
        }
        NestSpec::new(walk(self, lookup)?)
    }
}

/// One node or leaf of the tree as `each_nest` yields it (`core/logit.py:887-929`).
#[derive(Clone, Debug, PartialEq)]
pub struct Nest {
    pub name: String,
    /// Depth: the root is level 1.
    pub level: usize,
    /// A node's own coefficient; a leaf carries its parent's
    /// (`core/logit.py:1018`).
    pub coefficient: f64,
    /// Product of the coefficients from the root down to this node (a leaf
    /// takes its parent's product, `core/logit.py:1016`).
    pub product_of_coefficients: f64,
    /// Names from the root to this entry, both included.
    pub ancestors: Vec<String>,
    /// Child names for a node; `None` for a leaf.
    pub alternatives: Option<Vec<String>>,
}

impl Nest {
    pub fn is_leaf(&self) -> bool {
        self.alternatives.is_none()
    }
}

/// Which entries [`NestSpec::each_nest`] yields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NestKind {
    All,
    Leaf,
    Node,
}

impl NestSpec {
    /// Wrap a tree and run `validate_nest_spec` (`core/logit.py:932-948`):
    /// every name, leaf or node, must be unique.
    pub fn new(root: NestTree<f64>) -> Result<NestSpec, ChoiceError> {
        let spec = NestSpec { root };
        let mut seen = BTreeSet::new();
        let mut duplicates = Vec::new();
        for nest in spec.each_nest(NestKind::All, false) {
            if !seen.insert(nest.name.clone()) {
                duplicates.push(nest.name);
            }
        }
        if duplicates.is_empty() {
            Ok(spec)
        } else {
            Err(ChoiceError::DuplicateNests(duplicates))
        }
    }

    pub fn root(&self) -> &NestTree<f64> {
        &self.root
    }

    /// `each_nest` (`core/logit.py:951-1055`): pre-order (a node before its
    /// alternatives) or post-order (after them), filtered by kind.
    pub fn each_nest(&self, kind: NestKind, post_order: bool) -> Vec<Nest> {
        // The root's parent is `Nest()`: level 0, product 1, coefficient 0 (`:899-905`).
        let parent = Nest {
            name: String::new(),
            level: 0,
            coefficient: 0.0,
            product_of_coefficients: 1.0,
            ancestors: Vec::new(),
            alternatives: None,
        };
        let mut out = Vec::new();
        visit_node(&self.root, &parent, post_order, &mut out);
        out.retain(|n| match kind {
            NestKind::All => true,
            NestKind::Leaf => n.is_leaf(),
            NestKind::Node => !n.is_leaf(),
        });
        out
    }

    /// Leaf names in pre-order.
    pub fn leaves(&self) -> Vec<String> {
        self.each_nest(NestKind::Leaf, false)
            .into_iter()
            .map(|n| n.name)
            .collect()
    }
}

fn visit_node(t: &NestTree<f64>, parent: &Nest, post_order: bool, out: &mut Vec<Nest>) {
    let mut ancestors = parent.ancestors.clone();
    ancestors.push(t.name.clone());
    let nest = Nest {
        name: t.name.clone(),
        level: parent.level + 1,
        coefficient: t.coefficient,
        // core/logit.py:996: parent product times own coefficient.
        product_of_coefficients: parent.product_of_coefficients * t.coefficient,
        ancestors,
        alternatives: Some(
            t.alternatives
                .iter()
                .map(|a| match a {
                    NestAlternative::Leaf(s) => s.clone(),
                    NestAlternative::Nest(sub) => sub.name.clone(),
                })
                .collect(),
        ),
    };
    if !post_order {
        out.push(nest.clone());
    }
    for a in &t.alternatives {
        match a {
            NestAlternative::Nest(sub) => visit_node(sub, &nest, post_order, out),
            NestAlternative::Leaf(name) => {
                let mut ancestors = nest.ancestors.clone();
                ancestors.push(name.clone());
                // core/logit.py:1011-1020
                out.push(Nest {
                    name: name.clone(),
                    level: nest.level + 1,
                    coefficient: nest.coefficient,
                    product_of_coefficients: nest.product_of_coefficients,
                    ancestors,
                    alternatives: None,
                });
            }
        }
    }
    if post_order {
        out.push(nest);
    }
}

fn column_index(names: &[String], name: &str) -> Result<usize, ChoiceError> {
    names
        .iter()
        .position(|n| n == name)
        .ok_or_else(|| ChoiceError::MissingAlternative(name.to_string()))
}

fn check_names(utils: &MatrixRef, names: &[String]) -> Result<(), ChoiceError> {
    if names.len() != utils.cols() {
        return Err(ChoiceError::Shape {
            what: "column names",
            expected: utils.cols(),
            got: names.len(),
        });
    }
    Ok(())
}

/// `simulate.compute_nested_exp_utilities` (`core/simulate.py:1181-1228`).
///
/// Columns come out in post-order of the tree. A leaf is
/// `exp(raw / product_of_coefficients)` (`:1211-1214`); a node is
/// `exp(coefficient * ln(sum of its alternatives' columns))` (`:1222-1224`),
/// with pandas' NaN-skipping sum. An all-zero nest gives `ln(0) = -inf` and
/// `exp(-inf) = 0`.
pub fn nested_exp_utilities(
    raw: MatrixRef,
    raw_names: &[String],
    spec: &NestSpec,
) -> Result<LabeledMatrix, ChoiceError> {
    check_names(&raw, raw_names)?;
    let rows = raw.rows();
    let nests = spec.each_nest(NestKind::All, true);
    let width = nests.len();
    let mut names: Vec<String> = Vec::with_capacity(width);
    let mut data = vec![0.0; rows * width];
    for (k, nest) in nests.iter().enumerate() {
        match &nest.alternatives {
            None => {
                let c = column_index(raw_names, &nest.name)?;
                for r in 0..rows {
                    let u = raw.row(r)[c] / nest.product_of_coefficients;
                    data[r * width + k] = math::exp(u);
                }
            }
            Some(alts) => {
                // Post-order: the alternatives' columns are already filled.
                let cols: Vec<usize> = alts
                    .iter()
                    .map(|a| column_index(&names, a))
                    .collect::<Result<_, _>>()?;
                let mut buf = Vec::with_capacity(cols.len());
                for r in 0..rows {
                    buf.clear();
                    buf.extend(cols.iter().map(|&c| data[r * width + c]));
                    let u = nest.coefficient * math::ln(pandas_row_sum(&buf));
                    data[r * width + k] = math::exp(u);
                }
            }
        }
        names.push(nest.name.clone());
    }
    Ok(LabeledMatrix { names, rows, data })
}

/// `simulate.compute_nested_probabilities` (`core/simulate.py:1231-1267`).
///
/// For each node in pre-order, `utils_to_probs` of its alternatives'
/// exponentiated utilities with `exponentiated=True, allow_zero_probs=True,
/// overflow_protection=False`; the columns are concatenated in that order.
/// Rows reported as bad (infinite or NaN sums) are returned in the second
/// element.
pub fn nested_probabilities(
    nested_exp: &LabeledMatrix,
    spec: &NestSpec,
    skip_failed_choices: bool,
) -> Result<(LabeledMatrix, Vec<FailedRows>), ChoiceError> {
    let rows = nested_exp.rows;
    let opts = ProbsOptions {
        exponentiated: true,
        allow_zero_probs: true,
        overflow_protection: false,
        return_logsums: false,
    };
    let mut blocks: Vec<(Vec<String>, Vec<f64>)> = Vec::new();
    let mut failed = Vec::new();
    for nest in spec.each_nest(NestKind::Node, false) {
        let alts = nest.alternatives.expect("a node has alternatives");
        let sub = nested_exp.select(&alts)?;
        let p = logit::utils_to_probs(
            MatrixRef::new(&sub, rows, alts.len())?,
            opts,
            skip_failed_choices,
        )?;
        failed.extend(p.failed);
        blocks.push((alts, p.probs));
    }
    let names: Vec<String> = blocks.iter().flat_map(|(n, _)| n.clone()).collect();
    let width = names.len();
    let mut data = Vec::with_capacity(rows * width);
    for r in 0..rows {
        for (alts, probs) in &blocks {
            let w = alts.len();
            data.extend_from_slice(&probs[r * w..(r + 1) * w]);
        }
    }
    Ok((LabeledMatrix { names, rows, data }, failed))
}

/// `simulate.compute_base_probabilities` (`core/simulate.py:1270-1304`).
///
/// Each leaf's probability is the product of the nested probabilities of its
/// ancestors below the root and of itself, in root-to-leaf order (pandas'
/// `prod(axis=1)`, which treats NaN as 1). Columns are then put in
/// `alternative_order`, the spec's column order, which must name the same
/// set of leaves (`:1299-1302`). Row-major output.
pub fn base_probabilities(
    nested_probs: &LabeledMatrix,
    spec: &NestSpec,
    alternative_order: &[String],
) -> Result<Vec<f64>, ChoiceError> {
    let rows = nested_probs.rows;
    let leaves = spec.each_nest(NestKind::Leaf, false);
    let leaf_set: BTreeSet<&str> = leaves.iter().map(|n| n.name.as_str()).collect();
    let order_set: BTreeSet<&str> = alternative_order.iter().map(String::as_str).collect();
    if leaf_set != order_set {
        return Err(ChoiceError::AlternativesMismatch);
    }
    let width = alternative_order.len();
    let mut out = vec![0.0; rows * width];
    for leaf in &leaves {
        // core/simulate.py:1296: skip the root.
        let cols: Vec<usize> = leaf.ancestors[1..]
            .iter()
            .map(|a| {
                nested_probs
                    .position(a)
                    .ok_or_else(|| ChoiceError::MissingAlternative(a.clone()))
            })
            .collect::<Result<_, _>>()?;
        let k = column_index(alternative_order, &leaf.name)?;
        for r in 0..rows {
            let p = cols.iter().fold(1.0, |acc, &c| {
                let v = nested_probs.at(r, c);
                if v.is_nan() { acc } else { acc * v }
            });
            out[r * width + k] = p;
        }
    }
    Ok(out)
}

/// The logsum of a nested logit model: `ln` of the root's exponentiated
/// utility (`core/simulate.py` `eval_nl` and `eval_nl_logsums`).
pub fn logsums_from_nested(
    nested_exp: &LabeledMatrix,
    spec: &NestSpec,
) -> Result<Vec<f64>, ChoiceError> {
    let root = nested_exp
        .column(&spec.root().name)
        .ok_or_else(|| ChoiceError::MissingAlternative(spec.root().name.clone()))?;
    Ok(root.into_iter().map(math::ln).collect())
}

/// `simulate.eval_nl_logsums` after the utilities are evaluated.
pub fn nl_logsums(
    raw: MatrixRef,
    raw_names: &[String],
    spec: &NestSpec,
) -> Result<Vec<f64>, ChoiceError> {
    let nested = nested_exp_utilities(raw, raw_names, spec)?;
    logsums_from_nested(&nested, spec)
}

/// Result of [`eval_nl`].
#[derive(Clone, Debug, PartialEq)]
pub struct NlChoices {
    /// Leaf probabilities in spec column order, row-major.
    pub base_probabilities: Vec<f64>,
    /// Positions into the spec columns, or [`logit::BAD_CHOICE`].
    pub choices: Vec<i32>,
    /// `ln` of the root's exponentiated utility, when asked for.
    pub logsums: Option<Vec<f64>>,
    /// Bad rows reported and skipped.
    pub failed: Vec<FailedRows>,
}

/// The choice part of `simulate.eval_nl` without explicit error terms
/// (`core/simulate.py` `eval_nl`): nested exponentiated utilities, nested
/// probabilities, base probabilities in spec column order (`raw_names`),
/// the 0.001 sum check, then `make_choices` with one uniform per row.
pub fn eval_nl(
    raw: MatrixRef,
    raw_names: &[String],
    spec: &NestSpec,
    rands: &[f64],
    want_logsums: bool,
    skip_failed_choices: bool,
) -> Result<NlChoices, ChoiceError> {
    let nested = nested_exp_utilities(raw, raw_names, spec)?;
    let (nested_probs, mut failed) = nested_probabilities(&nested, spec, skip_failed_choices)?;
    let logsums = if want_logsums {
        Some(logsums_from_nested(&nested, spec)?)
    } else {
        None
    };
    let base = base_probabilities(&nested_probs, spec, raw_names)?;
    let base_ref = MatrixRef::new(&base, raw.rows(), raw_names.len())?;
    // eval_nl: `(base_probabilities.sum(axis=1) - 1).abs() > BAD_PROB_THRESHOLD`.
    let bad: Vec<usize> = (0..raw.rows())
        .filter(|&r| (pandas_row_sum(base_ref.row(r)) - 1.0).abs() > BAD_PROB_THRESHOLD)
        .collect();
    if !bad.is_empty() {
        let entry = FailedRows {
            reason: FailureReason::ProbabilitiesDoNotSumToOne,
            rows: bad,
        };
        if !skip_failed_choices {
            return Err(ChoiceError::BadChoices(entry));
        }
        failed.push(entry);
    }
    let c = logit::make_choices(base_ref, rands, false, skip_failed_choices)?;
    failed.extend(c.failed);
    Ok(NlChoices {
        base_probabilities: base,
        choices: c.choices,
        logsums,
        failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(s: &str) -> NestAlternative<f64> {
        NestAlternative::Leaf(s.to_string())
    }

    fn tree() -> NestSpec {
        NestSpec::new(NestTree {
            name: "root".into(),
            coefficient: 1.0,
            alternatives: vec![
                NestAlternative::Nest(NestTree {
                    name: "AUTO".into(),
                    coefficient: 0.5,
                    alternatives: vec![leaf("DA"), leaf("SR")],
                }),
                leaf("WALK"),
            ],
        })
        .unwrap()
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn each_nest_orders_and_products() {
        let s = tree();
        let pre: Vec<String> = s
            .each_nest(NestKind::All, false)
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert_eq!(pre, names(&["root", "AUTO", "DA", "SR", "WALK"]));
        let post: Vec<String> = s
            .each_nest(NestKind::All, true)
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert_eq!(post, names(&["DA", "SR", "AUTO", "WALK", "root"]));
        let leaves = s.each_nest(NestKind::Leaf, false);
        assert_eq!(leaves[0].product_of_coefficients, 0.5);
        assert_eq!(leaves[0].coefficient, 0.5);
        assert_eq!(leaves[2].product_of_coefficients, 1.0);
        assert_eq!(leaves[0].ancestors, names(&["root", "AUTO", "DA"]));
    }

    #[test]
    fn duplicates_and_unknown_coefficients_are_errors() {
        let dup = NestTree {
            name: "root".into(),
            coefficient: 1.0,
            alternatives: vec![leaf("A"), leaf("A")],
        };
        assert!(matches!(
            NestSpec::new(dup),
            Err(ChoiceError::DuplicateNests(_))
        ));
        let raw = RawNestSpec {
            name: "root".into(),
            coefficient: Coefficient::from_text("1"),
            alternatives: vec![NestAlternative::Nest(NestTree {
                name: "N".into(),
                coefficient: Coefficient::from_text("coef_nest"),
                alternatives: vec![NestAlternative::Leaf("A".into())],
            })],
        };
        assert!(raw.resolve(&|_| None).is_err());
        let s = raw
            .resolve(&|n| (n == "coef_nest").then_some(0.72))
            .unwrap();
        assert_eq!(
            s.each_nest(NestKind::Leaf, false)[0].product_of_coefficients,
            0.72
        );
    }

    #[test]
    fn nested_logit_matches_closed_form() {
        let s = tree();
        let raw = [0.2, -0.1, 0.4];
        let cols = names(&["DA", "SR", "WALK"]);
        let r = MatrixRef::new(&raw, 1, 3).unwrap();
        let ne = nested_exp_utilities(r, &cols, &s).unwrap();
        assert_eq!(ne.names, names(&["DA", "SR", "AUTO", "WALK", "root"]));
        let iv = math::ln(math::exp(0.4) + math::exp(-0.2));
        let auto = math::exp(0.5 * iv);
        assert!((ne.at(0, 2) - auto).abs() < 1e-15);
        let (np, failed) = nested_probabilities(&ne, &s, true).unwrap();
        assert!(failed.is_empty());
        assert_eq!(np.names, names(&["AUTO", "WALK", "DA", "SR"]));
        let base = base_probabilities(&np, &s, &cols).unwrap();
        assert!((base.iter().sum::<f64>() - 1.0).abs() < 1e-15);
        let p_auto = auto / (auto + math::exp(0.4));
        let p_da = math::exp(0.4) / (math::exp(0.4) + math::exp(-0.2));
        assert!((base[0] - p_auto * p_da).abs() < 1e-15);
        let l = nl_logsums(r, &cols, &s).unwrap()[0];
        assert!((l - math::ln(auto + math::exp(0.4))).abs() < 1e-15);
        let c = eval_nl(r, &cols, &s, &[0.99], true, true).unwrap();
        assert_eq!(c.choices, vec![2]);
    }
}

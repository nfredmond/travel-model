//! Mode choice shared by `tour_mode_choice_simulate`,
//! `atwork_subtour_mode_choice`, and `trip_mode_choice`
//! (`abm/models/util/mode.py`).
//!
//! Every mode choice model in `prototype_mtc` is a nested logit model whose
//! spec, coefficients, and nests are read per segment (tour purpose or
//! primary purpose). The pieces:
//!
//! - [`simulate::simple_simulate_nl`]: the nested logit path of
//!   `simple_simulate` (`core/simulate.py`, `eval_nl`): utilities, nested
//!   and base probabilities, the logsum, one uniform per chooser, and the
//!   choice. The kernels are `tm_choice::nested`.
//! - [`mode_choice_simulate`]: `mode.py:25-99`, the choices as a mode label
//!   categorical with the logsum beside them ([`ModeChoices`]).
//! - [`run_tour_mode_choice_simulate`]: `mode.py:102-186`, one tour segment:
//!   the purpose's spec and nests, the skim periods, the preprocessor, then
//!   [`mode_choice_simulate`]. The model is loaded with
//!   [`crate::location::logsums::LogsumModel`], the same loader location
//!   choice logsums use for this file, so a destination logsum and a tour
//!   mode choice see the same spec, coefficients, nests, and preprocessor.
//! - [`period_column`]: `skim_time_period_label(series, as_cat=True)`.
//!
//! Trip mode choice reads its own spec per primary purpose and calls
//! [`mode_choice_simulate`] directly, as upstream does
//! (`abm/models/trip_mode_choice.py:216-232`).

pub mod simulate;

use std::rc::Rc;

use tm_choice::nested::NestSpec;
use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::config::{CoefficientMatrix, TourModeSettings};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::location::frames::frame_with;
use crate::location::logsums::LogsumModel;
use crate::pipeline::Pipeline;
use crate::steps::expressions::annotate_preprocessor;

pub use simulate::{NlResult, simple_simulate_nl};

/// Mode choices for a set of choosers, in chooser order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModeChoices {
    pub ids: Vec<i64>,
    /// The spec's alternatives (its columns), in spec order.
    pub alternatives: Vec<String>,
    /// Positions into `alternatives`, -99 for a failed row.
    pub choices: Vec<i32>,
    /// The mode choice logsum of each chooser, when asked for.
    pub logsums: Option<Vec<f64>>,
}

impl ModeChoices {
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// `pd.concat` of segment results (`tour_mode_choice.py:368`,
    /// `trip_mode_choice.py:269`). Every segment must have the same
    /// alternatives, so the categorical dtype carries over.
    pub fn extend(&mut self, other: ModeChoices) -> Result<()> {
        if self.ids.is_empty() && self.alternatives.is_empty() {
            *self = other;
            return Ok(());
        }
        if self.alternatives != other.alternatives {
            bail!(
                "mode choice segments have different alternatives; pandas would concatenate them as object"
            );
        }
        self.ids.extend(other.ids);
        self.choices.extend(other.choices);
        match (&mut self.logsums, other.logsums) {
            (Some(a), Some(b)) => a.extend(b),
            (None, None) => {}
            _ => bail!("mode choice segments differ in whether they carry logsums"),
        }
        Ok(())
    }

    /// The mode column: labels mapped from positions
    /// (`choices.map(dict(zip(range(len(alts)), alts)))`, `mode.py:91-94`),
    /// as `CategoricalDtype([""] + alts)` (`:96-97`, unordered). A failed
    /// row (-99) maps to NaN.
    pub fn mode_column(&self) -> Column {
        let mut categories = vec![String::new()];
        categories.extend(self.alternatives.iter().cloned());
        let k = self.alternatives.len() as i32;
        Column::Cat {
            codes: self
                .choices
                .iter()
                .map(|&c| if (0..k).contains(&c) { c + 1 } else { -1 })
                .collect(),
            categories,
            ordered: false,
        }
    }

    /// The choices frame `mode_choice_simulate` returns: the mode column,
    /// then the logsum column when there is one (`choices.to_frame("choice")`,
    /// `choices["logsum"] = logsums`, renamed, `core/simulate.py:1697-1699`,
    /// `mode.py:87-89`).
    pub fn frame(&self, index_name: &str, mode_column: &str, logsum_column: Option<&str>) -> Frame {
        let mut cols = vec![(mode_column, self.mode_column())];
        if let (Some(name), Some(l)) = (logsum_column, &self.logsums) {
            cols.push((name, Column::F64(l.clone())));
        }
        frame_with(Index::new(Some(index_name), self.ids.clone()), cols)
    }
}

/// `mode_choice_simulate` (`abm/models/util/mode.py:25-99`) without
/// estimation: [`simple_simulate_nl`] with `want_logsums` when a logsum
/// column is wanted (`:65`). An MNL spec (no nests) is not supported; every
/// mode choice model in the pack is nested.
pub fn mode_choice_simulate(
    p: &mut Pipeline,
    choosers: Rc<Frame>,
    spec: &CoefficientMatrix,
    nest: Option<&NestSpec>,
    locals: &[(String, Value)],
    want_logsums: bool,
    trace_label: &str,
) -> Result<ModeChoices> {
    let Some(nest) = nest else {
        bail!("{trace_label}: mode choice with an MNL model is not implemented");
    };
    let r = simple_simulate_nl(
        p,
        choosers.clone(),
        spec,
        nest,
        locals,
        want_logsums,
        trace_label,
    )?;
    Ok(ModeChoices {
        ids: choosers.index.values.clone(),
        alternatives: spec.columns.clone(),
        choices: r.choices,
        logsums: r.logsums,
    })
}

/// `network_los.skim_time_period_label(series, as_cat=True)`
/// (`core/los.py:662-676`, the Series path): the period of each hour as a
/// categorical over the period labels in first-appearance order; an hour
/// outside the breakpoints has no period.
pub fn period_column(p: &Pipeline, hours: &Column, what: &str) -> Result<Column> {
    let t = hours
        .to_f64()
        .ok_or_else(|| Error::new(format!("{what} is not numeric")))?;
    let tp = p.time_periods();
    Ok(Column::Cat {
        codes: tp.label_codes(&t),
        categories: tp.categories().iter().map(|c| c.to_string()).collect(),
        ordered: false,
    })
}

/// A model's `CONSTANTS` as locals (`model_settings.CONSTANTS`,
/// `config.get_model_constants`).
pub fn constants_locals(settings: &TourModeSettings) -> Vec<(String, Value)> {
    mapping_names(&settings.logit.constants)
        .into_iter()
        .collect()
}

/// The coefficient bindings of a loaded model: [`LogsumModel::load`] binds
/// the model's constants first, then the coefficients
/// (`abm/models/util/logsums.py:319-323`).
pub fn coefficient_locals<'a>(
    model: &'a LogsumModel,
    settings: &TourModeSettings,
) -> Result<&'a [(String, Value)]> {
    let constants = constants_locals(settings);
    let n = constants.len();
    if model.locals.len() < n
        || model.locals[..n]
            .iter()
            .zip(&constants)
            .any(|(a, b)| a.0 != b.0)
    {
        bail!("the loaded mode choice model does not bind its constants first");
    }
    Ok(&model.locals[n..])
}

/// `run_tour_mode_choice_simulate` (`abm/models/util/mode.py:102-186`)
/// without estimation, for one segment.
///
/// - The spec with the segment's coefficients and the evaluated nests
///   (`:123-131`), loaded with [`LogsumModel::load`] from `settings_file`.
/// - Locals: `constants`, then `skims` (the `setup_skims` wrappers and key
///   names), then the coefficients (`:133-141`).
/// - `in_period` and `out_period` from the columns `skims` names as
///   `in_time_col_name` and `out_time_col_name` (`:143-151`); the choosers
///   must not have them yet.
/// - The `preprocessor` over the choosers with those locals (`:153-155`).
/// - The index as a column when the choosers lack one of that name
///   (`:157-163`).
/// - [`mode_choice_simulate`] (`:169-184`).
#[allow(clippy::too_many_arguments)]
pub fn run_tour_mode_choice_simulate(
    p: &mut Pipeline,
    choosers: &mut Table,
    tour_purpose: &str,
    settings_file: &str,
    settings: &TourModeSettings,
    constants: &[(String, Value)],
    skims: &[(String, Value)],
    want_logsums: bool,
    trace_label: &str,
) -> Result<ModeChoices> {
    let model = LogsumModel::load(p, settings_file, settings, tour_purpose, "preprocessor")?;
    let mut locals: Vec<(String, Value)> = constants.to_vec();
    locals.extend(skims.iter().cloned());
    locals.extend(coefficient_locals(&model, settings)?.iter().cloned());

    // mode.py:143-151
    if choosers.has("in_period") || choosers.has("out_period") {
        bail!("{trace_label}: choosers already have in_period or out_period");
    }
    let name_of = |key: &str| -> Result<String> {
        skims
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.as_str().map(str::to_string))
            .ok_or_else(|| Error::new(format!("{trace_label}: skims have no '{key}'")))
    };
    let in_time = name_of("in_time_col_name")?;
    let out_time = name_of("out_time_col_name")?;
    let in_period = period_column(p, choosers.column(&in_time)?, &in_time)?;
    let out_period = period_column(p, choosers.column(&out_time)?, &out_time)?;
    choosers.set("in_period", in_period)?;
    choosers.set("out_period", out_period)?;

    // mode.py:153-155
    annotate_preprocessor(p, choosers, model.preprocessor.as_ref(), &locals)?;

    // mode.py:157-163
    let index_name = choosers.index_name().to_string();
    if !index_name.is_empty() && !choosers.has(&index_name) {
        let ids = choosers.index().to_vec();
        choosers.set(&index_name, Column::I64(ids))?;
    }

    // mode.py:169-184
    let frame = Rc::new(Frame::from_table(choosers));
    mode_choice_simulate(
        p,
        frame,
        &model.spec,
        model.nest.as_ref(),
        &locals,
        want_logsums,
        trace_label,
    )
}

/// `df.groupby(column, observed=True)` over a categorical or string
/// column: the rows of each group, in table order, groups in sorted key
/// order (category order for a categorical, whose categories here are the
/// labels pandas sorts; label order for strings). Missing labels are
/// dropped, as groupby drops NaN keys.
pub(crate) fn group_rows(t: &Table, column: &str) -> Result<Vec<(String, Vec<usize>)>> {
    let col = t.column(column)?;
    let labels = crate::tours::table::labels(col, column)?;
    let keys: Vec<String> = match col {
        Column::Cat { categories, .. } => categories.clone(),
        _ => {
            let mut k: Vec<String> = labels.iter().flatten().cloned().collect();
            k.sort();
            k.dedup();
            k
        }
    };
    let mut out = Vec::new();
    for key in keys {
        let rows: Vec<usize> = (0..t.len())
            .filter(|&i| labels[i].as_deref() == Some(key.as_str()))
            .collect();
        if !rows.is_empty() {
            out.push((key, rows));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_column_maps_positions_to_labels() {
        let m = ModeChoices {
            ids: vec![10, 11, 12],
            alternatives: vec!["DA".into(), "WALK".into()],
            choices: vec![1, 0, -99],
            logsums: Some(vec![0.5, -1.0, 0.0]),
        };
        assert_eq!(
            m.mode_column(),
            Column::Cat {
                codes: vec![2, 1, -1],
                categories: vec!["".into(), "DA".into(), "WALK".into()],
                ordered: false,
            }
        );
        let f = m.frame("tour_id", "tour_mode", Some("mode_choice_logsum"));
        assert_eq!(f.names, ["tour_mode", "mode_choice_logsum"]);
        let g = m.frame("tour_id", "tour_mode", None);
        assert_eq!(g.names, ["tour_mode"]);
    }

    #[test]
    fn segments_concatenate_with_one_dtype() {
        let a = ModeChoices {
            ids: vec![1],
            alternatives: vec!["DA".into()],
            choices: vec![0],
            logsums: None,
        };
        let mut all = ModeChoices::default();
        all.extend(a.clone()).unwrap();
        all.extend(a.clone()).unwrap();
        assert_eq!(all.ids, [1, 1]);
        let mut b = a.clone();
        b.alternatives = vec!["WALK".into()];
        assert!(all.extend(b).is_err());
    }

    #[test]
    fn groups_follow_category_order() {
        let mut t = Table::new("t", "id", vec![1, 2, 3, 4]);
        t.set(
            "k",
            Column::Cat {
                codes: vec![1, 0, 1, -1],
                categories: vec!["a".into(), "b".into(), "c".into()],
                ordered: false,
            },
        )
        .unwrap();
        let g = group_rows(&t, "k").unwrap();
        assert_eq!(g, vec![("a".into(), vec![1]), ("b".into(), vec![0, 2])]);
    }
}

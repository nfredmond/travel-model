//! Mode choice logsums for sampled destinations:
//! `compute_location_choice_logsums` (`abm/models/util/logsums.py:182-368`)
//! and its skim wrappers (`setup_skims`, `:20-144`).
//!
//! Each row of the chooser table is one (chooser, sampled destination)
//! pair. The tour mode choice preprocessor annotates the rows, which draws
//! lognormal wait times from the choosers' random channel (the "hidden
//! draws" in `docs/research-notes.md`), then the tour mode choice spec gives
//! utilities and the nested logit model their logsum.

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{
    CoefficientMatrix, LogitType, PerSegment, Preprocessor, TourLocationSettings, TourModeSettings,
};
use crate::error::{Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::pipeline::Pipeline;
use crate::steps::expressions::assign_columns;
use crate::steps::simulate::{nest_spec, simple_simulate_logsums};

/// The skim wrappers and key names `setup_skims` puts in the locals
/// (`abm/models/util/logsums.py:66-100`), without park-and-ride skims.
/// The wrappers read the frame the expressions run over.
pub fn setup_skims(orig_col_name: &str, dest_col_name: &str) -> Vec<(String, Value)> {
    let w = |o: &str, d: &str, dim3: Option<&str>| skim_wrapper(o, d, dim3, None);
    vec![
        (
            "odt_skims".into(),
            w(orig_col_name, dest_col_name, Some("out_period")),
        ),
        (
            "dot_skims".into(),
            w(dest_col_name, orig_col_name, Some("in_period")),
        ),
        (
            "odr_skims".into(),
            w(orig_col_name, dest_col_name, Some("in_period")),
        ),
        (
            "dor_skims".into(),
            w(dest_col_name, orig_col_name, Some("out_period")),
        ),
        ("od_skims".into(), w(orig_col_name, dest_col_name, None)),
        ("do_skims".into(), w(dest_col_name, orig_col_name, None)),
        ("orig_col_name".into(), Value::str(orig_col_name)),
        ("dest_col_name".into(), Value::str(dest_col_name)),
        ("out_time_col_name".into(), Value::str("start")),
        ("in_time_col_name".into(), Value::str("end")),
    ]
}

/// The logsum model for one tour purpose: the tour mode choice spec with
/// that purpose's coefficients, its nests, the locals its expressions see,
/// and the preprocessor to run first.
pub struct LogsumModel {
    pub spec: CoefficientMatrix,
    pub nest: Option<tm_choice::nested::NestSpec>,
    /// `model_constants`, then the purpose's coefficients
    /// (`abm/models/util/logsums.py:319-323`), before the skims.
    pub locals: Vec<(String, Value)>,
    pub preprocessor: Option<Preprocessor>,
    /// Run uncapacitated lot choice for each sampled destination before utilities.
    pub include_pnr: bool,
}

impl LogsumModel {
    /// core/configuration/filesystem.py:830 and core/util.py:525-558
    /// prefix exact table names in the logsum settings. The underlying
    /// assignment expressions keep their text unless separately suffixed.
    pub(crate) fn for_prototypes(&mut self) -> Result<()> {
        if self.include_pnr {
            bail!("Prototype accessibility does not support park-and-ride logsums");
        }
        if let Some(pre) = self.preprocessor.as_mut() {
            for value in pre.tables.iter_mut().chain(std::iter::once(&mut pre.df)) {
                if matches!(
                    value.as_str(),
                    "persons"
                        | "households"
                        | "tours"
                        | "persons_merged"
                        | "person_id"
                        | "household_id"
                        | "tour_id"
                ) {
                    *value = format!("proto_{value}");
                }
            }
        }
        Ok(())
    }

    /// Read the spec, coefficients, and nests for `tour_purpose`
    /// (`abm/models/util/logsums.py:304-323`) and pick the preprocessor
    /// named `preprocessor_name` (`:340-341`, `getattr(logsum_settings,
    /// preprocessor, None)`).
    pub fn load(
        p: &Pipeline,
        logsum_file: &str,
        logsum_settings: &TourModeSettings,
        tour_purpose: &str,
        preprocessor_name: &str,
    ) -> Result<LogsumModel> {
        let raw = p.config().model_settings(logsum_file)?;
        let include_pnr = raw.opt_bool("include_pnr_for_logsums")?.unwrap_or(false);
        let logit = &logsum_settings.logit;
        let spec = p.config().spec(&logit.spec)?;
        let coefficients = p.config().segment_coefficients(logit, tour_purpose)?;
        let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
        let nest = match logit.logit_type {
            LogitType::Nl => match p.config().nests(logit, &coefficients)? {
                Some(n) => Some(nest_spec(&n)?),
                None => bail!("{logsum_file}: NESTS cannot be omitted for a NL model"),
            },
            LogitType::Mnl => None,
        };
        let mut locals: Vec<(String, Value)> =
            mapping_names(&logit.constants).into_iter().collect();
        for (name, value) in coefficients.names.iter().zip(&coefficients.values) {
            locals.push((name.clone(), Value::Float(*value)));
        }
        let preprocessor = match preprocessor_name {
            "preprocessor" => logit.preprocessor.clone(),
            "nontour_preprocessor" => logsum_settings.nontour_preprocessor.clone(),
            // Any other attribute of TourModeComponentSettings that holds a
            // preprocessor; unknown names give None upstream.
            other => raw.preprocessor(other)?,
        };
        Ok(LogsumModel {
            spec,
            nest,
            locals,
            preprocessor,
            include_pnr,
        })
    }
}

/// A time period label column for every row (`network_los.
/// skim_time_period_label(t, as_cat=True, broadcast_to=index)`,
/// `core/los.py:640-661`), as a categorical over the period labels.
fn period_column(p: &Pipeline, t: i64, n: usize) -> Result<Column> {
    let tp = p.time_periods();
    let label = tp
        .label_scalar(t as f64)
        .map_err(|e| e.context(format!("time period {t}")))?
        .to_string();
    let categories: Vec<String> = tp.categories().iter().map(|c| c.to_string()).collect();
    let Some(code) = categories.iter().position(|c| *c == label) else {
        bail!("time period label {label} is not among the categories {categories:?}");
    };
    Ok(Column::Cat {
        codes: vec![code as i32; n],
        categories,
        ordered: false,
    })
}

fn per_segment(v: &Option<PerSegment<i64>>, purpose: &str) -> Option<Option<i64>> {
    match v {
        None => None,
        Some(PerSegment::One(i)) => Some(Some(*i)),
        Some(PerSegment::BySegment(m)) => {
            Some(m.iter().find(|(k, _)| k == purpose).map(|(_, i)| *i))
        }
    }
}

/// `compute_location_choice_logsums` (`abm/models/util/logsums.py:182-368`)
/// with one chunk and no explicit period columns.
///
/// `choosers` holds one row per (chooser, sampled destination): the sample
/// joined with the choosers. It gains `in_period`, `out_period`, and
/// `duration` from `IN_PERIOD` and `OUT_PERIOD` (`:237-286`), then the
/// preprocessor's columns. Returns one logsum per row.
pub fn compute_location_choice_logsums(
    p: &mut Pipeline,
    choosers: &mut Table,
    tour_purpose: &str,
    model: &LogsumModel,
    model_settings: &TourLocationSettings,
) -> Result<Vec<f64>> {
    let orig_col_name = model_settings.chooser_orig_col_name.as_str();
    let dest_col_name = model_settings.alt_dest_col_name.as_str();
    let n = choosers.len();
    let in_period = per_segment(&model_settings.in_period, tour_purpose);
    let out_period = per_segment(&model_settings.out_period, tour_purpose);
    // abm/models/util/logsums.py:226-227
    if in_period.is_none() || out_period.is_none() {
        bail!("IN_PERIOD and OUT_PERIOD are required for location choice logsums");
    }
    let by_segment = matches!(model_settings.in_period, Some(PerSegment::BySegment(_)))
        && matches!(model_settings.out_period, Some(PerSegment::BySegment(_)));
    // abm/models/util/logsums.py:237-264: periods are added only when neither
    // column exists; with per-purpose settings, only for a listed purpose.
    if !choosers.has("in_period") && !choosers.has("out_period") {
        match (in_period.flatten(), out_period.flatten()) {
            (Some(i), Some(o)) => {
                choosers.set("in_period", period_column(p, i, n)?)?;
                choosers.set("out_period", period_column(p, o, n)?)?;
            }
            _ if by_segment => {}
            _ => bail!("IN_PERIOD and OUT_PERIOD must both be integers or both mappings"),
        }
    }
    // abm/models/util/logsums.py:268-286
    if !choosers.has("duration")
        && let (Some(i), Some(o)) = (in_period.flatten(), out_period.flatten())
    {
        choosers.set("duration", Column::I64(vec![i - o; n]))?;
    }

    // abm/models/util/logsums.py:288-302: lot choice precedes the mode
    // preprocessor, uses this call's OD columns, and never capacity iteration.
    if model.include_pnr {
        use crate::steps::park_and_ride_lot_choice::{read_settings, run_park_and_ride_lot_choice};
        let settings = read_settings(p, "park_and_ride_lot_choice.yaml")?;
        let land = p.dataframe("land_use")?;
        let lots = run_park_and_ride_lot_choice(
            p,
            choosers,
            &land,
            &settings,
            orig_col_name,
            dest_col_name,
            None,
        )?;
        choosers.set("pnr_zone_id", Column::I64(lots.choices))?;
    }

    // abm/models/util/logsums.py:319-336: constants, coefficients, skims.
    let mut locals = model.locals.clone();
    locals.extend(if model.include_pnr {
        crate::steps::park_and_ride_lot_choice::setup_pnr_skims(orig_col_name, dest_col_name)
    } else {
        setup_skims(orig_col_name, dest_col_name)
    });

    // abm/models/util/logsums.py:343-352
    if let Some(pre) = &model.preprocessor {
        assign_columns(p, choosers, pre, &locals)?;
    }
    let frame = Rc::new(Frame::from_table(choosers));
    simple_simulate_logsums(p, frame, &model.spec, model.nest.as_ref(), &locals)
}

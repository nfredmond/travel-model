//! `work_from_home` (`abm/models/work_from_home.py`): whether each worker
//! works from home on the modeled day, with an optional loop that moves one
//! coefficient until the share working from home is near a target.
//!
//! `prototype_mtc` does not run this step. The pack's
//! `options/work_from_home` folder adds it to the model list, with
//! ActivitySim's `prototype_mwcog` configs and the CDAP rows that keep a
//! worker at home off mandatory tours.
//!
//! Upstream types `WORK_FROM_HOME_COEFFICIENT_CONSTANT` as a float
//! (`work_from_home.py:42`) but looks it up as a coefficient name
//! (`:168`, `:177-179`), so ActivitySim 1.6.0 rejects every settings file
//! that would turn the loop on. The engine reads it as the name the loop
//! uses. The reference runs that prove the loop change only that type (see
//! `reference/activitysim/run_activitysim_wfh.py`).

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::value::Frame;

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_tables, assign_columns};
use crate::steps::simulate::simple_simulate_mnl;
use crate::steps::tables::persons_merged;
use crate::yaml::{Mapping, Value};

/// The keys `WorkFromHomeSettings` accepts (`work_from_home.py:25-55` and
/// the `LogitComponentSettings` it extends, `core/configuration/logit.py:35-140`,
/// `core/configuration/base.py`). The class forbids any other key.
const KNOWN_KEYS: [&str; 22] = [
    "source_file_paths",
    "compute_settings",
    "sharrow_skip",
    "SPEC",
    "COEFFICIENTS",
    "CONSTANTS",
    "preprocessor",
    "annotate_households",
    "annotate_persons",
    "annotate_tours",
    "annotate_trips",
    "annotate_vehicles",
    "LOGIT_TYPE",
    "NESTS",
    "WORK_FROM_HOME_ALT",
    "WORK_FROM_HOME_ITERATIONS",
    "CHOOSER_FILTER_COLUMN_NAME",
    "WORK_FROM_HOME_CHOOSER_FILTER",
    "WORK_FROM_HOME_COEFFICIENT_CONSTANT",
    "WORK_FROM_HOME_TARGET_PERCENT",
    "WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE",
    "DEST_CHOICE_COLUMN_NAME",
];

/// `WorkFromHomeSettings` (`work_from_home.py:25-55`).
#[derive(Clone, Debug)]
pub struct WorkFromHomeSettings {
    pub spec: String,
    pub coefficients: String,
    pub constants: Mapping,
    /// One or more chooser preprocessors, run in order.
    pub preprocessors: Vec<Preprocessor>,
    pub annotate_households: Option<Preprocessor>,
    pub annotate_persons: Option<Preprocessor>,
    pub annotate_tours: Option<Preprocessor>,
    pub annotate_trips: Option<Preprocessor>,
    /// The alternative, by position in the spec's columns, that means
    /// working from home.
    pub work_from_home_alt: i64,
    /// Passes of the target-share loop (default 1).
    pub iterations: i64,
    /// Boolean persons column naming the choosers (default `is_worker`).
    pub chooser_filter_column_name: String,
    /// Boolean chooser column naming whose share the loop counts.
    pub chooser_filter: Option<String>,
    /// The coefficient the loop moves, by name (see the module notes).
    pub coefficient_constant: Option<String>,
    pub target_percent: Option<f64>,
    pub target_percent_tolerance: Option<f64>,
    /// Persons column set to -1 for those who work from home (default
    /// `workplace_zone_id`).
    pub dest_choice_column_name: String,
}

impl WorkFromHomeSettings {
    pub fn from_settings(s: &ModelSettings) -> Result<WorkFromHomeSettings> {
        // extra="forbid" (work_from_home.py:25)
        for (k, _) in s.values.iter() {
            let name = k.as_str().unwrap_or_default();
            if !KNOWN_KEYS.contains(&name) {
                bail!(
                    "{}: '{name}' is not a work_from_home setting (ActivitySim forbids extra keys)",
                    s.file_name
                );
            }
        }
        match s.opt_str("LOGIT_TYPE")?.as_deref() {
            None | Some("MNL") => {}
            Some("NL") => bail!(
                "{}: work_from_home as a nested logit model is not implemented",
                s.file_name
            ),
            Some(other) => bail!(
                "{}: LOGIT_TYPE '{other}' is neither MNL nor NL",
                s.file_name
            ),
        }
        if s.get("NESTS").is_some_and(|v| !v.is_null()) {
            bail!("{}: NESTS cannot be provided for a MNL model", s.file_name);
        }
        if s.get("annotate_vehicles").is_some_and(|v| !v.is_null()) {
            bail!(
                "{}: annotate_vehicles is not implemented (the engine has no vehicles table)",
                s.file_name
            );
        }
        let Some(work_from_home_alt) = s.opt_i64("WORK_FROM_HOME_ALT")? else {
            bail!("{}: WORK_FROM_HOME_ALT is required", s.file_name);
        };
        // read_model_coefficients (core/simulate.py:217-227) needs a file.
        let Some(coefficients) = s.opt_str("COEFFICIENTS")? else {
            bail!("{}: COEFFICIENTS is required", s.file_name);
        };
        let coefficient_constant = match s.get("WORK_FROM_HOME_COEFFICIENT_CONSTANT") {
            None | Some(Value::Null) => None,
            Some(Value::Str(name)) => Some(name.clone()),
            Some(other) => bail!(
                "{}: WORK_FROM_HOME_COEFFICIENT_CONSTANT must name a coefficient, found {} \
                 (work_from_home.py:168 looks the value up in the coefficients by name)",
                s.file_name,
                other.type_name()
            ),
        };
        Ok(WorkFromHomeSettings {
            spec: s
                .opt_str("SPEC")?
                .unwrap_or_else(|| "work_from_home.csv".into()),
            coefficients,
            constants: s.constants()?,
            preprocessors: s.preprocessors("preprocessor")?,
            annotate_households: s.preprocessor("annotate_households")?,
            annotate_persons: s.preprocessor("annotate_persons")?,
            annotate_tours: s.preprocessor("annotate_tours")?,
            annotate_trips: s.preprocessor("annotate_trips")?,
            work_from_home_alt,
            iterations: s.opt_i64("WORK_FROM_HOME_ITERATIONS")?.unwrap_or(1),
            chooser_filter_column_name: s
                .opt_str("CHOOSER_FILTER_COLUMN_NAME")?
                .unwrap_or_else(|| "is_worker".into()),
            chooser_filter: s.opt_str("WORK_FROM_HOME_CHOOSER_FILTER")?,
            coefficient_constant,
            target_percent: s.opt_f64("WORK_FROM_HOME_TARGET_PERCENT")?,
            target_percent_tolerance: s.opt_f64("WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE")?,
            dest_choice_column_name: s
                .opt_str("DEST_CHOICE_COLUMN_NAME")?
                .unwrap_or_else(|| "workplace_zone_id".into()),
        })
    }
}

/// One pass of the simulation (`work_from_home.py:118-186`).
#[derive(Clone, Debug, PartialEq)]
pub struct WorkFromHomePass {
    /// Counted from 0, as upstream logs it.
    pub iteration: usize,
    /// The adjusted coefficient's value in this pass, float64, before
    /// `eval_coefficients` casts it to float32. `None` when no coefficient
    /// is named.
    pub coefficient: Option<f64>,
    /// Choosers counted: those in `WORK_FROM_HOME_CHOOSER_FILTER` when a
    /// target is set, otherwise every chooser.
    pub counted: usize,
    /// Of those, the ones who chose to work from home.
    pub at_home: usize,
    /// `at_home / counted`, as upstream computes `current_percent`
    /// (`:147-149`); NaN when none was counted.
    pub share: f64,
    /// The coefficient for the next pass, when a target is set and the
    /// share was outside the tolerance (`:173-179`).
    pub next_coefficient: Option<f64>,
    /// The share was within the tolerance and the loop stopped (`:159-170`).
    pub converged: bool,
}

/// What one run of `work_from_home` did.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkFromHomeReport {
    /// Persons in `CHOOSER_FILTER_COLUMN_NAME`.
    pub choosers: usize,
    pub target: Option<f64>,
    pub tolerance: Option<f64>,
    pub coefficient_name: Option<String>,
    pub max_iterations: usize,
    pub passes: Vec<WorkFromHomePass>,
    /// Choosers who work from home in the result (the last pass).
    pub working_from_home: usize,
}

impl WorkFromHomeReport {
    /// A target was set and the last pass ended within its tolerance.
    pub fn converged(&self) -> bool {
        self.passes.last().is_some_and(|p| p.converged)
    }

    /// One line for a run log.
    pub fn summary(&self) -> String {
        let share = |p: &WorkFromHomePass| format!("{:.4}", p.share);
        match self.target {
            None => format!(
                "{} of {} workers work from home; no target share set, one pass",
                self.working_from_home, self.choosers
            ),
            Some(t) => format!(
                "{} of {} workers work from home; target share {t} within {}; {} after {} of {} passes (shares {})",
                self.working_from_home,
                self.choosers,
                self.tolerance.unwrap_or(f64::NAN),
                if self.converged() {
                    "reached"
                } else {
                    "not reached"
                },
                self.passes.len(),
                self.max_iterations,
                self.passes.iter().map(share).collect::<Vec<_>>().join(", ")
            ),
        }
    }
}

fn bool_values(t: &Table, name: &str) -> Result<Vec<bool>> {
    match t.column(name)? {
        Column::Bool(v) => Ok(v.clone()),
        other => bail!(
            "{}.{name} is {}, not bool; ActivitySim filters rows with it",
            t.name(),
            other.dtype()
        ),
    }
}

/// `np.maximum(x, y)`: NaN if either is NaN (`f64::max` would drop it).
fn np_maximum(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        f64::NAN
    } else {
        x.max(y)
    }
}

/// `np.where(work_from_home, -1, column)` (`work_from_home.py:205-208`),
/// keeping an integer or float column's dtype, as NumPy 2 does with a
/// Python int scalar.
fn set_minus_one(column: &Column, at_home: &[bool]) -> Result<Column> {
    fn put<T: Copy>(v: &[T], at_home: &[bool], minus_one: T) -> Vec<T> {
        v.iter()
            .zip(at_home)
            .map(|(&x, &h)| if h { minus_one } else { x })
            .collect()
    }
    Ok(match column {
        Column::I8(v) => Column::I8(put(v, at_home, -1)),
        Column::I16(v) => Column::I16(put(v, at_home, -1)),
        Column::I32(v) => Column::I32(put(v, at_home, -1)),
        Column::I64(v) => Column::I64(put(v, at_home, -1)),
        Column::F32(v) => Column::F32(put(v, at_home, -1.0)),
        Column::F64(v) => Column::F64(put(v, at_home, -1.0)),
        other => bail!(
            "cannot set -1 in a {} column (NumPy raises for an unsigned type)",
            other.dtype()
        ),
    })
}

/// `work_from_home` (`abm/models/work_from_home.py:58-223`).
///
/// Choosers are the persons whose `CHOOSER_FILTER_COLUMN_NAME` is true. The
/// preprocessors annotate them; then a simple-simulate MNL choice runs
/// `WORK_FROM_HOME_ITERATIONS` times at most, each pass with fresh draws
/// from the persons channel. With a target set, each pass counts the share
/// of `WORK_FROM_HOME_CHOOSER_FILTER` choosers at home, stops when it is
/// within the tolerance, and otherwise adds `ln(target / max(share,
/// 0.0001))` to the named coefficient for the next pass. The last pass's
/// choices stand, converged or not. The step writes
/// `persons.work_from_home` and `persons.is_out_of_home_worker`, and sets
/// `DEST_CHOICE_COLUMN_NAME` to -1 for persons at home.
pub fn work_from_home(p: &mut Pipeline) -> Result<()> {
    let trace_label = "work_from_home";
    let raw = p.config().model_settings("work_from_home.yaml")?;
    let s = WorkFromHomeSettings::from_settings(&raw)?;
    let constants: Vec<(String, tm_expr::Value)> =
        mapping_names(&s.constants).into_iter().collect();

    // work_from_home.py:79-81
    let merged = persons_merged(p)?;
    let is_chooser = bool_values(&merged, &s.chooser_filter_column_name)?;
    let keep: Vec<usize> = (0..merged.len()).filter(|&i| is_chooser[i]).collect();
    let mut choosers = merged.take(&keep);

    // work_from_home.py:89-96: each preprocessor in order
    // (core/expressions.py:229-253).
    for pre in &s.preprocessors {
        assign_columns(p, &mut choosers, pre, &constants)?;
    }

    let spec = p.config().spec(&s.spec)?;
    let mut coefficients = p.config().coefficients(&s.coefficients)?;
    if s.iterations < 1 {
        // The loop body never runs and `choices` is unbound at :188.
        bail!(
            "{}: WORK_FROM_HOME_ITERATIONS is {}; ActivitySim needs at least one pass",
            raw.file_name,
            s.iterations
        );
    }
    // The adjusted coefficient's position, when one is named.
    let constant_at = match &s.coefficient_constant {
        Some(name) => match coefficients.names.iter().position(|n| n == name) {
            Some(i) => Some(i),
            None if s.target_percent.is_some() => bail!(
                "{}: WORK_FROM_HOME_COEFFICIENT_CONSTANT '{name}' is not in {}",
                raw.file_name,
                s.coefficients
            ),
            None => None,
        },
        None => None,
    };
    let target = match s.target_percent {
        None => None,
        Some(t) => {
            // work_from_home.py:145, :160-162, :168
            let Some(tol) = s.target_percent_tolerance else {
                bail!(
                    "{}: WORK_FROM_HOME_TARGET_PERCENT is set without WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE",
                    raw.file_name
                );
            };
            let Some(filter) = &s.chooser_filter else {
                bail!(
                    "{}: WORK_FROM_HOME_TARGET_PERCENT is set without WORK_FROM_HOME_CHOOSER_FILTER",
                    raw.file_name
                );
            };
            let Some(at) = constant_at else {
                bail!(
                    "{}: WORK_FROM_HOME_TARGET_PERCENT is set without WORK_FROM_HOME_COEFFICIENT_CONSTANT",
                    raw.file_name
                );
            };
            Some((t, tol, bool_values(&choosers, filter)?, at))
        }
    };

    let mut report = WorkFromHomeReport {
        choosers: choosers.len(),
        target: s.target_percent,
        tolerance: s.target_percent_tolerance,
        coefficient_name: s.coefficient_constant.clone(),
        max_iterations: s.iterations as usize,
        passes: Vec::new(),
        working_from_home: 0,
    };

    // simple_simulate asserts len(choosers) > 0 (core/simulate.py:1861).
    // With the run option on, nobody works from home.
    let mut at_home = vec![false; choosers.len()];
    if choosers.is_empty() {
        p.model_without_choosers(trace_label, "no person is a worker")?;
    } else {
        let frame = Rc::new(Frame::from_table(&choosers));
        for iteration in 0..s.iterations as usize {
            // work_from_home.py:127-130: the spec's coefficients as they now stand.
            let matrix = p.config().coefficient_matrix(&spec, &coefficients)?;
            let result = simple_simulate_mnl(p, frame.clone(), &matrix, &constants, trace_label)?;
            let chose: Vec<bool> = result
                .choices
                .iter()
                .map(|&c| i64::from(c) == s.work_from_home_alt)
                .collect();
            let coefficient = constant_at.map(|i| coefficients.values[i]);
            let mut pass = WorkFromHomePass {
                iteration,
                coefficient,
                counted: chose.len(),
                at_home: chose.iter().filter(|&&h| h).count(),
                share: f64::NAN,
                next_coefficient: None,
                converged: false,
            };
            at_home = chose;
            let mut stop = false;
            if let Some((target, tol, filter, at)) = &target {
                // work_from_home.py:145-149
                pass.counted = filter.iter().filter(|&&f| f).count();
                pass.at_home = filter
                    .iter()
                    .zip(&at_home)
                    .filter(|&(&f, &h)| f && h)
                    .count();
                // A NumPy int64 divided by an int: NaN when none is counted.
                pass.share = pass.at_home as f64 / pass.counted as f64;
                let current = pass.share;
                // work_from_home.py:159-163
                if current <= *target + *tol && current >= *target - *tol {
                    pass.converged = true;
                    stop = true;
                } else {
                    // work_from_home.py:173-179
                    let new_value = tm_core::math::ln(*target / np_maximum(current, 0.0001))
                        + coefficients.values[*at];
                    coefficients.values[*at] = new_value;
                    pass.next_coefficient = Some(new_value);
                }
            } else {
                pass.share = pass.at_home as f64 / pass.counted as f64;
            }
            report.passes.push(pass);
            if stop {
                break;
            }
        }
    }
    report.working_from_home = at_home.iter().filter(|&&h| h).count();

    // work_from_home.py:196-199: choices.reindex(persons.index).fillna(0)
    // .astype(bool); persons who did not choose are false.
    let mut persons = p.dataframe("persons")?;
    let by_id = persons.positions_by_id()?;
    let mut wfh = vec![false; persons.len()];
    for (id, &h) in choosers.index().iter().zip(&at_home) {
        let Some(&i) = by_id.get(id) else {
            bail!("work_from_home chooser {id} is not in persons");
        };
        wfh[i] = h;
    }
    persons.set("work_from_home", Column::Bool(wfh.clone()))?;
    let workers = bool_values(&persons, &s.chooser_filter_column_name)?;
    let out_of_home: Vec<bool> = workers.iter().zip(&wfh).map(|(&w, &h)| w && !h).collect();
    persons.set("is_out_of_home_worker", Column::Bool(out_of_home))?;
    // work_from_home.py:204-208
    if persons.has(&s.dest_choice_column_name) {
        let updated = set_minus_one(persons.column(&s.dest_choice_column_name)?, &wfh)
            .map_err(|e| e.context(format!("persons.{}", s.dest_choice_column_name)))?;
        persons.set(&s.dest_choice_column_name, updated)?;
    }
    p.add_table(persons)?;
    p.push_work_from_home_report(report);

    // work_from_home.py:217-223
    annotate_tables(
        p,
        &[
            ("trips", s.annotate_trips.as_ref()),
            ("tours", s.annotate_tours.as_ref()),
            ("persons", s.annotate_persons.as_ref()),
            ("households", s.annotate_households.as_ref()),
        ],
        &constants,
    )
    .map_err(|e: Error| e.context(trace_label))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(yaml: &str) -> ModelSettings {
        let v = crate::yaml::load(yaml).unwrap();
        ModelSettings {
            file_name: "work_from_home.yaml".into(),
            values: v.as_map().unwrap().clone(),
            source_files: Vec::new(),
        }
    }

    const BASE: &str = "SPEC: work_from_home.csv\nCOEFFICIENTS: c.csv\nWORK_FROM_HOME_ALT: 0\n";

    #[test]
    fn defaults_follow_the_settings_class() {
        let s = WorkFromHomeSettings::from_settings(&settings(BASE)).unwrap();
        assert_eq!(s.iterations, 1);
        assert_eq!(s.chooser_filter_column_name, "is_worker");
        assert_eq!(s.dest_choice_column_name, "workplace_zone_id");
        assert!(s.preprocessors.is_empty());
        assert!(s.target_percent.is_none() && s.coefficient_constant.is_none());
    }

    #[test]
    fn preprocessor_may_be_one_or_a_list() {
        let one = format!("{BASE}preprocessor:\n  SPEC: a\n  DF: persons\n");
        let s = WorkFromHomeSettings::from_settings(&settings(&one)).unwrap();
        assert_eq!(s.preprocessors.len(), 1);
        let two = format!(
            "{BASE}preprocessor:\n  - SPEC: a\n    DF: persons\n  - SPEC: b\n    DF: persons\n"
        );
        let s = WorkFromHomeSettings::from_settings(&settings(&two)).unwrap();
        let specs: Vec<&str> = s.preprocessors.iter().map(|p| p.spec.as_str()).collect();
        assert_eq!(specs, ["a", "b"]);
    }

    #[test]
    fn unknown_keys_and_numeric_coefficient_are_refused() {
        let typo = format!("{BASE}WORK_FROM_HOME_TARGET_SHARE: 0.2\n");
        let e = WorkFromHomeSettings::from_settings(&settings(&typo)).unwrap_err();
        assert!(e.to_string().contains("WORK_FROM_HOME_TARGET_SHARE"), "{e}");
        let number = format!("{BASE}WORK_FROM_HOME_COEFFICIENT_CONSTANT: 0.43\n");
        let e = WorkFromHomeSettings::from_settings(&settings(&number)).unwrap_err();
        assert!(e.to_string().contains("must name a coefficient"), "{e}");
        let missing = "SPEC: work_from_home.csv\nCOEFFICIENTS: c.csv\n";
        assert!(WorkFromHomeSettings::from_settings(&settings(missing)).is_err());
    }

    #[test]
    fn np_maximum_keeps_nan() {
        assert!(np_maximum(f64::NAN, 1e-4).is_nan());
        assert_eq!(np_maximum(0.0, 1e-4), 1e-4);
        assert_eq!(np_maximum(0.2, 1e-4), 0.2);
    }

    #[test]
    fn minus_one_keeps_the_dtype() {
        let at_home = [true, false];
        assert_eq!(
            set_minus_one(&Column::I32(vec![5, 6]), &at_home).unwrap(),
            Column::I32(vec![-1, 6])
        );
        assert_eq!(
            set_minus_one(&Column::F64(vec![5.0, 6.0]), &at_home).unwrap(),
            Column::F64(vec![-1.0, 6.0])
        );
        assert!(set_minus_one(&Column::U8(vec![5, 6]), &at_home).is_err());
    }
}

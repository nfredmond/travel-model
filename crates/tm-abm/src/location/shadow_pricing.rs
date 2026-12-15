//! Shadow pricing for school and workplace location choice: ActivitySim
//! 1.6.0's `ShadowPriceCalculator` (`abm/tables/shadow_pricing.py:144-1046`)
//! in a single process.
//!
//! Location choice runs once per iteration. After each run the calculator
//! counts the choices by zone and segment (the modeled size), tests the fit
//! against the destination size table (the desired size), and, if the fit
//! fails and iterations remain, adjusts a shadow price for every zone and
//! segment before the next run:
//!
//! - `ctramp` multiplies the size term by the price, starting at 1, and
//!   scales the price by desired over modeled size;
//! - `daysim` adds the price to the utility, starting at 0, by the log of a
//!   bounded target over modeled size;
//! - `simulation` adds -999 to the utility of zones whose share of choices
//!   meets or exceeds their share of a land use target, and reruns only a
//!   random sample of the choosers in those zones.
//!
//! With `LOAD_SAVED_SHADOW_PRICES` the calculator starts from prices saved
//! in a data folder (`SAVED_SHADOW_PRICE_TABLE_NAME`) and runs
//! `MAX_ITERATIONS_SAVED` iterations instead of `MAX_ITERATIONS`.
//!
//! Each iteration's modeled size, shadow prices, and fit are kept in a
//! [`ShadowPricingReport`], which the pipeline holds for the app
//! ([`crate::pipeline::Pipeline::shadow_pricing_reports`]). When the
//! pipeline has an output folder, the calculator writes the same
//! per-iteration files ActivitySim writes to `output/trace`
//! (`write_trace_files`, `:1013-1046`); a `shadow_prices` file is the
//! format the warm start reads.
//!
//! Not ported, and refused with an error that names them:
//!
//! - multiprocessing (the plan drops it) and `WRITE_ITERATION_CHOICES`;
//! - a saved price file whose index name, zones, or segments are not the
//!   size table's, in the same order. Upstream reads any file and aligns it
//!   by label as it goes: a file that lacks a zone or a segment then carries
//!   NaN prices, while one that only lists the same zones or segments in
//!   another order works. Both are refused here; a file this engine wrote
//!   for the same zones and segments always passes;
//! - a simulation target (a land use column) with a missing value. Upstream
//!   leaves the zone out of the target's total; here the run stops.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tm_choice::matrix::MatrixRef;
use tm_choice::numsum::np_row_sum;
use tm_core::table::{Column, Table};
use tm_expr::value::{Frame, Index};

use crate::config::{ModelSettings, TourLocationSettings};
use crate::error::{Error, Result, bail};
use crate::location::frames::frame_with;
use crate::pandas_csv::{CsvColumn, CsvOptions};
use crate::pipeline::Pipeline;
use crate::steps::size_tables::size_table_name;
use crate::yaml::Value as Yaml;

/// `SHADOW_PRICE_METHOD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowPriceMethod {
    Ctramp,
    Daysim,
    Simulation,
}

impl ShadowPriceMethod {
    /// The name as the settings file writes it.
    pub fn name(self) -> &'static str {
        match self {
            ShadowPriceMethod::Ctramp => "ctramp",
            ShadowPriceMethod::Daysim => "daysim",
            ShadowPriceMethod::Simulation => "simulation",
        }
    }

    /// `Literal["ctramp", "daysim", "simulation"]` (`:119`): exact,
    /// lowercase names only.
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "ctramp" => Ok(ShadowPriceMethod::Ctramp),
            "daysim" => Ok(ShadowPriceMethod::Daysim),
            "simulation" => Ok(ShadowPriceMethod::Simulation),
            other => bail!(
                "shadow_pricing.yaml: unknown SHADOW_PRICE_METHOD '{other}', method must be one of 'ctramp', 'daysim', or 'simulation'"
            ),
        }
    }
}

/// `ShadowPriceSettings` (`abm/tables/shadow_pricing.py:88-141`), with its
/// defaults. Unknown keys are an error, as `extra="forbid"` makes them.
#[derive(Clone, Debug)]
pub struct ShadowPriceSettings {
    /// `shadow_pricing_models`: model selector and location model settings
    /// file, in file order.
    pub shadow_pricing_models: Option<Vec<(String, String)>>,
    pub load_saved_shadow_prices: bool,
    pub max_iterations: i64,
    pub max_iterations_saved: i64,
    pub size_threshold: f64,
    pub percent_tolerance: f64,
    pub fail_threshold: f64,
    pub method: ShadowPriceMethod,
    pub damping_factor: f64,
    pub scale_size_table: bool,
    pub daysim_absolute_tolerance: f64,
    pub daysim_percent_tolerance: f64,
    pub target_threshold: f64,
    pub workplace_segmentation_targets: Option<Vec<(String, String)>>,
    pub school_segmentation_targets: Option<Vec<(String, String)>>,
    pub write_iteration_choices: bool,
    /// `SEGMENT_TO_NAME`: model selector to the persons column holding the
    /// segment, used by the simulation method.
    pub segment_to_name: Vec<(String, String)>,
}

const SETTINGS_KEYS: [&str; 17] = [
    "shadow_pricing_models",
    "LOAD_SAVED_SHADOW_PRICES",
    "MAX_ITERATIONS",
    "MAX_ITERATIONS_SAVED",
    "SIZE_THRESHOLD",
    "PERCENT_TOLERANCE",
    "FAIL_THRESHOLD",
    "SHADOW_PRICE_METHOD",
    "DAMPING_FACTOR",
    "SCALE_SIZE_TABLE",
    "DAYSIM_ABSOLUTE_TOLERANCE",
    "DAYSIM_PERCENT_TOLERANCE",
    "TARGET_THRESHOLD",
    "workplace_segmentation_targets",
    "school_segmentation_targets",
    "WRITE_ITERATION_CHOICES",
    "SEGMENT_TO_NAME",
];

impl ShadowPriceSettings {
    /// `ShadowPriceSettings.read_settings_file(filesystem, "shadow_pricing.yaml")`.
    pub fn read(p: &Pipeline) -> Result<Self> {
        Self::from_settings(&p.config().model_settings("shadow_pricing.yaml")?)
    }

    pub fn from_settings(s: &ModelSettings) -> Result<Self> {
        let f = &s.file_name;
        for (k, _) in s.values.iter() {
            let Some(k) = k.as_str() else {
                bail!("{f}: setting names must be strings");
            };
            if !SETTINGS_KEYS.contains(&k) {
                bail!("{f}: '{k}' is not a shadow pricing setting");
            }
        }
        let float = |key: &str, default: f64| -> Result<f64> {
            match s.get(key) {
                None => Ok(default),
                Some(Yaml::Int(i)) => Ok(*i as f64),
                Some(Yaml::Float(x)) => Ok(*x),
                Some(other) => bail!("{f}: {key} must be a number, found {}", other.type_name()),
            }
        };
        let int = |key: &str, default: i64| -> Result<i64> {
            match s.get(key) {
                None => Ok(default),
                Some(Yaml::Int(i)) => Ok(*i),
                // pydantic accepts a float with no fractional part for an int.
                Some(Yaml::Float(x)) if x.fract() == 0.0 && x.is_finite() => Ok(*x as i64),
                Some(other) => bail!("{f}: {key} must be an integer, found {}", other.type_name()),
            }
        };
        let boolean =
            |key: &str, default: bool| -> Result<bool> { Ok(s.opt_bool(key)?.unwrap_or(default)) };
        let pairs = |key: &str| -> Result<Option<Vec<(String, String)>>> {
            match s.get(key) {
                None | Some(Yaml::Null) => Ok(None),
                Some(Yaml::Map(m)) => m
                    .iter()
                    .map(|(k, v)| match (k.as_str(), v.as_str()) {
                        (Some(k), Some(v)) => Ok((k.to_string(), v.to_string())),
                        _ => bail!("{f}: {key} must map names to names"),
                    })
                    .collect::<Result<Vec<_>>>()
                    .map(Some),
                Some(other) => bail!("{f}: {key} must be a mapping, found {}", other.type_name()),
            }
        };
        let method = match s.get("SHADOW_PRICE_METHOD") {
            None => ShadowPriceMethod::Ctramp,
            Some(Yaml::Str(m)) => ShadowPriceMethod::parse(m)?,
            Some(other) => bail!(
                "{f}: SHADOW_PRICE_METHOD must be a name, found {}",
                other.type_name()
            ),
        };
        Ok(ShadowPriceSettings {
            shadow_pricing_models: pairs("shadow_pricing_models")?,
            load_saved_shadow_prices: boolean("LOAD_SAVED_SHADOW_PRICES", true)?,
            max_iterations: int("MAX_ITERATIONS", 5)?,
            max_iterations_saved: int("MAX_ITERATIONS_SAVED", 1)?,
            size_threshold: float("SIZE_THRESHOLD", 10.0)?,
            percent_tolerance: float("PERCENT_TOLERANCE", 5.0)?,
            fail_threshold: float("FAIL_THRESHOLD", 10.0)?,
            method,
            damping_factor: float("DAMPING_FACTOR", 1.0)?,
            scale_size_table: boolean("SCALE_SIZE_TABLE", false)?,
            daysim_absolute_tolerance: float("DAYSIM_ABSOLUTE_TOLERANCE", 50.0)?,
            daysim_percent_tolerance: float("DAYSIM_PERCENT_TOLERANCE", 10.0)?,
            target_threshold: float("TARGET_THRESHOLD", 20.0)?,
            workplace_segmentation_targets: pairs("workplace_segmentation_targets")?,
            school_segmentation_targets: pairs("school_segmentation_targets")?,
            write_iteration_choices: boolean("WRITE_ITERATION_CHOICES", false)?,
            segment_to_name: pairs("SEGMENT_TO_NAME")?.unwrap_or_else(|| {
                vec![
                    ("school".into(), "school_segment".into()),
                    ("workplace".into(), "income_segment".into()),
                ]
            }),
        })
    }
}

/// `SEGMENT_IDS` as integers.
pub fn segment_ids(settings: &TourLocationSettings) -> Result<Vec<(String, i64)>> {
    settings
        .segment_ids
        .iter()
        .map(|(k, v)| match v {
            Yaml::Int(i) => Ok((k.clone(), *i)),
            other => bail!(
                "SEGMENT_IDS {k}: expected an integer id, found {}",
                other.type_name()
            ),
        })
        .collect()
}

/// Why shadow pricing did not run in a location step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowPricingOff {
    /// `use_shadow_pricing` is false in the settings.
    Setting,
    /// `ctramp` or `daysim` was asked for in a run that samples households
    /// (`households_sample_size` is not 0). Those methods compare modeled
    /// with desired size, which holds only for a run of every household;
    /// ActivitySim warns and turns shadow pricing off
    /// (`abm/tables/shadow_pricing.py:202-214`).
    SampledRun(ShadowPriceMethod),
    /// The `simulation` method was asked for in a model other than
    /// workplace or school (`:216-225`).
    SimulationSelector,
}

/// The fit of one segment at one iteration.
///
/// For `ctramp` and `daysim` these are the rows of the `num_fail`,
/// `max_abs_diff`, and `max_rel_diff` tables ActivitySim logs. For
/// `simulation` ActivitySim logs one number per iteration for all segments
/// (failing zones, and the largest differences); the per-segment values
/// here are this engine's own breakdown of the same test.
#[derive(Clone, Debug, PartialEq)]
pub struct SegmentFit {
    pub segment: String,
    /// Zones outside tolerance for this segment (`num_fail`).
    pub zones_failing: usize,
    /// Zones in the size table.
    pub zones: usize,
    /// Largest absolute difference between desired and modeled size.
    pub max_abs_diff: f64,
    /// Largest relative difference among failing zones (NaN skipped).
    pub max_rel_diff: f64,
}

impl SegmentFit {
    /// Share of zones outside tolerance, 0 to 1.
    pub fn share_failing(&self) -> f64 {
        if self.zones == 0 {
            0.0
        } else {
            self.zones_failing as f64 / self.zones as f64
        }
    }
}

/// `check_fit` at one iteration (`abm/tables/shadow_pricing.py:572-703`).
#[derive(Clone, Debug, PartialEq)]
pub struct FitCheck {
    /// One entry per size table segment, in size table order. For
    /// `ctramp` and `daysim` the convergence test adds these counts. For
    /// `simulation` they are informational: a zone fails if it fails in any
    /// segment, and `total_fails` counts zones.
    pub segments: Vec<SegmentFit>,
    /// What the convergence test counts: zone and segment pairs outside
    /// tolerance (`ctramp`, `daysim`), or zones (`simulation`).
    pub total_fails: usize,
    /// How many of those it can count: zones times segments, or zones.
    pub total_tested: usize,
    /// Failures allowed (`FAIL_THRESHOLD` percent of `total_tested`).
    pub max_fail: f64,
    /// The most failures the test passes with: the whole part of `max_fail`
    /// (`ctramp`, `daysim`: `total_fails <= max_fail`), or `max_fail`
    /// rounded up (`simulation`: `total_fails <= ceil(max_fail)`).
    pub fails_allowed: usize,
    pub converged: bool,
}

impl FitCheck {
    /// Share of tested zones (or zone and segment pairs) outside tolerance.
    pub fn share_failing(&self) -> f64 {
        if self.total_tested == 0 {
            0.0
        } else {
            self.total_fails as f64 / self.total_tested as f64
        }
    }
}

/// One iteration of a location model.
#[derive(Clone, Debug)]
pub struct ShadowPriceIteration {
    /// 1-based.
    pub iteration: usize,
    /// Choices by zone and segment (int64), as `set_choices` counted them.
    pub modeled_size: Table,
    /// The shadow prices this iteration's choices were made with; `None`
    /// when shadow pricing is off.
    pub shadow_prices: Option<Table>,
    /// The fit test after the iteration; `None` when shadow pricing is off.
    pub fit: Option<FitCheck>,
    /// Simulation method: how many choosers were drawn, after this
    /// iteration, to choose again in the next one.
    pub resampled: Option<usize>,
}

/// What shadow pricing did in one location model, for the app.
#[derive(Clone, Debug)]
pub struct ShadowPricingReport {
    /// The step, for example `workplace_location`.
    pub step: String,
    /// `MODEL_SELECTOR`, for example `workplace`.
    pub model_selector: String,
    pub use_shadow_pricing: bool,
    /// Why shadow pricing did not run; `None` when it ran.
    pub off: Option<ShadowPricingOff>,
    pub method: Option<ShadowPriceMethod>,
    pub max_iterations: usize,
    /// The saved prices the run started from (warm start), if any.
    pub saved_shadow_prices: Option<PathBuf>,
    /// The destination size table (desired size).
    pub desired_size: Table,
    pub iterations: Vec<ShadowPriceIteration>,
}

impl ShadowPricingReport {
    /// Iterations run.
    pub fn iterations_run(&self) -> usize {
        self.iterations.len()
    }

    /// Whether the last fit test passed. False when shadow pricing is off.
    pub fn converged(&self) -> bool {
        self.last_fit().is_some_and(|f| f.converged)
    }

    /// The fit test after the last iteration.
    pub fn last_fit(&self) -> Option<&FitCheck> {
        self.iterations.last().and_then(|i| i.fit.as_ref())
    }

    /// For each segment, the share of zones outside tolerance at each
    /// iteration (empty when shadow pricing is off).
    pub fn share_failing_by_segment(&self) -> Vec<(String, Vec<f64>)> {
        let Some(first) = self.iterations.first().and_then(|i| i.fit.as_ref()) else {
            return Vec::new();
        };
        first
            .segments
            .iter()
            .enumerate()
            .map(|(k, s)| {
                let shares = self
                    .iterations
                    .iter()
                    .filter_map(|i| i.fit.as_ref())
                    .map(|f| f.segments[k].share_failing())
                    .collect();
                (s.segment.clone(), shares)
            })
            .collect()
    }

    /// One sentence for a planner, for example "workplace shadow pricing
    /// (ctramp) ran 10 of 10 iterations and did not converge; after the
    /// last, 29 of 100 zone and segment pairs (29.0 percent) were outside
    /// tolerance, and the fit test allows up to 10." When shadow pricing
    /// did not run, the sentence says why.
    pub fn summary(&self) -> String {
        let sel = &self.model_selector;
        if !self.use_shadow_pricing {
            return match self.off {
                Some(ShadowPricingOff::SampledRun(m)) => format!(
                    "{sel} shadow pricing was asked for and did not run: the {} method needs a run of every household (households_sample_size 0), and this run samples them; location choice ran once",
                    m.name()
                ),
                Some(ShadowPricingOff::SimulationSelector) => format!(
                    "{sel} shadow pricing was asked for and did not run: the simulation method covers only workplace and school; location choice ran once"
                ),
                Some(ShadowPricingOff::Setting) | None => format!(
                    "{sel} shadow pricing is off (use_shadow_pricing is false in the settings); location choice ran once"
                ),
            };
        }
        let method = self.method.map_or("", ShadowPriceMethod::name);
        let n = self.iterations_run();
        let start = if self.saved_shadow_prices.is_some() {
            ", starting from saved prices,"
        } else {
            ""
        };
        let Some(fit) = self.last_fit() else {
            return format!("{sel} shadow pricing ({method}){start} ran {n} iterations");
        };
        let what = match self.method {
            Some(ShadowPriceMethod::Simulation) => "zones",
            _ => "zone and segment pairs",
        };
        format!(
            "{sel} shadow pricing ({method}){start} ran {n} of {} iterations and {}; after the last, {} of {} {what} ({:.1} percent) were outside tolerance, and the fit test allows up to {}",
            self.max_iterations,
            if fit.converged {
                "converged"
            } else {
                "did not converge"
            },
            fit.total_fails,
            fit.total_tested,
            100.0 * fit.share_failing(),
            fit.fails_allowed,
        )
    }
}

/// The calculator for one location model.
#[derive(Clone, Debug)]
pub struct ShadowPriceCalculator {
    pub model_selector: String,
    /// `SEGMENT_IDS`: segment name and id, in settings order.
    pub segment_ids: Vec<(String, i64)>,
    /// The destination size table, sorted by zone (`desired_size`).
    pub desired_size: Table,
    pub use_shadow_pricing: bool,
    /// Why shadow pricing is off; `None` when it is on.
    pub off: Option<ShadowPricingOff>,
    /// Read only when shadow pricing is on.
    pub settings: Option<ShadowPriceSettings>,
    pub max_iterations: usize,
    /// Indexed like `desired_size`, one column per size table segment.
    pub shadow_prices: Option<Table>,
    /// Set when saved prices were loaded.
    pub saved_shadow_price_file_path: Option<PathBuf>,
    /// Set by [`ShadowPriceCalculator::set_choices`].
    pub modeled_size: Option<Table>,
    /// `choices_synced`: chooser IDs and chosen zones from the last
    /// [`ShadowPriceCalculator::set_choices`].
    choices_synced: (Vec<i64>, Vec<i64>),
    /// Simulation method: `self.target`, the land use column for each
    /// segment, in the targets' order.
    targets: Vec<(String, Column)>,
    /// Simulation method: persons drawn to choose again, ascending.
    pub sampled_persons: Vec<i64>,
    /// One entry per iteration so far.
    pub history: Vec<ShadowPriceIteration>,
    /// Whether [`SP_RNG_CHANNEL`] is registered (`_sp_rng_channel_registered`).
    sp_rng_channel_registered: bool,
}

/// `_SP_RNG_CHANNEL` (`abm/tables/shadow_pricing.py:705`): with explicit
/// error terms, the simulation method draws the persons who choose again
/// from this channel, which has its own offsets, so the per-pass reset of
/// the persons channel in location choice does not touch them.
pub const SP_RNG_CHANNEL: &str = "shadow_pricing_persons";

impl ShadowPriceCalculator {
    /// `load_shadow_price_calculator` (`abm/tables/shadow_pricing.py:1280-1351`)
    /// and `ShadowPriceCalculator.__init__` (`:145-335`) in a single process.
    pub fn load(p: &mut Pipeline, settings: &TourLocationSettings) -> Result<Self> {
        let Some(selector) = settings.model_selector.clone() else {
            bail!("MODEL_SELECTOR is required for location choice");
        };
        let mut use_shadow_pricing = p.config().settings().use_shadow_pricing()?;
        let mut off = (!use_shadow_pricing).then_some(ShadowPricingOff::Setting);
        let shadow = if use_shadow_pricing {
            Some(ShadowPriceSettings::read(p)?)
        } else {
            None
        };
        if let Some(sh) = &shadow {
            if sh.write_iteration_choices {
                bail!(
                    "shadow_pricing.yaml: WRITE_ITERATION_CHOICES (a trace file of every chooser's choice at every iteration) is not supported"
                );
            }
            // abm/tables/shadow_pricing.py:202-214: ctramp and daysim compare
            // modeled with desired size directly, which only makes sense for
            // a full run; upstream warns and turns shadow pricing off.
            let full_model_run = p.config().settings().households_sample_size()? == Some(0);
            if !full_model_run && sh.method != ShadowPriceMethod::Simulation {
                use_shadow_pricing = false;
                off = Some(ShadowPricingOff::SampledRun(sh.method));
            }
            // :216-225
            if use_shadow_pricing
                && !["workplace", "school"].contains(&selector.as_str())
                && sh.method == ShadowPriceMethod::Simulation
            {
                use_shadow_pricing = false;
                off = Some(ShadowPricingOff::SimulationSelector);
            }
        }
        // abm/tables/shadow_pricing.py:228-233
        let table = p.dataframe(&size_table_name(&selector))?;
        let mut order: Vec<usize> = (0..table.len()).collect();
        order.sort_by_key(|&i| table.index()[i]);
        let desired_size = table.take(&order);

        let mut spc = ShadowPriceCalculator {
            model_selector: selector,
            segment_ids: segment_ids(settings)?,
            desired_size,
            use_shadow_pricing,
            off,
            settings: shadow,
            // :284-285
            max_iterations: 1,
            shadow_prices: None,
            saved_shadow_price_file_path: None,
            modeled_size: None,
            choices_synced: (Vec::new(), Vec::new()),
            sp_rng_channel_registered: false,
            targets: Vec::new(),
            sampled_persons: Vec::new(),
            history: Vec::new(),
        };
        if !spc.use_shadow_pricing {
            return Ok(spc);
        }
        let sh = spc.settings.clone().expect("read above");

        // :255-283: saved prices (warm start) or initial prices (cold start).
        if sh.load_saved_shadow_prices {
            spc.read_saved_shadow_prices(p, settings)?;
        }
        let max_iterations = if spc.shadow_prices.is_some() {
            sh.max_iterations_saved
        } else {
            sh.max_iterations
        };
        // range(1, max_iterations + 1) is empty below 1, and upstream then
        // fails reading the choices of an iteration that never ran.
        let Ok(max_iterations) = usize::try_from(max_iterations) else {
            bail!("shadow_pricing.yaml: iteration count {max_iterations} must be at least 1");
        };
        if max_iterations == 0 {
            bail!("shadow_pricing.yaml: iteration count 0 must be at least 1");
        }
        spc.max_iterations = max_iterations;
        if spc.shadow_prices.is_none() {
            // :276-283: 1.0 for ctramp, 0.0 otherwise, float64.
            let initial = if sh.method == ShadowPriceMethod::Ctramp {
                1.0
            } else {
                0.0
            };
            let mut t = Table::new(
                "shadow_prices",
                spc.desired_size.index_name(),
                spc.desired_size.index().to_vec(),
            );
            for c in spc.desired_size.column_names() {
                t.set(c, Column::F64(vec![initial; spc.desired_size.len()]))?;
            }
            spc.shadow_prices = Some(t);
        }

        // :297-335: targets for the simulation method.
        if sh.method == ShadowPriceMethod::Simulation {
            let (key, targets) = match spc.model_selector.as_str() {
                "workplace" => (
                    "workplace_segmentation_targets",
                    &sh.workplace_segmentation_targets,
                ),
                _ => (
                    "school_segmentation_targets",
                    &sh.school_segmentation_targets,
                ),
            };
            let targets = targets.clone().unwrap_or_default();
            if targets.is_empty() {
                bail!("Need to supply {key} in shadow_pricing.yaml");
            }
            let land_use = p.dataframe("land_use")?;
            if land_use.index() != spc.desired_size.index() {
                bail!(
                    "the simulation shadow price method is supported only when land use zones, in order, equal the {} zones",
                    spc.desired_size.name()
                );
            }
            for (segment, target) in &targets {
                if !spc.desired_size.has(segment) {
                    bail!(
                        "{key}: {segment} is not in {:?}",
                        spc.desired_size.column_names()
                    );
                }
                if !land_use.has(target) {
                    bail!("{key}: {target} is not in landuse columns");
                }
                let column = land_use.column(target)?.clone();
                // Upstream sums a target with pandas, which leaves a missing
                // value out of the total (`desired_size.sum()`, `:652`,
                // `:898`) and then closes that zone. That is not ported.
                if column
                    .to_f64()
                    .is_some_and(|v| v.iter().any(|x| x.is_nan()))
                {
                    bail!(
                        "{key}: land use column {target}, the target of {segment}, has a missing value; the simulation shadow price method needs a target in every zone"
                    );
                }
                spc.targets.push((segment.clone(), column));
            }
            // check_fit and update_shadow_prices look up every segment's
            // target (`self.target[segment]`, a KeyError upstream).
            for (segment, _) in &spc.segment_ids {
                if !spc.targets.iter().any(|(s, _)| s == segment) {
                    bail!("{key} has no target for segment {segment}");
                }
            }
        }
        Ok(spc)
    }

    fn shadow_settings(&self) -> &ShadowPriceSettings {
        self.settings
            .as_ref()
            .expect("shadow settings are read when shadow pricing is on")
    }

    /// The method, when shadow pricing is on.
    pub fn method(&self) -> Option<ShadowPriceMethod> {
        self.use_shadow_pricing
            .then(|| self.shadow_settings().method)
    }

    /// `read_saved_shadow_prices` (`abm/tables/shadow_pricing.py:337-369`):
    /// `pd.read_csv(file_path, index_col=0)` of the first data folder that
    /// has `SAVED_SHADOW_PRICE_TABLE_NAME`. No name, or no file, is a cold
    /// start.
    fn read_saved_shadow_prices(
        &mut self,
        p: &Pipeline,
        settings: &TourLocationSettings,
    ) -> Result<()> {
        let Some(name) = &settings.saved_shadow_price_table_name else {
            return Ok(());
        };
        let Some(path) = p.data_file_path(name) else {
            return Ok(());
        };
        let t = read_shadow_prices_csv(&path, "shadow_prices")?;
        // Upstream keeps the file as read and aligns it by label wherever it
        // is used: a zone or segment the file lacks gets a NaN price, and a
        // file with the same zones or segments in another order works. Only
        // a file that matches the size table (index name, zones in order,
        // segments in order) is supported; any other is refused.
        if t.index_name() != self.desired_size.index_name()
            || t.index() != self.desired_size.index()
            || t.column_names() != self.desired_size.column_names()
        {
            bail!(
                "saved shadow prices {}: the index ({}) and columns ({:?}) must equal the {} table's zones, in order, and segments ({:?})",
                path.display(),
                t.index_name(),
                t.column_names(),
                self.desired_size.name(),
                self.desired_size.column_names()
            );
        }
        self.shadow_prices = Some(t);
        self.saved_shadow_price_file_path = Some(path);
        Ok(())
    }

    /// `dest_size_terms(segment)` (`abm/tables/shadow_pricing.py:979-1011`):
    /// `size_term` from the size table, `shadow_price_size_term_adjustment`
    /// (the ctramp price, else int64 1), and
    /// `shadow_price_utility_adjustment` (the daysim or simulation price,
    /// else int64 0), indexed by zone.
    pub fn dest_size_terms(&self, segment: &str) -> Result<Frame> {
        if !self.segment_ids.iter().any(|(s, _)| s == segment) {
            bail!("segment {segment} is not in SEGMENT_IDS");
        }
        let size = self.desired_size.column(segment)?;
        let size = match size {
            Column::F64(_) => size.clone(),
            other => bail!(
                "{} column {segment} is {}, expected float64",
                self.desired_size.name(),
                other.dtype()
            ),
        };
        let n = self.desired_size.len();
        let mut size_term_adjustment = Column::I64(vec![1; n]);
        let mut utility_adjustment = Column::I64(vec![0; n]);
        if self.use_shadow_pricing {
            let prices = self
                .shadow_prices
                .as_ref()
                .expect("set when shadow pricing is on")
                .column(segment)?
                .clone();
            match self.shadow_settings().method {
                ShadowPriceMethod::Ctramp => size_term_adjustment = prices,
                ShadowPriceMethod::Daysim | ShadowPriceMethod::Simulation => {
                    utility_adjustment = prices
                }
            }
        }
        let index = Index::new(
            Some(self.desired_size.index_name()),
            self.desired_size.index().to_vec(),
        );
        Ok(frame_with(
            index,
            vec![
                ("size_term", size),
                ("shadow_price_size_term_adjustment", size_term_adjustment),
                ("shadow_price_utility_adjustment", utility_adjustment),
            ],
        ))
    }

    /// `set_choices(choices, segment_ids)` (`abm/tables/shadow_pricing.py:522-552`)
    /// in one process: for each size table column, the number of choosers of
    /// that segment who chose each zone (`value_counts`, aligned to the size
    /// table's zones, missing zones 0, int64).
    pub fn set_choices(
        &mut self,
        chooser_ids: &[i64],
        choices: &[i64],
        chooser_segments: &[i64],
    ) -> Result<()> {
        if choices.len() != chooser_segments.len() || choices.len() != chooser_ids.len() {
            bail!("set_choices: one chooser ID and one segment id per choice are required");
        }
        let zones = self.desired_size.index().to_vec();
        let mut out = Table::new(
            "modeled_size",
            self.desired_size.index_name(),
            zones.clone(),
        );
        for seg_name in self.desired_size.column_names() {
            let Some(&(_, id)) = self.segment_ids.iter().find(|(s, _)| s == seg_name) else {
                bail!("size table column {seg_name} is not in SEGMENT_IDS");
            };
            let mut counts = vec![0i64; zones.len()];
            for (&z, &s) in choices.iter().zip(chooser_segments) {
                if s != id {
                    continue;
                }
                // The size table is sorted by zone.
                if let Ok(pos) = zones.binary_search(&z) {
                    counts[pos] += 1;
                }
            }
            out.set(seg_name, Column::I64(counts))?;
        }
        self.modeled_size = Some(out);
        self.choices_synced = (chooser_ids.to_vec(), choices.to_vec());
        Ok(())
    }

    /// Record the iteration just counted by `set_choices` (the state
    /// `write_trace_files` writes, `:1013-1046`), and write ActivitySim's
    /// trace files when the pipeline has an output folder.
    pub fn record_iteration(&mut self, p: &Pipeline, iteration: usize) -> Result<()> {
        let modeled_size = self
            .modeled_size
            .clone()
            .ok_or_else(|| Error::new("record_iteration before set_choices"))?;
        let shadow_prices = if self.use_shadow_pricing {
            self.shadow_prices.clone()
        } else {
            None
        };
        if let Some(dir) = p.output_dir() {
            let trace = dir.join("trace");
            let sel = &self.model_selector;
            if iteration == 1 {
                write_table_csv(
                    &self.desired_size,
                    &trace.join(format!("shadow_price_{sel}_desired_size.csv")),
                )?;
            }
            write_table_csv(
                &modeled_size,
                &trace.join(format!("shadow_price_{sel}_modeled_size_{iteration}.csv")),
            )?;
            if let Some(sp) = &shadow_prices {
                write_table_csv(
                    sp,
                    &trace.join(format!("shadow_price_{sel}_shadow_prices_{iteration}.csv")),
                )?;
            }
        }
        self.history.push(ShadowPriceIteration {
            iteration,
            modeled_size,
            shadow_prices,
            fit: None,
            resampled: None,
        });
        Ok(())
    }

    /// `check_fit(iteration)` (`abm/tables/shadow_pricing.py:572-703`):
    /// whether modeled size fits desired size closely enough to stop. The
    /// result is kept with the iteration's record.
    pub fn check_fit(&mut self, iteration: usize) -> Result<bool> {
        if !self.use_shadow_pricing {
            return Ok(false);
        }
        let fit = match self.shadow_settings().method {
            ShadowPriceMethod::Simulation => self.check_fit_simulation()?,
            _ => self.check_fit_size()?,
        };
        let converged = fit.converged;
        if let Some(last) = self.history.last_mut()
            && last.iteration == iteration
        {
            last.fit = Some(fit);
        }
        Ok(converged)
    }

    /// `check_fit` for ctramp and daysim (`:609-634`).
    fn check_fit_size(&self) -> Result<FitCheck> {
        let sh = self.shadow_settings();
        let modeled = self.modeled_size.as_ref().expect("set_choices ran");
        let n = self.desired_size.len();
        let mut segments = Vec::new();
        let mut total_fails = 0usize;
        for c in self.desired_size.column_names() {
            let desired = f64_column(&self.desired_size, c)?;
            let modeled = i64_column(modeled, c)?;
            let mut fails = 0usize;
            let mut max_abs = f64::NAN;
            let mut max_rel = f64::NAN;
            for z in 0..n {
                // :613 abs_diff = (desired_size - modeled_size).abs()
                let m = modeled[z] as f64;
                let abs_diff = (desired[z] - m).abs();
                // :615 rel_diff = abs_diff / modeled_size
                let mut rel = abs_diff / m;
                // :618 where(desired_size >= size_threshold, 0): zero unless
                // the test holds, so a NaN desired size also gives zero.
                let large_enough = desired[z] >= sh.size_threshold;
                if !large_enough {
                    rel = 0.0;
                }
                // :621-623 where(rel_diff > percent_tolerance / 100, 0): NaN
                // gives zero.
                let outside = rel > sh.percent_tolerance / 100.0;
                if !outside {
                    rel = 0.0;
                }
                if rel > 0.0 {
                    fails += 1;
                }
                max_abs = nan_max(max_abs, abs_diff);
                max_rel = nan_max(max_rel, rel);
            }
            total_fails += fails;
            segments.push(SegmentFit {
                segment: c.clone(),
                zones_failing: fails,
                zones: n,
                max_abs_diff: max_abs,
                max_rel_diff: max_rel,
            });
        }
        // :632 max_fail = (fail_threshold / 100.0) * iprod(desired_size.shape)
        let total_tested = n * self.desired_size.column_names().len();
        let max_fail = (sh.fail_threshold / 100.0) * total_tested as f64;
        Ok(FitCheck {
            segments,
            total_fails,
            total_tested,
            max_fail,
            fails_allowed: whole_count(max_fail.floor()),
            // :634
            converged: (total_fails as f64) <= max_fail,
        })
    }

    /// The target of a segment and the modeled size compared with it: the
    /// segment's own count plus every other segment with an equal target
    /// (`:886-895`, `:640-649`), and the two shares.
    fn segment_shares(&self, segment: &str) -> Result<SegmentShares> {
        let modeled = self.modeled_size.as_ref().expect("set_choices ran");
        let target = self.target(segment)?;
        let mut size = i64_column(modeled, segment)?;
        for (other, _) in &self.segment_ids {
            if other != segment && same_series(target, self.target(other)?) {
                for (a, b) in size.iter_mut().zip(i64_column(modeled, other)?) {
                    *a += b;
                }
            }
        }
        // desired_size / desired_size.sum(): an int64 target sums exactly,
        // a float64 one pairwise as NumPy does.
        let desired: Vec<f64> = target
            .to_f64()
            .ok_or_else(|| Error::new(format!("target of segment {segment} is not numeric")))?;
        let desired_total = match target {
            Column::F64(v) => np_row_sum(v),
            Column::F32(_) => bail!("float32 shadow pricing targets are not supported"),
            other => match other.to_i64() {
                Some(v) => v.iter().sum::<i64>() as f64,
                None => bail!("target of segment {segment} is not numeric"),
            },
        };
        let modeled_total = size.iter().sum::<i64>() as f64;
        let desired_share = desired.iter().map(|&d| d / desired_total).collect();
        let modeled_share = size.iter().map(|&m| m as f64 / modeled_total).collect();
        Ok(SegmentShares {
            desired,
            modeled: size,
            desired_share,
            modeled_share,
        })
    }

    fn target(&self, segment: &str) -> Result<&Column> {
        self.targets
            .iter()
            .find(|(s, _)| s == segment)
            .map(|(_, c)| c)
            .ok_or_else(|| Error::new(format!("no shadow pricing target for segment {segment}")))
    }

    /// `check_fit` for the simulation method (`:636-683`).
    fn check_fit_simulation(&self) -> Result<FitCheck> {
        let sh = self.shadow_settings();
        let n = self.desired_size.len();
        let pt = sh.percent_tolerance / 100.0;
        // rel_diff_df: one column per segment, in SEGMENT_IDS order.
        let mut rel_cols: Vec<Vec<f64>> = Vec::new();
        let mut abs_cols: Vec<Vec<f64>> = Vec::new();
        for (segment, _) in &self.segment_ids {
            let s = self.segment_shares(segment)?;
            let mut rel = vec![0.0; n];
            let mut abs = vec![0.0; n];
            for z in 0..n {
                abs[z] = (s.desired[z] - s.modeled[z] as f64).abs();
                let r = s.desired_share[z] / s.modeled_share[z];
                // :658-665: zero if the target is small or the ratio is within
                // tolerance; NaN and inf stay.
                rel[z] = if s.desired[z] <= sh.target_threshold || (1.0 - r).abs() < pt {
                    0.0
                } else {
                    r
                };
            }
            rel_cols.push(rel);
            abs_cols.push(abs);
        }
        // :669 rel_diff_df.max(axis=1): NaN skipped, NaN if every value is.
        let rel_max: Vec<f64> = (0..n)
            .map(|z| rel_cols.iter().fold(f64::NAN, |m, c| nan_max(m, c[z])))
            .collect();
        let total_fails = rel_max.iter().filter(|&&r| r > 0.0).count();
        let max_fail = (sh.fail_threshold / 100.0) * n as f64;
        // :681-683: global_pending_persons stays 1 in a single process, so
        // only the first test can pass.
        let converged = (total_fails as f64) <= max_fail.ceil();
        // Per-segment counts for the report, in size table order.
        let mut segments = Vec::new();
        for c in self.desired_size.column_names() {
            let k = self
                .segment_ids
                .iter()
                .position(|(s, _)| s == c)
                .ok_or_else(|| {
                    Error::new(format!("size table column {c} is not in SEGMENT_IDS"))
                })?;
            segments.push(SegmentFit {
                segment: c.clone(),
                zones_failing: rel_cols[k].iter().filter(|&&r| r > 0.0).count(),
                zones: n,
                max_abs_diff: abs_cols[k].iter().fold(f64::NAN, |m, &x| nan_max(m, x)),
                max_rel_diff: rel_cols[k].iter().fold(f64::NAN, |m, &x| nan_max(m, x)),
            });
        }
        Ok(FitCheck {
            segments,
            total_fails,
            total_tested: n,
            max_fail,
            fails_allowed: whole_count(max_fail.ceil()),
            converged,
        })
    }

    /// `update_shadow_prices` (`abm/tables/shadow_pricing.py:743-977`).
    /// `persons_merged` is the step's merged persons table, which the
    /// simulation method reads segments from.
    pub fn update_shadow_prices(&mut self, p: &mut Pipeline, persons_merged: &Table) -> Result<()> {
        if !self.use_shadow_pricing {
            bail!("update_shadow_prices with shadow pricing off");
        }
        if self.modeled_size.is_none() || self.shadow_prices.is_none() {
            bail!("update_shadow_prices before the first iteration's choices");
        }
        // :782
        self.ensure_sp_rng_channel(p, persons_merged)?;
        match self.shadow_settings().method {
            ShadowPriceMethod::Ctramp => self.update_ctramp(),
            ShadowPriceMethod::Daysim => self.update_daysim(),
            ShadowPriceMethod::Simulation => self.update_simulation(p, persons_merged),
        }
    }

    /// `_ensure_sp_rng_channel` (`:719-741`): with shadow pricing by the
    /// simulation method and explicit error terms, register
    /// [`SP_RNG_CHANNEL`] once for every person of `persons_merged`. It is
    /// added inside the step, so its rows are seeded for the step.
    fn ensure_sp_rng_channel(&mut self, p: &mut Pipeline, persons_merged: &Table) -> Result<()> {
        if self.sp_rng_channel_registered {
            return Ok(());
        }
        if !(self.use_shadow_pricing
            && self.shadow_settings().method == ShadowPriceMethod::Simulation
            && crate::eet::enabled(p)?)
        {
            return Ok(());
        }
        let domain = Table::new(
            SP_RNG_CHANNEL,
            SP_RNG_CHANNEL,
            persons_merged.index().to_vec(),
        );
        p.add_channel(SP_RNG_CHANNEL, &domain)?;
        self.sp_rng_channel_registered = true;
        Ok(())
    }

    /// `cleanup_rng_channel` (`:707-717`): drop [`SP_RNG_CHANNEL`] if it was
    /// registered, at the end of the location model.
    pub fn cleanup_rng_channel(&mut self, p: &mut Pipeline) {
        if !self.sp_rng_channel_registered {
            return;
        }
        p.drop_channel(SP_RNG_CHANNEL);
        self.sp_rng_channel_registered = false;
    }

    /// CTRAMP (`:784-804`): scale each price by desired over modeled size,
    /// damped; leave it unchanged where nothing was modeled.
    fn update_ctramp(&mut self) -> Result<()> {
        let d = self.shadow_settings().damping_factor;
        // :793
        if !(0.0 < d && d <= 1.0) {
            bail!("shadow_pricing.yaml: DAMPING_FACTOR {d} must be above 0 and at most 1");
        }
        let modeled = self.modeled_size.as_ref().expect("checked");
        let old = self.shadow_prices.as_ref().expect("checked");
        let mut new = Table::new("shadow_prices", old.index_name(), old.index().to_vec());
        for c in self.desired_size.column_names() {
            let desired = f64_column(&self.desired_size, c)?;
            let m = i64_column(modeled, c)?;
            let o = old
                .column(c)?
                .to_f64()
                .ok_or_else(|| Error::new(format!("shadow price column {c} is not numeric")))?;
            let v = (0..desired.len())
                .map(|z| {
                    // :795-797, in this order of operations.
                    let new_scale_factor = desired[z] / m[z] as f64;
                    let damped = 1.0 + (new_scale_factor - 1.0) * d;
                    let price = o[z] * damped;
                    // :801-803: where(modeled_size > 0, ..., shadow_prices)
                    if m[z] > 0 { price } else { o[z] }
                })
                .collect();
            new.set(c, Column::F64(v))?;
        }
        self.shadow_prices = Some(new);
        Ok(())
    }

    /// Daysim (`:806-852`): add the log of a target bounded by the percent
    /// and absolute tolerances over the modeled size.
    fn update_daysim(&mut self) -> Result<()> {
        let sh = self.shadow_settings();
        let absolute_tolerance = sh.daysim_absolute_tolerance;
        let percent_tolerance = sh.daysim_percent_tolerance / 100.0;
        // :826
        if !(0.0..=1.0).contains(&percent_tolerance) {
            bail!(
                "shadow_pricing.yaml: DAYSIM_PERCENT_TOLERANCE {} must be between 0 and 100",
                sh.daysim_percent_tolerance
            );
        }
        let modeled = self.modeled_size.as_ref().expect("checked");
        let old = self.shadow_prices.as_ref().expect("checked");
        let mut new = Table::new("shadow_prices", old.index_name(), old.index().to_vec());
        for c in self.desired_size.column_names() {
            let desired = f64_column(&self.desired_size, c)?;
            let m = i64_column(modeled, c)?;
            let o = old
                .column(c)?
                .to_f64()
                .ok_or_else(|| Error::new(format!("shadow price column {c} is not numeric")))?;
            let v = (0..desired.len())
                .map(|z| {
                    let mz = m[z] as f64;
                    let dz = desired[z];
                    // :828-844
                    let target = if mz > dz {
                        np_minimum(
                            mz,
                            np_minimum(dz * (1.0 + percent_tolerance), dz + absolute_tolerance),
                        )
                    } else {
                        np_maximum(
                            mz,
                            np_maximum(dz * (1.0 - percent_tolerance), dz - absolute_tolerance),
                        )
                    };
                    // :847-849: log(max(target, 0.01) / max(modeled, 1))
                    let adjustment =
                        tm_core::math::ln(np_maximum(target, 0.01) / (m[z].max(1) as f64));
                    o[z] + adjustment
                })
                .collect();
            new.set(c, Column::F64(v))?;
        }
        self.shadow_prices = Some(new);
        Ok(())
    }

    /// The simulation method (`:854-971`): for each segment, close zones
    /// whose share of choices meets or exceeds their share of the target
    /// (price -999; a closed zone stays closed), and draw choosers in
    /// closed zones outside tolerance to choose again, each with the zone's
    /// over-assignment rate as probability.
    fn update_simulation(&mut self, p: &mut Pipeline, persons_merged: &Table) -> Result<()> {
        let sh = self.shadow_settings().clone();
        let percent_tolerance = sh.percent_tolerance;
        // :873-884: each chooser's segment from persons_merged, by the
        // column SEGMENT_TO_NAME names for this model.
        let Some((_, segment_col)) = sh
            .segment_to_name
            .iter()
            .find(|(k, _)| *k == self.model_selector)
        else {
            bail!(
                "SEGMENT_TO_NAME has no persons column for {}",
                self.model_selector
            );
        };
        let segments_by_person = {
            let col = persons_merged
                .column(segment_col)?
                .to_i64()
                .ok_or_else(|| {
                    Error::new(format!("persons_merged.{segment_col} is not integer"))
                })?;
            let pos = persons_merged
                .positions_by_id()
                .map_err(|e| Error::new(e.to_string()))?;
            let (ids, _) = &self.choices_synced;
            ids.iter()
                .map(|id| pos.get(id).map(|&i| col[i]))
                .collect::<Vec<Option<i64>>>()
        };
        // :947-955: with explicit error terms the draws come from the
        // dedicated channel.
        let channel = if crate::eet::enabled(p)? {
            SP_RNG_CHANNEL.to_string()
        } else {
            p.channel_for_index(persons_merged.index_name())?
                .to_string()
        };
        let skip = p.skip_failed_choices()?;
        let zones = self.desired_size.index().to_vec();
        let n = zones.len();
        let mut sampled: Vec<i64> = Vec::new();
        let segment_ids = self.segment_ids.clone();
        for (segment, segment_id) in &segment_ids {
            let s = self.segment_shares(segment)?;
            // :901-903
            let sprice: Vec<f64> = (0..n)
                .map(|z| {
                    let r = s.desired_share[z] / s.modeled_share[z];
                    if r.is_nan() || r.is_infinite() {
                        0.0
                    } else {
                        r
                    }
                })
                .collect();
            // :906-918: -999 where sprice <= 1 + percent_tolerance / 100, else
            // 0; a zone already at -999 stays there.
            let prices = self.shadow_prices.as_mut().expect("checked");
            let old = prices.column(segment)?.clone();
            let open_or_closed =
                |z: usize| -> bool { sprice[z] <= 1.0 + percent_tolerance / 100.0 };
            let new_col = match &old {
                Column::F64(o) => Column::F64(
                    (0..n)
                        .map(|z| {
                            let new = if open_or_closed(z) { -999.0 } else { 0.0 };
                            if o[z] == -999.0 && new != -999.0 {
                                o[z]
                            } else {
                                new
                            }
                        })
                        .collect(),
                ),
                Column::I64(o) => Column::I64(
                    (0..n)
                        .map(|z| {
                            let new = if open_or_closed(z) { -999 } else { 0 };
                            if o[z] == -999 && new != -999 {
                                o[z]
                            } else {
                                new
                            }
                        })
                        .collect(),
                ),
                other => bail!("shadow price column {segment} is {}", other.dtype()),
            };
            let closed: Vec<bool> = match &new_col {
                Column::F64(v) => v.iter().map(|&x| x == -999.0).collect(),
                Column::I64(v) => v.iter().map(|&x| x == -999).collect(),
                _ => unreachable!(),
            };
            prices.set(segment, new_col)?;

            // :920-935
            let zonal_sample_rate: Vec<f64> = sprice.iter().map(|&x| 1.0 - x).collect();
            let outside_tol: Vec<bool> = zonal_sample_rate
                .iter()
                .map(|&r| r > percent_tolerance / 100.0)
                .collect();
            let small: Vec<bool> = s
                .desired
                .iter()
                .map(|&d| d <= sh.target_threshold)
                .collect();
            let (ids, choices) = &self.choices_synced;
            let mut person_ids = Vec::new();
            let mut rates = Vec::new();
            for (k, (&id, &zone)) in ids.iter().zip(choices).enumerate() {
                if segments_by_person[k] != Some(*segment_id) {
                    continue;
                }
                let Ok(z) = zones.binary_search(&zone) else {
                    continue;
                };
                if closed[z] && outside_tol[z] && !small[z] {
                    person_ids.push(id);
                    rates.push(zonal_sample_rate[z]);
                }
            }
            // :939 the segment is converged if every zone is closed.
            let converged = closed.iter().all(|&c| c);
            if person_ids.is_empty() || converged {
                continue;
            }
            // :944-964: probabilities [1 - rate, rate]; make_choices draws one
            // uniform per chooser from the persons stream, or with explicit
            // error terms from SP_RNG_CHANNEL.
            let probs: Vec<f64> = rates.iter().flat_map(|&r| [1.0 - r, r]).collect();
            let pm = MatrixRef::new(&probs, person_ids.len(), 2)
                .map_err(|e| Error::new(e.to_string()))?;
            let (made, _) = tm_choice::logit::draw_and_make_choices(
                p.rng_mut(),
                &channel,
                &person_ids,
                pm,
                false,
                skip,
            )
            .map_err(|e| Error::new(e.to_string()).context("shadow price simulation draws"))?;
            if !made.failed.is_empty() {
                bail!("shadow price simulation draws: probabilities do not add up to 1");
            }
            for (id, &c) in person_ids.iter().zip(&made.choices) {
                if c == 1 {
                    sampled.push(*id);
                }
            }
        }
        sampled.sort_unstable();
        if let Some(last) = self.history.last_mut() {
            last.resampled = Some(sampled.len());
        }
        self.sampled_persons = sampled;
        Ok(())
    }

    /// The report for the app.
    pub fn report(&self, step: &str) -> ShadowPricingReport {
        ShadowPricingReport {
            step: step.to_string(),
            model_selector: self.model_selector.clone(),
            use_shadow_pricing: self.use_shadow_pricing,
            off: self.off,
            method: self.method(),
            max_iterations: self.max_iterations,
            saved_shadow_prices: self.saved_shadow_price_file_path.clone(),
            desired_size: self.desired_size.clone(),
            iterations: self.history.clone(),
        }
    }
}

struct SegmentShares {
    desired: Vec<f64>,
    modeled: Vec<i64>,
    desired_share: Vec<f64>,
    modeled_share: Vec<f64>,
}

/// `Series.equals`: same dtype, and equal values with NaN equal to NaN.
fn same_series(a: &Column, b: &Column) -> bool {
    if a.dtype() != b.dtype() || a.len() != b.len() {
        return false;
    }
    match (a, b) {
        (Column::F64(x), Column::F64(y)) => x
            .iter()
            .zip(y)
            .all(|(p, q)| p == q || (p.is_nan() && q.is_nan())),
        _ => match (a.to_i64(), b.to_i64()) {
            (Some(x), Some(y)) => x == y,
            _ => match (a.to_f64(), b.to_f64()) {
                (Some(x), Some(y)) => x
                    .iter()
                    .zip(&y)
                    .all(|(p, q)| p == q || (p.is_nan() && q.is_nan())),
                _ => false,
            },
        },
    }
}

/// A whole number of failures as a count: 0 for a negative or NaN value.
fn whole_count(x: f64) -> usize {
    if x > 0.0 { x as usize } else { 0 }
}

/// pandas `max` with `skipna`: NaN only if both are NaN.
fn nan_max(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a >= b {
        a
    } else {
        b
    }
}

/// `np.minimum`: NaN if either is NaN.
fn np_minimum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a <= b {
        a
    } else {
        b
    }
}

/// `np.maximum`: NaN if either is NaN.
fn np_maximum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a >= b {
        a
    } else {
        b
    }
}

fn f64_column(t: &Table, c: &str) -> Result<Vec<f64>> {
    t.column(c)?
        .to_f64()
        .ok_or_else(|| Error::new(format!("{}.{c} is not numeric", t.name())))
}

fn i64_column(t: &Table, c: &str) -> Result<Vec<i64>> {
    t.column(c)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{}.{c} is not an integer column", t.name())))
}

/// `pd.read_csv(path, index_col=0)` of a shadow price table: the first
/// column (integers) is the index, the rest are int64 or float64 columns.
pub fn read_shadow_prices_csv(path: &Path, name: &str) -> Result<Table> {
    let f = crate::pandas_csv::read_file(path, CsvOptions::default())
        .map_err(|e| e.context(format!("reading {}", path.display())))?;
    if f.names.is_empty() {
        bail!("{}: no columns", path.display());
    }
    let index = match &f.columns[0] {
        CsvColumn::Int(v) => v.clone(),
        other => bail!(
            "{}: the first column ({}) must hold integer zone IDs, found {}",
            path.display(),
            f.names[0],
            other.dtype_name()
        ),
    };
    let mut t = Table::new(name, &f.names[0], index);
    for (n, c) in f.names.iter().zip(&f.columns).skip(1) {
        let col = match c {
            CsvColumn::Int(v) => Column::I64(v.clone()),
            CsvColumn::Float(v) => Column::F64(v.clone()),
            other => bail!(
                "{}: column {n} must be numeric, found {}",
                path.display(),
                other.dtype_name()
            ),
        };
        t.set(n, col)?;
    }
    Ok(t)
}

/// `df.to_csv(path)` for a table with a named integer index and int64 or
/// float64 columns, as `write_df_csv(..., transpose=False)` writes the
/// shadow price trace files: a header, then one line per row, floats as
/// Python's `repr`, NaN as an empty field.
pub fn write_table_csv(t: &Table, path: &Path) -> Result<()> {
    let mut out = String::new();
    out.push_str(t.index_name());
    for c in t.column_names() {
        out.push(',');
        out.push_str(c);
    }
    out.push('\n');
    let cols: Vec<&Column> = t
        .column_names()
        .iter()
        .map(|c| t.column(c))
        .collect::<std::result::Result<_, _>>()?;
    for (r, id) in t.index().iter().enumerate() {
        out.push_str(&id.to_string());
        for c in &cols {
            out.push(',');
            match c {
                Column::F64(v) => {
                    if !v[r].is_nan() {
                        out.push_str(&python_float_repr(v[r]));
                    }
                }
                other => match other.to_i64() {
                    Some(v) => out.push_str(&v[r].to_string()),
                    None => bail!(
                        "{}: writing a {} column is not supported",
                        t.name(),
                        other.dtype()
                    ),
                },
            }
        }
        out.push('\n');
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::new(format!("creating {}: {e}", dir.display())))?;
    }
    std::fs::write(path, out).map_err(|e| Error::new(format!("writing {}: {e}", path.display())))
}

/// Python's `repr(float)`: the shortest digits that read back to the same
/// value, in fixed notation when the decimal exponent is from -4 to 15 and
/// scientific otherwise (`e+17`, `e-05`), with `.0` added to a whole number
/// in fixed notation (`format_float_short`, mode `r`).
pub fn python_float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    // Rust's `{:e}` gives the shortest digits that read back to `x`, and
    // the closest ones when several strings of that length do. It differs
    // from Python only on an exact tie between two such strings (a value
    // such as n + 0.25 near 1.8e15, whose 17th digit is exactly 5): Rust
    // rounds the last digit up (...630.3), Python rounds it to even
    // (...630.2). `{:.*e}` rounds exactly, ties to even, so its digits at
    // the shortest length `k` are Python's whenever they read back to `x`.
    // They do not always: just below a power of two the rounding interval
    // is half as wide, and for 46 powers of two (2^89 and 2^-24 among them)
    // the rounded digits fall outside it. Rust's shortest digits are then
    // the only ones of that length that read back, and they are Python's.
    let a = x.abs();
    let shortest = format!("{a:e}");
    let k = shortest
        .split_once('e')
        .expect("exponent")
        .0
        .chars()
        .filter(char::is_ascii_digit)
        .count();
    let rounded = format!("{:.*e}", k - 1, a);
    let s = if rounded.parse::<f64>() == Ok(a) {
        rounded
    } else {
        shortest
    };
    let (mantissa, exp) = s.split_once('e').expect("exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let sign = if x.is_sign_negative() { "-" } else { "" };
    // The decimal point sits `decpt` digits from the left of `digits`.
    let decpt = exp + 1;
    if digits == "0" {
        return format!("{sign}0.0");
    }
    if decpt <= -4 || decpt > 16 {
        let (first, rest) = digits.split_at(1);
        let e = decpt - 1;
        let esign = if e < 0 { '-' } else { '+' };
        let m = if rest.is_empty() {
            first.to_string()
        } else {
            format!("{first}.{rest}")
        };
        return format!("{sign}{m}e{esign}{:02}", e.abs());
    }
    let n = digits.len() as i32;
    if decpt <= 0 {
        format!("{sign}0.{}{digits}", "0".repeat((-decpt) as usize))
    } else if decpt >= n {
        format!("{sign}{digits}{}.0", "0".repeat((decpt - n) as usize))
    } else {
        let (a, b) = digits.split_at(decpt as usize);
        format!("{sign}{a}.{b}")
    }
}

/// Sorted, distinct person IDs in `ids` that are also in `keep`.
pub fn rows_in(ids: &[i64], keep: &[i64]) -> Vec<usize> {
    let keep: BTreeSet<i64> = keep.iter().copied().collect();
    (0..ids.len()).filter(|&i| keep.contains(&ids[i])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_repr_matches_known_values() {
        // Values and texts from ActivitySim's own trace files and Python.
        for (x, s) in [
            (1.0, "1.0"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (24.5, "24.5"),
            (30.083333333333332, "30.083333333333332"),
            (2891172840960898.5, "2891172840960898.5"),
            (4.800851539030888e17, "4.800851539030888e+17"),
            (1e16, "1e+16"),
            (1234567890123456.0, "1234567890123456.0"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (-999.0, "-999.0"),
            (123456789012345680.0, "1.2345678901234568e+17"),
            (8679.220000000001, "8679.220000000001"),
            // From a reference trace file: this value is n + 0.25, so two
            // 17-digit strings read back to it and are equally close.
            // Python rounds the tie to even; Rust's `{:e}` rounds it up.
            (1830056454200630.2, "1830056454200630.2"),
            // More exact ties: n + 0.125 near 1.2e14, and a power of two.
            (124302256496343.0 + 0.125, "124302256496343.12"),
            (2f64.powi(-25), "2.9802322387695312e-08"),
            // Powers of two whose correctly rounded digits at the shortest
            // length do not read back (texts from Python 3.13).
            (2f64.powi(89), "6.189700196426902e+26"),
            (2f64.powi(122), "5.316911983139664e+36"),
            (2f64.powi(-24), "5.960464477539063e-08"),
            (2f64.powi(-44), "5.684341886080802e-14"),
            (2f64.powi(-1017), "7.120236347223045e-307"),
            (-(2f64.powi(89)), "-6.189700196426902e+26"),
            // The ends of the range, and two classic hard cases.
            (5e-324, "5e-324"),
            (2.2250738585072014e-308, "2.2250738585072014e-308"),
            (f64::MAX, "1.7976931348623157e+308"),
            // 1e23 is not a double; the nearest one prints as "1e+23".
            (1e23, "1e+23"),
            (8.41e21, "8.41e+21"),
            (0.1 + 0.2, "0.30000000000000004"),
            (999999999999999.9, "999999999999999.9"),
            (9.999999999999999e-5, "9.999999999999999e-05"),
        ] {
            assert_eq!(python_float_repr(x), s, "{x:e}");
            assert_eq!(
                python_float_repr(x).parse::<f64>(),
                Ok(x),
                "{s} does not read back"
            );
        }
        assert_eq!(python_float_repr(f64::INFINITY), "inf");
        assert_eq!(python_float_repr(f64::NEG_INFINITY), "-inf");
        assert_eq!(python_float_repr(f64::NAN), "nan");
    }

    /// Every power of two prints as text that reads back to it. (The digits
    /// correctly rounded at the shortest length do not, for 46 of them.)
    #[test]
    fn python_repr_reads_back_for_every_power_of_two() {
        for e in -1074..=1023 {
            let x = if e < -1022 {
                f64::from_bits(1u64 << (e + 1074))
            } else {
                2f64.powi(e)
            };
            for v in [x, -x] {
                assert_eq!(python_float_repr(v).parse::<f64>(), Ok(v), "2^{e}");
            }
        }
    }

    #[test]
    fn nan_max_skips_nan() {
        assert_eq!(nan_max(f64::NAN, 2.0), 2.0);
        assert_eq!(nan_max(3.0, f64::NAN), 3.0);
        assert!(nan_max(f64::NAN, f64::NAN).is_nan());
        assert_eq!(nan_max(1.0, f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn series_equality_needs_the_same_dtype() {
        let a = Column::I64(vec![1, 2]);
        let b = Column::F64(vec![1.0, 2.0]);
        assert!(!same_series(&a, &b));
        assert!(same_series(&a, &a.clone()));
        let c = Column::F64(vec![1.0, f64::NAN]);
        assert!(same_series(&c, &c.clone()));
    }
}

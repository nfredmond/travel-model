//! A model's configuration, read the way ActivitySim reads it.
//!
//! [`Config::open`] takes an ordered list of config folders (an override
//! folder first, the pack's `configs` last), merges `settings.yaml` with
//! `inherit_settings`, and from there hands out model settings, specs,
//! coefficients, coefficient templates, nests, constants, and the network
//! settings. Typed views exist for the first six steps and tour mode choice;
//! [`Config::model_settings`] and [`ModelSettings::get`] reach everything else.

mod models;
mod settings;
mod spec;

use std::path::{Path, PathBuf};

pub use models::{
    AccessibilitySettings, AnnotateTable, InitializeTables, LogitSettings, LogitType,
    ModelSettings, PerSegment, Preprocessor, TourLocationSettings, TourModeSettings, csv_name,
    is_file_key,
};
pub use settings::{ConfigDirs, SettingsFile};
pub use spec::{
    AssignmentRow, AssignmentSpec, CoefficientMatrix, CoefficientTemplate, Coefficients, Nest,
    NestNode, SPEC_DESCRIPTION_NAME, SPEC_EXPRESSION_NAME, SPEC_LABEL_NAME, Spec, SpecRow,
    cell_text, eval_cell, python_float_repr, python_strip,
};

use crate::error::{Error, Result, bail};
use crate::los::TimePeriods;
use crate::pandas_csv::{self, CsvFrame, CsvOptions};
use crate::yaml::{Mapping, Value};

/// `index_col` in an input table entry: absent (use the canonical index
/// name), explicitly null (no index), or a column name.
#[derive(Clone, Debug, PartialEq)]
pub enum IndexCol {
    NotSet,
    None,
    Name(String),
}

/// One entry of `input_table_list` (`InputTable`, `core/configuration/top.py:13`).
#[derive(Clone, Debug)]
pub struct InputTableSettings {
    pub tablename: String,
    pub filename: Option<String>,
    pub index_col: IndexCol,
    pub rename_columns: Vec<(String, String)>,
    pub recode_columns: Vec<(String, String)>,
    pub keep_columns: Option<Vec<String>>,
    pub drop_columns: Option<Vec<String>>,
    pub h5_tablename: Option<String>,
    pub dtypes: Vec<(String, String)>,
}

fn str_pairs(v: Option<&Value>, what: &str) -> Result<Vec<(String, String)>> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Map(m)) => m
            .iter()
            .map(|(k, v)| match (k, v) {
                (Value::Str(a), Value::Str(b)) => Ok((a.clone(), b.clone())),
                _ => Err(Error::new(format!(
                    "{what}: entries must be strings, found {k:?}: {v:?}"
                ))),
            })
            .collect(),
        Some(other) => bail!("{what} must be a mapping, found {}", other.type_name()),
    }
}

fn opt_str_list(v: Option<&Value>, what: &str) -> Result<Option<Vec<String>>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Seq(items)) => Ok(Some(
            items
                .iter()
                .map(|i| {
                    i.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| Error::new(format!("{what}: {i:?} is not a string")))
                })
                .collect::<Result<_>>()?,
        )),
        Some(other) => bail!("{what} must be a list, found {}", other.type_name()),
    }
}

impl InputTableSettings {
    pub fn from_value(v: &Value) -> Result<InputTableSettings> {
        let m = v
            .as_map()
            .ok_or_else(|| Error::new("input_table_list items must be mappings"))?;
        let s = |k: &str| -> Result<Option<String>> {
            match m.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Str(s)) => Ok(Some(s.clone())),
                Some(other) => bail!(
                    "input table {k} must be a string, found {}",
                    other.type_name()
                ),
            }
        };
        let tablename =
            s("tablename")?.ok_or_else(|| Error::new("input table entry needs tablename"))?;
        let index_col = match m.get("index_col") {
            None => IndexCol::NotSet,
            Some(Value::Null) => IndexCol::None,
            Some(Value::Str(s)) if s == "NOTSET" => IndexCol::NotSet,
            Some(Value::Str(s)) => IndexCol::Name(s.clone()),
            Some(other) => bail!(
                "{tablename}: index_col must be a string or null, found {}",
                other.type_name()
            ),
        };
        Ok(InputTableSettings {
            filename: s("filename")?,
            index_col,
            rename_columns: str_pairs(m.get("rename_columns"), "rename_columns")?,
            recode_columns: str_pairs(m.get("recode_columns"), "recode_columns")?,
            keep_columns: opt_str_list(m.get("keep_columns"), "keep_columns")?,
            drop_columns: opt_str_list(m.get("drop_columns"), "drop_columns")?,
            h5_tablename: s("h5_tablename")?,
            dtypes: str_pairs(m.get("dtypes"), "dtypes")?,
            tablename,
        })
    }
}

/// The top-level `settings.yaml` after inheritance, with typed access to the
/// settings this crate uses and their ActivitySim defaults
/// (`Settings`, `core/configuration/top.py:228`).
#[derive(Clone, Debug)]
pub struct TopSettings {
    pub file: SettingsFile,
}

impl TopSettings {
    pub fn raw(&self) -> &Mapping {
        &self.file.values
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.file.values.get(key)
    }

    fn bool_or(&self, key: &str, default: bool) -> Result<bool> {
        match self.get(key) {
            None => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => bail!(
                "settings.yaml: {key} must be true or false, found {}",
                other.type_name()
            ),
        }
    }

    fn opt_int(&self, key: &str) -> Result<Option<i64>> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Int(i)) => Ok(Some(*i)),
            Some(other) => bail!(
                "settings.yaml: {key} must be an integer, found {}",
                other.type_name()
            ),
        }
    }

    /// `models`: the step list.
    pub fn models(&self) -> Result<Option<Vec<String>>> {
        opt_str_list(self.get("models"), "models")
    }

    pub fn input_table_list(&self) -> Result<Vec<InputTableSettings>> {
        match self.get("input_table_list") {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Seq(items)) => items.iter().map(InputTableSettings::from_value).collect(),
            Some(other) => bail!(
                "input_table_list must be a list, found {}",
                other.type_name()
            ),
        }
    }

    /// Default `None` (no sampling unless set).
    pub fn households_sample_size(&self) -> Result<Option<i64>> {
        self.opt_int("households_sample_size")
    }

    /// Default 0.
    pub fn rng_base_seed(&self) -> Result<Option<i64>> {
        match self.get("rng_base_seed") {
            None => Ok(Some(0)),
            _ => self.opt_int("rng_base_seed"),
        }
    }

    /// Default false.
    pub fn recode_pipeline_columns(&self) -> Result<bool> {
        self.bool_or("recode_pipeline_columns", false)
    }

    /// Default false. A string value (a sharrow mode) counts as on.
    pub fn sharrow(&self) -> Result<bool> {
        match self.get("sharrow") {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(Value::Str(_)) => Ok(true),
            Some(other) => bail!(
                "settings.yaml: sharrow must be a boolean or a mode name, found {}",
                other.type_name()
            ),
        }
    }

    /// Default false.
    pub fn use_shadow_pricing(&self) -> Result<bool> {
        self.bool_or("use_shadow_pricing", false)
    }

    /// Default true (new in ActivitySim 1.6).
    pub fn skip_failed_choices(&self) -> Result<bool> {
        self.bool_or("skip_failed_choices", true)
    }

    pub fn trace_hh_id(&self) -> Result<Option<i64>> {
        self.opt_int("trace_hh_id")
    }

    /// Default 0.
    pub fn chunk_size(&self) -> Result<i64> {
        Ok(self.opt_int("chunk_size")?.unwrap_or(0))
    }
}

/// The network settings file (`NetworkSettings`, `core/configuration/network.py`).
#[derive(Clone, Debug)]
pub struct NetworkSettings {
    pub file: SettingsFile,
    pub zone_system: i64,
    pub time_periods: TimePeriods,
}

impl NetworkSettings {
    /// The `taz_skims` entry: a file name, a list of names, or the `omx`
    /// name of a mapping.
    pub fn taz_skim_files(&self) -> Vec<String> {
        match self.file.get("taz_skims") {
            Some(Value::Str(s)) => vec![s.clone()],
            Some(Value::Seq(items)) => items
                .iter()
                .filter_map(|i| i.as_str().map(str::to_string))
                .collect(),
            Some(Value::Map(m)) => m
                .get("omx")
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

/// A model configuration: config folders plus the merged top-level settings.
#[derive(Clone, Debug)]
pub struct Config {
    dirs: ConfigDirs,
    settings: TopSettings,
}

impl Config {
    /// Open config folders in search order and read `settings.yaml`.
    pub fn open<P: AsRef<Path>>(dirs: &[P]) -> Result<Config> {
        let dirs = ConfigDirs::new(dirs)?;
        let file = dirs.read_settings_file("settings.yaml", true)?;
        Ok(Config {
            dirs,
            settings: TopSettings { file },
        })
    }

    pub fn dirs(&self) -> &ConfigDirs {
        &self.dirs
    }

    pub fn settings(&self) -> &TopSettings {
        &self.settings
    }

    /// Path of a config file, from the first folder that has it.
    pub fn file_path(&self, file_name: &str) -> Result<PathBuf> {
        self.dirs.require(file_name)
    }

    /// Any model settings file, merged across folders (`read_model_settings`,
    /// which does not require the file to exist).
    pub fn model_settings(&self, file_name: &str) -> Result<ModelSettings> {
        let f = self.dirs.read_settings_file(file_name, false)?;
        Ok(ModelSettings {
            file_name: file_name.to_string(),
            values: f.values,
            source_files: f.source_files,
        })
    }

    /// `constants.yaml` (`State.get_global_constants`): empty if absent.
    pub fn global_constants(&self) -> Result<Mapping> {
        Ok(self
            .dirs
            .read_settings_file("constants.yaml", false)?
            .values)
    }

    pub fn network_settings(&self) -> Result<NetworkSettings> {
        let file = self.dirs.read_settings_file("network_los.yaml", true)?;
        let zone_system = match file.get("zone_system") {
            Some(Value::Int(z)) => *z,
            other => bail!("network_los.yaml: zone_system must be an integer, found {other:?}"),
        };
        let tp = file
            .get("skim_time_periods")
            .ok_or_else(|| Error::new("network_los.yaml: skim_time_periods is required"))?;
        let time_periods = TimePeriods::from_value(tp)
            .map_err(|e| e.context("network_los.yaml skim_time_periods"))?;
        Ok(NetworkSettings {
            file,
            zone_system,
            time_periods,
        })
    }

    /// A simulate or interaction spec (`read_model_spec`; ".csv" added if missing).
    pub fn spec(&self, file_name: &str) -> Result<Spec> {
        Spec::read(&self.file_path(&csv_name(file_name))?)
    }

    /// An annotation spec (`read_assignment_spec`; ".csv" added if missing).
    pub fn assignment_spec(&self, file_name: &str) -> Result<AssignmentSpec> {
        AssignmentSpec::read(&self.file_path(&csv_name(file_name))?)
    }

    pub fn coefficients(&self, file_name: &str) -> Result<Coefficients> {
        Coefficients::read(&self.file_path(file_name)?)
    }

    pub fn coefficient_template(&self, file_name: &str) -> Result<CoefficientTemplate> {
        CoefficientTemplate::read(&self.file_path(file_name)?)
    }

    /// Any other CSV in the config folders (alternatives, size terms,
    /// probability tables), read as `pd.read_csv(comment="#")`.
    pub fn csv(&self, file_name: &str) -> Result<CsvFrame> {
        pandas_csv::read_file(&self.file_path(file_name)?, CsvOptions::default())
    }

    /// `get_segment_coefficients` for a templated model (both COEFFICIENTS
    /// and COEFFICIENT_TEMPLATE set).
    pub fn segment_coefficients(
        &self,
        logit: &LogitSettings,
        segment: &str,
    ) -> Result<Coefficients> {
        let (Some(c), Some(t)) = (&logit.coefficients, &logit.coefficient_template) else {
            bail!(
                "segment coefficients need both COEFFICIENTS and COEFFICIENT_TEMPLATE (the legacy forms are not supported)"
            );
        };
        self.coefficient_template(t)?
            .segment_coefficients(&self.coefficients(c)?, segment)
    }

    /// The float32 coefficient matrix for a model's own spec, as
    /// `simulate.eval_coefficients` returns it.
    pub fn coefficient_matrix(
        &self,
        spec: &Spec,
        coefficients: &Coefficients,
    ) -> Result<CoefficientMatrix> {
        spec.eval_coefficients(coefficients, self.settings.sharrow()?)
    }

    /// Evaluated nests for a nested logit model.
    pub fn nests(
        &self,
        logit: &LogitSettings,
        coefficients: &Coefficients,
    ) -> Result<Option<Nest>> {
        logit
            .nests
            .as_ref()
            .map(|v| Nest::from_value(v, coefficients))
            .transpose()
    }

    pub fn initialize_landuse(&self) -> Result<InitializeTables> {
        InitializeTables::from_settings(&self.model_settings("initialize_landuse.yaml")?)
    }

    pub fn initialize_households(&self) -> Result<InitializeTables> {
        InitializeTables::from_settings(&self.model_settings("initialize_households.yaml")?)
    }

    pub fn accessibility(&self) -> Result<AccessibilitySettings> {
        AccessibilitySettings::from_settings(&self.model_settings("accessibility.yaml")?)
    }

    pub fn school_location(&self) -> Result<TourLocationSettings> {
        TourLocationSettings::from_settings(&self.model_settings("school_location.yaml")?)
    }

    pub fn workplace_location(&self) -> Result<TourLocationSettings> {
        TourLocationSettings::from_settings(&self.model_settings("workplace_location.yaml")?)
    }

    pub fn auto_ownership(&self) -> Result<LogitSettings> {
        LogitSettings::from_settings(&self.model_settings("auto_ownership.yaml")?)
    }

    pub fn tour_mode_choice(&self) -> Result<TourModeSettings> {
        TourModeSettings::from_settings(&self.model_settings("tour_mode_choice.yaml")?)
    }
}

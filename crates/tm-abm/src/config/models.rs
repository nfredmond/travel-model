//! Typed views of the model settings the first steps need. Every view keeps
//! the raw merged mapping, so a later step can read any other key with
//! [`ModelSettings::get`] before it has a typed view of its own.

use crate::error::{Error, Result, bail};
use crate::yaml::{Mapping, Value};

/// A model settings file (`read_model_settings`) after inheritance.
#[derive(Clone, Debug)]
pub struct ModelSettings {
    pub file_name: String,
    pub values: Mapping,
    pub source_files: Vec<std::path::PathBuf>,
}

impl ModelSettings {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    fn ctx(&self, key: &str) -> String {
        format!("{} key '{key}'", self.file_name)
    }

    /// A string setting; `None` if absent or null.
    pub fn opt_str(&self, key: &str) -> Result<Option<String>> {
        opt_str(self.get(key)).map_err(|e| e.context(self.ctx(key)))
    }

    pub fn req_str(&self, key: &str) -> Result<String> {
        self.opt_str(key)?
            .ok_or_else(|| Error::new(format!("{} is required", self.ctx(key))))
    }

    pub fn opt_i64(&self, key: &str) -> Result<Option<i64>> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Int(i)) => Ok(Some(*i)),
            Some(other) => bail!(
                "{} must be an integer, found {}",
                self.ctx(key),
                other.type_name()
            ),
        }
    }

    pub fn opt_bool(&self, key: &str) -> Result<Option<bool>> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(other) => bail!(
                "{} must be true or false, found {}",
                self.ctx(key),
                other.type_name()
            ),
        }
    }

    pub fn str_list(&self, key: &str) -> Result<Vec<String>> {
        str_list(self.get(key)).map_err(|e| e.context(self.ctx(key)))
    }

    /// The `CONSTANTS` mapping (empty if absent), as `config.get_model_constants`.
    pub fn constants(&self) -> Result<Mapping> {
        match self.get("CONSTANTS") {
            None | Some(Value::Null) => Ok(Mapping::new()),
            Some(Value::Map(m)) => Ok(m.clone()),
            Some(other) => bail!(
                "{} must be a mapping, found {}",
                self.ctx("CONSTANTS"),
                other.type_name()
            ),
        }
    }

    pub fn preprocessor(&self, key: &str) -> Result<Option<Preprocessor>> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => Preprocessor::from_value(v)
                .map(Some)
                .map_err(|e| e.context(self.ctx(key))),
        }
    }

    /// A setting that holds one preprocessor or a list of them
    /// (`PreprocessorSettings | list[PreprocessorSettings]`,
    /// `core/configuration/logit.py:60`), in order, as
    /// `annotate_preprocessors` takes it (`core/expressions.py:225-231`):
    /// absent, null, or an empty list gives none.
    pub fn preprocessors(&self, key: &str) -> Result<Vec<Preprocessor>> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Seq(items)) => items
                .iter()
                .map(Preprocessor::from_value)
                .collect::<Result<Vec<_>>>()
                .map_err(|e| e.context(self.ctx(key))),
            Some(v) => Ok(vec![
                Preprocessor::from_value(v).map_err(|e| e.context(self.ctx(key)))?,
            ]),
        }
    }

    /// A number setting (`float` in the pydantic model, which also takes an
    /// integer); `None` if absent or null.
    pub fn opt_f64(&self, key: &str) -> Result<Option<f64>> {
        match self.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Float(f)) => Ok(Some(*f)),
            Some(Value::Int(i)) => Ok(Some(*i as f64)),
            Some(other) => bail!(
                "{} must be a number, found {}",
                self.ctx(key),
                other.type_name()
            ),
        }
    }

    /// Every file name this model's settings refer to, with the key path
    /// that names it, in mapping order. A value counts as a file reference if
    /// its key is `SPEC`, ends in `_SPEC`, contains `COEFFICIENT`, or is
    /// `LOGSUM_SETTINGS`, `ALTS`, `PROBS_SPEC`, or `SIZE_TERMS` style (see
    /// [`is_file_key`]).
    pub fn referenced_files(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        collect_files(&Value::Map(self.values.clone()), String::new(), &mut out);
        out
    }
}

/// Keys whose string values name config files.
pub fn is_file_key(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    k == "SPEC"
        || k.ends_with("_SPEC")
        || k.contains("COEFFICIENT")
        || k == "LOGSUM_SETTINGS"
        || k.ends_with("_ALTS")
        || k == "ALTS"
        || k.ends_with("_ALTERNATIVES")
        || k.contains("PROBS")
        || k == "SIZE_TERMS"
}

fn collect_files(v: &Value, path: String, out: &mut Vec<(String, String)>) {
    match v {
        Value::Map(m) => {
            for (k, val) in m.iter() {
                let ks = match k {
                    Value::Str(s) => s.clone(),
                    other => format!("{other:?}"),
                };
                let p = if path.is_empty() {
                    ks.clone()
                } else {
                    format!("{path}.{ks}")
                };
                if let (true, Value::Str(s)) = (is_file_key(&ks), val) {
                    out.push((p.clone(), s.clone()));
                }
                collect_files(val, p, out);
            }
        }
        Value::Seq(items) => {
            for (i, item) in items.iter().enumerate() {
                collect_files(item, format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

fn opt_str(v: Option<&Value>) -> Result<Option<String>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Str(s)) => Ok(Some(s.clone())),
        Some(other) => bail!("must be a string, found {}", other.type_name()),
    }
}

fn str_list(v: Option<&Value>) -> Result<Vec<String>> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Seq(items)) => items
            .iter()
            .map(|i| {
                i.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| Error::new(format!("list item {i:?} is not a string")))
            })
            .collect(),
        Some(other) => bail!("must be a list of strings, found {}", other.type_name()),
    }
}

/// `PreprocessorSettings` (`core/configuration/base.py:105`).
#[derive(Clone, Debug, PartialEq)]
pub struct Preprocessor {
    /// Spec file; ".csv" may be omitted.
    pub spec: String,
    pub df: String,
    pub tables: Vec<String>,
}

impl Preprocessor {
    pub fn from_value(v: &Value) -> Result<Preprocessor> {
        let m = v
            .as_map()
            .ok_or_else(|| Error::new("a preprocessor must be a mapping"))?;
        let spec = opt_str(m.get("SPEC"))?.ok_or_else(|| Error::new("preprocessor needs SPEC"))?;
        let df = opt_str(m.get("DF"))?.ok_or_else(|| Error::new("preprocessor needs DF"))?;
        let tables = str_list(m.get("TABLES"))?;
        Ok(Preprocessor { spec, df, tables })
    }

    /// The spec file name with ".csv" added if missing.
    pub fn spec_file(&self) -> String {
        csv_name(&self.spec)
    }
}

/// `file_name` with ".csv" appended unless it already ends in ".csv" (any case).
pub fn csv_name(file_name: &str) -> String {
    if file_name.to_lowercase().ends_with(".csv") {
        file_name.to_string()
    } else {
        format!("{file_name}.csv")
    }
}

/// `InitializeTableSettings` (`abm/models/initialize.py:108`), for
/// initialize_landuse and initialize_households.
#[derive(Clone, Debug)]
pub struct InitializeTables {
    pub annotate_tables: Vec<AnnotateTable>,
}

#[derive(Clone, Debug)]
pub struct AnnotateTable {
    pub tablename: String,
    pub annotate: Preprocessor,
    pub column_map: Vec<(String, String)>,
}

impl InitializeTables {
    pub fn from_settings(s: &ModelSettings) -> Result<InitializeTables> {
        let mut annotate_tables = Vec::new();
        if let Some(v) = s.get("annotate_tables") {
            let items = v.as_seq().ok_or_else(|| {
                Error::new(format!("{}: annotate_tables must be a list", s.file_name))
            })?;
            for item in items {
                let m = item.as_map().ok_or_else(|| {
                    Error::new(format!(
                        "{}: annotate_tables item must be a mapping",
                        s.file_name
                    ))
                })?;
                let tablename = opt_str(m.get("tablename"))?
                    .ok_or_else(|| Error::new("annotate_tables item needs tablename"))?;
                let annotate = Preprocessor::from_value(
                    m.get("annotate")
                        .ok_or_else(|| Error::new("annotate_tables item needs annotate"))?,
                )?;
                let column_map = match m.get("column_map") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Map(cm)) => cm
                        .iter()
                        .map(|(k, v)| match (k, v) {
                            (Value::Str(a), Value::Str(b)) => Ok((a.clone(), b.clone())),
                            _ => Err(Error::new("column_map entries must be strings")),
                        })
                        .collect::<Result<_>>()?,
                    Some(_) => bail!("column_map must be a mapping"),
                };
                annotate_tables.push(AnnotateTable {
                    tablename,
                    annotate,
                    column_map,
                });
            }
        }
        Ok(InitializeTables { annotate_tables })
    }
}

/// `AccessibilitySettings` (`abm/models/accessibility.py:18`).
#[derive(Clone, Debug)]
pub struct AccessibilitySettings {
    pub constants: Mapping,
    pub land_use_columns: Vec<String>,
    pub land_use_columns_orig: Vec<String>,
    /// Defaults to "accessibility.csv".
    pub spec: String,
}

impl AccessibilitySettings {
    pub fn from_settings(s: &ModelSettings) -> Result<AccessibilitySettings> {
        Ok(AccessibilitySettings {
            constants: s.constants()?,
            land_use_columns: s.str_list("land_use_columns")?,
            land_use_columns_orig: s.str_list("land_use_columns_orig")?,
            spec: s
                .opt_str("SPEC")?
                .unwrap_or_else(|| "accessibility.csv".to_string()),
        })
    }
}

/// `LOGIT_TYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogitType {
    Mnl,
    Nl,
}

/// `LogitComponentSettings` and `TemplatedLogitComponentSettings`
/// (`core/configuration/logit.py`): auto ownership, tour mode choice, and
/// the other simple-simulate models.
#[derive(Clone, Debug)]
pub struct LogitSettings {
    pub spec: String,
    pub coefficients: Option<String>,
    pub coefficient_template: Option<String>,
    pub logit_type: LogitType,
    /// The `NESTS` setting, unevaluated (see [`crate::config::Nest`]).
    pub nests: Option<Value>,
    pub constants: Mapping,
    pub preprocessor: Option<Preprocessor>,
    pub annotate_households: Option<Preprocessor>,
    pub annotate_persons: Option<Preprocessor>,
    pub annotate_tours: Option<Preprocessor>,
    pub annotate_trips: Option<Preprocessor>,
}

impl LogitSettings {
    pub fn from_settings(s: &ModelSettings) -> Result<LogitSettings> {
        let logit_type = match s.opt_str("LOGIT_TYPE")?.as_deref() {
            None | Some("MNL") => LogitType::Mnl,
            Some("NL") => LogitType::Nl,
            Some(other) => bail!(
                "{}: LOGIT_TYPE '{other}' is neither MNL nor NL",
                s.file_name
            ),
        };
        let nests = s.get("NESTS").filter(|v| !v.is_null()).cloned();
        if logit_type == LogitType::Nl && nests.is_none() {
            bail!("{}: NESTS cannot be omitted for a NL model", s.file_name);
        }
        if logit_type == LogitType::Mnl && nests.is_some() {
            bail!("{}: NESTS cannot be provided for a MNL model", s.file_name);
        }
        Ok(LogitSettings {
            spec: s.req_str("SPEC")?,
            coefficients: s.opt_str("COEFFICIENTS")?,
            coefficient_template: s.opt_str("COEFFICIENT_TEMPLATE")?,
            logit_type,
            nests,
            constants: s.constants()?,
            preprocessor: s.preprocessor("preprocessor")?,
            annotate_households: s.preprocessor("annotate_households")?,
            annotate_persons: s.preprocessor("annotate_persons")?,
            annotate_tours: s.preprocessor("annotate_tours")?,
            annotate_trips: s.preprocessor("annotate_trips")?,
        })
    }
}

/// `TourModeComponentSettings` (`core/configuration/logit.py`): tour mode
/// choice, also used for location choice logsums.
#[derive(Clone, Debug)]
pub struct TourModeSettings {
    pub logit: LogitSettings,
    pub nontour_preprocessor: Option<Preprocessor>,
    pub mode_choice_logsum_column_name: Option<String>,
    pub compute_trip_mode_choice_logsums: bool,
}

impl TourModeSettings {
    pub fn from_settings(s: &ModelSettings) -> Result<TourModeSettings> {
        Ok(TourModeSettings {
            logit: LogitSettings::from_settings(s)?,
            nontour_preprocessor: s.preprocessor("nontour_preprocessor")?,
            mode_choice_logsum_column_name: s.opt_str("MODE_CHOICE_LOGSUM_COLUMN_NAME")?,
            compute_trip_mode_choice_logsums: s
                .opt_bool("COMPUTE_TRIP_MODE_CHOICE_LOGSUMS")?
                .unwrap_or(false),
        })
    }
}

/// An integer, or an integer per segment (`IN_PERIOD`, `OUT_PERIOD`).
#[derive(Clone, Debug, PartialEq)]
pub enum PerSegment<T> {
    One(T),
    BySegment(Vec<(String, T)>),
}

/// `TourLocationComponentSettings` (`core/configuration/logit.py`): school
/// and workplace location.
#[derive(Clone, Debug)]
pub struct TourLocationSettings {
    pub spec: String,
    pub sample_spec: String,
    pub coefficients: Option<String>,
    pub sample_size: i64,
    pub logsum_settings: Option<String>,
    pub logsum_preprocessor: String,
    pub logsum_tour_purpose: Option<PerSegment<String>>,
    pub chooser_orig_col_name: String,
    pub alt_dest_col_name: String,
    pub in_period: Option<PerSegment<i64>>,
    pub out_period: Option<PerSegment<i64>>,
    pub dest_choice_column_name: Option<String>,
    pub dest_choice_logsum_column_name: Option<String>,
    pub dest_choice_sample_table_name: Option<String>,
    pub chooser_table_name: Option<String>,
    pub chooser_segment_column_name: Option<String>,
    pub chooser_filter_column_name: Option<String>,
    pub model_selector: Option<String>,
    /// Segment name to id, in file order.
    pub segment_ids: Vec<(String, Value)>,
    pub shadow_price_table: Option<String>,
    pub modeled_size_table: Option<String>,
    pub saved_shadow_price_table_name: Option<String>,
    pub constants: Mapping,
    pub annotate_persons: Option<Preprocessor>,
    pub annotate_households: Option<Preprocessor>,
    pub preprocessor: Option<Preprocessor>,
}

fn per_segment_int(s: &ModelSettings, key: &str) -> Result<Option<PerSegment<i64>>> {
    match s.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Int(i)) => Ok(Some(PerSegment::One(*i))),
        Some(Value::Map(m)) => {
            let mut out = Vec::new();
            for (k, v) in m.iter() {
                match (k, v) {
                    (Value::Str(k), Value::Int(i)) => out.push((k.clone(), *i)),
                    _ => bail!("{}: {key} must map segment names to integers", s.file_name),
                }
            }
            Ok(Some(PerSegment::BySegment(out)))
        }
        Some(other) => bail!(
            "{}: {key} must be an integer or a mapping, found {}",
            s.file_name,
            other.type_name()
        ),
    }
}

impl TourLocationSettings {
    pub fn from_settings(s: &ModelSettings) -> Result<TourLocationSettings> {
        let logsum_tour_purpose = match s.get("LOGSUM_TOUR_PURPOSE") {
            None | Some(Value::Null) => None,
            Some(Value::Str(p)) => Some(PerSegment::One(p.clone())),
            Some(Value::Map(m)) => {
                let mut out = Vec::new();
                for (k, v) in m.iter() {
                    match (k, v) {
                        (Value::Str(k), Value::Str(v)) => out.push((k.clone(), v.clone())),
                        _ => bail!(
                            "{}: LOGSUM_TOUR_PURPOSE must map segments to purposes",
                            s.file_name
                        ),
                    }
                }
                Some(PerSegment::BySegment(out))
            }
            Some(other) => bail!(
                "{}: LOGSUM_TOUR_PURPOSE must be a string or mapping, found {}",
                s.file_name,
                other.type_name()
            ),
        };
        let segment_ids = match s.get("SEGMENT_IDS") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Map(m)) => m
                .iter()
                .map(|(k, v)| match k {
                    Value::Str(k) => Ok((k.clone(), v.clone())),
                    _ => Err(Error::new(format!(
                        "{}: SEGMENT_IDS keys must be strings",
                        s.file_name
                    ))),
                })
                .collect::<Result<_>>()?,
            Some(other) => bail!(
                "{}: SEGMENT_IDS must be a mapping, found {}",
                s.file_name,
                other.type_name()
            ),
        };
        Ok(TourLocationSettings {
            spec: s.req_str("SPEC")?,
            sample_spec: s.req_str("SAMPLE_SPEC")?,
            coefficients: s.opt_str("COEFFICIENTS")?,
            sample_size: s
                .opt_i64("SAMPLE_SIZE")?
                .ok_or_else(|| Error::new(format!("{}: SAMPLE_SIZE is required", s.file_name)))?,
            logsum_settings: s.opt_str("LOGSUM_SETTINGS")?,
            logsum_preprocessor: s
                .opt_str("LOGSUM_PREPROCESSOR")?
                .unwrap_or_else(|| "preprocessor".to_string()),
            logsum_tour_purpose,
            chooser_orig_col_name: s.req_str("CHOOSER_ORIG_COL_NAME")?,
            alt_dest_col_name: s.req_str("ALT_DEST_COL_NAME")?,
            in_period: per_segment_int(s, "IN_PERIOD")?,
            out_period: per_segment_int(s, "OUT_PERIOD")?,
            dest_choice_column_name: s.opt_str("DEST_CHOICE_COLUMN_NAME")?,
            dest_choice_logsum_column_name: s.opt_str("DEST_CHOICE_LOGSUM_COLUMN_NAME")?,
            dest_choice_sample_table_name: s.opt_str("DEST_CHOICE_SAMPLE_TABLE_NAME")?,
            chooser_table_name: s.opt_str("CHOOSER_TABLE_NAME")?,
            chooser_segment_column_name: s.opt_str("CHOOSER_SEGMENT_COLUMN_NAME")?,
            chooser_filter_column_name: s.opt_str("CHOOSER_FILTER_COLUMN_NAME")?,
            model_selector: s.opt_str("MODEL_SELECTOR")?,
            segment_ids,
            shadow_price_table: s.opt_str("SHADOW_PRICE_TABLE")?,
            modeled_size_table: s.opt_str("MODELED_SIZE_TABLE")?,
            saved_shadow_price_table_name: s.opt_str("SAVED_SHADOW_PRICE_TABLE_NAME")?,
            constants: s.constants()?,
            annotate_persons: s.preprocessor("annotate_persons")?,
            annotate_households: s.preprocessor("annotate_households")?,
            preprocessor: s.preprocessor("preprocessor")?,
        })
    }
}

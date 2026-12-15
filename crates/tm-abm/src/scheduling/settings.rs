//! `TourSchedulingSettings` (`abm/models/util/vectorize_tour_scheduling.py:40-88`).

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Result, bail};
use crate::yaml::{Mapping, Value};

/// `DESTINATION_FOR_TOUR_PURPOSE`: one destination column, or one per tour
/// purpose.
#[derive(Clone, Debug, PartialEq)]
pub enum DestinationForPurpose {
    One(String),
    ByPurpose(Vec<(String, String)>),
}

impl DestinationForPurpose {
    /// The destination column for a purpose (`dict.get`, which gives
    /// `None` for an unlisted purpose).
    pub fn get(&self, purpose: &str) -> Option<&str> {
        match self {
            DestinationForPurpose::One(s) => Some(s),
            DestinationForPurpose::ByPurpose(m) => m
                .iter()
                .find(|(k, _)| k == purpose)
                .map(|(_, v)| v.as_str()),
        }
    }
}

/// `ALTS_PREPROCESSOR`: one preprocessor for every segment, or one per
/// segment.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum AltsPreprocessor {
    /// The default `{}`.
    #[default]
    None,
    One(Preprocessor),
    BySegment(Vec<(String, Preprocessor)>),
}

/// One `SPEC_SEGMENTS` entry: its spec and coefficients files.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecSegment {
    pub name: String,
    pub spec: String,
    pub coefficients: Option<String>,
}

/// The tour scheduling settings the engine reads.
#[derive(Clone, Debug)]
pub struct TourSchedulingSettings {
    pub file: String,
    pub raw: ModelSettings,
    pub logsum_settings: Option<String>,
    pub destination_for_tour_purpose: Option<DestinationForPurpose>,
    /// `LOGSUM_PREPROCESSOR`, default `preprocessor`.
    pub logsum_preprocessor: String,
    pub alts_preprocessor: AltsPreprocessor,
    /// `SPEC_SEGMENTS`, in file order.
    pub spec_segments: Vec<SpecSegment>,
    /// `TOUR_SPEC_SEGMENTS`: tour segment to spec segment, in file order.
    pub tour_spec_segments: Vec<(String, String)>,
    /// `SPEC` and `COEFFICIENTS` for an unsegmented model.
    pub spec: Option<String>,
    pub coefficients: Option<String>,
    pub constants: Mapping,
    pub preprocessor: Option<Preprocessor>,
}

fn str_map(v: &Value, what: &str) -> Result<Vec<(String, String)>> {
    let Some(m) = v.as_map() else {
        bail!("{what} must be a mapping");
    };
    let mut out = Vec::new();
    for (k, v) in m.iter() {
        match (k, v) {
            (Value::Str(k), Value::Str(v)) => out.push((k.clone(), v.clone())),
            _ => bail!("{what} must map names to names"),
        }
    }
    Ok(out)
}

impl TourSchedulingSettings {
    /// Read `file` (`TourSchedulingSettings.read_settings_file(...,
    /// mandatory=False)`).
    pub fn read(p: &crate::pipeline::Pipeline, file: &str) -> Result<TourSchedulingSettings> {
        let raw = p.config().model_settings(file)?;
        Self::from_settings(raw)
    }

    pub fn from_settings(raw: ModelSettings) -> Result<TourSchedulingSettings> {
        let file = raw.file_name.clone();
        let destination_for_tour_purpose = match raw.get("DESTINATION_FOR_TOUR_PURPOSE") {
            None | Some(Value::Null) => None,
            Some(Value::Str(s)) => Some(DestinationForPurpose::One(s.clone())),
            Some(v @ Value::Map(_)) => Some(DestinationForPurpose::ByPurpose(str_map(
                v,
                "DESTINATION_FOR_TOUR_PURPOSE",
            )?)),
            Some(other) => bail!(
                "{file}: DESTINATION_FOR_TOUR_PURPOSE must be a string or mapping, found {}",
                other.type_name()
            ),
        };
        // A mapping with SPEC validates as one PreprocessorSettings first
        // (pydantic tries the union members in order).
        let alts_preprocessor = match raw.get("ALTS_PREPROCESSOR") {
            None | Some(Value::Null) => AltsPreprocessor::None,
            Some(v @ Value::Map(m)) if m.get("SPEC").is_some() => {
                AltsPreprocessor::One(Preprocessor::from_value(v)?)
            }
            Some(Value::Map(m)) => {
                let mut out = Vec::new();
                for (k, v) in m.iter() {
                    let Value::Str(k) = k else {
                        bail!("{file}: ALTS_PREPROCESSOR segment names must be strings");
                    };
                    out.push((k.clone(), Preprocessor::from_value(v)?));
                }
                if out.is_empty() {
                    AltsPreprocessor::None
                } else {
                    AltsPreprocessor::BySegment(out)
                }
            }
            Some(other) => bail!(
                "{file}: ALTS_PREPROCESSOR must be a mapping, found {}",
                other.type_name()
            ),
        };
        let mut spec_segments = Vec::new();
        if let Some(v) = raw.get("SPEC_SEGMENTS").filter(|v| !v.is_null()) {
            let Some(m) = v.as_map() else {
                bail!("{file}: SPEC_SEGMENTS must be a mapping");
            };
            for (k, v) in m.iter() {
                let (Value::Str(name), Some(seg)) = (k, v.as_map()) else {
                    bail!("{file}: SPEC_SEGMENTS must map names to settings");
                };
                let get = |key: &str| -> Result<Option<String>> {
                    match seg.get(key) {
                        None | Some(Value::Null) => Ok(None),
                        Some(Value::Str(s)) => Ok(Some(s.clone())),
                        Some(_) => bail!("{file}: SPEC_SEGMENTS.{name}.{key} must be a string"),
                    }
                };
                let Some(spec) = get("SPEC")? else {
                    bail!("{file}: SPEC_SEGMENTS.{name} has no SPEC");
                };
                spec_segments.push(SpecSegment {
                    name: name.clone(),
                    spec,
                    coefficients: get("COEFFICIENTS")?,
                });
            }
        }
        let tour_spec_segments = match raw.get("TOUR_SPEC_SEGMENTS") {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => str_map(v, "TOUR_SPEC_SEGMENTS")?,
        };
        Ok(TourSchedulingSettings {
            logsum_settings: raw.opt_str("LOGSUM_SETTINGS")?,
            destination_for_tour_purpose,
            logsum_preprocessor: raw
                .opt_str("LOGSUM_PREPROCESSOR")?
                .unwrap_or_else(|| "preprocessor".to_string()),
            alts_preprocessor,
            spec_segments,
            tour_spec_segments,
            spec: raw.opt_str("SPEC")?,
            coefficients: raw.opt_str("COEFFICIENTS")?,
            constants: raw.constants()?,
            preprocessor: raw.preprocessor("preprocessor")?,
            file,
            raw,
        })
    }

    /// The `annotate_<table>` preprocessors, for `annotate_tables`.
    pub fn annotate(&self) -> Result<Vec<(&'static str, Option<Preprocessor>)>> {
        ["trips", "tours", "vehicles", "persons", "households"]
            .into_iter()
            .map(|t| Ok((t, self.raw.preprocessor(&format!("annotate_{t}"))?)))
            .collect()
    }
}

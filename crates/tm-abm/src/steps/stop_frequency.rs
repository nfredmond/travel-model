//! `stop_frequency` (`abm/models/stop_frequency.py`): each tour chooses its
//! numbers of outbound and inbound intermediate stops, and the trips table
//! is created from the choices.

use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables, assign_in_place};
use crate::steps::simulate::simple_simulate_mnl;
use crate::steps::tables::{persons_merged, simple_table_join};
use crate::tours::table::labels;
use crate::trips::{initialize_from_tours, stop_frequency_alts};
use crate::yaml::Value as Yaml;

/// One `SPEC_SEGMENTS` entry (`StopFrequencySpecSegmentSettings`,
/// `stop_frequency.py:28-33`): the value of the segment column it covers,
/// and its spec and coefficients files.
#[derive(Clone, Debug)]
pub struct StopFrequencySegment {
    pub value: String,
    pub spec: String,
    pub coefficients: String,
}

/// `StopFrequencySettings` (`stop_frequency.py:36-65`).
#[derive(Clone, Debug)]
pub struct StopFrequencySettings {
    pub raw: ModelSettings,
    /// `SEGMENT_COL`, default `primary_purpose`.
    pub segment_col: String,
    pub segments: Vec<StopFrequencySegment>,
    pub constants: crate::yaml::Mapping,
    pub preprocessor: Option<Preprocessor>,
}

impl StopFrequencySettings {
    pub fn read(p: &Pipeline, file: &str) -> Result<StopFrequencySettings> {
        let raw = p.config().model_settings(file)?;
        // stop_frequency.py:41: LOGIT_TYPE is Literal["MNL"].
        match raw.opt_str("LOGIT_TYPE")?.as_deref() {
            None | Some("MNL") => {}
            Some(other) => bail!("{file}: LOGIT_TYPE must be MNL, found '{other}'"),
        }
        let segment_col = raw
            .opt_str("SEGMENT_COL")?
            .unwrap_or_else(|| "primary_purpose".to_string());
        let mut segments = Vec::new();
        match raw.get("SPEC_SEGMENTS") {
            Some(Yaml::Seq(items)) => {
                for item in items {
                    let Some(m) = item.as_map() else {
                        bail!("{file}: SPEC_SEGMENTS entries must be mappings");
                    };
                    let value = match m.get(&segment_col) {
                        Some(Yaml::Str(s)) => s.clone(),
                        Some(other) => bail!(
                            "{file}: segment value of '{segment_col}' is {}, only text is supported",
                            other.type_name()
                        ),
                        // getattr raises AttributeError upstream.
                        None => bail!("{file}: a SPEC_SEGMENTS entry has no '{segment_col}' key"),
                    };
                    let spec = m.get("SPEC").and_then(Yaml::as_str);
                    let coef = m.get("COEFFICIENTS").and_then(Yaml::as_str);
                    let (Some(spec), Some(coef)) = (spec, coef) else {
                        bail!("{file}: each SPEC_SEGMENTS entry needs SPEC and COEFFICIENTS");
                    };
                    segments.push(StopFrequencySegment {
                        value,
                        spec: spec.to_string(),
                        coefficients: coef.to_string(),
                    });
                }
            }
            // stop_frequency.py:150-153
            None | Some(Yaml::Null) => bail!("{file}: SPEC_SEGMENTS setting not found"),
            Some(other) => bail!(
                "{file}: SPEC_SEGMENTS must be a list, found {}",
                other.type_name()
            ),
        }
        Ok(StopFrequencySettings {
            segment_col,
            segments,
            constants: raw.constants()?,
            preprocessor: raw.preprocessor("preprocessor")?,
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

/// `tours_merged` (`abm/tables/tours.py:15-23`): tours joined with
/// `persons_merged` on `person_id`.
pub fn tours_merged(p: &mut Pipeline) -> Result<Table> {
    let tours = p.dataframe("tours")?;
    let persons_merged = persons_merged(p)?;
    let mut out = simple_table_join(&tours, &persons_merged, "person_id")?;
    crate::pipeline::rename_table(&mut out, "tours_merged");
    Ok(out)
}

/// The locals of the preprocessor (`stop_frequency.py:126-132`): the
/// origin-destination skim wrapper on `tours_merged`, `network_los`, and the
/// model constants.
fn preprocessor_locals(constants: &[(String, Value)]) -> Vec<(String, Value)> {
    let mut locals = vec![
        (
            "od_skims".to_string(),
            skim_wrapper("origin", "destination", None, None),
        ),
        (
            "network_los".to_string(),
            Value::Host(Rc::from("network_los")),
        ),
    ];
    locals.extend(constants.iter().cloned());
    locals
}

/// `stop_frequency` (`stop_frequency.py:68-327`), without estimation.
///
/// 1. `tours_merged` is annotated by the preprocessor with the skims,
///    `network_los`, the tables it names, and the constants (`:120-144`).
/// 2. For each `SPEC_SEGMENTS` entry, the tours whose segment column
///    (`primary_purpose`, which the preprocessor sets) equals the entry's
///    value choose among the spec's alternatives with an MNL model, one
///    uniform each from the tours channel (`:161-235`). Empty segments are
///    skipped.
/// 3. The choices, a categorical over the spec's alternatives, become the
///    tours' `stop_frequency`, and `primary_purpose` is copied from
///    `tours_merged` (`:237-260`).
/// 4. The trips are created with [`initialize_from_tours`], added, and given
///    the `trips` random channel (`:263-266`); with school escorting, the
///    escort trips are merged in
///    ([`crate::steps::school_escorting::merge_school_escort_trips_into_pipeline`],
///    `:318-319`); the settings' `annotate_*` specs run with the constants
///    (`:321-327`).
pub fn stop_frequency(p: &mut Pipeline) -> Result<()> {
    let trace_label = "stop_frequency";
    let settings = StopFrequencySettings::read(p, "stop_frequency.yaml")?;
    let constants: Vec<(String, Value)> = mapping_names(&settings.constants).into_iter().collect();

    let mut tours = p.dataframe("tours")?;
    let mut merged = tours_merged(p)?;
    let stop_frequency_alts = stop_frequency_alts(p)?;

    // stop_frequency.py:113-115
    for c in ["household_id", "origin", "destination"] {
        let v = merged
            .column(c)?
            .to_f64()
            .ok_or_else(|| Error::new(format!("tours_merged.{c} is not numeric")))?;
        if c == "household_id" && v.iter().any(|x| x.is_nan()) {
            bail!("{trace_label}: a tour has no household_id");
        }
        if c != "household_id" && v.contains(&-1.0) {
            bail!("{trace_label}: a tour has {c} -1");
        }
    }

    // stop_frequency.py:120-144
    if let Some(pre) = &settings.preprocessor {
        let locals = preprocessor_locals(&constants);
        annotate_preprocessor(p, &mut merged, Some(pre), &locals)?;
    }

    // stop_frequency.py:161-235
    let segment_values = labels(
        merged.column(&settings.segment_col)?,
        &format!("tours_merged.{}", settings.segment_col),
    )?;
    let mut chosen_ids: Vec<i64> = Vec::new();
    let mut chosen_labels: Vec<String> = Vec::new();
    let mut categories: Option<Vec<String>> = None;
    let mut same_categories = true;
    for segment in &settings.segments {
        let rows: Vec<usize> = (0..merged.len())
            .filter(|&i| segment_values[i].as_deref() == Some(segment.value.as_str()))
            .collect();
        if rows.is_empty() {
            continue;
        }
        let chooser_segment = Rc::new(Frame::from_table(&merged.take(&rows)));
        let spec = p.config().spec(&segment.spec)?;
        let coefficients = p.config().coefficients(&segment.coefficients)?;
        let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
        let result = simple_simulate_mnl(
            p,
            chooser_segment.clone(),
            &spec,
            &constants,
            &format!("{trace_label}.{}", segment.value),
        )?;
        // stop_frequency.py:221-225
        for (i, &c) in result.choices.iter().enumerate() {
            if c < 0 || c as usize >= spec.columns.len() {
                bail!(
                    "{trace_label}.{}: tour {} got choice {c} (upstream raises IndexError)",
                    segment.value,
                    chooser_segment.index.values[i]
                );
            }
            chosen_ids.push(chooser_segment.index.values[i]);
            chosen_labels.push(spec.columns[c as usize].clone());
        }
        match &categories {
            None => categories = Some(spec.columns.clone()),
            Some(c) if *c != spec.columns => same_categories = false,
            Some(_) => {}
        }
    }
    let Some(categories) = categories else {
        bail!("{trace_label}: no tour is in any segment (pd.concat of no choices raises)");
    };
    // stop_frequency.py:237: concatenating categoricals with equal
    // categories keeps them; different categories give object.
    let choices = if same_categories {
        Column::Cat {
            codes: chosen_labels
                .iter()
                .map(|l| categories.iter().position(|c| c == l).expect("from spec") as i32)
                .collect(),
            categories: categories.clone(),
            ordered: false,
        }
    } else {
        Column::Str(chosen_labels.into_iter().map(Some).collect())
    };

    // stop_frequency.py:242-247
    let mut choice_frame = Frame::new(tm_expr::Index::new(Some(tours.index_name()), chosen_ids));
    choice_frame.set("stop_frequency", choices);
    assign_in_place(&mut tours, &choice_frame)?;

    // stop_frequency.py:250-258
    if tours.has("primary_purpose") {
        bail!("{trace_label}: tours already have primary_purpose");
    }
    let mut purpose = Frame::new(tm_expr::Index::new(
        Some(merged.index_name()),
        merged.index().to_vec(),
    ));
    purpose.set("primary_purpose", merged.column("primary_purpose")?.clone());
    assign_in_place(&mut tours, &purpose)?;

    // stop_frequency.py:260
    p.add_table(tours.clone())?;

    // stop_frequency.py:263-266
    let trips = initialize_from_tours(p, &tours, &stop_frequency_alts, &[])?;
    p.add_table(trips.clone())?;
    p.add_channel("trips", &trips)?;

    // stop_frequency.py:318-319
    if p.has_table("school_escort_trips") {
        crate::steps::school_escorting::merge_school_escort_trips_into_pipeline(p)?;
    }

    // stop_frequency.py:321-327
    let annotate = settings.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &constants)
}

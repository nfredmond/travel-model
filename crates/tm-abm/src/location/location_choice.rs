//! School and workplace location choice (`abm/models/location_choice.py`):
//! for each segment, a sample of destinations, mode choice logsums for the
//! sampled destinations, and the final choice among them; then the choices
//! and logsums are written to persons, the modeled size table is written,
//! and persons and households are annotated.

use std::collections::{BTreeMap, HashMap};

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Builtin, Frame, Index};

use crate::config::{
    CoefficientMatrix, ModelSettings, PerSegment, TourLocationSettings, TourModeSettings,
};
use crate::error::{Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::location::frames::frame_with;
use crate::location::logsums::{LogsumModel, compute_location_choice_logsums};
use crate::location::sample::{
    DestinationRun, SampleCall, SampleTrace, StableAlts, interaction_sample_observed,
};
use crate::location::sample_simulate::{SampleSimulateCall, evaluate_sample};
use crate::location::shadow_pricing::{ShadowPriceCalculator, ShadowPriceMethod, rows_in};
use crate::pipeline::Pipeline;
use crate::steps::expressions::annotate_tables;
use crate::steps::tables::persons_merged;

/// Column name of the logsum `run_location_logsums` adds to the sample
/// (`abm/models/location_choice.py:80`).
pub const ALT_LOGSUM: &str = "mode_choice_logsum";

/// Choice for persons who were not choosers (`location_choice.py:1192`).
pub const NO_DEST_ZONE: i64 = -1;

/// A location model's settings: the typed view, the raw file for keys the
/// view lacks, and the names derived from them.
pub struct LocationModel {
    pub file: String,
    pub settings: TourLocationSettings,
    pub raw: ModelSettings,
    /// `MODE_CHOICE_LOGSUM_COLUMN_NAME`.
    pub mc_logsum_column_name: Option<String>,
}

impl LocationModel {
    pub fn read(p: &Pipeline, file: &str) -> Result<LocationModel> {
        let raw = p.config().model_settings(file)?;
        let settings = TourLocationSettings::from_settings(&raw)?;
        let mc_logsum_column_name = raw.opt_str("MODE_CHOICE_LOGSUM_COLUMN_NAME")?;
        Ok(LocationModel {
            file: file.to_string(),
            settings,
            raw,
            mc_logsum_column_name,
        })
    }

    /// `want_logsums` (`location_choice.py:1027-1029`).
    pub fn want_logsums(&self) -> bool {
        self.settings.dest_choice_logsum_column_name.is_some()
            || self.mc_logsum_column_name.is_some()
    }

    /// Settings this port does not carry out, refused up front.
    pub(crate) fn refuse_unsupported(&self, p: &Pipeline) -> Result<()> {
        let f = &self.file;
        // annotate_preprocessors in _location_sample passes the skim wrapper
        // itself as `skims` (location_choice.py:174-181) and then calls
        // `locals_d.update(skims)` on it (core/expressions.py:237-246), a
        // path no shipped model exercises; these settings are refused.
        for key in [
            "preprocessor",
            "alts_preprocessor_sample",
            "alts_preprocessor_simulate",
        ] {
            if self.raw.get(key).is_some_and(|v| !v.is_null()) {
                bail!("{f}: '{key}' in location choice settings is not supported");
            }
        }
        if self.settings.coefficients.is_none() {
            bail!(
                "{f}: COEFFICIENTS is required (specs without a coefficients file are not supported)"
            );
        }
        if self.settings.dest_choice_column_name.is_none() {
            bail!("{f}: DEST_CHOICE_COLUMN_NAME is required");
        }
        let s = p.config().settings();
        let flag = |k: &str| s.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        // location_choice.py:156-158
        if flag("disable_destination_sampling") {
            bail!("disable_destination_sampling is not supported");
        }
        // location_choice.py:1031-1034
        if flag("want_dest_choice_sample_tables")
            && self.settings.dest_choice_sample_table_name.is_some()
        {
            bail!(
                "want_dest_choice_sample_tables (saving the destination sample) is not supported"
            );
        }
        // location_choice.py:531-537: presampling for two- and three-zone systems.
        if p.config().network_settings()?.zone_system != 1 {
            bail!("location choice is ported for one-zone systems only");
        }
        Ok(())
    }
}

/// The names `_location_sample` and `run_location_simulate` give the specs
/// (`location_choice.py:162-171`, `:700-709`), with the skim wrapper reading
/// the interaction table.
fn location_locals(
    p: &mut Pipeline,
    model: &LocationModel,
    segment_name: &str,
    orig_key: &str,
    dest_key: &str,
) -> Result<Vec<(String, Value)>> {
    let land_use = p.frame("land_use")?;
    let mut locals: Vec<(String, Value)> = vec![
        ("skims".into(), skim_wrapper(orig_key, dest_key, None, None)),
        ("segment_size".into(), Value::str(segment_name)),
        ("orig_col_name".into(), Value::str(orig_key)),
        ("dest_col_name".into(), Value::str(dest_key)),
        ("timeframe".into(), Value::str("timeless")),
        ("reindex".into(), Value::builtin(Builtin::Reindex)),
        ("land_use".into(), Value::Frame(land_use)),
    ];
    locals.extend(mapping_names(&model.settings.constants));
    Ok(locals)
}

/// `simulate.spec_for_segment` (`core/simulate.py:250-315`) with a
/// coefficients file.
fn spec_for_segment(
    p: &Pipeline,
    spec_file: &str,
    coef_file: &str,
    segment: &str,
) -> Result<CoefficientMatrix> {
    let spec = p.config().spec(spec_file)?.for_segment(segment)?;
    let coefficients = p.config().coefficients(coef_file)?;
    p.config().coefficient_matrix(&spec, &coefficients)
}

/// A destination sample: one row per distinct (chooser, alternative), by
/// chooser then alternative.
#[derive(Clone, Debug)]
pub struct LocationSample {
    pub chooser_ids: Vec<i64>,
    /// `ALT_DEST_COL_NAME`, int32 as the sampler stores it.
    pub alternatives: Vec<i32>,
    /// float32.
    pub probs: Vec<f32>,
    /// uint32.
    pub pick_counts: Vec<u32>,
    /// `mode_choice_logsum`, once computed.
    pub logsums: Vec<f64>,
}

impl LocationSample {
    pub fn len(&self) -> usize {
        self.chooser_ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chooser_ids.is_empty()
    }

    /// The sample as a frame indexed by chooser: `<alt_dest>`, `prob`,
    /// `pick_count`, and, once computed, `mode_choice_logsum`.
    pub fn frame(&self, index_name: &str, alt_dest_col_name: &str, with_logsums: bool) -> Frame {
        self.frame_with_sampling(index_name, alt_dest_col_name, with_logsums, false)
    }

    fn frame_with_sampling(
        &self,
        index_name: &str,
        alt_dest_col_name: &str,
        with_logsums: bool,
        full: bool,
    ) -> Frame {
        let mut cols = crate::location::sample::sample_columns(
            alt_dest_col_name,
            &self.alternatives,
            &self.probs,
            &self.pick_counts,
            full,
        );
        if with_logsums {
            cols.push((ALT_LOGSUM, Column::F64(self.logsums.clone())));
        }
        frame_with(Index::new(Some(index_name), self.chooser_ids.clone()), cols)
    }
}

/// `run_location_sample` (`location_choice.py:490-574`) for a one-zone
/// system, which is `location_sample` (`:232-285`) and `_location_sample`
/// (`:111-229`): drop zones whose size term is not positive, then sample
/// destinations with the sample spec. The skim wrapper reads
/// `home_zone_id` and `zone_id` (`:254-255`). With explicit error terms the
/// sample's draws are keyed to each zone's place among all the size terms'
/// zones, zero-size zones included (`:259-267`).
pub fn run_location_sample(
    p: &mut Pipeline,
    model: &LocationModel,
    segment_name: &str,
    choosers: &Frame,
    dest_size_terms: &Frame,
    trace_label: &str,
) -> Result<LocationSample> {
    sample_segment(
        p,
        model,
        segment_name,
        choosers,
        dest_size_terms,
        trace_label,
        None,
    )
}

fn sample_segment(
    p: &mut Pipeline,
    model: &LocationModel,
    segment_name: &str,
    choosers: &Frame,
    dest_size_terms: &Frame,
    trace_label: &str,
    trace: Option<&mut SampleTrace>,
) -> Result<LocationSample> {
    let s = &model.settings;
    // location_choice.py:526-528
    let size = dest_size_terms
        .column("size_term")
        .and_then(|c| c.to_f64())
        .ok_or_else(|| crate::error::Error::new("dest_size_terms has no numeric size_term"))?;
    let keep: Vec<usize> = (0..size.len()).filter(|&i| size[i] > 0.0).collect();
    if keep.is_empty() {
        bail!("No destination with available size terms");
    }
    let alternatives = dest_size_terms.take(&keep);
    // location_choice.py:259-267: full_dest_size_terms.index.get_indexer(
    // dest_size_terms.index); the kept rows are those positions.
    let stable_alts = crate::eet::enabled(p)?.then_some(StableAlts {
        positions: &keep,
        n_total: size.len(),
    });
    let dest_key = alternatives.index.name.clone().unwrap_or_default();
    let locals = location_locals(p, model, segment_name, "home_zone_id", &dest_key)?;
    let spec = spec_for_segment(
        p,
        &s.sample_spec,
        s.coefficients.as_deref().expect("checked"),
        segment_name,
    )?;
    let Ok(sample_size) = usize::try_from(s.sample_size) else {
        bail!("SAMPLE_SIZE {} is negative", s.sample_size);
    };
    let sample = interaction_sample_observed(
        p,
        &SampleCall {
            choosers,
            alternatives: &alternatives,
            spec: &spec,
            sample_size,
            alt_col_name: &s.alt_dest_col_name,
            allow_zero_probs: false,
            uses_skims: true,
            locals: &locals,
            trace_label,
            stable_alts,
        },
        trace,
    )?;
    Ok(LocationSample {
        chooser_ids: sample.chooser_ids,
        alternatives: sample.alternatives,
        probs: sample.probs,
        pick_counts: sample.pick_counts,
        logsums: Vec::new(),
    })
}

/// `location_sample_df.join(persons_merged_df, how="left")`
/// (`location_choice.py:619`): the sample's columns, then each chooser's
/// columns repeated on every one of its sample rows.
fn sample_joined_with_choosers(
    sample: &LocationSample,
    choosers: &Frame,
    settings: &TourLocationSettings,
) -> Result<Table> {
    let index_name = choosers.index.name.clone().unwrap_or_default();
    let sf = sample.frame_with_sampling(
        &index_name,
        &settings.alt_dest_col_name,
        false,
        settings.sample_size == 0,
    );
    let mut t = Table::new("choosers", &index_name, sample.chooser_ids.clone());
    for (n, c) in sf.names.iter().zip(&sf.columns) {
        t.set(n, c.clone())?;
    }
    let mut row_of: HashMap<i64, usize> = HashMap::with_capacity(choosers.len());
    for (i, &id) in choosers.index.values.iter().enumerate() {
        row_of.insert(id, i);
    }
    let mut rows = Vec::with_capacity(sample.len());
    for &id in &sample.chooser_ids {
        match row_of.get(&id) {
            Some(&r) => rows.push(r),
            None => bail!("sampled chooser {id} is not among the choosers"),
        }
    }
    for (n, c) in choosers.names.iter().zip(&choosers.columns) {
        if t.has(n) {
            // pandas raises: columns overlap but no suffix specified.
            bail!("columns overlap but no suffix specified: ['{n}']");
        }
        t.set(n, c.take(&rows))?;
    }
    Ok(t)
}

/// `LOGSUM_TOUR_PURPOSE` for a segment (`location_choice.py:621-623`).
fn tour_purpose(settings: &TourLocationSettings, segment_name: &str) -> Result<String> {
    match &settings.logsum_tour_purpose {
        Some(PerSegment::One(p)) => Ok(p.clone()),
        Some(PerSegment::BySegment(m)) => match m.iter().find(|(k, _)| k == segment_name) {
            Some((_, v)) => Ok(v.clone()),
            None => bail!("LOGSUM_TOUR_PURPOSE has no purpose for segment {segment_name}"),
        },
        None => bail!("LOGSUM_TOUR_PURPOSE is required with LOGSUM_SETTINGS"),
    }
}

/// `run_location_logsums` (`location_choice.py:577-643`): join the sample
/// with the choosers and compute the mode choice logsum of every sampled
/// destination for the segment's tour purpose.
pub fn run_location_logsums(
    p: &mut Pipeline,
    model: &LocationModel,
    segment_name: &str,
    choosers: &Frame,
    sample: &mut LocationSample,
    logsum_file: &str,
) -> Result<()> {
    // location_choice.py:609
    if sample.is_empty() {
        bail!("run_location_logsums: the sample is empty");
    }
    let logsum_settings =
        TourModeSettings::from_settings(&p.config().model_settings(logsum_file)?)?;
    let purpose = tour_purpose(&model.settings, segment_name)?;
    let mut logsum_model = LogsumModel::load(
        p,
        logsum_file,
        &logsum_settings,
        &purpose,
        &model.settings.logsum_preprocessor,
    )?;
    if choosers.index.name.as_deref() == Some("proto_person_id") {
        logsum_model.for_prototypes()?;
    }
    let mut table = sample_joined_with_choosers(sample, choosers, &model.settings)?;
    let logsums =
        compute_location_choice_logsums(p, &mut table, &purpose, &logsum_model, &model.settings)?;
    if logsums.len() != sample.len() {
        bail!("logsums do not line up with the sample");
    }
    // location_choice.py:641
    sample.logsums = logsums;
    Ok(())
}

/// One segment's choices.
#[derive(Clone, Debug, Default)]
pub struct SegmentChoices {
    pub chooser_ids: Vec<i64>,
    pub choices: Vec<i64>,
    /// `logsum`: the destination choice logsum.
    pub logsums: Option<Vec<f64>>,
    /// `mode_choice_logsum` of the chosen destination.
    pub mode_choice_logsums: Option<Vec<f64>>,
}

/// `run_location_simulate` (`location_choice.py:646-780`): add the size
/// terms to the sampled alternatives (`pd.merge(..., how="left")`,
/// `:684-690`), then choose among them with the spec. The skim wrapper
/// reads `home_zone_id` and `ALT_DEST_COL_NAME` (`:697-698`). With
/// explicit error terms the choice's draws are keyed to zone IDs over the
/// range of `dest_size_terms`, zero-size zones included (`:849-854`).
pub fn run_location_simulate(
    p: &mut Pipeline,
    model: &LocationModel,
    segment_name: &str,
    choosers: &Frame,
    sample: &LocationSample,
    dest_size_terms: &Frame,
    trace_label: &str,
) -> Result<SegmentChoices> {
    evaluate_location(
        p,
        model,
        segment_name,
        choosers,
        sample,
        dest_size_terms,
        trace_label,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_location(
    p: &mut Pipeline,
    model: &LocationModel,
    segment_name: &str,
    choosers: &Frame,
    sample: &LocationSample,
    dest_size_terms: &Frame,
    trace_label: &str,
    logsums_only: bool,
) -> Result<SegmentChoices> {
    let s = &model.settings;
    let want_logsums = logsums_only || model.want_logsums();
    if choosers.is_empty() {
        bail!("run_location_simulate: no choosers");
    }
    let index_name = choosers.index.name.clone().unwrap_or_default();
    let mut alternatives =
        sample.frame_with_sampling(&index_name, &s.alt_dest_col_name, true, s.sample_size == 0);
    // location_choice.py:684-690: a left merge on the zone, keeping the
    // sample's rows, order, and index.
    let mut zone_row: HashMap<i64, usize> = HashMap::with_capacity(dest_size_terms.len());
    for (i, &z) in dest_size_terms.index.values.iter().enumerate() {
        zone_row.insert(z, i);
    }
    let mut rows = Vec::with_capacity(sample.len());
    for &a in &sample.alternatives {
        match zone_row.get(&i64::from(a)) {
            Some(&r) => rows.push(r),
            None => bail!("sampled zone {a} has no size terms"),
        }
    }
    for (n, c) in dest_size_terms.names.iter().zip(&dest_size_terms.columns) {
        if alternatives.has(n) {
            bail!("size term column {n} clashes with a sample column");
        }
        alternatives.set(n, c.take(&rows));
    }
    let locals = location_locals(p, model, segment_name, "home_zone_id", &s.alt_dest_col_name)?;
    let spec = spec_for_segment(
        p,
        &s.spec,
        s.coefficients.as_deref().expect("checked"),
        segment_name,
    )?;
    let r = evaluate_sample(
        p,
        &SampleSimulateCall {
            choosers,
            alternatives: &alternatives,
            spec: &spec,
            choice_column: &s.alt_dest_col_name,
            allow_zero_probs: false,
            zero_prob_choice_val: None,
            want_logsums,
            locals: &locals,
            trace_label,
            // location_choice.py:849-854
            alts_context: if crate::eet::enabled(p)? {
                crate::eet::AltsContext::from_ids(&dest_size_terms.index.values)
            } else {
                None
            },
        },
        logsums_only,
    )?;
    Ok(SegmentChoices {
        chooser_ids: r.chooser_ids,
        choices: r.choices,
        logsums: r.logsums,
        mode_choice_logsums: None,
    })
}

/// The mode choice logsum of each chooser's chosen destination: a left merge
/// of the choices with the sample on (chooser, destination)
/// (`location_choice.py:936-952`). NaN if the pair is not in the sample.
fn chosen_mode_choice_logsums(choices: &SegmentChoices, sample: &LocationSample) -> Vec<f64> {
    // The sample is grouped by chooser in ascending order, alternatives
    // ascending within each chooser.
    let mut start: HashMap<i64, (usize, usize)> = HashMap::new();
    let mut i = 0;
    while i < sample.len() {
        let id = sample.chooser_ids[i];
        let mut j = i;
        while j < sample.len() && sample.chooser_ids[j] == id {
            j += 1;
        }
        start.insert(id, (i, j));
        i = j;
    }
    choices
        .chooser_ids
        .iter()
        .zip(&choices.choices)
        .map(|(id, &zone)| {
            start
                .get(id)
                .and_then(|&(a, b)| (a..b).find(|&k| i64::from(sample.alternatives[k]) == zone))
                .map_or(f64::NAN, |k| sample.logsums[k])
        })
        .collect()
}

/// `run_location_choice` (`location_choice.py:783-979`) without estimation,
/// `skip_choice`, or saved sample tables: for each segment in `SEGMENT_IDS`
/// order, the choosers of that segment are sampled, given logsums, and
/// choose. Segments with no choosers are skipped. Choices come back
/// concatenated in segment order.
pub fn run_location_choice(
    p: &mut Pipeline,
    model: &LocationModel,
    persons_merged_df: &Table,
    spc: &ShadowPriceCalculator,
    want_logsums: bool,
    trace_label: &str,
) -> Result<SegmentChoices> {
    evaluate_segments(
        p,
        model,
        persons_merged_df,
        spc,
        want_logsums,
        trace_label,
        &mut DestinationRun::Choose,
    )
}

pub(crate) fn evaluate_segments(
    p: &mut Pipeline,
    model: &LocationModel,
    persons_merged_df: &Table,
    spc: &ShadowPriceCalculator,
    want_logsums: bool,
    trace_label: &str,
    purpose: &mut DestinationRun<'_>,
) -> Result<SegmentChoices> {
    let s = &model.settings;
    let Some(segment_col) = &s.chooser_segment_column_name else {
        bail!("{}: CHOOSER_SEGMENT_COLUMN_NAME is required", model.file);
    };
    let Some(segments) = persons_merged_df.column(segment_col)?.to_i64() else {
        bail!("{segment_col} is not an integer column");
    };
    let mut out = SegmentChoices {
        logsums: want_logsums.then(Vec::new),
        mode_choice_logsums: (want_logsums && !purpose.logsums_only()).then(Vec::new),
        ..Default::default()
    };
    for (segment_name, segment_id) in &spc.segment_ids {
        // location_choice.py:834-836
        let rows: Vec<usize> = (0..segments.len())
            .filter(|&i| segments[i] == *segment_id)
            .collect();
        let choosers = Frame::from_table(&persons_merged_df.take(&rows));
        // location_choice.py:839-843
        let dest_size_terms = spc.dest_size_terms(segment_name)?;
        if !crate::location::frames::is_monotonic_increasing(&dest_size_terms.index.values) {
            bail!(
                "shadow_price_calculator.dest_size_terms({segment_name}) not monotonic_increasing"
            );
        }
        // location_choice.py:845-847
        if choosers.is_empty() {
            continue;
        }
        // Not upstream: see Pipeline::set_no_destination_for_empty_segments.
        if p.no_destination_for_empty_segments() {
            let size = dest_size_terms
                .column("size_term")
                .and_then(|c| c.to_f64())
                .ok_or_else(|| {
                    crate::error::Error::new("dest_size_terms has no numeric size_term")
                })?;
            if !size.iter().any(|&x| x > 0.0) {
                p.record_empty_segment(crate::pipeline::EmptySegment {
                    trace_label: trace_label.to_string(),
                    segment: segment_name.clone(),
                    choosers: choosers.len(),
                });
                continue;
            }
        }
        let mut sample = sample_segment(
            p,
            model,
            segment_name,
            &choosers,
            &dest_size_terms,
            &format!("{trace_label}.sample.{segment_name}"),
            purpose.trace(),
        )?;
        // location_choice.py:874-889
        match &s.logsum_settings {
            Some(file) => {
                run_location_logsums(p, model, segment_name, &choosers, &mut sample, file)?
            }
            None => sample.logsums = vec![0.0; sample.len()],
        }
        if let Some(trace) = purpose.trace() {
            let name = choosers.index.name.as_deref().unwrap_or("");
            trace.record(
                &format!("sample_location_{segment_name}"),
                sample.frame_with_sampling(name, &s.alt_dest_col_name, true, s.sample_size == 0),
            )?;
        }
        let mut choices = evaluate_location(
            p,
            model,
            segment_name,
            &choosers,
            &sample,
            &dest_size_terms,
            &format!("{trace_label}.simulate.{segment_name}"),
            purpose.logsums_only(),
        )?;
        // location_choice.py:911-913: maybe_bias_logsums changes nothing
        // unless bias_location_choice_logsums_for_poisson_sampling is on,
        // which sampling refuses.
        if want_logsums && !purpose.logsums_only() {
            choices.mode_choice_logsums = Some(chosen_mode_choice_logsums(&choices, &sample));
        }
        // location_choice.py:954, :966-967
        out.chooser_ids.extend(&choices.chooser_ids);
        out.choices.extend(&choices.choices);
        if let (Some(a), Some(b)) = (out.logsums.as_mut(), choices.logsums) {
            a.extend(b);
        }
        if let (Some(a), Some(b)) = (
            out.mode_choice_logsums.as_mut(),
            choices.mode_choice_logsums,
        ) {
            a.extend(b);
        }
    }
    Ok(out)
}

/// The rows of `t` where a boolean column is true (`df[df[col]]`).
pub(crate) fn filter_true(t: &Table, col: &str) -> Result<Table> {
    let keep: Vec<usize> = match t.column(col)? {
        Column::Bool(v) => (0..v.len()).filter(|&i| v[i]).collect(),
        other => bail!("filter column {col} is {}, not bool", other.dtype()),
    };
    Ok(t.take(&keep))
}

/// `values.reindex(index)`: the value for each ID in `index`, or `missing`.
fn reindex<T: Copy>(ids: &[i64], values: &[T], index: &[i64], missing: T) -> Vec<T> {
    let mut at: HashMap<i64, usize> = HashMap::with_capacity(ids.len());
    for (i, &id) in ids.iter().enumerate() {
        at.insert(id, i);
    }
    index
        .iter()
        .map(|id| at.get(id).map_or(missing, |&i| values[i]))
        .collect()
}

/// `pd.concat([old, new])`, `drop_duplicates(keep="last")` on the chooser
/// ID, then `sort_index()` (`location_choice.py:1112-1121`): the simulation
/// method's choices after a pass that re-ran some choosers.
fn merge_choices(old: SegmentChoices, new: SegmentChoices) -> SegmentChoices {
    let mut by_id: BTreeMap<i64, (i64, Option<f64>, Option<f64>)> = BTreeMap::new();
    for c in [old, new] {
        for (k, (&id, &zone)) in c.chooser_ids.iter().zip(&c.choices).enumerate() {
            let ls = c.logsums.as_ref().map(|v| v[k]);
            let mcls = c.mode_choice_logsums.as_ref().map(|v| v[k]);
            by_id.insert(id, (zone, ls, mcls));
        }
    }
    let mut out = SegmentChoices::default();
    let with_ls = by_id.values().next().is_some_and(|v| v.1.is_some());
    let with_mcls = by_id.values().next().is_some_and(|v| v.2.is_some());
    let mut ls = Vec::new();
    let mut mcls = Vec::new();
    for (id, (zone, l, m)) in by_id {
        out.chooser_ids.push(id);
        out.choices.push(zone);
        ls.push(l.unwrap_or(f64::NAN));
        mcls.push(m.unwrap_or(f64::NAN));
    }
    out.logsums = with_ls.then_some(ls);
    out.mode_choice_logsums = with_mcls.then_some(mcls);
    out
}

/// `iterate_location_choice` (`location_choice.py:982-1240`): run location
/// choice, and with shadow pricing on repeat it, adjusting shadow prices
/// between passes, until the fit test passes or the iterations run out.
///
/// Choosers are `persons_merged` rows whose `CHOOSER_FILTER_COLUMN_NAME` is
/// true, sorted by person (`:1038-1042`). Each pass (`:1062-1173`):
///
/// - from the second pass on, the shadow prices are updated; the simulation
///   method then re-runs only the choosers it drew (`:1065-1073`);
/// - every chooser keeps drawing from its own random stream, whose offsets
///   carry over from the pass before; with explicit error terms, the
///   offsets of the pass's choosers go back to zero from the second pass
///   on, so each pass draws the same numbers (`:1074-1085`);
/// - the simulation method merges the new choices into the old
///   (`:1105-1123`); the other methods replace them;
/// - choices of households skipped after failed choices are dropped
///   (`:1128-1153`);
/// - the calculator counts the choices into `modeled_size` (`:1155-1160`),
///   records the pass (and writes ActivitySim's trace files when the
///   pipeline has an output folder, `:1162-1163`), and tests the fit
///   (`:1165-1173`).
///
/// Then the shadow prices are written as `SHADOW_PRICE_TABLE` and the
/// modeled size as `MODELED_SIZE_TABLE` (`:1180-1184`), persons get
/// `DEST_CHOICE_COLUMN_NAME` (int64, -1 for non-choosers) and the logsum
/// columns (float64, NaN for non-choosers) (`:1186-1206`), and
/// `annotate_tables` runs with no locals (`:1223-1229`). The pass history
/// goes to [`Pipeline::shadow_pricing_reports`].
pub fn iterate_location_choice(p: &mut Pipeline, file: &str, trace_label: &str) -> Result<()> {
    iterate_location_choice_with(p, file, trace_label, None)
}

/// One pass of location choice made outside the pipeline (see
/// [`iterate_location_choice_with`]).
pub struct PassChoices {
    /// Choices for the choosers given, in any order.
    pub choices: SegmentChoices,
    /// Households skipped after failed choices in the pass.
    pub skipped: Vec<i64>,
    /// Segments with no destination (see
    /// [`Pipeline::set_no_destination_for_empty_segments`]).
    pub empty_segments: Vec<crate::pipeline::EmptySegment>,
}

/// Makes one pass's choices: given the calculator (with this pass's shadow
/// prices), the pass's choosers (rows of `persons_merged`, sorted by
/// person), and the pass number from 1.
pub type PassRunner<'a> =
    &'a mut dyn FnMut(&ShadowPriceCalculator, &Table, usize) -> Result<PassChoices>;

/// Not upstream: [`iterate_location_choice`] with each pass's choices made
/// by `runner` when one is given, for example by worker pipelines on other
/// threads that each hold the same tables and a fixed share of the
/// choosers (see [`location_pass`]). Everything else (shadow prices, fit,
/// tables, annotation) runs here as in the serial step. The simulation
/// method, which re-draws choosers between passes from this pipeline's
/// streams, is refused with a runner. With no runner this is the serial
/// step, unchanged.
pub fn iterate_location_choice_with(
    p: &mut Pipeline,
    file: &str,
    trace_label: &str,
    mut runner: Option<PassRunner<'_>>,
) -> Result<()> {
    let model = LocationModel::read(p, file)?;
    model.refuse_unsupported(p)?;
    let s = &model.settings;

    // The step's injected tables, as they stood when it began.
    let persons_merged = persons_merged(p)?;
    let mut persons = p.dataframe("persons")?;

    // location_choice.py:1038-1042
    let Some(filter_col) = &s.chooser_filter_column_name else {
        bail!("{file}: CHOOSER_FILTER_COLUMN_NAME is required");
    };
    let filtered = filter_true(&persons_merged, filter_col)?;
    let mut order: Vec<usize> = (0..filtered.len()).collect();
    order.sort_by_key(|&i| filtered.index()[i]);
    let persons_merged_df = filtered.take(&order);
    // location_choice.py:1048-1050
    let Some(segment_col) = &s.chooser_segment_column_name else {
        bail!("{file}: CHOOSER_SEGMENT_COLUMN_NAME is required");
    };
    if !persons_merged_df.has(segment_col) {
        bail!("CHOOSER_SEGMENT_COLUMN '{segment_col}' not in persons_merged table.");
    }

    let mut spc = ShadowPriceCalculator::load(p, s)?;
    let want_logsums = model.want_logsums();
    let simulation = spc.method() == Some(ShadowPriceMethod::Simulation);
    let mut choices = SegmentChoices::default();
    for iteration in 1..=spc.max_iterations {
        // location_choice.py:1063-1073
        let mut resampled = None;
        if spc.use_shadow_pricing && iteration > 1 {
            spc.update_shadow_prices(p, &persons_merged)?;
            if simulation {
                let rows = rows_in(persons_merged_df.index(), &spc.sampled_persons);
                resampled = Some(persons_merged_df.take(&rows));
            }
        }
        // location_choice.py:1087-1099
        let choices_ = match runner.as_mut() {
            None => {
                let pass_choosers = resampled.as_ref().unwrap_or(&persons_merged_df);
                reset_offsets_for_pass(p, pass_choosers, iteration)?;
                run_location_choice(
                    p,
                    &model,
                    pass_choosers,
                    &spc,
                    want_logsums,
                    &format!("{trace_label}.i{iteration}"),
                )?
            }
            Some(run) => {
                if simulation {
                    bail!(
                        "{file}: the simulation shadow pricing method cannot run location choice passes outside the pipeline"
                    );
                }
                let r = run(&spc, &persons_merged_df, iteration)?;
                p.record_skipped_households(&format!("{trace_label}.i{iteration}"), &r.skipped);
                for e in r.empty_segments {
                    p.record_empty_segment(e);
                }
                in_serial_order(r.choices, &persons_merged_df, segment_col, &spc.segment_ids)?
            }
        };
        // location_choice.py:1105-1126
        if simulation && iteration > 1 {
            // A pass with no choosers leaves the choices as they were.
            if !choices_.chooser_ids.is_empty() {
                choices = merge_choices(choices, choices_);
            }
        } else {
            choices = choices_;
        }

        // location_choice.py:1128-1153
        let skipped = p.skipped_household_ids();
        if p.skip_failed_choices()? && !skipped.is_empty() {
            let Some(hh) = persons_merged_df.column("household_id")?.to_i64() else {
                bail!("persons_merged.household_id is not an integer column");
            };
            let hh = reindex(
                persons_merged_df.index(),
                &hh,
                &choices.chooser_ids,
                i64::MIN,
            );
            let mut sorted = skipped.clone();
            sorted.sort_unstable();
            let keep: Vec<usize> = (0..hh.len())
                .filter(|&i| sorted.binary_search(&hh[i]).is_err())
                .collect();
            let pick = |v: &[i64]| keep.iter().map(|&i| v[i]).collect::<Vec<_>>();
            let pickf = |v: &[f64]| keep.iter().map(|&i| v[i]).collect::<Vec<_>>();
            choices = SegmentChoices {
                chooser_ids: pick(&choices.chooser_ids),
                choices: pick(&choices.choices),
                logsums: choices.logsums.as_deref().map(pickf),
                mode_choice_logsums: choices.mode_choice_logsums.as_deref().map(pickf),
            };
        }

        // location_choice.py:1155-1160
        let Some(seg) = persons_merged_df.column(segment_col)?.to_i64() else {
            bail!("{segment_col} is not an integer column");
        };
        let chooser_segments = reindex(
            persons_merged_df.index(),
            &seg,
            &choices.chooser_ids,
            i64::MIN,
        );
        spc.set_choices(&choices.chooser_ids, &choices.choices, &chooser_segments)?;
        // location_choice.py:1162-1163
        spc.record_iteration(p, iteration)?;
        // location_choice.py:1165-1173
        if spc.use_shadow_pricing && spc.check_fit(iteration)? {
            break;
        }
    }
    // location_choice.py:1177: drop the shadow pricing draws' channel.
    spc.cleanup_rng_channel(p);
    p.push_shadow_pricing_report(spc.report(trace_label));

    // location_choice.py:1180-1184
    if spc.use_shadow_pricing
        && let Some(name) = &s.shadow_price_table
    {
        let mut t = spc
            .shadow_prices
            .clone()
            .expect("set when shadow pricing is on");
        crate::pipeline::rename_table(&mut t, name);
        p.add_table(t)?;
    }
    if let Some(name) = &s.modeled_size_table {
        let mut t = spc
            .modeled_size
            .clone()
            .expect("set_choices ran at least once");
        crate::pipeline::rename_table(&mut t, name);
        p.add_table(t)?;
    }

    // location_choice.py:1192-1206
    let ids = persons.index().to_vec();
    let dest_col = s.dest_choice_column_name.as_deref().expect("checked");
    persons.set(
        dest_col,
        Column::I64(reindex(
            &choices.chooser_ids,
            &choices.choices,
            &ids,
            NO_DEST_ZONE,
        )),
    )?;
    if let Some(c) = &s.dest_choice_logsum_column_name {
        let v = choices.logsums.as_deref().expect("want_logsums");
        persons.set(
            c,
            Column::F64(reindex(&choices.chooser_ids, v, &ids, f64::NAN)),
        )?;
    }
    if let Some(c) = &model.mc_logsum_column_name {
        let v = choices
            .mode_choice_logsums
            .as_deref()
            .expect("want_logsums");
        persons.set(
            c,
            Column::F64(reindex(&choices.chooser_ids, v, &ids, f64::NAN)),
        )?;
    }
    p.add_table(persons)?;

    // location_choice.py:1223-1229: every annotate_<table> setting, with no
    // locals and no skims.
    let annotate: Vec<(&str, Option<crate::config::Preprocessor>)> =
        ["trips", "tours", "vehicles", "persons", "households"]
            .into_iter()
            .map(|t| Ok((t, model.raw.preprocessor(&format!("annotate_{t}"))?)))
            .collect::<Result<_>>()?;
    let refs: Vec<(&str, Option<&crate::config::Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &[])
}

/// `reset_offsets_for_df(persons_merged_df_)` (`location_choice.py:1074-1085`):
/// with explicit error terms, from the second pass on, the offsets of the
/// pass's choosers in their own channel go back to zero, so every pass
/// draws the same numbers for the same person.
fn reset_offsets_for_pass(p: &mut Pipeline, choosers: &Table, iteration: usize) -> Result<()> {
    if iteration > 1 && crate::eet::enabled(p)? {
        let channel = p.channel_for_index(choosers.index_name())?.to_string();
        p.rng_mut()
            .reset_offsets(&channel, choosers.index())
            .map_err(|e| crate::error::Error::new(e.to_string()))?;
    }
    Ok(())
}

/// Choices put in the order [`run_location_choice`] returns them: segment
/// by segment in `SEGMENT_IDS` order, and within a segment in chooser order.
fn in_serial_order(
    c: SegmentChoices,
    choosers: &Table,
    segment_col: &str,
    segment_ids: &[(String, i64)],
) -> Result<SegmentChoices> {
    let Some(seg) = choosers.column(segment_col)?.to_i64() else {
        bail!("{segment_col} is not an integer column");
    };
    let mut at: HashMap<i64, (usize, usize)> = HashMap::with_capacity(choosers.len());
    for (r, (&id, &sg)) in choosers.index().iter().zip(&seg).enumerate() {
        let rank = segment_ids
            .iter()
            .position(|(_, v)| *v == sg)
            .unwrap_or(usize::MAX);
        at.insert(id, (rank, r));
    }
    let mut order: Vec<usize> = (0..c.chooser_ids.len()).collect();
    for &k in &order {
        if !at.contains_key(&c.chooser_ids[k]) {
            bail!(
                "a location pass returned chooser {} who is not a chooser",
                c.chooser_ids[k]
            );
        }
    }
    order.sort_by_key(|&k| at[&c.chooser_ids[k]]);
    let pick_i = |v: &[i64]| order.iter().map(|&k| v[k]).collect::<Vec<_>>();
    let pick_f = |v: &[f64]| order.iter().map(|&k| v[k]).collect::<Vec<_>>();
    Ok(SegmentChoices {
        chooser_ids: pick_i(&c.chooser_ids),
        choices: pick_i(&c.choices),
        logsums: c.logsums.as_deref().map(pick_f),
        mode_choice_logsums: c.mode_choice_logsums.as_deref().map(pick_f),
    })
}

/// One pass of a location model for some choosers, on a worker pipeline
/// that holds the same tables as the coordinating one and is inside the
/// same step (run it inside `Pipeline::run_step` with the step's name, so
/// random streams are keyed alike). Each chooser draws from its own stream,
/// so a worker that always handles the same choosers draws what the serial
/// step would for them. With explicit error terms the choosers' offsets go
/// back to zero from the second pass on, as in the serial step.
pub fn location_pass(
    p: &mut Pipeline,
    file: &str,
    trace_label: &str,
    choosers: &Table,
    spc: &ShadowPriceCalculator,
    iteration: usize,
) -> Result<PassChoices> {
    let model = LocationModel::read(p, file)?;
    reset_offsets_for_pass(p, choosers, iteration)?;
    let before = p.skipped_household_ids();
    let empty_before = p.empty_segments().len();
    let choices = run_location_choice(
        p,
        &model,
        choosers,
        spc,
        model.want_logsums(),
        &format!("{trace_label}.i{iteration}"),
    )?;
    let skipped = p
        .skipped_household_ids()
        .into_iter()
        .filter(|h| !before.contains(h))
        .collect();
    Ok(PassChoices {
        choices,
        skipped,
        empty_segments: p.empty_segments()[empty_before..].to_vec(),
    })
}

/// `school_location` (`location_choice.py:1292-1338`).
pub fn school_location(p: &mut Pipeline) -> Result<()> {
    iterate_location_choice(p, "school_location.yaml", "school_location")
}

/// `workplace_location` (`location_choice.py:1243-1289`).
pub fn workplace_location(p: &mut Pipeline) -> Result<()> {
    iterate_location_choice(p, "workplace_location.yaml", "workplace_location")
}

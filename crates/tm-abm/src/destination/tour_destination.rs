//! `run_tour_destination` and its three phases
//! (`abm/models/util/tour_destination.py:683-1094`) for a one-zone system,
//! without estimation, presampling, or saved sample tables.

use std::collections::HashMap;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::config::{
    CoefficientMatrix, ModelSettings, Preprocessor, TourLocationSettings, TourModeSettings,
};
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::location::frames::{frame_with, is_monotonic_increasing};
use crate::location::location_choice::ALT_LOGSUM;
use crate::location::logsums::{LogsumModel, compute_location_choice_logsums};
use crate::location::sample::{
    DestinationRun, SampleCall, SampleTrace, StableAlts, interaction_sample_observed,
};
use crate::location::sample_simulate::{SampleSimulateCall, evaluate_sample};
use crate::pipeline::Pipeline;
use crate::size_terms::SizeTermCalculator;
use crate::steps::expressions::assign_in_place;
use crate::tours::table::{labels, merge_on_right_index};

/// A tour destination model's settings (`TourLocationComponentSettings`,
/// `core/configuration/logit.py:250-330`): the typed location view, the
/// raw file, and the keys only tour destination reads.
pub struct TourDestinationModel {
    pub file: String,
    pub settings: TourLocationSettings,
    pub raw: ModelSettings,
    /// `SIZE_TERM_SELECTOR`.
    pub size_term_selector: String,
    /// `SEGMENTS`, in file order.
    pub segments: Vec<String>,
    /// `CHOOSER_ID_COLUMN` (default `person_id`).
    pub chooser_id_column: String,
}

impl TourDestinationModel {
    pub fn read(p: &Pipeline, file: &str) -> Result<TourDestinationModel> {
        let raw = p.config().model_settings(file)?;
        let settings = TourLocationSettings::from_settings(&raw)?;
        let Some(size_term_selector) = raw.opt_str("SIZE_TERM_SELECTOR")? else {
            bail!("{file}: SIZE_TERM_SELECTOR is required for tour destination");
        };
        // tour_destination.py:991: `for segment_name in segments` fails on None.
        let segments = raw.str_list("SEGMENTS")?;
        if segments.is_empty() {
            bail!("{file}: SEGMENTS is required for tour destination");
        }
        let chooser_id_column = raw
            .opt_str("CHOOSER_ID_COLUMN")?
            .unwrap_or_else(|| "person_id".to_string());
        let m = TourDestinationModel {
            file: file.to_string(),
            settings,
            raw,
            size_term_selector,
            segments,
            chooser_id_column,
        };
        m.refuse_unsupported(p)?;
        Ok(m)
    }

    /// `want_logsums = DEST_CHOICE_LOGSUM_COLUMN_NAME is not None`
    /// (`non_mandatory_destination.py:41-42`, `joint_tour_destination.py:41-42`).
    pub fn want_logsums(&self) -> bool {
        self.settings.dest_choice_logsum_column_name.is_some()
    }

    /// The `annotate_<table>` preprocessors, for `annotate_tables`.
    pub fn annotate(&self) -> Result<Vec<(&'static str, Option<Preprocessor>)>> {
        ["trips", "tours", "vehicles", "persons", "households"]
            .into_iter()
            .map(|t| Ok((t, self.raw.preprocessor(&format!("annotate_{t}"))?)))
            .collect()
    }

    /// Settings this port does not carry out, refused up front.
    fn refuse_unsupported(&self, p: &Pipeline) -> Result<()> {
        let f = &self.file;
        // tour_destination.py:131-149, :906-924: annotate_preprocessors with
        // the skim wrapper as `skims` (then `locals_d.update(skims)` in
        // core/expressions.py:237-246); no shipped model sets these.
        for key in [
            "preprocessor",
            "alts_preprocessor_sample",
            "alts_preprocessor_simulate",
        ] {
            if self.raw.get(key).is_some_and(|v| !v.is_null()) {
                bail!("{f}: '{key}' in tour destination settings is not supported");
            }
        }
        if self.settings.coefficients.is_none() {
            bail!(
                "{f}: COEFFICIENTS is required (specs without a coefficients file are not supported)"
            );
        }
        // tour_destination.py:984-987
        if self.settings.chooser_segment_column_name.is_none() && self.segments.len() != 1 {
            bail!(
                "CHOOSER_SEGMENT_COLUMN_NAME not specified in model_settings to slice SEGMENTS: {:?}",
                self.segments
            );
        }
        let s = p.config().settings();
        let flag = |k: &str| s.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        // tour_destination.py:112-116
        if flag("disable_destination_sampling") {
            bail!("disable_destination_sampling is not supported");
        }
        // non_mandatory_destination.py:44-47
        if flag("want_dest_choice_sample_tables")
            && self.settings.dest_choice_sample_table_name.is_some()
        {
            bail!(
                "want_dest_choice_sample_tables (saving the destination sample) is not supported"
            );
        }
        // tour_destination.py:711-717: presampling for two- and three-zone systems.
        if p.config().network_settings()?.zone_system != 1 {
            bail!("tour destination choice is ported for one-zone systems only");
        }
        Ok(())
    }

    fn coefficients(&self) -> &str {
        self.settings.coefficients.as_deref().expect("checked")
    }
}

/// `simulate.spec_for_segment(state, None, spec_id, segment_name, ...)`
/// (`core/simulate.py:250-315`) with a coefficients file.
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

/// `pd.merge(tours, persons_merged, left_on=chooser_id_column,
/// right_index=True, how="left")`, sorted by tour when not already
/// (`tour_destination.py:699-708`, `:861-870`). Columns both tables have
/// get `_x` and `_y`. Every tour must have its person (pandas would fill
/// NaN).
fn tours_with_persons(tours: &Table, persons_merged: &Table, chooser_id: &str) -> Result<Table> {
    let merged = merge_on_right_index(tours, chooser_id, persons_merged, ("_x", "_y"))?;
    if merged.len() != tours.len() {
        bail!(
            "{} of {} tours have no {chooser_id} in persons_merged",
            tours.len() - merged.len(),
            tours.len()
        );
    }
    // A unique index sorts the same with any sort algorithm.
    if is_monotonic_increasing(merged.index()) {
        return Ok(merged);
    }
    let mut order: Vec<usize> = (0..merged.len()).collect();
    order.sort_by_key(|&i| merged.index()[i]);
    Ok(merged.take(&order))
}

/// The locals both destination specs see (`tour_destination.py:118-126`,
/// `:896-903`): the skim wrapper, its key names, `timeframe`, then the
/// model's `CONSTANTS`.
fn destination_locals(
    model: &TourDestinationModel,
    orig_key: &str,
    dest_key: &str,
) -> Vec<(String, Value)> {
    let mut locals: Vec<(String, Value)> = vec![
        ("skims".into(), skim_wrapper(orig_key, dest_key, None, None)),
        ("orig_col_name".into(), Value::str(orig_key)),
        ("dest_col_name".into(), Value::str(dest_key)),
        ("timeframe".into(), Value::str("timeless")),
    ];
    locals.extend(mapping_names(&model.settings.constants));
    locals
}

/// A segment's destination sample: one row per distinct (tour, zone), by
/// tour then zone.
#[derive(Clone, Debug)]
pub struct DestinationSample {
    pub tour_ids: Vec<i64>,
    /// `ALT_DEST_COL_NAME`, int32 as the sampler stores it.
    pub alternatives: Vec<i32>,
    /// float32.
    pub probs: Vec<f32>,
    /// uint32.
    pub pick_counts: Vec<u32>,
    /// `CHOOSER_ID_COLUMN` of each row's tour (`tour_destination.py:752`).
    pub chooser_ids: Vec<i64>,
    /// `mode_choice_logsum`: the logsums, or `None` when `LOGSUM_SETTINGS`
    /// is unset and the column is the int64 zero upstream assigns (`:1045`).
    pub logsums: Option<Vec<f64>>,
}

impl DestinationSample {
    pub fn len(&self) -> usize {
        self.tour_ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tour_ids.is_empty()
    }

    /// The sample as upstream's frame, in its column order: `<alt_dest>`,
    /// `prob`, `pick_count`, `<chooser_id>`, and with `with_logsums`
    /// `mode_choice_logsum`.
    fn frame(&self, index_name: &str, model: &TourDestinationModel, with_logsums: bool) -> Frame {
        let mut cols = crate::location::sample::sample_columns(
            &model.settings.alt_dest_col_name,
            &self.alternatives,
            &self.probs,
            &self.pick_counts,
            model.settings.sample_size == 0,
        );
        cols.push((
            model.chooser_id_column.as_str(),
            Column::I64(self.chooser_ids.clone()),
        ));
        if with_logsums {
            let c = match &self.logsums {
                Some(v) => Column::F64(v.clone()),
                None => Column::I64(vec![0; self.len()]),
            };
            cols.push((ALT_LOGSUM, c));
        }
        frame_with(Index::new(Some(index_name), self.tour_ids.clone()), cols)
    }
}

/// `run_destination_sample` and `destination_sample`
/// (`tour_destination.py:683-754`, `:183-235`, `:78-180`) for a one-zone
/// system: the segment's tours merged with their persons meet every zone
/// with a positive size term, and the sample spec picks `SAMPLE_SIZE` zones
/// per tour. The skim wrapper reads `CHOOSER_ORIG_COL_NAME` and the size
/// terms' index name, with `_chooser` on the origin when the two names
/// match (`:199-206`). With explicit error terms the sample's draws are
/// keyed to each zone's place in `full_dest_size_terms`, the segment's size
/// terms with zero-size zones included (`:210-218`).
#[allow(clippy::too_many_arguments)]
pub fn run_destination_sample(
    p: &mut Pipeline,
    model: &TourDestinationModel,
    segment_name: &str,
    tours: &Table,
    persons_merged: &Table,
    dest_size_terms: &Frame,
    full_dest_size_terms: &Frame,
    trace_label: &str,
) -> Result<DestinationSample> {
    sample_segment(
        p,
        model,
        segment_name,
        tours,
        persons_merged,
        dest_size_terms,
        full_dest_size_terms,
        trace_label,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn sample_segment(
    p: &mut Pipeline,
    model: &TourDestinationModel,
    segment_name: &str,
    tours: &Table,
    persons_merged: &Table,
    dest_size_terms: &Frame,
    full_dest_size_terms: &Frame,
    trace_label: &str,
    trace: Option<&mut SampleTrace>,
) -> Result<DestinationSample> {
    let s = &model.settings;
    let choosers = tours_with_persons(tours, persons_merged, &model.chooser_id_column)?;
    // tour_destination.py:199-203
    let dest_key = dest_size_terms.index.name.clone().unwrap_or_default();
    let orig_key = if s.chooser_orig_col_name == dest_key {
        format!("{}_chooser", s.chooser_orig_col_name)
    } else {
        s.chooser_orig_col_name.clone()
    };
    let locals = destination_locals(model, &orig_key, &dest_key);
    // tour_destination.py:93-101
    let spec = spec_for_segment(p, &s.sample_spec, model.coefficients(), segment_name)?;
    // tour_destination.py:105
    let Ok(sample_size) = usize::try_from(s.sample_size) else {
        bail!("SAMPLE_SIZE {} is negative", s.sample_size);
    };
    if dest_size_terms.is_empty() {
        bail!("{trace_label}: no zones with non-zero size terms for {segment_name}");
    }
    // tour_destination.py:210-218: full.index.get_indexer(dest.index),
    // every zone found.
    let positions: Vec<usize> = if crate::eet::enabled(p)? {
        let at: HashMap<i64, usize> = full_dest_size_terms
            .index
            .values
            .iter()
            .enumerate()
            .map(|(i, &z)| (z, i))
            .collect();
        dest_size_terms
            .index
            .values
            .iter()
            .map(|z| {
                at.get(z).copied().ok_or_else(|| {
                    Error::new(format!("zone {z} is not among the segment's size terms"))
                })
            })
            .collect::<Result<_>>()?
    } else {
        Vec::new()
    };
    let stable_alts = crate::eet::enabled(p)?.then_some(StableAlts {
        positions: &positions,
        n_total: full_dest_size_terms.len(),
    });
    // tour_destination.py:151-171
    let sample = interaction_sample_observed(
        p,
        &SampleCall {
            choosers: &Frame::from_table(&choosers),
            alternatives: dest_size_terms,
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
    // tour_destination.py:178, :752: the tour's chooser ID on every row.
    let Some(ids) = tours.column(&model.chooser_id_column)?.to_i64() else {
        bail!("tours.{} is not an integer column", model.chooser_id_column);
    };
    let by_tour: HashMap<i64, i64> = tours.index().iter().copied().zip(ids).collect();
    let chooser_ids = sample
        .chooser_ids
        .iter()
        .map(|t| {
            by_tour
                .get(t)
                .copied()
                .ok_or_else(|| Error::new(format!("sampled tour {t} is not among the tours")))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(DestinationSample {
        tour_ids: sample.chooser_ids,
        alternatives: sample.alternatives,
        probs: sample.probs,
        pick_counts: sample.pick_counts,
        chooser_ids,
        logsums: None,
    })
}

/// `run_destination_logsums` (`tour_destination.py:757-824`): the sample
/// merged with `persons_merged` on the chooser ID (`:797-803`, so the rows
/// carry person columns but no tour columns), then the tour mode choice
/// logsum of every row for `tour_purpose`
/// ([`compute_location_choice_logsums`]). The rows are indexed by tour, so
/// the preprocessor's lognormal draws come from the tours channel.
pub fn run_destination_logsums(
    p: &mut Pipeline,
    model: &TourDestinationModel,
    tour_purpose: &str,
    persons_merged: &Table,
    sample: &mut DestinationSample,
    logsum_file: &str,
) -> Result<()> {
    if sample.is_empty() {
        bail!("run_destination_logsums: the sample is empty");
    }
    let logsum_settings =
        TourModeSettings::from_settings(&p.config().model_settings(logsum_file)?)?;
    let mut logsum_model = LogsumModel::load(
        p,
        logsum_file,
        &logsum_settings,
        tour_purpose,
        &model.settings.logsum_preprocessor,
    )?;
    if model.chooser_id_column == "proto_person_id" {
        logsum_model.for_prototypes()?;
    }
    let index_name = if model.chooser_id_column == "proto_person_id" {
        "proto_tour_id"
    } else {
        "tour_id"
    };
    let sf = sample.frame(index_name, model, false);
    let mut left = Table::new("destination_sample", index_name, sample.tour_ids.clone());
    for (n, c) in sf.names.iter().zip(&sf.columns) {
        left.set(n, c.clone())?;
    }
    let mut choosers = merge_on_right_index(
        &left,
        &model.chooser_id_column,
        persons_merged,
        ("_x", "_y"),
    )?;
    if choosers.len() != left.len() {
        bail!(
            "some sampled tours have no {} in persons_merged",
            model.chooser_id_column
        );
    }
    let logsums = compute_location_choice_logsums(
        p,
        &mut choosers,
        tour_purpose,
        &logsum_model,
        &model.settings,
    )?;
    if logsums.len() != sample.len() {
        bail!("logsums do not line up with the sample");
    }
    // tour_destination.py:822
    sample.logsums = Some(logsums);
    Ok(())
}

/// One segment's choices, in the order of its (sorted) tours.
#[derive(Clone, Debug, Default)]
pub struct DestinationChoices {
    pub tour_ids: Vec<i64>,
    /// The chosen zone (`choice`).
    pub choices: Vec<i64>,
    /// `logsum`, the destination choice logsum, when asked for.
    pub logsums: Option<Vec<f64>>,
}

/// `run_destination_simulate` (`tour_destination.py:827-963`): the sample
/// gets each zone's size term (`reindex`, `:880-882`), and the spec chooses
/// one sampled zone per tour. The skim wrapper reads
/// `CHOOSER_ORIG_COL_NAME` and `ALT_DEST_COL_NAME` (`:893-894`).
#[allow(clippy::too_many_arguments)]
pub fn run_destination_simulate(
    p: &mut Pipeline,
    model: &TourDestinationModel,
    segment_name: &str,
    tours: &Table,
    persons_merged: &Table,
    sample: &DestinationSample,
    dest_size_terms: &Frame,
    want_logsums: bool,
    trace_label: &str,
) -> Result<DestinationChoices> {
    evaluate_destination(
        p,
        model,
        segment_name,
        tours,
        persons_merged,
        sample,
        dest_size_terms,
        want_logsums,
        trace_label,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_destination(
    p: &mut Pipeline,
    model: &TourDestinationModel,
    segment_name: &str,
    tours: &Table,
    persons_merged: &Table,
    sample: &DestinationSample,
    dest_size_terms: &Frame,
    want_logsums: bool,
    trace_label: &str,
    logsums_only: bool,
) -> Result<DestinationChoices> {
    let s = &model.settings;
    // tour_destination.py:848-856
    let spec = spec_for_segment(p, &s.spec, model.coefficients(), segment_name)?;
    // tour_destination.py:861-870
    let choosers = tours_with_persons(tours, persons_merged, &model.chooser_id_column)?;
    let index_name = choosers.index_name().to_string();
    // tour_destination.py:880-882
    let mut alternatives = sample.frame(&index_name, model, true);
    let size = dest_size_terms
        .column("size_term")
        .and_then(Column::to_f64)
        .ok_or_else(|| Error::new("dest_size_terms has no numeric size_term"))?;
    let at: HashMap<i64, usize> = dest_size_terms
        .index
        .values
        .iter()
        .enumerate()
        .map(|(i, &z)| (z, i))
        .collect();
    let sizes: Vec<f64> = sample
        .alternatives
        .iter()
        .map(|&z| at.get(&i64::from(z)).map_or(f64::NAN, |&i| size[i]))
        .collect();
    alternatives.set("size_term", Column::F64(sizes));
    // tour_destination.py:893-903
    let locals = destination_locals(model, &s.chooser_orig_col_name, &s.alt_dest_col_name);
    // tour_destination.py:930-936: keyed to the land use zones.
    let alts_context = if crate::eet::enabled(p)? {
        crate::eet::AltsContext::from_ids(&p.frame("land_use")?.index.values)
    } else {
        None
    };
    // tour_destination.py:938-956
    let r = evaluate_sample(
        p,
        &SampleSimulateCall {
            choosers: &Frame::from_table(&choosers),
            alternatives: &alternatives,
            spec: &spec,
            choice_column: &s.alt_dest_col_name,
            allow_zero_probs: false,
            zero_prob_choice_val: None,
            want_logsums,
            locals: &locals,
            trace_label,
            alts_context,
        },
        logsums_only,
    )?;
    Ok(DestinationChoices {
        tour_ids: r.chooser_ids,
        choices: r.choices,
        logsums: r.logsums,
    })
}

/// `run_tour_destination(state, tours, persons_merged, want_logsums,
/// want_sample_table=False, model_settings, ...)`
/// (`tour_destination.py:966-1094`): for each segment in `SEGMENTS` order,
/// the tours whose `CHOOSER_SEGMENT_COLUMN_NAME` equals the segment
/// (`:994-997`) are sampled, given logsums when `LOGSUM_SETTINGS` is set
/// (`:1032-1045`, the segment name is the tour purpose), and choose
/// (`:1049-1063`). Segments without tours are skipped (`:1008-1012`). The
/// choices come back concatenated in segment order (`:1081-1082`).
/// `maybe_bias_logsums` (`:1066-1067`) changes nothing unless
/// `bias_location_choice_logsums_for_poisson_sampling` is on, which sampling
/// refuses.
pub fn run_tour_destination(
    p: &mut Pipeline,
    tours: &Table,
    persons_merged: &Table,
    want_logsums: bool,
    model: &TourDestinationModel,
    trace_label: &str,
) -> Result<DestinationChoices> {
    evaluate_segments(
        p,
        tours,
        persons_merged,
        want_logsums,
        model,
        trace_label,
        &mut DestinationRun::Choose,
    )
}

pub(crate) fn evaluate_segments(
    p: &mut Pipeline,
    tours: &Table,
    persons_merged: &Table,
    want_logsums: bool,
    model: &TourDestinationModel,
    trace_label: &str,
    purpose: &mut DestinationRun<'_>,
) -> Result<DestinationChoices> {
    // tour_destination.py:978
    let calculator = SizeTermCalculator::new(p, &model.size_term_selector)?;
    let segment_values = match &model.settings.chooser_segment_column_name {
        Some(c) => Some(labels(tours.column(c)?, c)?),
        None => None,
    };
    let mut out = DestinationChoices {
        logsums: want_logsums.then(Vec::new),
        ..Default::default()
    };
    for segment_name in &model.segments {
        let segment_trace_label = format!("{trace_label}.{segment_name}");
        // tour_destination.py:994-997
        let choosers = match &segment_values {
            Some(v) => {
                let rows: Vec<usize> = (0..tours.len())
                    .filter(|&i| v[i].as_deref() == Some(segment_name.as_str()))
                    .collect();
                tours.take(&rows)
            }
            None => tours.clone(),
        };
        // tour_destination.py:1000-1006
        let dest_size_terms = calculator.dest_size_terms_df(segment_name)?;
        let full_dest_size_terms = calculator.full_segment(segment_name)?;
        // tour_destination.py:1008-1012
        if choosers.is_empty() {
            continue;
        }
        let mut sample = sample_segment(
            p,
            model,
            segment_name,
            &choosers,
            persons_merged,
            &dest_size_terms,
            &full_dest_size_terms,
            &format!("{segment_trace_label}.sample"),
            purpose.trace(),
        )?;
        // tour_destination.py:1032-1045
        if let Some(file) = &model.settings.logsum_settings {
            run_destination_logsums(p, model, segment_name, persons_merged, &mut sample, file)?;
        }
        if let Some(trace) = purpose.trace() {
            trace.record(
                &format!("sample_destination_{segment_name}"),
                sample.frame(choosers.index_name(), model, true),
            )?;
        }
        let choices = evaluate_destination(
            p,
            model,
            segment_name,
            &choosers,
            persons_merged,
            &sample,
            &dest_size_terms,
            want_logsums,
            &format!("{segment_trace_label}.simulate"),
            purpose.logsums_only(),
        )?;
        out.tour_ids.extend(&choices.tour_ids);
        out.choices.extend(&choices.choices);
        if let (Some(a), Some(b)) = (out.logsums.as_mut(), choices.logsums) {
            a.extend(b);
        }
    }
    Ok(out)
}

/// The body `joint_tour_destination` and `non_mandatory_tour_destination`
/// share (`joint_tour_destination.py:33-124`,
/// `non_mandatory_destination.py:33-153`), without estimation or saved
/// sample tables: tours of `tour_category` choose destinations
/// ([`run_tour_destination`]), `destination` and the logsum column are
/// written ([`assign_tour_destinations`]), with `require_destinations` every
/// tour must have a destination (`non_mandatory_destination.py:126-128`;
/// joint tour destination has no such check), the tours table is
/// added, and the model's `annotate_*` specs run with no locals. No chooser
/// tours means no change at all (`tracing.no_results`).
pub fn tour_destination_step(
    p: &mut Pipeline,
    settings_file: &str,
    tour_category: &str,
    require_destinations: bool,
    trace_label: &str,
) -> Result<()> {
    let model = TourDestinationModel::read(p, settings_file)?;
    let mut tours = p.dataframe("tours")?;
    let persons_merged = crate::steps::tables::persons_merged(p)?;
    // joint_tour_destination.py:50, non_mandatory_destination.py:50
    let category = labels(tours.column("tour_category")?, "tour_category")?;
    let rows: Vec<usize> = (0..tours.len())
        .filter(|&i| category[i].as_deref() == Some(tour_category))
        .collect();
    // non_mandatory_destination.py:54-62: pure school escort tours already
    // have their destination and do not choose one.
    let school_escort = tour_category == "non_mandatory" && p.has_table("school_escort_tours");
    let pure_escort: Vec<bool> = if school_escort {
        let out = labels(tours.column("school_esc_outbound")?, "school_esc_outbound")?;
        let inb = labels(tours.column("school_esc_inbound")?, "school_esc_inbound")?;
        rows.iter()
            .map(|&i| {
                out[i].as_deref() == Some("pure_escort") || inb[i].as_deref() == Some("pure_escort")
            })
            .collect()
    } else {
        vec![false; rows.len()]
    };
    let choosing: Vec<usize> = rows
        .iter()
        .zip(&pure_escort)
        .filter(|(_, pe)| !**pe)
        .map(|(&i, _)| i)
        .collect();
    // non_mandatory_destination.py:64-66
    if choosing.is_empty() {
        return Ok(());
    }
    let chooser_tours = tours.take(&choosing);
    let want_logsums = model.want_logsums();
    let choices = run_tour_destination(
        p,
        &chooser_tours,
        &persons_merged,
        want_logsums,
        &model,
        trace_label,
    )?;
    if school_escort {
        let nm_tours = tours.take(&rows);
        assign_with_pure_escort_tours(
            &mut tours,
            &nm_tours,
            &pure_escort,
            &choices,
            model.settings.dest_choice_logsum_column_name.as_deref(),
        )?;
    } else {
        assign_tour_destinations(
            &mut tours,
            &chooser_tours,
            &choices,
            model.settings.dest_choice_logsum_column_name.as_deref(),
        )?;
    }
    // non_mandatory_destination.py:126-128 (the assert covers every tour)
    let missing = match tours.column("destination")? {
        c if c.dtype().is_float() => c
            .to_f64()
            .expect("float")
            .iter()
            .filter(|x| x.is_nan())
            .count(),
        _ => 0,
    };
    if require_destinations && missing > 0 {
        bail!("Tours are missing destination: {missing} tours");
    }
    p.add_table(tours)?;
    let annotate = model.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    crate::steps::expressions::annotate_tables(p, &refs, &[])
}

/// For each row of `chooser_tours`, the value of its tour in `ids` and
/// `values`, NaN when the tour has none (`chooser_tours[col] =
/// choices_df[col]`, which aligns on the tour ID).
fn aligned(chooser_tours: &Table, ids: &[i64], values: &[f64]) -> Vec<f64> {
    let at: HashMap<i64, usize> = ids.iter().enumerate().map(|(i, &t)| (t, i)).collect();
    chooser_tours
        .index()
        .iter()
        .map(|t| at.get(t).map_or(f64::NAN, |&i| values[i]))
        .collect()
}

/// What `non_mandatory_tour_destination` writes when school escorting ran
/// (`non_mandatory_destination.py:102-124`): the pure escort tours (in
/// tours order) and then the tours that chose, as
/// `pd.concat([pure_school_escort_tours, non_mandatory_tours])
/// .set_index(nm_tour_index)`, which labels the rows by position with the
/// non-mandatory tours' IDs in tours order. Destinations go to those labels
/// as they stand in the concatenation; logsums, `choices_df["logsum"]`, go
/// by label (NaN for a label that did not choose). When every pure escort
/// tour comes before every other non-mandatory tour in the tours table, as
/// the step order makes them, each tour gets its own values.
pub fn assign_with_pure_escort_tours(
    tours: &mut Table,
    nm_tours: &Table,
    pure_escort: &[bool],
    choices: &DestinationChoices,
    logsum_column: Option<&str>,
) -> Result<()> {
    let labels: Vec<i64> = nm_tours.index().to_vec();
    let index = Index::new(Some(tours.index_name()), labels.clone());
    let current = nm_tours
        .column("destination")?
        .to_f64()
        .ok_or_else(|| crate::error::Error::new("tours.destination is not numeric"))?;
    let chosen: HashMap<i64, f64> = choices
        .tour_ids
        .iter()
        .zip(&choices.choices)
        .map(|(&t, &c)| (t, c as f64))
        .collect();
    // pd.concat([pure, choosing]), each part in tours order.
    let mut concat: Vec<f64> = Vec::with_capacity(labels.len());
    for (i, &pe) in pure_escort.iter().enumerate() {
        if pe {
            concat.push(current[i]);
        }
    }
    for (i, &pe) in pure_escort.iter().enumerate() {
        if !pe {
            concat.push(
                chosen
                    .get(&nm_tours.index()[i])
                    .copied()
                    .unwrap_or(f64::NAN),
            );
        }
    }
    let dest_col = if concat.iter().any(|x| x.is_nan()) {
        Column::F64(concat)
    } else {
        Column::I64(concat.iter().map(|&x| x as i64).collect())
    };
    assign_in_place(
        tours,
        &frame_with(index.clone(), vec![("destination", dest_col)]),
    )?;
    if let Some(name) = logsum_column {
        let Some(logsums) = &choices.logsums else {
            bail!("logsums were not computed for column {name}");
        };
        let by_id: HashMap<i64, f64> = choices
            .tour_ids
            .iter()
            .zip(logsums)
            .map(|(&t, &l)| (t, l))
            .collect();
        let v: Vec<f64> = labels
            .iter()
            .map(|t| by_id.get(t).copied().unwrap_or(f64::NAN))
            .collect();
        if tours.has(name) {
            assign_in_place(tours, &frame_with(index, vec![(name, Column::F64(v))]))?;
        } else {
            // core/util.py:397-399 for a column df2 covers only in part.
            let full = aligned(tours, &labels, &v);
            let all = Index::new(Some(tours.index_name()), tours.index().to_vec());
            assign_in_place(tours, &frame_with(all, vec![(name, Column::F64(full))]))?;
        }
    }
    Ok(())
}

/// What `non_mandatory_tour_destination` and `joint_tour_destination` write
/// into the tours table (`non_mandatory_destination.py:102-124`,
/// `joint_tour_destination.py:89-106`):
///
/// - `chooser_tours["destination"] = choices_df.choice`, then
///   `assign_in_place(tours, chooser_tours[["destination"]])`: integer
///   choices when every chooser tour has one, float64 with NaN otherwise;
///   an existing float64 `destination` column stays float64.
/// - with a logsum column, the same for `choices_df["logsum"]` (float64).
///   When the tours table does not have that column yet, `assign_in_place`
///   adds it with `df[c] = df2[c]`, which aligns on the index and fills NaN
///   for the other tours.
pub fn assign_tour_destinations(
    tours: &mut Table,
    chooser_tours: &Table,
    choices: &DestinationChoices,
    logsum_column: Option<&str>,
) -> Result<()> {
    let index = Index::new(Some(tours.index_name()), chooser_tours.index().to_vec());
    let chosen: Vec<f64> = choices.choices.iter().map(|&c| c as f64).collect();
    let dest = aligned(chooser_tours, &choices.tour_ids, &chosen);
    let dest_col = if dest.iter().any(|x| x.is_nan()) {
        Column::F64(dest)
    } else {
        Column::I64(dest.iter().map(|&x| x as i64).collect())
    };
    assign_in_place(
        tours,
        &frame_with(index.clone(), vec![("destination", dest_col)]),
    )?;
    if let Some(name) = logsum_column {
        let Some(logsums) = &choices.logsums else {
            bail!("logsums were not computed for column {name}");
        };
        let v = aligned(chooser_tours, &choices.tour_ids, logsums);
        if tours.has(name) {
            assign_in_place(tours, &frame_with(index, vec![(name, Column::F64(v))]))?;
        } else {
            // core/util.py:397-399 for a column df2 covers only in part.
            let full = aligned(tours, chooser_tours.index(), &v);
            let all = Index::new(Some(tours.index_name()), tours.index().to_vec());
            assign_in_place(tours, &frame_with(all, vec![(name, Column::F64(full))]))?;
        }
    }
    Ok(())
}

//! Joint tour origin/destination choice, ActivitySim 1.6.0, pinned 8ca6741c.
//! Source: abm/models/tour_od_choice.py and abm/models/util/tour_od.py.
//! ActivitySim, Copyright (c) Zephyr Foundation, BSD-3-Clause.
//! See licenses/ and THIRD-PARTY-NOTICES.md. No calibrated visitor defaults.

use std::collections::BTreeMap;
use std::rc::Rc;

use tm_choice::MatrixRef;
use tm_choice::logit::{ProbsOptions, utils_to_probs};
use tm_choice::sample::{Sample, canonical_order, collapse_duplicates, make_sample_choices};
use tm_choice::sampled_choice::{SampledChoiceOptions, choose_among_sampled};
use tm_core::table::{Column, Table};
use tm_expr::{Frame, Index, Value};

use crate::config::{
    CoefficientMatrix, Coefficients, ModelSettings, TourLocationSettings, TourModeSettings,
};
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::location::frames::{
    drop_unused_columns, interaction_dataset, join_sampled_alternatives,
};
use crate::location::logsums::{LogsumModel, setup_skims};
use crate::location::sample::{eval_interaction_utilities, record_failed_rows, spec_expressions};
use crate::pipeline::{Pipeline, table_from_frame};
use crate::size_terms::SizeTermCalculator;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables, assign_columns};
use crate::steps::simulate::simple_simulate_logsums;
use crate::tours::table::{labels, merge_on_right_index};

/// Diagnostics retain source alternative order and each segment's RNG draws.
#[derive(Clone, Debug)]
pub struct OdSegment {
    pub segment: String,
    pub chooser_ids: Vec<i64>,
    pub alternatives: Table,
    /// Original sample, before external-origin conversion and logsum columns.
    pub sample: Table,
    pub sample_utilities: Vec<f64>,
    pub sample_probabilities: Vec<f64>,
    pub sample_uniforms: Vec<f64>,
    pub mode_logsums: Vec<f64>,
    pub simulation_utilities: Vec<f64>,
    pub simulation_probabilities: Vec<f64>,
    pub simulation_uniforms: Vec<f64>,
    pub choices: Vec<String>,
    pub logsums: Option<Vec<f64>>,
}

#[derive(Clone, Debug, Default)]
pub struct OdResult {
    pub segments: Vec<OdSegment>,
}

pub struct OdModel {
    pub raw: ModelSettings,
    pub location: TourLocationSettings,
    pub origin: String,
    pub destination: String,
    pub key: String,
    pub origin_attributes: Vec<String>,
    pub origin_filter: Option<String>,
    pub segments: Vec<String>,
    pub logsum_column: Option<String>,
}

/// Read OD settings separately from destination settings. OD has its own
/// write-back names and origin-filter rules (tour_od.py:45-52,1163-1176).
pub fn read_settings(p: &Pipeline, file: &str) -> Result<OdModel> {
    let raw = p.config().model_settings(file)?;
    let location = TourLocationSettings::from_settings(&raw)?;
    let origin = raw.req_str("ORIG_COL_NAME")?;
    let destination = raw.req_str("DEST_COL_NAME")?;
    if p.config().network_settings()?.zone_system != 1 {
        bail!("{file}: tour OD presampling is not ported; use a one-zone network");
    }
    if crate::eet::enabled(p)? {
        bail!("{file}: tour OD explicit error terms are not ported");
    }
    crate::location::sample::require_inverse_cdf(p)?;
    if p.config()
        .settings()
        .get("chunk_size")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        != 0
        || p.config()
            .settings()
            .get("chunk_training_mode")
            .and_then(|v| v.as_str())
            .is_some_and(|v| v != "disabled")
    {
        bail!("{file}: tour OD supports one chunk with chunk_size=0 and disabled chunk training");
    }
    if location.sample_size < 0 {
        bail!("{file}: SAMPLE_SIZE must be nonnegative");
    }
    if raw.get("compute_settings").is_some_and(|v| !v.is_null()) {
        bail!("{file}: tour OD nondefault compute_settings are not ported");
    }
    let save = p
        .config()
        .settings()
        .get("want_dest_choice_sample_tables")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if save && raw.opt_str("OD_CHOICE_SAMPLE_TABLE_NAME")?.is_some() {
        bail!("{file}: saving a multi-index OD sample table is not ported");
    }
    let segments = raw.str_list("SEGMENTS")?;
    if segments.is_empty() {
        bail!("{file}: SEGMENTS must not be empty");
    }
    raw.req_str("CHOOSER_SEGMENT_COLUMN_NAME")?;
    raw.req_str("SIZE_TERM_SELECTOR")?;
    if let Some(file) = &location.logsum_settings {
        let logsums = p.config().model_settings(file)?;
        if logsums
            .opt_bool("COMPUTE_TRIP_MODE_CHOICE_LOGSUMS")?
            .unwrap_or(false)
        {
            bail!("tour OD pseudo-trip mode logsums are not ported");
        }
    }
    Ok(OdModel {
        key: format!("{origin}_{destination}"),
        origin,
        destination,
        origin_attributes: raw.str_list("ORIGIN_ATTR_COLS_TO_USE")?,
        origin_filter: raw.opt_str("ORIG_FILTER")?,
        logsum_column: raw.opt_str("OD_CHOICE_LOGSUM_COLUMN_NAME")?,
        segments,
        raw,
        location,
    })
}

fn numeric(t: &Table, column: &str) -> Result<Vec<f64>> {
    t.column(column)?
        .to_f64()
        .ok_or_else(|| Error::new(format!("{column} must be numeric")))
}

fn integers(t: &Table, column: &str) -> Result<Vec<i64>> {
    t.column(column)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{column} must be integer")))
}

fn spec(p: &Pipeline, model: &OdModel, file: &str, segment: &str) -> Result<CoefficientMatrix> {
    let rows = p.config().spec(file)?.for_segment(segment)?;
    let coefficients = match &model.location.coefficients {
        Some(file) => p.config().coefficients(file)?,
        None => Coefficients {
            names: vec![],
            values: vec![],
            constrain: None,
        },
    };
    p.config().coefficient_matrix(&rows, &coefficients)
}

fn locals(model: &OdModel, sampling: bool) -> Vec<(String, Value)> {
    // _od_sample deliberately uses these hardcoded locals (tour_od.py:182-188),
    // even for the one-zone wrapper whose keys are the actual OD column names.
    let mut out = vec![
        (
            "skims".into(),
            skim_wrapper(&model.origin, &model.destination, None, None),
        ),
        ("timeframe".into(), Value::str("timeless")),
        (
            "orig_col_name".into(),
            Value::str(if sampling { "orig_TAZ" } else { &model.origin }),
        ),
        (
            "dest_col_name".into(),
            Value::str(if sampling {
                "dest_TAZ"
            } else {
                &model.destination
            }),
        ),
    ];
    out.extend(mapping_names(&model.location.constants));
    out
}

/// Destination-major product, origin order from land use, then a left join
/// of origin attributes (tour_od.py:96-141). String keys remain public data;
/// lexical ranks allow existing integer kernels to preserve their ordering.
fn alternatives(p: &mut Pipeline, model: &OdModel, sizes: &Frame) -> Result<Table> {
    let land = p.dataframe("land_use")?;
    let mut frame = Frame::new(Index::new(Some(land.index_name()), land.index().to_vec()));
    for name in &model.origin_attributes {
        frame.set(name, land.column(name)?.clone());
    }
    let keep = if let Some(query) = &model.origin_filter {
        let mut host = p.host();
        let mut interp = tm_expr::eval::Interp::new(&mut host);
        let mask = tm_expr::numexpr::eval_query(&mut interp, &frame, query)
            .map_err(|e| Error::new(e.to_string()))?;
        mask.iter()
            .enumerate()
            .filter_map(|(i, &b)| b.then_some(i))
            .collect::<Vec<_>>()
    } else {
        (0..land.len()).collect()
    };
    if keep.is_empty() || sizes.is_empty() {
        bail!("tour OD: no alternatives with eligible origins and positive destination size terms");
    }
    let size = sizes
        .column("size_term")
        .and_then(Column::to_f64)
        .expect("size calculator");
    let count = keep
        .len()
        .checked_mul(sizes.len())
        .filter(|&n| n <= i32::MAX as usize)
        .ok_or_else(|| Error::new("tour OD alternatives exceed the int32 rank range"))?;
    let mut origins = Vec::with_capacity(count);
    let mut destinations = Vec::with_capacity(count);
    let mut terms = Vec::with_capacity(count);
    let mut origin_rows = Vec::with_capacity(count);
    for (d, &destination) in sizes.index.values.iter().enumerate() {
        for &r in &keep {
            origins.push(land.index()[r]);
            destinations.push(destination);
            terms.push(size[d]);
            origin_rows.push(r);
        }
    }
    let keys = origins
        .iter()
        .zip(&destinations)
        .map(|(o, d)| format!("{o}_{d}"))
        .collect::<Vec<_>>();
    let mut sorted = keys.clone();
    sorted.sort();
    sorted.dedup();
    if sorted.len() != keys.len() {
        bail!("tour OD alternatives must have unique keys");
    }
    let ranks = keys
        .iter()
        .map(|k| sorted.binary_search(k).expect("key") as i64)
        .collect();
    let mut out = Table::new("od_alternatives", &model.key, ranks);
    out.set(
        &model.key,
        Column::Str(keys.into_iter().map(Some).collect()),
    )?;
    out.set(&model.destination, Column::I64(destinations))?;
    out.set("size_term", Column::F64(terms))?;
    out.set(&model.origin, Column::I64(origins))?;
    for name in &model.origin_attributes {
        out.set(name, land.column(name)?.take(&origin_rows))?;
    }
    annotate_preprocessor(
        p,
        &mut out,
        model.raw.preprocessor("alts_preprocessor_sample")?.as_ref(),
        &locals(model, true),
    )?;
    Ok(out)
}

fn utility(
    p: &mut Pipeline,
    spec: &CoefficientMatrix,
    choosers: &Table,
    alts: &Table,
    locals: &[(String, Value)],
    sampled: bool,
) -> Result<Vec<f64>> {
    let expressions = spec_expressions(spec);
    let chooser = drop_unused_columns(&Frame::from_table(choosers), &expressions, locals, &[])?;
    let alternatives =
        drop_unused_columns(&Frame::from_table(alts), &expressions, locals, &["tdd"])?;
    let joined = if sampled {
        join_sampled_alternatives(&alternatives, &chooser)?
    } else {
        interaction_dataset(&chooser, &alternatives)?
    };
    eval_interaction_utilities(p, spec, Rc::new(joined), locals)
}

fn sampled_table(model: &OdModel, alts: &Table, sample: &Sample) -> Result<Table> {
    let at = alts
        .index()
        .iter()
        .enumerate()
        .map(|(r, &id)| (id, r))
        .collect::<BTreeMap<_, _>>();
    let rows = sample
        .alternatives
        .iter()
        .map(|&id| at[&i64::from(id)])
        .collect::<Vec<_>>();
    let mut out = Table::new("od_sample", "tour_id", sample.chooser_ids.clone());
    out.set(&model.key, alts.column(&model.key)?.take(&rows))?;
    out.set("prob", Column::F32(sample.probs.clone()))?;
    out.set("pick_count", Column::U32(sample.pick_counts.clone()))?;
    out.set(&model.origin, alts.column(&model.origin)?.take(&rows))?;
    out.set(
        &model.destination,
        alts.column(&model.destination)?.take(&rows),
    )?;
    Ok(out)
}

fn mode_logsums(
    p: &mut Pipeline,
    model: &OdModel,
    segment: &str,
    choosers: &Table,
    sample: &Table,
) -> Result<Vec<f64>> {
    let Some(file) = &model.location.logsum_settings else {
        return Ok(vec![0.; sample.len()]);
    };
    let settings = TourModeSettings::from_settings(&p.config().model_settings(file)?)?;
    let logsum = LogsumModel::load(
        p,
        file,
        &settings,
        segment,
        &model.location.logsum_preprocessor,
    )?;
    if logsum.include_pnr {
        bail!("tour OD park-and-ride logsums are not ported");
    }
    let joined =
        join_sampled_alternatives(&Frame::from_table(sample), &Frame::from_table(choosers))?;
    let mut joined = table_from_frame("od_logsums", &joined)?;
    // Explicit end/start/duration columns override settings, including existing
    // period columns (tour_od.py:943-956; logsums.py:231-280).
    for (target, source) in [("in_period", "end"), ("out_period", "start")] {
        let t = numeric(&joined, source)?;
        let periods = p.time_periods();
        joined.set(
            target,
            Column::Cat {
                codes: periods.label_codes(&t),
                categories: periods.categories().iter().map(|x| x.to_string()).collect(),
                ordered: false,
            },
        )?;
    }
    joined.column("duration")?;
    let mut locals = logsum.locals.clone();
    locals.extend(setup_skims(
        &model.location.chooser_orig_col_name,
        &model.location.alt_dest_col_name,
    ));
    if let Some(pre) = &logsum.preprocessor {
        assign_columns(p, &mut joined, pre, &locals)?;
    }
    simple_simulate_logsums(
        p,
        Rc::new(Frame::from_table(&joined)),
        &logsum.spec,
        logsum.nest.as_ref(),
        &locals,
    )
}

fn run_segment(
    p: &mut Pipeline,
    model: &OdModel,
    segment: &str,
    choosers: &Table,
    sizes: &Frame,
) -> Result<OdSegment> {
    let alts = alternatives(p, model, sizes)?;
    let sample_spec = spec(p, model, &model.location.sample_spec, segment)?;
    let sampling_locals = locals(model, true);
    let sample_utilities = utility(p, &sample_spec, choosers, &alts, &sampling_locals, false)?;
    let disabled = p
        .config()
        .settings()
        .get("disable_destination_sampling")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let size = if disabled {
        0
    } else {
        model.location.sample_size as usize
    }
    .min(alts.len());
    let mut sample_uniforms = Vec::new();
    let mut sample_probabilities = Vec::new();
    let sample = if size == 0 {
        // Full alternative set consumes no sampling RNG (interaction_sample.py:796-822).
        let mut out = Sample::default();
        for &id in choosers.index() {
            for &alt in alts.index() {
                out.chooser_ids.push(id);
                out.alternatives.push(alt as i32);
                out.probs.push(1.);
                out.pick_counts.push(1);
            }
        }
        canonical_order(&out)
    } else {
        let probs = utils_to_probs(
            MatrixRef::new(&sample_utilities, choosers.len(), alts.len())
                .map_err(|e| Error::new(e.to_string()))?,
            ProbsOptions {
                overflow_protection: true,
                ..Default::default()
            },
            p.skip_failed_choices()?,
        )
        .map_err(|e| Error::new(e.to_string()))?;
        record_failed_rows(
            p,
            "tour_od_choice.sample",
            &probs.failed,
            &Frame::from_table(choosers),
        )?;
        sample_probabilities = probs.probs;
        sample_uniforms = p
            .rng_mut()
            .random_for_ids("tours", choosers.index(), size)
            .map_err(|e| Error::new(e.to_string()))?;
        let drawn = make_sample_choices(
            MatrixRef::new(&sample_probabilities, choosers.len(), alts.len())
                .map_err(|e| Error::new(e.to_string()))?,
            choosers.index(),
            alts.index(),
            size,
            &sample_uniforms,
            false,
        )
        .map_err(|e| Error::new(e.to_string()))?;
        canonical_order(&collapse_duplicates(&drawn))
    };
    let original_sample = sampled_table(model, &alts, &sample)?;
    let mut sample_table = original_sample.clone();
    // This source validation occurs after sampling, preserving rejection offsets.
    match model.origin_filter.as_deref() {
        Some("original_MAZ > 0") => {}
        Some("external_TAZ > 0") => {
            let land = p.dataframe("land_use")?;
            let at = land.positions_by_id()?;
            let external = integers(&land, "external_MAZ")?;
            let mapped = integers(&sample_table, &model.origin)?
                .iter()
                .map(|id| external[at[id]])
                .collect();
            sample_table.set(&model.origin, Column::I64(mapped))?;
        }
        _ => bail!(
            "Not sure how you identified tour origins but you probably need to choose a different ORIG_FILTER setting"
        ),
    }
    let mode_logsums = mode_logsums(p, model, segment, choosers, &sample_table)?;
    sample_table.set("tour_mode_choice_logsum", Column::F64(mode_logsums.clone()))?;
    let origins = integers(&sample_table, &model.origin)?;
    let destinations = integers(&sample_table, &model.destination)?;
    let keys = origins
        .iter()
        .zip(&destinations)
        .map(|(o, d)| format!("{o}_{d}"))
        .collect::<Vec<_>>();
    sample_table.set(
        &model.key,
        Column::Str(keys.iter().cloned().map(Some).collect()),
    )?;
    let at = sizes
        .index
        .values
        .iter()
        .enumerate()
        .map(|(r, &id)| (id, r))
        .collect::<BTreeMap<_, _>>();
    let size_terms = sizes
        .column("size_term")
        .and_then(Column::to_f64)
        .expect("size terms");
    let destination_ids = integers(&sample_table, &model.location.alt_dest_col_name)?;
    sample_table.set(
        "size_term",
        Column::F64(
            destination_ids
                .iter()
                .map(|id| {
                    at.get(id).map(|&i| size_terms[i]).ok_or_else(|| {
                        Error::new(format!("tour OD destination {id} has no size term"))
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        ),
    )?;
    let land = p.dataframe("land_use")?;
    for name in &model.origin_attributes {
        // External origins must resolve to land use, just as the upstream left join.
        sample_table.set(
            name,
            reindex(
                &land,
                name,
                &origins.iter().copied().map(Some).collect::<Vec<_>>(),
            )?,
        )?;
    }
    let simulation_locals = locals(model, false);
    annotate_preprocessor(
        p,
        &mut sample_table,
        model
            .raw
            .preprocessor("alts_preprocessor_simulate")?
            .as_ref(),
        &simulation_locals,
    )?;
    let simulate_spec = spec(p, model, &model.location.spec, segment)?;
    let simulation_utilities = utility(
        p,
        &simulate_spec,
        choosers,
        &sample_table,
        &simulation_locals,
        true,
    )?;
    let simulation_uniforms = p
        .rng_mut()
        .random_for_ids("tours", choosers.index(), 1)
        .map_err(|e| Error::new(e.to_string()))?;
    let ids = (0..sample_table.len())
        .map(|r| r as i64)
        .collect::<Vec<_>>();
    let chosen = choose_among_sampled(
        sample_table.index(),
        &simulation_utilities,
        &ids,
        &simulation_uniforms,
        SampledChoiceOptions {
            want_logsums: model.logsum_column.is_some(),
            ..Default::default()
        },
        p.skip_failed_choices()?,
    )
    .map_err(|e| Error::new(e.to_string()))?;
    record_failed_rows(
        p,
        "tour_od_choice.simulate",
        &chosen.failed,
        &Frame::from_table(choosers),
    )?;
    Ok(OdSegment {
        segment: segment.to_string(),
        chooser_ids: choosers.index().to_vec(),
        alternatives: alts,
        sample: original_sample,
        sample_utilities,
        sample_probabilities,
        sample_uniforms,
        mode_logsums,
        simulation_utilities,
        simulation_probabilities: chosen.probs,
        simulation_uniforms,
        choices: chosen
            .choices
            .iter()
            .map(|&r| keys[r as usize].clone())
            .collect(),
        logsums: chosen.logsums,
    })
}

/// Full registered-step behavior, including table annotation and home-zone
/// write-back. No output table is committed until all segments and household
/// reindexing succeed (tour_od_choice.py:109-136).
pub fn run(p: &mut Pipeline, file: &str) -> Result<OdResult> {
    let model = read_settings(p, file)?;
    let mut tours = p.dataframe("tours")?;
    let mut persons = p.dataframe("persons")?;
    let mut households = p.dataframe("households")?;
    let mut order = (0..tours.len()).collect::<Vec<_>>();
    order.sort_by_key(|&r| tours.index()[r]);
    tours = tours.take(&order);
    tours.positions_by_id()?;
    let selector = model.raw.req_str("SIZE_TERM_SELECTOR")?;
    let size_calculator = SizeTermCalculator::new(p, &selector)?;
    let segments = labels(
        tours.column(&model.raw.req_str("CHOOSER_SEGMENT_COLUMN_NAME")?)?,
        "OD segment",
    )?;
    let mut person_columns = Table::new("persons", persons.index_name(), persons.index().to_vec());
    for name in ["is_university", "demographic_segment"] {
        person_columns.set(name, persons.column(name)?.clone())?;
    }
    let mut result = OdResult::default();
    let mut choices = BTreeMap::new();
    for segment in &model.segments {
        let rows = (0..tours.len())
            .filter(|&r| segments[r].as_deref() == Some(segment.as_str()))
            .collect::<Vec<_>>();
        let mut choosers = merge_on_right_index(
            &tours.take(&rows),
            "person_id",
            &person_columns,
            ("_x", "_y"),
        )?;
        annotate_preprocessor(p, &mut choosers, model.location.preprocessor.as_ref(), &[])?;
        let sizes = size_calculator.dest_size_terms_df(segment)?;
        if choosers.is_empty() {
            continue;
        }
        let part = run_segment(p, &model, segment, &choosers, &sizes)?;
        for (r, (&id, key)) in part.chooser_ids.iter().zip(&part.choices).enumerate() {
            let (origin, destination) = key
                .split_once('_')
                .ok_or_else(|| Error::new("invalid OD key"))?;
            choices.insert(
                id,
                (
                    origin
                        .parse::<i64>()
                        .map_err(|e| Error::new(e.to_string()))?,
                    destination
                        .parse::<i64>()
                        .map_err(|e| Error::new(e.to_string()))?,
                    part.logsums.as_ref().map(|x| x[r]),
                ),
            );
        }
        result.segments.push(part);
    }
    if result.segments.is_empty() {
        bail!("tour OD: no chooser segments produced choices");
    }
    // Reuse the native pandas reindex operation. It preserves integer IDs,
    // missing-value promotion, float POE values and origin-attribute dtypes.
    let mut chosen = Table::new(
        "od_choices",
        tours.index_name(),
        choices.keys().copied().collect(),
    );
    chosen.set(
        &model.origin,
        Column::I64(choices.values().map(|x| x.0).collect()),
    )?;
    chosen.set(
        &model.destination,
        Column::I64(choices.values().map(|x| x.1).collect()),
    )?;
    chosen.set(
        "logsum",
        Column::F64(choices.values().map(|x| x.2.unwrap_or(f64::NAN)).collect()),
    )?;
    let tour_labels = tours.index().iter().copied().map(Some).collect::<Vec<_>>();
    tours.set(
        &model.origin,
        reindex(&chosen, &model.origin, &tour_labels)?,
    )?;
    tours.set(
        &model.destination,
        reindex(&chosen, &model.destination, &tour_labels)?,
    )?;
    if let Some(name) = &model.logsum_column {
        tours.set(name, reindex(&chosen, "logsum", &tour_labels)?)?;
    }
    let land = p.dataframe("land_use")?;
    let origins = id_labels(tours.column(&model.origin)?)?;
    tours.set("poe_id", reindex(&land, "poe_id", &origins)?)?;
    let tour_households = integers(&tours, "household_id")?;
    let mut homes = Table::new("tour_households", "household_id", tour_households);
    homes.positions_by_id().map_err(|e| {
        Error::new(format!(
            "cannot reindex on an axis with duplicate labels: {e}"
        ))
    })?;
    homes.set(&model.origin, tours.column(&model.origin)?.clone())?;
    let household_labels = households
        .index()
        .iter()
        .copied()
        .map(Some)
        .collect::<Vec<_>>();
    let household_origins = reindex(&homes, &model.origin, &household_labels)?;
    households.set(&model.origin, household_origins.clone())?;
    households.set("home_zone_id", household_origins)?;
    let person_households = id_labels(persons.column("household_id")?)?;
    let person_origins = reindex(&households, &model.origin, &person_households)?;
    persons.set(&model.origin, person_origins.clone())?;
    persons.set("home_zone_id", person_origins)?;
    p.add_table(tours)?;
    p.add_table(persons)?;
    p.add_table(households)?;
    let annotation = ["trips", "tours", "vehicles", "persons", "households"]
        .iter()
        .map(|t| Ok((*t, model.raw.preprocessor(&format!("annotate_{t}"))?)))
        .collect::<Result<Vec<_>>>()?;
    let annotation = annotation
        .iter()
        .map(|(name, pre)| (*name, pre.as_ref()))
        .collect::<Vec<_>>();
    annotate_tables(p, &annotation, &[])?;
    Ok(result)
}

fn reindex(table: &Table, name: &str, ids: &[Option<i64>]) -> Result<Column> {
    let series = tm_expr::value::Series::new(
        table.column(name)?.clone(),
        Some(Index::new(Some(table.index_name()), table.index().to_vec())),
    );
    tm_expr::reindex_values(&series, ids).map_err(|e| Error::new(e.to_string()))
}

fn id_labels(column: &Column) -> Result<Vec<Option<i64>>> {
    if column.dtype().is_integer() {
        return Ok(column
            .to_i64()
            .ok_or_else(|| Error::new("OD identifier exceeds int64"))?
            .into_iter()
            .map(Some)
            .collect());
    }
    Ok(column
        .to_f64()
        .ok_or_else(|| Error::new("OD identifier must be numeric"))?
        .into_iter()
        // The target index is integer. A fractional, infinite or out-of-range
        // label cannot match it. Never truncate it into a different household.
        .map(|x| {
            (x.fract() == 0.0 && (i64::MIN as f64..-(i64::MIN as f64)).contains(&x))
                .then_some(x as i64)
        })
        .collect())
}

pub fn tour_od_choice(p: &mut Pipeline) -> Result<()> {
    run(p, "tour_od_choice.yaml").map(|_| ())
}

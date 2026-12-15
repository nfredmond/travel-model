//! ActivitySim 1.6.0 parking location, pinned at 8ca6741c.
//! `abm/models/parking_location_choice.py:35-522`. No regional defaults.
//! ActivitySim, Copyright (c) Zephyr Foundation, BSD-3-Clause.
//! See licenses/ and THIRD-PARTY-NOTICES.md.

pub(crate) mod matrices;
mod simulate;
pub use simulate::{ParkingSimulation, parking_destination_simulate};

use crate::config::{CoefficientMatrix, ModelSettings};
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::location::frames::drop_unused_columns;
use crate::location::sample::spec_expressions;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{assign_columns, assign_in_place};
use std::collections::{BTreeMap, BTreeSet};
use tm_core::table::{Column, Table};
use tm_expr::{Frame, Value};

/// Choices preserve input order. Diagnostic simulations follow sorted segments
/// and sorted chooser IDs; alternatives preserve land-use order.
#[derive(Clone, Debug, Default)]
pub struct ParkingChoices {
    pub chooser_ids: Vec<i64>,
    pub choices: Vec<i64>,
    pub simulations: Vec<ParkingSimulation>,
}

fn chunk_size(p: &Pipeline, settings: &ModelSettings, n: usize) -> Result<usize> {
    let mode = p
        .config()
        .settings()
        .get("chunk_training_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("disabled");
    let chunk = match mode {
        "disabled" => 0.0,
        "explicit" => settings.opt_f64("explicit_chunk")?.unwrap_or(0.0),
        other => bail!(
            "parking_location: adaptive chunk mode {other:?} is not supported; use disabled or explicit"
        ),
    };
    if !chunk.is_finite() || chunk < 0.0 {
        bail!("parking_location: explicit_chunk must be finite and nonnegative");
    }
    Ok(if chunk == 0.0 {
        n.max(1)
    } else if chunk < 1.0 {
        (n as f64 * chunk).ceil().max(1.0) as usize
    } else {
        chunk.max(1.0) as usize
    })
}

/// Validate the actual upstream schema, including AUTO_MODES (required even
/// though the chooser itself does not use it). PREPROCESSOR is a legacy alias.
pub fn read_settings(p: &Pipeline, file: &str) -> Result<ModelSettings> {
    let mut raw = p.config().model_settings(file)?;
    const KEYS: &[&str] = &[
        "source_file_paths",
        "compute_settings",
        "sharrow_skip",
        "SPECIFICATION",
        "SPEC",
        "COEFFICIENTS",
        "CONSTANTS",
        "LOGIT_TYPE",
        "NESTS",
        "PREPROCESSOR",
        "preprocessor",
        "alts_preprocessor",
        "annotate_households",
        "annotate_persons",
        "annotate_tours",
        "annotate_trips",
        "annotate_vehicles",
        "ALT_DEST_COL_NAME",
        "TRIP_DEPARTURE_PERIOD",
        "PARKING_LOCATION_SAMPLE_TABLE_NAME",
        "TRIP_ORIGIN",
        "TRIP_DESTINATION",
        "CHOOSER_FILTER_COLUMN_NAME",
        "CHOOSER_SEGMENT_COLUMN_NAME",
        "DEST_CHOICE_SAMPLE_TABLE_NAME",
        "ALTERNATIVE_FILTER_COLUMN_NAME",
        "SEGMENTS",
        "AUTO_MODES",
        "explicit_chunk",
    ];
    for (key, _) in raw.values.iter() {
        if !KEYS.contains(&key.as_str().unwrap_or_default()) {
            bail!("{file}: unknown setting {key:?}");
        }
    }
    for key in [
        "CHOOSER_FILTER_COLUMN_NAME",
        "CHOOSER_SEGMENT_COLUMN_NAME",
        "ALTERNATIVE_FILTER_COLUMN_NAME",
    ] {
        raw.req_str(key)?;
    }
    if raw.get("AUTO_MODES").is_none_or(|v| v.is_null()) {
        bail!("{file}: AUTO_MODES is required");
    }
    raw.str_list("AUTO_MODES")?;
    raw.str_list("SEGMENTS")?;
    for key in [
        "ALT_DEST_COL_NAME",
        "TRIP_DEPARTURE_PERIOD",
        "TRIP_ORIGIN",
        "TRIP_DESTINATION",
    ] {
        if raw.get(key).is_some() {
            raw.req_str(key)?;
        }
    }
    for key in [
        "SPECIFICATION",
        "COEFFICIENTS",
        "PARKING_LOCATION_SAMPLE_TABLE_NAME",
        "DEST_CHOICE_SAMPLE_TABLE_NAME",
    ] {
        raw.opt_str(key)?;
    }
    raw.constants()?;
    raw.preprocessor("PREPROCESSOR")?;
    raw.preprocessor("alts_preprocessor")?;
    if let Some(compute) = raw.get("compute_settings").and_then(|v| v.as_map())
        && (compute.get("drop_unused_columns").and_then(|v| v.as_bool()) == Some(false)
            || compute
                .get("protect_columns")
                .and_then(|v| v.as_seq())
                .is_some_and(|v| !v.is_empty()))
    {
        bail!("{file}: nondefault column-pruning compute_settings are not supported");
    }
    if raw.get("SPEC").is_some_and(|v| !v.is_null()) {
        bail!("{file}: SPEC must be null; use SPECIFICATION");
    }
    if let Some(kind) = raw.opt_str("LOGIT_TYPE")?
        && !["MNL", "NL"].contains(&kind.as_str())
    {
        bail!("{file}: invalid LOGIT_TYPE {kind}");
    }
    if raw.get("preprocessor").is_none()
        && let Some(old) = raw.get("PREPROCESSOR").cloned()
    {
        raw.values
            .insert(crate::yaml::Value::Str("preprocessor".into()), old);
    }
    // Native Table has a single integer index, not pandas' two-level sample
    // index. Refuse export explicitly rather than silently omitting a table.
    if p.config()
        .settings()
        .get("want_dest_choice_sample_tables")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        && raw.opt_str("DEST_CHOICE_SAMPLE_TABLE_NAME")?.is_some()
    {
        bail!("{file}: parking sample-table export with a two-level index is not supported");
    }
    Ok(raw)
}

fn name(settings: &ModelSettings, key: &str, default: &str) -> Result<String> {
    Ok(settings.opt_str(key)?.unwrap_or_else(|| default.into()))
}

/// All eight wrappers in upstream :66-91, with each leg's actual orientation.
pub fn wrap_skims(settings: &ModelSettings) -> Result<Vec<(String, Value)>> {
    let o = name(settings, "TRIP_ORIGIN", "origin")?;
    let d = name(settings, "TRIP_DESTINATION", "destination")?;
    let a = name(settings, "ALT_DEST_COL_NAME", "parking_zone")?;
    let t = name(settings, "TRIP_DEPARTURE_PERIOD", "stop_period")?;
    Ok([
        ("odt_skims", &o, &d, Some(t.as_str())),
        ("dot_skims", &d, &o, Some(t.as_str())),
        ("opt_skims", &o, &a, Some(t.as_str())),
        ("pdt_skims", &a, &d, Some(t.as_str())),
        ("od_skims", &o, &d, None),
        ("do_skims", &d, &o, None),
        ("op_skims", &o, &a, None),
        ("pd_skims", &a, &d, None),
    ]
    .into_iter()
    .map(|(n, o, d, t)| (n.into(), skim_wrapper(o, d, t, None)))
    .collect())
}

fn spec_for_segment(
    p: &Pipeline,
    settings: &ModelSettings,
    segment: &str,
) -> Result<CoefficientMatrix> {
    let mut spec = p
        .config()
        .spec(&settings.req_str("SPECIFICATION")?)?
        .select_columns(&[segment])?;
    // Upstream :107 filters literal zeros BEFORE evaluating coefficient names.
    let keep: Vec<_> = spec
        .cells
        .iter()
        .enumerate()
        .filter_map(|(i, row)| {
            (!matches!(row[0], crate::pandas_csv::Cell::Int(0))
                && !matches!(row[0], crate::pandas_csv::Cell::Float(v) if v == 0.0))
            .then_some(i)
        })
        .collect();
    if keep.is_empty() {
        bail!("parking_location: segment {segment} has an empty specification");
    }
    spec.rows = keep.iter().map(|&i| spec.rows[i].clone()).collect();
    spec.cells = keep.iter().map(|&i| spec.cells[i].clone()).collect();
    let coefficient_file = settings.req_str("COEFFICIENTS")?;
    let frame = p.config().csv(&coefficient_file)?;
    // The shipped ARC coefficient file is header-only. Upstream
    // core/simulate.py:230-250 accepts that empty lookup; all its parameters
    // are numeric in the specification itself. Do not invent a coefficient.
    let coeffs = if frame.is_empty()
        && frame.column("coefficient_name").is_some()
        && frame.column("value").is_some()
    {
        crate::config::Coefficients::default()
    } else {
        p.config().coefficients(&coefficient_file)?
    };
    p.config().coefficient_matrix(&spec, &coeffs)
}

fn filtered(table: &Table, column: &str) -> Result<Table> {
    let Column::Bool(flags) = table.column(column)? else {
        bail!("{column}: parking filter must be bool");
    };
    Ok(table.take(
        &flags
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| v.then_some(i))
            .collect::<Vec<_>>(),
    ))
}

/// Native `run_parking_destination` (:274-361), after preprocessing. Does not
/// infer auto modes, destination eligibility, or walk accessibility. Those
/// remain the pack's filter columns and specification, exactly as upstream.
pub fn run_parking_destination(
    p: &mut Pipeline,
    trips: &Table,
    land: &Table,
    settings: &ModelSettings,
) -> Result<ParkingChoices> {
    trips.positions_by_id()?;
    land.positions_by_id()?;
    let mut selected = filtered(trips, &settings.req_str("CHOOSER_FILTER_COLUMN_NAME")?)?;
    let mut order: Vec<_> = (0..selected.len()).collect();
    order.sort_by_key(|&i| selected.index()[i]);
    selected = selected.take(&order);
    let alts = filtered(land, &settings.req_str("ALTERNATIVE_FILTER_COLUMN_NAME")?)?;
    let alt_name = name(settings, "ALT_DEST_COL_NAME", "parking_zone")?;
    let mut locals: Vec<_> = p
        .globals()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    locals.extend(mapping_names(&settings.constants()?));
    locals.extend(wrap_skims(settings)?);
    locals.push(("timeframe".into(), Value::str("trip")));
    locals.push(("PARKING".into(), Value::str(&alt_name)));
    let mut out = ParkingChoices {
        chooser_ids: trips.index().to_vec(),
        choices: vec![-1; trips.len()],
        simulations: Vec::new(),
    };
    let positions = trips.positions_by_id()?;
    for (segment, rows) in
        crate::mode::group_rows(&selected, &settings.req_str("CHOOSER_SEGMENT_COLUMN_NAME")?)?
    {
        if alts.is_empty() {
            bail!("parking_location: no alternatives for active choosers");
        }
        let choosers = selected.take(&rows);
        let spec = spec_for_segment(p, settings, &segment)?;
        let expressions = spec_expressions(&spec);
        let mut alternatives =
            drop_unused_columns(&Frame::from_table(&alts), &expressions, &locals, &[])?;
        alternatives.set(&alt_name, Column::I64(alts.index().to_vec()));
        // core/chunk.py:1338-1389, disabled takes precedence. Fractions round
        // upward; absolute sizes truncate in this chooser-and-alts path.
        for rows in
            (0..choosers.len())
                .collect::<Vec<_>>()
                .chunks(chunk_size(p, settings, choosers.len())?)
        {
            let choosers = choosers.take(rows);
            let nc = choosers.len();
            let na = alts.len();
            let tile: Vec<_> = (0..nc).flat_map(|_| 0..na).collect();
            let mut sample = alternatives.take(&tile);
            sample.index = tm_expr::value::Index::new(
                Some(trips.index_name()),
                choosers
                    .index()
                    .iter()
                    .flat_map(|&id| std::iter::repeat_n(id, na))
                    .collect(),
            );
            let frame = Frame::from_table(&choosers);
            let simulation = parking_destination_simulate(
                p,
                &frame,
                &sample,
                &spec,
                &alt_name,
                &locals,
                land.index(),
            )?;
            for (&id, &choice) in simulation.chooser_ids.iter().zip(&simulation.choices) {
                out.choices[positions[&id]] = choice;
            }
            out.simulations.push(simulation);
        }
    }
    Ok(out)
}

/// Run preprocessing, period conversion and parking choice, retaining the
/// intermediate diagnostics. The registered step writes only the final trips
/// choice and requested annotations, as upstream :484-522 does.
pub fn run(
    p: &mut Pipeline,
    trips_merged: &Table,
    land: &Table,
    settings: &ModelSettings,
) -> Result<ParkingChoices> {
    let mut settings = settings.clone();
    let mut trips = trips_merged.clone();
    let mut land = land.clone();
    let period = name(&settings, "TRIP_DEPARTURE_PERIOD", "stop_period")?;
    let values = trips
        .column(&period)?
        .to_f64()
        .ok_or_else(|| Error::new("parking departure period must be numeric"))?;
    let count = p
        .time_periods()
        .labels
        .iter()
        .collect::<BTreeSet<_>>()
        .len();
    if values.iter().any(|&v| v > count as f64) {
        if !trips.has("trip_period") {
            trips.set(
                "trip_period",
                crate::mode::period_column(p, trips.column(&period)?, &period)?,
            )?;
        }
        settings.values.insert(
            crate::yaml::Value::Str("TRIP_DEPARTURE_PERIOD".into()),
            crate::yaml::Value::Str("trip_period".into()),
        );
    }
    let mut locals: Vec<_> = mapping_names(&settings.constants()?).into_iter().collect();
    locals.push((
        "network_los".into(),
        Value::Host(std::rc::Rc::from("network_los")),
    ));
    for pre in settings.preprocessors("preprocessor")? {
        assign_columns(p, &mut trips, &pre, &locals)?;
    }
    for pre in settings.preprocessors("alts_preprocessor")? {
        assign_columns(p, &mut land, &pre, &locals)?;
    }
    run_parking_destination(p, &trips, &land, &settings)
}

pub fn parking_location(p: &mut Pipeline) -> Result<()> {
    let settings = read_settings(p, "parking_location_choice.yaml")?;
    let mut trips = p.dataframe("trips")?;
    let merged = if p.has_table("trips_merged") {
        p.dataframe("trips_merged")?
    } else {
        let tours = p.dataframe("tours")?;
        crate::steps::tables::simple_table_join(&trips, &tours, "tour_id")?
    };
    let land = p.dataframe("land_use")?;
    let result = run(p, &merged, &land, &settings)?;
    let by_id: BTreeMap<_, _> = result
        .chooser_ids
        .iter()
        .copied()
        .zip(result.choices)
        .collect();
    let alt_name = name(&settings, "ALT_DEST_COL_NAME", "parking_zone")?;
    let mut choice_frame = Frame::from_table(&merged);
    choice_frame.names.clear();
    choice_frame.columns.clear();
    choice_frame.set(
        &alt_name,
        Column::I64(merged.index().iter().map(|id| by_id[id]).collect()),
    );
    assign_in_place(&mut trips, &choice_frame)?;
    p.add_table(trips)?;
    let mut locals: Vec<_> = mapping_names(&settings.constants()?).into_iter().collect();
    locals.push((
        "network_los".into(),
        Value::Host(std::rc::Rc::from("network_los")),
    ));
    for name in ["trips", "tours", "vehicles", "persons", "households"] {
        if let Some(pre) = settings.preprocessor(&format!("annotate_{name}"))? {
            let mut table = p.dataframe(name)?;
            assign_columns(p, &mut table, &pre, &locals)?;
            p.add_table(table)?;
        }
    }
    Ok(())
}

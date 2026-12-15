//! ActivitySim 1.6.0 park-and-ride lot choice, pinned at 8ca6741c.
//! Sources: `abm/models/park_and_ride_lot_choice.py:86-416` and
//! `core/interaction_simulate.py:651-977`. Coefficients come from the caller's
//! model pack. This module supplies no regional specification or defaults.
//!
//! ActivitySim, Copyright (c) Zephyr Foundation. BSD-3-Clause; see licenses/ and THIRD-PARTY-NOTICES.md.

pub mod capacity;
pub mod iteration;

use std::collections::{BTreeMap, BTreeSet};

use tm_core::table::{Column, Table};
use tm_expr::{Frame, Value};

use crate::config::ModelSettings;
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::interaction_simulate::{InteractionSimulateCall, interaction_simulate};
use crate::location::frames::drop_unused_columns;
use crate::location::sample::spec_expressions;
use crate::los::SkimKey;
use crate::pipeline::Pipeline;
use crate::steps::expressions::assign_columns;

pub use capacity::{Capacity, CapacitySnapshot, ResampleStrategy};
pub use iteration::{IterationResult, iterate_with_mode_choice};

/// Result in original input order, including excluded and repeated chooser IDs.
/// Math arrays contain active choosers only, in chooser-major alternative order.
#[derive(Clone, Debug, Default)]
pub struct LotChoices {
    pub chooser_ids: Vec<i64>,
    pub choices: Vec<i64>,
    pub active_ids: Vec<i64>,
    pub alternative_ids: Vec<i64>,
    pub utilities: Vec<f64>,
    pub probabilities: Vec<f64>,
    pub uniforms: Vec<f64>,
    pub chunk_sizes: Vec<usize>,
}

/// Wrappers for home, destination and lot legs, matching
/// `abm/models/util/logsums.py:74-143`. They bind to the current evaluation frame.
pub fn setup_pnr_skims(origin: &str, destination: &str) -> Vec<(String, Value)> {
    let mut locals = crate::location::logsums::setup_skims(origin, destination);
    for (name, o, d, period) in [
        ("olt_skims", origin, "pnr_zone_id", Some("out_period")),
        ("ldt_skims", "pnr_zone_id", destination, Some("out_period")),
        ("dlt_skims", destination, "pnr_zone_id", Some("in_period")),
        ("lot_skims", "pnr_zone_id", origin, Some("in_period")),
        ("ol_skims", origin, "pnr_zone_id", None),
        ("ld_skims", "pnr_zone_id", destination, None),
    ] {
        locals.push((name.into(), skim_wrapper(o, d, period, None)));
    }
    locals.push(("pnr_lot_dest_col_name".into(), Value::str("pnr_zone_id")));
    locals
}

/// Reject extra keys and check required fields before simulation.
pub fn read_settings(p: &Pipeline, file: &str) -> Result<ModelSettings> {
    let raw = p.config().model_settings(file)?;
    const KEYS: &[&str] = &[
        "source_file_paths",
        "compute_settings",
        "sharrow_skip",
        "SPEC",
        "COEFFICIENTS",
        "CONSTANTS",
        "LOGIT_TYPE",
        "NESTS",
        "preprocessor",
        "alts_preprocessor",
        "annotate_households",
        "annotate_persons",
        "annotate_tours",
        "annotate_trips",
        "annotate_vehicles",
        "CHOOSER_FILTER_EXPR",
        "LANDUSE_PNR_SPACES_COLUMN",
        "TRANSIT_SKIMS_FOR_ELIGIBILITY",
        "LANDUSE_COL_FOR_PNR_ELIGIBLE_DEST",
        "explicit_chunk",
        "ITERATE_WITH_TOUR_MODE_CHOICE",
        "MAX_ITERATIONS",
        "ACCEPTED_TOLERANCE",
        "RESAMPLE_STRATEGY",
        "PARK_AND_RIDE_MODES",
        "TRACE_PNR_CAPACITIES_PER_ITERATION",
    ];
    for (key, _) in raw.values.iter() {
        if !KEYS.contains(&key.as_str().unwrap_or_default()) {
            bail!("{file}: unknown setting {key:?}");
        }
    }
    raw.req_str("LANDUSE_PNR_SPACES_COLUMN")?;
    raw.req_str("SPEC")?;
    if let Some(kind) = raw.opt_str("LOGIT_TYPE")?
        && !["MNL", "NL"].contains(&kind.as_str())
    {
        bail!("{file}: invalid LOGIT_TYPE {kind}");
    }
    ResampleStrategy::from_settings(&raw)?;
    Ok(raw)
}

fn numeric(table: &Table, name: &str) -> Result<Vec<f64>> {
    table
        .column(name)?
        .to_f64()
        .ok_or_else(|| Error::new(format!("{name} must be numeric")))
}

fn integer(table: &Table, name: &str) -> Result<Vec<i64>> {
    table
        .column(name)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{name} must be integer")))
}

fn eligible_rows(
    p: &Pipeline,
    choosers: &Table,
    land: &Table,
    alternatives: &Table,
    settings: &ModelSettings,
    destination: &str,
) -> Result<Vec<usize>> {
    // Upstream :158 computes a percentage before its empty-chooser guard.
    if choosers.is_empty() {
        bail!("park_and_ride_lot_choice: empty choosers (upstream division by zero)");
    }
    let destinations = integer(choosers, destination)?;
    let mut eligible = None;
    if let Some(column) = settings.opt_str("LANDUSE_COL_FOR_PNR_ELIGIBLE_DEST")? {
        let Column::Bool(flags) = land.column(&column)? else {
            bail!("{column}: destination eligibility must be bool");
        };
        eligible = Some(
            land.index()
                .iter()
                .zip(flags)
                .filter_map(|(&id, &b)| b.then_some(id))
                .collect::<BTreeSet<_>>(),
        );
    } else if settings
        .get("TRANSIT_SKIMS_FOR_ELIGIBILITY")
        .is_some_and(|v| !v.is_null())
    {
        let names = settings.str_list("TRANSIT_SKIMS_FOR_ELIGIBILITY")?;
        let skims = p
            .skims()
            .ok_or_else(|| Error::new("transit eligibility requires skims"))?;
        let mut available = BTreeSet::new();
        for name in names {
            let key = match name.split_once("__") {
                Some((base, period)) => SkimKey::period(base, period),
                None => SkimKey::plain(&name),
            };
            if !skims.contains(&key) {
                bail!("Skim '{name}' not found");
            }
            for &dest in &destinations {
                if available.contains(&dest) {
                    continue;
                }
                let values =
                    skims.lookup(alternatives.index(), &vec![dest; alternatives.len()], &key)?;
                if values.iter().any(|&v| v > 0.0) {
                    available.insert(dest);
                }
            }
        }
        eligible = Some(available);
    }
    Ok(destinations
        .iter()
        .enumerate()
        .filter_map(|(i, id)| {
            eligible
                .as_ref()
                .is_none_or(|s| s.contains(id))
                .then_some(i)
        })
        .collect())
}

/// Run the native upstream lot-choice kernel. The active pipeline RNG step
/// determines seeds; trace labels do not reseed streams. Optional capacity
/// flags enter the specification as `pnr_lot_full`, without removing lots.
/// Repeated indices use a temporary `pnr_lot_choice` RNG channel and are restored.
pub fn run_park_and_ride_lot_choice(
    p: &mut Pipeline,
    choosers: &Table,
    land: &Table,
    settings: &ModelSettings,
    origin: &str,
    destination: &str,
    capacity: Option<&Capacity>,
) -> Result<LotChoices> {
    let spec = p.config().spec(&settings.req_str("SPEC")?)?;
    let coefficients = p
        .config()
        .coefficients(&settings.req_str("COEFFICIENTS")?)?;
    let _spec = p.config().coefficient_matrix(&spec, &coefficients)?;
    let spaces = numeric(land, &settings.req_str("LANDUSE_PNR_SPACES_COLUMN")?)?;
    let rows: Vec<_> = spaces
        .iter()
        .enumerate()
        .filter_map(|(i, &s)| (s > 0.0).then_some(i))
        .collect();
    let mut alts = land.take(&rows);
    alts.set("pnr_zone_id", Column::I64(alts.index().to_vec()))?;
    let flags = alts
        .index()
        .iter()
        .map(|id| i64::from(capacity.is_some_and(|c| c.capacitated_zones.contains(id))))
        .collect::<Vec<_>>();
    alts.set("pnr_lot_full", Column::I64(flags.clone()))?;
    let empty = || LotChoices {
        chooser_ids: choosers.index().to_vec(),
        choices: vec![-1; choosers.len()],
        ..Default::default()
    };
    // Upstream's all-full shortcut is before duplicate-index handling and filtering.
    if capacity.is_some() && flags.iter().all(|&v| v == 1) {
        return Ok(empty());
    }
    let mut counts = BTreeMap::<i64, usize>::new();
    for &id in choosers.index() {
        *counts.entry(id).or_default() += 1;
    }
    let duplicated = counts.values().any(|&count| count > 1);
    let mut working = choosers.clone();
    if duplicated {
        let multiplier = counts.values().copied().max().unwrap_or(1).div_ceil(10) as i64 * 10;
        let mut seen = BTreeMap::<i64, i64>::new();
        let ids = choosers
            .index()
            .iter()
            .map(|id| {
                let n = seen.entry(*id).or_default();
                let value = id.checked_mul(multiplier).and_then(|v| v.checked_add(*n));
                *n += 1;
                value.ok_or_else(|| Error::new("duplicate chooser ID overflow"))
            })
            .collect::<Result<Vec<_>>>()?;
        working = Table::new(
            choosers.name(),
            &format!("{}_pnr_lot_choice", choosers.index_name()),
            ids,
        );
        working.set(
            choosers.index_name(),
            Column::I64(choosers.index().to_vec()),
        )?;
        for name in choosers.column_names() {
            working.set(name, choosers.column(name)?.clone())?;
        }
        p.add_channel("pnr_lot_choice", &working)?;
    }
    let result = run_active(p, &working, land, &mut alts, settings, origin, destination);
    // Clean up even on error, so a failed optional call cannot poison later RNG use.
    if duplicated {
        p.drop_channel("pnr_lot_choice");
    }
    let mut out = result?;
    out.chooser_ids = choosers.index().to_vec();
    Ok(out)
}

fn run_active(
    p: &mut Pipeline,
    choosers: &Table,
    land: &Table,
    alts: &mut Table,
    settings: &ModelSettings,
    origin: &str,
    destination: &str,
) -> Result<LotChoices> {
    let spec = p.config().spec(&settings.req_str("SPEC")?)?;
    let coefficients = p
        .config()
        .coefficients(&settings.req_str("COEFFICIENTS")?)?;
    let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
    let mut out = LotChoices {
        chooser_ids: choosers.index().to_vec(),
        choices: vec![-1; choosers.len()],
        ..Default::default()
    };
    let rows = eligible_rows(p, choosers, land, alts, settings, destination)?;
    if rows.is_empty() {
        return Ok(out);
    }
    let mut selected = choosers.take(&rows);
    if !selected.has("in_period") {
        for (source, target) in [("start", "out_period"), ("end", "in_period")] {
            let codes = p.time_periods().label_codes(&numeric(&selected, source)?);
            selected.set(
                target,
                Column::Cat {
                    codes,
                    categories: p
                        .time_periods()
                        .categories()
                        .iter()
                        .map(|s| s.to_string())
                        .collect(),
                    ordered: true,
                },
            )?;
        }
    }
    let mut locals: Vec<_> = mapping_names(&settings.constants()?).into_iter().collect();
    locals.extend(setup_pnr_skims(origin, destination));
    for mut pre in settings.preprocessors("preprocessor")? {
        // upstream :270-284 removes absent optional tables for logsum calls.
        pre.tables.retain(|name| p.has_table(name));
        assign_columns(p, &mut selected, &pre, &locals)?;
    }
    if let Some(query) = settings
        .opt_str("CHOOSER_FILTER_EXPR")?
        .filter(|q| !q.is_empty())
    {
        let frame = Frame::from_table(&selected);
        let mut host = p.host();
        let mut interp = tm_expr::eval::Interp::new(&mut host);
        let mask = tm_expr::numexpr::eval_query(&mut interp, &frame, &query)
            .map_err(|e| Error::new(e.to_string()))?;
        selected = selected.take(
            &mask
                .iter()
                .enumerate()
                .filter_map(|(i, &keep)| keep.then_some(i))
                .collect::<Vec<_>>(),
        );
    }
    if selected.is_empty() {
        return Ok(out);
    }
    for pre in settings.preprocessors("alts_preprocessor")? {
        assign_columns(p, alts, &pre, &locals)?;
    }
    if alts.is_empty() {
        bail!("park_and_ride_lot_choice: no alternatives (upstream interaction_simulate fails)");
    }
    let positions = choosers.positions_by_id()?;
    out.alternative_ids = alts.index().to_vec();
    let exprs = spec_expressions(&spec);
    let alt_frame = drop_unused_columns(&Frame::from_table(alts), &exprs, &locals, &[])?;
    // core/chunk.py:1219-1246: the global chunkless mode takes precedence
    // over explicit_chunk. In explicit mode fractions and counts round up.
    let training = p
        .config()
        .settings()
        .get("chunk_training_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("disabled");
    let chunk = match training {
        "disabled" => 0.0,
        "explicit" => settings.opt_f64("explicit_chunk")?.unwrap_or(0.0),
        other => bail!(
            "park_and_ride_lot_choice: adaptive chunk mode {other:?} is not supported; use disabled or explicit"
        ),
    };
    if !chunk.is_finite() || chunk < 0.0 {
        bail!("explicit_chunk must be finite and nonnegative");
    }
    let chunk_size = if chunk == 0.0 {
        selected.len()
    } else if chunk < 1.0 {
        ((selected.len() as f64 * chunk).ceil() as usize).max(1)
    } else {
        (chunk.ceil() as usize).max(1)
    };
    for rows in (0..selected.len()).collect::<Vec<_>>().chunks(chunk_size) {
        let table = selected.take(rows);
        out.chunk_sizes.push(table.len());
        let frame = Frame::from_table(&table);
        let result = interaction_simulate(
            p,
            &InteractionSimulateCall {
                choosers: &frame,
                alternatives: &alt_frame,
                spec: &spec,
                uses_skims: true,
                locals: &locals,
                sample_size: None,
                trace_label: "park_and_ride_lot_choice",
            },
        )?;
        for (&id, &choice) in table.index().iter().zip(&result.choices) {
            out.choices[positions[&id]] = choice;
        }
        out.active_ids.extend_from_slice(table.index());
        out.utilities.extend(result.utilities);
        out.probabilities.extend(result.probs);
        out.uniforms.extend(result.rands);
    }
    Ok(out)
}

/// Registered upstream step. Iteration is a tour-mode-choice responsibility;
/// see [`iterate_with_mode_choice`]. Writes `tours.pnr_zone_id` as int64.
pub fn park_and_ride_lot_choice(p: &mut Pipeline) -> Result<()> {
    let settings = read_settings(p, "park_and_ride_lot_choice.yaml")?;
    let mut tours = p.dataframe("tours")?;
    let merged = if p.has_table("tours_merged") {
        p.dataframe("tours_merged")?
    } else {
        let persons = crate::steps::tables::persons_merged(p)?;
        crate::tours::table::merge_on_right_index(&tours, "person_id", &persons, ("", "_r"))?
    };
    let land = p.dataframe("land_use")?;
    let result = run_park_and_ride_lot_choice(
        p,
        &merged,
        &land,
        &settings,
        "home_zone_id",
        "destination",
        None,
    )?;
    let by_id: BTreeMap<_, _> = result
        .chooser_ids
        .iter()
        .copied()
        .zip(result.choices)
        .collect();
    tours.set(
        "pnr_zone_id",
        Column::I64(
            tours
                .index()
                .iter()
                .map(|id| by_id.get(id).copied().unwrap_or(-1))
                .collect(),
        ),
    )?;
    p.add_table(tours)
}

//! ActivitySim 1.6.0 probabilistic tour scheduling, pinned 8ca6741c.
//! ActivitySim, Copyright (c) Zephyr Foundation. BSD-3-Clause; see licenses/.
use crate::error::{Error, Result, bail};
use crate::pandas_csv::{CsvColumn, CsvFrame};
use crate::pipeline::Pipeline;
use crate::trips::probabilistic_scheduling::frame_row_sums;
use std::collections::HashMap;
use tm_choice::{
    MatrixRef,
    logit::{bad_prob_rows, draw_and_make_choices},
};
use tm_core::table::{Column, Table};

/// Diagnostics in chooser order, including the residual fail alternative.
#[derive(Clone, Debug)]
pub struct TourSchedulingBatch {
    pub ids: Vec<i64>,
    pub probabilities: Vec<f64>,
    pub uniforms: Vec<f64>,
    pub choices: Vec<i32>,
}

fn numeric(column: &CsvColumn, row: usize) -> Result<f64> {
    match column {
        CsvColumn::Int(v) => Ok(v[row] as f64),
        CsvColumn::Float(v) => Ok(v[row]),
        CsvColumn::Bool(v) => Ok(f64::from(v[row])),
        _ => bail!("tour scheduling probabilities must be numeric"),
    }
}

fn join_column(a: &Column) -> Result<CsvColumn> {
    if matches!(a, Column::Str(_) | Column::Cat { .. }) {
        return Ok(CsvColumn::Str(crate::tours::table::labels(
            a,
            "tour scheduling join",
        )?));
    }
    if let Some(ints) = a.to_i64() {
        return Ok(CsvColumn::Int(ints));
    }
    Ok(CsvColumn::Float(a.to_f64().ok_or_else(|| {
        Error::new("invalid scheduling join column")
    })?))
}

// The merge matches missing keys and treats the two signs of zero as equal.
// Preserve wide integer identifiers when both columns are integer typed.
#[derive(PartialEq, Eq, Hash)]
enum JoinKey<'a> {
    Text(&'a str),
    Integer(i64),
    Number(u64),
    Missing,
}

fn key<'a>(a: &'a CsvColumn, row: usize, other: &CsvColumn) -> JoinKey<'a> {
    let n = match a {
        CsvColumn::Str(v) => return v[row].as_deref().map_or(JoinKey::Missing, JoinKey::Text),
        CsvColumn::Int(v) if matches!(other, CsvColumn::Int(_)) => {
            return JoinKey::Integer(v[row]);
        }
        CsvColumn::Int(v) => v[row] as f64,
        CsvColumn::Float(v) => v[row],
        CsvColumn::Bool(v) => f64::from(v[row]),
    };
    if n.is_nan() {
        JoinKey::Missing
    } else {
        JoinKey::Number(if n == 0.0 { 0 } else { n.to_bits() })
    }
}

/// `tour_scheduling_probabilistic.py:16-70` calls departure scheduling with
/// clipping disabled. `probabilistic_scheduling.py:117-127,196,309-311` keeps
/// the supplied probabilities and adds residual fail, without normalization.
pub fn run_tour_scheduling_probabilistic(
    p: &mut Pipeline,
    tours: &Table,
    spec: &CsvFrame,
    join_cols: &[String],
    depart_alt_base: i64,
) -> Result<(TourSchedulingBatch, Vec<Option<usize>>)> {
    if tours.is_empty() {
        bail!("tour_scheduling_probabilistic: empty choices have no string labels");
    }
    if join_cols.is_empty() {
        bail!("tour_scheduling_probabilistic: empty merge join columns");
    }
    let prob_cols = spec
        .names
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (!join_cols.contains(c)).then_some(i))
        .collect::<Vec<_>>();
    let mut joins = Vec::new();
    for c in join_cols {
        joins.push((
            join_column(tours.column(c)?)?,
            spec.column(c)
                .ok_or_else(|| Error::new(format!("probabilities missing join column {c}")))?,
        ));
    }
    // Index the usually much smaller probability table once. Iterate choosers
    // and same-key rows in source order so the RNG sees pandas' merge order.
    let mut rows = HashMap::<Vec<JoinKey<'_>>, Vec<usize>>::with_capacity(spec.len());
    for j in 0..spec.len() {
        let row = joins
            .iter()
            .map(|(left, right)| key(right, j, left))
            .collect();
        rows.entry(row).or_default().push(j);
    }
    let mut probabilities = Vec::new();
    let mut ids = Vec::with_capacity(tours.len());
    let mut lookup = Vec::with_capacity(joins.len());
    for i in 0..tours.len() {
        lookup.clear();
        lookup.extend(joins.iter().map(|(left, right)| key(left, i, right)));
        let Some(matches) = rows.get(&lookup) else {
            ids.push(tours.index()[i]);
            probabilities.extend(std::iter::repeat_n(f64::NAN, prob_cols.len()));
            continue;
        };
        for &j in matches {
            ids.push(tours.index()[i]);
            for &c in &prob_cols {
                probabilities.push(numeric(&spec.columns[c], j)?);
            }
        }
    }
    let sums = frame_row_sums(&probabilities, ids.len(), prob_cols.len());
    let mut with_fail = Vec::new();
    for i in 0..ids.len() {
        with_fail.extend_from_slice(&probabilities[i * prob_cols.len()..(i + 1) * prob_cols.len()]);
        with_fail.push(1.0 - sums[i].clamp(0.0, 1.0));
    }
    let channel = p.channel_for_index(tours.index_name())?.to_string();
    let skip = p.skip_failed_choices()?;
    let matrix = MatrixRef::new(&with_fail, ids.len(), prob_cols.len() + 1)
        .map_err(|e| Error::new(e.to_string()))?;
    if skip {
        let bad = bad_prob_rows(matrix);
        if bad.iter().any(|b| *b) {
            let households = tours
                .column("household_id")?
                .to_i64()
                .ok_or_else(|| Error::new("household_id must be integer"))?;
            let positions = tours.positions_by_id()?;
            let skipped = ids
                .iter()
                .zip(&bad)
                .filter_map(|(id, bad)| bad.then_some(households[positions[id]]))
                .collect::<Vec<_>>();
            p.record_skipped_households(
                "tour_scheduling_probabilistic.make_choices.bad_probs",
                &skipped,
            );
        }
    }
    let (choices, uniforms) =
        draw_and_make_choices(p.rng_mut(), &channel, &ids, matrix, false, skip)
            .map_err(|e| Error::new(e.to_string()))?;
    // A duplicate lookup key expands pandas' merge. Random.random_for_df
    // rejects duplicate labels before drawing (core/random.py:196), as the
    // reused random_for_ids kernel does here.
    if ids != tours.index() {
        bail!("tour_scheduling_probabilistic: duplicate chooser labels after probability merge");
    }
    let window = if tours.has("earliest") && tours.has("latest") {
        let values = |name: &str| {
            tours
                .column(name)?
                .to_f64()
                .ok_or_else(|| Error::new(format!("{name} must be numeric")))
        };
        Some((values("earliest")?, values("latest")?))
    } else {
        None
    };
    let mut selected = Vec::with_capacity(ids.len());
    for (i, &choice) in choices.choices.iter().enumerate() {
        if choice == prob_cols.len() as i32 {
            selected.push(None);
            continue;
        }
        let position = i64::from(choice)
            .checked_add(depart_alt_base)
            .ok_or_else(|| {
                Error::new("tour_scheduling_probabilistic: alternative index overflow")
            })?;
        if let Some((lo, hi)) = &window
            && !((position as f64) >= lo[i] && (position as f64) <= hi[i])
        {
            bail!("tour_scheduling_probabilistic: alternative index outside earliest/latest");
        }
        if position < 0 || position >= prob_cols.len() as i64 {
            bail!(
                "tour_scheduling_probabilistic: alternative index {position} not in probability columns"
            );
        }
        selected.push(Some(prob_cols[position as usize]));
    }
    Ok((
        TourSchedulingBatch {
            ids,
            probabilities: with_fail,
            uniforms,
            choices: choices.choices,
        },
        selected,
    ))
}

/// Execute the workflow and return its choice diagnostics.
/// `tour_scheduling_probabilistic.py:88-185`.
pub fn run(p: &mut Pipeline) -> Result<TourSchedulingBatch> {
    if p.config()
        .dirs()
        .find("tour_scheduling_probabilistic.yaml")
        .is_none()
    {
        bail!("tour_scheduling_probabilistic.yaml is required");
    }
    let raw = p
        .config()
        .model_settings("tour_scheduling_probabilistic.yaml")?;
    for key in ["depart_alt_base", "PROBS_SPEC"] {
        if raw.get(key).is_some_and(|v| v.is_null()) {
            bail!("tour_scheduling_probabilistic: {key} cannot be null");
        }
    }
    // Defaults are the pinned settings model (:78-84), not local fallbacks.
    let base = raw.opt_i64("depart_alt_base")?.unwrap_or(0);
    let file = raw
        .opt_str("PROBS_SPEC")?
        .unwrap_or_else(|| "tour_scheduling_probs.csv".into());
    if raw.get("PROBS_JOIN_COLS").is_none_or(|v| v.is_null()) {
        bail!("tour_scheduling_probabilistic: PROBS_JOIN_COLS is null upstream");
    }
    let join = raw.str_list("PROBS_JOIN_COLS")?;
    let spec = p.config().csv(&file)?;
    let mut tours = p.dataframe("tours")?;
    let (batch, selected) = run_tour_scheduling_probabilistic(p, &tours, &spec, &join, base)?;
    let mut start = Vec::new();
    let mut end = Vec::new();
    for column in selected {
        let Some(column) = column else {
            bail!("tour_scheduling_probabilistic: failed choice leaves null start/end");
        };
        let mut parts = spec.names[column].split('_');
        let parse = |s: Option<&str>| -> Result<i64> {
            s.ok_or_else(|| Error::new("scheduling column has no return time"))?
                .trim()
                .parse()
                .map_err(|_| Error::new("scheduling column time is not an integer"))
        };
        start.push(parse(parts.next())?);
        end.push(parse(parts.next())?);
    }
    // The pinned model subtracts int64 Series, including their overflow behavior.
    let duration = start
        .iter()
        .zip(&end)
        .map(|(s, e)| e.wrapping_sub(*s))
        .collect();
    tours.set("start", Column::I64(start))?;
    tours.set("end", Column::I64(end))?;
    tours.set("duration", Column::I64(duration))?;
    p.add_table(tours)?;
    // The pinned settings type declares no annotate_* fields. Pydantic drops
    // extras, so expressions.annotate_tables has no work (:179-185).
    Ok(batch)
}

pub fn tour_scheduling_probabilistic(p: &mut Pipeline) -> Result<()> {
    run(p).map(|_| ())
}

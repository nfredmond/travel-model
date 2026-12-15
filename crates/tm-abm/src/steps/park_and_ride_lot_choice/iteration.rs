//! Iteration control from `abm/models/tour_mode_choice.py:299-414`.
//! The caller supplies a native mode-choice callback. This API does not
//! change existing mode-choice or logsum defaults.

use std::collections::BTreeMap;

use tm_core::table::{Column, Table};

use super::{Capacity, run_park_and_ride_lot_choice};
use crate::config::ModelSettings;
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;

#[derive(Clone, Debug)]
pub struct IterationResult {
    /// Mode callback results, updated by chooser ID, retaining their first order.
    pub choices: Table,
    pub passes: usize,
    /// No occupancy update occurs after the final mode pass in upstream.
    pub capacity: Option<Capacity>,
    pub resampled_ids: Vec<Vec<i64>>,
}

/// Alternate a caller's mode model with lot resimulation for selected tours.
/// Callback returns tour_mode and any desired result columns (e.g. logsums).
/// It must cover exactly its chooser IDs and keep a consistent column schema.
/// The API writes the lot used by that pass alongside mode results, as upstream
/// :372-380 requires. An enabled MAX_ITERATIONS=1 still initializes capacity
/// upstream (:309-322), but does not tally occupancy or resample.
pub fn iterate_with_mode_choice<F>(
    p: &mut Pipeline,
    choosers: &Table,
    land: &Table,
    households: &Table,
    settings: &ModelSettings,
    mut mode_choice: F,
) -> Result<IterationResult>
where
    F: FnMut(&mut Pipeline, &mut Table, usize) -> Result<Table>,
{
    let enabled = settings
        .opt_bool("ITERATE_WITH_TOUR_MODE_CHOICE")?
        .unwrap_or(false);
    let max_iterations = settings.opt_i64("MAX_ITERATIONS")?.unwrap_or(5);
    let passes = if enabled && max_iterations > 0 {
        max_iterations as usize
    } else {
        1
    };
    let capacity = if enabled && max_iterations > 0 {
        Some(Capacity::new(land, households, settings)?)
    } else {
        None
    };
    // Preserve this helper's existing result contract: capacity snapshots are
    // returned only for loops that can tally or resample. Initialization above
    // still validates the single-pass inputs, as upstream requires.
    let mut capacity = capacity.filter(|_| passes > 1);
    let mut selected = choosers.clone();
    let mut final_choices: Option<Table> = None;
    let mut resampled_ids = Vec::new();
    for iteration in 0..passes {
        let mut current = mode_choice(p, &mut selected, iteration)?;
        let by_id = selected.positions_by_id()?;
        let cp = current.positions_by_id()?;
        if cp.len() != by_id.len() || cp.keys().any(|id| !by_id.contains_key(id)) {
            bail!("park-and-ride mode callback must cover exactly the current choosers");
        }
        let order = current
            .index()
            .iter()
            .map(|id| by_id[id])
            .collect::<Vec<_>>();
        let aligned = selected.take(&order);
        current.set("pnr_zone_id", aligned.column("pnr_zone_id")?.clone())?;
        if let Some(finals) = &mut final_choices {
            if finals.column_names() != current.column_names() {
                bail!("mode callback changed its result schema");
            }
            let lookup = finals.positions_by_id()?;
            for name in current.column_names() {
                // Reorder the updated and retained rows together through Table.take.
                let a = finals.column(name)?;
                let b = current.column(name)?;
                let updates: BTreeMap<_, _> = current
                    .index()
                    .iter()
                    .enumerate()
                    .map(|(i, id)| (lookup[id], i))
                    .collect();
                let col = merge_column(a, b, &updates)?;
                finals.set(name, col)?;
            }
        } else {
            final_choices = Some(current.clone());
        }
        if iteration + 1 < passes {
            let cap = capacity.as_mut().expect("more than one pass");
            current.set("start", aligned.column("start")?.clone())?;
            cap.set_choices(&current)?;
            selected = cap.select_new_choosers(p, &selected)?;
            resampled_ids.push(selected.index().to_vec());
            if selected.is_empty() {
                return Ok(IterationResult {
                    choices: final_choices.expect("first pass complete"),
                    passes: iteration + 1,
                    capacity,
                    resampled_ids,
                });
            }
            let lots = run_park_and_ride_lot_choice(
                p,
                &selected,
                land,
                settings,
                "home_zone_id",
                "destination",
                Some(cap),
            )?;
            selected.set("pnr_zone_id", Column::I64(lots.choices))?;
            if selected.has("out_period") {
                selected.drop("out_period")?;
            }
            if selected.has("in_period") {
                selected.drop("in_period")?;
            }
        }
    }
    Ok(IterationResult {
        choices: final_choices.ok_or_else(|| Error::new("no mode choices"))?,
        passes,
        capacity,
        resampled_ids,
    })
}

fn merge_column(a: &Column, b: &Column, updates: &BTreeMap<usize, usize>) -> Result<Column> {
    macro_rules! merge {
        ($x:expr, $y:expr, $variant:ident) => {{
            let mut x = $x.clone();
            for (&to, &from) in updates {
                x[to] = $y[from].clone();
            }
            Column::$variant(x)
        }};
    }
    Ok(match (a, b) {
        (Column::Str(x), Column::Str(y)) => merge!(x, y, Str),
        (Column::I64(x), Column::I64(y)) => merge!(x, y, I64),
        (Column::I32(x), Column::I32(y)) => merge!(x, y, I32),
        (Column::F64(x), Column::F64(y)) => merge!(x, y, F64),
        (Column::F32(x), Column::F32(y)) => merge!(x, y, F32),
        (Column::Bool(x), Column::Bool(y)) => merge!(x, y, Bool),
        (
            Column::Cat {
                codes: x,
                categories: xc,
                ordered: xo,
            },
            Column::Cat {
                codes: y,
                categories: yc,
                ordered: yo,
            },
        ) if xc == yc && xo == yo => {
            let mut codes = x.clone();
            for (&to, &from) in updates {
                codes[to] = y[from];
            }
            Column::Cat {
                codes,
                categories: xc.clone(),
                ordered: *xo,
            }
        }
        _ => bail!(
            "mode iteration cannot update differing or unsupported result dtypes: {} and {}",
            a.dtype(),
            b.dtype()
        ),
    })
}

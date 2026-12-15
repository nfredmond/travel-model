//! `atwork_subtour_mode_choice` (`abm/models/atwork_subtour_mode_choice.py`).

use tm_core::table::Column;
use tm_expr::Value;

use crate::error::{Result, bail};
use crate::location::logsums::setup_skims;
use crate::mode::{constants_locals, run_tour_mode_choice_simulate};
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_tables, assign_in_place};
use crate::steps::tables::persons_merged;
use crate::steps::tour_mode_choice::{MODE_COLUMN, annotate_settings, read_tour_mode_settings};
use crate::tours::table::{labels, merge_on_right_index};

/// `atwork_subtour_mode_choice` (`atwork_subtour_mode_choice.py:20-154`),
/// without estimation. Optional lot choice uses the workplace as its origin.
///
/// At-work subtours (`tour_category == "atwork"`, `:45`), merged with their
/// persons (`:52-58`, `how="left"` with pandas' default suffixes `_x` and
/// `_y`), choose a mode with the tour mode choice model's `atwork`
/// segment ([`run_tour_mode_choice_simulate`], `:106-119`), the skims keyed
/// on `workplace_zone_id` and `destination` (`setup_skims`, `:88-96`). The
/// choices (`tour_mode`, `mode_choice_logsum`) go into the tours table with
/// one `assign_in_place` (`:135-138`); the existing `tour_mode` categories
/// absorb the model's `[""] + alternatives` sorted
/// (`core/util.py:349-361`). The settings' `annotate_*` specs run with the
/// constants and skims (`:148-154`). No subtours means no change (`:47-50`).
pub fn atwork_subtour_mode_choice(p: &mut Pipeline) -> Result<()> {
    let trace_label = "atwork_subtour_mode_choice";
    let file = "tour_mode_choice.yaml";
    let settings = read_tour_mode_settings(p, file)?;
    let logsum_column = settings.mode_choice_logsum_column_name.clone();

    let mut tours = p.dataframe("tours")?;
    // atwork_subtour_mode_choice.py:45-50
    let category = labels(tours.column("tour_category")?, "tour_category")?;
    let rows: Vec<usize> = (0..tours.len())
        .filter(|&i| category[i].as_deref() == Some("atwork"))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let subtours = tours.take(&rows);
    // atwork_subtour_mode_choice.py:52-58
    let pm = persons_merged(p)?;
    let mut merged = merge_on_right_index(&subtours, "person_id", &pm, ("_x", "_y"))?;
    if merged.len() != subtours.len() {
        bail!(
            "{trace_label}: {} subtours have no person in persons_merged (pandas would fill NaN)",
            subtours.len() - merged.len()
        );
    }
    let run_pnr = p
        .config()
        .model_settings(file)?
        .opt_bool("run_atwork_pnr_lot_choice")?
        .unwrap_or(false);
    // atwork_subtour_mode_choice.py:69-85: lot choice uses the workplace,
    // not home. Inherited missing lot IDs become -1 without enabling wrappers.
    if run_pnr {
        use crate::steps::park_and_ride_lot_choice::{read_settings, run_park_and_ride_lot_choice};
        let lot_settings = read_settings(p, "park_and_ride_lot_choice.yaml")?;
        let land = p.dataframe("land_use")?;
        let lots = run_park_and_ride_lot_choice(
            p,
            &merged,
            &land,
            &lot_settings,
            "workplace_zone_id",
            "destination",
            None,
        )?;
        merged.set("pnr_zone_id", Column::I64(lots.choices))?;
    } else if merged.has("pnr_zone_id") {
        let filled = match merged.column("pnr_zone_id")? {
            Column::F64(v) => Column::F64(
                v.iter()
                    .map(|&v| if v.is_nan() { -1.0 } else { v })
                    .collect(),
            ),
            Column::F32(v) => Column::F32(
                v.iter()
                    .map(|&v| if v.is_nan() { -1.0 } else { v })
                    .collect(),
            ),
            column @ (Column::I64(_) | Column::I32(_)) => column.clone(),
            _ => bail!("{trace_label}: inherited pnr_zone_id must be numeric"),
        };
        merged.set("pnr_zone_id", filled)?;
    }
    // atwork_subtour_mode_choice.py:66-67
    let constants: Vec<(String, Value)> = constants_locals(&settings);
    // atwork_subtour_mode_choice.py:88-96
    let skims = if run_pnr {
        crate::steps::park_and_ride_lot_choice::setup_pnr_skims("workplace_zone_id", "destination")
    } else {
        setup_skims("workplace_zone_id", "destination")
    };

    // atwork_subtour_mode_choice.py:106-119
    let choices = run_tour_mode_choice_simulate(
        p,
        &mut merged,
        "atwork",
        file,
        &settings,
        &constants,
        &skims,
        logsum_column.is_some(),
        trace_label,
    )?;

    // atwork_subtour_mode_choice.py:135-138
    let mut frame = choices.frame(tours.index_name(), MODE_COLUMN, logsum_column.as_deref());
    // atwork_subtour_mode_choice.py:120-121: write the lot used in this
    // mode calculation back alongside its mode and logsum.
    if merged.has("pnr_zone_id") {
        frame.set("pnr_zone_id", merged.column("pnr_zone_id")?.clone());
    }
    assign_in_place(&mut tours, &frame)?;
    p.add_table(tours)?;

    // atwork_subtour_mode_choice.py:148-154
    let mut locals = constants;
    locals.extend(skims);
    annotate_tables(p, &annotate_settings(&settings), &locals)
}

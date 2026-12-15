//! `tour_mode_choice_simulate` (`abm/models/tour_mode_choice.py`).

use tm_core::table::{Column, Table};
use tm_expr::Value;

use crate::config::{Preprocessor, TourModeSettings};
use crate::error::{Result, bail};
use crate::location::logsums::setup_skims;
use crate::mode::{ModeChoices, constants_locals, group_rows, run_tour_mode_choice_simulate};
use crate::pipeline::{Pipeline, table_from_frame};
use crate::steps::expressions::{annotate_tables, assign_in_place};
use crate::steps::tables::persons_merged;
use crate::tours::table::{labels, merge_on_right_index};

/// The tour mode column (`tour_mode_choice.py:230`).
pub const MODE_COLUMN: &str = "tour_mode";

/// The tour mode choice settings, with the parts this port does not carry
/// out refused up front.
pub(crate) fn read_tour_mode_settings(p: &Pipeline, file: &str) -> Result<TourModeSettings> {
    let raw = p.config().model_settings(file)?;
    let settings = TourModeSettings::from_settings(&raw)?;
    // tour_mode_choice.py:288-295
    if settings.compute_trip_mode_choice_logsums {
        bail!("{file}: COMPUTE_TRIP_MODE_CHOICE_LOGSUMS is not supported");
    }
    Ok(settings)
}

/// The `annotate_*` settings of a logit model, for [`annotate_tables`].
pub(crate) fn annotate_settings(
    settings: &TourModeSettings,
) -> Vec<(&'static str, Option<&Preprocessor>)> {
    let l = &settings.logit;
    vec![
        ("trips", l.annotate_trips.as_ref()),
        ("tours", l.annotate_tours.as_ref()),
        ("persons", l.annotate_persons.as_ref()),
        ("households", l.annotate_households.as_ref()),
    ]
}

/// `tour_purpose`: `tour_type`, except `univ` for a school tour of a
/// university student (`tour_mode_choice.py:278-285`). `Series.where` with
/// a scalar that is one of the categories keeps the categorical dtype.
fn tour_purpose_column(merged: &Table) -> Result<Column> {
    let tour_type = merged.column("tour_type")?;
    let Column::Cat {
        codes, categories, ..
    } = tour_type
    else {
        bail!("tours.tour_type is {}, not categorical", tour_type.dtype());
    };
    let is_university: Vec<bool> = if merged.has("is_university") {
        // .astype(bool)
        let v = merged
            .column("is_university")?
            .to_f64()
            .ok_or_else(|| crate::Error::new("is_university is not numeric"))?;
        v.iter().map(|&x| x != 0.0).collect()
    } else {
        vec![false; merged.len()]
    };
    let univ = categories.iter().position(|c| c == "univ");
    let school = categories.iter().position(|c| c == "school");
    let mut out = codes.clone();
    for (i, c) in out.iter_mut().enumerate() {
        let not_university = school.is_none_or(|s| *c != s as i32) || !is_university[i];
        if !not_university {
            let Some(u) = univ else {
                bail!("'univ' is not a tour_type category; pandas would make tour_purpose object");
            };
            *c = u as i32;
        }
    }
    Ok(Column::Cat {
        codes: out,
        categories: categories.clone(),
        ordered: false,
    })
}

/// `tour_mode_choice_simulate` (`tour_mode_choice.py:210-476`) without
/// estimation or trip mode choice logsums. Existing PNR lot choices enable
/// the upstream optional capacity iteration.
///
/// Every tour (none may be an at-work subtour yet, `:234`) is merged with
/// its person (`:240-247`, suffix `_r` on the person side), gets a
/// `tour_purpose` (`:278-285`), and chooses a mode segment by segment in
/// sorted purpose order (`groupby(..., observed=True)`, `:331-358`) with
/// [`run_tour_mode_choice_simulate`], the skims keyed on `home_zone_id`
/// and `destination` (`setup_skims`, `:254-260`). The concatenated choices
/// (`tour_mode` and `mode_choice_logsum`) go into the tours table with
/// `assign_in_place` twice, because `primary_tours` and `tours` are the
/// same frame (`:233`, `:433-447`): the first call adds `tour_mode` with
/// categories `[""] + alternatives`, the second merges those categories
/// with themselves sorted (`core/util.py:349-361`), so the checkpointed
/// column has sorted categories. With school escorting, escorted children's
/// school tours take their chauffeur's tour mode (`:449-457`). The
/// settings' `annotate_*` specs then run with the constants and skims
/// (`:470-476`).
pub fn tour_mode_choice_simulate(p: &mut Pipeline) -> Result<()> {
    let trace_label = "tour_mode_choice";
    let file = "tour_mode_choice.yaml";
    let settings = read_tour_mode_settings(p, file)?;
    let logsum_column = settings.mode_choice_logsum_column_name.clone();

    let mut tours = p.dataframe("tours")?;
    // tour_mode_choice.py:234
    let category = labels(tours.column("tour_category")?, "tour_category")?;
    if category.iter().any(|c| c.as_deref() == Some("atwork")) {
        bail!("{trace_label}: tours already include at-work subtours");
    }
    let pm = persons_merged(p)?;
    // tour_mode_choice.py:240-247 (how="left": every tour has its person)
    let mut merged = merge_on_right_index(&tours, "person_id", &pm, ("", "_r"))?;
    if merged.len() != tours.len() {
        bail!(
            "{trace_label}: {} tours have no person in persons_merged (pandas would fill NaN)",
            tours.len() - merged.len()
        );
    }
    // tour_mode_choice.py:249-251
    let constants: Vec<(String, Value)> = constants_locals(&settings);
    // tour_mode_choice.py:254-260: wrappers follow presence of the lot column.
    let has_pnr = merged.has("pnr_zone_id");
    let skims = if has_pnr {
        crate::steps::park_and_ride_lot_choice::setup_pnr_skims("home_zone_id", "destination")
    } else {
        setup_skims("home_zone_id", "destination")
    };
    // tour_mode_choice.py:278-285
    let purpose = tour_purpose_column(&merged)?;
    merged.set("tour_purpose", purpose)?;

    // tour_mode_choice.py:331-366. Each pass groups only the selected tours;
    // segment copies keep generated periods out of the next mode pass.
    let choose_modes =
        |p: &mut Pipeline, selected: &mut Table, _iteration: usize| -> Result<Table> {
            let mut choices = ModeChoices::default();
            for (tour_purpose, rows) in group_rows(selected, "tour_purpose")? {
                let mut segment = selected.take(&rows);
                let c = run_tour_mode_choice_simulate(
                    p,
                    &mut segment,
                    &tour_purpose,
                    file,
                    &settings,
                    &constants,
                    &skims,
                    logsum_column.is_some(),
                    &format!("{trace_label}.{tour_purpose}"),
                )?;
                choices.extend(c)?;
            }
            if choices.is_empty() {
                bail!("{trace_label}: no tours to choose a mode for");
            }

            // tour_mode_choice.py:433-447
            let frame = choices.frame(selected.index_name(), MODE_COLUMN, logsum_column.as_deref());
            table_from_frame("mode_choices", &frame)
        };
    let result = if has_pnr {
        use crate::steps::park_and_ride_lot_choice::{iterate_with_mode_choice, read_settings};
        let lot_settings = read_settings(p, "park_and_ride_lot_choice.yaml")?;
        let enabled = lot_settings
            .opt_bool("ITERATE_WITH_TOUR_MODE_CHOICE")?
            .unwrap_or(false)
            && lot_settings.opt_i64("MAX_ITERATIONS")?.unwrap_or(5) > 0;
        // Upstream :309-322 initializes capacity even for MAX_ITERATIONS=1.
        // Disabled iteration and nonpositive limits skip that initialization.
        let land = if enabled {
            p.dataframe("land_use")?
        } else {
            Table::new("land_use", "zone_id", vec![])
        };
        let households = if enabled {
            p.dataframe("households")?
        } else {
            Table::new("households", "household_id", vec![])
        };
        iterate_with_mode_choice(p, &merged, &land, &households, &lot_settings, choose_modes)?
            .choices
    } else {
        choose_modes(p, &mut merged, 0)?
    };
    let frame = tm_expr::Frame::from_table(&result);
    assign_in_place(&mut tours, &frame)?;
    assign_in_place(&mut tours, &frame)?;
    // tour_mode_choice.py:449-457
    if p.has_table("school_escort_tours")
        && p.config()
            .model_settings(file)?
            .opt_bool("FORCE_ESCORTEE_CHAUFFEUR_MODE_MATCH")?
            .unwrap_or(true)
    {
        crate::steps::school_escorting::force_escortee_tour_modes_to_match_chauffeur(
            p, &mut tours,
        )?;
    }
    p.add_table(tours)?;

    // tour_mode_choice.py:470-476
    let mut locals = constants;
    locals.extend(skims);
    annotate_tables(p, &annotate_settings(&settings), &locals)
}

//! `trip_mode_choice` (`abm/models/trip_mode_choice.py`).

use std::rc::Rc;

use tm_core::table::Table;
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::TourModeSettings;
use crate::error::{Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::location::logsums::LogsumModel;
use crate::mode::{
    ModeChoices, coefficient_locals, group_rows, mode_choice_simulate, period_column,
};
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables, assign_in_place};
use crate::steps::tables::{persons_merged, simple_table_join};
use crate::steps::tour_mode_choice::annotate_settings;
use crate::tours::table::{labels, merge_on_right_index};

/// The trip mode column (`trip_mode_choice.py:81`).
pub const MODE_COLUMN: &str = "trip_mode";

/// `TripModeChoiceSettings` (`trip_mode_choice.py:30-53`): the logit
/// settings plus the keys only trip mode choice reads.
struct TripModeChoiceSettings {
    /// The logit part, read as tour mode choice reads it, so the model can
    /// be loaded with [`LogsumModel::load`].
    model: TourModeSettings,
    logsum_column: String,
    tours_merged_chooser_columns: Vec<String>,
    /// `FORCE_ESCORTEE_CHAUFFEUR_MODE_MATCH` (`trip_mode_choice.py:44`).
    force_escortee_chauffeur_mode_match: bool,
}

impl TripModeChoiceSettings {
    fn read(p: &Pipeline, file: &str) -> Result<TripModeChoiceSettings> {
        let raw = p.config().model_settings(file)?;
        let model = TourModeSettings::from_settings(&raw)?;
        // trip_mode_choice.py:89-93 iterates the list; None raises.
        if raw
            .get("TOURS_MERGED_CHOOSER_COLUMNS")
            .is_none_or(|v| v.is_null())
        {
            bail!("{file}: TOURS_MERGED_CHOOSER_COLUMNS is required");
        }
        let tours_merged_chooser_columns = raw.str_list("TOURS_MERGED_CHOOSER_COLUMNS")?;
        // trip_mode_choice.py:260-282
        if !raw.str_list("CHOOSER_COLS_TO_KEEP")?.is_empty() {
            bail!("{file}: CHOOSER_COLS_TO_KEEP is not supported");
        }
        let force_escortee_chauffeur_mode_match = raw
            .opt_bool("FORCE_ESCORTEE_CHAUFFEUR_MODE_MATCH")?
            .unwrap_or(true);
        Ok(TripModeChoiceSettings {
            force_escortee_chauffeur_mode_match,
            logsum_column: model
                .mode_choice_logsum_column_name
                .clone()
                .unwrap_or_else(|| "mode_choice_logsum".to_string()),
            model,
            tours_merged_chooser_columns,
        })
    }
}

/// `tours_merged` (`abm/tables/tours.py:15-22`, `simple_table_join(tours,
/// persons_merged, "person_id")`) with only `columns`, in that order
/// (`state.get_dataframe("tours_merged", columns=...)`).
fn tours_merged_columns(p: &mut Pipeline, columns: &[String]) -> Result<Table> {
    let tours = p.dataframe("tours")?;
    let pm = persons_merged(p)?;
    let merged = simple_table_join(&tours, &pm, "person_id")?;
    let mut out = Table::new("tours_merged", merged.index_name(), merged.index().to_vec());
    for c in columns {
        out.set(c, merged.column(c)?.clone())?;
    }
    Ok(out)
}

/// `trip_mode_choice` (`trip_mode_choice.py:56-344`), without estimation
/// or chooser columns to keep.
///
/// - Trips are merged with the `TOURS_MERGED_CHOOSER_COLUMNS` they lack,
///   from `tours_merged` (`:89-103`), and get `trip_period` from `depart`
///   (`:110-113`).
/// - The locals are the model constants plus `ORIGIN`, `DESTINATION`,
///   `MIN_PER_PERIOD`, and `PERIODS_PER_HOUR` (`:115-129`); the skims are
///   `odt_skims` and `dot_skims` keyed on `trip_period`, and `od_skims`
///   (`:131-152`).
/// - Segment by segment in sorted `primary_purpose` order (`:172-174`):
///   the purpose's coefficients join the locals (`:188-198`), the
///   preprocessor annotates the segment with the locals and skims
///   (`:200-207`), the skims and `timeframe = "trip"` join the locals
///   (`:213-214`), and [`mode_choice_simulate`] chooses with the spec and
///   nests evaluated for the purpose (`:216-232`). The model is loaded with
///   [`LogsumModel::load`], which reads the spec, segment coefficients, and
///   nests the same way.
/// - The concatenated choices (`trip_mode`, `mode_choice_logsum`) go into
///   the trips table with one `assign_in_place` (`:284-286`), so `trip_mode`
///   keeps the categories `[""] + alternatives` in spec order. With school
///   escorting, escort trips' modes are then matched
///   ([`crate::steps::school_escorting::force_escortee_trip_modes_to_match_chauffeur`],
///   `:288-296`). Every trip of
///   a household that was not skipped must have a mode (`:305-317`).
/// - The settings' `annotate_*` specs run with the constants, skims, and
///   `timeframe` (`:330-344`).
pub fn trip_mode_choice(p: &mut Pipeline) -> Result<()> {
    let trace_label = "trip_mode_choice";
    let file = "trip_mode_choice.yaml";
    let settings = TripModeChoiceSettings::read(p, file)?;
    let mut trips = p.dataframe("trips")?;

    // trip_mode_choice.py:89-103
    let tours_cols: Vec<String> = settings
        .tours_merged_chooser_columns
        .iter()
        .filter(|c| !trips.has(c))
        .cloned()
        .collect();
    let mut trips_merged = if tours_cols.is_empty() {
        trips.clone()
    } else {
        let tm = tours_merged_columns(p, &tours_cols)?;
        merge_on_right_index(&trips, "tour_id", &tm, ("_x", "_y"))?
    };
    if trips_merged.len() != trips.len() || trips_merged.index() != trips.index() {
        bail!("{trace_label}: some trips have no tour in tours_merged (pandas would fill NaN)");
    }

    // trip_mode_choice.py:110-113
    if trips_merged.has("trip_period") {
        bail!("{trace_label}: trips already have a trip_period column");
    }
    let trip_period = period_column(p, trips_merged.column("depart")?, "trips.depart")?;
    trips_merged.set("trip_period", trip_period)?;

    // trip_mode_choice.py:115-129
    let min_per_period = p.time_periods().period_minutes;
    let mut constants: Vec<(String, Value)> = mapping_names(&settings.model.logit.constants)
        .into_iter()
        .collect();
    constants.extend([
        ("ORIGIN".to_string(), Value::str("origin")),
        ("DESTINATION".to_string(), Value::str("destination")),
        ("MIN_PER_PERIOD".to_string(), Value::Int(min_per_period)),
        // 60 / min_per_period, true division
        (
            "PERIODS_PER_HOUR".to_string(),
            Value::Float(60.0 / min_per_period as f64),
        ),
    ]);

    // trip_mode_choice.py:131-152
    let skims: Vec<(String, Value)> = vec![
        (
            "odt_skims".to_string(),
            skim_wrapper("origin", "destination", Some("trip_period"), None),
        ),
        (
            "dot_skims".to_string(),
            skim_wrapper("destination", "origin", Some("trip_period"), None),
        ),
        (
            "od_skims".to_string(),
            skim_wrapper("origin", "destination", None, None),
        ),
    ];

    // trip_mode_choice.py:172-259
    let mut choices = ModeChoices::default();
    for (primary_purpose, rows) in group_rows(&trips_merged, "primary_purpose")? {
        let segment_trace_label = format!("{trace_label}.{primary_purpose}");
        let mut segment = trips_merged.take(&rows);
        let model = LogsumModel::load(p, file, &settings.model, &primary_purpose, "preprocessor")?;
        // trip_mode_choice.py:192-198
        let mut locals = constants.clone();
        locals.extend(coefficient_locals(&model, &settings.model)?.iter().cloned());
        // trip_mode_choice.py:200-207: annotate_preprocessors adds the skims.
        let mut pre_locals = locals.clone();
        pre_locals.extend(skims.iter().cloned());
        annotate_preprocessor(p, &mut segment, model.preprocessor.as_ref(), &pre_locals)?;
        // trip_mode_choice.py:213-214
        locals.extend(skims.iter().cloned());
        locals.push(("timeframe".to_string(), Value::str("trip")));
        // trip_mode_choice.py:216-232
        let c = mode_choice_simulate(
            p,
            Rc::new(Frame::from_table(&segment)),
            &model.spec,
            model.nest.as_ref(),
            &locals,
            true,
            &segment_trace_label,
        )?;
        choices.extend(c)?;
    }
    if choices.is_empty() {
        bail!("{trace_label}: no trips to choose a mode for");
    }

    // trip_mode_choice.py:284-286
    let frame = choices.frame(
        trips.index_name(),
        MODE_COLUMN,
        Some(&settings.logsum_column),
    );
    assign_in_place(&mut trips, &frame)?;

    // trip_mode_choice.py:288-296
    if p.has_table("school_escort_tours") && settings.force_escortee_chauffeur_mode_match {
        crate::steps::school_escorting::force_escortee_trip_modes_to_match_chauffeur(
            p, &mut trips,
        )?;
    }

    // trip_mode_choice.py:305-317
    let modes = labels(trips.column(MODE_COLUMN)?, MODE_COLUMN)?;
    let skipped = p.skipped_household_ids();
    let households = trips
        .column("household_id")?
        .to_i64()
        .ok_or_else(|| crate::Error::new("trips.household_id is not an integer column"))?;
    let missing = (0..trips.len())
        .filter(|&i| modes[i].is_none() && !skipped.contains(&households[i]))
        .count();
    if missing > 0 {
        bail!("{trace_label}: {missing} trips of households that were not skipped have no mode");
    }
    p.add_table(trips)?;

    // trip_mode_choice.py:330-344
    let mut locals = constants;
    locals.extend(skims);
    locals.push(("timeframe".to_string(), Value::str("trip")));
    annotate_tables(p, &annotate_settings(&settings.model), &locals)
}

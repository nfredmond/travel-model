//! `vehicle_allocation` (`abm/models/vehicle_allocation.py`): which of the
//! household's vehicles, or a vehicle from outside the household, each tour
//! would use at each occupancy level. Not in `prototype_mtc`; the pack's
//! `options/vehicles` adds it, with the files of `prototype_mtc_extended`.
//!
//! The result is one categorical tours column per occupancy level,
//! `vehicle_occup_<level>`, holding a vehicle type or `non_hh_veh`. The
//! option's tour mode choice files read the operating cost of the vehicle
//! for the mode's occupancy, and annotate each tour with the vehicle its
//! chosen mode uses (`selected_vehicle`); trips take their tour's.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::{LogitSettings, LogitType};
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::mode::period_column;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::simulate::simple_simulate_mnl;
use crate::steps::tables::{persons_merged, simple_table_join};
use crate::tours::table::{infer_categorical, labels};
use crate::yaml;

/// The settings file (`vehicle_allocation.py:112`).
pub const SETTINGS_FILE: &str = "vehicle_allocation.yaml";

/// The last alternative: a vehicle from outside the household
/// (`vehicle_allocation.py:183-186`).
pub const NON_HOUSEHOLD: &str = "non_hh_veh";

/// The tours column for an occupancy level: `f"vehicle_occup_{occup}"`
/// (`vehicle_allocation.py:263`), the level as Python prints it (`1`,
/// `3.5`, `2.0`).
pub fn occupancy_column(level: &Value) -> Result<String> {
    let s = tm_expr::eval::py_str(level).map_err(|e| Error::new(e.message))?;
    Ok(format!("vehicle_occup_{s}"))
}

/// `OCCUPANCY_LEVELS` (`vehicle_allocation.py:93`, default `[1]`): numbers,
/// as expression values.
fn occupancy_levels(raw: &crate::config::ModelSettings) -> Result<Vec<Value>> {
    match raw.get("OCCUPANCY_LEVELS") {
        None | Some(yaml::Value::Null) => Ok(vec![Value::Int(1)]),
        Some(yaml::Value::Seq(items)) => items
            .iter()
            .map(|v| match v {
                yaml::Value::Int(i) => Ok(Value::Int(*i)),
                yaml::Value::Float(f) => Ok(Value::Float(*f)),
                other => bail!(
                    "{}: OCCUPANCY_LEVELS holds a {}, not a number",
                    raw.file_name,
                    other.type_name()
                ),
            })
            .collect(),
        Some(other) => bail!(
            "{}: OCCUPANCY_LEVELS must be a list, found {}",
            raw.file_name,
            other.type_name()
        ),
    }
}

/// `vehicle_allocation` (`vehicle_allocation.py:102-291`) without
/// estimation.
///
/// - The household's vehicle types by vehicle number
///   (`vehicles.pivot_table(index="household_id", columns="vehicle_num")`,
///   `:161-166`), named after the spec's alternatives in order
///   (`veh_num1`, ...; `:168-173`). A vehicle number no household has is
///   `""` for households with vehicles (`:178-180`); `non_hh_veh` is `""`
///   too (`:186`). Households without vehicles have NaN in all of them
///   (the left merge, `:189-191`). Vehicles numbered past the spec's
///   vehicle alternatives are not choices upstream either; their columns
///   are not added here.
/// - Choosers are `tours_merged` with those columns (`:189-191`), with
///   `in_period` and `out_period` from `end` and `start` and the skims
///   `odt_skims` (home to destination) and `dot_skims` (`:45-85`,
///   `:204-206`); the preprocessor runs with the constants and skims
///   (`:208-216`).
/// - For each occupancy level (`:228-266`): an MNL `simple_simulate` with
///   `occup` bound, drawing from the `tours` channel; a household vehicle
///   alternative becomes that vehicle's type, the last alternative
///   `non_hh_veh`, as a categorical over the vehicle types plus
///   `non_hh_veh` (`:193-202`, `:246-265`).
/// - The tours table gets the columns (`:276`); the `annotate_*` specs run
///   (`:285-291`).
pub fn vehicle_allocation(p: &mut Pipeline) -> Result<()> {
    let trace_label = "vehicle_allocation";
    let raw = p.config().model_settings(SETTINGS_FILE)?;
    let logit = LogitSettings::from_settings(&raw)?;
    if logit.logit_type != LogitType::Mnl {
        bail!("{SETTINGS_FILE}: vehicle allocation as a nested logit model is not implemented");
    }
    if raw.preprocessors("preprocessor")?.len() > 1 {
        bail!("{SETTINGS_FILE}: a list of preprocessors is not supported");
    }
    let levels = occupancy_levels(&raw)?;
    // vehicle_allocation.py:147-158
    let spec = p.config().spec(&logit.spec)?;
    let Some(coef_file) = &logit.coefficients else {
        bail!("{SETTINGS_FILE}: COEFFICIENTS is required");
    };
    let coefficients = p.config().coefficients(coef_file)?;
    let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
    let mut locals: Vec<(String, Value)> = mapping_names(&logit.constants).into_iter().collect();
    // locals_dict.update(coefficients_df) binds the coefficient frame's
    // column names ("value", "constrain"); no spec reads them.

    // vehicle_allocation.py:168-186
    let alts = spec.columns.clone();
    if alts.last().map(String::as_str) != Some(NON_HOUSEHOLD) {
        bail!("{SETTINGS_FILE}: Last option in spec needs to be non_hh_veh");
    }
    let vehicle_alts = &alts[..alts.len() - 1];

    let vehicles = p.dataframe("vehicles")?;
    let Ok(type_col) = vehicles.column("vehicle_type") else {
        bail!("{trace_label}: vehicles have no vehicle_type; run vehicle_type_choice first");
    };
    let veh_types = labels(type_col, "vehicles.vehicle_type")?;
    // vehicle_allocation.py:195-202
    let choice_categories: Option<Vec<String>> = match type_col {
        Column::Cat { categories, .. } => {
            let mut c = categories.clone();
            if !c.iter().any(|x| x == NON_HOUSEHOLD) {
                c.push(NON_HOUSEHOLD.to_string());
            }
            Some(c)
        }
        _ => None,
    };
    let veh_hh = vehicles
        .column("household_id")?
        .to_i64()
        .ok_or_else(|| Error::new("vehicles.household_id is not an integer column"))?;
    let veh_num = vehicles
        .column("vehicle_num")?
        .to_i64()
        .ok_or_else(|| Error::new("vehicles.vehicle_num is not an integer column"))?;
    let mut wide: HashMap<i64, HashMap<i64, String>> = HashMap::new();
    let mut nums_present: Vec<i64> = Vec::new();
    for i in 0..vehicles.len() {
        let Some(t) = &veh_types[i] else {
            // "".join on a NaN raises upstream.
            bail!(
                "{trace_label}: vehicle {} has no vehicle_type",
                vehicles.index()[i]
            );
        };
        if wide
            .entry(veh_hh[i])
            .or_default()
            .insert(veh_num[i], t.clone())
            .is_some()
        {
            // pivot_table would join two types into one string.
            bail!(
                "{trace_label}: household {} has two vehicles numbered {}",
                veh_hh[i],
                veh_num[i]
            );
        }
        if !nums_present.contains(&veh_num[i]) {
            nums_present.push(veh_num[i]);
        }
    }

    // vehicle_allocation.py:189-191: tours_merged, then the vehicle columns.
    let tours = p.dataframe("tours")?;
    let pm = persons_merged(p)?;
    let mut choosers = simple_table_join(&tours, &pm, "person_id")?;
    if choosers.len() != tours.len() {
        bail!("{trace_label}: some tours have no person in persons_merged");
    }
    let hh = choosers
        .column("household_id")?
        .to_i64()
        .ok_or_else(|| Error::new("tours_merged.household_id is not an integer column"))?;
    for (k, alt) in vehicle_alts.iter().enumerate() {
        let num = k as i64 + 1;
        let absent = !nums_present.contains(&num);
        let col: Vec<Option<String>> = hh
            .iter()
            .map(|h| match wide.get(h) {
                None => None,
                Some(_) if absent => Some(String::new()),
                Some(v) => v.get(&num).cloned(),
            })
            .collect();
        if choosers.has(alt) {
            bail!("{trace_label}: tours_merged already has a column '{alt}'");
        }
        choosers.set(alt, Column::Str(col))?;
    }
    choosers.set(
        NON_HOUSEHOLD,
        Column::Str(
            hh.iter()
                .map(|h| wide.contains_key(h).then(String::new))
                .collect(),
        ),
    )?;

    // vehicle_allocation.py:45-85, :204-206
    let skims: Vec<(String, Value)> = vec![
        (
            "odt_skims".to_string(),
            skim_wrapper("home_zone_id", "destination", Some("out_period"), None),
        ),
        (
            "dot_skims".to_string(),
            skim_wrapper("destination", "home_zone_id", Some("in_period"), None),
        ),
    ];
    let in_period = period_column(p, choosers.column("end")?, "tours.end")?;
    let out_period = period_column(p, choosers.column("start")?, "tours.start")?;
    choosers.set("in_period", in_period)?;
    choosers.set("out_period", out_period)?;
    locals.extend(skims.iter().cloned());

    // vehicle_allocation.py:208-216
    annotate_preprocessor(p, &mut choosers, logit.preprocessor.as_ref(), &locals)?;

    // vehicle_allocation.py:227-266
    let mut tours = tours;
    let frame = Rc::new(Frame::from_table(&choosers));
    let alt_labels: Vec<Vec<Option<String>>> = vehicle_alts
        .iter()
        .map(|a| labels(choosers.column(a).expect("set above"), a))
        .collect::<Result<_>>()?;
    let tour_row = tours.positions_by_id()?;
    for occup in &levels {
        let mut call_locals = locals.clone();
        call_locals.push(("occup".to_string(), occup.clone()));
        let column = occupancy_column(occup)?;
        let mut chosen: Vec<Option<String>> = vec![None; choosers.len()];
        if choosers.is_empty() {
            // simple_simulate asserts len(choosers) > 0 (core/simulate.py:1861).
            p.model_without_choosers(trace_label, "there are no tours")?;
        } else {
            let result = simple_simulate_mnl(p, frame.clone(), &spec, &call_locals, trace_label)?;
            for (i, &c) in result.choices.iter().enumerate() {
                // choices.map(dict(enumerate(alts))): -99 maps to NaN.
                if c < 0 || c as usize >= alts.len() {
                    continue;
                }
                let c = c as usize;
                chosen[i] = if c == alts.len() - 1 {
                    Some(NON_HOUSEHOLD.to_string())
                } else {
                    alt_labels[c][i].clone()
                };
            }
        }
        // tours[col] = choices["choice"] aligns on tour_id; every tour is a
        // chooser.
        let mut by_tour: Vec<Option<String>> = vec![None; tours.len()];
        for (i, id) in choosers.index().iter().enumerate() {
            by_tour[tour_row[id]] = chosen[i].clone();
        }
        // astype(veh_choice_dtype): "" is not a category and becomes NaN.
        let col = match &choice_categories {
            Some(c) => crate::tours::table::to_categorical(&Column::Str(by_tour), c, &column)?,
            None => infer_categorical(&by_tour),
        };
        if tours.has(&column) {
            bail!("{trace_label}: tours already have a column '{column}'");
        }
        tours.set(&column, col)?;
        locals = {
            // locals_dict.update({"occup": occup}) persists into
            // annotate_tables.
            let mut l: Vec<(String, Value)> =
                locals.into_iter().filter(|(k, _)| k != "occup").collect();
            l.push(("occup".to_string(), occup.clone()));
            l
        };
    }
    // vehicle_allocation.py:276
    p.add_table(tours)?;

    // vehicle_allocation.py:285-291
    annotate_tables(
        p,
        &[
            ("trips", logit.annotate_trips.as_ref()),
            ("tours", logit.annotate_tours.as_ref()),
            ("persons", logit.annotate_persons.as_ref()),
            ("households", logit.annotate_households.as_ref()),
        ],
        &locals,
    )
}

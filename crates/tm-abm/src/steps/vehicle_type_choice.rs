//! `vehicle_type_choice` (`abm/models/vehicle_type_choice.py`): a body
//! type, age, and fuel type for each household vehicle. Not in
//! `prototype_mtc`; the pack's `options/vehicles` adds it, with the files of
//! `prototype_mtc_extended`.
//!
//! Ported: the structure `prototype_mtc_extended` ships (its "option 4"):
//! `SIMULATION_TYPE: interaction_simulate` over alternatives built as every
//! combination of `combinatorial_alts`, joined to `VEHICLE_TYPE_DATA_FILE`.
//! Refused by name: `SIMULATION_TYPE: simple_simulate`, `PROBS_SPEC` (the
//! fuel type drawn from probabilities after the logit choice, "option 2"),
//! `WRITE_OUT_ALTS_FILE`, and a nested logit model.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::config::{LogitSettings, LogitType, ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::interaction_simulate::{InteractionSimulateCall, interaction_simulate};
use crate::pandas_csv::CsvColumn;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::tables::vehicles_merged;
use crate::tours::table::labels;
use crate::yaml;

/// The vehicles column the step writes (`vehicle_type_choice.py:513`).
pub const COLUMN: &str = "vehicle_type";

/// The settings file (`vehicle_type_choice.py:599`).
pub const SETTINGS_FILE: &str = "vehicle_type_choice.yaml";

/// `VehicleTypeChoiceSettings` (`vehicle_type_choice.py:560-588`).
pub struct VehicleTypeChoiceSettings {
    pub logit: LogitSettings,
    pub vehicle_type_data_file: String,
    /// `combinatorial_alts`: each category name and its values, as Python
    /// `str()` gives them, in the file's order.
    pub combinatorial_alts: Vec<(String, Vec<String>)>,
    pub alts_preprocessor: Option<Preprocessor>,
    pub cols_to_include_in_vehicle_table: Vec<String>,
    pub cols_to_include_in_chooser_table: Vec<String>,
    pub cols_to_include_in_alts_table: Vec<String>,
    pub require_data_for_all_alts: bool,
    pub fleet_year: i64,
    pub annotate_vehicles: Option<Preprocessor>,
}

/// Python `str()` of a YAML scalar.
fn py_str(v: &yaml::Value, what: &str) -> Result<String> {
    Ok(match v {
        yaml::Value::Str(s) => s.clone(),
        yaml::Value::Int(i) => i.to_string(),
        yaml::Value::Float(f) => tm_expr::eval::py_float_repr(*f),
        yaml::Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        other => bail!("{what}: a {} is not a category value", other.type_name()),
    })
}

impl VehicleTypeChoiceSettings {
    pub fn read(raw: &ModelSettings) -> Result<VehicleTypeChoiceSettings> {
        let file = &raw.file_name;
        let logit = LogitSettings::from_settings(raw)?;
        if logit.logit_type != LogitType::Mnl {
            bail!("{file}: vehicle type choice as a nested logit model is not implemented");
        }
        // vehicle_type_choice.py:569-571, :466-469
        match raw.opt_str("SIMULATION_TYPE")?.as_deref() {
            None | Some("interaction_simulate") => {}
            Some("simple_simulate") => bail!(
                "{file}: SIMULATION_TYPE simple_simulate (one spec column per vehicle type) is not supported; only interaction_simulate over combinatorial_alts is ported"
            ),
            Some(other) => bail!(
                "{file}: SIMULATION_TYPE needs to be interaction_simulate or simple_simulate, not '{other}'"
            ),
        }
        // vehicle_type_choice.py:29-98, :526-529
        if raw.opt_str("PROBS_SPEC")?.is_some() {
            bail!(
                "{file}: PROBS_SPEC (fuel type drawn from probabilities after the logit choice) is not supported"
            );
        }
        // vehicle_type_choice.py:269-272 passes the file name to to_csv as
        // its separator, which raises; the option is refused here.
        if raw.opt_bool("WRITE_OUT_ALTS_FILE")?.unwrap_or(false) {
            bail!("{file}: WRITE_OUT_ALTS_FILE is not supported");
        }
        let Some(vehicle_type_data_file) = raw.opt_str("VEHICLE_TYPE_DATA_FILE")? else {
            bail!(
                "{file}: VEHICLE_TYPE_DATA_FILE is required (alternatives without vehicle type data are not supported)"
            );
        };
        let Some(fleet_year) = raw.opt_i64("FLEET_YEAR")? else {
            bail!("{file}: FLEET_YEAR is required");
        };
        let combinatorial_alts = match raw.get("combinatorial_alts") {
            Some(yaml::Value::Map(m)) => {
                let mut out = Vec::new();
                for (k, v) in m.iter() {
                    let key = py_str(k, "combinatorial_alts")?;
                    let Some(items) = v.as_seq() else {
                        bail!("{file}: combinatorial_alts.{key} must be a list");
                    };
                    let values = items
                        .iter()
                        .map(|x| py_str(x, &format!("combinatorial_alts.{key}")))
                        .collect::<Result<Vec<_>>>()?;
                    out.push((key, values));
                }
                out
            }
            None | Some(yaml::Value::Null) => {
                bail!("{file}: Need to supply combinatorial_alts in yaml")
            }
            Some(other) => bail!(
                "{file}: combinatorial_alts must be a mapping, found {}",
                other.type_name()
            ),
        };
        let mut keys: Vec<&str> = combinatorial_alts.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort_unstable();
        if keys != ["age", "body_type", "fuel_type"] {
            bail!(
                "{file}: combinatorial_alts must name body_type, age, and fuel_type (the vehicle type data is joined on them), found {keys:?}"
            );
        }
        if raw.preprocessors("preprocessor")?.len() > 1 {
            bail!("{file}: a list of preprocessors is not supported");
        }
        Ok(VehicleTypeChoiceSettings {
            logit,
            vehicle_type_data_file,
            combinatorial_alts,
            alts_preprocessor: raw.preprocessor("alts_preprocessor")?,
            cols_to_include_in_vehicle_table: raw.str_list("COLS_TO_INCLUDE_IN_VEHICLE_TABLE")?,
            cols_to_include_in_chooser_table: raw.str_list("COLS_TO_INCLUDE_IN_CHOOSER_TABLE")?,
            cols_to_include_in_alts_table: raw.str_list("COLS_TO_INCLUDE_IN_ALTS_TABLE")?,
            require_data_for_all_alts: raw.opt_bool("REQUIRE_DATA_FOR_ALL_ALTS")?.unwrap_or(false),
            fleet_year,
            annotate_vehicles: raw.preprocessor("annotate_vehicles")?,
        })
    }
}

fn csv_column(c: &CsvColumn) -> Column {
    match c {
        CsvColumn::Int(v) => Column::I64(v.clone()),
        CsvColumn::Float(v) => Column::F64(v.clone()),
        CsvColumn::Bool(v) => Column::Bool(v.clone()),
        CsvColumn::Str(v) => Column::Str(v.clone()),
    }
}

/// The vehicle type data (`get_vehicle_type_data`,
/// `vehicle_type_choice.py:277-311`): the file's columns, then `age` as a
/// string (`1 + FLEET_YEAR - vehicle_year`, `:302-304`) and `vehicle_type`
/// (`body_type`, `age`, and `fuel_type` joined by `_`, `:305-309`).
pub fn vehicle_type_data(p: &Pipeline, settings: &VehicleTypeChoiceSettings) -> Result<Table> {
    let file = &settings.vehicle_type_data_file;
    let csv = p.config().csv(file)?;
    let mut t = Table::new("vehicle_type_data", "", (0..csv.len() as i64).collect());
    for (n, c) in csv.names.iter().zip(&csv.columns) {
        t.set(n, csv_column(c))?;
    }
    let year = match csv.column("vehicle_year") {
        Some(CsvColumn::Int(v)) => v.clone(),
        Some(other) => bail!(
            "{file}: vehicle_year is {}; an integer year is needed for the age",
            other.dtype_name()
        ),
        None => bail!("{file} has no vehicle_year column"),
    };
    let age: Vec<Option<String>> = year
        .iter()
        .map(|y| Some((1 + settings.fleet_year - y).to_string()))
        .collect();
    t.set("age", Column::Str(age.clone()))?;
    let text = |name: &str| -> Result<Vec<String>> {
        let c = t
            .column(name)
            .map_err(|_| Error::new(format!("{file} has no {name} column")))?;
        // .astype(str): NaN is 'nan'.
        Ok(match c {
            Column::Str(v) => v
                .iter()
                .map(|x| x.clone().unwrap_or_else(|| "nan".into()))
                .collect(),
            other => bail!("{file}: {name} is {}, expected strings", other.dtype()),
        })
    };
    let body = text("body_type")?;
    let fuel = text("fuel_type")?;
    let vt: Vec<Option<String>> = (0..t.len())
        .map(|i| {
            Some(format!(
                "{}_{}_{}",
                body[i],
                age[i].as_deref().expect("set"),
                fuel[i]
            ))
        })
        .collect();
    t.set("vehicle_type", Column::Str(vt))?;
    Ok(t)
}

/// The alternatives (`construct_model_alternatives`,
/// `vehicle_type_choice.py:193-274`, and the categorical conversions of
/// `:377-401`): every combination of the categories, as a frame with
/// `get_dummies` indicator columns, the categories themselves, and the
/// vehicle type data joined on `body_type`, `fuel_type`, and `age`;
/// alternatives without data are dropped (`REQUIRE_DATA_FOR_ALL_ALTS`
/// false) or refused (true). Returns the frame and each alternative's name
/// (the category values joined by `_` in `combinatorial_alts` order,
/// `:515-523`), by the frame's row.
pub fn alternatives(
    settings: &VehicleTypeChoiceSettings,
    data: &Table,
) -> Result<(Frame, Vec<String>)> {
    let cats = &settings.combinatorial_alts;
    // get_combinatorial_vehicle_alternatives (:167-190): itertools.product.
    let mut long: Vec<Vec<String>> = vec![Vec::new()];
    for (_, values) in cats {
        let mut next = Vec::with_capacity(long.len() * values.len());
        for row in &long {
            for v in values {
                let mut r = row.clone();
                r.push(v.clone());
                next.push(r);
            }
        }
        long = next;
    }
    let n_all = long.len();
    // The join (:226-260): one data row per (body_type, fuel_type, age).
    let pos_of = |name: &str| cats.iter().position(|(k, _)| k == name).expect("checked");
    let (ib, ia, ifu) = (pos_of("body_type"), pos_of("age"), pos_of("fuel_type"));
    let data_labels =
        |name: &str| -> Result<Vec<Option<String>>> { labels(data.column(name)?, name) };
    let (db, da, df) = (
        data_labels("body_type")?,
        data_labels("age")?,
        data_labels("fuel_type")?,
    );
    let mut data_row: HashMap<(String, String, String), usize> = HashMap::new();
    for i in 0..data.len() {
        let (Some(b), Some(a), Some(f)) = (&db[i], &da[i], &df[i]) else {
            continue;
        };
        if data_row
            .insert((b.clone(), f.clone(), a.clone()), i)
            .is_some()
        {
            bail!(
                "{}: two rows for {b}, {f}, age {a}; the join would duplicate the alternative",
                settings.vehicle_type_data_file
            );
        }
    }
    let matched: Vec<Option<usize>> = long
        .iter()
        .map(|r| {
            data_row
                .get(&(r[ib].clone(), r[ifu].clone(), r[ia].clone()))
                .copied()
        })
        .collect();
    let missing: Vec<usize> = (0..n_all).filter(|&i| matched[i].is_none()).collect();
    if settings.require_data_for_all_alts && !missing.is_empty() {
        let r = &long[missing[0]];
        bail!(
            "missing vehicle data for alternatives: {} of {n_all}, the first {}, {}, age {}",
            missing.len(),
            r[ib],
            r[ifu],
            r[ia]
        );
    }
    // Rows kept, with their positions in the product as the index
    // (alts_wide[alts_wide._merge != "left_only"], :248).
    let kept: Vec<usize> = (0..n_all).filter(|&i| matched[i].is_some()).collect();
    if kept.is_empty() {
        bail!("no alternative has vehicle type data");
    }
    let mut f = Frame::new(Index::new(None, kept.iter().map(|&i| i as i64).collect()));

    // pd.get_dummies(alts_long): for each column, one bool column per value,
    // values sorted, named "<column>_<value>".
    for (k, (key, _)) in cats.iter().enumerate() {
        let mut values: Vec<&str> = long.iter().map(|r| r[k].as_str()).collect();
        values.sort_unstable();
        values.dedup();
        for v in values {
            f.set(
                &format!("{key}_{v}"),
                Column::Bool(kept.iter().map(|&i| long[i][k] == v).collect()),
            );
        }
    }
    for (k, (key, _)) in cats.iter().enumerate() {
        f.set(
            key,
            Column::Str(kept.iter().map(|&i| Some(long[i][k].clone())).collect()),
        );
    }
    // The data's other columns, in its order. A left join with unmatched
    // rows turns integer columns to float before the filter.
    let rows: Vec<usize> = kept.iter().map(|&i| matched[i].expect("kept")).collect();
    for name in data.column_names() {
        if ["body_type", "fuel_type", "age"].contains(&name.as_str()) {
            continue;
        }
        if f.has(name) {
            bail!(
                "{}: column '{name}' is also an alternatives column; pandas would add suffixes",
                settings.vehicle_type_data_file
            );
        }
        let c = data.column(name)?.take(&rows);
        let c = match c {
            Column::I64(v) if !missing.is_empty() => {
                Column::F64(v.iter().map(|&x| x as f64).collect())
            }
            Column::Bool(_) if !missing.is_empty() => bail!(
                "{}: bool column '{name}' with alternatives missing data is not supported",
                settings.vehicle_type_data_file
            ),
            other => other,
        };
        f.set(name, c);
    }
    // :263 age as integers; :389-401 the categorical columns.
    let age: Vec<i64> = kept
        .iter()
        .map(|&i| {
            long[i][ia]
                .parse::<i64>()
                .map_err(|_| Error::new(format!("age '{}' is not an integer", long[i][ia])))
        })
        .collect::<Result<_>>()?;
    f.set("age", Column::I64(age));
    for key in ["body_type", "fuel_type"] {
        let (_, values) = &cats[pos_of(key)];
        let mut categories = values.clone();
        categories.sort();
        let col =
            crate::tours::table::to_categorical(f.column(key).expect("set"), &categories, key)?;
        f.set(key, col);
    }
    let Some(vt) = f.column(COLUMN) else {
        bail!(
            "{} has no vehicle_type column after the join",
            settings.vehicle_type_data_file
        );
    };
    let vt_labels = labels(vt, COLUMN)?;
    f.set(COLUMN, crate::tours::table::infer_categorical(&vt_labels));
    if !settings.cols_to_include_in_alts_table.is_empty() {
        // :460-461
        let mut g = Frame::new(f.index.clone());
        for c in &settings.cols_to_include_in_alts_table {
            let Some(col) = f.column(c) else {
                bail!("COLS_TO_INCLUDE_IN_ALTS_TABLE: '{c}' is not an alternatives column");
            };
            g.set(c, col.clone());
        }
        f = g;
    }
    let names = kept.iter().map(|&i| long[i].join("_")).collect();
    Ok((f, names))
}

/// `vehicle_type_choice` (`vehicle_type_choice.py:591-722`) without
/// estimation.
///
/// - The `vehicles` table (one row per vehicle, `abm/tables/vehicles.py`)
///   and `vehicles_merged` (vehicles joined with `households_merged`).
/// - The alternatives ([`alternatives`]) and the `alts_preprocessor`
///   (`:409-419`).
/// - `already_owned_veh`, NaN for every vehicle at first: `""` cast to the
///   vehicle type categories, which do not include `""` (`:422-425`).
/// - For vehicle number 1, 2, ... (`:433`): the preprocessor over every
///   vehicle, so terms can count the household's vehicles chosen so far
///   (`:437-446`); then `interaction_simulate` for the vehicles with that
///   number (`:449`, `:478-490`), drawing from the `vehicles` channel; the
///   chosen alternative's name, as a categorical over the vehicle types
///   (`:513-532`), becomes their `already_owned_veh` (`:534-536`).
/// - `vehicle_type` and the `COLS_TO_INCLUDE_IN_VEHICLE_TABLE` columns of
///   the vehicle type data join the vehicles table in its own row order
///   (`:545-555`, `:704`); the `annotate_*` specs run (`:716-722`).
pub fn vehicle_type_choice(p: &mut Pipeline) -> Result<()> {
    let trace_label = "vehicle_type_choice";
    // vehicle_type_choice.py:592-597: the step's tables are made first.
    let mut vehicles = p.dataframe("vehicles")?;
    let mut merged = vehicles_merged(p)?;

    let raw = p.config().model_settings(SETTINGS_FILE)?;
    let settings = VehicleTypeChoiceSettings::read(&raw)?;
    // vehicle_type_choice.py:654-664
    let spec = p.config().spec(&settings.logit.spec)?;
    let Some(coef_file) = &settings.logit.coefficients else {
        bail!("{SETTINGS_FILE}: COEFFICIENTS is required");
    };
    let coefficients = p.config().coefficients(coef_file)?;
    let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
    let mut locals: Vec<(String, Value)> = mapping_names(&settings.logit.constants)
        .into_iter()
        .collect();
    // locals_dict.update(coefficients_df) binds the coefficient frame's
    // column names ("value", "constrain"); no spec reads them, and they are
    // not bound here.

    // vehicle_type_choice.py:365-369
    let data = vehicle_type_data(p, &settings)?;
    locals.push((
        "vehicle_type_data".to_string(),
        Value::Frame(Rc::new(Frame::from_table(&data))),
    ));
    let (alts, alt_names) = alternatives(&settings, &data)?;
    let Some(Column::Cat {
        categories: vehicle_types,
        ..
    }) = alts.column(COLUMN).cloned()
    else {
        unreachable!("alternatives() sets a categorical vehicle_type");
    };
    let mut alts = alts;
    // vehicle_type_choice.py:409-419
    if let Some(pre) = &settings.alts_preprocessor {
        let mut t = crate::pipeline::table_from_frame("alternatives", &alts)?;
        annotate_preprocessor(p, &mut t, Some(pre), &locals)?;
        alts = Frame::from_table(&t);
    }
    let alt_row: HashMap<i64, usize> = alts
        .index
        .values
        .iter()
        .enumerate()
        .map(|(r, &id)| (id, r))
        .collect();
    let type_code: HashMap<&str, i32> = vehicle_types
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i as i32))
        .collect();

    // vehicle_type_choice.py:422-425
    let n = merged.len();
    merged.set(
        "already_owned_veh",
        Column::Cat {
            codes: vec![-1; n],
            categories: vehicle_types.clone(),
            ordered: false,
        },
    )?;
    let vehicle_num = merged
        .column("vehicle_num")?
        .to_i64()
        .ok_or_else(|| Error::new("vehicles.vehicle_num is not an integer column"))?;
    let max_num = vehicle_num.iter().copied().max().unwrap_or(0);
    if max_num == 0 {
        // vehicles_merged.vehicle_num.max() is NaN and range() raises.
        p.model_without_choosers(trace_label, "no household owns a vehicle")?;
    }
    let row_of = merged.positions_by_id()?;
    // Each vehicle's chosen type code (into vehicle_types), by vehicle row.
    let mut chosen: Vec<i32> = vec![-1; n];
    for veh_num in 1..=max_num {
        // vehicle_type_choice.py:437-446
        annotate_preprocessor(
            p,
            &mut merged,
            settings.logit.preprocessor.as_ref(),
            &locals,
        )?;
        // vehicle_type_choice.py:449
        let rows: Vec<usize> = (0..n).filter(|&i| vehicle_num[i] == veh_num).collect();
        let mut choosers = merged.take(&rows);
        // vehicle_type_choice.py:458-459
        if !settings.cols_to_include_in_chooser_table.is_empty() {
            let mut t = Table::new(
                choosers.name(),
                choosers.index_name(),
                choosers.index().to_vec(),
            );
            for c in &settings.cols_to_include_in_chooser_table {
                t.set(c, choosers.column(c)?.clone())?;
            }
            choosers = t;
        }
        let frame = Frame::from_table(&choosers);
        let result = interaction_simulate(
            p,
            &InteractionSimulateCall {
                choosers: &frame,
                alternatives: &alts,
                spec: &spec,
                uses_skims: false,
                locals: &locals,
                sample_size: None,
                trace_label,
            },
        )?;
        // vehicle_type_choice.py:515-536
        let Column::Cat { codes, .. } = merged.column("already_owned_veh")?.clone() else {
            unreachable!("set above");
        };
        let mut codes = codes;
        for (id, alt) in result.chooser_ids.iter().zip(&result.choices) {
            let Some(&r) = alt_row.get(alt) else {
                bail!("{trace_label}: chosen alternative {alt} is not an alternative");
            };
            let code = type_code.get(alt_names[r].as_str()).copied().unwrap_or(-1);
            let i = row_of[id];
            codes[i] = code;
            chosen[i] = code;
        }
        merged.set(
            "already_owned_veh",
            Column::Cat {
                codes,
                categories: vehicle_types.clone(),
                ordered: false,
            },
        )?;
    }

    // vehicle_type_choice.py:545-555, :704: vehicle_type, then the data
    // columns, by vehicle type.
    let codes: Vec<i32> = vehicles
        .index()
        .iter()
        .map(|id| chosen[row_of[id]])
        .collect();
    let data_types = labels(data.column(COLUMN)?, COLUMN)?;
    let mut data_row: HashMap<&str, usize> = HashMap::new();
    for (i, t) in data_types.iter().enumerate() {
        // vehicle_type_data["vehicle_type"].astype(vehicle_type_cat): a type
        // outside the categories is NaN and matches nothing.
        if let Some(t) = t
            && type_code.contains_key(t.as_str())
            && data_row.insert(t.as_str(), i).is_some()
        {
            bail!(
                "{}: vehicle type {t} appears twice; the merge would duplicate vehicles",
                settings.vehicle_type_data_file
            );
        }
    }
    let rows: Vec<Option<usize>> = codes
        .iter()
        .map(|&c| {
            (c >= 0)
                .then(|| data_row.get(vehicle_types[c as usize].as_str()).copied())
                .flatten()
        })
        .collect();
    vehicles.set(
        COLUMN,
        Column::Cat {
            codes,
            categories: vehicle_types.clone(),
            ordered: false,
        },
    )?;
    let unmatched = rows.iter().any(Option::is_none);
    for c in &settings.cols_to_include_in_vehicle_table {
        if c == COLUMN {
            continue;
        }
        let col = data.column(c).map_err(|_| {
            Error::new(format!(
                "COLS_TO_INCLUDE_IN_VEHICLE_TABLE: '{c}' is not a column of {}",
                settings.vehicle_type_data_file
            ))
        })?;
        let out = if unmatched {
            // A left merge with unmatched rows: NaN, and floats for numbers.
            match col {
                Column::Str(v) => {
                    Column::Str(rows.iter().map(|r| r.and_then(|i| v[i].clone())).collect())
                }
                other => {
                    let v = other.to_f64().ok_or_else(|| {
                        Error::new(format!("column '{c}' of {} is not numeric", other.dtype()))
                    })?;
                    Column::F64(rows.iter().map(|r| r.map_or(f64::NAN, |i| v[i])).collect())
                }
            }
        } else {
            let pos: Vec<usize> = rows.iter().map(|r| r.expect("matched")).collect();
            col.take(&pos)
        };
        vehicles.set(c, out)?;
    }
    p.add_table(vehicles)?;

    // vehicle_type_choice.py:716-722
    let constants: Vec<(String, Value)> = mapping_names(&settings.logit.constants)
        .into_iter()
        .collect();
    let mut annotate_locals = constants;
    annotate_locals.push(locals.last().expect("vehicle_type_data").clone());
    annotate_tables(
        p,
        &[
            ("trips", settings.logit.annotate_trips.as_ref()),
            ("tours", settings.logit.annotate_tours.as_ref()),
            ("vehicles", settings.annotate_vehicles.as_ref()),
            ("persons", settings.logit.annotate_persons.as_ref()),
            ("households", settings.logit.annotate_households.as_ref()),
        ],
        &annotate_locals,
    )
}

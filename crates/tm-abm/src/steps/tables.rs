//! Tables ActivitySim creates on first use (`@workflow.table` functions in
//! `abm/tables/`), and the merged chooser tables (`@workflow.temp_table`).
//!
//! [`create`] is what [`Pipeline::dataframe`] calls for a table that does
//! not exist yet.

use tm_core::table::{Column, Table};

use crate::error::{Error, Result, bail};
use crate::inputs::sort_land_use;
use crate::pipeline::Pipeline;

/// Create a table by running its table function.
pub fn create(p: &mut Pipeline, name: &str) -> Result<()> {
    match name {
        "land_use" => land_use(p),
        "accessibility" => accessibility(p),
        "households" => households(p),
        "persons" => persons(p),
        "person_windows" => person_windows(p),
        "vehicles" => vehicles(p),
        other => bail!("no table '{other}' in the pipeline, and no table function creates it"),
    }
}

/// `state.get_dataframe(name)` for a pipeline table or one of the merged
/// temporary tables (`households_merged`, `persons_merged`,
/// `vehicles_merged`), which are built on each use and never stored or
/// checkpointed.
pub fn get_or_temp(p: &mut Pipeline, name: &str) -> Result<Table> {
    match name {
        "households_merged" => households_merged(p),
        "persons_merged" => persons_merged(p),
        "vehicles_merged" => vehicles_merged(p),
        other => p.dataframe(other),
    }
}

/// `land_use` (`abm/tables/landuse.py:20-48`): read the input table, sort
/// it by zone ID if needed, and note a zero-based recode for the skims.
pub fn land_use(p: &mut Pipeline) -> Result<()> {
    let (t, notes) = p.read_input_table("land_use")?;
    let t = sort_land_use(t);
    if notes.offset_preprocessing {
        p.set_offset_preprocessing(true);
    }
    p.add_table(t)
}

/// `accessibility` (`abm/tables/accessibility.py:15-57`): a table with the
/// land use index and no columns, unless `input_table_list` names one.
pub fn accessibility(p: &mut Pipeline) -> Result<()> {
    let land_use = p.dataframe("land_use")?;
    if p.has_input_table("accessibility")? {
        bail!("reading a precomputed accessibility table from input_table_list is not supported");
    }
    let t = Table::new(
        "accessibility",
        land_use.index_name(),
        land_use.index().to_vec(),
    );
    p.add_table(t)
}

/// `households` (`abm/tables/households.py:20-126`): read the input table,
/// sample it, add `sample_rate`, register the `households` random channel,
/// and create an empty `households_skipped` with the same columns.
pub fn households(p: &mut Pipeline) -> Result<()> {
    let settings = p.config().settings();
    if settings.get("hh_ids").is_some_and(|v| !v.is_null()) {
        bail!("hh_ids (an override household list) is not supported");
    }
    let trace_hh_id = settings.trace_hh_id()?;
    let sample_size = settings.households_sample_size()?;
    let (full, _) = p.read_input_table("households")?;
    let total = full.len() as i64;

    let mut sliced = false;
    let df = match sample_size {
        // households.py:52: tracing one household exclusively.
        Some(1) if trace_hh_id.is_some() => {
            bail!("trace_hh_id with households_sample_size 1 is not supported")
        }
        // households.py:58-91: total > sample size > 0.
        Some(n) if total > n && n > 0 => {
            if trace_hh_id.is_some() {
                bail!(
                    "trace_hh_id with household sampling (the trace-household swap) is not supported"
                );
            }
            let positions = p.rng().sample_households(full.len(), n as usize);
            sliced = true;
            full.take(&positions)
        }
        Some(_) => full,
        // Python would raise comparing an int with None.
        None => bail!("households_sample_size is not set"),
    };
    p.households_sliced = sliced;

    let mut df = df;
    if !df.has("sample_rate") {
        // households.py:98-104: 1 (an int) for a full run, else a float.
        let n = sample_size.expect("set");
        let col = if n == 0 {
            Column::I64(vec![1; df.len()])
        } else {
            Column::F64(vec![n as f64 / total as f64; df.len()])
        };
        df.set("sample_rate", col)?;
    }
    let skipped = {
        let mut s = df.take(&[]);
        crate::pipeline::rename_table(&mut s, "households_skipped");
        s
    };
    p.add_table(df.clone())?;
    // households.py:118: households_skipped = df.iloc[0:0].
    p.add_table(skipped)?;
    p.add_channel("households", &df)?;
    Ok(())
}

/// `persons` (`abm/tables/persons.py:18-75`): read the input table, keep the
/// persons of sampled households, register the `persons` random channel,
/// and check that every person has a household and every household a person.
pub fn persons(p: &mut Pipeline) -> Result<()> {
    let households = p.dataframe("households")?;
    let (df, _) = p.read_input_table("persons")?;
    let hh_col = df
        .column("household_id")?
        .to_i64()
        .ok_or_else(|| Error::new("persons.household_id is not an integer column"))?;
    let mut hh_ids = households.index().to_vec();
    hh_ids.sort_unstable();
    let in_households = |id: &i64| hh_ids.binary_search(id).is_ok();
    let df = if p.households_sliced {
        let keep: Vec<usize> = (0..df.len())
            .filter(|&i| in_households(&hh_col[i]))
            .collect();
        df.take(&keep)
    } else {
        df
    };
    let hh_col = df.column("household_id")?.to_i64().expect("checked above");
    let without = hh_col.iter().filter(|id| !in_households(id)).count();
    if without > 0 {
        bail!("{without} persons with bad household_id");
    }
    let mut with_persons = hh_col.clone();
    with_persons.sort_unstable();
    with_persons.dedup();
    let empty = households
        .index()
        .iter()
        .filter(|id| with_persons.binary_search(id).is_err())
        .count();
    if empty > 0 {
        bail!("{empty} households with no persons");
    }
    p.add_table(df.clone())?;
    p.add_channel("persons", &df)?;
    Ok(())
}

/// `tdd_alts` start and end columns (`abm/tables/time_windows.py:16-29`).
pub fn tdd_alts(p: &Pipeline) -> Result<(Vec<i64>, Vec<i64>)> {
    let f = p
        .config()
        .csv("tour_departure_and_duration_alternatives.csv")?;
    let col = |name: &str| -> Result<Vec<i64>> {
        match f.column(name) {
            Some(crate::pandas_csv::CsvColumn::Int(v)) => Ok(v.clone()),
            Some(other) => bail!(
                "tour_departure_and_duration_alternatives.csv: '{name}' is {}, expected integers",
                other.dtype_name()
            ),
            None => bail!("tour_departure_and_duration_alternatives.csv has no '{name}' column"),
        }
    };
    Ok((col("start")?, col("end")?))
}

/// `person_windows` (`abm/tables/time_windows.py:58-66`,
/// `core/timetable.py:282-322`): one int8 column of zeros per hour from the
/// earliest start minus one to the latest end plus one, named by the hour.
pub fn person_windows(p: &mut Pipeline) -> Result<()> {
    let persons = p.dataframe("persons")?;
    let (start, end) = tdd_alts(p)?;
    let (Some(&lo), Some(&hi)) = (start.iter().min(), end.iter().max()) else {
        bail!("tour_departure_and_duration_alternatives.csv is empty");
    };
    let mut t = Table::new(
        "person_windows",
        persons.index_name(),
        persons.index().to_vec(),
    );
    for w in (lo - 1)..(hi + 2) {
        t.set(&w.to_string(), Column::I8(vec![0; persons.len()]))?;
    }
    p.add_table(t)
}

/// `simple_table_join(left, right, left_on)` (`abm/tables/util.py:6-42`):
/// an inner join of `right` (by its index) onto `left[left_on]`, dropping
/// right columns the left already has. Rows keep the left's order and index.
pub fn simple_table_join(left: &Table, right: &Table, left_on: &str) -> Result<Table> {
    let keys = if left.index_name() == left_on && !left.has(left_on) {
        left.index().to_vec()
    } else {
        left.column(left_on)?
            .to_i64()
            .ok_or_else(|| Error::new(format!("join key '{left_on}' is not an integer column")))?
    };
    let by_id = right.positions_by_id()?;
    let mut left_rows = Vec::with_capacity(keys.len());
    let mut right_rows = Vec::with_capacity(keys.len());
    for (i, k) in keys.iter().enumerate() {
        if let Some(&j) = by_id.get(k) {
            left_rows.push(i);
            right_rows.push(j);
        }
    }
    let mut out = if left_rows.len() == left.len() {
        left.clone()
    } else {
        left.take(&left_rows)
    };
    for c in right.column_names() {
        if left.has(c) {
            continue;
        }
        out.set(c, right.column(c)?.take(&right_rows))?;
    }
    Ok(out)
}

/// `households_merged` (`abm/tables/households.py:130-147`): households
/// joined with land use and accessibility on `home_zone_id`.
pub fn households_merged(p: &mut Pipeline) -> Result<Table> {
    let households = p.dataframe("households")?;
    let land_use = p.dataframe("land_use")?;
    let accessibility = p.dataframe("accessibility")?;
    let h = simple_table_join(&households, &land_use, "home_zone_id")?;
    let mut h = simple_table_join(&h, &accessibility, "home_zone_id")?;
    crate::pipeline::rename_table(&mut h, "households_merged");
    Ok(h)
}

/// `persons_merged` (`abm/tables/persons.py:78-112`): persons joined with
/// households, land use, and accessibility. Fails if the number of persons
/// changes.
pub fn persons_merged(p: &mut Pipeline) -> Result<Table> {
    let persons = p.dataframe("persons")?;
    let households = p.dataframe("households")?;
    let land_use = p.dataframe("land_use")?;
    let accessibility = p.dataframe("accessibility")?;
    let h = simple_table_join(&households, &land_use, "home_zone_id")?;
    let h = simple_table_join(&h, &accessibility, "home_zone_id")?;
    let mut out = simple_table_join(&persons, &h, "household_id")?;
    if p.has_table("disaggregate_accessibility") {
        out = simple_table_join(&out, p.table("disaggregate_accessibility")?, "person_id")?;
    }
    if out.len() != persons.len() {
        bail!("number of persons changed");
    }
    crate::pipeline::rename_table(&mut out, "persons_merged");
    Ok(out)
}

/// `vehicles` (`abm/tables/vehicles.py:15-52`): one row per vehicle a
/// household owns, `households.auto_ownership` rows per household in
/// household order (`:38-39`), numbered from 1 within the household
/// (`groupby("household_id").cumcount() + 1`, `:41`), with the index
/// `vehicle_id = household_id * 10 + vehicle_num` (`:43`). Registers the
/// `vehicles` random channel (`:49`).
///
/// vehicles.py:32-36 falls back to the prototype households during
/// disaggregate accessibility if auto ownership is not initialized.
pub fn vehicles(p: &mut Pipeline) -> Result<()> {
    let mut households = p.dataframe("households")?;
    if !households.has("auto_ownership") && p.has_table("proto_households") {
        households = p.dataframe("proto_households")?;
    }
    if !households.has("auto_ownership") {
        bail!(
            "the vehicles table needs households.auto_ownership; run auto_ownership_simulate first"
        );
    }
    let cars = households
        .column("auto_ownership")?
        .to_i64()
        .ok_or_else(|| Error::new("households.auto_ownership is not an integer column"))?;
    let mut household_id = Vec::new();
    let mut vehicle_num = Vec::new();
    let mut vehicle_id = Vec::new();
    for (&hh, &n) in households.index().iter().zip(&cars) {
        if n < 0 {
            // Index.repeat raises on a negative count.
            bail!("household {hh} has auto_ownership {n}; a negative count cannot be repeated");
        }
        for k in 1..=n {
            household_id.push(hh);
            vehicle_num.push(k);
            // vehicles.py:43; an overflow would wrap silently in NumPy.
            let id = hh
                .checked_mul(10)
                .and_then(|x| x.checked_add(k))
                .ok_or_else(|| {
                    Error::new(format!("vehicle_id of household {hh} overflows int64"))
                })?;
            vehicle_id.push(id);
        }
    }
    let mut t = Table::new("vehicles", "vehicle_id", vehicle_id);
    t.set("household_id", Column::I64(household_id))?;
    t.set("vehicle_num", Column::I64(vehicle_num))?;
    // vehicles.py:47-49
    p.add_table(t.clone())?;
    p.add_channel("vehicles", &t)?;
    Ok(())
}

/// `vehicles_merged` (`abm/tables/vehicles.py:55-70`): vehicles joined with
/// `households_merged` on `household_id`.
pub fn vehicles_merged(p: &mut Pipeline) -> Result<Table> {
    let vehicles = p.dataframe("vehicles")?;
    let households = households_merged(p)?;
    let mut out = simple_table_join(&vehicles, &households, "household_id")?;
    crate::pipeline::rename_table(&mut out, "vehicles_merged");
    Ok(out)
}

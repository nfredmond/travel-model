//! Prototype households, persons and tours, ActivitySim 1.6.0
//! abm/models/disaggregate_accessibility.py:261-330,458-470,551-764.
use std::collections::{BTreeMap, HashMap, HashSet};

use tm_core::rng::RandomState;
use tm_core::table::{Column, Table};

use crate::config::ModelSettings;
use crate::error::{Error, Result, bail};
use crate::pipeline::{Pipeline, rename_table};
use crate::steps::tables::simple_table_join;
use crate::yaml::Value;

use super::{HH, HID, PID, PP, TID, TT};

/// The source decides whether a sample is fractional before converting it
/// to an integer. Python rounds halfway values to the even integer.
pub(super) fn sample_size(s: &ModelSettings, key: &str, zones: usize) -> Result<usize> {
    let Some(value) = s.get(key) else {
        return Ok(0);
    };
    let n = value
        .as_f64()
        .ok_or_else(|| Error::new(format!("{key} must be numeric")))?;
    if !n.is_finite() || n < 0. || n > i32::MAX as f64 {
        bail!("{key} must be a nonnegative finite sample size");
    }
    Ok(if n < 1. {
        (n * zones as f64).round_ties_even()
    } else {
        n.trunc()
    } as usize)
}

fn origins(land: &Table, s: &ModelSettings) -> Result<Vec<i64>> {
    let weight = s.req_str("ORIGIN_WEIGHTING_COLUMN")?;
    let values = land
        .column(&weight)?
        .to_f64()
        .ok_or_else(|| Error::new(format!("Expected numeric {weight}")))?;
    let take = sample_size(s, "ORIGIN_SAMPLE_SIZE", land.len())?;
    let method = s.opt_str("ORIGIN_SAMPLE_METHOD")?;
    let weights: Vec<_> = land
        .index()
        .iter()
        .copied()
        .zip(values)
        .filter(|&(_, v)| v != 0.)
        .collect();
    // The full path includes the zero-weight zones too. Equality with
    // the number of positive zones still triggers replacement sampling.
    let mut ids = if take == 0 || take > weights.len() || method.as_deref() == Some("full") {
        land.index().to_vec()
    } else {
        if let Some(method) = method {
            bail!("The one-zone prototype sampler does not implement {method}");
        }
        let seed = s
            .opt_i64("BASE_RANDOM_SEED")?
            .unwrap_or(0)
            .checked_add(land.len() as i64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| Error::new("Invalid prototype sampling seed"))?;
        let mut rng = RandomState::new(seed);
        let total =
            tm_choice::matrix::pandas_row_sum(&weights.iter().map(|v| v.1).collect::<Vec<_>>());
        if !total.is_finite() || total <= 0. || weights.iter().any(|v| v.1 < 0. || !v.1.is_finite())
        {
            bail!("Invalid prototype sampling weights in {weight}");
        }
        // pandas normalizes the weights first. RandomState.choice then
        // normalizes their cumulative sum and does a right-sided search.
        let mut acc = 0.;
        let mut cdf: Vec<_> = weights
            .iter()
            .map(|(_, w)| {
                acc += w / total;
                acc
            })
            .collect();
        for v in &mut cdf {
            *v /= acc;
        }
        (0..take)
            .map(|_| {
                let u = rng.random_sample();
                weights[cdf.partition_point(|&x| x <= u)].0
            })
            .collect()
    };
    ids.sort_unstable();
    Ok(ids)
}

fn template(p: &Pipeline, settings: &ModelSettings, name: &str) -> Result<Table> {
    let key = name.to_ascii_uppercase();
    let file = settings
        .get("CREATE_TABLES")
        .and_then(|v| v.get(&key))
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(format!("Missing prototype template {key}")))?;
    let csv = p.config().csv(file)?;
    if csv.is_empty() {
        bail!("Empty prototype template {file}");
    }
    let mut table = Table::new(name, "", (0..csv.len() as i64).collect());
    for (col, values) in csv.names.iter().zip(csv.columns) {
        table.set(col, crate::inputs::to_column(values))?;
    }
    Ok(table)
}

pub(super) fn integers(t: &Table, col: &str) -> Result<Vec<i64>> {
    let v = t.column(col)?;
    if !v.dtype().is_integer() {
        bail!("{}.{} must contain integers", t.name(), col);
    }
    v.to_i64()
        .ok_or_else(|| Error::new(format!("Invalid {}.{}", t.name(), col)))
}

fn copy_rows(t: &Table, name: &str, index: Vec<i64>, rows: &[usize]) -> Result<Table> {
    let mut result = Table::new(t.name(), name, index);
    if name == TID {
        result.set(TID, Column::I64(result.index().to_vec()))?;
    }
    for key in t.column_names() {
        result.set(key, t.column(key)?.take(rows))?;
    }
    Ok(result)
}

fn width(ids: &[i64], name: &str) -> Result<usize> {
    if ids.is_empty() || ids.iter().any(|id| *id < 0) {
        bail!("Expected nonnegative prototype {name} values");
    }
    Ok(ids.iter().max().unwrap().to_string().len())
}

fn concatenate(parent: i64, id: i64, digits: usize) -> Result<i64> {
    // The decimal concatenation upstream must fit its int64 output.
    format!("{parent}{id:0digits$}")
        .parse()
        .map_err(|_| Error::new("Prototype ID exceeds int64"))
}

/// Expand the joined template, in household, person, tour, then zone
/// order. The tour ID is its zero-based position before deduplication.
fn expand(p: &Pipeline, s: &ModelSettings, zones: &[i64]) -> Result<[Table; 3]> {
    let h = template(p, s, HH)?;
    let persons = template(p, s, PP)?;
    let tours = template(p, s, TT)?;
    let hh = integers(&h, HID)?;
    let ph = integers(&persons, HID)?;
    let pp = integers(&persons, PID)?;
    let th = integers(&tours, HID)?;
    let tp = integers(&tours, PID)?;
    let hw = width(&hh, HID)?;
    let pw = width(&pp, PID)?;
    let mut people = HashMap::<i64, Vec<usize>>::new();
    let mut trips = HashMap::<(i64, i64), Vec<usize>>::new();
    for (i, &id) in ph.iter().enumerate() {
        people.entry(id).or_default().push(i);
    }
    for (i, &id) in tp.iter().enumerate() {
        trips.entry((th[i], id)).or_default().push(i);
    }
    if hh.iter().any(|id| !people.contains_key(id)) {
        bail!("Unmatched template_household_id in households/persons templates");
    }
    if pp
        .iter()
        .enumerate()
        .any(|(i, &id)| !trips.contains_key(&(ph[i], id)))
    {
        bail!("Unmatched template_household_id in persons/tours templates");
    }
    if hh.iter().collect::<HashSet<_>>().len() != hh.len()
        || ph.iter().zip(&pp).collect::<HashSet<_>>().len() != pp.len()
    {
        bail!("Duplicate prototype household or person key");
    }
    let mut hrows = Vec::new();
    let mut prows = Vec::new();
    let mut trows = Vec::new();
    let mut homes = Vec::new();
    let mut hids = Vec::new();
    let mut pids = Vec::new();
    let mut phids = Vec::new();
    let mut tids = Vec::new();
    let mut tpids = Vec::new();
    let mut thids = Vec::new();
    let mut first = BTreeMap::new();
    for (i, &z) in zones.iter().enumerate() {
        first.entry(z).or_insert(i);
    }
    let mut master = 0usize;
    for (hrow, &hid) in hh.iter().enumerate() {
        for &z in first.keys() {
            homes.push(z);
            hrows.push(hrow);
            hids.push(concatenate(z, hid, hw)?);
        }
        for &person in &people[&hid] {
            let pid = pp[person];
            for &z in first.keys() {
                let parent = concatenate(z, hid, hw)?;
                prows.push(person);
                phids.push(parent);
                pids.push(concatenate(parent, pid, pw)?);
            }
            let mut distinct = Vec::new();
            for &tour in &trips[&(hid, pid)] {
                let row = tours
                    .column_names()
                    .iter()
                    .map(|name| {
                        // Duplicate rows are removed before assigning the
                        // master row's sequence as the tour ID.
                        tours.column(name).map(|v| v.take(&[tour]))
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                if !distinct.contains(&row) {
                    distinct.push(row);
                    for (&z, &offset) in &first {
                        let parent = concatenate(z, hid, hw)?;
                        let key = master
                            .checked_mul(zones.len())
                            .and_then(|v| v.checked_add(offset))
                            .and_then(|v| i64::try_from(v).ok())
                            .ok_or_else(|| Error::new("Prototype tour ID overflow"))?;
                        trows.push(tour);
                        tids.push(key);
                        thids.push(parent);
                        tpids.push(concatenate(parent, pid, pw)?);
                    }
                }
                master += 1;
            }
        }
    }
    let mut h = copy_rows(&h, HID, hids.clone(), &hrows)?;
    h.set(HID, Column::I64(hids.clone()))?;
    h.set("home_zone_id", Column::I64(homes))?;
    h.set("household_serial_no", Column::I64(hids))?;
    let mut persons = copy_rows(&persons, PID, pids.clone(), &prows)?;
    persons.set(HID, Column::I64(phids))?;
    persons.set(PID, Column::I64(pids))?;
    let mut tours = copy_rows(&tours, TID, tids, &trows)?;
    tours.set(HID, Column::I64(thids))?;
    tours.set(PID, Column::I64(tpids))?;
    Ok([h, persons, tours])
}

pub(super) fn build(p: &mut Pipeline, s: &ModelSettings) -> Result<()> {
    let zones = origins(p.table("land_use")?, s)?;
    let tables = if s.opt_bool("FROM_TEMPLATES")?.unwrap_or(false) {
        expand(p, s, &zones)?
    } else {
        super::product::expand(s, &zones)?
    };
    for table in tables {
        p.add_channel(table.name(), &table)?;
        p.add_table(table)?;
    }
    Ok(())
}

/// Column difference in pandas is sorted. The land use join then keeps
/// the original land use column order and sorts the resulting persons by ID.
pub(super) fn merge_persons(p: &mut Pipeline) -> Result<()> {
    let hh = p.table(HH)?;
    let persons = p.table(PP)?;
    let mut cols = hh
        .column_names()
        .iter()
        .filter(|n| !persons.has(n))
        .collect::<Vec<_>>();
    cols.sort();
    let mut extra = Table::new(HH, HID, hh.index().to_vec());
    for col in cols {
        extra.set(col, hh.column(col)?.clone())?;
    }
    let merged = simple_table_join(persons, &extra, HID)?;
    let mut merged = simple_table_join(&merged, p.table("land_use")?, "home_zone_id")?;
    if merged.len() != persons.len() {
        bail!("Prototype persons have unmatched zone or household keys");
    }
    merged.drop(PID)?;
    let mut order: Vec<_> = (0..merged.len()).collect();
    order.sort_by_key(|&r| merged.index()[r]);
    let mut sorted = merged.take(&order);
    rename_table(&mut sorted, "proto_persons_merged");
    p.add_table(sorted)
}

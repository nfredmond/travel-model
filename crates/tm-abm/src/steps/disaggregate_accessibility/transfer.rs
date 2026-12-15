//! ActivitySim 1.6.0, abm/tables/disaggregate_accessibility.py:18-117,
//! 164-320. Transfer household accessibilities to the simulated people.

use crate::config::ModelSettings;
use crate::error::{Error, Result, bail};
use crate::los::SkimKey;
use crate::pipeline::Pipeline;
use crate::steps::tables::persons_merged;
use crate::yaml::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tm_core::table::{Column, Table};

use super::{SCORES, population::integers, read_settings};

const HOME: &str = "home_zone_id";
const NEAREST: &str = "nearest_accessibility_zone_id";
const TABLE: &str = "disaggregate_accessibility";

/// Keep actual matches even if another zone is nearer according to the
/// distance matrix. Look up only the origins missing from the prototype.
/// Limit the temporary distance buffer to one row, including for large
/// regions. The source uses the origin-to-sampled direction.
pub fn find_nearest_accessibility_zone(
    p: &Pipeline,
    people: &Table,
    prototype: &Table,
) -> Result<Table> {
    let settings = read_settings(p)?;
    if settings
        .opt_str("NEAREST_METHOD")?
        .is_some_and(|method| method != "skims")
    {
        bail!("Prototype accessibility needs NEAREST_METHOD: skims");
    }
    let available = integers(prototype, HOME)?
        .into_iter()
        .collect::<BTreeSet<_>>();
    if available.is_empty() {
        bail!("No prototype home zones for accessibility matching");
    }
    let ids = available.iter().copied().collect::<Vec<_>>();
    let origins = integers(people, HOME)?;
    let mut matches = HashMap::new();
    let key = SkimKey::plain("DIST");
    for &zone in &origins {
        if matches.contains_key(&zone) {
            continue;
        }
        let assigned = if available.contains(&zone) {
            zone
        } else {
            let store = p
                .skims()
                .ok_or_else(|| Error::new("Missing distance skim for accessibilities"))?;
            let dist = store.lookup(&vec![zone; ids.len()], &ids, &key)?;
            if dist.iter().any(|d| !d.is_finite()) {
                bail!("Nonfinite DIST for home zone {zone}");
            }
            let mut nearest = 0;
            for j in 1..dist.len() {
                if dist[j] < dist[nearest] {
                    nearest = j;
                }
            }
            // Python's argmin breaks ties using the order of a set. Do not
            // silently pick another zone when that order would be material.
            if dist.iter().filter(|&&v| v == dist[nearest]).count() > 1 {
                bail!(
                    "Equidistant prototype zones for home zone {zone} require a Python set tie break"
                );
            }
            ids[nearest]
        };
        matches.insert(zone, assigned);
    }
    let mut out = people.clone();
    out.set(
        NEAREST,
        Column::I64(origins.iter().map(|id| matches[id]).collect()),
    )?;
    Ok(out)
}

/// Pandas groupby.mean skips missing values and uses compensated sums.
#[derive(Clone, Default)]
struct Mean {
    count: usize,
    sum: f64,
    correction: f64,
}
impl Mean {
    fn push(&mut self, value: f64) {
        if !value.is_nan() {
            let y = value - self.correction;
            let next = self.sum + y;
            self.correction = (next - self.sum) - y;
            self.sum = next;
            self.count += 1;
        }
    }
    fn value(&self) -> f64 {
        if self.count == 0 {
            f64::NAN
        } else {
            self.sum / self.count as f64
        }
    }
}

fn exact_keys(settings: &ModelSettings) -> Result<Vec<String>> {
    let by = settings
        .get("MERGE_ON")
        .and_then(Value::as_map)
        .ok_or_else(|| Error::new("Expected a MERGE_ON mapping"))?;
    if by
        .keys()
        .any(|k| !matches!(k.as_str(), Some("by" | "asof")))
        || by
            .get("asof")
            .is_some_and(|v| v.as_seq().is_none_or(|s| !s.is_empty()))
    {
        bail!("Only exact MERGE_ON.by prototype keys are supported");
    }
    let mut names = Vec::new();
    if let Some(keys) = by.get("by") {
        for value in keys
            .as_seq()
            .ok_or_else(|| Error::new("MERGE_ON.by must be a list"))?
        {
            let key = value
                .as_str()
                .ok_or_else(|| Error::new("Invalid MERGE_ON key"))?;
            if key == HOME {
                continue;
            }
            if key == NEAREST || names.iter().any(|k| k == key) {
                bail!("Duplicate prototype merge key {key}");
            }
            names.push(key.to_owned());
        }
    }
    Ok(names)
}

fn group_columns(table: &Table, zone: &str, keys: &[String]) -> Result<Vec<Vec<i64>>> {
    std::iter::once(zone)
        .chain(keys.iter().map(String::as_str))
        .map(|k| integers(table, k))
        .collect()
}

fn group_key(columns: &[Vec<i64>], i: usize) -> Vec<i64> {
    columns.iter().map(|v| v[i]).collect()
}

/// The join is left-sided. Unmatched people and groups with no valid
/// observations keep missing scores, including missing school access.
pub(crate) fn assign(p: &mut Pipeline) -> Result<()> {
    let settings = read_settings(p)?;
    if p.table(SCORES)?.is_empty() {
        return Ok(());
    }
    let people = persons_merged(p)?;
    let proto = p.table(SCORES)?;
    let keep = match settings.get("KEEP_COLS") {
        None | Some(Value::Null) => proto
            .column_names()
            .iter()
            .filter(|name| name.contains("accessibility"))
            .cloned()
            .collect(),
        Some(_) => settings.str_list("KEEP_COLS")?,
    };
    if keep.iter().all(|name| people.has(name)) {
        return Ok(());
    }
    if keep.iter().collect::<BTreeSet<_>>().len() != keep.len() {
        bail!("Duplicate KEEP_COLS for prototype accessibility");
    }
    let people = if people.has(NEAREST) {
        people
    } else {
        find_nearest_accessibility_zone(p, &people, proto)?
    };
    let keys = exact_keys(&settings)?;
    let right = group_columns(proto, HOME, &keys)?;
    let left = group_columns(&people, NEAREST, &keys)?;
    let values = keep
        .iter()
        .map(|name| {
            proto
                .column(name)?
                .to_f64()
                .ok_or_else(|| Error::new(format!("{name} must be numeric")))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut groups = BTreeMap::new();
    for i in 0..proto.len() {
        let group = groups
            .entry(group_key(&right, i))
            .or_insert_with(|| vec![Mean::default(); keep.len()]);
        for (col, avg) in values.iter().zip(group) {
            avg.push(col[i]);
        }
    }
    let mut out = Table::new(TABLE, people.index_name(), people.index().to_vec());
    let selected = (0..people.len())
        .map(|i| groups.get(&group_key(&left, i)))
        .collect::<Vec<_>>();
    for (j, name) in keep.iter().enumerate() {
        out.set(
            name,
            Column::F64(
                selected
                    .iter()
                    .map(|row| row.map_or(f64::NAN, |v| v[j].value()))
                    .collect(),
            ),
        )?;
    }
    p.add_table(out)
}

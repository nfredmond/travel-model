//! ActivitySim 1.6.0 input tour initialization, pinned 8ca6741c.
//! ActivitySim, Copyright (c) Zephyr Foundation. BSD-3-Clause; see licenses/.
use std::collections::{BTreeMap, HashSet};

use crate::error::{Result, bail};
use crate::pipeline::Pipeline;
use crate::steps::expressions::assign_columns;
use crate::tours::canonical_ids::{TourIndexKind, set_tour_index};
use crate::trips::probabilistic_scheduling::{JoinKey, join_keys};
use tm_core::table::{Column, Table};

/// Patch survey tours using canonical person-based IDs.
/// `abm/models/initialize_tours.py:26-79`. Within a group, cumcount follows
/// input order; concat places mandatory rows before non-mandatory rows.
pub fn patch_tour_ids(p: &Pipeline, tours: &Table) -> Result<Table> {
    let mut group_cols = vec!["person_id", "tour_category", "tour_type"];
    if tours.has("parent_tour_num") {
        group_cols.push("parent_tour_num");
    }
    let keys = group_cols
        .iter()
        .map(|c| {
            let column = tours.column(c)?;
            if column.dtype().is_float() {
                // parent_tour_num only groups rows here. It need not be an
                // integer, because patch_tour_ids passes no parent ID suffix.
                // pandas groups equal floats, coalesces signed zero, and
                // drops NaN keys before cumcount.
                Ok(column
                    .to_f64()
                    .expect("float column")
                    .into_iter()
                    .map(|v| {
                        if v.is_nan() {
                            JoinKey::Missing
                        } else {
                            JoinKey::Str(format!(
                                "{:016x}",
                                if v == 0.0 {
                                    0.0f64.to_bits()
                                } else {
                                    v.to_bits()
                                }
                            ))
                        }
                    })
                    .collect())
            } else {
                join_keys(column, c)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let categories = &keys[1];
    for category in categories {
        if !matches!(category, JoinKey::Str(s) if s == "mandatory" || s == "non_mandatory") {
            bail!(
                "patch_tour_ids: only mandatory and non_mandatory categories are supported upstream"
            );
        }
    }
    // A named input index becomes the first column, even if already tour_id.
    // Unnamed RangeIndex inputs get no legacy_index (:45-47).
    let mut input = Table::new(tours.name(), tours.index_name(), tours.index().to_vec());
    if !tours.index_name().is_empty() {
        if tours.has("legacy_index") {
            bail!("patch_tour_ids: cannot insert legacy_index, already exists");
        }
        input.set("legacy_index", Column::I64(tours.index().to_vec()))?;
    }
    for c in tours.column_names() {
        input.set(c, tours.column(c)?.clone())?;
    }
    let mut counts = BTreeMap::<Vec<JoinKey>, i64>::new();
    let mut nums = Vec::with_capacity(tours.len());
    for i in 0..tours.len() {
        let key = keys.iter().map(|k| k[i].clone()).collect::<Vec<_>>();
        // pandas groupby drops null keys, producing a null ordinal. Canonical
        // conversion then raises, rather than assigning a default tour label.
        if key.contains(&JoinKey::Missing) {
            bail!("patch_tour_ids: null group key gives a null tour_type_num");
        }
        let count = counts.entry(key).or_default();
        *count += 1;
        nums.push(*count);
    }
    input.set("tour_type_num", Column::I64(nums))?;
    let mut parts = Vec::new();
    for category in ["mandatory", "non_mandatory"] {
        let order = categories
            .iter()
            .enumerate()
            .filter_map(|(i, key)| matches!(key, JoinKey::Str(s) if s == category).then_some(i))
            .collect::<Vec<_>>();
        let mut part = input.take(&order);
        set_tour_index(p, &mut part, TourIndexKind::default())?;
        parts.push(part);
    }
    // Upstream numbers each category independently, then concatenates. This
    // deliberately leaves the final global uniqueness check to initialization.
    let mut out = crate::tours::table::concat_rows(&parts[0], &parts[1])?;
    out.drop("tour_type_num")?;
    Ok(out)
}

/// Read, optionally slice and annotate, patch IDs, register the channel, then
/// validate person references (`initialize_tours.py:91-147`).
pub fn initialize_tours(p: &mut Pipeline) -> Result<()> {
    p.dataframe("households")?;
    let persons = p.dataframe("persons")?;
    let (mut tours, _) = p.read_input_table("tours")?;
    let sample = p.config().settings().households_sample_size()?;
    let Some(sample) = sample else {
        bail!("initialize_tours: households_sample_size is null");
    };
    let people: HashSet<_> = persons.index().iter().copied().collect();
    if sample > 0 {
        let person_ids = tours.column("person_id")?.to_i64().ok_or_else(|| {
            crate::error::Error::new("initialize_tours: person_id must be integer")
        })?;
        let keep = person_ids
            .iter()
            .enumerate()
            .filter_map(|(i, id)| people.contains(id).then_some(i))
            .collect::<Vec<_>>();
        tours = tours.take(&keep);
    }
    if p.config().dirs().find("initialize_tours.yaml").is_none() {
        bail!("initialize_tours.yaml is required");
    }
    let raw = p.config().model_settings("initialize_tours.yaml")?;
    let pre = raw.preprocessor("annotate_tours")?.ok_or_else(|| {
        crate::error::Error::new("initialize_tours: annotate_tours is required by assign_columns")
    })?;
    if raw.get("skip_patch_tour_ids").is_some_and(|v| v.is_null()) {
        bail!("initialize_tours: skip_patch_tour_ids cannot be null");
    }
    assign_columns(p, &mut tours, &pre, &[])?;
    // This default is explicit in InitializeToursSettings (:86).
    if !raw.opt_bool("skip_patch_tour_ids")?.unwrap_or(false) {
        tours = patch_tour_ids(p, &tours)?;
    }
    if tours.index_name() != "tour_id" {
        bail!("initialize_tours: tour index must be named tour_id");
    }
    // Upstream stores and registers before validating uniqueness/person IDs.
    p.add_table(tours.clone())?;
    p.add_channel("tours", &tours)?;
    tours.column("household_id")?;
    tours.positions_by_id()?;
    let ids = tours
        .column("person_id")?
        .to_i64()
        .ok_or_else(|| crate::error::Error::new("initialize_tours: person_id must be integer"))?;
    let bad = ids.iter().filter(|id| !people.contains(id)).count();
    if bad > 0 {
        bail!("initialize_tours: {bad} tours with bad person_id");
    }
    Ok(())
}

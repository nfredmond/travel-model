//! ActivitySim 1.6.0, abm/models/disaggregate_accessibility.py:766-end.
//! Work and school use people as choosers, other purposes use tours.
//! Preserve the ordinary sample and mode-logsum draws, then stop before
//! destination choice. This is a household measure in the source model.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use tm_core::table::{Column, Table};

use crate::destination::tour_destination::{self, TourDestinationModel};
use crate::error::{Error, Result, bail};
use crate::location::location_choice::{self, LocationModel};
use crate::location::sample::{DestinationRun, SampleTrace, require_inverse_cdf};
use crate::location::shadow_pricing::ShadowPriceCalculator;
use crate::pipeline::{Pipeline, rename_table};
use crate::tours::table::labels;

use super::population::{integers, sample_size};
use super::{HH, HID, MERGED, PID, PP, SCORES, TT, annotate, read_settings};

const TOUR_STEP: &str = "non_mandatory_tour_destination";
const TOUR_OUTPUT: &str = "non_mandatory_tour_destination_accessibility";

/// Optional trace of actual alternatives, draws and end-of-step offsets.
/// Ordinary runs allocate none of these records.
#[derive(Default)]
pub struct AccessibilityTrace {
    pub sampling: SampleTrace,
    pub offsets: Vec<Table>,
}

fn by_id(ids: Vec<i64>, values: Option<Vec<f64>>) -> Result<HashMap<i64, f64>> {
    let scores =
        values.ok_or_else(|| Error::new("The model did not return accessibility logsums"))?;
    let n = ids.len();
    if n != scores.len() {
        bail!("Expected one logsum for each of {n} observations");
    }
    let keyed = ids.into_iter().zip(scores).collect::<HashMap<_, _>>();
    if keyed.len() != n {
        bail!("Duplicate chooser ID in accessibility results");
    }
    Ok(keyed)
}

fn fixed(
    p: &mut Pipeline,
    step: &str,
    people: &Table,
    n: i64,
    mode: &mut DestinationRun<'_>,
) -> Result<Option<Table>> {
    let mut model = LocationModel::read(p, &format!("{step}.yaml"))?;
    model.settings.sample_size = n;
    model.refuse_unsupported(p)?;
    let mut spc = ShadowPriceCalculator::load(p, &model.settings)?;
    // The source constructs the calculator, then switches shadow pricing
    // off for the prototype even if the regional model uses it.
    spc.use_shadow_pricing = false;
    let filter = model
        .settings
        .chooser_filter_column_name
        .as_deref()
        .ok_or_else(|| Error::new(format!("{step} missing CHOOSER_FILTER_COLUMN_NAME")))?;
    let chosen = location_choice::filter_true(people, filter)?;
    let result = location_choice::evaluate_segments(
        p,
        &model,
        &chosen,
        &spc,
        true,
        &format!("{step}.accessibilities"),
        mode,
    )?;
    if result.chooser_ids.is_empty() {
        return Ok(None);
    }
    let scores = by_id(result.chooser_ids, result.logsums)?;
    let rows: Vec<usize> = (0..people.len())
        .filter(|&i| scores.contains_key(&people.index()[i]))
        .collect();
    let mut out = people.take(&rows);
    rename_table(&mut out, &format!("{step}_accessibility"));
    out.set(
        "logsums",
        Column::F64(out.index().iter().map(|id| scores[id]).collect()),
    )?;
    Ok(Some(out))
}

fn non_mandatory(
    p: &mut Pipeline,
    people: &Table,
    n: i64,
    mode: &mut DestinationRun<'_>,
) -> Result<Option<Table>> {
    let mut model = TourDestinationModel::read(p, &format!("{TOUR_STEP}.yaml"))?;
    model.settings.sample_size = n;
    model.chooser_id_column = PID.into();
    let all = p.table(TT)?;
    let category = labels(all.column("tour_category")?, "tour_category")?;
    let rows = (0..all.len())
        .filter(|&r| category[r].as_deref() == Some("non_mandatory"))
        .collect::<Vec<_>>();
    let tours = all.take(&rows);
    let result = tour_destination::evaluate_segments(
        p,
        &tours,
        people,
        true,
        &model,
        &format!("{TOUR_STEP}.accessibilities"),
        mode,
    )?;
    if result.tour_ids.is_empty() {
        return Ok(None);
    }
    let scores = by_id(result.tour_ids, result.logsums)?;
    let owners = integers(&tours, PID)?;
    let mut matching = HashMap::<i64, Vec<usize>>::new();
    for (row, &id) in owners.iter().enumerate() {
        if scores.contains_key(&tours.index()[row]) {
            matching.entry(id).or_default().push(row);
        }
    }
    // Inner merge on the person ID. Keep the left order and, within
    // each person, the input tour order. The result has a RangeIndex.
    let mut p_rows = Vec::new();
    let mut t_rows = Vec::new();
    for (r, id) in people.index().iter().enumerate() {
        if let Some(found) = matching.get(id) {
            p_rows.extend(std::iter::repeat_n(r, found.len()));
            t_rows.extend(found);
        }
    }
    let mut out = Table::new(TOUR_OUTPUT, "", (0..t_rows.len() as i64).collect());
    out.set(
        PID,
        Column::I64(t_rows.iter().map(|&r| owners[r]).collect()),
    )?;
    for name in people.column_names() {
        out.set(name, people.column(name)?.take(&p_rows))?;
    }
    // Upstream constructs the extra fields from a Python set. Use a
    // deterministic order and compare that group of columns by name.
    for name in tours.column_names() {
        if !out.has(name) {
            out.set(name, tours.column(name)?.take(&t_rows))?;
        }
    }
    out.set(
        "logsums",
        Column::F64(
            t_rows
                .iter()
                .map(|&row| scores[&tours.index()[row]])
                .collect(),
        ),
    )?;
    Ok(Some(out))
}

type HouseholdRows = BTreeMap<i64, Vec<Vec<f64>>>;

/// The pivot is by (household, person), with a column per observed
/// purpose. A second observation in one cell is an error in pandas.pivot.
fn wide(t: &Table) -> Result<(Vec<String>, HouseholdRows)> {
    let households = integers(t, HID)?;
    let values = t
        .column("logsums")?
        .to_f64()
        .ok_or_else(|| Error::new("Expected numeric accessibility logsums"))?;
    let mut rows = HouseholdRows::new();
    if t.name() != TOUR_OUTPUT {
        for (id, score) in households.into_iter().zip(values) {
            rows.entry(id).or_default().push(vec![score]);
        }
        return Ok((vec![t.name().to_owned()], rows));
    }
    let owners = integers(t, PID)?;
    let purposes = labels(t.column("tour_type")?, "tour_type")?;
    let names = purposes
        .iter()
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut cells = BTreeMap::new();
    for (i, purpose) in purposes.iter().enumerate() {
        let Some(label) = purpose.as_ref() else {
            bail!("Missing tour_type in the accessibility pivot");
        };
        let j = names.binary_search(&label).expect("observed purpose");
        let row = cells
            .entry((households[i], owners[i]))
            .or_insert_with(|| vec![None; names.len()]);
        if row[j].replace(values[i]).is_some() {
            bail!("Index contains duplicate entries, cannot reshape accessibility by tour_type");
        }
    }
    for ((hh, _), row) in cells {
        rows.entry(hh)
            .or_default()
            .push(row.into_iter().map(|x| x.unwrap_or(f64::NAN)).collect());
    }
    Ok((
        names.iter().map(|n| format!("{n}_accessibility")).collect(),
        rows,
    ))
}

/// Outer joins preserve every observed household. Different workers,
/// students or nonmandatory participants within a household contribute
/// separate combinations, not an arbitrarily selected first row.
fn combined(people: &Table, results: &[Table]) -> Result<Table> {
    let mut names = Vec::<String>::new();
    let mut joined = HouseholdRows::new();
    if results.is_empty() {
        bail!("No accessibilities to merge");
    }
    for t in results {
        let (fields, mut scores) = wide(t)?;
        let mut next = HouseholdRows::new();
        for (hh, left) in joined {
            let right = scores
                .remove(&hh)
                .unwrap_or_else(|| vec![vec![f64::NAN; fields.len()]]);
            let list = next.entry(hh).or_default();
            for l in &left {
                for r in &right {
                    list.push(l.iter().chain(r).copied().collect());
                }
            }
        }
        for (hh, right) in scores {
            let list = next.entry(hh).or_default();
            for mut row in right {
                let mut all = vec![f64::NAN; names.len()];
                all.append(&mut row);
                list.push(all);
            }
        }
        names.extend(fields);
        joined = next;
    }
    let households = integers(people, HID)?;
    let mut keys = Vec::new();
    let mut rows = Vec::new();
    let mut columns = vec![Vec::new(); names.len()];
    for (i, id) in households.iter().enumerate() {
        if let Some(matches) = joined.get(id) {
            for row in matches {
                keys.push(people.index()[i]);
                rows.push(i);
                for (values, &score) in columns.iter_mut().zip(row) {
                    values.push(score);
                }
            }
        }
    }
    let mut out = Table::new(SCORES, PID, keys);
    out.set(HID, people.column(HID)?.take(&rows))?;
    for (name, values) in names.iter().zip(columns) {
        if out.has(name) || people.has(name) {
            bail!("Duplicate accessibility column {name}");
        }
        out.set(name, Column::F64(values))?;
    }
    for key in people.column_names() {
        if key != HID {
            out.set(key, people.column(key)?.take(&rows))?;
        }
    }
    Ok(out)
}

pub fn compute_disaggregate_accessibility(p: &mut Pipeline) -> Result<()> {
    compute(p, None)
}

/// Use with Pipeline::run_step under the original step name.
pub fn compute_with_trace(p: &mut Pipeline, trace: &mut AccessibilityTrace) -> Result<()> {
    compute(p, Some(trace))
}

fn compute(p: &mut Pipeline, mut trace: Option<&mut AccessibilityTrace>) -> Result<()> {
    let settings = read_settings(p)?;
    require_inverse_cdf(p)?;
    let previous = p.table_names();
    for name in [HH, PP, TT] {
        if p.rng().channel(name).is_none() {
            let table = p.dataframe(name)?;
            p.add_channel(name, &table)?;
        }
    }
    let people = p.table(MERGED)?;
    let mut order: Vec<_> = (0..people.len()).collect();
    order.sort_by_key(|&i| people.index()[i]);
    let people = people.take(&order);
    let n = sample_size(
        &settings,
        "DESTINATION_SAMPLE_SIZE",
        p.table("land_use")?.len(),
    )? as i64;
    let mut mode = DestinationRun::Logsums(trace.as_deref_mut().map(|t| &mut t.sampling));
    let mut results = Vec::new();
    for step in ["workplace_location", "school_location"] {
        if let Some(output) = fixed(p, step, &people, n, &mut mode)? {
            results.push(output);
        }
    }
    if let Some(output) = non_mandatory(p, &people, n, &mut mode)? {
        results.push(output);
    }
    results.push(combined(&people, &results)?);
    if let Some(trace) = trace {
        for name in [HH, PP, TT] {
            let table = p.table(name)?;
            let rng = p
                .rng()
                .channel(name)
                .ok_or_else(|| Error::new(format!("Missing random channel {name}")))?;
            let mut offsets = Table::new(
                &format!("offsets_{name}"),
                table.index_name(),
                table.index().to_vec(),
            );
            let offsets_by_id = table
                .index()
                .iter()
                .map(|&id| {
                    rng.offset(id)
                        .map(|n| n as i64)
                        .ok_or_else(|| Error::new(format!("Missing random offset for {name} {id}")))
                })
                .collect::<Result<Vec<_>>>()?;
            offsets.set("offset", Column::I64(offsets_by_id))?;
            trace.offsets.push(offsets);
        }
    }
    let names = p
        .rng()
        .channel_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for name in names {
        p.drop_channel(&name);
    }
    p.retain_tables(&previous);
    for table in results {
        p.add_table(table)?;
    }
    annotate(p, &settings, "postprocess_proto_tables")
}

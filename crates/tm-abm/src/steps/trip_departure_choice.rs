//! ActivitySim 1.6.0 trip_departure_choice, pinned 8ca6741c.
//! Sources: abm/models/trip_departure_choice.py:48-630.
//! ActivitySim, Copyright (c) Zephyr Foundation. BSD-3-Clause; see licenses/.
use super::trip_scheduling_choice::support::{self, TimingBatch, flags, ints};
use crate::error::{Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::pipeline::{Pipeline, table_from_frame};
use std::collections::BTreeMap;
use tm_core::table::{Column, Table};
use tm_expr::Frame;

/// The module constant read by generate_tour_leg_id (:48-54). The workflow
/// writes a FUNCTION attribute (:575), which does not change this constant.
const MAX_TOUR_ID: i64 = 1_000_000_000;
pub fn run(p: &mut Pipeline) -> Result<Vec<TimingBatch>> {
    let raw = p.config().model_settings("trip_departure_choice.yaml")?;
    support::validate_keys(&raw, true)?;
    let training = p
        .config()
        .settings()
        .get("chunk_training_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("disabled");
    if !["disabled", "explicit"].contains(&training) {
        bail!(
            "trip_departure_choice: adaptive chunk mode {training:?} is not ported; use disabled or explicit"
        );
    }
    let file = raw
        .opt_str("SPECIFICATION")?
        .unwrap_or_else(|| "trip_departure_choice.csv".into());
    let trips = p.dataframe("trips")?;
    let tours = p.dataframe("tours")?;
    if trips.is_empty() {
        bail!("trip_departure_choice: empty trips (upstream NaN tour maximum)");
    }
    if trips.has("depart") {
        bail!("trip_departure_choice: existing depart column would duplicate upstream output");
    }
    let mut merged = crate::steps::tables::simple_table_join(&trips, &tours, "tour_id")?;
    if merged.len() != trips.len() {
        bail!("trip_departure_choice: trips with missing tours");
    }
    let tids = ints(&merged, "tour_id")?;
    let ob = flags(&merged, "outbound")?;
    let mut legrows = BTreeMap::<(i64, bool), Vec<usize>>::new();
    for i in 0..merged.len() {
        legrows.entry((tids[i], ob[i])).or_default().push(i);
    }
    let mut legids = legrows
        .keys()
        .map(|&(id, dir)| id + if dir { MAX_TOUR_ID } else { 2 * MAX_TOUR_ID })
        .collect::<Vec<_>>();
    let legtable = Table::new("tour_legs", "tour_leg_id", legids.clone());
    p.add_channel("tour_legs", &legtable)?;
    let mut chunks = BTreeMap::new();
    let mut next = 0;
    let chunkids = tids
        .iter()
        .map(|id| {
            *chunks.entry(*id).or_insert_with(|| {
                let v = next;
                next += 1;
                v
            })
        })
        .collect();
    merged.set("chunk_id", Column::I64(chunkids))?;
    let mut locals = mapping_names(&raw.constants()?)
        .into_iter()
        .collect::<Vec<_>>();
    locals.push((
        "od_skims".into(),
        skim_wrapper("origin", "destination", None, None),
    ));
    locals.push((
        "do_skims".into(),
        skim_wrapper("destination", "origin", None, None),
    ));
    support::preprocess_key(p, &mut merged, &raw, "PREPROCESSOR", &locals)?;
    let mut order = (0..merged.len()).collect::<Vec<_>>();
    order.sort_by_key(|&i| merged.index()[i]);
    merged = merged.take(&order);
    let tids = ints(&merged, "tour_id")?;
    let ob = flags(&merged, "outbound")?;
    let nums = ints(&merged, "trip_num")?;
    let counts = ints(&merged, "trip_count")?;
    let out = ints(&merged, "outbound_duration")?;
    let inp = ints(&merged, "inbound_duration")?;
    let start = ints(&merged, "start")?;
    let end = ints(&merged, "end")?;
    let duration = (0..merged.len())
        .map(|i| if ob[i] { out[i] } else { inp[i] })
        .collect::<Vec<_>>();
    merged.set("trip_duration", Column::I64(duration.clone()))?;
    let mut depart = vec![-1; merged.len()];
    let mut side = BTreeMap::<(bool, i64), Vec<usize>>::new();
    for i in 0..merged.len() {
        if nums[i] == 1 {
            depart[i] = if ob[i] { start[i] } else { end[i] - inp[i] };
        }
        if nums[i] == counts[i] {
            depart[i] = if ob[i] { start[i] + out[i] } else { end[i] };
        }
        if nums[i] != 1 && nums[i] != counts[i] {
            side.entry((ob[i], tids[i])).or_default().push(i);
        }
    }
    let mut batches = Vec::new();
    let mut stops = vec![0; merged.len()];
    // pandas groupby(outbound) evaluates False before True (:490-491).
    for direction in [false, true] {
        let legs = side
            .iter()
            .filter(|((dir, _), _)| *dir == direction)
            .collect::<Vec<_>>();
        if legs.is_empty() {
            continue;
        }
        let rows = legs
            .iter()
            .flat_map(|(_, v)| v.iter().copied())
            .collect::<Vec<_>>();
        let mut altrows = Vec::new();
        let mut altdur = Vec::new();
        for &i in &rows {
            if duration[i] < 0 {
                bail!("trip_departure_choice: negative duration");
            }
            for d in 0..=duration[i] {
                altrows.push(i);
                altdur.push(d);
            }
        }
        let mut alternatives = Table::new(
            "alternatives",
            "trip_id",
            altrows.iter().map(|&i| merged.index()[i]).collect(),
        );
        alternatives.set("stop_time_duration", Column::I64(altdur.clone()))?;
        support::preprocess_key(p, &mut alternatives, &raw, "alts_preprocessor", &[])?;
        let ch = merged.take(&rows);
        let joined = crate::location::frames::join_sampled_alternatives(
            &Frame::from_table(&alternatives),
            &Frame::from_table(&ch),
        )?;
        // choose_tour_leg_pattern supplies no model constants or skim locals (:250-261).
        let utility = support::utility(
            p,
            &file,
            if direction { "outbound" } else { "inbound" },
            &table_from_frame("interaction", &joined)?,
            &[],
        )?;
        let by_trip = altrows
            .iter()
            .zip(&altdur)
            .zip(&utility)
            .map(|((&i, &d), &u)| ((i, d), u))
            .collect::<BTreeMap<_, _>>();
        let mut groups = Vec::new();
        let mut patterns = Vec::new();
        let mut ids = Vec::new();
        for ((_, tid), rows) in &legs {
            let n = counts[rows[0]] - 1;
            if n <= 0 {
                bail!("invalid trip count");
            }
            let mut pat = support::compositions(duration[rows[0]], n as usize);
            // groupby(pattern_id) orders STRINGS, so 10 sorts before 2 (:294).
            pat.sort_by_key(|v| v.iter().map(i64::to_string).collect::<Vec<_>>().join("_"));
            let sums = pat
                .iter()
                .map(|v| {
                    // pandas groupby sum uses compensated summation, in trip-number order.
                    let mut terms = rows
                        .iter()
                        .map(|&i| (nums[i], by_trip[&(i, v[(nums[i] - 1) as usize])]))
                        .collect::<Vec<_>>();
                    terms.sort_by_key(|v| v.0);
                    let mut sum = 0.0;
                    let mut correction = 0.0;
                    for (_, x) in terms {
                        // groupby.sum skips NaN, including all-NaN groups (:292-294).
                        if x.is_nan() {
                            continue;
                        }
                        let y = x - correction;
                        let t = sum + y;
                        correction = (t - sum) - y;
                        sum = t;
                    }
                    sum
                })
                .collect::<Vec<_>>();
            ids.push(
                *tid + if direction {
                    MAX_TOUR_ID
                } else {
                    2 * MAX_TOUR_ID
                },
            );
            groups.push(sums);
            patterns.push(pat);
        }
        let batch = support::choose(p, &ids, &groups, "tour_leg_id", "trip_departure_choice")?;
        for (j, (_, rows)) in legs.iter().enumerate() {
            let pat = &patterns[j][batch.choices[j]];
            for &i in rows.iter() {
                stops[i] = pat[(nums[i] - 1) as usize];
            }
        }
        batches.push(batch);
    }
    if !side.is_empty() {
        // :521 has an unassigned sort_values call. Cumsum uses trip-ID order.
        let mut totals = BTreeMap::<(i64, bool), i64>::new();
        for i in 0..merged.len() {
            if nums[i] == 1 {
                stops[i] = depart[i];
            }
            let total = totals.entry((tids[i], ob[i])).or_default();
            *total += stops[i];
            if nums[i] != counts[i] {
                depart[i] = *total;
            }
        }
    }
    let by_id = merged
        .index()
        .iter()
        .copied()
        .zip(depart)
        .collect::<BTreeMap<_, _>>();
    let mut result = trips.clone();
    result.set(
        "depart",
        Column::I64(trips.index().iter().map(|id| by_id[id]).collect()),
    )?;
    p.add_table(result)?;
    support::annotations(p, &raw, &[])?;
    legids.clear();
    Ok(batches)
}
pub fn trip_departure_choice(p: &mut Pipeline) -> Result<()> {
    run(p).map(|_| ())
}

//! ActivitySim 1.6.0 trip_scheduling_choice, pinned 8ca6741c.
//! Sources: abm/models/trip_scheduling_choice.py:47-481.
//! ActivitySim, Copyright (c) Zephyr Foundation. BSD-3-Clause; see licenses/.
pub mod support;
use crate::error::{Error, Result, bail};
use crate::host::skim_wrapper;
use crate::pipeline::{Pipeline, table_from_frame};
use std::collections::BTreeMap;
use support::{TimingBatch, flags, ints};
use tm_core::table::{Column, Table};
use tm_expr::{Frame, Value};

/// Run the registered workflow and return diagnostics in actual draw order.
pub fn run(p: &mut Pipeline) -> Result<Vec<TimingBatch>> {
    run_impl(p, true)
}
fn run_impl(p: &mut Pipeline, diagnostics: bool) -> Result<Vec<TimingBatch>> {
    let raw = p.config().model_settings("trip_scheduling_choice.yaml")?;
    support::validate_keys(&raw, false)?;
    let file = raw.req_str("SPEC")?;
    support::validate_segment(p, &file, "stage_one")?;
    let trips = p.dataframe("trips")?;
    let mut tours = p.dataframe("tours")?;
    if tours.is_empty() {
        bail!("trip_scheduling_choice: empty tours (upstream NaN maximum)");
    }
    tours.positions_by_id()?;
    let tids = ints(&trips, "tour_id")?;
    let ob = flags(&trips, "outbound")?;
    let nums = ints(&trips, "trip_num")?;
    let origins = ints(&trips, "origin")?;
    let dests = ints(&trips, "destination")?;
    let mut legs = BTreeMap::<(i64, bool), Vec<usize>>::new();
    for i in 0..trips.len() {
        legs.entry((tids[i], ob[i])).or_default().push(i);
    }
    let mut counts = [Vec::new(), Vec::new()];
    let mut last = Vec::new();
    let mut first = Vec::new();
    for id in tours.index() {
        for (j, dir) in [true, false].iter().enumerate() {
            let leg = legs.get(&(*id, *dir)).ok_or_else(|| {
                Error::new(format!(
                    "tour {id} has no {} trips",
                    if *dir { "outbound" } else { "inbound" }
                ))
            })?;
            counts[j].push(leg.len() as i64 - 1);
        }
        let out = legs.get(&(*id, true)).expect("checked");
        let inp = legs.get(&(*id, false)).expect("checked");
        // idxmax/idxmin keep the first tied row, not trip-ID order (:413-418).
        let mut a = out[0];
        for &i in out {
            if nums[i] > nums[a] {
                a = i;
            }
        }
        let mut b = inp[0];
        for &i in inp {
            if nums[i] < nums[b] {
                b = i;
            }
        }
        last.push(origins[a]);
        first.push(dests[b]);
    }
    tours.set("num_outbound_stops", Column::I64(counts[0].clone()))?;
    tours.set("num_inbound_stops", Column::I64(counts[1].clone()))?;
    tours.set("last_outbound_stop", Column::I64(last))?;
    tours.set("last_inbound_stop", Column::I64(first))?;
    // Unlike departure, scheduling does not inject model CONSTANTS (:442-452).
    let locals = vec![
        (
            "od_skims".into(),
            skim_wrapper("origin", "destination", None, None),
        ),
        (
            "do_skims".into(),
            skim_wrapper("destination", "origin", None, None),
        ),
        (
            "obib_skims".into(),
            skim_wrapper("last_outbound_stop", "last_inbound_stop", None, None),
        ),
        ("orig_col_name".into(), Value::str("origin")),
        ("dest_col_name".into(), Value::str("destination")),
        ("timeframe".into(), Value::str("timeless_directional")),
    ];
    support::preprocess_key(p, &mut tours, &raw, "preprocessor", &locals)?;
    // trip_scheduling_choice.py:237: int8 cast wraps, matching NumPy.
    let numeric_duration = tours
        .column("duration")?
        .to_f64()
        .ok_or_else(|| Error::new("duration must be numeric"))?;
    if numeric_duration.iter().any(|v| !v.is_finite()) {
        bail!("duration cannot be nonfinite");
    }
    let duration = numeric_duration
        .iter()
        .map(|&v| v as i64 as i8)
        .collect::<Vec<_>>();
    if duration.iter().any(|&v| v < 0) {
        bail!("trip_scheduling_choice: negative int8 duration");
    }
    tours.set("duration", Column::I8(duration.clone()))?;
    let out = ints(&tours, "num_outbound_stops")?;
    let inp = ints(&tours, "num_inbound_stops")?;
    tours.set(
        "has_outbound_stops",
        Column::Bool(out.iter().map(|&n| n >= 1).collect()),
    )?;
    tours.set(
        "has_inbound_stops",
        Column::Bool(inp.iter().map(|&n| n >= 1).collect()),
    )?;
    let mut main = duration.clone();
    let mut outgoing = vec![0i8; tours.len()];
    let mut incoming = outgoing.clone();
    let indirect = (0..tours.len())
        .filter(|&i| out[i] >= 1 || inp[i] >= 1)
        .collect::<Vec<_>>();
    tours.set(
        "num_alts",
        Column::I64(
            (0..tours.len())
                .map(|i| {
                    let d = i64::from(duration[i]);
                    match (out[i] >= 1, inp[i] >= 1) {
                        (false, false) => 1,
                        (true, true) => (d + 1) * (d + 2) / 2,
                        _ => d + 1,
                    }
                })
                .collect(),
        ),
    )?;
    let training = p
        .config()
        .settings()
        .get("chunk_training_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("disabled");
    let explicit = match training {
        "explicit" => raw.opt_f64("explicit_chunk")?.unwrap_or(0.0),
        "disabled" => 0.0,
        other => bail!(
            "trip_scheduling_choice: adaptive chunk mode {other:?} is not ported; use disabled or explicit"
        ),
    };
    if !explicit.is_finite() || explicit < 0.0 {
        bail!("explicit_chunk must be finite and nonnegative");
    }
    let chunk = if explicit == 0.0 {
        indirect.len().max(1)
    } else if explicit < 1.0 {
        (explicit * indirect.len() as f64).ceil() as usize
    } else {
        explicit as usize
    };
    let mut batches = Vec::new();
    for rows in indirect.chunks(chunk.max(1)) {
        let mut rows = rows.to_vec();
        rows.sort_by_key(|&i| tours.index()[i]);
        let ch = tours.take(&rows);
        let mut alternatives = Vec::<(i64, i64, Vec<i64>)>::new();
        let mut schedule_id = 0;
        // :79-83 concatenate no-stop, one-way, two-way classes before assigning IDs.
        for class in [1, 2] {
            for &i in &rows {
                let stops = i32::from(out[i] >= 1) + i32::from(inp[i] >= 1);
                if stops != class {
                    continue;
                }
                let patterns = if stops == 1 {
                    support::compositions(duration[i] as i64, 2)
                        .into_iter()
                        .map(|v| {
                            if out[i] >= 1 {
                                vec![v[0], v[1], 0]
                            } else {
                                vec![v[0], 0, v[1]]
                            }
                        })
                        .collect::<Vec<_>>()
                } else {
                    support::compositions(duration[i] as i64, 3)
                };
                for pat in patterns {
                    schedule_id += 1;
                    alternatives.push((tours.index()[i], schedule_id, pat));
                }
            }
        }
        alternatives.sort_by_key(|(id, sid, _)| (*id, *sid));
        let mut alts = Table::new(
            "schedules",
            "tour_id",
            alternatives.iter().map(|v| v.0).collect(),
        );
        alts.set(
            "schedule_id",
            Column::I64(alternatives.iter().map(|v| v.1).collect()),
        )?;
        for (j, name) in ["main_leg_duration", "outbound_duration", "inbound_duration"]
            .iter()
            .enumerate()
        {
            alts.set(
                name,
                Column::I64(alternatives.iter().map(|v| v.2[j]).collect()),
            )?;
        }
        support::preprocess_key(p, &mut alts, &raw, "alts_preprocessor", &locals)?;
        let joined = crate::location::frames::join_sampled_alternatives(
            &Frame::from_table(&alts),
            &Frame::from_table(&ch),
        )?;
        let joined = table_from_frame("interaction", &joined)?;
        let u = support::utility(p, &file, "stage_one", &joined, &locals)?;
        let mut groups = Vec::new();
        let mut offsets = Vec::new();
        let mut at = 0;
        for id in ch.index() {
            let start = at;
            while at < alternatives.len() && alternatives[at].0 == *id {
                at += 1;
            }
            offsets.push(start);
            groups.push(u[start..at].to_vec());
        }
        let batch = support::choose(p, ch.index(), &groups, "tour_id", "trip_scheduling_choice")?;
        for (j, &i) in rows.iter().enumerate() {
            let pat = &alternatives[offsets[j] + batch.choices[j]].2;
            main[i] = pat[0] as i8;
            outgoing[i] = pat[1] as i8;
            incoming[i] = pat[2] as i8;
        }
        if diagnostics {
            batches.push(batch);
        }
    }
    for (name, col) in [
        ("main_leg_duration", main),
        ("inbound_duration", incoming),
        ("outbound_duration", outgoing),
    ] {
        tours.set(name, Column::I8(col))?;
    }
    for name in [
        "num_outbound_stops",
        "num_inbound_stops",
        "last_outbound_stop",
        "last_inbound_stop",
        "num_alts",
    ] {
        if tours.has(name) {
            tours.drop(name)?;
        }
    }
    p.add_table(tours)?;
    support::annotations(p, &raw, &locals)?;
    Ok(batches)
}
pub fn trip_scheduling_choice(p: &mut Pipeline) -> Result<()> {
    run_impl(p, false).map(|_| ())
}

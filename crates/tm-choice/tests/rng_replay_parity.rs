//! Replay of every random-number request recorded in the `prototype_mtc`
//! trace with `tm_core::rng::Random`.
//!
//! For each step: base seed 0, `begin_step(step)`, then each channel the step
//! draws from is registered with the row IDs of its table in the checkpoints
//! before and after the step (`checkpoint_in` and `checkpoint_out` in the
//! step's index). Row seeds depend only on the row ID, and ActivitySim never
//! removes IDs from a channel within a step, so a channel holding every ID
//! the table had at either end of the step seeds every row the same way.
//! One exception: `joint_tour_participation` registers its channel with the
//! participation *candidates* (`abm/models/joint_tour_participation.py:383`),
//! and candidates who do not join a tour never reach a checkpoint. For that
//! channel the candidate IDs are taken from the recorded `eval_mnl` choosers
//! table of the step (index `participant_id`).
//!
//! Requests are then replayed in call order, so offsets advance as they did
//! upstream. Before each request the row seed and offset of every row are
//! compared with the recorded ones; after it, the values.

mod common;

use std::collections::BTreeSet;

use common::bit_identical;
use common::{CASE, SOURCE, Step, index_count, steps};
use tm_core::rng::{Param, Random, StreamError};
use tm_parity::{compare_exact, compare_f64, compare_f64_bitwise, ledger, tolerances};

/// Channel name to (checkpoint table, index column).
fn table_of(channel: &str) -> (&'static str, &'static str) {
    match channel {
        "households" => ("households", "household_id"),
        "persons" => ("persons", "person_id"),
        "tours" => ("tours", "tour_id"),
        "joint_tour_participants" => ("joint_tour_participants", "participant_id"),
        "trips" => ("trips", "trip_id"),
        other => panic!("unexpected channel {other}"),
    }
}

/// IDs of a channel's table in the checkpoints around a step, in-then-out
/// order, without repeats.
fn checkpoint_ids(step: &Step, channel: &str) -> Vec<i64> {
    let (table, id_col) = table_of(channel);
    let mut seen = BTreeSet::new();
    let mut ids = Vec::new();
    for side in ["checkpoint_in", "checkpoint_out"] {
        if let Some(rel) = step.index[side][table].as_str() {
            let f = tm_parity::parquet::read(&format!("{}/{rel}", common::TRACE));
            for id in f.i64(id_col) {
                if seen.insert(id) {
                    ids.push(id);
                }
            }
        }
    }
    if channel == "joint_tour_participants" {
        // The candidates: the choosers of the step's simulate call.
        for call in step.calls_of("eval_utilities") {
            let f = step.frame(call["choosers"].as_str().unwrap());
            if f.index_cols == [id_col] {
                for id in f.index() {
                    if seen.insert(id) {
                        ids.push(id);
                    }
                }
            }
        }
    }
    ids
}

#[test]
fn random_requests_replay_bit_for_bit() {
    let mut uni_got = Vec::new();
    let mut uni_want = Vec::new();
    let mut norm_got = Vec::new();
    let mut norm_want = Vec::new();
    let mut state_got: Vec<i64> = Vec::new();
    let mut state_want: Vec<i64> = Vec::new();
    let mut replayed = 0;
    let mut unreplayable: Vec<String> = Vec::new();
    let mut uniform_calls = 0;
    let mut normal_calls = 0;

    for step in steps() {
        let rng_calls = step.calls_of("rng");
        if rng_calls.is_empty() {
            continue;
        }
        let mut rng = Random::new();
        rng.set_base_seed(0).unwrap();
        rng.begin_step(step.name()).unwrap();
        let channels: BTreeSet<&str> = rng_calls
            .iter()
            .map(|c| c["channel"].as_str().unwrap())
            .collect();
        for ch in &channels {
            rng.add_channel(ch, &checkpoint_ids(step, ch)).unwrap();
        }

        for call in rng_calls {
            let channel = call["channel"].as_str().unwrap();
            assert_eq!(call["step"].as_str().unwrap(), step.name());
            let (ids, want) = step.rng_call_values(call);
            let r = step.rng();
            let rows = &r.by_call[&call["id"].as_i64().unwrap()];

            // Seeds and offsets before the draw, one per row.
            let chan = rng.channel(channel).unwrap();
            let missing: Vec<i64> = ids
                .iter()
                .copied()
                .filter(|&id| chan.row_seed(id).is_none())
                .collect();
            if !missing.is_empty() {
                unreplayable.push(format!(
                    "{} call {} ({} {}): {} of {} row IDs are in neither checkpoint, first {:?}",
                    step.dir,
                    call["id"],
                    call["method"],
                    channel,
                    missing.len(),
                    ids.len(),
                    &missing[..missing.len().min(5)]
                ));
                continue;
            }
            for &i in rows.iter().filter(|&&i| r.k[i] == 0) {
                let id = r.row_id[i];
                state_got.push(i64::from(chan.row_seed(id).unwrap()));
                state_want.push(r.row_seed[i]);
                state_got.push(chan.offset(id).unwrap() as i64);
                state_want.push(r.offset_before[i]);
            }

            let method = call["method"].as_str().unwrap();
            let got: Result<Vec<f64>, StreamError> = match method {
                "random_for_df" => {
                    let n = call["n"].as_u64().unwrap() as usize;
                    uniform_calls += 1;
                    rng.random_for_ids(channel, &ids, n)
                }
                "normal_for_df" => {
                    assert_eq!(call["lognormal"], false);
                    let mu = call["mu"].as_f64().expect("scalar mu");
                    let sigma = call["sigma"].as_f64().expect("scalar sigma");
                    let size = call["size"].as_u64().map(|s| s as usize);
                    normal_calls += 1;
                    rng.normal_for_ids(channel, &ids, Param::Scalar(mu), Param::Scalar(sigma), size)
                }
                other => panic!("no replay for {other}"),
            };
            let got = got.unwrap();
            assert_eq!(got.len(), want.len(), "call {}", call["id"]);
            if method == "random_for_df" {
                uni_got.extend(got);
                uni_want.extend(want);
            } else {
                norm_got.extend(got);
                norm_want.extend(want);
            }
            replayed += 1;
        }
        rng.end_step(step.name()).unwrap();
    }
    let total = index_count("rng");
    println!(
        "rng replay: {replayed} of {total} requests replayed ({uniform_calls} uniform, {normal_calls} normal); not replayable: {unreplayable:#?}"
    );

    let note_missing = if unreplayable.is_empty() {
        "none".to_string()
    } else {
        unreplayable.join("; ")
    };
    let cmp = compare_exact(&state_got, &state_want);
    ledger::check(
        SOURCE,
        "Random streams: row seeds and offsets before each request",
        CASE,
        &cmp,
        &format!(
            "{replayed} of {total} requests; channels registered from the checkpoint tables before and after each step, plus the recorded joint tour participation candidates; not replayable: {note_missing}"
        ),
    );
    let cmp = compare_f64_bitwise(&uni_got, &uni_want);
    ledger::check(
        SOURCE,
        "Random streams: uniform requests replayed",
        CASE,
        &cmp,
        &format!("{uniform_calls} random_for_df requests, bit for bit"),
    );
    // Normal draws pass through ln and sqrt in the polar method, where math
    // libraries differ in the last bit; the plan's criterion is 1e-14
    // relative (tolerances::NORMAL_DRAWS). With mu 0 the value is the term.
    let cmp = compare_f64(&norm_got, &norm_want, tolerances::NORMAL_DRAWS);
    let note = format!(
        "{normal_calls} normal_for_df requests (mu 0, sigma 1); {} of {} draws bit-identical",
        bit_identical(&norm_got, &norm_want),
        norm_got.len()
    );
    println!("normal draws: {note}; max rel {:e}", cmp.max_rel_err);
    ledger::check(
        SOURCE,
        "Random streams: normal requests replayed",
        CASE,
        &cmp,
        &note,
    );
    assert!(
        unreplayable.is_empty(),
        "requests that the checkpoints cannot replay: {unreplayable:#?}"
    );
    assert_eq!(replayed, total);
}

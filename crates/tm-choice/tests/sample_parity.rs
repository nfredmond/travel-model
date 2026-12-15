//! Parity of inverse-CDF sampling and the choice among sampled alternatives
//! against every recorded call in the `prototype_mtc` trace.

mod common;

use common::{
    CASE, SOURCE, Step, arg, bit_identical, bit_identical_f32, count_calls, index_count, steps,
    steps_with,
};
use serde_json::Value;
use tm_choice::MatrixRef;
use tm_choice::sample::{self, SampleDraws};
use tm_choice::sampled_choice::{self, SampledChoiceOptions};
use tm_core::table::DType;
use tm_parity::{compare_exact, compare_f64, compare_f64_bitwise, ledger, tolerances};

const SKIP_FAILED_CHOICES: bool = true;

/// `make_sample_choices` from the recorded probabilities and uniforms.
fn replay_sample_choices(step: &Step, call: &Value) -> SampleDraws {
    let id = call["id"].as_i64().unwrap();
    let probs = step.call_frame(call, "probs");
    let (p, rows, cols) = probs.matrix();
    let chooser_ids = probs.index();
    let alt_ids: Vec<i64> = call["alternative_ids"]
        .as_array()
        .expect("alternative IDs recorded")
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    let sample_size = call["sample_size"].as_u64().unwrap() as usize;
    // make_sample_choices gets the same allow_zero_probs as the sibling
    // utils_to_probs (both from _interaction_sample's argument).
    let u2p = step.siblings(call, "utils_to_probs");
    assert_eq!(u2p.len(), 1);
    let allow_zero_probs = arg(u2p[0], "allow_zero_probs", false);
    let rng = step.children(id, "rng");
    assert_eq!(rng.len(), 1, "one draw per sample_choices call");
    let (rng_ids, rands) = step.rng_call_values(rng[0]);
    let m = MatrixRef::new(&p, rows, cols).unwrap();
    let kept: Vec<i64> = if allow_zero_probs {
        let zero = sample::zero_prob_rows(m);
        chooser_ids
            .iter()
            .zip(&zero)
            .filter(|(_, z)| !**z)
            .map(|(&c, _)| c)
            .collect()
    } else {
        chooser_ids.clone()
    };
    assert_eq!(rng_ids, kept, "uniforms were drawn for the kept choosers");
    sample::make_sample_choices(
        m,
        &chooser_ids,
        &alt_ids,
        sample_size,
        &rands,
        allow_zero_probs,
    )
    .unwrap()
}

#[test]
fn sampling_every_recorded_call() {
    let mut alt_got: Vec<i64> = Vec::new();
    let mut alt_want: Vec<i64> = Vec::new();
    let mut prob_got: Vec<f32> = Vec::new();
    let mut prob_want: Vec<f32> = Vec::new();
    let mut rand_got: Vec<f64> = Vec::new();
    let mut rand_want: Vec<f64> = Vec::new();
    let mut fin_got: Vec<i64> = Vec::new();
    let mut fin_want: Vec<i64> = Vec::new();
    let mut fin_prob_got: Vec<f32> = Vec::new();
    let mut fin_prob_want: Vec<f32> = Vec::new();
    let mut order_got: Vec<i64> = Vec::new();
    let mut order_want: Vec<i64> = Vec::new();
    let mut order_checked = 0;
    let mut order_unchecked: Vec<String> = Vec::new();
    let mut calls = 0;
    let mut finals = 0;

    for step in steps() {
        for call in step.calls_of("sample_choices") {
            let draws = replay_sample_choices(step, call);
            let alt_col = call["alt_col_name"].as_str().unwrap();
            let rec = step.call_frame(call, "choices");
            assert_eq!(rec.dtype(alt_col), DType::I32);
            assert_eq!(rec.dtype("prob"), DType::F32);
            let chooser_col = rec.names.last().unwrap().clone();
            // Draw rows: chooser, alternative.
            for (&c, &a) in draws.chooser_ids.iter().zip(&draws.alternatives) {
                alt_got.push(c);
                alt_got.push(i64::from(a));
            }
            for (c, a) in rec.i64(&chooser_col).into_iter().zip(rec.i64(alt_col)) {
                alt_want.push(c);
                alt_want.push(a);
            }
            prob_got.extend(&draws.probs);
            prob_want.extend(rec.f32("prob"));
            rand_got.extend(&draws.rands);
            rand_want.extend(rec.f64("rand"));
            calls += 1;

            // Final sample of the enclosing _interaction_sample call.
            let parent = step.call(call["parent"].as_i64().unwrap());
            assert_eq!(parent["kind"], "interaction_sample");
            let sample = sample::collapse_duplicates(&draws);
            let fin = step.call_frame(parent, "sample");
            assert_eq!(fin.dtype("pick_count"), DType::U32);
            assert_eq!(fin.dtype("prob"), DType::F32);
            for i in 0..sample.len() {
                fin_got.extend([
                    sample.chooser_ids[i],
                    i64::from(sample.alternatives[i]),
                    i64::from(sample.pick_counts[i]),
                ]);
            }
            let (idx, alts, picks) = (fin.index(), fin.i64(alt_col), fin.i64("pick_count"));
            for i in 0..idx.len() {
                fin_want.extend([idx[i], alts[i], picks[i]]);
            }
            fin_prob_got.extend(&sample.probs);
            fin_prob_want.extend(fin.f32("prob"));
            finals += 1;

            // Ordering: interaction_sample sorts the sample by chooser, then
            // alternative. The next interaction_sample_simulate in the step
            // joins that sorted sample to the choosers, so its interaction
            // table shows the order.
            match next_simulate_rows(step, parent, alt_col) {
                Some((ids, alts)) if ids.len() == sample.len() => {
                    let canon = sample::canonical_order(&sample);
                    for i in 0..canon.len() {
                        order_got.extend([canon.chooser_ids[i], i64::from(canon.alternatives[i])]);
                        order_want.extend([ids[i], alts[i]]);
                    }
                    order_checked += 1;
                }
                other => order_unchecked.push(format!(
                    "{} call {}: {}",
                    step.dir,
                    parent["id"],
                    match other {
                        Some((ids, _)) => format!(
                            "next simulate has {} rows, sample {}",
                            ids.len(),
                            sample.len()
                        ),
                        None => "no following interaction_sample_simulate with that column".into(),
                    }
                )),
            }
        }
    }
    assert_eq!(calls, count_calls("sample_choices"));
    assert_eq!(calls, index_count("sample_choices"));
    assert_eq!(finals, index_count("interaction_sample"));

    let cmp = compare_exact(&alt_got, &alt_want);
    let note = format!(
        "{calls} sample_choices calls in {} steps; recorded probabilities and uniforms in; chooser and sampled alternative per draw, in draw order",
        steps_with("sample_choices")
    );
    println!("sample draws: {note}");
    ledger::check(
        SOURCE,
        "Sampling: sampled alternatives per draw",
        CASE,
        &cmp,
        &note,
    );

    let cmp = compare_f64_bitwise(&rand_got, &rand_want);
    ledger::check(
        SOURCE,
        "Sampling: uniform carried with each draw",
        CASE,
        &cmp,
        &format!("{calls} calls; the uniform behind each draw, in draw order"),
    );

    let g: Vec<f64> = prob_got.iter().map(|&x| f64::from(x)).collect();
    let w: Vec<f64> = prob_want.iter().map(|&x| f64::from(x)).collect();
    let cmp = compare_f64(&g, &w, tolerances::ACTIVITYSIM_FLOAT);
    let note = format!(
        "{calls} calls; float32 prob per draw; {} of {} bit-identical as float32",
        bit_identical_f32(&prob_got, &prob_want),
        prob_got.len()
    );
    println!("sample prob: {note}; max abs {:e}", cmp.max_abs_err);
    ledger::check(SOURCE, "Sampling: float32 prob per draw", CASE, &cmp, &note);

    let cmp = compare_exact(&fin_got, &fin_want);
    let note = format!(
        "{finals} interaction_sample results; chooser, alternative, uint32 pick_count after de-duplication (first draw kept)"
    );
    println!("final samples: {note}");
    ledger::check(
        SOURCE,
        "Sampling: final sample and pick counts",
        CASE,
        &cmp,
        &note,
    );

    let g: Vec<f64> = fin_prob_got.iter().map(|&x| f64::from(x)).collect();
    let w: Vec<f64> = fin_prob_want.iter().map(|&x| f64::from(x)).collect();
    let cmp = compare_f64(&g, &w, tolerances::ACTIVITYSIM_FLOAT);
    let note = format!(
        "{finals} results; float32 prob; {} of {} bit-identical as float32",
        bit_identical_f32(&fin_prob_got, &fin_prob_want),
        fin_prob_got.len()
    );
    ledger::check(
        SOURCE,
        "Sampling: final sample float32 prob",
        CASE,
        &cmp,
        &note,
    );

    println!("sample order: checked {order_checked}, unchecked {order_unchecked:?}");
    let cmp = compare_exact(&order_got, &order_want);
    let note = format!(
        "{order_checked} of {finals} samples, against the row order of the next interaction_sample_simulate table; not checkable: {}",
        if order_unchecked.is_empty() {
            "none".to_string()
        } else {
            order_unchecked.join("; ")
        }
    );
    ledger::check(
        SOURCE,
        "Sampling: final row order (chooser, alternative)",
        CASE,
        &cmp,
        &note,
    );
}

/// (chooser ID, alternative) rows of the interaction table of the first
/// `interaction_sample_simulate` after `sample_call`, when it has `alt_col`.
fn next_simulate_rows(
    step: &Step,
    sample_call: &Value,
    alt_col: &str,
) -> Option<(Vec<i64>, Vec<i64>)> {
    let id = sample_call["id"].as_i64().unwrap();
    let next = step
        .calls()
        .iter()
        .find(|c| c["kind"] == "interaction_sample_simulate" && c["id"].as_i64().unwrap() > id)?;
    // Another sample before it means it is not this sample's simulate step.
    let between = step.calls().iter().any(|c| {
        c["kind"] == "interaction_sample"
            && c["id"].as_i64().unwrap() > id
            && c["id"].as_i64().unwrap() < next["id"].as_i64().unwrap()
    });
    if between {
        return None;
    }
    let eiu = step.children(next["id"].as_i64().unwrap(), "eval_interaction_utilities");
    let df = step.frame(eiu.first()?["df"].as_str()?);
    if !df.has(alt_col) {
        return None;
    }
    Some((df.index(), df.i64(alt_col)))
}

#[test]
fn choice_among_sampled_every_recorded_call() {
    let mut got: Vec<i64> = Vec::new();
    let mut want: Vec<i64> = Vec::new();
    let mut pad_got: Vec<f64> = Vec::new();
    let mut pad_want: Vec<f64> = Vec::new();
    let mut ls_got: Vec<f64> = Vec::new();
    let mut ls_want: Vec<f64> = Vec::new();
    let mut calls = 0;
    let mut logsum_calls = 0;
    let mut padded_calls = 0;
    let mut zero_rows = 0;
    for step in steps() {
        for call in step.calls_of("interaction_sample_simulate") {
            let id = call["id"].as_i64().unwrap();
            let eiu = step.children(id, "eval_interaction_utilities");
            let u2p = step.children(id, "utils_to_probs");
            let mc = step.children(id, "make_choices");
            assert_eq!((eiu.len(), u2p.len(), mc.len()), (1, 1, 1), "iss {id}");
            let util = step.call_frame(eiu[0], "utilities");
            let df = step.frame(eiu[0]["df"].as_str().unwrap());
            let choice_col = ["alt_dest", "dest_taz", "tdd"]
                .into_iter()
                .find(|c| df.has(c))
                .expect("choice column in the interaction table");
            let chooser_ids = util.index();
            assert_eq!(chooser_ids, df.index());
            let utilities = util.f64("utility");
            let alt_ids = df.i64(choice_col);
            let rands = step.call_frame(mc[0], "choices").f64("rand");
            let allow_zero_probs = arg(u2p[0], "allow_zero_probs", false);
            let want_logsums = call["want_logsums"].as_bool().unwrap();
            let opts = SampledChoiceOptions {
                allow_zero_probs,
                want_logsums,
                // trip_destination passes NO_DESTINATION = -1
                // (abm/models/trip_destination.py:48, :1064); it is the only
                // caller here with allow_zero_probs.
                zero_prob_choice_val: allow_zero_probs.then_some(-1),
            };
            let out = sampled_choice::choose_among_sampled(
                &chooser_ids,
                &utilities,
                &alt_ids,
                &rands,
                opts,
                SKIP_FAILED_CHOICES,
            )
            .unwrap();
            assert!(out.failed.is_empty(), "iss {id}: {:?}", out.failed);
            if allow_zero_probs {
                zero_rows += out.choices.iter().filter(|&&c| c == -1).count();
            }
            // Padded utilities against the utilities utils_to_probs received.
            let (pw, rows, cols) = step.call_frame(u2p[0], "utils").matrix();
            assert_eq!((rows, cols), (out.n_choosers, out.max_sample_count));
            if out
                .padded_utilities
                .contains(&sampled_choice::PADDING_UTILITY)
            {
                padded_calls += 1;
            }
            pad_got.extend(&out.padded_utilities);
            pad_want.extend(pw);

            let rec = step.call_frame(call, "choices");
            let mut unique = chooser_ids.clone();
            unique.dedup();
            assert_eq!(rec.index(), unique, "iss {id} chooser order");
            got.extend(&out.choices);
            want.extend(rec.i64("choice"));
            if want_logsums {
                ls_got.extend(out.logsums.unwrap());
                ls_want.extend(rec.f64("logsum"));
                logsum_calls += 1;
            }
            calls += 1;
        }
    }
    assert_eq!(calls, index_count("interaction_sample_simulate"));

    let cmp = compare_f64_bitwise(&pad_got, &pad_want);
    let note = format!(
        "{calls} calls; long utilities grouped by chooser and padded with -999; {padded_calls} calls had ragged samples"
    );
    println!("padding: {note}");
    ledger::check(
        SOURCE,
        "Sampled choice: padded utilities",
        CASE,
        &cmp,
        &note,
    );

    let cmp = compare_exact(&got, &want);
    let note = format!(
        "{calls} interaction_sample_simulate calls in {} steps; probabilities computed here from the interaction utilities, recorded uniforms; choosers with no available sampled alternative (choice -1): {zero_rows}",
        steps_with("interaction_sample_simulate")
    );
    println!("sampled choice: {note}");
    ledger::check(SOURCE, "Sampled choice: choices", CASE, &cmp, &note);

    let cmp = compare_f64(&ls_got, &ls_want, tolerances::ACTIVITYSIM_FLOAT);
    let note = format!(
        "{logsum_calls} calls with want_logsums; {} of {} bit-identical",
        bit_identical(&ls_got, &ls_want),
        ls_got.len()
    );
    println!(
        "sampled choice logsums: {note}; max abs {:e}",
        cmp.max_abs_err
    );
    ledger::check(SOURCE, "Sampled choice: logsums", CASE, &cmp, &note);
}

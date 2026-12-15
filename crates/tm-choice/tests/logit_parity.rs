//! Parity of the MNL kernels against every recorded call in the
//! `prototype_mtc` trace: `utils_to_probs` (probabilities and logsums),
//! `make_choices`, and the `eval_mnl` chain from utilities to choices.

mod common;

use common::{CASE, SOURCE, arg, bit_identical, count_calls, index_count, steps, steps_with};
use tm_choice::logit::{self, ProbsOptions};
use tm_choice::{FailureReason, MatrixRef};
use tm_parity::{compare_exact, compare_f64, ledger, tolerances};

/// ActivitySim 1.6 default (`core/configuration/top.py:824`); the trace run
/// does not override it.
const SKIP_FAILED_CHOICES: bool = true;

#[test]
fn utils_to_probs_every_recorded_call() {
    let mut got = Vec::new();
    let mut want = Vec::new();
    let mut got_ls = Vec::new();
    let mut want_ls = Vec::new();
    let mut calls = 0;
    let mut logsum_calls = 0;
    let mut zero_rows = 0;
    let mut other_failed = 0;
    // Bit-identical counts for calls that apply exp and calls that do not.
    let mut same_exp = (0, 0);
    let mut same_noexp = (0, 0);
    for step in steps() {
        for call in step.calls_of("utils_to_probs") {
            let utils = step.call_frame(call, "utils");
            let probs = step.call_frame(call, "probs");
            assert_eq!(
                utils.names, probs.names,
                "column order of call {}",
                call["id"]
            );
            assert_eq!(
                utils.index(),
                probs.index(),
                "row order of call {}",
                call["id"]
            );
            let (u, rows, cols) = utils.matrix();
            let opts = ProbsOptions {
                exponentiated: arg(call, "exponentiated", false),
                allow_zero_probs: arg(call, "allow_zero_probs", false),
                overflow_protection: arg(call, "overflow_protection", true),
                return_logsums: arg(call, "return_logsums", false),
            };
            let out = logit::utils_to_probs(
                MatrixRef::new(&u, rows, cols).unwrap(),
                opts,
                SKIP_FAILED_CHOICES,
            )
            .unwrap();
            for f in &out.failed {
                if f.reason == FailureReason::AllProbabilitiesZero {
                    zero_rows += f.rows.len();
                } else {
                    other_failed += f.rows.len();
                }
            }
            let (p, _, _) = probs.matrix();
            let tally = if opts.exponentiated {
                &mut same_noexp
            } else {
                &mut same_exp
            };
            tally.0 += bit_identical(&out.probs, &p);
            tally.1 += p.len();
            got.extend(out.probs);
            want.extend(p);
            if opts.return_logsums {
                let l = step.call_frame(call, "logsums").f64("logsum");
                got_ls.extend(out.logsums.expect("logsums requested"));
                want_ls.extend(l);
                logsum_calls += 1;
            }
            calls += 1;
        }
    }
    assert_eq!(calls, count_calls("utils_to_probs"));
    assert_eq!(calls, index_count("utils_to_probs"));

    let cmp = compare_f64(&got, &want, tolerances::ACTIVITYSIM_FLOAT);
    let note = format!(
        "{calls} calls in {} steps; options as recorded, skip_failed_choices on; {} of {} probabilities bit-identical ({} of {} where exp is applied, {} of {} for already-exponentiated input); rows reported all-zero and skipped: {zero_rows}; other failed rows: {other_failed}",
        steps_with("utils_to_probs"),
        bit_identical(&got, &want),
        got.len(),
        same_exp.0,
        same_exp.1,
        same_noexp.0,
        same_noexp.1
    );
    println!("utils_to_probs: {note}; max abs {:e}", cmp.max_abs_err);
    ledger::check(
        SOURCE,
        "Logit: utils_to_probs probabilities",
        CASE,
        &cmp,
        &note,
    );

    let cmp = compare_f64(&got_ls, &want_ls, tolerances::ACTIVITYSIM_FLOAT);
    let note = format!(
        "{logsum_calls} calls with return_logsums; {} of {} logsums bit-identical",
        bit_identical(&got_ls, &want_ls),
        got_ls.len()
    );
    println!(
        "utils_to_probs logsums: {note}; max abs {:e}",
        cmp.max_abs_err
    );
    ledger::check(SOURCE, "Logit: utils_to_probs logsums", CASE, &cmp, &note);
}

#[test]
fn make_choices_every_recorded_call() {
    let mut got = Vec::new();
    let mut want = Vec::new();
    let mut calls = 0;
    let mut minus_99 = 0;
    for step in steps() {
        for call in step.calls_of("make_choices") {
            let probs = step.call_frame(call, "probs");
            let choices = step.call_frame(call, "choices");
            assert_eq!(probs.index(), choices.index());
            let (p, rows, cols) = probs.matrix();
            let rands = choices.f64("rand");
            let out = logit::make_choices(
                MatrixRef::new(&p, rows, cols).unwrap(),
                &rands,
                arg(call, "allow_bad_probs", false),
                SKIP_FAILED_CHOICES,
            )
            .unwrap();
            assert_eq!(
                choices.dtype("choice"),
                tm_core::table::DType::I32,
                "choices are int32 upstream"
            );
            minus_99 += out
                .choices
                .iter()
                .filter(|&&c| c == logit::BAD_CHOICE)
                .count();
            got.extend(out.choices.iter().map(|&c| i64::from(c)));
            want.extend(choices.i64("choice"));
            calls += 1;
        }
    }
    assert_eq!(calls, count_calls("make_choices"));
    assert_eq!(calls, index_count("make_choices"));
    let cmp = compare_exact(&got, &want);
    let note = format!(
        "{calls} calls in {} steps; recorded probabilities and uniforms in; -99 choices: {minus_99}",
        steps_with("make_choices")
    );
    println!("make_choices: {note}");
    ledger::check(SOURCE, "Logit: make_choices", CASE, &cmp, &note);
}

/// `eval_mnl` end to end: this crate's probabilities from the recorded
/// utilities, then choices with the recorded uniforms.
#[test]
fn eval_mnl_chain_from_utilities() {
    let mut got = Vec::new();
    let mut want = Vec::new();
    let mut calls = 0;
    for step in steps() {
        for call in step.calls_of("eval_mnl") {
            let id = call["id"].as_i64().unwrap();
            let u2p = step.children(id, "utils_to_probs");
            let mc = step.children(id, "make_choices");
            assert_eq!((u2p.len(), mc.len()), (1, 1), "eval_mnl {id} children");
            let (u, rows, cols) = step.call_frame(u2p[0], "utils").matrix();
            let rands = step.call_frame(mc[0], "choices").f64("rand");
            let out = logit::eval_mnl(
                MatrixRef::new(&u, rows, cols).unwrap(),
                &rands,
                SKIP_FAILED_CHOICES,
            )
            .unwrap();
            let rec = step.call_frame(call, "choices");
            got.extend(out.choices.iter().map(|&c| i64::from(c)));
            want.extend(rec.i64(&rec.names[0].clone()));
            calls += 1;
        }
    }
    assert_eq!(calls, index_count("eval_mnl"));
    let cmp = compare_exact(&got, &want);
    let note = format!(
        "{calls} eval_mnl calls; probabilities computed here from recorded utilities, recorded uniforms"
    );
    println!("eval_mnl chain: {note}");
    ledger::check(
        SOURCE,
        "Logit: eval_mnl choices from utilities",
        CASE,
        &cmp,
        &note,
    );
}

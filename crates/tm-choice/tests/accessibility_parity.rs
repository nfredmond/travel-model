//! Parity of the accessibility accumulation kernel against its 10 recorded
//! calls in `compute_accessibility`.

mod common;

use common::{CASE, SOURCE, bit_identical, index_count, steps};
use tm_choice::accessibility::accumulate_accessibility;
use tm_parity::{compare_f64, ledger, tolerances};

#[test]
fn accumulate_accessibility_every_recorded_call() {
    let mut got = Vec::new();
    let mut want = Vec::new();
    let mut calls = 0;
    for step in steps() {
        for call in step.calls_of("accumulate_accessibility") {
            assert_eq!(call["arr_dtype"], "float64");
            assert_eq!(call["out_dtype"], "float64");
            let arr = step.call_frame(call, "arr").f64("value");
            let out = step.call_frame(call, "out").f64("value");
            let o = call["orig_zone_count"].as_u64().unwrap() as usize;
            let d = call["dest_zone_count"].as_u64().unwrap() as usize;
            got.extend(accumulate_accessibility(&arr, o, d).unwrap());
            want.extend(out);
            calls += 1;
        }
    }
    assert_eq!(calls, index_count("accumulate_accessibility"));
    let cmp = compare_f64(&got, &want, tolerances::ACTIVITYSIM_FLOAT);
    let note = format!(
        "{calls} calls; float64 sum over destinations in order, then log1p; {} of {} values bit-identical",
        bit_identical(&got, &want),
        got.len()
    );
    println!("accessibility: {note}; max abs {:e}", cmp.max_abs_err);
    ledger::check(SOURCE, "Accessibility accumulation", CASE, &cmp, &note);
}

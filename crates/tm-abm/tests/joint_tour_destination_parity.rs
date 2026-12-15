//! `joint_tour_destination` against ActivitySim 1.6.0's own checkpoints,
//! for all 5,000 households at seeds 0 and 1, the 10-household sample, and
//! the 100-household trace run.
//!
//! The test starts from every reference table current at
//! `joint_tour_participation`, runs the Rust step, and compares every table
//! the reference wrote at `joint_tour_destination`: `tours`, with each joint
//! tour's chosen `destination` (exact) and the new `destination_logsum`
//! column (float64, NaN for the other tours), plus every other column,
//! index value, column order, and dtype.

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, checkpoint_before, compare_checkpoint, new_pipeline, skim_source,
};
use tm_abm::steps::joint_tour_destination::joint_tour_destination;
use tm_core::table::Column;

const STEP: &str = "joint_tour_destination";
const MODE: &str = "step test";

/// Joint tours the reference wrote, and those with a destination.
fn joint_counts(reference: &ReferenceCheckpoints) -> (usize, usize) {
    let tours = reference.table(STEP, "tours");
    let joint: Vec<usize> = match tours.column("tour_category") {
        Column::Cat {
            codes, categories, ..
        } => (0..codes.len())
            .filter(|&i| categories[codes[i] as usize] == "joint")
            .collect(),
        other => panic!("tour_category is {}", other.dtype()),
    };
    let dest = tours.column("destination").to_f64().expect("numeric");
    let with = joint.iter().filter(|&&i| !dest[i].is_nan()).count();
    (joint.len(), with)
}

fn step_test(case: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    let before = checkpoint_before(&reference, STEP);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    let t0 = Instant::now();
    p.run_step(STEP, joint_tour_destination)
        .unwrap_or_else(|e| panic!("{STEP} failed: {e}"));
    let elapsed = t0.elapsed();
    eprintln!("{case} {STEP}: {elapsed:.2?}");
    let (joint, with_dest) = joint_counts(&reference);
    let extra = format!("{joint} joint tours, {with_dest} with a chosen destination");
    let totals = compare_checkpoint(&p, &reference, STEP);
    if totals.failures > 0 {
        eprintln!("{STEP} / {case}: first problems:");
        for pr in &totals.problems {
            eprintln!("  {pr}");
        }
    }
    eprintln!(
        "{STEP} / {case} / {MODE}: {} failures; {}; worst float abs {:e} rel {:e}; {extra}",
        totals.failures,
        totals.note(),
        totals.max_abs,
        totals.max_rel
    );
    tm_parity::ledger::check(
        ASIM,
        &format!("Model step: {STEP}"),
        &format!("{case}, {MODE}"),
        &totals.comparison(),
        &format!("{}; {extra}", totals.note()),
    );
}

#[test]
fn joint_tour_destination_seed0_all() {
    step_test("seed0_all");
}

#[test]
fn joint_tour_destination_seed1_all() {
    step_test("seed1_all");
}

#[test]
fn joint_tour_destination_regress10() {
    step_test("regress10");
}

#[test]
fn joint_tour_destination_trace100() {
    step_test("trace/_runs/instrumented");
}

//! The first model steps of `prototype_mtc` against ActivitySim 1.6.0's
//! own checkpoints, for all 5,000 households at seeds 0 and 1 and for the
//! 10-household sample.
//!
//! Step tests start from the state ActivitySim had before the step:
//! `initialize_landuse` from raw inputs; `initialize_households` from the
//! reference land use and accessibility tables (households and persons come
//! from raw inputs); `compute_accessibility` and `auto_ownership_simulate`
//! from every reference table current at the checkpoint before them. The
//! chained test runs `initialize_landuse`, `initialize_households`, and
//! `compute_accessibility` from raw inputs, each feeding the next.
//!
//! After each step, every table the reference wrote at that checkpoint is
//! compared: the same set of tables, then for each table the index name and
//! values, the column names in order, each column's dtype, and every value
//! (exact except floats, which must be within `ACTIVITYSIM_FLOAT`).

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ReferenceCheckpoints, checkpoint_before, compare_checkpoint, new_pipeline, record, skim_source,
};

const STEP: &str = "step test";
const CHAINED: &str = "chained from raw inputs";

fn step_test(case: &str, step: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    if step != "initialize_landuse" {
        let before = checkpoint_before(&reference, step);
        p.restore_checkpoint(&before, reference.tables_at(&before))
            .expect("restore");
    }
    let t0 = Instant::now();
    p.run_model(step)
        .unwrap_or_else(|e| panic!("{step} failed: {e}"));
    eprintln!("{case} {step}: {:.2?}", t0.elapsed());
    let totals = compare_checkpoint(&p, &reference, step);
    record(step, case, STEP, &totals);
}

fn chained_test(case: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let t0 = Instant::now();
    let mut p = new_pipeline(case, &skims);
    let setup = t0.elapsed();
    let mut failures = Vec::new();
    let mut run_time = std::time::Duration::ZERO;
    for step in [
        "initialize_landuse",
        "initialize_households",
        "compute_accessibility",
    ] {
        let t = Instant::now();
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{step} failed: {e}"));
        run_time += t.elapsed();
        let totals = compare_checkpoint(&p, &reference, step);
        if totals.failures > 0 {
            failures.push(step);
        }
        // Record every step before failing on any of them.
        let r = std::panic::catch_unwind(|| record(step, case, CHAINED, &totals));
        if r.is_err() {
            failures.push(step);
        }
    }
    eprintln!("{case}: pipeline and skims {setup:.2?}; steps 1 to 3 {run_time:.2?}");
    assert!(
        failures.is_empty(),
        "{case}: chained steps failed: {failures:?}"
    );
}

macro_rules! step_tests {
    ($($name:ident: $case:literal, $step:literal;)*) => {
        $(
            #[test]
            fn $name() {
                step_test($case, $step);
            }
        )*
    };
}

step_tests! {
    initialize_landuse_seed0_all: "seed0_all", "initialize_landuse";
    initialize_landuse_seed1_all: "seed1_all", "initialize_landuse";
    initialize_landuse_regress10: "regress10", "initialize_landuse";
    initialize_households_seed0_all: "seed0_all", "initialize_households";
    initialize_households_seed1_all: "seed1_all", "initialize_households";
    initialize_households_regress10: "regress10", "initialize_households";
    compute_accessibility_seed0_all: "seed0_all", "compute_accessibility";
    compute_accessibility_seed1_all: "seed1_all", "compute_accessibility";
    compute_accessibility_regress10: "regress10", "compute_accessibility";
    auto_ownership_simulate_seed0_all: "seed0_all", "auto_ownership_simulate";
    auto_ownership_simulate_seed1_all: "seed1_all", "auto_ownership_simulate";
    auto_ownership_simulate_regress10: "regress10", "auto_ownership_simulate";
}

#[test]
fn chained_seed0_all() {
    chained_test("seed0_all");
}

#[test]
fn chained_seed1_all() {
    chained_test("seed1_all");
}

#[test]
fn chained_regress10() {
    chained_test("regress10");
}

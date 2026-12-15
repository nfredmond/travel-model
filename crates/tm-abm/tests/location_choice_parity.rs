//! School and workplace location choice against ActivitySim 1.6.0's own
//! checkpoints, and the first six `prototype_mtc` steps chained from raw
//! inputs, for all 5,000 households at seeds 0 and 1 and for the
//! 10-household sample.
//!
//! Step tests start `school_location` from every reference table current
//! after `compute_accessibility`, and `workplace_location` from those
//! current after `school_location`. The chained test runs
//! `initialize_landuse`, `initialize_households`, `compute_accessibility`,
//! `school_location`, `workplace_location`, and `auto_ownership_simulate`
//! from raw inputs, each feeding the next.
//!
//! After each step, every table the reference wrote at that checkpoint is
//! compared: the same set of tables, then for each table the index name and
//! values, the column names in order, each column's dtype, and every value
//! (exact except floats, which must be within `ACTIVITYSIM_FLOAT`). The
//! chosen zones are integer columns of persons, so they must match for
//! every person.
//!
//! The chained test for each full case also records the stage 1 gate: it
//! passes only if every table after every one of the six steps matched.

mod pipeline_support;

use std::time::{Duration, Instant};

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, new_pipeline,
    record, skim_source,
};
use tm_parity::Comparison;

const STEP: &str = "step test";
const CHAINED: &str = "chained from raw inputs, six steps";

const SIX_STEPS: [&str; 6] = [
    "initialize_landuse",
    "initialize_households",
    "compute_accessibility",
    "school_location",
    "workplace_location",
    "auto_ownership_simulate",
];

/// How many persons have a chosen zone in `column` (not -1) in the
/// reference persons table at `checkpoint`, out of all persons.
fn chosen_count(
    reference: &ReferenceCheckpoints,
    checkpoint: &str,
    column: &str,
) -> (usize, usize) {
    let f = reference.table(checkpoint, "persons");
    let v = f.i64(column);
    (v.iter().filter(|&&z| z >= 0).count(), v.len())
}

fn step_test(case: &str, step: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    let before = checkpoint_before(&reference, step);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    let t0 = Instant::now();
    p.run_model(step)
        .unwrap_or_else(|e| panic!("{step} failed: {e}"));
    eprintln!("{case} {step}: {:.2?}", t0.elapsed());
    let column = match step {
        "school_location" => "school_zone_id",
        _ => "workplace_zone_id",
    };
    let (chosen, persons) = chosen_count(&reference, step, column);
    eprintln!("{case} {step}: {column} compared for {persons} persons, {chosen} of them choosers");
    let totals = compare_checkpoint(&p, &reference, step);
    record(step, case, STEP, &totals);
}

fn chained_test(case: &str, gate: bool) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let t0 = Instant::now();
    let mut p = new_pipeline(case, &skims);
    let setup = t0.elapsed();
    let mut failed_steps = Vec::new();
    let mut all = Totals::default();
    let mut run_time = Duration::ZERO;
    for step in SIX_STEPS {
        let t = Instant::now();
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{step} failed: {e}"));
        let dt = t.elapsed();
        run_time += dt;
        eprintln!("{case} chained {step}: {dt:.2?}");
        let totals = compare_checkpoint(&p, &reference, step);
        all.tables += totals.tables;
        all.checks += totals.checks;
        all.values += totals.values;
        all.float_values += totals.float_values;
        all.failures += totals.failures;
        all.max_abs = all.max_abs.max(totals.max_abs);
        all.max_rel = all.max_rel.max(totals.max_rel);
        if all.first_failure.is_none()
            && let Some((i, a, e)) = &totals.first_failure
        {
            all.first_failure = Some((*i, format!("{step}: {a}"), e.clone()));
        }
        // Record every step before failing on any of them.
        let r = std::panic::catch_unwind(|| record(step, case, CHAINED, &totals));
        if totals.failures > 0 || r.is_err() {
            failed_steps.push(step);
        }
    }
    for (step, column) in [
        ("school_location", "school_zone_id"),
        ("workplace_location", "workplace_zone_id"),
    ] {
        let (chosen, persons) = chosen_count(&reference, step, column);
        eprintln!("{case}: {column} compared for {persons} persons, {chosen} of them choosers");
    }
    eprintln!(
        "{case}: pipeline and skims {setup:.2?}; six steps {run_time:.2?}; {}",
        all.note()
    );
    if gate {
        let cmp = Comparison {
            criterion: format!(
                "every table after each of the six steps ({}): {}",
                SIX_STEPS.join(", "),
                all.comparison().criterion
            ),
            // A failed step counts as a failure even if its own counts were
            // zero (for example a missing table).
            failures: all.failures.max(failed_steps.len()),
            ..all.comparison()
        };
        let r = std::panic::catch_unwind(|| {
            tm_parity::ledger::check(
                ASIM,
                "Stage 1 gate: first six steps, chained",
                &format!("{case}, chained from raw inputs"),
                &cmp,
                &all.note(),
            )
        });
        if r.is_err() {
            failed_steps.push("stage 1 gate");
        }
    }
    assert!(
        failed_steps.is_empty(),
        "{case}: chained steps failed: {failed_steps:?}"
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
    school_location_seed0_all: "seed0_all", "school_location";
    school_location_seed1_all: "seed1_all", "school_location";
    school_location_regress10: "regress10", "school_location";
    workplace_location_seed0_all: "seed0_all", "workplace_location";
    workplace_location_seed1_all: "seed1_all", "workplace_location";
    workplace_location_regress10: "regress10", "workplace_location";
}

#[test]
fn six_steps_chained_seed0_all() {
    chained_test("seed0_all", true);
}

#[test]
fn six_steps_chained_seed1_all() {
    chained_test("seed1_all", true);
}

#[test]
fn six_steps_chained_regress10() {
    chained_test("regress10", false);
}

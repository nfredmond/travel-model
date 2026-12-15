//! `stop_frequency` and `trip_scheduling` against ActivitySim 1.6.0's own
//! checkpoints, for all 5,000 households at seeds 0 and 1, the 10-household
//! sample, and the 100-household trace run.
//!
//! Each step test starts from every reference table current at the
//! checkpoint before the step (`atwork_subtour_mode_choice` for stop
//! frequency, `trip_purpose_and_destination` for trip scheduling), runs the
//! Rust step, and compares every table the reference wrote at the step's
//! checkpoint: the same set of tables, then for each table the index name
//! and values, the column names in order, each column's dtype, and every
//! value (exact except floats, which must be within `ACTIVITYSIM_FLOAT`).
//!
//! - Stop frequency writes `tours` (`stop_frequency`, `primary_purpose`)
//!   and creates `trips`: every trip ID (so every trip count per tour and
//!   direction), `trip_num`, `outbound`, `trip_count`, origin, destination.
//! - Trip scheduling writes `trips` with `depart`: every departure period.

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, new_pipeline,
    skim_source,
};
use tm_abm::pipeline::StepFn;
use tm_abm::steps::stop_frequency::stop_frequency;
use tm_abm::steps::trip_scheduling::trip_scheduling;

const MODE: &str = "step test";

fn step_fn(step: &str) -> StepFn {
    match step {
        "stop_frequency" => stop_frequency,
        "trip_scheduling" => trip_scheduling,
        other => panic!("no step {other} in this test"),
    }
}

fn record_step(step: &str, case: &str, totals: &Totals, extra: &str) {
    if totals.failures > 0 {
        eprintln!("{step} / {case}: first problems:");
        for pr in &totals.problems {
            eprintln!("  {pr}");
        }
    }
    eprintln!(
        "{step} / {case} / {MODE}: {} failures; {}; worst float abs {:e} rel {:e}; {extra}",
        totals.failures,
        totals.note(),
        totals.max_abs,
        totals.max_rel
    );
    tm_parity::ledger::check(
        ASIM,
        &format!("Model step: {step}"),
        &format!("{case}, {MODE}"),
        &totals.comparison(),
        &format!("{}; {extra}", totals.note()),
    );
}

/// What the reference wrote that the comparison checks one by one.
fn counts(reference: &ReferenceCheckpoints, step: &str) -> String {
    let trips = reference.table(step, "trips");
    match step {
        "stop_frequency" => {
            let tours = reference.table(step, "tours");
            format!(
                "{} tours with a stop frequency, {} trips created",
                tours.len(),
                trips.len()
            )
        }
        _ => {
            let depart = trips.f64("depart");
            format!(
                "{} trips, {} with a departure period (depart is {})",
                trips.len(),
                depart.iter().filter(|d| !d.is_nan()).count(),
                trips.column("depart").dtype()
            )
        }
    }
}

fn step_test(case: &str, step: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    let before = checkpoint_before(&reference, step);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    let t0 = Instant::now();
    p.run_step(step, step_fn(step))
        .unwrap_or_else(|e| panic!("{step} failed: {e}"));
    let elapsed = t0.elapsed();
    eprintln!("{case} {step}: {elapsed:.2?}");
    let extra = counts(&reference, step);
    let totals = compare_checkpoint(&p, &reference, step);
    record_step(step, case, &totals, &extra);
    assert_eq!(totals.failures, 0, "{case} {step}: tables differ");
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
    stop_frequency_seed0_all: "seed0_all", "stop_frequency";
    stop_frequency_seed1_all: "seed1_all", "stop_frequency";
    stop_frequency_regress10: "regress10", "stop_frequency";
    stop_frequency_trace100: "trace/_runs/instrumented", "stop_frequency";
    trip_scheduling_seed0_all: "seed0_all", "trip_scheduling";
    trip_scheduling_seed1_all: "seed1_all", "trip_scheduling";
    trip_scheduling_regress10: "regress10", "trip_scheduling";
    trip_scheduling_trace100: "trace/_runs/instrumented", "trip_scheduling";
}

/// The 100-household trace run (base seed 0) whose calls the trace records.
const TRACE_RUN: &str = "trace/_runs/instrumented";

/// Every `make_choices` call of the trace run's `trip_scheduling` (600
/// calls over 100 iterations), replayed in order through the step: each
/// call's label (iteration, leg, trip number), chooser IDs, chosen columns
/// (`fail` included), and uniforms must match exactly; probabilities within
/// `ACTIVITYSIM_FLOAT`. The count of probabilities that differ in any bit
/// is reported, to show the summation order matches pandas.
#[test]
fn trip_scheduling_matches_trace() {
    let reference = ReferenceCheckpoints::read(TRACE_RUN);
    let skims = skim_source();
    let mut p = new_pipeline(TRACE_RUN, &skims);
    let step = "trip_scheduling";
    let before = checkpoint_before(&reference, step);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    let index = tm_parity::fixtures::read_json("prototype_mtc/trace/28_trip_scheduling/index.json");
    let recorded: Vec<(String, String, String)> = index["calls"]
        .as_array()
        .expect("calls")
        .iter()
        .filter(|c| c["kind"] == "make_choices")
        .map(|c| {
            (
                c["label"].as_str().expect("label").to_string(),
                c["files"]["probs"].as_str().expect("probs").to_string(),
                c["files"]["choices"].as_str().expect("choices").to_string(),
            )
        })
        .collect();
    let file = |name: &str| {
        tm_parity::parquet::read(&format!("prototype_mtc/trace/28_trip_scheduling/{name}"))
    };

    let mut k = 0usize;
    let mut structure_failures = Vec::new();
    let mut checked = 0usize;
    let mut failures = 0usize;
    let mut first_failure: Option<(usize, String, String)> = None;
    let mut ours_probs = Vec::new();
    let mut theirs_probs = Vec::new();
    let mut bit_differences = 0usize;
    let mut observer = |call: &tm_abm::steps::trip_scheduling::SchedulingCall<'_>| {
        let Some((label, probs_file, choices_file)) = recorded.get(k) else {
            structure_failures.push(format!("extra call {}", call.label));
            return;
        };
        k += 1;
        if *label != call.label {
            structure_failures.push(format!("call {k}: ours {}, reference {label}", call.label));
            return;
        }
        let rec = file(choices_file);
        let ids = rec.i64("trip_id");
        if ids != call.ids {
            structure_failures.push(format!("{label}: chooser IDs differ"));
            return;
        }
        let positions = rec.i64("choice");
        let rands = rec.f64("rand");
        for i in 0..ids.len() {
            checked += 2;
            let ok_choice = positions[i] == i64::from(call.result.positions[i]);
            let ok_rand = rands[i].to_bits() == call.result.rands[i].to_bits();
            if !ok_choice || !ok_rand {
                failures += usize::from(!ok_choice) + usize::from(!ok_rand);
                if first_failure.is_none() {
                    first_failure = Some((
                        checked,
                        format!(
                            "{label} trip {}: column {}, uniform {}",
                            ids[i], call.result.positions[i], call.result.rands[i]
                        ),
                        format!("column {}, uniform {}", positions[i], rands[i]),
                    ));
                }
            }
        }
        let probs = file(probs_file);
        let cols: Vec<Vec<f64>> = probs
            .names
            .iter()
            .filter(|n| n.as_str() != "trip_id")
            .map(|n| probs.f64(n))
            .collect();
        let kk = cols.len();
        for i in 0..ids.len() {
            for (j, col) in cols.iter().enumerate() {
                let a = call.result.probs[i * kk + j];
                if a.to_bits() != col[i].to_bits() {
                    bit_differences += 1;
                }
                ours_probs.push(a);
                theirs_probs.push(col[i]);
            }
        }
    };
    p.run_step(step, |p| {
        tm_abm::steps::trip_scheduling::trip_scheduling_observed(p, Some(&mut observer))
    })
    .expect("trip_scheduling");
    if k != recorded.len() {
        structure_failures.push(format!("{k} calls made, {} recorded", recorded.len()));
    }
    let pcmp = tm_parity::compare_f64(
        &ours_probs,
        &theirs_probs,
        tm_parity::tolerances::ACTIVITYSIM_FLOAT,
    );
    eprintln!(
        "trip_scheduling trace: {k} calls; {checked} choices and uniforms, {failures} differ; {} probabilities, {} outside tolerance, {bit_differences} differ in any bit; worst abs {:e} rel {:e}; {} structure problems, first: {:?}",
        pcmp.count,
        pcmp.failures,
        pcmp.max_abs_err,
        pcmp.max_rel_err,
        structure_failures.len(),
        &structure_failures[..structure_failures.len().min(10)]
    );
    let cmp = tm_parity::Comparison {
        criterion: "call labels and chooser IDs exact; chosen columns and uniforms exact; probabilities within 1e-8 + 1e-6 x reference".to_string(),
        count: checked + pcmp.count + k,
        failures: failures + pcmp.failures + structure_failures.len(),
        max_abs_err: pcmp.max_abs_err,
        max_rel_err: pcmp.max_rel_err,
        first_failure: structure_failures
            .first()
            .map(|s| (0, s.clone(), "see note".to_string()))
            .or(first_failure)
            .or(pcmp.first_failure.clone()),
    };
    tm_parity::ledger::check(
        ASIM,
        "Model step: trip_scheduling",
        "trace run, 100 households, seed 0, every make_choices call",
        &cmp,
        &format!(
            "{k} of {} recorded calls replayed (100 iterations); {checked} choices and uniforms; {} probabilities, {bit_differences} differ in any bit",
            recorded.len(),
            pcmp.count
        ),
    );
}

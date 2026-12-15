//! `joint_tour_frequency`, `joint_tour_composition`,
//! `joint_tour_participation`, and `joint_tour_scheduling` against
//! ActivitySim 1.6.0's own checkpoints, for all 5,000 households at seeds 0
//! and 1, the 10-household sample (which makes no joint tours, so it tests
//! the empty paths), and the 100-household trace run.
//!
//! Each step test starts from every reference table current at the
//! checkpoint before the step (`mandatory_tour_scheduling`,
//! `joint_tour_frequency`, `joint_tour_composition`, and
//! `joint_tour_destination`), runs the Rust step, and compares every table
//! the reference wrote at the step's checkpoint: the same set of tables,
//! then for each table the index name and values, the column names in
//! order, each column's dtype, and every value (exact except floats, which
//! must be within `ACTIVITYSIM_FLOAT`).
//!
//! That is `households` and `tours` for frequency (every joint tour ID and
//! the household choices), `tours` for composition, `tours`, `persons`, and
//! `joint_tour_participants` for participation (every participant row, the
//! point person, and the party size), and `tours` and `person_windows` for
//! scheduling (every chosen period and time window).
//!
//! These steps are not chained to the earlier ones here; the chained test
//! is `model_chain_parity`.

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, new_pipeline,
    skim_source,
};
use tm_abm::pipeline::StepFn;
use tm_core::table::Column;

const STEP: &str = "step test";

fn labels(c: &Column) -> Vec<Option<String>> {
    match c {
        Column::Str(v) => v.clone(),
        Column::Cat {
            codes, categories, ..
        } => codes
            .iter()
            .map(|&k| (k >= 0).then(|| categories[k as usize].clone()))
            .collect(),
        other => panic!("expected labels, found {}", other.dtype()),
    }
}

/// What the reference wrote that this test checks one by one, in words.
fn reference_counts(reference: &ReferenceCheckpoints, step: &str) -> String {
    let tours = reference.table(step, "tours");
    let joint: Vec<usize> = labels(tours.column("tour_category"))
        .iter()
        .enumerate()
        .filter(|(_, c)| c.as_deref() == Some("joint"))
        .map(|(i, _)| i)
        .collect();
    let n_tours = tours.len();
    match step {
        "joint_tour_frequency" => {
            let h = reference.table(step, "households");
            format!(
                "{} joint tours among {n_tours} tours; {} household choices",
                joint.len(),
                h.len()
            )
        }
        "joint_tour_composition" => {
            let comp = labels(tours.column("composition"));
            let count = |s: &str| {
                joint
                    .iter()
                    .filter(|&&i| comp[i].as_deref() == Some(s))
                    .count()
            };
            format!(
                "{} joint tour compositions (adults {}, children {}, mixed {}) among {n_tours} tours",
                joint.len(),
                count("adults"),
                count("children"),
                count("mixed")
            )
        }
        "joint_tour_participation" => {
            let parts = reference.table(step, "joint_tour_participants");
            format!(
                "{} participants in {} joint tours; point persons and party sizes among {n_tours} tours",
                parts.len(),
                joint.len()
            )
        }
        "joint_tour_scheduling" => {
            let scheduled = if reference.written(step).iter().any(|t| t == "tours") {
                let tdd = tours.column("tdd").to_f64().expect("numeric tdd");
                joint.iter().filter(|&&i| !tdd[i].is_nan()).count()
            } else {
                0
            };
            format!(
                "{scheduled} joint tours with chosen tdd, start, end, and duration among {n_tours} tours"
            )
        }
        other => panic!("not a joint tour step: {other}"),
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
        "{step} / {case} / {STEP}: {} failures; {}; worst float abs {:e} rel {:e}; {extra}",
        totals.failures,
        totals.note(),
        totals.max_abs,
        totals.max_rel
    );
    tm_parity::ledger::check(
        ASIM,
        &format!("Model step: {step}"),
        &format!("{case}, {STEP}"),
        &totals.comparison(),
        &format!("{}; {extra}", totals.note()),
    );
}

/// The step functions by name, called directly so a step can be tested
/// before it is registered with the step runner.
fn step_fn(step: &str) -> StepFn {
    use tm_abm::steps::{
        joint_tour_composition, joint_tour_frequency, joint_tour_participation,
        joint_tour_scheduling,
    };
    match step {
        "joint_tour_frequency" => joint_tour_frequency::joint_tour_frequency,
        "joint_tour_composition" => joint_tour_composition::joint_tour_composition,
        "joint_tour_participation" => joint_tour_participation::joint_tour_participation,
        "joint_tour_scheduling" => joint_tour_scheduling::joint_tour_scheduling,
        other => panic!("not a joint tour step: {other}"),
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
    let extra = reference_counts(&reference, step);
    let totals = compare_checkpoint(&p, &reference, step);
    record_step(step, case, &totals, &extra);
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
    joint_tour_frequency_seed0_all: "seed0_all", "joint_tour_frequency";
    joint_tour_frequency_seed1_all: "seed1_all", "joint_tour_frequency";
    joint_tour_frequency_regress10: "regress10", "joint_tour_frequency";
    joint_tour_frequency_trace100: "trace/_runs/instrumented", "joint_tour_frequency";
    joint_tour_composition_seed0_all: "seed0_all", "joint_tour_composition";
    joint_tour_composition_seed1_all: "seed1_all", "joint_tour_composition";
    joint_tour_composition_regress10: "regress10", "joint_tour_composition";
    joint_tour_composition_trace100: "trace/_runs/instrumented", "joint_tour_composition";
    joint_tour_participation_seed0_all: "seed0_all", "joint_tour_participation";
    joint_tour_participation_seed1_all: "seed1_all", "joint_tour_participation";
    joint_tour_participation_regress10: "regress10", "joint_tour_participation";
    joint_tour_participation_trace100: "trace/_runs/instrumented", "joint_tour_participation";
    joint_tour_scheduling_seed0_all: "seed0_all", "joint_tour_scheduling";
    joint_tour_scheduling_seed1_all: "seed1_all", "joint_tour_scheduling";
    joint_tour_scheduling_regress10: "regress10", "joint_tour_scheduling";
    joint_tour_scheduling_trace100: "trace/_runs/instrumented", "joint_tour_scheduling";
}

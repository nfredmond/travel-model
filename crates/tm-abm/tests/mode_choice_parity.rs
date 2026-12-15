//! `tour_mode_choice_simulate`, the four at-work subtour steps
//! (`atwork_subtour_frequency`, `atwork_subtour_destination`,
//! `atwork_subtour_scheduling`, `atwork_subtour_mode_choice`), and
//! `trip_mode_choice` against ActivitySim 1.6.0's own checkpoints, for all
//! 5,000 households at seeds 0 and 1, the 10-household sample, and the
//! 100-household trace run.
//!
//! Each step test starts from every reference table current at the
//! checkpoint before the step, runs the Rust step, and compares every table
//! the reference wrote at the step's checkpoint: the same set of tables,
//! then for each table the index name and values, the column names in
//! order, each column's dtype, and every value (exact except floats, which
//! must be within `ACTIVITYSIM_FLOAT`).
//!
//! - Tour mode choice writes `tours`: every tour's `tour_mode` (a
//!   categorical, exact) and `mode_choice_logsum` (float).
//! - Subtour frequency writes `tours`: `atwork_subtour_frequency` for every
//!   tour and the new subtour rows (every subtour ID, so every subtour).
//! - Subtour destination writes `tours`: each subtour's `destination`
//!   (exact) and `destination_logsum` (float).
//! - Subtour scheduling writes `tours`: each subtour's `tdd`, `start`,
//!   `end`, and `duration` (exact).
//! - Subtour mode choice writes `tours`: each subtour's `tour_mode` and
//!   `mode_choice_logsum`.
//! - Trip mode choice writes `trips`: every trip's `trip_mode` and
//!   `mode_choice_logsum`. The trips table comes from the reference
//!   checkpoint before the step (`trip_scheduling`).

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, new_pipeline,
    skim_source,
};
use tm_abm::pipeline::StepFn;
use tm_abm::steps::atwork_subtour_destination::atwork_subtour_destination;
use tm_abm::steps::atwork_subtour_frequency::atwork_subtour_frequency;
use tm_abm::steps::atwork_subtour_mode_choice::atwork_subtour_mode_choice;
use tm_abm::steps::atwork_subtour_scheduling::atwork_subtour_scheduling;
use tm_abm::steps::tour_mode_choice::tour_mode_choice_simulate;
use tm_abm::steps::trip_mode_choice::trip_mode_choice;
use tm_core::table::Column;

const MODE: &str = "step test";

fn step_fn(step: &str) -> StepFn {
    match step {
        "tour_mode_choice_simulate" => tour_mode_choice_simulate,
        "atwork_subtour_frequency" => atwork_subtour_frequency,
        "atwork_subtour_destination" => atwork_subtour_destination,
        "atwork_subtour_scheduling" => atwork_subtour_scheduling,
        "atwork_subtour_mode_choice" => atwork_subtour_mode_choice,
        "trip_mode_choice" => trip_mode_choice,
        other => panic!("no step {other} in this test"),
    }
}

/// Category labels of a categorical reference column.
fn cat_labels(c: &Column) -> Vec<Option<String>> {
    match c {
        Column::Cat {
            codes, categories, ..
        } => codes
            .iter()
            .map(|&k| (k >= 0).then(|| categories[k as usize].clone()))
            .collect(),
        Column::Str(v) => v.clone(),
        other => panic!("not a label column: {}", other.dtype()),
    }
}

/// What the reference wrote that the comparison checks one by one, as a
/// note for the ledger.
fn counts(reference: &ReferenceCheckpoints, step: &str) -> String {
    if step == "trip_mode_choice" {
        let trips = reference.table(step, "trips");
        let modes = cat_labels(trips.column("trip_mode"));
        let with_mode = modes
            .iter()
            .filter(|m| m.as_deref().is_some_and(|s| !s.is_empty()))
            .count();
        return format!("{} trips, {with_mode} with a chosen trip mode", modes.len());
    }
    let tours = reference.table(step, "tours");
    let category = cat_labels(tours.column("tour_category"));
    let atwork: Vec<usize> = (0..category.len())
        .filter(|&i| category[i].as_deref() == Some("atwork"))
        .collect();
    let present = |c: &str, rows: &[usize]| -> usize {
        let v = tours.column(c).to_f64().expect("numeric");
        rows.iter().filter(|&&i| !v[i].is_nan()).count()
    };
    match step {
        "tour_mode_choice_simulate" => {
            let modes = cat_labels(tours.column("tour_mode"));
            let with_mode = modes
                .iter()
                .filter(|m| m.as_deref().is_some_and(|s| !s.is_empty()))
                .count();
            format!("{} tours, {with_mode} with a chosen tour mode", modes.len())
        }
        "atwork_subtour_frequency" => format!(
            "{} tours, {} at-work subtours created",
            category.len(),
            atwork.len()
        ),
        "atwork_subtour_destination" => format!(
            "{} at-work subtours, {} with a chosen destination",
            atwork.len(),
            present("destination", &atwork)
        ),
        "atwork_subtour_scheduling" => format!(
            "{} at-work subtours, {} with chosen tdd, start, end, and duration",
            atwork.len(),
            present("tdd", &atwork)
        ),
        _ => {
            let modes = cat_labels(tours.column("tour_mode"));
            let with_mode = atwork
                .iter()
                .filter(|&&i| modes[i].as_deref().is_some_and(|s| !s.is_empty()))
                .count();
            format!(
                "{} at-work subtours, {with_mode} with a chosen tour mode",
                atwork.len()
            )
        }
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

/// The at-work subtour frequency preprocessor merges
/// `joint_tour_participants` with the tours. When no household makes a
/// joint tour (the 10-household case), that table is empty with object
/// columns, as pandas types an empty `DataFrame(columns=...)`, and the merge
/// must give an empty frame rather than refuse the object key column.
#[test]
fn merge_on_an_empty_object_key_column() {
    use std::collections::HashMap;
    use std::rc::Rc;
    use tm_expr::Host;
    use tm_expr::value::{Frame, Index, Value};

    struct Names(HashMap<String, Value>);
    impl Host for Names {
        fn resolve(&self, name: &str) -> Option<Value> {
            self.0.get(name).cloned()
        }
    }
    let mut jtp = Frame::new(Index::new(Some("participant_id"), Vec::new()));
    jtp.set("tour_id", Column::Str(Vec::new()));
    jtp.set("person_id", Column::Str(Vec::new()));
    let mut tours = Frame::new(Index::new(Some("tour_id"), vec![5, 6]));
    tours.set(
        "tour_type",
        Column::Str(vec![Some("work".into()), Some("eatout".into())]),
    );
    let df = Rc::new(Frame::new(Index::new(Some("tour_id"), vec![5])));
    let mut host = Names(HashMap::from([
        (
            "joint_tour_participants".to_string(),
            Value::Frame(Rc::new(jtp)),
        ),
        ("tours".to_string(), Value::Frame(Rc::new(tours))),
    ]));
    let mut interp = tm_expr::simulate::interp_for(&mut host, &df);
    let v = interp
        .eval_str(
            "pd.merge(joint_tour_participants[['tour_id', 'person_id']], tours[['tour_type']], left_on='tour_id', right_index=True, how='left')",
        )
        .expect("merge evaluates");
    let Value::Frame(f) = v else {
        panic!("not a frame: {v:?}");
    };
    assert_eq!(f.len(), 0);
    assert_eq!(f.names, ["tour_id", "person_id", "tour_type"]);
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
    tour_mode_choice_simulate_seed0_all: "seed0_all", "tour_mode_choice_simulate";
    tour_mode_choice_simulate_seed1_all: "seed1_all", "tour_mode_choice_simulate";
    tour_mode_choice_simulate_regress10: "regress10", "tour_mode_choice_simulate";
    tour_mode_choice_simulate_trace100: "trace/_runs/instrumented", "tour_mode_choice_simulate";
    atwork_subtour_frequency_seed0_all: "seed0_all", "atwork_subtour_frequency";
    atwork_subtour_frequency_seed1_all: "seed1_all", "atwork_subtour_frequency";
    atwork_subtour_frequency_regress10: "regress10", "atwork_subtour_frequency";
    atwork_subtour_frequency_trace100: "trace/_runs/instrumented", "atwork_subtour_frequency";
    atwork_subtour_destination_seed0_all: "seed0_all", "atwork_subtour_destination";
    atwork_subtour_destination_seed1_all: "seed1_all", "atwork_subtour_destination";
    atwork_subtour_destination_regress10: "regress10", "atwork_subtour_destination";
    atwork_subtour_destination_trace100: "trace/_runs/instrumented", "atwork_subtour_destination";
    atwork_subtour_scheduling_seed0_all: "seed0_all", "atwork_subtour_scheduling";
    atwork_subtour_scheduling_seed1_all: "seed1_all", "atwork_subtour_scheduling";
    atwork_subtour_scheduling_regress10: "regress10", "atwork_subtour_scheduling";
    atwork_subtour_scheduling_trace100: "trace/_runs/instrumented", "atwork_subtour_scheduling";
    atwork_subtour_mode_choice_seed0_all: "seed0_all", "atwork_subtour_mode_choice";
    atwork_subtour_mode_choice_seed1_all: "seed1_all", "atwork_subtour_mode_choice";
    atwork_subtour_mode_choice_regress10: "regress10", "atwork_subtour_mode_choice";
    atwork_subtour_mode_choice_trace100: "trace/_runs/instrumented", "atwork_subtour_mode_choice";
    trip_mode_choice_seed0_all: "seed0_all", "trip_mode_choice";
    trip_mode_choice_seed1_all: "seed1_all", "trip_mode_choice";
    trip_mode_choice_regress10: "regress10", "trip_mode_choice";
    trip_mode_choice_trace100: "trace/_runs/instrumented", "trip_mode_choice";
}

//! `trip_purpose`, `trip_destination`, and `trip_purpose_and_destination`
//! against ActivitySim 1.6.0's own checkpoints, for all 5,000 households at
//! seeds 0 and 1, the 10-household sample, and the 100-household trace run.
//!
//! Each step test starts from every reference table current at the
//! checkpoint before the step, runs the Rust step, and compares every table
//! the reference wrote at the step's checkpoint: the same set of tables,
//! then for each table the index name and values, the column names in
//! order, each column's dtype, and every value (exact except floats, which
//! must be within `ACTIVITYSIM_FLOAT`).
//!
//! - Purpose writes `trips`: every trip's `purpose` (exact).
//! - Destination writes `trips`, sorted by trip ID: every intermediate
//!   trip's chosen `destination`, the next trip's `origin`, `failed`, and
//!   `destination_logsum` (float).
//! - Purpose and destination writes `trips` again. In every reference run no
//!   trip failed in `trip_destination`, so the step only drops `failed`.

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, new_pipeline,
    skim_source,
};
use tm_abm::pipeline::StepFn;
use tm_core::table::Column;

const MODE: &str = "step test";

fn step_fn(step: &str) -> StepFn {
    match step {
        "trip_purpose" => tm_abm::steps::trip_purpose::trip_purpose,
        "trip_destination" => tm_abm::steps::trip_destination::trip_destination,
        "trip_purpose_and_destination" => {
            tm_abm::steps::trip_purpose_and_destination::trip_purpose_and_destination
        }
        other => panic!("no step {other} in this test"),
    }
}

/// What the reference wrote that the comparison checks one by one: trips,
/// intermediate trips (`trip_num < trip_count`), and failed trips.
fn counts(reference: &ReferenceCheckpoints, step: &str) -> (usize, usize, usize) {
    let trips = reference.table(step, "trips");
    let num = trips.column("trip_num").to_i64().expect("ints");
    let count = trips.column("trip_count").to_i64().expect("ints");
    let intermediate = num.iter().zip(&count).filter(|(a, b)| a < b).count();
    let failed = if trips.has("failed") {
        match trips.column("failed") {
            Column::Bool(v) => v.iter().filter(|&&b| b).count(),
            other => panic!("failed is {}", other.dtype()),
        }
    } else {
        0
    };
    (trips.len(), intermediate, failed)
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
    let (trips, intermediate, failed) = counts(&reference, step);
    let extra = match step {
        "trip_purpose" => {
            format!("{trips} trips, {intermediate} intermediate trips with a drawn purpose")
        }
        _ => format!(
            "{trips} trips, {intermediate} intermediate trips with a chosen destination, {failed} failed"
        ),
    };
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
    trip_purpose_seed0_all: "seed0_all", "trip_purpose";
    trip_purpose_seed1_all: "seed1_all", "trip_purpose";
    trip_purpose_regress10: "regress10", "trip_purpose";
    trip_purpose_trace100: "trace/_runs/instrumented", "trip_purpose";
    trip_destination_seed0_all: "seed0_all", "trip_destination";
    trip_destination_seed1_all: "seed1_all", "trip_destination";
    trip_destination_regress10: "regress10", "trip_destination";
    trip_destination_trace100: "trace/_runs/instrumented", "trip_destination";
    trip_purpose_and_destination_seed0_all: "seed0_all", "trip_purpose_and_destination";
    trip_purpose_and_destination_seed1_all: "seed1_all", "trip_purpose_and_destination";
    trip_purpose_and_destination_regress10: "regress10", "trip_purpose_and_destination";
    trip_purpose_and_destination_trace100: "trace/_runs/instrumented", "trip_purpose_and_destination";
}

// ---------------------------------------------------------------------------
// The retry loop of trip_purpose_and_destination
// ---------------------------------------------------------------------------
//
// No trip failed in `trip_destination` in any reference run, so the retry
// loop has no ActivitySim result to compare with. These tests start from the
// reference tables at the `trip_destination` checkpoint, mark some
// intermediate trips failed, run the step, and check what the loop must
// guarantee: trips in untouched legs equal the reference exactly, rerun legs
// are complete and chained (each trip starts where the one before it ended,
// first and last trips at the tour's ends), and two runs give the same
// table. They are recorded in the ledger as exercise checks, not as parity.

use tm_core::table::Table;

/// Mark every `every`-th intermediate trip (in table order) failed, with
/// destination -1, as `trip_destination` leaves a failed trip.
fn mark_failed(tables: &mut [Table], every: usize) -> Vec<i64> {
    let t = tables
        .iter_mut()
        .find(|t| t.name() == "trips")
        .expect("trips");
    let num = t.column("trip_num").unwrap().to_i64().unwrap();
    let count = t.column("trip_count").unwrap().to_i64().unwrap();
    let mut failed = vec![false; t.len()];
    let mut dest = t.column("destination").unwrap().to_i64().unwrap();
    let mut ids = Vec::new();
    let mut k = 0usize;
    for i in 0..t.len() {
        if num[i] < count[i] {
            if k.is_multiple_of(every) {
                failed[i] = true;
                dest[i] = -1;
                ids.push(t.index()[i]);
            }
            k += 1;
        }
    }
    t.set("failed", Column::Bool(failed)).unwrap();
    t.set("destination", Column::I64(dest)).unwrap();
    ids
}

/// Problems with the leg structure of `trips` (sorted by trip ID): trip
/// numbers 1..count in each (tour, direction), each trip starting where the
/// one before it in the leg ended, and the legs anchored at the tour's
/// origin and destination.
fn leg_problems(trips: &Table, tours: &Table) -> Vec<String> {
    let mut out = Vec::new();
    let tour = trips.column("tour_id").unwrap().to_i64().unwrap();
    let outbound = match trips.column("outbound").unwrap() {
        Column::Bool(v) => v.clone(),
        other => panic!("outbound is {}", other.dtype()),
    };
    let num = trips.column("trip_num").unwrap().to_i64().unwrap();
    let count = trips.column("trip_count").unwrap().to_i64().unwrap();
    let origin = trips.column("origin").unwrap().to_i64().unwrap();
    let dest = trips.column("destination").unwrap().to_i64().unwrap();
    let at = tours.positions_by_id().unwrap();
    let t_dest = tours.column("destination").unwrap().to_f64().unwrap();
    let t_orig = tours.column("origin").unwrap().to_f64().unwrap();
    for i in 0..trips.len() {
        let id = trips.index()[i];
        let r = at[&tour[i]];
        let (leg_start, leg_end) = if outbound[i] {
            (t_orig[r] as i64, t_dest[r] as i64)
        } else {
            (t_dest[r] as i64, t_orig[r] as i64)
        };
        let first = num[i] == 1;
        if first && origin[i] != leg_start {
            out.push(format!(
                "trip {id}: origin {} is not the leg start {leg_start}",
                origin[i]
            ));
        }
        if num[i] == count[i] && dest[i] != leg_end {
            out.push(format!(
                "trip {id}: destination {} is not the leg end {leg_end}",
                dest[i]
            ));
        }
        if !first {
            let ok = i > 0
                && tour[i - 1] == tour[i]
                && outbound[i - 1] == outbound[i]
                && num[i - 1] == num[i] - 1
                && count[i - 1] == count[i];
            if !ok {
                out.push(format!(
                    "trip {id}: trip_num {} does not follow its leg",
                    num[i]
                ));
            } else if origin[i] != dest[i - 1] {
                out.push(format!(
                    "trip {id}: origin {} is not the previous destination {}",
                    origin[i],
                    dest[i - 1]
                ));
            }
        }
        if !(1..=25).contains(&dest[i]) {
            out.push(format!("trip {id}: destination {} is not a zone", dest[i]));
        }
    }
    out
}

/// Run `trip_purpose_and_destination` from the reference tables at the
/// `trip_destination` checkpoint with every `every`-th intermediate trip
/// marked failed, optionally under an extra config layer.
fn rerun_case(
    case: &str,
    every: usize,
    override_dir: Option<&std::path::Path>,
) -> (Table, Vec<i64>) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let config = match override_dir {
        None => pipeline_support::case_config(case),
        Some(d) => {
            let pack = tm_abm::pack::Pack::open(pipeline_support::pack_root()).unwrap();
            let case_dir =
                tm_parity::fixtures::path(&format!("prototype_mtc/{case}/configs_override"));
            pack.config_with_overrides(&[d.to_path_buf(), case_dir])
                .unwrap()
        }
    };
    let mut p = tm_abm::pipeline::Pipeline::new(config, &[pipeline_support::data_dir()]).unwrap();
    p.load_skims(&skims).unwrap();
    let mut tables = reference.tables_at("trip_destination");
    let marked = mark_failed(&mut tables, every);
    p.restore_checkpoint("trip_destination", tables).unwrap();
    p.run_step(
        "trip_purpose_and_destination",
        tm_abm::steps::trip_purpose_and_destination::trip_purpose_and_destination,
    )
    .unwrap_or_else(|e| panic!("trip_purpose_and_destination failed: {e}"));
    (p.table("trips").unwrap().clone(), marked)
}

fn ledger_exercise(case: &str, what: &str, count: usize, problems: &[String], note: &str) {
    tm_parity::ledger::check(
        ASIM,
        "Model step: trip_purpose_and_destination",
        &format!("{case}, retry loop exercise ({what})"),
        &tm_parity::Comparison {
            criterion: "no ActivitySim result exists (no reference trip fails); untouched legs equal the reference exactly, rerun legs complete and chained, two runs identical".to_string(),
            count,
            failures: problems.len(),
            max_abs_err: 0.0,
            max_rel_err: 0.0,
            first_failure: problems
                .first()
                .map(|f| (0, f.clone(), "no problem".to_string())),
        },
        note,
    );
}

fn reruns_failed_trips(case: &str, every: usize) {
    let (ours, marked) = rerun_case(case, every, None);
    let (again, _) = rerun_case(case, every, None);
    let reference = ReferenceCheckpoints::read(case);
    let theirs = pipeline_support::reference_table(
        reference.table("trip_purpose_and_destination", "trips"),
        "trips",
    );
    let tours =
        pipeline_support::reference_table(reference.table("trip_destination", "tours"), "tours");
    let mut problems = Vec::new();
    let mut checks = 2usize;
    // Same trips, same columns, nothing failed.
    if ours.index() != theirs.index() {
        problems.push("the surviving trips differ from the reference trips".to_string());
    }
    if ours.column_names() != theirs.column_names() {
        problems.push(format!("columns {:?}", ours.column_names()));
    }
    // Legs of marked trips are rerun; every other trip equals the reference.
    let tour = ours.column("tour_id").unwrap().to_i64().unwrap();
    let outbound = match ours.column("outbound").unwrap() {
        Column::Bool(v) => v.clone(),
        other => panic!("outbound is {}", other.dtype()),
    };
    let at = ours.positions_by_id().unwrap();
    let mut legs: Vec<(i64, bool)> = marked
        .iter()
        .map(|id| (tour[at[id]], outbound[at[id]]))
        .collect();
    legs.sort_unstable();
    legs.dedup();
    let rerun: Vec<bool> = (0..ours.len())
        .map(|i| legs.binary_search(&(tour[i], outbound[i])).is_ok())
        .collect();
    let mut changed = 0usize;
    if problems.is_empty() {
        for c in theirs.column_names() {
            let (a, b) = (ours.column(c).unwrap(), theirs.column(c).unwrap());
            let fa = a.to_f64();
            let fb = b.to_f64();
            for i in 0..ours.len() {
                checks += 1;
                let same = a.take(&[i]) == b.take(&[i])
                    || matches!((&fa, &fb), (Some(x), Some(y)) if x[i].is_nan() && y[i].is_nan());
                if rerun[i] {
                    if !same && (c == "destination" || c == "purpose") {
                        changed += 1;
                    }
                } else if !same {
                    problems.push(format!("untouched trip {}: {c} differs", ours.index()[i]));
                }
            }
        }
    }
    checks += ours.len();
    problems.extend(leg_problems(&ours, &tours));
    checks += 1;
    // Bit for bit, so NaN logsums of last trips compare equal.
    let identical = |a: &Column, b: &Column| match (a, b) {
        (Column::F64(x), Column::F64(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| p.to_bits() == q.to_bits())
        }
        _ => a == b,
    };
    if again.index() != ours.index()
        || again.column_names() != ours.column_names()
        || again
            .column_names()
            .iter()
            .any(|c| !identical(again.column(c).unwrap(), ours.column(c).unwrap()))
    {
        problems.push("two runs differ".to_string());
    }
    let n_rerun = rerun.iter().filter(|&&b| b).count();
    let note = format!(
        "{} trips marked failed, {} legs and {n_rerun} trips rerun, none failed again; {changed} purposes or destinations changed on rerun",
        marked.len(),
        legs.len()
    );
    eprintln!("{case} retry: {note}; {} problems", problems.len());
    for pr in problems.iter().take(10) {
        eprintln!("  {pr}");
    }
    ledger_exercise(case, "failed trips rerun", checks, &problems, &note);
    assert!(problems.is_empty(), "{case}: retry loop problems");
    assert!(
        changed > 0,
        "{case}: the rerun changed nothing, so it did not run"
    );
}

#[test]
fn trip_purpose_and_destination_reruns_failed_trips_regress10() {
    reruns_failed_trips("regress10", 5);
}

#[test]
fn trip_purpose_and_destination_reruns_failed_trips_seed0_all() {
    reruns_failed_trips("seed0_all", 10);
}

/// With `fail_some_trips_for_testing` (trip_destination.yaml, set here in an
/// override layer), every trip number of every run loses its first
/// destination, so failures persist to `MAX_ITERATIONS`; the step then drops
/// the trips that still fail and repairs their legs with
/// `cleanup_failed_trips`.
#[test]
fn trip_purpose_and_destination_gives_up_and_cleans_up_regress10() {
    let case = "regress10";
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("trip_fail_override");
    std::fs::create_dir_all(&dir).unwrap();
    let base = std::fs::read_to_string(
        pipeline_support::pack_root()
            .join("configs")
            .join("trip_destination.yaml"),
    )
    .unwrap();
    std::fs::write(
        dir.join("trip_destination.yaml"),
        format!("{base}\nfail_some_trips_for_testing: True\n"),
    )
    .unwrap();
    let (ours, marked) = rerun_case(case, 5, Some(&dir));
    let reference = ReferenceCheckpoints::read(case);
    let before =
        pipeline_support::reference_table(reference.table("trip_destination", "trips"), "trips");
    let tours =
        pipeline_support::reference_table(reference.table("trip_destination", "tours"), "tours");
    let mut problems = leg_problems(&ours, &tours);
    if ours.has("failed") {
        problems.push("failed column kept".to_string());
    }
    let dropped = before.len() as i64 - ours.len() as i64;
    if dropped <= 0 {
        problems.push("no trip was dropped".to_string());
    }
    let note = format!(
        "{} trips marked failed; failures persisted to MAX_ITERATIONS; {dropped} trips dropped by cleanup_failed_trips, {} remain",
        marked.len(),
        ours.len()
    );
    eprintln!("{case} give up: {note}; {} problems", problems.len());
    for pr in problems.iter().take(10) {
        eprintln!("  {pr}");
    }
    ledger_exercise(
        case,
        "failures kept to MAX_ITERATIONS, then cleanup",
        ours.len() + 2,
        &problems,
        &note,
    );
    assert!(problems.is_empty(), "{case}: give-up path problems");
}

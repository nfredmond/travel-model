//! `mandatory_tour_frequency` and `mandatory_tour_scheduling` against
//! ActivitySim 1.6.0's own checkpoints, for all 5,000 households at seeds 0
//! and 1 and for the 10-household sample.
//!
//! Each step test starts from every reference table current at the
//! checkpoint before the step (`cdap_simulate` for mandatory tour frequency,
//! `mandatory_tour_frequency` for scheduling), runs the Rust step, and
//! compares every table the reference wrote at the step's checkpoint: the
//! same set of tables, then for each table the index name and values, the
//! column names in order, each column's dtype, and every value (exact
//! except floats, which must be within `ACTIVITYSIM_FLOAT`).
//!
//! For mandatory tour frequency that is `tours` (whose index is the tour
//! ID) and `persons`; for scheduling it is `tours` (with the chosen `tdd`,
//! `start`, `end`, and `duration`) and `person_windows`. So every tour ID,
//! tour count, chosen period, and time window must match exactly.
//!
//! The same step tests also run on the 100-household trace run
//! (`trace/_runs/instrumented`), whose recorded scheduling logsums
//! `scheduling_logsums_match_trace` compares value by value.
//!
//! These steps are not chained to the earlier ones here.

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, case_config, checkpoint_before, compare_checkpoint,
    data_dir, new_pipeline, skim_source,
};
use std::collections::HashSet;

use tm_abm::pipeline::Pipeline;
use tm_abm::scheduling::logsums::compute_tour_scheduling_logsums;
use tm_abm::scheduling::settings::TourSchedulingSettings;
use tm_abm::scheduling::timetable::{person_timetable, tdd_alts, tdd_alts_frame};
use tm_abm::scheduling::vectorize::tdd_interaction_dataset;
use tm_abm::steps::mandatory_scheduling::{TOUR_SEGMENT_COL, mandatory_tours_with_segments};
use tm_abm::steps::tables::persons_merged;
use tm_abm::tours::canonical_ids::canonical_tours;
use tm_abm::tours::table::{labels, merge_on_right_index};
use tm_core::table::Column;
use tm_expr::value::Frame;
use tm_parity::tolerances;

/// The 100-household trace run (base seed 0) whose calls the trace records.
const TRACE_RUN: &str = "trace/_runs/instrumented";

const STEP: &str = "step test";

/// What the reference wrote that this test checks one by one: the number of
/// tours and, after scheduling, the number of tours with a chosen period.
fn tour_counts(reference: &ReferenceCheckpoints, step: &str) -> (usize, usize) {
    let tours = reference.table(step, "tours");
    let n = tours.i64("tour_id").len();
    let scheduled = if tours.names.iter().any(|c| c == "tdd") {
        match tours.column("tdd") {
            Column::I64(v) => v.len(),
            Column::F64(v) => v.iter().filter(|x| !x.is_nan()).count(),
            other => panic!("tours.tdd is {}", other.dtype()),
        }
    } else {
        0
    };
    (n, scheduled)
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
    let elapsed = t0.elapsed();
    eprintln!("{case} {step}: {elapsed:.2?}");
    let (tours, scheduled) = tour_counts(&reference, step);
    let extra = if step == "mandatory_tour_scheduling" {
        format!("{tours} tours, {scheduled} with chosen tdd, start, end, and duration")
    } else {
        format!("{tours} tours created")
    };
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
    mandatory_tour_frequency_seed0_all: "seed0_all", "mandatory_tour_frequency";
    mandatory_tour_frequency_seed1_all: "seed1_all", "mandatory_tour_frequency";
    mandatory_tour_frequency_regress10: "regress10", "mandatory_tour_frequency";
    mandatory_tour_scheduling_seed0_all: "seed0_all", "mandatory_tour_scheduling";
    mandatory_tour_scheduling_seed1_all: "seed1_all", "mandatory_tour_scheduling";
    mandatory_tour_scheduling_regress10: "regress10", "mandatory_tour_scheduling";
    mandatory_tour_frequency_trace100: "trace/_runs/instrumented", "mandatory_tour_frequency";
    mandatory_tour_scheduling_trace100: "trace/_runs/instrumented", "mandatory_tour_scheduling";
}

/// The `eval_nl_logsums` calls of the trace's scheduling step, in order:
/// label and recorded logsums file.
fn recorded_logsum_calls() -> Vec<(String, String)> {
    let index = tm_parity::fixtures::read_json(
        "prototype_mtc/trace/10_mandatory_tour_scheduling/index.json",
    );
    index["calls"]
        .as_array()
        .expect("calls")
        .iter()
        .filter(|c| c["kind"] == "eval_nl_logsums")
        .map(|c| {
            (
                c["label"].as_str().expect("label").to_string(),
                c["files"]["logsums"].as_str().expect("file").to_string(),
            )
        })
        .collect()
}

fn cat_codes(c: &Column) -> Vec<i32> {
    match c {
        Column::Cat { codes, .. } => codes.clone(),
        other => panic!("expected a categorical, found {}", other.dtype()),
    }
}

/// Every scheduling logsum of the trace run against the recorded value
/// (`ACTIVITYSIM_FLOAT`), batch by batch in upstream's order: tour number
/// 1 then 2, segments work, school, univ. Each batch is built with the
/// engine's own functions from the timetable as it stood before the batch:
/// the starting `person_windows`, plus the reference's tour-1 choices for
/// tour number 2. The logsums draw lognormal wait times from each tour's
/// stream once, as the step does, so the draws match too.
#[test]
fn scheduling_logsums_match_trace() {
    let reference = ReferenceCheckpoints::read(TRACE_RUN);
    let skims = skim_source();
    let mut p = new_pipeline(TRACE_RUN, &skims);
    let before = "mandatory_tour_frequency";
    p.restore_checkpoint(before, reference.tables_at(before))
        .expect("restore");
    let after = reference.table("mandatory_tour_scheduling", "tours");
    let after_ids = after.i64("tour_id");
    let after_tdd = after.i64("tdd");
    let recorded = recorded_logsum_calls();
    assert_eq!(recorded.len(), 5, "{recorded:?}");
    let mut ours_all = Vec::new();
    let mut theirs_all = Vec::new();
    let mut batches = Vec::new();
    p.run_step("mandatory_tour_scheduling", |p| {
        let model = TourSchedulingSettings::read(p, "mandatory_tour_scheduling.yaml")?;
        let tours = p.dataframe("tours")?;
        let pm = persons_merged(p)?;
        let mt = mandatory_tours_with_segments(&tours, &pm)?.expect("mandatory tours");
        let alts = tdd_alts(p)?;
        let alts_frame = tdd_alts_frame(&alts);
        let (tt, _) = person_timetable(p, &alts)?;
        p.set_timetable(Some(tt));
        let nums = mt.column("tour_num")?.to_i64().expect("ints");
        let segs = labels(mt.column(TOUR_SEGMENT_COL)?, "seg")?;
        let mut next = 0;
        for tour_num in [1i64, 2] {
            for seg in ["work", "school", "univ"] {
                let mut rows: Vec<usize> = (0..mt.len())
                    .filter(|&i| nums[i] == tour_num && segs[i].as_deref() == Some(seg))
                    .collect();
                if rows.is_empty() {
                    continue;
                }
                rows.sort_by_key(|&i| mt.index()[i]);
                let batch = mt.take(&rows);
                let merged = merge_on_right_index(&batch, "person_id", &pm, ("", "_y"))?;
                let mut alt_tdd = tdd_interaction_dataset(
                    p.timetable().expect("timetable"),
                    &merged,
                    &alts_frame,
                    "person_id",
                )?;
                let logsums = compute_tour_scheduling_logsums(
                    p,
                    &mut alt_tdd,
                    &Frame::from_table(&merged),
                    seg,
                    &model,
                )?;
                // The recorded call holds one logsum per distinct (tour,
                // out_period, in_period), in first-occurrence order.
                let out = cat_codes(alt_tdd.column("out_period").expect("out_period"));
                let inp = cat_codes(alt_tdd.column("in_period").expect("in_period"));
                let mut seen = HashSet::new();
                let mut ids = Vec::new();
                let mut ours = Vec::new();
                for i in 0..alt_tdd.len() {
                    if seen.insert((alt_tdd.index.values[i], out[i], inp[i])) {
                        ids.push(alt_tdd.index.values[i]);
                        ours.push(logsums[i]);
                    }
                }
                let (label, file) = &recorded[next];
                next += 1;
                assert!(
                    label.ends_with(&format!("tour_{tour_num}.{seg}.compute_logsums.logsums")),
                    "batch order: {label}"
                );
                let f = tm_parity::parquet::read(&format!(
                    "prototype_mtc/trace/10_mandatory_tour_scheduling/{file}"
                ));
                assert_eq!(ids, f.i64("tour_id"), "{label}: rows");
                let theirs = f.column("logsum").to_f64().expect("floats");
                batches.push(format!("{label}: {} logsums", ours.len()));
                ours_all.extend(ours);
                theirs_all.extend(theirs);
            }
            // Before tour number 2: the reference's tour-1 choices.
            if tour_num == 1 {
                let pid = mt.column("person_id")?.to_i64().expect("ints");
                let mut persons = Vec::new();
                let mut tdds = Vec::new();
                for (i, id) in mt.index().iter().enumerate() {
                    if nums[i] == 1 {
                        let k = after_ids.iter().position(|a| a == id).expect("tour");
                        persons.push(pid[i]);
                        tdds.push(after_tdd[k]);
                    }
                }
                p.timetable_mut()
                    .expect("timetable")
                    .assign(&persons, &tdds)
                    .expect("assign");
            }
        }
        assert_eq!(next, recorded.len(), "every recorded batch was compared");
        p.set_timetable(None);
        Ok(())
    })
    .expect("logsum batches");
    let cmp = tm_parity::compare_f64(&ours_all, &theirs_all, tolerances::ACTIVITYSIM_FLOAT);
    eprintln!(
        "scheduling logsums: {} values, {} outside, worst abs {:e} rel {:e}; {}",
        cmp.count,
        cmp.failures,
        cmp.max_abs_err,
        cmp.max_rel_err,
        batches.join("; ")
    );
    tm_parity::ledger::check(
        ASIM,
        "Scheduling logsums by time period (vectorize_tour_scheduling.py)",
        "trace run, 100 households, seed 0, mandatory_tour_scheduling",
        &cmp,
        &batches.join("; "),
    );
}

/// The canonical tour labels of the pack, checked against every mandatory
/// tour ID ActivitySim wrote: `tour_id = person_id * 41 + position`, with
/// `work1` at 39 (as upstream's `set_tour_index` builds it,
/// `canonical_ids.py:355-431`).
#[test]
fn canonical_tour_ids_match_reference() {
    let p = Pipeline::new(case_config("regress10"), &[data_dir()]).expect("pipeline");
    let labels = canonical_tours(&p).expect("canonical tours");
    assert_eq!(labels.len(), 41, "{labels:?}");
    let mut checked = 0;
    for case in pipeline_support::CASES {
        let reference = ReferenceCheckpoints::read(case);
        let tours = reference.table("mandatory_tour_frequency", "tours");
        let ids = tours.i64("tour_id");
        let person = tours.i64("person_id");
        let num = tours.i64("tour_type_num");
        let tt = match tours.column("tour_type") {
            Column::Cat {
                codes, categories, ..
            } => codes
                .iter()
                .map(|&k| categories[k as usize].clone())
                .collect::<Vec<_>>(),
            Column::Str(v) => v.iter().map(|s| s.clone().unwrap()).collect(),
            other => panic!("tour_type is {}", other.dtype()),
        };
        for i in 0..ids.len() {
            let label = format!("{}{}", tt[i], num[i]);
            let pos = labels.iter().position(|l| *l == label).expect("label") as i64;
            assert_eq!(
                ids[i],
                person[i] * labels.len() as i64 + pos,
                "{case} row {i}"
            );
            checked += 1;
        }
    }
    assert!(checked > 0);
    let cmp = tm_parity::Comparison {
        criterion: "tour_id = person_id x number of canonical labels + label position, exact"
            .to_string(),
        count: checked,
        failures: 0,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: None,
    };
    tm_parity::ledger::check(
        ASIM,
        "Canonical tour IDs (canonical_ids.py)",
        "seed0_all, seed1_all, regress10 mandatory tours",
        &cmp,
        &format!(
            "{} canonical tour labels; {checked} mandatory tour IDs rebuilt from person, type, and number",
            labels.len()
        ),
    );
}

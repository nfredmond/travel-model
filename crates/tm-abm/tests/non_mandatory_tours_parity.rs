//! `non_mandatory_tour_frequency`, `non_mandatory_tour_destination`, and
//! `non_mandatory_tour_scheduling` against ActivitySim 1.6.0's own
//! checkpoints, for all 5,000 households at seeds 0 and 1, the 10-household
//! sample, and the 100-household trace run.
//!
//! Each step test starts from every reference table current at the
//! checkpoint before the step (`joint_tour_scheduling` for frequency, then
//! each non-mandatory step's predecessor), runs the Rust step, and compares
//! every table the reference wrote at the step's checkpoint: the same set
//! of tables, then for each table the index name and values, the column
//! names in order, each column's dtype, and every value (exact except
//! floats, which must be within `ACTIVITYSIM_FLOAT`).
//!
//! - Frequency writes `tours` (every tour ID, so every tour count) and
//!   `persons` (`non_mandatory_tour_frequency` and the annotations).
//! - Destination writes `tours`: every non-mandatory tour's `destination`
//!   (exact, a float64 column) and `destination_logsum` (float).
//! - Scheduling writes `tours` (`tdd`, `start`, `end`, `duration`) and
//!   `person_windows`.
//!
//! `interaction_simulate_matches_trace` replays the eight recorded
//! `interaction_simulate` calls of the trace run's frequency step (one per
//! person type) through [`interaction_simulate`]: choices and uniforms
//! exact, probabilities within `ACTIVITYSIM_FLOAT`.

mod pipeline_support;

use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, new_pipeline,
    skim_source,
};
use tm_abm::interaction_simulate::{InteractionSimulateCall, interaction_simulate};
use tm_abm::pipeline::{Pipeline, StepFn};
use tm_abm::scheduling::expressions::overlap_locals;
use tm_abm::scheduling::timetable::{person_timetable, tdd_alts, with_timetable};
use tm_abm::steps::expressions::annotate_preprocessor;
use tm_abm::steps::non_mandatory_destination::non_mandatory_tour_destination;
use tm_abm::steps::non_mandatory_scheduling::non_mandatory_tour_scheduling;
use tm_abm::steps::non_mandatory_tour_frequency::{
    NonMandatoryTourFrequencySettings, alternatives_frame, non_mandatory_tour_frequency,
    read_alternatives,
};
use tm_abm::steps::tables::persons_merged;
use tm_abm::tours::table::labels;
use tm_core::table::Column;
use tm_expr::value::Frame;
use tm_parity::{Comparison, tolerances};

/// The 100-household trace run (base seed 0) whose calls the trace records.
const TRACE_RUN: &str = "trace/_runs/instrumented";

const MODE: &str = "step test";

fn step_fn(step: &str) -> StepFn {
    match step {
        "non_mandatory_tour_frequency" => non_mandatory_tour_frequency,
        "non_mandatory_tour_destination" => non_mandatory_tour_destination,
        "non_mandatory_tour_scheduling" => non_mandatory_tour_scheduling,
        other => panic!("no step {other} in this test"),
    }
}

/// Counts of what the reference wrote that the comparison checks one by
/// one: non-mandatory tours, and those with a destination or a chosen tdd.
fn counts(reference: &ReferenceCheckpoints, step: &str) -> (usize, usize, usize) {
    let tours = reference.table(step, "tours");
    let cat = match tours.column("tour_category") {
        Column::Cat {
            codes, categories, ..
        } => codes
            .iter()
            .map(|&k| categories[k as usize].clone())
            .collect::<Vec<_>>(),
        other => panic!("tour_category is {}", other.dtype()),
    };
    let nm: Vec<usize> = (0..cat.len())
        .filter(|&i| cat[i] == "non_mandatory")
        .collect();
    let present = |c: &str| -> usize {
        let v = tours.column(c).to_f64().expect("numeric");
        nm.iter().filter(|&&i| !v[i].is_nan()).count()
    };
    (nm.len(), present("destination"), present("tdd"))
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
    let (nm, with_dest, with_tdd) = counts(&reference, step);
    let extra = match step {
        "non_mandatory_tour_frequency" => {
            format!("{nm} non-mandatory tours created")
        }
        "non_mandatory_tour_destination" => {
            format!("{nm} non-mandatory tours, {with_dest} with a chosen destination")
        }
        _ => format!(
            "{nm} non-mandatory tours, {with_tdd} with chosen tdd, start, end, and duration"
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
    non_mandatory_tour_frequency_seed0_all: "seed0_all", "non_mandatory_tour_frequency";
    non_mandatory_tour_frequency_seed1_all: "seed1_all", "non_mandatory_tour_frequency";
    non_mandatory_tour_frequency_regress10: "regress10", "non_mandatory_tour_frequency";
    non_mandatory_tour_frequency_trace100: "trace/_runs/instrumented", "non_mandatory_tour_frequency";
    non_mandatory_tour_destination_seed0_all: "seed0_all", "non_mandatory_tour_destination";
    non_mandatory_tour_destination_seed1_all: "seed1_all", "non_mandatory_tour_destination";
    non_mandatory_tour_destination_regress10: "regress10", "non_mandatory_tour_destination";
    non_mandatory_tour_destination_trace100: "trace/_runs/instrumented", "non_mandatory_tour_destination";
    non_mandatory_tour_scheduling_seed0_all: "seed0_all", "non_mandatory_tour_scheduling";
    non_mandatory_tour_scheduling_seed1_all: "seed1_all", "non_mandatory_tour_scheduling";
    non_mandatory_tour_scheduling_regress10: "regress10", "non_mandatory_tour_scheduling";
    non_mandatory_tour_scheduling_trace100: "trace/_runs/instrumented", "non_mandatory_tour_scheduling";
}

/// A recorded call of the frequency step: its label and files.
struct RecordedCall {
    label: String,
    files: serde_json::Value,
}

fn recorded_calls(kind: &str) -> Vec<RecordedCall> {
    let index = tm_parity::fixtures::read_json(
        "prototype_mtc/trace/16_non_mandatory_tour_frequency/index.json",
    );
    index["calls"]
        .as_array()
        .expect("calls")
        .iter()
        .filter(|c| c["kind"] == kind)
        .map(|c| RecordedCall {
            label: c["label"].as_str().unwrap_or_default().to_string(),
            files: c["files"].clone(),
        })
        .collect()
}

fn trace_file(name: &str) -> tm_parity::parquet::Frame {
    tm_parity::parquet::read(&format!(
        "prototype_mtc/trace/16_non_mandatory_tour_frequency/{name}"
    ))
}

/// The eight `interaction_simulate` calls of the trace run's
/// `non_mandatory_tour_frequency`, replayed in order inside the step (so
/// the random streams are the step's): the choosers are rebuilt from the
/// checkpoint before the step with the step's own preprocessing, then each
/// person type's segment runs through [`interaction_simulate`]. Choices
/// (alternative row numbers) and uniforms must match exactly; probabilities
/// within `ACTIVITYSIM_FLOAT`.
#[test]
fn interaction_simulate_matches_trace() {
    let reference = ReferenceCheckpoints::read(TRACE_RUN);
    let skims = skim_source();
    let mut p = new_pipeline(TRACE_RUN, &skims);
    let step = "non_mandatory_tour_frequency";
    let before = checkpoint_before(&reference, step);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    let calls = recorded_calls("interaction_simulate");
    let probs_calls = recorded_calls("utils_to_probs");
    let choice_calls = recorded_calls("make_choices");
    assert_eq!(calls.len(), 8, "eight recorded calls");

    let mut choices_checked = 0usize;
    let mut choice_failures = 0usize;
    let mut rands_checked = 0usize;
    let mut rand_failures = 0usize;
    let mut first_failure: Option<(usize, String, String)> = None;
    let mut ours_probs = Vec::new();
    let mut theirs_probs = Vec::new();
    let mut notes = Vec::new();
    p.run_step(step, |p: &mut Pipeline| {
        let settings = NonMandatoryTourFrequencySettings::read(p, &format!("{step}.yaml"))?;
        let constants: Vec<(String, tm_expr::Value)> =
            tm_abm::host::mapping_names(&settings.constants)
                .into_iter()
                .collect();
        let alternatives = read_alternatives(p)?;
        let alts_frame = alternatives_frame(&alternatives)?;
        let pm = persons_merged(p)?;
        let activity = labels(pm.column("cdap_activity")?, "cdap_activity")?;
        let rows: Vec<usize> = (0..pm.len())
            .filter(|&i| matches!(activity[i].as_deref(), Some("M") | Some("N")))
            .collect();
        let mut choosers = pm.take(&rows);
        let mut locals = overlap_locals(&["person_max_window", "person_available_periods"]);
        locals.extend(constants.iter().cloned());
        let tdd = tdd_alts(p)?;
        let (tt, _) = person_timetable(p, &tdd)?;
        with_timetable(p, tt, |p| {
            annotate_preprocessor(p, &mut choosers, settings.preprocessor.as_ref(), &locals)
        })?;
        let spec = p.config().spec(&settings.spec)?;
        let ptype = choosers.column("ptype")?.to_i64().expect("ints");
        let mut k = 0;
        for seg in &settings.spec_segments {
            let rows: Vec<usize> = (0..choosers.len())
                .filter(|&i| ptype[i] == seg.ptype)
                .collect();
            if rows.is_empty() {
                continue;
            }
            let call = &calls[k];
            assert_eq!(
                call.label,
                format!("{step}.{}.interaction_simulate", seg.name),
                "call order"
            );
            let segment = Frame::from_table(&choosers.take(&rows));
            let coefficients = p.config().coefficients(&seg.coefficients)?;
            let seg_spec = p
                .config()
                .coefficient_matrix(&spec.select_columns(&[seg.name.as_str()])?, &coefficients)?;
            let r = interaction_simulate(
                p,
                &InteractionSimulateCall {
                    choosers: &segment,
                    alternatives: &alts_frame,
                    spec: &seg_spec,
                    uses_skims: false,
                    locals: &constants,
                    sample_size: None,
                    trace_label: &format!("{step}.{}", seg.name),
                },
            )?;
            // choices
            let rec = trace_file(call.files["choices"].as_str().expect("file"));
            assert_eq!(
                r.chooser_ids,
                rec.i64("person_id"),
                "{}: choosers",
                call.label
            );
            let theirs = rec.i64("choice");
            for (i, (a, e)) in r.choices.iter().zip(&theirs).enumerate() {
                choices_checked += 1;
                if a != e {
                    choice_failures += 1;
                    if first_failure.is_none() {
                        first_failure = Some((
                            choices_checked,
                            format!("{} person {}: {a}", call.label, r.chooser_ids[i]),
                            e.to_string(),
                        ));
                    }
                }
            }
            // uniforms (make_choices records them with the positions)
            let mc = &choice_calls[k];
            assert!(mc.label.starts_with(&format!("{step}.{}.", seg.name)));
            let rec = trace_file(mc.files["choices"].as_str().expect("file"));
            let rands = rec.column("rand").to_f64().expect("floats");
            let positions = rec.column("choice").to_i64().expect("ints");
            for i in 0..rands.len() {
                rands_checked += 1;
                if rands[i].to_bits() != r.rands[i].to_bits()
                    || positions[i] != i64::from(r.positions[i])
                {
                    rand_failures += 1;
                }
            }
            // probabilities, row-major
            let pc = &probs_calls[k];
            let rec = trace_file(pc.files["probs"].as_str().expect("file"));
            let n_alts = r.sample_size;
            let cols: Vec<Vec<f64>> = (0..n_alts)
                .map(|j| rec.column(&format!("c{j}")).to_f64().expect("floats"))
                .collect();
            for i in 0..r.chooser_ids.len() {
                for (j, col) in cols.iter().enumerate() {
                    theirs_probs.push(col[i]);
                    ours_probs.push(r.probs[i * n_alts + j]);
                }
            }
            notes.push(format!("{}: {} choosers", seg.name, r.chooser_ids.len()));
            k += 1;
        }
        assert_eq!(k, calls.len(), "every recorded call was replayed");
        Ok(())
    })
    .expect("replay");

    let pcmp = tm_parity::compare_f64(&ours_probs, &theirs_probs, tolerances::ACTIVITYSIM_FLOAT);
    eprintln!(
        "interaction_simulate: {choices_checked} choices, {choice_failures} differ; {rands_checked} uniforms and positions, {rand_failures} differ; {} probabilities, {} outside, worst abs {:e} rel {:e}; {}",
        pcmp.count,
        pcmp.failures,
        pcmp.max_abs_err,
        pcmp.max_rel_err,
        notes.join("; ")
    );
    let cmp = Comparison {
        criterion: "choices, uniforms, and chosen positions exact; probabilities within 1e-8 + 1e-6 x reference".to_string(),
        count: choices_checked + rands_checked + pcmp.count,
        failures: choice_failures + rand_failures + pcmp.failures,
        max_abs_err: pcmp.max_abs_err,
        max_rel_err: pcmp.max_rel_err,
        first_failure: first_failure.or(pcmp.first_failure.clone()),
    };
    tm_parity::ledger::check(
        ASIM,
        "Interaction simulate (core/interaction_simulate.py)",
        "trace run, 100 households, seed 0, non_mandatory_tour_frequency",
        &cmp,
        &format!(
            "8 recorded calls; {choices_checked} choices, {rands_checked} uniforms, {} probabilities; {}",
            pcmp.count,
            notes.join("; ")
        ),
    );
}

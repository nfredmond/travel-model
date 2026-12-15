//! Every `prototype_mtc` model step, chained from raw inputs in the order
//! the settings list them, against ActivitySim 1.6.0's checkpoints.
//!
//! Step tests elsewhere start each step from ActivitySim's own tables. This
//! test starts from the input files and feeds each step the tables the Rust
//! engine itself produced, so an error in one step would carry into the next.
//! After every step, every table ActivitySim wrote at that checkpoint is
//! compared: the same set of tables, then index, column order, dtypes, and
//! every value (exact, except floats within `ACTIVITYSIM_FLOAT`).
//!
//! The list of steps is not written here. It is the model list from the
//! settings, up to the output steps (`write_data_dictionary` onward), and
//! the test fails unless that is 29 steps, all implemented. For regress10
//! and both full base cases we continue through the four output steps and summarize.
//!
//! Three cases are populations ActivitySim itself does not finish: with no
//! worker it stops in `free_parking`, and with no household of two or more
//! persons it stops in `joint_tour_frequency`, because `simple_simulate`
//! asserts it has at least one chooser (`core/simulate.py:1861`). For those
//! the chain is compared up to ActivitySim's last checkpoint, and the engine
//! must then stop in the same step.

mod matrix_support;
mod output_support;
mod pipeline_support;

use std::time::{Duration, Instant};

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, case_config, compare_checkpoint, data_dir, new_pipeline,
    record, reference_table, skim_source,
};
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::step_function;
use tm_core::table::Table;
use tm_parity::fixtures;

const MODE: &str = "chained from raw inputs, all implemented steps";

/// First output step after the common 29-step choice chain.
const FIRST_OUTPUT_STEP: &str = "write_data_dictionary";

/// The settings' model steps: the model list before the output steps.
fn model_steps(case: &str) -> Vec<String> {
    let models = case_config(case)
        .settings()
        .models()
        .expect("models list")
        .expect("settings list the models");
    models
        .into_iter()
        .take_while(|s| s != FIRST_OUTPUT_STEP)
        .collect()
}

/// Run `steps` from raw inputs, comparing every table after every step.
/// Returns the pipeline, the totals, and the steps whose tables differed.
fn run_chain(case: &str, steps: &[String], mode: &str) -> (Pipeline, Totals, Vec<String>) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    if matches!(case, "regress10" | "seed0_all" | "seed1_all") {
        let dir = std::env::temp_dir().join(format!(
            "tm-base-export-{}-{}-{case}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        p.set_output_dir(Some(dir));
    }

    let mut failed_steps = Vec::new();
    let mut all = Totals::default();
    let mut run_time = Duration::ZERO;
    for step in steps {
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
        if all.first_failure.is_none() {
            all.first_failure = totals.first_failure.clone();
        }
        // Record every step before failing on any of them.
        let r = std::panic::catch_unwind(|| record(step, case, mode, &totals));
        if totals.failures > 0 || r.is_err() {
            failed_steps.push(step.clone());
        }
    }
    eprintln!(
        "{case}: {} steps in {run_time:.2?}; {}",
        steps.len(),
        all.note()
    );
    (p, all, failed_steps)
}

fn chained_test(case: &str) {
    let steps = model_steps(case);
    for step in &steps {
        assert!(
            step_function(step).is_some(),
            "{case}: model step {step} is not implemented"
        );
    }
    assert_eq!(
        steps.len(),
        29,
        "{case}: the model has 29 steps before {FIRST_OUTPUT_STEP}, found {steps:?}"
    );
    let (mut p, all, failed_steps) = run_chain(case, &steps, MODE);

    // One row for the chain as a whole. It passes only if every table after
    // every step matched.
    let note = format!(
        "{} steps, {} through {}; {}",
        steps.len(),
        steps.first().expect("a step"),
        steps.last().expect("a step"),
        all.note()
    );
    tm_parity::ledger::check(
        ASIM,
        "Model chain from raw inputs",
        &format!("{case}, every implemented step in model order"),
        &all.comparison(),
        &note,
    );
    assert!(
        failed_steps.is_empty(),
        "{case}: chained steps failed: {failed_steps:?}"
    );
    if p.output_dir().is_some() {
        check_exports(case, &mut p);
    }
}

fn check_exports(case: &str, p: &mut Pipeline) {
    let output = p.output_dir().unwrap().to_owned();
    eprintln!("Full output in {}", output.display());
    let source = fixtures::path(&format!("prototype_mtc/{case}/output"));
    let models = p.config().settings().models().unwrap().unwrap();
    assert_eq!(
        models[29..],
        [
            "write_data_dictionary",
            "track_skim_usage",
            "write_trip_matrices",
            "write_tables",
            "summarize"
        ]
    );
    for step in &models[29..33] {
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{case} {step}: {e}"));
        assert!(p.last_checkpoint().unwrap().tables.is_empty());
        if step == "track_skim_usage" {
            let observed =
                fixtures::read_json(&format!("prototype_mtc/{case}/output/skim_sets.json"));
            matrix_support::check_usage(case, p, &output, &source, &observed["used"]);
        }
    }
    assert_eq!(p.checkpoints().len(), 33);
    for name in ["data_dict.csv", "data_dict.txt"] {
        let records = |path: &std::path::Path| {
            output_support::read(&path.join(name))
                .split('\n')
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        tm_parity::ledger::check(
            ASIM,
            "Base end-of-run reports",
            &format!("{case} {name}"),
            &tm_parity::compare_exact(&records(&output), &records(&source)),
            "Table order, shapes, first definition, types and line formatting",
        );
    }
    let list = |dir: &std::path::Path| {
        let mut tables = std::fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|s| s.starts_with("final_") && s.ends_with(".csv"))
            .collect::<Vec<_>>();
        tables.sort();
        tables
    };
    let expected = list(&source);
    assert_eq!(expected.len(), 8);
    assert_eq!(list(&output), expected);
    for file in expected {
        output_support::csv(case, &file, &output, &source);
    }
    let meta = ["am", "ea", "ev", "md", "pm"].map(|label| {
        fixtures::read_json(&format!(
            "prototype_mtc/{case}/trip_matrices/trips_{label}.json"
        ))
    });
    matrix_support::check_matrices("prototype_mtc", case, &output, p, &meta);
    p.run_model(&models[33])
        .unwrap_or_else(|e| panic!("{case} summarize: {e}"));
    assert_eq!(p.checkpoints().len(), 34);
    let reports = source.join("summarize");
    let report_names = |dir: &std::path::Path| {
        let mut names = std::fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|s| s.ends_with(".csv"))
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let names = report_names(&reports);
    assert_eq!(names.len(), 24);
    assert_eq!(report_names(&output.join("summarize")), names);
    assert!(p.last_checkpoint().unwrap().tables.is_empty());
    for file in names {
        output_support::csv(case, &file, &output.join("summarize"), &reports);
    }
    std::fs::remove_dir_all(output).unwrap();
}

/// A population ActivitySim does not finish. Where it stopped comes from
/// the fixture manifest, which the builder filled from ActivitySim's own
/// traceback and checkpoints. Every step ActivitySim completed is compared
/// as in [`chained_test`]; then the engine must stop in the step ActivitySim
/// stopped in, with an error that says no chooser qualified.
fn chain_until_activitysim_stops(case: &str) {
    let manifest = fixtures::read_json("prototype_mtc/manifest.json");
    let stop = &manifest["cases"][case]["activitysim_stops"];
    let stop_step = stop["step"]
        .as_str()
        .unwrap_or_else(|| panic!("{case}: the manifest records no stop"))
        .to_string();
    let last_checkpoint = stop["last_checkpoint"].as_str().expect("last_checkpoint");
    assert_eq!(
        (stop["error"].as_str(), stop["statement"].as_str()),
        (Some("AssertionError"), Some("assert len(choosers) > 0")),
        "{case}: ActivitySim stopped for another reason: {stop}"
    );

    let all_steps = model_steps(case);
    let at = all_steps
        .iter()
        .position(|s| *s == stop_step)
        .unwrap_or_else(|| panic!("{case}: {stop_step} is not a model step"));
    let steps = &all_steps[..at];
    assert_eq!(
        steps.last().map(String::as_str),
        Some(last_checkpoint),
        "{case}: ActivitySim's last checkpoint is the step before {stop_step}"
    );
    let reference = ReferenceCheckpoints::read(case);
    assert_eq!(
        reference.names.last().map(String::as_str),
        Some(last_checkpoint),
        "{case}: the reference pipeline ends at {last_checkpoint}"
    );

    let mode = "chained from raw inputs, to the step where ActivitySim stops";
    let (mut p, mut all, failed_steps) = run_chain(case, steps, mode);

    // The stop itself.
    all.checks += 1;
    let stopped = match p.run_model(&stop_step) {
        Ok(()) => {
            all.failures += 1;
            format!("{stop_step} ran, where ActivitySim stops")
        }
        Err(e) => {
            let msg = e.to_string();
            if !msg.contains("at least one chooser") {
                all.failures += 1;
            }
            msg
        }
    };
    eprintln!("{case}: {stop_step}: {stopped}");
    let note = format!(
        "{} steps compared, {} through {}; {}; then {stop_step}, where ActivitySim raises {} ({}, {}) and the engine stops with: {stopped}",
        steps.len(),
        steps.first().expect("a step"),
        last_checkpoint,
        all.note(),
        stop["error"].as_str().unwrap_or_default(),
        stop["function"].as_str().unwrap_or_default(),
        stop["raised_at"].as_str().unwrap_or_default(),
    );
    tm_parity::ledger::check(
        ASIM,
        "Model chain to the step where ActivitySim stops",
        &format!("{case}, stops in {stop_step} for want of a chooser"),
        &all.comparison(),
        &note,
    );
    assert!(
        failed_steps.is_empty(),
        "{case}: chained steps failed: {failed_steps:?}"
    );
}

/// The rows of `t` in increasing ID order.
fn sorted_by_id(t: &Table) -> Table {
    let mut order: Vec<usize> = (0..t.len()).collect();
    order.sort_by_key(|&r| t.index()[r]);
    t.take(&order)
}

/// A part of the population run alone, with the run option that lets a
/// model with no chooser make no choice
/// (`Pipeline::set_skip_models_without_choosers`), against ActivitySim.
///
/// ActivitySim does not finish these populations, so there is no run of
/// them to compare with. But without shadow pricing a household's results
/// do not depend on which other households are in the run: every random
/// stream belongs to a household, person, tour, or trip. So the reference
/// is ActivitySim's run of all 5,000 households (`seed0_all`): the engine
/// runs only the households of `part` (from `<part>/data`, with
/// `seed0_all`'s settings), and every household, person, tour, trip, and
/// joint tour participant row it ends with must be the row ActivitySim
/// ended with for the same ID, with no row missing or added.
fn part_matches_activitysim_full_run(part: &str, expect_skipped: &[&str]) {
    let full = "seed0_all";
    let steps = model_steps(full);
    assert_eq!(steps.len(), 29);
    let skims = skim_source();
    let dirs = [
        fixtures::path(&format!("prototype_mtc/{part}/data")),
        data_dir(),
    ];
    let mut p = Pipeline::new(case_config(full), &dirs).expect("pipeline");
    p.load_skims(&skims).expect("skims");
    p.set_skip_models_without_choosers(true);
    for step in &steps {
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{part}: {step} failed: {e}"));
    }
    assert_eq!(
        p.models_without_choosers(),
        expect_skipped,
        "{part}: the models that found no chooser"
    );

    let reference = ReferenceCheckpoints::read(full);
    let last = steps.last().expect("a step");
    let households: Vec<i64> = {
        let mut ids = p.table("households").expect("households").index().to_vec();
        ids.sort_unstable();
        ids
    };
    let mut all = Totals {
        values_only: true,
        ..Totals::default()
    };
    for name in [
        "households",
        "persons",
        "tours",
        "trips",
        "joint_tour_participants",
    ] {
        let theirs = reference_table(reference.table(last, name), name);
        let home: Vec<i64> = if name == "households" {
            theirs.index().to_vec()
        } else {
            theirs
                .column("household_id")
                .expect("household_id")
                .to_i64()
                .expect("integer household IDs")
        };
        let keep: Vec<usize> = (0..theirs.len())
            .filter(|&r| households.binary_search(&home[r]).is_ok())
            .collect();
        let theirs = sorted_by_id(&theirs.take(&keep));
        let ours = sorted_by_id(
            p.table(name)
                .unwrap_or_else(|_| panic!("{part}: no {name}")),
        );
        all.same_table(&ours, &theirs, name);
    }
    if all.failures > 0 {
        for pr in &all.problems {
            eprintln!("  {pr}");
        }
    }
    eprintln!(
        "{part} alone against its rows in {full}: {} failures; {}; models with no chooser: {:?}",
        all.failures,
        all.note(),
        p.models_without_choosers()
    );
    tm_parity::ledger::check(
        ASIM,
        "Model chain for part of the population, models without choosers skipped",
        &format!("{part} households run alone, against their rows in {full}"),
        &tm_parity::Comparison {
            criterion: "the same rows and columns; IDs, integers, booleans, and labels exact; floats within 1e-8 + 1e-6 x reference; number type (integer or float, and width) and category order not compared (pandas sets them from the whole run)".to_string(),
            ..all.comparison()
        },
        &format!(
            "{} households; 29 steps; a run option outside ActivitySim, which stops on this population; skipped for want of a chooser: {}; {}",
            households.len(),
            p.models_without_choosers().join(", "),
            all.note()
        ),
    );
}

// The run option on: each of the three populations ActivitySim does not
// finish, run alone, against the same households in its full run.

#[test]
fn no_workers_alone_match_their_rows_in_the_full_run() {
    part_matches_activitysim_full_run(
        "no_workers_seed0",
        &["free_parking", "atwork_subtour_frequency"],
    );
}

#[test]
fn one_person_households_alone_match_their_rows_in_the_full_run() {
    part_matches_activitysim_full_run("one_person_seed0", &["joint_tour_frequency"]);
}

#[test]
fn dormitory_alone_matches_its_rows_in_the_full_run() {
    part_matches_activitysim_full_run(
        "dorm_seed0",
        &[
            "free_parking",
            "joint_tour_frequency",
            "atwork_subtour_frequency",
        ],
    );
}

#[test]
fn chain_seed0_all() {
    chained_test("seed0_all");
}

#[test]
fn chain_seed1_all() {
    chained_test("seed1_all");
}

#[test]
fn chain_regress10() {
    chained_test("regress10");
}

// Shadow pricing on (see `shadow_pricing_parity.rs` for the cases): the
// pack's ctramp settings at two seeds, the daysim method with scaled size
// tables, the simulation method, and a warm start from saved prices.

#[test]
fn chain_sp_seed0() {
    chained_test("sp_seed0");
}

#[test]
fn chain_sp_seed1() {
    chained_test("sp_seed1");
}

#[test]
fn chain_sp_daysim_seed0() {
    chained_test("sp_daysim_seed0");
}

#[test]
fn chain_sp_simulation_seed0() {
    chained_test("sp_simulation_seed0");
}

#[test]
fn chain_sp_warm_seed0() {
    chained_test("sp_warm_seed0");
}

// ctramp with scaled size tables (what a real run uses), ctramp and daysim
// that converge, and the simulation method with a target threshold.

#[test]
fn chain_sp_scaled_seed0() {
    chained_test("sp_scaled_seed0");
}

#[test]
fn chain_sp_ctramp_converge_seed0() {
    chained_test("sp_ctramp_converge_seed0");
}

#[test]
fn chain_sp_daysim_converge_seed0() {
    chained_test("sp_daysim_converge_seed0");
}

#[test]
fn chain_sp_simulation_threshold_seed0() {
    chained_test("sp_simulation_threshold_seed0");
}

/// A 10-household sample with shadow pricing asked for: ActivitySim runs
/// location choice without it (ctramp needs a full run).
#[test]
fn chain_sample10_sp_seed0() {
    chained_test("sample10_sp_seed0");
}

// Input columns a real run carries: a land use `access_dist_transit` column
// (tour mode choice reads it for walk access to transit), and a households
// file of two households in five with their `sample_rate`.

#[test]
fn chain_access_dist_seed0() {
    chained_test("access_dist_seed0");
}

#[test]
fn chain_sampled_seed0() {
    chained_test("sampled_seed0");
}

// Populations with empty chooser sets, with the shadow pricing settings a
// real run uses. With no student, ActivitySim finishes: school location
// iterates over no choosers and no school tours are made.

#[test]
fn chain_no_students_seed0() {
    chained_test("no_students_seed0");
}

// With no worker (alone or as a dormitory of university students who do
// not work) ActivitySim stops in free_parking; with only one-person
// households it stops in joint_tour_frequency.

#[test]
fn chain_no_workers_seed0_stops_where_activitysim_stops() {
    chain_until_activitysim_stops("no_workers_seed0");
}

#[test]
fn chain_dorm_seed0_stops_where_activitysim_stops() {
    chain_until_activitysim_stops("dorm_seed0");
}

#[test]
fn chain_one_person_seed0_stops_where_activitysim_stops() {
    chain_until_activitysim_stops("one_person_seed0");
}

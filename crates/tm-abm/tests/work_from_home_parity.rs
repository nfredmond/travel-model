//! The work-from-home option (`packs/mtc-tm1/options/work_from_home`)
//! against ActivitySim 1.6.0 running the same configs.
//!
//! Each case runs `prototype_mtc` with the option folder searched between
//! the case's override folder and the pack's configs, as the reference run
//! searched it (`activitysim run -c configs_override -c configs_option -c
//! configs`). The option adds `work_from_home` after `workplace_location`,
//! so the model has 30 steps.
//!
//! - `wfh_seed0`, `wfh_seed1`: a target share of 0.198 within 0.01, up to
//!   10 passes; the loop converges after two or more.
//! - `wfh_exhausted_seed0`: the same target with zero tolerance and 3
//!   passes; every pass misses, and the last pass's choices stand.
//! - `wfh_plain_seed0`: the option as the pack ships it, no target, one pass.
//!
//! Three kinds of test:
//!
//! 1. The chain from raw inputs: every step, each fed the engine's own
//!    tables, with every table compared after every step (index, columns,
//!    dtypes, values; floats within `ACTIVITYSIM_FLOAT`).
//! 2. `work_from_home` alone, from ActivitySim's tables before it.
//! 3. The target-share loop: each pass's chooser count, share at home,
//!    and coefficient, as ActivitySim logged them (`%f`, six decimals,
//!    `abm/models/work_from_home.py:150-185`), against the engine's report
//!    printed the same way. Text must match exactly.
//!
//! The reference ran on a copy of the option folder
//! (`<case>/configs_option`). Every test first checks that the copy is
//! byte-identical to the folder in the repository, so a changed option
//! cannot be compared with stale fixtures.

mod pipeline_support;

use std::path::PathBuf;
use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, data_dirs,
    pack_root, record, skim_source,
};
use tm_abm::config::Config;
use tm_abm::los::InMemorySkims;
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::step_function;
use tm_abm::steps::work_from_home::WorkFromHomeReport;
use tm_parity::{compare_exact, fixtures, ledger};

const STEP: &str = "work_from_home";
const FIRST_OUTPUT_STEP: &str = "write_data_dictionary";
const CHAINED: &str = "work-from-home option, chained from raw inputs";
const ALONE: &str = "work-from-home option, step test";

fn option_dir() -> PathBuf {
    pack_root().join("options").join("work_from_home")
}

/// The option's config files (the CSV and YAML files; not README or LICENSE).
fn option_files(dir: &std::path::Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".csv") || n.ends_with(".yaml"))
        .collect();
    out.sort();
    out
}

/// The reference ran on these exact files.
fn assert_option_copy_current(case: &str) {
    let copy = fixtures::path(&format!("prototype_mtc/{case}/configs_option"));
    let ours = option_files(&option_dir());
    let theirs = option_files(&copy);
    assert_eq!(
        ours, theirs,
        "{case}: the option folder's files differ from the reference run's copy; rebuild the fixtures"
    );
    for f in &ours {
        let a = std::fs::read(option_dir().join(f)).unwrap();
        let b = std::fs::read(copy.join(f)).unwrap();
        assert!(
            a == b,
            "{case}: {f} differs from the copy the reference ran on; rebuild the fixtures"
        );
    }
}

/// The pack's configs under the case's overrides and the option folder.
fn wfh_config(case: &str) -> Config {
    assert_option_copy_current(case);
    let override_dir = fixtures::path(&format!("prototype_mtc/{case}/configs_override"));
    Pack::open(pack_root())
        .expect("pack opens")
        .config_with_overrides(&[override_dir, option_dir()])
        .expect("config opens")
}

fn wfh_pipeline(case: &str, skims: &InMemorySkims) -> Pipeline {
    let mut p = Pipeline::new(wfh_config(case), &data_dirs(case)).expect("pipeline");
    p.load_skims(skims).expect("skims load");
    p
}

fn model_steps(case: &str) -> Vec<String> {
    let steps: Vec<String> = wfh_config(case)
        .settings()
        .models()
        .expect("models list")
        .expect("settings list the models")
        .into_iter()
        .take_while(|s| s != FIRST_OUTPUT_STEP)
        .collect();
    let at = steps
        .iter()
        .position(|s| s == STEP)
        .expect("work_from_home in the model list");
    assert_eq!(
        steps[at - 1],
        "workplace_location",
        "{case}: work_from_home follows workplace_location"
    );
    assert_eq!(
        steps.len(),
        30,
        "{case}: 29 prototype_mtc steps and work_from_home"
    );
    steps
}

/// The loop as ActivitySim logged it, one line per logged value.
fn reference_loop(case: &str) -> Vec<String> {
    let manifest = fixtures::read_json("prototype_mtc/manifest.json");
    let wfh = &manifest["cases"][case]["work_from_home"];
    let iterations = wfh["iterations"]
        .as_array()
        .unwrap_or_else(|| panic!("{case}: the manifest records no work_from_home loop"));
    let mut out = Vec::new();
    for it in iterations {
        let i = it["iteration"].as_u64().expect("iteration");
        out.push(format!("iteration {i}: {} choosers", it["choosers"]));
        if let Some(cp) = it["current_percent"].as_str() {
            out.push(format!(
                "iteration {i}: current percent {cp} target percent {}",
                it["target_percent"].as_str().expect("target_percent")
            ));
        }
        if let Some(c) = it["new_coefficient"].as_str() {
            out.push(format!("iteration {i}: new coefficient {c}"));
        }
        if let Some(c) = it["converged_with_coefficient"].as_str() {
            out.push(format!("iteration {i}: converged with coefficient {c}"));
        }
    }
    out
}

/// The engine's report, printed as upstream logs it (`%f`).
fn engine_loop(r: &WorkFromHomeReport) -> Vec<String> {
    let mut out = Vec::new();
    for pass in &r.passes {
        let i = pass.iteration;
        out.push(format!("iteration {i}: {} choosers", r.choosers));
        if let Some(t) = r.target {
            out.push(format!(
                "iteration {i}: current percent {:.6} target percent {t:.6}",
                pass.share
            ));
        }
        if let Some(c) = pass.next_coefficient {
            out.push(format!("iteration {i}: new coefficient {c:.6}"));
        }
        if pass.converged {
            let c = pass.coefficient.expect("a coefficient");
            out.push(format!("iteration {i}: converged with coefficient {c:.6}"));
        }
    }
    out
}

fn check_loop(case: &str, mode: &str, p: &Pipeline) {
    let reports = p.work_from_home_reports();
    assert_eq!(reports.len(), 1, "{case}: work_from_home ran once");
    let r = &reports[0];
    let ours = engine_loop(r);
    let theirs = reference_loop(case);
    eprintln!("{case} {mode}: {}", r.summary());
    if ours != theirs {
        eprintln!("  ours:      {ours:?}\n  reference: {theirs:?}");
    }
    let cmp = if ours.len() == theirs.len() {
        compare_exact(&ours, &theirs)
    } else {
        // A different number of passes: one failure, with both listings.
        tm_parity::Comparison {
            criterion: "exact".into(),
            count: theirs.len(),
            failures: 1,
            max_abs_err: 0.0,
            max_rel_err: 0.0,
            first_failure: Some((0, format!("{ours:?}"), format!("{theirs:?}"))),
        }
    };
    let cmp = tm_parity::Comparison {
        criterion: "each pass's chooser count, share at home, and coefficient as ActivitySim logs them (%f), text exact".into(),
        ..cmp
    };
    ledger::check(
        ASIM,
        "Work from home: target-share loop",
        &format!("{case}, {mode}"),
        &cmp,
        &format!(
            "{} passes of at most {}; {}",
            r.passes.len(),
            r.max_iterations,
            r.summary()
        ),
    );
}

fn chained(case: &str) {
    let steps = model_steps(case);
    for s in &steps {
        assert!(step_function(s).is_some(), "{case}: {s} is not implemented");
    }
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = wfh_pipeline(case, &skims);
    let mut all = Totals::default();
    let mut failed = Vec::new();
    let t0 = Instant::now();
    for step in &steps {
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{case}: {step} failed: {e}"));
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
        let r = std::panic::catch_unwind(|| record(step, case, CHAINED, &totals));
        if totals.failures > 0 || r.is_err() {
            failed.push(step.clone());
        }
        if step == STEP {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check_loop(case, CHAINED, &p)
            }));
            if r.is_err() {
                failed.push(format!("{step} loop"));
            }
        }
    }
    eprintln!(
        "{case}: {} steps in {:.2?}; {}",
        steps.len(),
        t0.elapsed(),
        all.note()
    );
    ledger::check(
        ASIM,
        "Model chain from raw inputs, work-from-home option",
        &format!("{case}, every step in model order"),
        &all.comparison(),
        &format!(
            "{} steps, {} through {}; {}",
            steps.len(),
            steps.first().expect("a step"),
            steps.last().expect("a step"),
            all.note()
        ),
    );
    assert!(
        failed.is_empty(),
        "{case}: chained steps failed: {failed:?}"
    );
}

fn alone(case: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = wfh_pipeline(case, &skims);
    let before = checkpoint_before(&reference, STEP);
    assert_eq!(before, "workplace_location");
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    p.run_model(STEP)
        .unwrap_or_else(|e| panic!("{case}: {STEP} failed: {e}"));
    let totals = compare_checkpoint(&p, &reference, STEP);
    let r = std::panic::catch_unwind(|| record(STEP, case, ALONE, &totals));
    check_loop(case, ALONE, &p);
    assert!(r.is_ok() && totals.failures == 0, "{case}: {STEP} differs");
}

#[test]
fn step_wfh_seed0() {
    alone("wfh_seed0");
}

#[test]
fn step_wfh_seed1() {
    alone("wfh_seed1");
}

#[test]
fn step_wfh_exhausted_seed0() {
    alone("wfh_exhausted_seed0");
}

#[test]
fn step_wfh_plain_seed0() {
    alone("wfh_plain_seed0");
}

#[test]
fn chain_wfh_seed0() {
    chained("wfh_seed0");
}

#[test]
fn chain_wfh_seed1() {
    chained("wfh_seed1");
}

#[test]
fn chain_wfh_exhausted_seed0() {
    chained("wfh_exhausted_seed0");
}

#[test]
fn chain_wfh_plain_seed0() {
    chained("wfh_plain_seed0");
}

//! The telecommute-frequency option
//! (`packs/mtc-tm1/options/telecommute_frequency`) against ActivitySim
//! 1.6.0 running the same configs.
//!
//! - `tc_wfh_seed0`, `tc_wfh_seed1`: the option with the work-from-home
//!   option on too, and the work-from-home target of `wfh_seed0` (0.198
//!   within 0.01, up to 10 passes). The option's combined folder is
//!   searched first, then each option's folder, then the pack's configs,
//!   as the reference run searched them (`-c configs_override -c
//!   configs_option_tc_combined -c configs_option_tc -c configs_option -c
//!   configs`). The model has 31 steps.
//! - `tc_seed0`: the option alone (30 steps).
//!
//! Two kinds of test:
//!
//! 1. The chain from raw inputs: every step, each fed the engine's own
//!    tables, with every table compared after every step (index, columns,
//!    dtypes, values; floats within `ACTIVITYSIM_FLOAT`). Every choice of
//!    `telecommute_frequency` and of each step after it must match.
//! 2. `telecommute_frequency` alone, from ActivitySim's tables before it.
//!
//! The reference ran on copies of the option folders. Every test first
//! checks that each copy is byte-identical to the folder in the
//! repository, so a changed option cannot be compared with stale fixtures.

mod pipeline_support;

use std::path::{Path, PathBuf};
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
use tm_core::table::Column;
use tm_parity::{compare_exact, fixtures, ledger};

const STEP: &str = "telecommute_frequency";
const OPTION: &str = "telecommute_frequency";
const WFH: &str = "work_from_home";
const FIRST_OUTPUT_STEP: &str = "write_data_dictionary";
const CHAINED: &str = "telecommute-frequency option, chained from raw inputs";
const ALONE: &str = "telecommute-frequency option, step test";

/// Whether the case has the work-from-home option on too.
fn with_wfh(case: &str) -> bool {
    match case {
        "tc_wfh_seed0" | "tc_wfh_seed1" => true,
        "tc_seed0" => false,
        other => panic!("{other} is not a telecommute case"),
    }
}

/// The options a case turns on, in the order their folders are searched.
fn options(case: &str) -> Vec<&'static str> {
    if with_wfh(case) {
        vec![OPTION, WFH]
    } else {
        vec![OPTION]
    }
}

/// A folder's config files (the CSV and YAML files; not README, LICENSE,
/// or subfolders).
fn config_files(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".csv") || n.ends_with(".yaml"))
        .collect();
    out.sort();
    out
}

fn assert_same_files(case: &str, ours: &Path, copy: &Path) {
    let names = config_files(ours);
    assert_eq!(
        names,
        config_files(copy),
        "{case}: {} differs from the reference run's copy {}; rebuild the fixtures",
        ours.display(),
        copy.display()
    );
    for f in &names {
        assert!(
            std::fs::read(ours.join(f)).unwrap() == std::fs::read(copy.join(f)).unwrap(),
            "{case}: {f} differs from the copy the reference ran on; rebuild the fixtures"
        );
    }
}

/// The option folders in search order, each checked against the copy the
/// reference ran on.
fn option_dirs(case: &str) -> Vec<PathBuf> {
    let pack = Pack::open(pack_root()).expect("pack opens");
    let dirs = pack.option_dirs(&options(case)).expect("option folders");
    let copies: Vec<&str> = if with_wfh(case) {
        vec![
            "configs_option_tc_combined",
            "configs_option_tc",
            "configs_option",
        ]
    } else {
        vec!["configs_option_tc"]
    };
    assert_eq!(dirs.len(), copies.len(), "{case}: option folders {dirs:?}");
    for (d, c) in dirs.iter().zip(&copies) {
        assert_same_files(
            case,
            d,
            &fixtures::path(&format!("prototype_mtc/{case}/{c}")),
        );
    }
    dirs
}

/// The pack's configs under the case's overrides and the option folders.
fn tc_config(case: &str) -> Config {
    let mut dirs = vec![fixtures::path(&format!(
        "prototype_mtc/{case}/configs_override"
    ))];
    dirs.extend(option_dirs(case));
    Pack::open(pack_root())
        .expect("pack opens")
        .config_with_overrides(&dirs)
        .expect("config opens")
}

fn tc_pipeline(case: &str, skims: &InMemorySkims) -> Pipeline {
    let mut p = Pipeline::new(tc_config(case), &data_dirs(case)).expect("pipeline");
    p.load_skims(skims).expect("skims load");
    p
}

fn model_steps(case: &str) -> Vec<String> {
    let steps: Vec<String> = tc_config(case)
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
        .expect("telecommute_frequency in the model list");
    assert_eq!(
        steps[at - 1],
        "free_parking",
        "{case}: telecommute_frequency follows free_parking"
    );
    assert_eq!(
        steps[at + 1],
        "cdap_simulate",
        "{case}: telecommute_frequency comes before cdap_simulate"
    );
    let wfh = steps.iter().any(|s| s == WFH);
    assert_eq!(wfh, with_wfh(case), "{case}: work_from_home in the list");
    assert_eq!(
        steps.len(),
        29 + 1 + usize::from(wfh),
        "{case}: 29 prototype_mtc steps and the options' steps"
    );
    steps
}

/// The choice counts ActivitySim recorded from `final_persons.csv`
/// against the engine's after the step, as `label count` lines.
fn check_counts(case: &str, mode: &str, p: &Pipeline) {
    let manifest = fixtures::read_json("prototype_mtc/manifest.json");
    let theirs: Vec<String> = manifest["cases"][case]["telecommute_frequency"]["choices"]
        .as_object()
        .unwrap_or_else(|| panic!("{case}: the manifest records no telecommute choices"))
        .iter()
        .map(|(k, v)| format!("{k:?} {v}"))
        .collect();
    let persons = p.table("persons").expect("persons");
    let Column::Cat {
        codes, categories, ..
    } = persons.column(STEP).expect("telecommute_frequency column")
    else {
        panic!("persons.telecommute_frequency is not categorical");
    };
    let mut counts = std::collections::BTreeMap::new();
    for &c in codes {
        *counts.entry(categories[c as usize].clone()).or_insert(0u64) += 1;
    }
    let ours: Vec<String> = counts.iter().map(|(k, v)| format!("{k:?} {v}")).collect();
    eprintln!("{case} {mode}: telecommute choices {ours:?}");
    let cmp = if ours.len() == theirs.len() {
        compare_exact(&ours, &theirs)
    } else {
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
        criterion: "persons per telecommute_frequency value in the final persons table, exact"
            .into(),
        ..cmp
    };
    ledger::check(
        ASIM,
        "Telecommute frequency: choice counts",
        &format!("{case}, {mode}"),
        &cmp,
        &ours.join("; "),
    );
}

fn chained(case: &str) {
    let steps = model_steps(case);
    for s in &steps {
        assert!(step_function(s).is_some(), "{case}: {s} is not implemented");
    }
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = tc_pipeline(case, &skims);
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
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_counts(case, CHAINED, &p)
    }));
    if r.is_err() {
        failed.push(format!("{STEP} counts"));
    }
    eprintln!(
        "{case}: {} steps in {:.2?}; {}",
        steps.len(),
        t0.elapsed(),
        all.note()
    );
    ledger::check(
        ASIM,
        "Model chain from raw inputs, telecommute-frequency option",
        &format!(
            "{case}, every step in model order{}",
            if with_wfh(case) {
                ", work-from-home option on"
            } else {
                ""
            }
        ),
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
    let mut p = tc_pipeline(case, &skims);
    let before = checkpoint_before(&reference, STEP);
    assert_eq!(before, "free_parking");
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    p.run_model(STEP)
        .unwrap_or_else(|e| panic!("{case}: {STEP} failed: {e}"));
    let totals = compare_checkpoint(&p, &reference, STEP);
    let r = std::panic::catch_unwind(|| record(STEP, case, ALONE, &totals));
    assert!(r.is_ok() && totals.failures == 0, "{case}: {STEP} differs");
}

#[test]
fn step_tc_wfh_seed0() {
    alone("tc_wfh_seed0");
}

#[test]
fn step_tc_wfh_seed1() {
    alone("tc_wfh_seed1");
}

#[test]
fn step_tc_seed0() {
    alone("tc_seed0");
}

#[test]
fn chain_tc_wfh_seed0() {
    chained("tc_wfh_seed0");
}

#[test]
fn chain_tc_wfh_seed1() {
    chained("tc_wfh_seed1");
}

#[test]
fn chain_tc_seed0() {
    chained("tc_seed0");
}

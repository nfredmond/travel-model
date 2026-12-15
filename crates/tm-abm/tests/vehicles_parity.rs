//! The vehicles option (`packs/mtc-tm1/options/vehicles`:
//! `vehicle_type_choice` and `vehicle_allocation` from ActivitySim's
//! `prototype_mtc_extended`, and the mode choice files that read the
//! allocated vehicle's operating cost) against ActivitySim 1.6.0 running
//! the same configs.
//!
//! - `veh_seed0`, `veh_seed1`: the option alone (31 steps).
//! - `veh_wfh_seed0`, `veh_wfh_seed1`: with the work-from-home option on
//!   and the target of `wfh_seed0` (32 steps). The option's combined folder
//!   is searched first, then each option's folder, then the pack's configs,
//!   as the reference run searched them (`-c configs_override -c
//!   configs_option_veh_combined -c configs_option_veh -c configs_option -c
//!   configs`).
//! - `veh_eet_seed0`, `veh_eet_seed1`: the option with explicit error
//!   terms (`use_explicit_error_terms: True`).
//!
//! Two kinds of test:
//!
//! 1. The chain from raw inputs: every step, each fed the engine's own
//!    tables, with every table compared after every step (index, columns,
//!    dtypes, values; floats within `ACTIVITYSIM_FLOAT`). Every choice of
//!    the two vehicle steps and of each step after them must match, and so
//!    must the vehicle counts the builder recorded.
//! 2. Each vehicle step alone, from ActivitySim's tables before it.
//!
//! The reference ran on copies of the option folders. Every test first
//! checks that each copy is byte-identical to the folder in the
//! repository, so a changed option cannot be compared with stale fixtures.
//! Missing fixtures fail the tests.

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

const OPTION: &str = "vehicles";
const WFH: &str = "work_from_home";
const STEPS: [&str; 2] = ["vehicle_type_choice", "vehicle_allocation"];
const FIRST_OUTPUT_STEP: &str = "write_data_dictionary";
const CHAINED: &str = "vehicles option, chained from raw inputs";
const ALONE: &str = "vehicles option, step test";

/// Whether the case has the work-from-home option on too.
fn with_wfh(case: &str) -> bool {
    match case {
        "veh_wfh_seed0" | "veh_wfh_seed1" => true,
        "veh_seed0" | "veh_seed1" | "veh_eet_seed0" | "veh_eet_seed1" => false,
        other => panic!("{other} is not a vehicles case"),
    }
}

fn with_eet(case: &str) -> bool {
    case.starts_with("veh_eet_")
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
            "configs_option_veh_combined",
            "configs_option_veh",
            "configs_option",
        ]
    } else {
        vec!["configs_option_veh"]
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
fn veh_config(case: &str) -> Config {
    let mut dirs = vec![fixtures::path(&format!(
        "prototype_mtc/{case}/configs_override"
    ))];
    dirs.extend(option_dirs(case));
    Pack::open(pack_root())
        .expect("pack opens")
        .config_with_overrides(&dirs)
        .expect("config opens")
}

fn veh_pipeline(case: &str, skims: &InMemorySkims) -> Pipeline {
    let mut p = Pipeline::new(veh_config(case), &data_dirs(case)).expect("pipeline");
    p.load_skims(skims).expect("skims load");
    p
}

fn model_steps(case: &str) -> Vec<String> {
    let steps: Vec<String> = veh_config(case)
        .settings()
        .models()
        .expect("models list")
        .expect("settings list the models")
        .into_iter()
        .take_while(|s| s != FIRST_OUTPUT_STEP)
        .collect();
    let follows = |step: &str, before: &str, after: &str| {
        let at = steps
            .iter()
            .position(|s| s == step)
            .unwrap_or_else(|| panic!("{case}: {step} is not in the model list"));
        assert_eq!(steps[at - 1], before, "{case}: {step} follows {before}");
        assert_eq!(steps[at + 1], after, "{case}: {step} comes before {after}");
    };
    follows(STEPS[0], "auto_ownership_simulate", "free_parking");
    follows(
        STEPS[1],
        "non_mandatory_tour_scheduling",
        "tour_mode_choice_simulate",
    );
    let wfh = steps.iter().any(|s| s == WFH);
    assert_eq!(wfh, with_wfh(case), "{case}: work_from_home in the list");
    assert_eq!(
        steps.len(),
        29 + 2 + usize::from(wfh),
        "{case}: 29 prototype_mtc steps and the options' steps"
    );
    assert_eq!(
        tm_abm::eet::enabled(&veh_pipeline(case, &skim_source())).expect("setting"),
        with_eet(case),
        "{case}: use_explicit_error_terms"
    );
    steps
}

/// Vehicles by body type and fuel type, and tours by the vehicle each
/// occupancy level was given and by the vehicle the chosen mode uses, as
/// `label count` lines in the order the builder recorded them.
fn counts(p: &Pipeline) -> Vec<String> {
    let vehicles = p.table("vehicles").expect("vehicles");
    let types = tm_abm::tours::table::labels(
        vehicles.column("vehicle_type").expect("vehicle_type"),
        "vehicle_type",
    )
    .expect("labels");
    let mut body = std::collections::BTreeMap::new();
    let mut fuel = std::collections::BTreeMap::new();
    for t in types.iter().flatten() {
        let parts: Vec<&str> = t.split('_').collect();
        *body.entry(parts[0].to_string()).or_insert(0u64) += 1;
        *fuel.entry(parts[2].to_string()).or_insert(0u64) += 1;
    }
    let mut out = vec![format!("vehicles {}", vehicles.len())];
    out.extend(body.iter().map(|(k, v)| format!("body_type {k} {v}")));
    out.extend(fuel.iter().map(|(k, v)| format!("fuel_type {k} {v}")));
    let tours = p.table("tours").expect("tours");
    let mut cols: Vec<String> = tours
        .column_names()
        .iter()
        .filter(|c| c.starts_with("vehicle_occup_"))
        .cloned()
        .collect();
    cols.push("selected_vehicle".into());
    for c in cols {
        let l =
            tm_abm::tours::table::labels(tours.column(&c).expect("column"), &c).expect("labels");
        let hh = l
            .iter()
            .filter(|x| x.as_deref().is_some_and(|s| s != "non_hh_veh"))
            .count();
        let non = l
            .iter()
            .filter(|x| x.as_deref() == Some("non_hh_veh"))
            .count();
        let none = l.iter().filter(|x| x.is_none()).count();
        out.push(format!("{c} household_vehicle {hh}"));
        out.push(format!("{c} non_hh_veh {non}"));
        out.push(format!("{c} none {none}"));
    }
    out
}

fn reference_counts(case: &str) -> Vec<String> {
    let manifest = fixtures::read_json("prototype_mtc/manifest.json");
    let c = &manifest["cases"][case]["vehicles"]["counts"];
    assert!(
        c.is_object(),
        "{case}: the manifest records no vehicle counts; rebuild the fixtures"
    );
    let mut out = vec![format!("vehicles {}", c["vehicles"])];
    for what in ["body_type", "fuel_type"] {
        for (k, v) in c[what].as_object().expect("counts") {
            out.push(format!("{what} {k} {v}"));
        }
    }
    let mut cols: Vec<&String> = c
        .as_object()
        .expect("counts")
        .keys()
        .filter(|k| k.starts_with("vehicle_occup_"))
        .collect();
    cols.sort();
    let selected = "selected_vehicle".to_string();
    cols.push(&selected);
    for col in cols {
        for k in ["household_vehicle", "non_hh_veh", "none"] {
            out.push(format!("{col} {k} {}", c[col][k]));
        }
    }
    out
}

fn check_counts(case: &str, mode: &str, p: &Pipeline) {
    let ours = counts(p);
    let theirs = reference_counts(case);
    eprintln!("{case} {mode}: {ours:?}");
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
        criterion: "vehicles by body and fuel type, and tours by allocated and selected vehicle, in the final tables, exact".into(),
        ..cmp
    };
    ledger::check(
        ASIM,
        "Vehicles: fleet and allocation counts",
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
    let mut p = veh_pipeline(case, &skims);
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
        failed.push("vehicle counts".to_string());
    }
    eprintln!(
        "{case}: {} steps in {:.2?}; {}",
        steps.len(),
        t0.elapsed(),
        all.note()
    );
    let mut options = String::new();
    if with_wfh(case) {
        options.push_str(", work-from-home option on");
    }
    if with_eet(case) {
        options.push_str(", explicit error terms");
    }
    ledger::check(
        ASIM,
        "Model chain from raw inputs, vehicles option",
        &format!("{case}, every step in model order{options}"),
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

fn alone(case: &str, step: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = veh_pipeline(case, &skims);
    let before = checkpoint_before(&reference, step);
    let expected_before = match step {
        "vehicle_type_choice" => "auto_ownership_simulate",
        "vehicle_allocation" => "non_mandatory_tour_scheduling",
        other => panic!("{other} is not a vehicle step"),
    };
    assert_eq!(before, expected_before);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    p.run_model(step)
        .unwrap_or_else(|e| panic!("{case}: {step} failed: {e}"));
    let totals = compare_checkpoint(&p, &reference, step);
    let r = std::panic::catch_unwind(|| record(step, case, ALONE, &totals));
    assert!(r.is_ok() && totals.failures == 0, "{case}: {step} differs");
    // The step wrote the column it is about.
    match step {
        "vehicle_type_choice" => assert!(matches!(
            p.table("vehicles").unwrap().column("vehicle_type").unwrap(),
            Column::Cat { .. }
        )),
        _ => assert!(p.table("tours").unwrap().has("vehicle_occup_3.5")),
    }
}

#[test]
fn type_choice_veh_seed0() {
    alone("veh_seed0", STEPS[0]);
}

#[test]
fn type_choice_veh_seed1() {
    alone("veh_seed1", STEPS[0]);
}

#[test]
fn type_choice_veh_wfh_seed0() {
    alone("veh_wfh_seed0", STEPS[0]);
}

#[test]
fn type_choice_veh_eet_seed0() {
    alone("veh_eet_seed0", STEPS[0]);
}

#[test]
fn allocation_veh_seed0() {
    alone("veh_seed0", STEPS[1]);
}

#[test]
fn allocation_veh_seed1() {
    alone("veh_seed1", STEPS[1]);
}

#[test]
fn allocation_veh_wfh_seed1() {
    alone("veh_wfh_seed1", STEPS[1]);
}

#[test]
fn allocation_veh_eet_seed1() {
    alone("veh_eet_seed1", STEPS[1]);
}

#[test]
fn chain_veh_seed0() {
    chained("veh_seed0");
}

#[test]
fn chain_veh_seed1() {
    chained("veh_seed1");
}

#[test]
fn chain_veh_wfh_seed0() {
    chained("veh_wfh_seed0");
}

#[test]
fn chain_veh_wfh_seed1() {
    chained("veh_wfh_seed1");
}

#[test]
fn chain_veh_eet_seed0() {
    chained("veh_eet_seed0");
}

#[test]
fn chain_veh_eet_seed1() {
    chained("veh_eet_seed1");
}

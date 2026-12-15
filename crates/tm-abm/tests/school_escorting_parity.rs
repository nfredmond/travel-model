//! The school escorting option (`packs/mtc-tm1/options/school_escorting`:
//! `school_escorting` from ActivitySim's `prototype_mtc_extended`, and the
//! files of later steps that keep the escort tours and trips it schedules)
//! against ActivitySim 1.6.0 running the same configs.
//!
//! - `se_seed0`, `se_seed1`: the option alone (30 steps).
//! - `se_wfh_seed0`, `se_wfh_seed1`: with the work-from-home option on and
//!   the target of `wfh_seed0` (31 steps). The option's combined folder is
//!   searched first, then each option's folder, then the pack's configs,
//!   as the reference run searched them (`-c configs_override -c
//!   configs_option_se_combined -c configs_option_se -c configs_option -c
//!   configs`).
//! - `se_eet_seed0`, `se_eet_seed1`: the option with explicit error terms
//!   (`use_explicit_error_terms: True`).
//! - `se_none_seed0`: no-escorting choices at every stage, including empty
//!   side tables. The chain matches through non-mandatory destination,
//!   then stops at scheduling as upstream does. Separate boundary tests
//!   cover participant selection, empty merging, mode matching, and IDs.
//!
//! Criteria, stated before the port:
//!
//! - Pipeline tables (households, persons, tours, person windows, trips,
//!   joint tour participants): index, columns, dtypes, and values exact,
//!   floats within `ACTIVITYSIM_FLOAT`, after every step, as in the other
//!   chain tests.
//! - School escorting's own tables (`escort_bundles`, `school_escort_tours`,
//!   `school_escort_trips`): `SCHOOL_ESCORT_SIDE_TABLES`, the same without
//!   dtypes, against the builder's readable copies
//!   (`<case>/output/school_escorting_tables`).
//! - The escort counts the builder recorded in the manifest, exact.
//!
//! Two kinds of test:
//!
//! 1. The chain from raw inputs: every step, each fed the engine's own
//!    tables, compared after every step.
//! 2. `school_escorting` alone, from ActivitySim's tables before it.
//!
//! The reference ran on copies of the option folders. Every test first
//! checks that each copy is byte-identical to the folder in the
//! repository. Missing fixtures fail the tests.

mod pipeline_support;

use std::path::{Path, PathBuf};
use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, data_dirs, pack_root, record,
    skim_source,
};
use tm_abm::config::Config;
use tm_abm::los::InMemorySkims;
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::step_function;
use tm_core::table::{Column, Table};
use tm_parity::{compare_exact, fixtures, ledger, parquet};

const OPTION: &str = "school_escorting";
const WFH: &str = "work_from_home";
const STEP: &str = "school_escorting";
const FIRST_OUTPUT_STEP: &str = "write_data_dictionary";
const CHAINED: &str = "school escorting option, chained from raw inputs";
const ALONE: &str = "school escorting option, step test";
const SIDE_TABLES: [&str; 3] = [
    "escort_bundles",
    "school_escort_tours",
    "school_escort_trips",
];

fn with_wfh(case: &str) -> bool {
    match case {
        "se_wfh_seed0" | "se_wfh_seed1" => true,
        "se_seed0" | "se_seed1" | "se_eet_seed0" | "se_eet_seed1" | "se_none_seed0" => false,
        other => panic!("{other} is not a school escorting case"),
    }
}

fn with_eet(case: &str) -> bool {
    case.starts_with("se_eet_")
}

fn options(case: &str) -> Vec<&'static str> {
    if with_wfh(case) {
        vec![OPTION, WFH]
    } else {
        vec![OPTION]
    }
}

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

fn option_dirs(case: &str) -> Vec<PathBuf> {
    let pack = Pack::open(pack_root()).expect("pack opens");
    let dirs = pack.option_dirs(&options(case)).expect("option folders");
    let copies: Vec<&str> = if with_wfh(case) {
        vec![
            "configs_option_se_combined",
            "configs_option_se",
            "configs_option",
        ]
    } else {
        vec!["configs_option_se"]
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

fn se_config(case: &str) -> Config {
    let mut dirs = vec![fixtures::path(&format!(
        "prototype_mtc/{case}/configs_override"
    ))];
    dirs.extend(option_dirs(case));
    Pack::open(pack_root())
        .expect("pack opens")
        .config_with_overrides(&dirs)
        .expect("config opens")
}

fn se_pipeline(case: &str, skims: &InMemorySkims) -> Pipeline {
    let mut p = Pipeline::new(se_config(case), &data_dirs(case)).expect("pipeline");
    p.load_skims(skims).expect("skims load");
    p
}

fn model_steps(case: &str) -> Vec<String> {
    let steps: Vec<String> = se_config(case)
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
        .unwrap_or_else(|| panic!("{case}: {STEP} is not in the model list"));
    assert_eq!(steps[at - 1], "mandatory_tour_scheduling");
    assert_eq!(steps[at + 1], "joint_tour_frequency");
    let wfh = steps.iter().any(|s| s == WFH);
    assert_eq!(wfh, with_wfh(case), "{case}: work_from_home in the list");
    assert_eq!(
        steps.len(),
        29 + 1 + usize::from(wfh),
        "{case}: 29 prototype_mtc steps and the options' steps"
    );
    assert_eq!(
        tm_abm::eet::enabled(&se_pipeline(case, &skim_source())).expect("setting"),
        with_eet(case),
        "{case}: use_explicit_error_terms"
    );
    steps
}

/// The builder's readable copy of a school escorting table as it stood at
/// a checkpoint, with its index: `tour_id` or `trip_id` when the table has
/// that index, `__index_level_0__` (unnamed) otherwise, or a range index.
fn side_reference(case: &str, table: &str, checkpoint: &str) -> Table {
    let f = parquet::read(&format!(
        "prototype_mtc/{case}/output/school_escorting_tables/{table}/{checkpoint}.parquet"
    ));
    for ix in ["tour_id", "trip_id"] {
        if f.names.last().map(String::as_str) == Some(ix) {
            return f.into_table(table, ix);
        }
    }
    if f.has("__index_level_0__") {
        let mut t = f.into_table(table, "__index_level_0__");
        let index = t.index().to_vec();
        let mut out = Table::new(table, "", index);
        for c in t.column_names().to_vec() {
            out.set(&c, t.drop(&c).unwrap()).unwrap();
        }
        return out;
    }
    let mut out = Table::new(table, "", (0..f.len() as i64).collect());
    for (n, c) in f.names.into_iter().zip(f.columns) {
        out.set(&n, c).unwrap();
    }
    out
}

/// The checkpoint a side table's version at `step` was saved at.
fn saved_at(reference: &ReferenceCheckpoints, step: &str, table: &str) -> String {
    let r = reference
        .names
        .iter()
        .position(|n| n == step)
        .expect("checkpoint");
    let t = reference
        .tables
        .iter()
        .position(|n| n == table)
        .expect("table");
    reference.cells[r][t].clone()
}

/// Compare what the pipeline wrote at its last checkpoint with the
/// reference checkpoint of the same name: pipeline tables in full, the
/// school escorting tables by value.
fn compare_step(p: &Pipeline, reference: &ReferenceCheckpoints, case: &str, step: &str) -> Totals {
    let mut totals = Totals::default();
    let last = p.last_checkpoint().expect("a checkpoint");
    assert_eq!(last.name, step);
    let written = reference.written(step);
    totals.table_set(&last.tables, &written);
    for t in &written {
        if SIDE_TABLES.contains(&t.as_str()) {
            let theirs = side_reference(case, t, &saved_at(reference, step, t));
            let mut side = Totals {
                values_only: true,
                ..Totals::default()
            };
            match p.table(t) {
                Ok(ours) => side.same_table(ours, &theirs, t),
                Err(_) => {
                    side.tables += 1;
                    side.checks += 1;
                    side.failures += 1;
                    side.problems.push(format!("table {t}: missing"));
                }
            }
            merge(&mut totals, side);
        } else {
            let theirs = reference.table(step, t);
            totals.table(p.table(t).ok(), &theirs, t);
        }
    }
    totals
}

fn merge(all: &mut Totals, t: Totals) {
    all.tables += t.tables;
    all.checks += t.checks;
    all.values += t.values;
    all.float_values += t.float_values;
    all.failures += t.failures;
    all.max_abs = all.max_abs.max(t.max_abs);
    all.max_rel = all.max_rel.max(t.max_rel);
    if all.first_failure.is_none() {
        all.first_failure = t.first_failure.clone();
    }
    for pr in t.problems {
        if all.problems.len() < 20 {
            all.problems.push(pr);
        }
    }
}

/// The escort counts of the final tables, as `label count` lines in the
/// order the builder recorded them.
fn counts(p: &Pipeline) -> Vec<String> {
    let label = |t: &Table, c: &str| -> Vec<Option<String>> {
        tm_abm::tours::table::labels(t.column(c).expect("column"), c).expect("labels")
    };
    let hh = p.table("households").expect("households");
    let mut out = Vec::new();
    for stage in ["outbound", "inbound", "outbound_cond"] {
        let v = hh
            .column(&format!("school_escorting_{stage}"))
            .unwrap()
            .to_f64()
            .unwrap();
        out.push(format!(
            "households_escorting {stage} {}",
            v.iter().filter(|&&x| x > 1.0).count()
        ));
    }
    let b = p.table("escort_bundles").expect("escort_bundles");
    let dir = label(b, "school_escort_direction");
    let kind = label(b, "escort_type");
    let num = b.column("chauf_num").unwrap().to_i64().unwrap();
    let mut keys = std::collections::BTreeMap::new();
    for i in 0..b.len() {
        let k = format!(
            "{} {} chauffeur {}",
            dir[i].as_deref().unwrap_or(""),
            kind[i].as_deref().unwrap_or(""),
            num[i]
        );
        *keys.entry(k).or_insert(0u64) += 1;
    }
    for (k, v) in keys {
        out.push(format!("bundles {k} {v}"));
    }
    let n: i64 = b
        .column("num_escortees")
        .unwrap()
        .to_i64()
        .unwrap()
        .iter()
        .sum();
    out.push(format!("children_escorted {n}"));
    let tours = p.table("tours").expect("tours");
    let tt = label(tours, "tour_type");
    let eo = label(tours, "school_esc_outbound");
    let ei = label(tours, "school_esc_inbound");
    let pe = (0..tours.len())
        .filter(|&i| {
            tt[i].as_deref() == Some("escort")
                && (eo[i].as_deref() == Some("pure_escort")
                    || ei[i].as_deref() == Some("pure_escort"))
        })
        .count();
    out.push(format!("pure_escort_tours {pe}"));
    if let Ok(trips) = p.table("trips")
        && trips.has("school_escort_direction")
    {
        let d = label(trips, "school_escort_direction");
        for w in ["inbound", "outbound"] {
            let c = d.iter().filter(|x| x.as_deref() == Some(w)).count();
            out.push(format!("school_escort_trips {w} {c}"));
        }
    }
    out
}

fn reference_counts(case: &str, with_trips: bool) -> Vec<String> {
    let manifest = fixtures::read_json("prototype_mtc/manifest.json");
    let c = &manifest["cases"][case]["school_escorting"];
    assert!(
        c.is_object(),
        "{case}: the manifest records no school escorting counts; rebuild the fixtures"
    );
    let mut out = Vec::new();
    for stage in ["outbound", "inbound", "outbound_cond"] {
        out.push(format!(
            "households_escorting {stage} {}",
            c["households_escorting"][stage]
        ));
    }
    for (k, v) in c["bundles"].as_object().expect("bundles") {
        out.push(format!("bundles {k} {v}"));
    }
    out.push(format!("children_escorted {}", c["children_escorted"]));
    out.push(format!("pure_escort_tours {}", c["pure_escort_tours"]));
    if with_trips {
        for w in ["inbound", "outbound"] {
            out.push(format!(
                "school_escort_trips {w} {}",
                c["school_escort_trips"][w]
            ));
        }
    }
    out
}

fn check_counts(case: &str, mode: &str, p: &Pipeline) {
    let ours = counts(p);
    let with_trips = ours.iter().any(|l| l.starts_with("school_escort_trips"));
    let theirs = reference_counts(case, with_trips);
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
        criterion: "households escorting by stage, bundles by direction, escort type, and chauffeur, children escorted, pure escort tours, and escort trips by direction, exact".into(),
        ..cmp
    };
    ledger::check(
        ASIM,
        "School escorting: escort counts",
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
    let mut p = se_pipeline(case, &skims);
    let mut all = Totals::default();
    let mut failed = Vec::new();
    let t0 = Instant::now();
    let mut ran = Vec::new();
    for step in &steps {
        if let Err(e) = p.run_model(step) {
            eprintln!("{case}: {step} failed: {e}");
            failed.push(format!("{step} (error: {e})"));
            break;
        }
        ran.push(step.clone());
        let totals = compare_step(&p, &reference, case, step);
        let r = std::panic::catch_unwind(|| record(step, case, CHAINED, &totals));
        if totals.failures > 0 || r.is_err() {
            failed.push(step.clone());
        }
        merge(&mut all, totals);
    }
    if failed.is_empty() {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            check_counts(case, CHAINED, &p)
        }));
        if r.is_err() {
            failed.push("escort counts".to_string());
        }
    }
    eprintln!(
        "{case}: {} of {} steps in {:.2?}; {}",
        ran.len(),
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
    if ran.len() < steps.len() {
        all.failures += 1;
        if all.first_failure.is_none() {
            all.first_failure = Some((
                all.checks,
                format!("ran {} of {} steps", ran.len(), steps.len()),
                format!("{failed:?}"),
            ));
        }
    }
    ledger::check(
        ASIM,
        "Model chain from raw inputs, school escorting option",
        &format!("{case}, every step in model order{options}"),
        &all.comparison(),
        &format!(
            "{} of {} steps, {} through {}; {}",
            ran.len(),
            steps.len(),
            steps.first().expect("a step"),
            ran.last().map_or("none", String::as_str),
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
    let mut p = se_pipeline(case, &skims);
    let before = checkpoint_before(&reference, STEP);
    assert_eq!(before, "mandatory_tour_scheduling");
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    p.run_model(STEP)
        .unwrap_or_else(|e| panic!("{case}: {STEP} failed: {e}"));
    let totals = compare_step(&p, &reference, case, STEP);
    let r = std::panic::catch_unwind(|| record(STEP, case, ALONE, &totals));
    let c = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_counts(case, ALONE, &p)
    }));
    assert!(
        r.is_ok() && c.is_ok() && totals.failures == 0,
        "{case}: {STEP} differs"
    );
}

#[test]
fn school_escorting_se_seed0() {
    alone("se_seed0");
}

#[test]
fn school_escorting_se_seed1() {
    alone("se_seed1");
}

#[test]
fn school_escorting_se_wfh_seed0() {
    alone("se_wfh_seed0");
}

#[test]
fn school_escorting_se_eet_seed0() {
    alone("se_eet_seed0");
}

#[test]
fn school_escorting_no_escort_choices() {
    alone("se_none_seed0");
}

#[test]
fn chain_no_escort_choices() {
    let case = "se_none_seed0";
    let reference = ReferenceCheckpoints::read(case);
    let mut p = se_pipeline(case, &skim_source());
    let mut totals = Totals::default();
    for step in model_steps(case) {
        if step == "non_mandatory_tour_scheduling" {
            let error = p
                .run_model(&step)
                .expect_err("the upstream empty case stops here");
            assert!(
                error
                    .to_string()
                    .contains("tour_scheduling_nonmandatory.csv"),
                "{error}"
            );
            let manifest = fixtures::read_json("prototype_mtc/manifest.json");
            assert_eq!(manifest["cases"][case]["activitysim_stops"]["step"], step);
            assert_eq!(
                manifest["cases"][case]["activitysim_stops"]["error"],
                "TypeError: Unordered Categoricals can only compare equality or not"
            );
            record(
                "School escorting: no-escort chain through the upstream stop",
                case,
                CHAINED,
                &totals,
            );
            return;
        }
        p.run_model(&step).unwrap_or_else(|e| panic!("{step}: {e}"));
        let t = compare_step(&p, &reference, case, &step);
        record(&step, case, CHAINED, &t);
        merge(&mut totals, t);
    }
    panic!("did not reach the upstream stop");
}

#[test]
fn school_escorting_participant_boundaries() {
    use tm_abm::steps::school_escorting::{SchoolEscortSettings, determine_escorting_participants};
    let p = Pipeline::new(se_config("se_seed0"), &data_dirs("se_seed0")).unwrap();
    let settings = SchoolEscortSettings::read(&p).unwrap();
    let hh = Table::new("households", "household_id", vec![2, 1, 3]);
    let mut persons = Table::new(
        "persons",
        "person_id",
        vec![30, 20, 10, 11, 12, 13, 14, 15, 16, 99],
    );
    for (name, v) in [
        ("household_id", vec![1, 1, 1, 1, 1, 1, 1, 1, 1, 2]),
        ("age", vec![40, 40, 8, 8, 7, 6, 18, 16, 19, 50]),
        ("ptype", vec![1, 1, 7, 7, 7, 7, 6, 6, 2, 1]),
        ("sex", vec![2, 2, 1, 1, 1, 1, 2, 2, 1, 1]),
    ] {
        persons.set(name, Column::I64(v)).unwrap();
    }
    persons
        .set(
            "is_student",
            Column::Bool(vec![
                false, false, true, true, true, true, true, true, false, false,
            ]),
        )
        .unwrap();
    persons
        .set("cdap_activity", Column::Str(vec![Some("M".into()); 10]))
        .unwrap();
    let selected = determine_escorting_participants(&hh, &persons, &settings).unwrap();
    assert_eq!(selected.index(), &[1]);
    for (c, expected) in [
        ("chauf_id1", 16),
        ("chauf_id2", 20),
        ("child_id1", 13),
        ("child_id2", 12),
        ("child_id3", 10),
    ] {
        assert_eq!(
            selected.column(c).unwrap().to_i64().unwrap(),
            vec![expected],
            "{c}"
        );
    }
    // The upstream warning path retains every household when none has an
    // escortee, and participant columns become NaN, not invented IDs.
    persons
        .set("cdap_activity", Column::Str(vec![Some("H".into()); 10]))
        .unwrap();
    let selected = determine_escorting_participants(&hh, &persons, &settings).unwrap();
    assert_eq!(selected.index(), hh.index());
    assert!(
        selected
            .column("child_id1")
            .unwrap()
            .to_f64()
            .unwrap()
            .iter()
            .all(|v| v.is_nan())
    );
    let selected =
        determine_escorting_participants(&hh.take(&[]), &persons.take(&[]), &settings).unwrap();
    assert!(selected.is_empty());
    assert!(selected.has("chauf_id2") && selected.has("child_id3"));
}

#[test]
fn school_escorting_no_eligible_children_keeps_integer_choices() {
    // Upstream's participant warning path retains all households. With
    // every household choosing, pandas assignment does not insert NaN
    // and the household choices remain int64 (school_escorting.py:620).
    let case = "se_seed0";
    let reference = ReferenceCheckpoints::read(case);
    let mut p = se_pipeline(case, &skim_source());
    let before = checkpoint_before(&reference, STEP);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .unwrap();
    // One household is enough to exercise assignment without missing
    // household rows. Keep persons/tours for the preprocessor's modes and
    // timetable, and avoid repeating the full 5,000-household simulation.
    let household = p.dataframe("households").unwrap().take(&[0]);
    p.add_table(household).unwrap();
    let mut persons = p.dataframe("persons").unwrap();
    persons
        .set("is_student", Column::Bool(vec![false; persons.len()]))
        .unwrap();
    p.add_table(persons).unwrap();
    p.run_model(STEP).unwrap();
    assert!(p.table("escort_bundles").unwrap().is_empty());
    for stage in ["outbound", "inbound", "outbound_cond"] {
        let choices = p
            .table("households")
            .unwrap()
            .column(&format!("school_escorting_{stage}"))
            .unwrap();
        assert_eq!(choices, &Column::I64(vec![1; choices.len()]));
    }
}

#[test]
fn school_escorting_empty_merge_preserves_trip_ids() {
    use tm_abm::steps::school_escorting::merge_school_escort_trips_into_pipeline;
    let mut p = Pipeline::new(se_config("se_seed0"), &data_dirs("se_seed0")).unwrap();
    let mut trips = Table::new("trips", "trip_id", vec![51, 9]);
    trips.set("tour_id", Column::I64(vec![6, 1])).unwrap();
    p.add_table(trips.clone()).unwrap();
    p.add_table(Table::new("tours", "tour_id", vec![])).unwrap();
    p.add_table(Table::new("school_escort_trips", "", vec![]))
        .unwrap();
    merge_school_escort_trips_into_pipeline(&mut p).unwrap();
    let result = p.table("trips").unwrap();
    assert_eq!(result.index(), trips.index());
    assert_eq!(
        result.column("tour_id").unwrap(),
        trips.column("tour_id").unwrap()
    );
    for c in [
        "escort_participants",
        "school_escort_direction",
        "school_escort_trip_id",
    ] {
        assert_eq!(
            result.column(c).unwrap(),
            &Column::Str(vec![None, None]),
            "{c}"
        );
    }
}

#[test]
fn school_escorting_mode_merge_follows_upstream_last_match() {
    use tm_abm::steps::school_escorting::force_escortee_trip_modes_to_match_chauffeur;
    let mut p = Pipeline::new(se_config("se_seed0"), &data_dirs("se_seed0")).unwrap();
    let mut se = Table::new("school_escort_trips", "trip_id", vec![11, 22, 33]);
    se.set("chauf_tour_id", Column::I64(vec![100, 100, 100]))
        .unwrap();
    p.add_table(se).unwrap();
    // Same leg, chauffeur followed by two children. Upstream's merge is
    // reversed: the chauffeur takes the last child's original mode.
    let mut trips = Table::new("trips", "trip_id", vec![11, 22, 33, 44]);
    for (c, v) in [
        ("origin", vec![1; 4]),
        ("destination", vec![2; 4]),
        ("depart", vec![8; 4]),
        ("tour_id", vec![100, 200, 300, 400]),
    ] {
        trips.set(c, Column::I64(v)).unwrap();
    }
    trips
        .set(
            "escort_participants",
            Column::Str(vec![Some("1_2".into()); 4]),
        )
        .unwrap();
    trips
        .set(
            "trip_mode",
            Column::Cat {
                codes: vec![0, 1, 2, 0],
                categories: vec!["DRIVEALONE".into(), "SHARED2".into(), "SHARED3".into()],
                ordered: false,
            },
        )
        .unwrap();
    force_escortee_trip_modes_to_match_chauffeur(&p, &mut trips).unwrap();
    let Column::Cat { codes, .. } = trips.column("trip_mode").unwrap() else {
        panic!("categorical")
    };
    assert_eq!(codes, &[2, 1, 2, 0]);
}

#[test]
fn school_escorting_rejoin_rejects_missing_and_duplicate_ids() {
    use tm_abm::steps::school_escorting::rejoin_school_escorting_trips;
    let rest = Table::new("trips", "trip_id", vec![4, 1]);
    let escort = Table::new("trips", "trip_id", vec![9]);
    assert_eq!(
        rejoin_school_escorting_trips(&[9, 1, 4], &rest, &escort)
            .unwrap()
            .index(),
        &[9, 1, 4]
    );
    assert!(
        rejoin_school_escorting_trips(&[7], &rest, &escort)
            .unwrap_err()
            .to_string()
            .contains("trip 7 went missing")
    );
    let duplicate = Table::new("trips", "trip_id", vec![4]);
    assert!(rejoin_school_escorting_trips(&[4], &rest, &duplicate).is_err());
}

#[test]
fn chain_se_seed0() {
    chained("se_seed0");
}

#[test]
fn chain_se_seed1() {
    chained("se_seed1");
}

#[test]
fn chain_se_wfh_seed0() {
    chained("se_wfh_seed0");
}

#[test]
fn chain_se_wfh_seed1() {
    chained("se_wfh_seed1");
}

#[test]
fn chain_se_eet_seed0() {
    chained("se_eet_seed0");
}

#[test]
fn chain_se_eet_seed1() {
    chained("se_eet_seed1");
}

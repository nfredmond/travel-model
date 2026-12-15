//! `free_parking` and `cdap_simulate` against ActivitySim 1.6.0's own
//! checkpoints, the CDAP interaction specs against the specs ActivitySim
//! wrote, and the first eight `prototype_mtc` steps chained from raw
//! inputs, for all 5,000 households at seeds 0 and 1 and for the
//! 10-household sample.
//!
//! Step tests start `free_parking` from every reference table current after
//! `auto_ownership_simulate`, and `cdap_simulate` from those current after
//! `free_parking`. After each step, every table the reference wrote at that
//! checkpoint is compared: the same set of tables, then for each table the
//! index name and values, the column names in order, each column's dtype,
//! and every value (exact except floats, which must be within
//! `ACTIVITYSIM_FLOAT`). `persons.cdap_activity` is categorical, so every
//! person's pattern must match exactly.
//!
//! The spec test builds the interaction specs for household sizes 2 to 5
//! from the case's configs and compares them with `output/cdap_spec_N.csv`:
//! the alternatives, then row by row the expression text and every
//! coefficient cell, exactly.

mod pipeline_support;

use std::time::{Duration, Instant};

use pipeline_support::{
    ASIM, ReferenceCheckpoints, Totals, checkpoint_before, compare_checkpoint, new_pipeline,
    record, skim_source,
};
use tm_abm::steps::cdap::CdapModel;
use tm_core::table::Column;
use tm_parity::{Comparison, fixtures};

const STEP: &str = "step test";
const CHAINED: &str = "chained from raw inputs, eight steps";

const EIGHT_STEPS: [&str; 8] = [
    "initialize_landuse",
    "initialize_households",
    "compute_accessibility",
    "school_location",
    "workplace_location",
    "auto_ownership_simulate",
    "free_parking",
    "cdap_simulate",
];

fn labels(c: &Column) -> Vec<Option<String>> {
    match c {
        Column::Cat {
            codes, categories, ..
        } => codes
            .iter()
            .map(|&k| (k >= 0).then(|| categories[k as usize].clone()))
            .collect(),
        Column::Str(v) => v.clone(),
        other => panic!("cdap_activity is {}", other.dtype()),
    }
}

/// How many persons' patterns match the reference after `cdap_simulate`,
/// out of how many persons.
fn pattern_matches(
    p: &tm_abm::pipeline::Pipeline,
    reference: &ReferenceCheckpoints,
) -> (usize, usize) {
    let theirs = reference.table("cdap_simulate", "persons");
    let ref_ids = theirs.i64("person_id");
    let ref_labels = labels(theirs.column("cdap_activity"));
    let ours = p.table("persons").expect("persons");
    let our_labels = labels(ours.column("cdap_activity").expect("cdap_activity"));
    if ours.index() != ref_ids.as_slice() {
        return (0, ref_ids.len());
    }
    let same = our_labels
        .iter()
        .zip(&ref_labels)
        .filter(|(a, b)| a == b && a.is_some())
        .count();
    (same, ref_ids.len())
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
    eprintln!("{case} {step}: {:.2?}", t0.elapsed());
    if step == "cdap_simulate" {
        let (same, n) = pattern_matches(&p, &reference);
        eprintln!("{case} {step}: cdap_activity matches for {same} of {n} persons");
    }
    let totals = compare_checkpoint(&p, &reference, step);
    record(step, case, STEP, &totals);
}

fn chained_test(case: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let t0 = Instant::now();
    let mut p = new_pipeline(case, &skims);
    let setup = t0.elapsed();
    let mut failed_steps = Vec::new();
    let mut all = Totals::default();
    let mut run_time = Duration::ZERO;
    for step in EIGHT_STEPS {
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
        // Record every step before failing on any of them.
        let r = std::panic::catch_unwind(|| record(step, case, CHAINED, &totals));
        if totals.failures > 0 || r.is_err() {
            failed_steps.push(step);
        }
    }
    let (same, n) = pattern_matches(&p, &reference);
    eprintln!("{case} chained: cdap_activity matches for {same} of {n} persons");
    eprintln!(
        "{case}: pipeline and skims {setup:.2?}; eight steps {run_time:.2?}; {}",
        all.note()
    );
    assert!(
        failed_steps.is_empty(),
        "{case}: chained steps failed: {failed_steps:?}"
    );
}

/// `cdap_spec_N.csv` as ActivitySim wrote it (`spec.to_csv(index=True)`):
/// the alternatives, then each row's expression and coefficient cells. No
/// expression contains a comma, so a plain split reads it.
fn read_reference_spec(case: &str, hhsize: usize) -> (Vec<String>, Vec<(String, Vec<f64>)>) {
    let path = fixtures::path(&format!(
        "prototype_mtc/{case}/output/cdap_spec_{hhsize}.csv"
    ));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut lines = text.lines();
    let header: Vec<String> = lines
        .next()
        .expect("header")
        .split(',')
        .map(str::to_string)
        .collect();
    assert_eq!(header[0], "Expression", "{}", path.display());
    let rows = lines
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut cells = l.split(',');
            let expr = cells.next().expect("expression").to_string();
            let values = cells
                .map(|c| {
                    c.parse::<f64>().unwrap_or_else(|_| {
                        panic!("{}: cell '{c}' is not a number", path.display())
                    })
                })
                .collect();
            (expr, values)
        })
        .collect();
    (header[1..].to_vec(), rows)
}

fn spec_test(case: &str) {
    let skims = skim_source();
    let p = new_pipeline(case, &skims);
    let model = CdapModel::load(&p).expect("CDAP model loads");
    let mut cmp = Comparison {
        criterion: "exact: alternatives, row count, row order, expression text, and every coefficient cell (float64)".to_string(),
        count: 0,
        failures: 0,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: None,
    };
    let fail = |cmp: &mut Comparison, what: String, a: String, e: String| {
        cmp.failures += 1;
        if cmp.first_failure.is_none() {
            cmp.first_failure = Some((cmp.count, format!("{what}: {a}"), e));
        }
    };
    let mut rows = 0;
    let mut cells = 0;
    for hhsize in 2..=5 {
        let ours = model.spec_for(hhsize);
        let (alts, theirs) = read_reference_spec(case, hhsize);
        cmp.count += 1;
        if ours.alternatives != alts {
            fail(
                &mut cmp,
                format!("size {hhsize} alternatives"),
                format!("{:?}", ours.alternatives),
                format!("{alts:?}"),
            );
        }
        cmp.count += 1;
        if ours.expressions.len() != theirs.len() {
            fail(
                &mut cmp,
                format!("size {hhsize} row count"),
                ours.expressions.len().to_string(),
                theirs.len().to_string(),
            );
        }
        for (r, ((expr, values), (ref_expr, ref_values))) in ours
            .expressions
            .iter()
            .zip(&ours.values)
            .zip(&theirs)
            .enumerate()
        {
            rows += 1;
            cmp.count += 1;
            if expr != ref_expr {
                fail(
                    &mut cmp,
                    format!("size {hhsize} row {r} expression"),
                    expr.clone(),
                    ref_expr.clone(),
                );
            }
            cmp.count += 1;
            if values.len() != ref_values.len() {
                fail(
                    &mut cmp,
                    format!("size {hhsize} row {r} cell count"),
                    values.len().to_string(),
                    ref_values.len().to_string(),
                );
                continue;
            }
            for (j, (a, e)) in values.iter().zip(ref_values).enumerate() {
                cells += 1;
                cmp.count += 1;
                let d = (a - e).abs();
                cmp.max_abs_err = cmp.max_abs_err.max(d);
                if e.abs() > 0.0 {
                    cmp.max_rel_err = cmp.max_rel_err.max(d / e.abs());
                }
                if a.to_bits() != e.to_bits() {
                    fail(
                        &mut cmp,
                        format!(
                            "size {hhsize} row {r} ({expr}) column {}",
                            alts.get(j).cloned().unwrap_or_default()
                        ),
                        a.to_string(),
                        e.to_string(),
                    );
                }
            }
        }
    }
    let note = format!("household sizes 2 to 5: {rows} rows, {cells} coefficient cells");
    eprintln!(
        "{case}: CDAP interaction specs: {} failures; {note}",
        cmp.failures
    );
    tm_parity::ledger::check(
        ASIM,
        "CDAP interaction specs",
        &format!("{case}, specs built from the case configs"),
        &cmp,
        &note,
    );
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
    free_parking_seed0_all: "seed0_all", "free_parking";
    free_parking_seed1_all: "seed1_all", "free_parking";
    free_parking_regress10: "regress10", "free_parking";
    cdap_simulate_seed0_all: "seed0_all", "cdap_simulate";
    cdap_simulate_seed1_all: "seed1_all", "cdap_simulate";
    cdap_simulate_regress10: "regress10", "cdap_simulate";
}

#[test]
fn cdap_specs_seed0_all() {
    spec_test("seed0_all");
}

#[test]
fn cdap_specs_seed1_all() {
    spec_test("seed1_all");
}

#[test]
fn cdap_specs_regress10() {
    spec_test("regress10");
}

#[test]
fn eight_steps_chained_seed0_all() {
    chained_test("seed0_all");
}

#[test]
fn eight_steps_chained_seed1_all() {
    chained_test("seed1_all");
}

#[test]
fn eight_steps_chained_regress10() {
    chained_test("regress10");
}

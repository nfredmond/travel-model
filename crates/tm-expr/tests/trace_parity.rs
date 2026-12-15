//! Expression values against a trace of a real ActivitySim 1.6.0 run.
//!
//! For every recorded `assign_variables`, `eval_utilities`,
//! `eval_variables`, and `eval_interaction_utilities` call, every row is
//! evaluated from the recorded inputs and compared with the recorded result:
//! dtype exact; integers, booleans, and strings exact; floats under
//! `tolerances::ACTIVITYSIM_FLOAT`. Simulate calls also compare the float64
//! expression-values matrix and the utilities; interaction calls compare each
//! term and the summed utilities. Skim lookups are checked against the
//! recorded lookups, and the rebuilt lognormal draws against the recorded
//! draws.
//!
//! Stage A (steps 01 to 06) must pass and is recorded in the parity ledger,
//! one row per spec file per step. Stage B runs all 29 steps and writes
//! `docs/expression-coverage.md`.

mod common;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::rc::Rc;

use common::harness::{self, RowOutcome, Status, StepReport};
use common::{FixtureSkims, RowCheck, Step};
use tm_parity::{Comparison, ledger, tolerances};

const SOURCE: &str = "ActivitySim 1.6.0";
const PIECE: &str = "Expression values";

/// Per spec file, the totals of one step.
#[derive(Default, Debug, Clone)]
struct Totals {
    calls: usize,
    rows: usize,
    matching: usize,
    differing: usize,
    unsupported: usize,
    values: usize,
    failures: usize,
    max_abs: f64,
    max_rel: f64,
    type_only: usize,
    first_problem: Option<String>,
}

impl Totals {
    fn add_row(&mut self, r: &RowOutcome) {
        self.rows += 1;
        match &r.status {
            Status::Match => self.matching += 1,
            Status::Differ(why) => {
                self.differing += 1;
                if self.first_problem.is_none() {
                    self.first_problem = Some(format!(
                        "call {} row {} `{}`: {why}",
                        r.call_id, r.row, r.expression
                    ));
                }
            }
            Status::Unsupported(c) => {
                self.unsupported += 1;
                if self.first_problem.is_none() {
                    self.first_problem = Some(format!(
                        "call {} row {} `{}`: unsupported {c}",
                        r.call_id, r.row, r.expression
                    ));
                }
            }
        }
        if r.check.type_only {
            self.type_only += 1;
        }
        self.add_check(&r.check);
    }

    fn add_check(&mut self, c: &RowCheck) {
        self.values += c.values;
        self.failures += c.failures;
        self.max_abs = self.max_abs.max(c.max_abs);
        self.max_rel = self.max_rel.max(c.max_rel);
    }
}

fn totals_by_spec(report: &StepReport) -> BTreeMap<String, Totals> {
    let mut out: BTreeMap<String, Totals> = BTreeMap::new();
    for r in &report.rows {
        out.entry(r.spec_file.clone()).or_default().add_row(r);
    }
    for c in &report.calls {
        let t = out.entry(c.spec_file.clone()).or_default();
        t.add_check(&c.check);
        if let Some(p) = &c.check.problem {
            t.failures += usize::from(c.check.failures == 0);
            if t.first_problem.is_none() {
                t.first_problem = Some(format!("call {} {}: {p}", c.call_id, c.what));
            }
        }
    }
    for (spec, n) in &report.call_counts {
        out.entry(spec.clone()).or_default().calls = *n;
    }
    out
}

fn load_shared() -> (
    Rc<std::collections::HashMap<String, tm_expr::Value>>,
    Rc<FixtureSkims>,
) {
    (Rc::new(common::settings()), Rc::new(FixtureSkims::load()))
}

fn run(step_numbers: std::ops::RangeInclusive<usize>) -> Vec<(Step, StepReport)> {
    let (settings, skims) = load_shared();
    let mut out = Vec::new();
    for (n, name, dir) in common::step_folders() {
        if !step_numbers.contains(&n) {
            continue;
        }
        let step = Step::load(n, &name, &dir);
        let report = harness::run_step(&step, &settings, &skims);
        out.push((step, report));
    }
    out
}

#[test]
fn stage_a_steps_01_to_06_match_activitysim() {
    let results = run(1..=6);
    assert_eq!(results.len(), 6, "trace folders 01 to 06 must all exist");
    let mut failed = Vec::new();
    let mut summary = String::new();
    for (step, report) in &results {
        let totals = totals_by_spec(report);
        assert!(
            !totals.is_empty(),
            "{} recorded no expression calls",
            step.label()
        );
        for (spec, t) in totals {
            let passed_rows = t.differing == 0 && t.unsupported == 0 && t.failures == 0;
            let cmp = Comparison {
                criterion: format!(
                    "dtype exact; integers, booleans, strings exact; floats {}",
                    tolerances::ACTIVITYSIM_FLOAT.describe()
                ),
                count: t.values,
                failures: if passed_rows {
                    0
                } else {
                    t.failures.max(t.differing + t.unsupported)
                },
                max_abs_err: t.max_abs,
                max_rel_err: t.max_rel,
                first_failure: t.first_problem.clone().map(|p| (0, p, String::new())),
            };
            let case = format!("{spec}, {}", step.label());
            let note = format!(
                "{} calls, {} rows ({} checked by type only); dtypes, expression-values matrix, utilities, interaction terms, skim lookups, and lognormal draws checked",
                t.calls, t.rows, t.type_only
            );
            let ok = ledger::record(SOURCE, PIECE, &case, &cmp, &note);
            let _ = writeln!(
                summary,
                "{:<60} {:>3} calls {:>5} rows {:>8} values  max abs {:.3e}  max rel {:.3e}  {}",
                case,
                t.calls,
                t.rows,
                t.values,
                t.max_abs,
                t.max_rel,
                if ok { "pass" } else { "FAIL" }
            );
            if !ok {
                failed.push(format!(
                    "{case}: {} differing, {} unsupported, {} values outside; first: {}",
                    t.differing,
                    t.unsupported,
                    t.failures,
                    t.first_problem.unwrap_or_default()
                ));
            }
        }
    }
    println!("{summary}");
    let mut kinds: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (_, report) in &results {
        for c in &report.calls {
            let e = kinds.entry(c.what.clone()).or_default();
            e.0 += 1;
            e.1 += c.check.values;
        }
    }
    for (what, (n, v)) in kinds {
        println!("call checks: {what}: {n} calls, {v} values");
    }
    assert!(
        failed.is_empty(),
        "Stage A failures:\n{}",
        failed.join("\n")
    );
}

/// Stage B: all 29 steps. Writes `docs/expression-coverage.md` and checks
/// that every recorded row is accounted for.
#[test]
fn stage_b_coverage_of_all_steps() {
    let results = run(1..=29);
    let mut doc = String::new();
    let mut by_spec: BTreeMap<String, Totals> = BTreeMap::new();
    let mut by_step: Vec<(String, Totals)> = Vec::new();
    let mut constructs: BTreeMap<String, (usize, String)> = BTreeMap::new();
    // (spec file, row, expression) -> (times, first step, first problem)
    let mut differing: BTreeMap<(String, usize, String), (usize, String, String)> = BTreeMap::new();
    let mut call_checks: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut call_problems: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    let mut recorded_rows = 0usize;
    for (step, report) in &results {
        recorded_rows += step
            .calls()
            .iter()
            .filter(|c| harness::KINDS.contains(&c["kind"].as_str().unwrap_or("")))
            .map(|c| c["rows"].as_array().map_or(0, Vec::len))
            .sum::<usize>();
        let mut step_t = Totals::default();
        for r in &report.rows {
            step_t.add_row(r);
            by_spec.entry(r.spec_file.clone()).or_default().add_row(r);
            match &r.status {
                Status::Unsupported(c) => {
                    let e = constructs.entry(c.clone()).or_insert((0, String::new()));
                    e.0 += 1;
                    if e.1.is_empty() {
                        e.1 = format!(
                            "{} ({}): `{}`",
                            r.spec_file,
                            step.label(),
                            r.expression.replace('|', "\\|")
                        );
                    }
                }
                Status::Differ(why) => {
                    let key = (r.spec_file.clone(), r.row, r.expression.clone());
                    let e = differing
                        .entry(key)
                        .or_insert((0, step.label(), why.clone()));
                    e.0 += 1;
                }
                Status::Match => {}
            }
        }
        for c in &report.calls {
            let e = call_checks.entry(c.what.clone()).or_default();
            e.0 += 1;
            if !c.check.ok() {
                e.1 += 1;
                let why = c
                    .check
                    .problem
                    .clone()
                    .unwrap_or_else(|| "values outside the criterion".into());
                let why = if why.starts_with("not compared") {
                    why
                } else {
                    format!("{why} (first: {} call {})", c.spec_file, c.call_id)
                };
                *call_problems
                    .entry((c.what.clone(), c.spec_file.clone(), why))
                    .or_default() += 1;
            }
        }
        for (spec, n) in &report.call_counts {
            by_spec.entry(spec.clone()).or_default().calls += n;
        }
        by_step.push((step.label(), step_t));
    }
    let total = by_spec.values().fold(Totals::default(), |mut a, t| {
        a.rows += t.rows;
        a.matching += t.matching;
        a.differing += t.differing;
        a.unsupported += t.unsupported;
        a.calls += t.calls;
        a.type_only += t.type_only;
        a
    });
    assert_eq!(
        total.rows, recorded_rows,
        "every recorded row must be evaluated and counted"
    );
    assert_eq!(
        total.rows,
        total.matching + total.differing + total.unsupported
    );

    let _ = writeln!(
        doc,
        "# Expression coverage against the ActivitySim 1.6.0 trace\n"
    );
    let _ = writeln!(
        doc,
        "Generated by `cargo test -p tm-expr --test trace_parity stage_b` from the trace in `fixtures/prototype_mtc/trace` \
         (100 households, seed 0; see `docs/dtype-census.md`). Do not edit by hand.\n"
    );
    let _ = writeln!(
        doc,
        "Every row of every recorded `assign_variables`, `eval_utilities`, `eval_variables`, and `eval_interaction_utilities` \
         call is evaluated by `tm-expr` from the recorded inputs and compared with the recorded result. A row matches when its \
         result type and dtype are identical, integers, booleans, and strings are equal, and floats are \
         {} (`tm_parity::tolerances::ACTIVITYSIM_FLOAT`). A row is unsupported when the evaluator stops with an \
         \"unsupported\" error naming the construct; it is never guessed. Every other outcome, including other errors, \
         counts as differing. When a row does not match, the recorded result is fed to later rows (when the trace holds \
         it), so each verdict depends on that row alone. Rows whose result is a function or dict are checked by type only \
         ({} rows); their values are tested through the rows that use them.\n\n\
         The timetable `tt` (`TimeTable`) and the time-window helpers (`hh_time_window_overlap`, \
         `person_time_window_overlap`, `person_max_window`) are computed by `tm-timetable`. Their state, the window \
         array each call read, comes from the separate recording in `fixtures/prototype_mtc/trace_tt` \
         (`reference/activitysim/build_timetable_fixtures.py`), matched by expression call id and row; the arguments \
         come from the evaluator. `network_los.skim_time_period_label` of an ndarray returns a NumPy fixed-width \
         unicode array (`<U2`); the evaluator returns an ndarray of strings (`Column::Str`, dtype `object`), and the \
         comparison treats NumPy's `<U` dtypes as string arrays, comparing the labels one by one. \
         The size-term matrix `size_terms` (`DataFrameMatrix`) that trip destination binds is a host object whose \
         state neither recording holds; the test host rebuilds it from the trace run's land use and \
         `destination_choice_size_terms.csv` (`tour_destination_size_terms(..., \"trip\")`) and answers \
         `size_terms.get` and `size_terms.get_cols` through `Host::call_method`. Utilities of a call are compared only \
         when every row of the call was reproduced.\n",
        tolerances::ACTIVITYSIM_FLOAT.describe(),
        total.type_only
    );
    let _ = writeln!(doc, "## Totals\n");
    let _ = writeln!(
        doc,
        "| Calls | Rows evaluated | Matching | Differing | Unsupported |"
    );
    let _ = writeln!(doc, "|--:|--:|--:|--:|--:|");
    let _ = writeln!(
        doc,
        "| {} | {} | {} | {} | {} |\n",
        total.calls, total.rows, total.matching, total.differing, total.unsupported
    );
    let _ = writeln!(
        doc,
        "Whole-call checks (a call fails if any value in it is outside the criterion or it could not be compared):\n"
    );
    let _ = writeln!(doc, "| Check | Calls | Failing |");
    let _ = writeln!(doc, "|---|--:|--:|");
    for (what, (n, bad)) in &call_checks {
        let _ = writeln!(doc, "| {what} | {n} | {bad} |");
    }
    if !call_problems.is_empty() {
        let _ = writeln!(doc, "\nWhy the failing whole-call checks failed:\n");
        let _ = writeln!(doc, "| Check | Spec file | Calls | Reason |");
        let _ = writeln!(doc, "|---|---|--:|---|");
        for ((what, spec, why), n) in &call_problems {
            let _ = writeln!(
                doc,
                "| {what} | {spec} | {n} | {} |",
                why.replace('|', "\\|")
            );
        }
    }
    let _ = writeln!(doc, "\n## By spec file\n");
    let _ = writeln!(
        doc,
        "| Spec file | Calls | Rows evaluated | Matching | Differing | Unsupported |"
    );
    let _ = writeln!(doc, "|---|--:|--:|--:|--:|--:|");
    for (spec, t) in &by_spec {
        let _ = writeln!(
            doc,
            "| {spec} | {} | {} | {} | {} | {} |",
            t.calls, t.rows, t.matching, t.differing, t.unsupported
        );
    }
    let _ = writeln!(doc, "\n## By step\n");
    let _ = writeln!(
        doc,
        "| Step | Rows evaluated | Matching | Differing | Unsupported |"
    );
    let _ = writeln!(doc, "|---|--:|--:|--:|--:|");
    for (label, t) in &by_step {
        let _ = writeln!(
            doc,
            "| {label} | {} | {} | {} | {} |",
            t.rows, t.matching, t.differing, t.unsupported
        );
    }
    let _ = writeln!(doc, "\n## Unsupported constructs\n");
    if constructs.is_empty() {
        let _ = writeln!(doc, "None.");
    } else {
        let _ = writeln!(doc, "| Construct | Rows | Example |");
        let _ = writeln!(doc, "|---|--:|---|");
        for (c, (n, ex)) in &constructs {
            let _ = writeln!(doc, "| {} | {n} | {ex} |", c.replace('|', "\\|"));
        }
    }
    let _ = writeln!(doc, "\n## Differing rows\n");
    if differing.is_empty() {
        let _ = writeln!(doc, "None.");
    } else {
        let _ = writeln!(
            doc,
            "{} differing rows, grouped by spec row (the step and problem shown are the first seen):\n",
            total.differing
        );
        let _ = writeln!(
            doc,
            "| Spec file | Row | Expression | Times | First step | Problem |"
        );
        let _ = writeln!(doc, "|---|--:|---|--:|---|---|");
        for ((spec, row, expr), (n, step, why)) in &differing {
            let _ = writeln!(
                doc,
                "| {spec} | {row} | `{}` | {n} | {step} | {} |",
                expr.replace('|', "\\|"),
                why.replace('|', "\\|")
            );
        }
    }
    let path = tm_parity::fixtures::workspace_root().join("docs/expression-coverage.md");
    std::fs::write(&path, doc).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
    println!(
        "rows {} matching {} differing {} unsupported {}",
        total.rows, total.matching, total.differing, total.unsupported
    );
}

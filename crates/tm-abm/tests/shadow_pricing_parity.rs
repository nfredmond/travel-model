//! Shadow pricing in school and workplace location choice against
//! ActivitySim 1.6.0, for all 5,000 households with `use_shadow_pricing` on.
//!
//! Cases (see `reference/activitysim/build_fixtures.py`):
//!
//! - `sp_seed0`, `sp_seed1`: the pack's own `shadow_pricing.yaml` (ctramp,
//!   10 iterations, size tables not scaled);
//! - `sp_daysim_seed0`: the daysim method with size tables scaled to the
//!   choosers;
//! - `sp_simulation_seed0`: the simulation method with land use targets;
//! - `sp_warm_seed0`: ctramp from the prices `sp_seed0` ended with, loaded
//!   from a second data folder, for 3 iterations;
//! - `sp_scaled_seed0`: ctramp with size tables scaled to the choosers, the
//!   settings a real run uses (10 iterations, never within tolerance);
//! - `sp_ctramp_converge_seed0`: ctramp, scaled, `DAMPING_FACTOR` 0.5, and a
//!   fit test loose enough to pass (school on iteration 2, workplace on 4);
//! - `sp_daysim_converge_seed0`: daysim, scaled, `DAYSIM_ABSOLUTE_TOLERANCE`
//!   5 (it binds above a desired size of 50), passing on iterations 6 and 7;
//! - `sp_simulation_threshold_seed0`: the simulation method with
//!   `TARGET_THRESHOLD` 5000, above five zones' jobs (school passes at once);
//! - `sp_eet_seed0`: the pack's ctramp settings with explicit error terms
//!   on (Poisson sampling; every pass after the first resets each chooser's
//!   random offsets);
//! - `sp_eet_simulation_seed0`, `sp_eet_simulation_seed1`: the simulation
//!   method with explicit error terms on (the persons who choose again are
//!   drawn from a channel of their own).
//!
//! Each step test restores every reference table current before the step,
//! runs the step, and makes these comparisons with ActivitySim:
//!
//! 1. Every table ActivitySim wrote at the step's checkpoint (persons,
//!    households, the modeled size table, and the shadow price table), as
//!    the other step tests compare them.
//! 2. Every iteration: the number of iterations, and at each one the
//!    modeled size (exact) and the shadow prices (floats within
//!    `ACTIVITYSIM_FLOAT`) against the trace files ActivitySim wrote for
//!    that iteration, the fit counts (`total_fails`, `max_fail`,
//!    `converged`) against its log, and the desired size table.
//! 3. The per-segment fit numbers against the three tables ActivitySim logs
//!    when a model stops iterating (`num_fail`, `max_abs_diff`,
//!    `max_rel_diff`), for every iteration the log prints.
//! 4. The header and zone column of each trace file the engine wrote: the
//!    same text as ActivitySim's.
//!
//! One more check is the engine against itself and is counted apart, not in
//! the ledger row: each trace file the engine wrote holds its own float
//! text for each value and reads back, through its own reader, to the
//! values written. (That the float text is Python's is proven on
//! ActivitySim's own files by `python_float_repr_matches_reference_files`.)
//!
//! The `chunked_*` tests run the same steps the way the app does: each pass
//! of location choice is split into chunks of choosers handled by worker
//! pipelines (`iterate_location_choice_with` with a runner), and the result
//! is held to the same comparisons with ActivitySim.

mod pipeline_support;

use std::path::{Path, PathBuf};
use std::time::Instant;

use pipeline_support::{
    ASIM, ReferenceCheckpoints, checkpoint_before, compare_checkpoint, data_dir, new_pipeline,
    pack_root, record, skim_source,
};
use tm_abm::location::location_choice::{
    PassChoices, SegmentChoices, iterate_location_choice_with, location_pass,
};
use tm_abm::location::shadow_pricing::{
    ShadowPriceCalculator, ShadowPriceMethod, ShadowPricingOff, ShadowPricingReport,
    python_float_repr, read_shadow_prices_csv,
};
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_core::table::{Column, Table};
use tm_parity::{Comparison, fixtures, ledger, tolerances};

const STEP: &str = "step test, shadow pricing on";

/// Every shadow-pricing case.
const SP_CASES: [&str; 12] = [
    "sp_seed0",
    "sp_seed1",
    "sp_daysim_seed0",
    "sp_simulation_seed0",
    "sp_warm_seed0",
    "sp_scaled_seed0",
    "sp_ctramp_converge_seed0",
    "sp_daysim_converge_seed0",
    "sp_simulation_threshold_seed0",
    "sp_eet_seed0",
    "sp_eet_simulation_seed0",
    "sp_eet_simulation_seed1",
];

fn selector(step: &str) -> &'static str {
    match step {
        "school_location" => "school",
        "workplace_location" => "workplace",
        other => panic!("not a location step: {other}"),
    }
}

/// The reference trace file `shadow_price_<selector>_<what>[_<i>]-<run id>.csv`.
fn reference_trace(case: &str, sel: &str, what: &str, iteration: Option<usize>) -> Option<PathBuf> {
    let dir = fixtures::path(&format!("prototype_mtc/{case}/output/trace"));
    let stem = match iteration {
        Some(i) => format!("shadow_price_{sel}_{what}_{i}-"),
        None => format!("shadow_price_{sel}_{what}-"),
    };
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("trace folder")
        .map(|e| e.expect("entry").path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&stem) && n.ends_with(".csv"))
        })
        .collect();
    assert!(found.len() <= 1, "{case}: more than one trace file {stem}*");
    found.pop()
}

/// How many iterations ActivitySim ran: the modeled size trace files
/// numbered 1, 2, ... without a gap.
fn reference_iterations(case: &str, sel: &str) -> usize {
    let mut n = 0;
    while reference_trace(case, sel, "modeled_size", Some(n + 1)).is_some() {
        n += 1;
    }
    n
}

/// One `check_fit` line of ActivitySim's log.
#[derive(Debug, PartialEq)]
struct LoggedFit {
    iteration: usize,
    converged: bool,
    max_fail: f64,
    total_fails: usize,
}

/// `check_fit <selector> iteration: N converged: X max_fail: M total_fails: T`
/// lines (`abm/tables/shadow_pricing.py:685-688`), in order.
fn logged_fits(case: &str, sel: &str) -> Vec<LoggedFit> {
    let log = std::fs::read_to_string(fixtures::path(&format!(
        "prototype_mtc/{case}/output/activitysim.log"
    )))
    .expect("activitysim.log");
    let marker = format!("check_fit {sel} iteration: ");
    log.lines()
        .filter_map(|line| line.split_once(&marker).map(|(_, rest)| rest))
        .map(|rest| {
            let words: Vec<&str> = rest.split_whitespace().collect();
            // N converged: X max_fail: M total_fails: T
            assert_eq!(
                (words[1], words[3], words[5]),
                ("converged:", "max_fail:", "total_fails:"),
                "unexpected check_fit line: {rest}"
            );
            LoggedFit {
                iteration: words[0].parse().expect("iteration"),
                converged: match words[2] {
                    "True" => true,
                    "False" => false,
                    other => panic!("converged: {other}"),
                },
                max_fail: words[4].parse().expect("max_fail"),
                total_fails: words[6].parse().expect("total_fails"),
            }
        })
        .collect()
}

/// One of the three tables ActivitySim logs when a location model stops
/// iterating (`abm/tables/shadow_pricing.py:691-694`): a row per segment and
/// a column per iteration. pandas prints only the columns that fit in 80
/// characters and puts `...` for the ones in the middle, so this holds the
/// cells the log prints, as text: for each segment, `(iteration, text)`.
struct LoggedTable {
    rows: Vec<(String, Vec<(usize, String)>)>,
}

/// The logged table `what` (`num_fail`, `max_abs_diff`, or `max_rel_diff`)
/// whose rows are `segments`, in that order.
fn logged_table(case: &str, what: &str, segments: &[String]) -> LoggedTable {
    let log = std::fs::read_to_string(fixtures::path(&format!(
        "prototype_mtc/{case}/output/activitysim.log"
    )))
    .expect("activitysim.log");
    let lines: Vec<&str> = log.lines().collect();
    let marker = format!("shadow_pricing {what}");
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim_end() != marker {
            continue;
        }
        let header: Vec<&str> = lines[i + 1].split_whitespace().collect();
        let mut rows = Vec::new();
        for line in &lines[i + 2..] {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.len() != header.len() + 1 || !segments.iter().any(|s| s == tokens[0]) {
                break;
            }
            let cells = header
                .iter()
                .zip(&tokens[1..])
                .filter(|(h, _)| **h != "...")
                .map(|(h, v)| {
                    let iteration = h
                        .strip_prefix("iter")
                        .and_then(|n| n.parse::<usize>().ok())
                        .unwrap_or_else(|| panic!("{case}: unexpected column {h} in {marker}"));
                    (iteration, v.to_string())
                })
                .collect();
            rows.push((tokens[0].to_string(), cells));
        }
        if rows.iter().map(|r| &r.0).eq(segments.iter()) {
            found.push(LoggedTable { rows });
        }
    }
    assert_eq!(
        found.len(),
        1,
        "{case}: expected one logged {what} table with rows {segments:?}"
    );
    found.pop().unwrap()
}

/// A float as ActivitySim's log prints it. pandas rounds each value to six
/// decimals and then drops the zeros that end every value of a column, so
/// a printed number stands for its six-decimal rounding: `NaN`, `inf`, or
/// fixed notation with six decimals. A column pandas printed in scientific
/// notation (very large or very small values) keeps the digits printed.
fn as_logged(x: f64, printed: &str) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if let Some((mantissa, _)) = printed.split_once('e') {
        let decimals = mantissa.split_once('.').map_or(0, |(_, f)| f.len());
        let s = format!("{:.*e}", decimals, x);
        let (m, e) = s.split_once('e').expect("exponent");
        let e: i32 = e.parse().expect("exponent");
        return format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    }
    format!("{x:.6}")
}

/// The last segment in `SEGMENT_IDS` order (`school_location.yaml`,
/// `workplace_location.yaml`). For the simulation method ActivitySim logs
/// as `max_rel_diff` the largest ratio of the segment its loop ended on
/// (`abm/tables/shadow_pricing.py:674`).
fn last_segment_id(sel: &str) -> &'static str {
    match sel {
        "school" => "gradeschool",
        "workplace" => "work_veryhigh",
        other => panic!("not a location selector: {other}"),
    }
}

/// Compare the report's per-segment fit numbers with the tables
/// ActivitySim logs, for every cell the log prints: `num_fail` exact, and
/// `max_abs_diff` and `max_rel_diff` equal at the six decimals printed.
///
/// For `ctramp` and `daysim` each row is a segment's own numbers, and
/// `share_failing_by_segment` is the logged count over the zones. For
/// `simulation` ActivitySim logs one number for all segments: the zones
/// failing, the largest absolute difference of any segment, and the largest
/// ratio of the last segment.
fn compare_logged_tables(t: &mut Tally, case: &str, sel: &str, report: &ShadowPricingReport) {
    let Some(first) = report.iterations.first().and_then(|i| i.fit.as_ref()) else {
        t.check(|| "a fit test to compare".into(), "missing", "present");
        return;
    };
    let segments: Vec<String> = first.segments.iter().map(|s| s.segment.clone()).collect();
    let simulation = report.method == Some(ShadowPriceMethod::Simulation);
    let shares = report.share_failing_by_segment();
    for what in ["num_fail", "max_abs_diff", "max_rel_diff"] {
        let table = logged_table(case, what, &segments);
        for (k, (segment, cells)) in table.rows.iter().enumerate() {
            for (iteration, printed) in cells {
                let label = || format!("logged {what} {segment} iteration {iteration}");
                let Some(fit) = report
                    .iterations
                    .iter()
                    .find(|i| i.iteration == *iteration)
                    .and_then(|i| i.fit.as_ref())
                else {
                    t.check(label, "missing", "present");
                    continue;
                };
                let seg = &fit.segments[k];
                t.values += 1;
                match what {
                    "num_fail" => {
                        let ours = if simulation {
                            fit.total_fails
                        } else {
                            seg.zones_failing
                        };
                        t.check(label, ours.to_string(), printed.clone());
                        if !simulation {
                            let logged: f64 = printed.parse().expect("a count");
                            t.check(
                                || format!("{} as a share of zones", label()),
                                shares[k].1[iteration - 1].to_bits(),
                                (logged / seg.zones as f64).to_bits(),
                            );
                        }
                    }
                    _ => {
                        let ours = match (simulation, what) {
                            (false, "max_abs_diff") => seg.max_abs_diff,
                            (false, _) => seg.max_rel_diff,
                            (true, "max_abs_diff") => fit
                                .segments
                                .iter()
                                .map(|s| s.max_abs_diff)
                                .fold(f64::NAN, |m, x| if x.is_nan() || m >= x { m } else { x }),
                            (true, _) => fit
                                .segments
                                .iter()
                                .find(|s| s.segment == last_segment_id(sel))
                                .map_or(f64::NAN, |s| s.max_rel_diff),
                        };
                        let logged: f64 = printed
                            .parse()
                            .unwrap_or_else(|_| panic!("{}: not a number: {printed}", label()));
                        t.check(label, as_logged(ours, printed), as_logged(logged, printed));
                    }
                }
            }
        }
    }
}

/// A running tally of checks for one ledger row.
#[derive(Default)]
struct Tally {
    checks: usize,
    values: usize,
    float_values: usize,
    failures: usize,
    max_abs: f64,
    max_rel: f64,
    first_failure: Option<(usize, String, String)>,
    problems: Vec<String>,
}

impl Tally {
    fn fail(&mut self, what: String, actual: String, expected: String) {
        self.failures += 1;
        if self.problems.len() < 20 {
            self.problems
                .push(format!("{what}: ours {actual}, reference {expected}"));
        }
        if self.first_failure.is_none() {
            self.first_failure = Some((self.checks, format!("{what}: {actual}"), expected));
        }
    }

    fn check<T: PartialEq + std::fmt::Debug>(&mut self, what: impl Fn() -> String, a: T, e: T) {
        self.checks += 1;
        if a != e {
            self.fail(what(), format!("{a:?}"), format!("{e:?}"));
        }
    }

    fn float(&mut self, what: impl Fn() -> String, a: f64, e: f64) {
        self.checks += 1;
        self.values += 1;
        self.float_values += 1;
        if a.is_finite() && e.is_finite() {
            let d = (a - e).abs();
            self.max_abs = self.max_abs.max(d);
            if e != 0.0 {
                self.max_rel = self.max_rel.max(d / e.abs());
            }
        }
        if !tolerances::ACTIVITYSIM_FLOAT.allows(a, e) {
            self.fail(what(), format!("{a:e}"), format!("{e:e}"));
        }
    }

    /// Compare a table with a reference trace table: index name and values,
    /// column names, dtypes, and every value (integers exact, floats within
    /// `ACTIVITYSIM_FLOAT`).
    fn table(&mut self, label: &str, ours: &Table, theirs: &Table) {
        self.check(
            || format!("{label} index name"),
            ours.index_name(),
            theirs.index_name(),
        );
        self.check(
            || format!("{label} zones"),
            ours.index().to_vec(),
            theirs.index().to_vec(),
        );
        self.values += ours.len();
        self.check(
            || format!("{label} columns"),
            ours.column_names().to_vec(),
            theirs.column_names().to_vec(),
        );
        if ours.index() != theirs.index() || ours.column_names() != theirs.column_names() {
            return;
        }
        for c in ours.column_names() {
            let (a, e) = (ours.column(c).unwrap(), theirs.column(c).unwrap());
            // A CSV holds no dtype beyond integer or float.
            self.check(
                || format!("{label}.{c} integer or float"),
                a.dtype().is_float(),
                e.dtype().is_float(),
            );
            match (a, e) {
                (Column::I64(x), Column::I64(y)) => {
                    for (z, (p, q)) in x.iter().zip(y).enumerate() {
                        self.values += 1;
                        self.check(|| format!("{label}.{c} zone {}", ours.index()[z]), p, q);
                    }
                }
                _ => {
                    let (x, y) = (a.to_f64().unwrap(), e.to_f64().unwrap());
                    for (z, (&p, &q)) in x.iter().zip(&y).enumerate() {
                        self.float(|| format!("{label}.{c} zone {}", ours.index()[z]), p, q);
                    }
                }
            }
        }
    }

    fn comparison(&self, criterion: &str) -> Comparison {
        Comparison {
            criterion: criterion.to_string(),
            count: self.checks,
            failures: self.failures,
            max_abs_err: self.max_abs,
            max_rel_err: self.max_rel,
            first_failure: self.first_failure.clone(),
        }
    }

    fn note(&self) -> String {
        format!(
            "{} values ({} float), {} checks",
            self.values, self.float_values, self.checks
        )
    }
}

/// The first line and first field of every line of a CSV file.
fn header_and_zones(path: &Path) -> (String, Vec<String>) {
    let text = std::fs::read_to_string(path).expect("csv");
    let mut lines = text.lines();
    let header = lines.next().unwrap_or_default().to_string();
    let zones = lines
        .map(|l| l.split(',').next().unwrap_or_default().to_string())
        .collect();
    (header, zones)
}

/// Compare a report's iterations with ActivitySim's trace files and log
/// (the first tally), and check the engine's own trace files against its
/// own formatter and reader (the second tally, kept out of the ledger row).
fn compare_iterations(
    case: &str,
    step: &str,
    report: &ShadowPricingReport,
    out: &Path,
) -> (Tally, Tally) {
    let sel = selector(step);
    let mut t = Tally::default();
    let mut own = Tally::default();
    let reference_n = reference_iterations(case, sel);
    t.check(
        || "iterations run".into(),
        report.iterations_run(),
        reference_n,
    );
    t.check(
        || "shadow pricing on".into(),
        report.use_shadow_pricing,
        true,
    );

    // The desired size table, written once.
    let theirs = reference_trace(case, sel, "desired_size", None).expect("desired size trace");
    let theirs_t = read_shadow_prices_csv(&theirs, "desired_size").expect("read");
    t.table("desired_size", &report.desired_size, &theirs_t);
    let ours_file = out
        .join("trace")
        .join(format!("shadow_price_{sel}_desired_size.csv"));
    check_written(
        &mut t,
        &mut own,
        "desired_size file",
        &ours_file,
        &report.desired_size,
        &theirs,
    );

    let fits = logged_fits(case, sel);
    t.check(
        || "check_fit lines in the log".into(),
        fits.len(),
        reference_n,
    );
    for it in &report.iterations {
        let i = it.iteration;
        let label = |what: &str| format!("iteration {i} {what}");
        // Modeled size, exact.
        let Some(theirs) = reference_trace(case, sel, "modeled_size", Some(i)) else {
            t.check(|| label("modeled size trace"), "missing", "present");
            continue;
        };
        let theirs_t = read_shadow_prices_csv(&theirs, "modeled_size").expect("read");
        t.table(&label("modeled_size"), &it.modeled_size, &theirs_t);
        let ours_file = out
            .join("trace")
            .join(format!("shadow_price_{sel}_modeled_size_{i}.csv"));
        check_written(
            &mut t,
            &mut own,
            &label("modeled_size file"),
            &ours_file,
            &it.modeled_size,
            &theirs,
        );

        // Shadow prices this iteration used.
        let theirs = reference_trace(case, sel, "shadow_prices", Some(i)).expect("price trace");
        let theirs_t = read_shadow_prices_csv(&theirs, "shadow_prices").expect("read");
        let ours = it
            .shadow_prices
            .as_ref()
            .expect("prices with shadow pricing on");
        t.table(&label("shadow_prices"), ours, &theirs_t);
        let ours_file = out
            .join("trace")
            .join(format!("shadow_price_{sel}_shadow_prices_{i}.csv"));
        check_written(
            &mut t,
            &mut own,
            &label("shadow_prices file"),
            &ours_file,
            ours,
            &theirs,
        );

        // The fit test.
        let Some(logged) = fits.iter().find(|f| f.iteration == i) else {
            t.check(|| label("check_fit log line"), "missing", "present");
            continue;
        };
        let fit = it.fit.as_ref().expect("fit with shadow pricing on");
        t.check(|| label("total_fails"), fit.total_fails, logged.total_fails);
        t.check(|| label("converged"), fit.converged, logged.converged);
        t.float(|| label("max_fail"), fit.max_fail, logged.max_fail);
    }
    compare_logged_tables(&mut t, case, sel, report);
    (t, own)
}

/// The engine's trace file. Against ActivitySim (`t`): its header and zone
/// column are the reference file's text. Against the engine itself (`own`):
/// every value is written as the text `python_float_repr` gives for it, and
/// the file reads back, through the engine's reader (pandas' parsing
/// rules), to the values written within `ACTIVITYSIM_FLOAT`. (pandas'
/// default float parser is not correctly rounded, so a file ActivitySim
/// writes does not read back bit for bit either.)
fn check_written(
    t: &mut Tally,
    own: &mut Tally,
    label: &str,
    ours_file: &Path,
    values: &Table,
    theirs: &Path,
) {
    let text = std::fs::read_to_string(ours_file).expect("our trace file");
    let rows: Vec<Vec<&str>> = text
        .lines()
        .skip(1)
        .map(|l| l.split(',').collect())
        .collect();
    own.check(|| format!("{label} rows"), rows.len(), values.len());
    for (k, c) in values.column_names().iter().enumerate() {
        let col = values.column(c).unwrap();
        let expected: Vec<String> = match col {
            Column::F64(v) => v
                .iter()
                .map(|&x| {
                    if x.is_nan() {
                        String::new()
                    } else {
                        python_float_repr(x)
                    }
                })
                .collect(),
            other => other
                .to_i64()
                .expect("integer column")
                .iter()
                .map(i64::to_string)
                .collect(),
        };
        let written: Vec<String> = rows
            .iter()
            .map(|r| r.get(k + 1).copied().unwrap_or("<missing>").to_string())
            .collect();
        own.values += written.len();
        own.check(|| format!("{label}.{c} text"), written, expected);
    }
    let back = read_shadow_prices_csv(ours_file, values.name()).expect("our trace file");
    own.table(&format!("{label} read back"), &back, values);
    t.check(
        || format!("{label} header and zones"),
        header_and_zones(ours_file),
        header_and_zones(theirs),
    );
}

/// Worker pipelines and choosers per chunk in the `chunked_*` tests: small
/// enough that every pass has several chunks (1,633 students and 4,361
/// workers) and every worker more than one.
const RUNNER_WORKERS: usize = 3;
const RUNNER_CHUNK: usize = 400;

const CHUNKED: &str = "step test, shadow pricing on, location passes in chunks";

/// One pass's chunks, merged in chunk order.
fn merge_pass(got: Vec<PassChoices>) -> PassChoices {
    let mut out = PassChoices {
        choices: SegmentChoices::default(),
        skipped: Vec::new(),
        empty_segments: Vec::new(),
    };
    let (mut ls, mut mcls) = (Vec::new(), Vec::new());
    let (mut with_ls, mut with_mcls) = (false, false);
    for g in got {
        out.choices.chooser_ids.extend(&g.choices.chooser_ids);
        out.choices.choices.extend(&g.choices.choices);
        if let Some(v) = &g.choices.logsums {
            with_ls = true;
            ls.extend(v);
        }
        if let Some(v) = &g.choices.mode_choice_logsums {
            with_mcls = true;
            mcls.extend(v);
        }
        out.skipped.extend(g.skipped);
        out.empty_segments.extend(g.empty_segments);
    }
    out.choices.logsums = with_ls.then_some(ls);
    out.choices.mode_choice_logsums = with_mcls.then_some(mcls);
    out
}

/// A location step run the way the app runs it: the coordinating pipeline
/// `p` keeps the shadow prices, the fit test, and the tables, and each pass
/// of choices is made by worker pipelines, chunk `k` of `RUNNER_CHUNK`
/// choosers always by worker `k % RUNNER_WORKERS`. Every worker stays inside
/// the same step for the whole run, so a chooser's stream position carries
/// from pass to pass as in the serial step.
fn run_in_chunks(
    p: &mut Pipeline,
    workers: &mut [Pipeline; RUNNER_WORKERS],
    step: &str,
) -> tm_abm::Result<()> {
    let file = format!("{step}.yaml");
    let [w0, w1, w2] = workers;
    w0.run_step(step, |w0| {
        w1.run_step(step, |w1| {
            w2.run_step(step, |w2| {
                let mut pool: [&mut Pipeline; RUNNER_WORKERS] = [w0, w1, w2];
                let mut runner = |spc: &ShadowPriceCalculator,
                                  choosers: &Table,
                                  iteration: usize|
                 -> tm_abm::Result<PassChoices> {
                    let rows: Vec<usize> = (0..choosers.len()).collect();
                    let mut got = Vec::new();
                    for (k, chunk) in rows.chunks(RUNNER_CHUNK).enumerate() {
                        let q = &mut *pool[k % RUNNER_WORKERS];
                        got.push(location_pass(
                            q,
                            &file,
                            step,
                            &choosers.take(chunk),
                            spc,
                            iteration,
                        )?);
                    }
                    Ok(merge_pass(got))
                };
                p.run_step(step, |p| {
                    iterate_location_choice_with(p, &file, step, Some(&mut runner))
                })
            })
        })
    })
}

/// How the tables a chunked step wrote differ from the serial step's:
/// float cells compared, float cells whose bits differ, and the largest
/// relative difference. Everything that is not a float must be identical.
fn differences_from_serial(
    chunked: &Pipeline,
    serial: &Pipeline,
    tables: &[String],
) -> (usize, usize, f64) {
    let (mut cells, mut differing, mut worst) = (0usize, 0usize, 0.0f64);
    for name in tables {
        let (a, b) = (chunked.table(name).unwrap(), serial.table(name).unwrap());
        assert_eq!(
            a.index(),
            b.index(),
            "{name}: rows differ from the serial step"
        );
        assert_eq!(a.column_names(), b.column_names(), "{name}: columns differ");
        for c in a.column_names() {
            let (x, y) = (a.column(c).unwrap(), b.column(c).unwrap());
            assert_eq!(x.dtype(), y.dtype(), "{name}.{c}: dtype differs");
            if !x.dtype().is_float() {
                assert_eq!(x, y, "{name}.{c} differs from the serial step");
                continue;
            }
            let (fx, fy) = (x.to_f64().unwrap(), y.to_f64().unwrap());
            for (u, v) in fx.iter().zip(&fy) {
                cells += 1;
                if u.to_bits() == v.to_bits() || (u.is_nan() && v.is_nan()) {
                    continue;
                }
                differing += 1;
                worst = worst.max((u - v).abs() / u.abs().max(v.abs()));
            }
        }
    }
    (cells, differing, worst)
}

fn step_test(case: &str, step: &str) {
    step_test_mode(case, step, false);
}

/// The step test with location choice passes made in chunks by worker
/// pipelines (see [`run_in_chunks`]), held to the same comparisons with
/// ActivitySim, and then compared with the serial step.
fn chunked_step_test(case: &str, step: &str) {
    step_test_mode(case, step, true);
}

fn step_test_mode(case: &str, step: &str, chunked: bool) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    let out = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(if chunked {
            "shadow_pricing_chunked"
        } else {
            "shadow_pricing"
        })
        .join(case)
        .join(step);
    if out.exists() {
        std::fs::remove_dir_all(&out).expect("clear output folder");
    }
    p.set_output_dir(Some(out.clone()));
    let before = checkpoint_before(&reference, step);
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    let t0 = Instant::now();
    let mode = if chunked { CHUNKED } else { STEP };
    let mut serial_note = String::new();
    if chunked {
        let mut workers: [Pipeline; RUNNER_WORKERS] = std::array::from_fn(|_| {
            let mut q = new_pipeline(case, &skims);
            q.restore_checkpoint(&before, reference.tables_at(&before))
                .expect("restore a worker");
            q
        });
        run_in_chunks(&mut p, &mut workers, step)
            .unwrap_or_else(|e| panic!("{step} in chunks failed: {e}"));
        // The same step in one pass, for what the chunks change.
        let mut serial = new_pipeline(case, &skims);
        serial
            .restore_checkpoint(&before, reference.tables_at(&before))
            .expect("restore");
        serial
            .run_model(step)
            .unwrap_or_else(|e| panic!("{step} failed: {e}"));
        let (cells, differing, worst) =
            differences_from_serial(&p, &serial, &reference.written(step));
        serial_note = format!(
            "; against the serial step: every ID, choice, and integer identical, {differing} of {cells} float cells differ in bits (largest relative difference {worst:.1e})"
        );
        eprintln!("{case} {step} in chunks{serial_note}");
    } else {
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{step} failed: {e}"));
    }
    eprintln!("{case} {step}: {:.2?}", t0.elapsed());

    // 1. The checkpoint tables.
    let totals = compare_checkpoint(&p, &reference, step);
    let r1 = std::panic::catch_unwind(|| {
        if totals.failures > 0 {
            for pr in &totals.problems {
                eprintln!("  {pr}");
            }
        }
        ledger::check(
            ASIM,
            &format!("Model step: {step}"),
            &format!("{case}, {mode}"),
            &totals.comparison(),
            &format!("{}{serial_note}", totals.note()),
        )
    });

    // 2 and 3. Every iteration.
    let report = p
        .shadow_pricing_reports()
        .last()
        .expect("a shadow pricing report")
        .clone();
    eprintln!("{case}: {}", report.summary());
    for (seg, shares) in report.share_failing_by_segment() {
        let pct: Vec<String> = shares.iter().map(|s| format!("{:.0}", 100.0 * s)).collect();
        eprintln!(
            "  {seg}: percent of zones failing by iteration {}",
            pct.join(" ")
        );
    }
    let (tally, own) = compare_iterations(case, step, &report, &out);
    for pr in tally.problems.iter().chain(&own.problems) {
        eprintln!("  {pr}");
    }
    eprintln!(
        "{case} {step} iterations: {} failures; {}; worst float abs {:e} rel {:e}; the engine's files against its own formatter and reader: {} checks, {} failures",
        tally.failures,
        tally.note(),
        tally.max_abs,
        tally.max_rel,
        own.checks,
        own.failures
    );
    let r2 = std::panic::catch_unwind(|| {
        ledger::check(
            ASIM,
            &format!(
                "Shadow pricing iterations{}: {step}",
                if chunked { " (passes in chunks)" } else { "" }
            ),
            &format!("{case}, every iteration"),
            &tally.comparison(
                "iteration count, check_fit counts, modeled sizes, and logged num_fail exact; desired sizes, shadow prices, and max_fail within 1e-8 + 1e-6 x reference; logged max_abs_diff and max_rel_diff equal at the six decimals the log prints; header and zone column of each written file the same text",
            ),
            &format!(
                "{} iterations; {}; not counted here: {} checks of the engine's files against its own formatter and reader",
                report.iterations_run(),
                tally.note(),
                own.checks
            ),
        )
    });
    assert_eq!(
        own.failures, 0,
        "{case} {step}: the engine's trace files do not hold its own text or do not read back"
    );
    assert!(own.checks > 0, "{case} {step}: no trace file was checked");
    if case == "sp_warm_seed0" {
        let saved = report
            .saved_shadow_prices
            .as_ref()
            .expect("the warm-start case loads saved prices");
        assert!(saved.starts_with(fixtures::path(&format!("prototype_mtc/{case}/data_saved"))));
    } else {
        assert!(report.saved_shadow_prices.is_none());
    }
    assert!(r1.is_ok() && r2.is_ok(), "{case} {step}: comparison failed");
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
    school_location_sp_seed0: "sp_seed0", "school_location";
    workplace_location_sp_seed0: "sp_seed0", "workplace_location";
    school_location_sp_seed1: "sp_seed1", "school_location";
    workplace_location_sp_seed1: "sp_seed1", "workplace_location";
    school_location_sp_daysim_seed0: "sp_daysim_seed0", "school_location";
    workplace_location_sp_daysim_seed0: "sp_daysim_seed0", "workplace_location";
    school_location_sp_simulation_seed0: "sp_simulation_seed0", "school_location";
    workplace_location_sp_simulation_seed0: "sp_simulation_seed0", "workplace_location";
    school_location_sp_warm_seed0: "sp_warm_seed0", "school_location";
    workplace_location_sp_warm_seed0: "sp_warm_seed0", "workplace_location";
    school_location_sp_scaled_seed0: "sp_scaled_seed0", "school_location";
    workplace_location_sp_scaled_seed0: "sp_scaled_seed0", "workplace_location";
    school_location_sp_ctramp_converge_seed0: "sp_ctramp_converge_seed0", "school_location";
    workplace_location_sp_ctramp_converge_seed0: "sp_ctramp_converge_seed0", "workplace_location";
    school_location_sp_daysim_converge_seed0: "sp_daysim_converge_seed0", "school_location";
    workplace_location_sp_daysim_converge_seed0: "sp_daysim_converge_seed0", "workplace_location";
    school_location_sp_simulation_threshold_seed0: "sp_simulation_threshold_seed0", "school_location";
    workplace_location_sp_simulation_threshold_seed0: "sp_simulation_threshold_seed0", "workplace_location";
    school_location_sp_eet_seed0: "sp_eet_seed0", "school_location";
    workplace_location_sp_eet_seed0: "sp_eet_seed0", "workplace_location";
    school_location_sp_eet_simulation_seed0: "sp_eet_simulation_seed0", "school_location";
    workplace_location_sp_eet_simulation_seed0: "sp_eet_simulation_seed0", "workplace_location";
    school_location_sp_eet_simulation_seed1: "sp_eet_simulation_seed1", "school_location";
    workplace_location_sp_eet_simulation_seed1: "sp_eet_simulation_seed1", "workplace_location";
}

macro_rules! chunked_step_tests {
    ($($name:ident: $case:literal, $step:literal;)*) => {
        $(
            #[test]
            fn $name() {
                chunked_step_test($case, $step);
            }
        )*
    };
}

// The path the app uses, for a cold start, a warm start, scaled size
// tables, and explicit error terms (each worker resets its own choosers'
// offsets between passes).
chunked_step_tests! {
    chunked_school_location_sp_seed0: "sp_seed0", "school_location";
    chunked_workplace_location_sp_seed0: "sp_seed0", "workplace_location";
    chunked_school_location_sp_warm_seed0: "sp_warm_seed0", "school_location";
    chunked_workplace_location_sp_warm_seed0: "sp_warm_seed0", "workplace_location";
    chunked_school_location_sp_scaled_seed0: "sp_scaled_seed0", "school_location";
    chunked_workplace_location_sp_scaled_seed0: "sp_scaled_seed0", "workplace_location";
    chunked_school_location_sp_ctramp_converge_seed0: "sp_ctramp_converge_seed0", "school_location";
    chunked_workplace_location_sp_ctramp_converge_seed0: "sp_ctramp_converge_seed0", "workplace_location";
    chunked_school_location_sp_eet_seed0: "sp_eet_seed0", "school_location";
    chunked_workplace_location_sp_eet_seed0: "sp_eet_seed0", "workplace_location";
}

/// The convergence the new cases were built for is on record: a fit test
/// that passes for `ctramp` and for `daysim` after more than one iteration
/// and before the last, and a simulation run with zones under
/// `TARGET_THRESHOLD`. (The flags themselves are compared with ActivitySim's
/// log in the step tests; this guards the fixtures against being rebuilt
/// into cases that no longer exercise those lines.)
#[test]
fn converging_cases_converge() {
    for (case, sel, iterations) in [
        ("sp_ctramp_converge_seed0", "school", 2),
        ("sp_ctramp_converge_seed0", "workplace", 4),
        ("sp_daysim_converge_seed0", "school", 6),
        ("sp_daysim_converge_seed0", "workplace", 7),
        ("sp_simulation_threshold_seed0", "school", 1),
    ] {
        let fits = logged_fits(case, sel);
        assert_eq!(fits.len(), iterations, "{case} {sel}: iterations");
        assert!(
            fits.last().unwrap().converged && fits[..iterations - 1].iter().all(|f| !f.converged),
            "{case} {sel}: expected the fit test to pass on iteration {iterations} only"
        );
    }
    let fits = logged_fits("sp_simulation_threshold_seed0", "workplace");
    assert!(fits.len() > 1, "the threshold case iterates on workplace");
}

/// The size tables `initialize_households` writes: raw in `sp_seed0`, and
/// scaled to the choosers (`SCALE_SIZE_TABLE`) in the others. Two of them
/// meet the scaling's guards (`abm/tables/shadow_pricing.py:1469-1491`):
/// `size_guard_seed0` has university size terms that total less than 1, so
/// the scale is the chooser count over 1; `no_students_seed0` has no
/// choosers in any school segment, so the scale would be 0 and the raw
/// sizes are kept.
#[test]
fn size_tables_scaled_and_unscaled() {
    for case in [
        "sp_seed0",
        "sp_daysim_seed0",
        "sp_scaled_seed0",
        "size_guard_seed0",
        "no_students_seed0",
    ] {
        let reference = ReferenceCheckpoints::read(case);
        let skims = skim_source();
        let mut p = new_pipeline(case, &skims);
        let step = "initialize_households";
        let before = checkpoint_before(&reference, step);
        p.restore_checkpoint(&before, reference.tables_at(&before))
            .expect("restore");
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{step} failed: {e}"));
        let totals = compare_checkpoint(&p, &reference, step);
        record(step, case, "step test, shadow pricing on", &totals);
    }
}

/// Python's float `repr`, which the trace and saved price files use, on
/// every float in the reference cases' desired size and shadow price files:
/// each text, read as the float it stands for, must print back as the same
/// text.
#[test]
fn python_float_repr_matches_reference_files() {
    let mut texts: Vec<String> = Vec::new();
    for case in SP_CASES {
        let dir = fixtures::path(&format!("prototype_mtc/{case}/output/trace"));
        for e in std::fs::read_dir(dir).expect("trace folder") {
            let path = e.expect("entry").path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if !(name.starts_with("shadow_price_") && name.ends_with(".csv"))
                || name.contains("modeled_size")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("csv");
            for line in text.lines().skip(1) {
                for field in line.split(',').skip(1) {
                    texts.push(field.to_string());
                }
            }
        }
    }
    let mut failures = 0;
    let mut first = None;
    for (i, s) in texts.iter().enumerate() {
        let x: f64 = s.parse().expect("a float");
        let back = python_float_repr(x);
        if &back != s {
            failures += 1;
            if first.is_none() {
                first = Some((i, back, s.clone()));
            }
        }
    }
    eprintln!("{} float texts, {failures} differ", texts.len());
    let cmp = Comparison {
        criterion: "exact text".to_string(),
        count: texts.len(),
        failures,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: first,
    };
    ledger::check(
        ASIM,
        "Shadow price files: Python float repr",
        "desired size and shadow price trace files of the five shadow-pricing cases",
        &cmp,
        "the writer prints each value as Python's repr, so saved prices read back as ActivitySim's do",
    );
}

/// A pipeline for `sp_seed0` with one more config folder on top, holding
/// `shadow_pricing.yaml` with `extra` added (inherited otherwise), and
/// optional extra data folders, restored to just before `school_location`.
fn pipeline_with_shadow_settings(name: &str, extra: &str, data: &[PathBuf]) -> Pipeline {
    pipeline_with_overrides(
        name,
        &[(
            "shadow_pricing.yaml",
            &format!("inherit_settings: True\n{extra}\n"),
        )],
        data,
    )
}

/// A pipeline for `sp_seed0` with one more config folder on top holding
/// `files` (name and text), and optional extra data folders, restored to
/// just before `school_location`.
fn pipeline_with_overrides(name: &str, files: &[(&str, &str)], data: &[PathBuf]) -> Pipeline {
    let case = "sp_seed0";
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("shadow_pricing_settings")
        .join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in files {
        std::fs::write(dir.join(file), text).unwrap();
    }
    let pack = Pack::open(pack_root()).expect("pack");
    let case_override = fixtures::path(&format!("prototype_mtc/{case}/configs_override"));
    let config = pack
        .config_with_overrides(&[dir, case_override])
        .expect("config");
    let mut dirs = vec![data_dir()];
    dirs.extend(data.iter().cloned());
    let mut p = Pipeline::new(config, &dirs).expect("pipeline");
    p.load_skims(&skim_source()).expect("skims");
    let reference = ReferenceCheckpoints::read(case);
    let before = checkpoint_before(&reference, "school_location");
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    p
}

fn expect_refusal(p: &mut Pipeline, words: &[&str]) {
    match p.run_model("school_location") {
        Ok(()) => panic!("expected school_location to refuse the settings"),
        Err(e) => {
            let msg = e.to_string();
            for w in words {
                assert!(msg.contains(w), "error does not name {w}: {msg}");
            }
            eprintln!("refused: {msg}");
        }
    }
}

/// Options that are not ported are refused with an error that names them.
#[test]
fn unported_options_are_refused() {
    let mut p =
        pipeline_with_shadow_settings("write_choices", "WRITE_ITERATION_CHOICES: True", &[]);
    expect_refusal(&mut p, &["WRITE_ITERATION_CHOICES"]);

    let mut p = pipeline_with_shadow_settings("bad_method", "SHADOW_PRICE_METHOD: CTRAMP", &[]);
    expect_refusal(&mut p, &["SHADOW_PRICE_METHOD", "CTRAMP"]);

    let mut p = pipeline_with_shadow_settings("unknown_key", "SHADOW_PRICE_METHODS: ctramp", &[]);
    expect_refusal(&mut p, &["SHADOW_PRICE_METHODS"]);

    let mut p = pipeline_with_shadow_settings("zero_iterations", "MAX_ITERATIONS: 0", &[]);
    expect_refusal(&mut p, &["iteration count 0"]);

    let mut p = pipeline_with_shadow_settings("no_targets", "SHADOW_PRICE_METHOD: simulation", &[]);
    expect_refusal(&mut p, &["school_segmentation_targets"]);

    // A saved price file that leaves out a zone.
    let data = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("shadow_pricing_saved_prices")
        .join("short");
    if data.exists() {
        std::fs::remove_dir_all(&data).unwrap();
    }
    std::fs::create_dir_all(&data).unwrap();
    let mut csv = String::from("zone_id,university,gradeschool,highschool\n");
    for z in 1..=24 {
        csv.push_str(&format!("{z},1.0,1.0,1.0\n"));
    }
    std::fs::write(data.join("school_shadow_prices.csv"), csv).unwrap();
    let mut p = pipeline_with_shadow_settings("short_saved_prices", "", &[data]);
    expect_refusal(&mut p, &["saved shadow prices", "school_shadow_prices.csv"]);

    // A simulation target with a missing value in one zone.
    let targets = "SHADOW_PRICE_METHOD: simulation\nschool_segmentation_targets:\n  university: COLLFTE\n  highschool: HSENROLL\n  gradeschool: AGE0519\n";
    let mut p = pipeline_with_shadow_settings("nan_target", targets, &[]);
    let mut land_use = p.dataframe("land_use").expect("land use");
    let mut enrollment = land_use
        .column("HSENROLL")
        .expect("HSENROLL")
        .to_f64()
        .expect("a number column");
    enrollment[3] = f64::NAN;
    land_use
        .set("HSENROLL", Column::F64(enrollment))
        .expect("set");
    p.add_table(land_use).expect("replace land use");
    expect_refusal(&mut p, &["HSENROLL", "highschool", "missing value"]);

    // The same settings with every target present run.
    let mut p = pipeline_with_shadow_settings("targets_present", targets, &[]);
    p.run_model("school_location")
        .expect("the simulation method runs when every zone has a target");
}

/// Same seed, same answer with shadow pricing: two runs of each location
/// step of the simulation case (which draws extra random numbers to pick
/// choosers to re-run) give the same persons and the same prices at every
/// iteration, bit for bit.
#[test]
fn simulation_method_repeats_exactly() {
    let case = "sp_simulation_seed0";
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    for step in ["school_location", "workplace_location"] {
        let run = || {
            let mut p = new_pipeline(case, &skims);
            let before = checkpoint_before(&reference, step);
            p.restore_checkpoint(&before, reference.tables_at(&before))
                .expect("restore");
            p.run_model(step).expect("step");
            let persons = p.table("persons").expect("persons").clone();
            let report = p.shadow_pricing_reports()[0].clone();
            (persons, report)
        };
        let (a, ra) = run();
        let (b, rb) = run();
        assert_eq!(a.index(), b.index());
        for c in a.column_names() {
            let (x, y) = (a.column(c).unwrap(), b.column(c).unwrap());
            match (x.to_f64(), y.to_f64()) {
                (Some(x), Some(y)) if x.len() == y.len() => assert!(
                    x.iter().zip(&y).all(|(p, q)| p.to_bits() == q.to_bits()),
                    "{step}: persons.{c} differs between two runs"
                ),
                _ => assert_eq!(x, y, "{step}: persons.{c} differs between two runs"),
            }
        }
        assert_eq!(ra.iterations_run(), rb.iterations_run());
        for (i, j) in ra.iterations.iter().zip(&rb.iterations) {
            assert_eq!(i.modeled_size.column_names(), j.modeled_size.column_names());
            for c in i.modeled_size.column_names() {
                assert_eq!(
                    i.modeled_size.column(c).unwrap(),
                    j.modeled_size.column(c).unwrap()
                );
                let (x, y) = (
                    i.shadow_prices
                        .as_ref()
                        .unwrap()
                        .column(c)
                        .unwrap()
                        .to_f64()
                        .unwrap(),
                    j.shadow_prices
                        .as_ref()
                        .unwrap()
                        .column(c)
                        .unwrap()
                        .to_f64()
                        .unwrap(),
                );
                assert!(x.iter().zip(&y).all(|(p, q)| p.to_bits() == q.to_bits()));
            }
            assert_eq!(i.resampled, j.resampled);
            let (fi, fj) = (i.fit.as_ref().unwrap(), j.fit.as_ref().unwrap());
            assert_eq!(
                (fi.total_fails, fi.converged, fi.max_fail.to_bits()),
                (fj.total_fails, fj.converged, fj.max_fail.to_bits())
            );
        }
        eprintln!(
            "{step}: two runs identical over {} iterations",
            ra.iterations_run()
        );
    }
}

/// With shadow pricing off the report says so.
#[test]
fn report_when_shadow_pricing_is_off() {
    let case = "seed0_all";
    let reference = ReferenceCheckpoints::read(case);
    let mut p = new_pipeline(case, &skim_source());
    let before = checkpoint_before(&reference, "school_location");
    p.restore_checkpoint(&before, reference.tables_at(&before))
        .expect("restore");
    p.run_model("school_location").expect("school_location");
    let r = &p.shadow_pricing_reports()[0];
    assert!(!r.use_shadow_pricing);
    assert_eq!(r.off, Some(ShadowPricingOff::Setting));
    assert_eq!(r.iterations_run(), 1);
    assert!(r.last_fit().is_none());
    assert_eq!(
        r.summary(),
        "school shadow pricing is off (use_shadow_pricing is false in the settings); location choice ran once"
    );
}

/// A run that samples households turns `ctramp` shadow pricing off, as
/// ActivitySim does, and the report says that it was asked for and why it
/// did not run.
#[test]
fn report_when_a_sampled_run_turns_shadow_pricing_off() {
    let mut p = pipeline_with_overrides(
        "sampled_run",
        &[(
            "settings.yaml",
            "inherit_settings: True\nhouseholds_sample_size: 100\n",
        )],
        &[],
    );
    p.run_model("school_location").expect("school_location");
    let r = &p.shadow_pricing_reports()[0];
    assert!(!r.use_shadow_pricing);
    assert_eq!(
        r.off,
        Some(ShadowPricingOff::SampledRun(ShadowPriceMethod::Ctramp))
    );
    assert_eq!(r.iterations_run(), 1);
    assert_eq!(
        r.summary(),
        "school shadow pricing was asked for and did not run: the ctramp method needs a run of every household (households_sample_size 0), and this run samples them; location choice ran once"
    );
}

/// The sentence for a run that did iterate states the count the fit test
/// allows: the whole part of `max_fail` for `ctramp` (7.5 gives 7), and
/// `max_fail` rounded up for `simulation` (2.5 gives 3).
#[test]
fn summary_states_the_count_allowed() {
    for (case, step, expected) in [
        (
            "sp_seed0",
            "school_location",
            "school shadow pricing (ctramp) ran 10 of 10 iterations and did not converge; after the last, 29 of 75 zone and segment pairs (38.7 percent) were outside tolerance, and the fit test allows up to 7",
        ),
        (
            "sp_simulation_seed0",
            "workplace_location",
            "workplace shadow pricing (simulation) ran 4 of 10 iterations and converged; after the last, 3 of 25 zones (12.0 percent) were outside tolerance, and the fit test allows up to 3",
        ),
    ] {
        let reference = ReferenceCheckpoints::read(case);
        let mut p = new_pipeline(case, &skim_source());
        let before = checkpoint_before(&reference, step);
        p.restore_checkpoint(&before, reference.tables_at(&before))
            .expect("restore");
        p.run_model(step).expect("step");
        let r = &p.shadow_pricing_reports()[0];
        assert_eq!(r.off, None);
        assert_eq!(r.summary(), expected);
        let fit = r.last_fit().unwrap();
        assert_eq!(
            fit.converged,
            fit.total_fails <= fit.fails_allowed,
            "{case}: fails_allowed is the count the fit test passes with"
        );
    }
}

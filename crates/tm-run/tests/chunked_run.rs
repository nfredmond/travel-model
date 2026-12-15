//! The batched demand run gives the same choices as one engine running
//! every household, the same tables as ActivitySim, and the same bits at
//! any thread count.
//!
//! `tm_run::demand::run_demand_with` splits the work two ways:
//!
//! - school and workplace location choice: each shadow pricing pass is split
//!   into batches of choosers run on worker engines, while one engine keeps
//!   the shadow prices and the fit test;
//! - the remaining 24 steps and the trip matrices: batches of households,
//!   each run on its own engine restored from the tables after location
//!   choice.
//!
//! ActivitySim's example (5,000 households) runs both ways, with small
//! batches (400 choosers; 1,666 households, which leaves two households
//! over, so the rule that joins a short last batch to the one before it is
//! exercised: those two households are one-person households that cannot
//! make a joint tour, and a batch of them alone stops the engine). Two
//! cases: seed 0 with shadow pricing off, and seed 0 with the pack's shadow
//! pricing on (`ctramp`, up to 10 passes per location step).
//!
//! Three comparisons per case, the first two written to the parity ledger:
//!
//! 1. **Against ActivitySim's own final tables** (the fixture's
//!    `final_*.csv`): every ID, every row count, and every value of
//!    households, persons, tours, trips, and joint tour participants;
//!    integers, booleans, and text exact, floats within the plan's
//!    1e-8 + 1e-6 x reference.
//! 2. **Against the engine's single pass**: the same tables, floats within
//!    1e-12 relative. Floats are not always bit-identical: interaction
//!    models pad each chooser's sampled alternatives to the widest sample in
//!    the batch (`core/interaction_sample_simulate.py:289`), and NumPy's
//!    pairwise row sum groups terms by the padded width, so a logsum can
//!    differ in its last bit when a batch's widest sample differs from the
//!    whole population's. The test counts those cells. Every trip matrix
//!    cell must agree to 1e-9 relative, and shadow pricing must run the same
//!    passes to the same fit.
//! 3. **One thread against many**: bit for bit, matrices included. Batch
//!    boundaries come from household and person order, never from the
//!    thread count.
//!
//! **Persons numbered like households.** One pair of rows in the donor's
//! stop frequency preprocessor counts tours by household and looks the
//! count up by person ID, so a person whose ID is also a household's ID
//! reads that household. In the example nearly every such person reads
//! their own household, so batches hide nothing there. Two more tests
//! renumber the example the way a synthetic population might be numbered:
//!
//! - households 1 to N and persons 1 to M: 5,000 persons read another
//!   household, most of them in another batch. The run must see this and
//!   run one batch, and its choices must equal the single pass's. Without
//!   that check, batches change stop frequency choices (this is the test
//!   that fails if the check is removed).
//! - households 1 to N and persons N+1 to N+M: nobody reads any household,
//!   three batches run, and the choices equal the single pass's.
//!
//! Uses the prototype_mtc fixtures.

use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicUsize, Ordering};
use tm_abm::los::{InMemorySkims, SkimSource};
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_core::table::{Column, Table};
use tm_parity::{Comparison, fixtures, parquet};
use tm_run::demand::{DemandRun, Parallel, concat_tables, run_demand_with, sorted_by_index};

const ASIM: &str = "ActivitySim 1.6.0";
/// The engine's single pass is itself proven against ActivitySim 1.6.0 (the
/// "Model chain from raw inputs" rows of the ledger).
const SINGLE_PASS: &str = "tm-abm single pass";
const PIECE: &str = "Batched demand run (tm-run)";
const TABLES: [&str; 5] = [
    "households",
    "persons",
    "tours",
    "trips",
    "joint_tour_participants",
];
/// Households and choosers per batch in these tests.
const HOUSEHOLDS: usize = 1_666;
const CHOOSERS: usize = 400;

fn skims() -> InMemorySkims {
    let frame = parquet::read("prototype_mtc/inputs/skims.parquet");
    let matrices = frame
        .names
        .iter()
        .filter(|n| *n != "origin_index" && *n != "destination_index")
        .map(|n| match frame.column(n) {
            Column::F64(v) => (n.clone(), v.clone()),
            other => panic!("skim {n} is {}", other.dtype()),
        })
        .collect();
    InMemorySkims {
        shape: (25, 25),
        zone_ids: None,
        matrices,
    }
}

fn pack_dir() -> PathBuf {
    fixtures::workspace_root().join("packs").join("mtc-tm1")
}

fn override_dir(case: &str) -> PathBuf {
    fixtures::path(&format!("prototype_mtc/{case}/configs_override"))
}

/// The config folders a case searches before the pack's configs: its
/// override folder and, for the work-from-home cases, the pack's option, as
/// the reference ran (`-c configs_override -c configs_option -c configs`).
/// The vehicles case searches the folders `travel-model run --vehicles`
/// does: the vehicles option with work from home, combined folder first
/// (`tm_run::options::pack_options`).
fn config_dirs(case: &str) -> Vec<PathBuf> {
    let mut v = vec![override_dir(case)];
    if case.starts_with("wfh") {
        v.push(pack_dir().join("options").join("work_from_home"));
    }
    if case.starts_with("veh_wfh") {
        v.extend(
            Pack::open(pack_dir())
                .unwrap()
                .option_dirs(&["vehicles", "work_from_home"])
                .unwrap(),
        );
    }
    if case.starts_with("se_regional") {
        v.extend(
            Pack::open(pack_dir())
                .unwrap()
                .option_dirs(&["school_escorting", "work_from_home"])
                .unwrap(),
        );
    }
    v
}

/// The tables a case compares with the single pass: the five of
/// [`TABLES`], and the vehicles table when the case has one (ActivitySim's
/// run wrote no final vehicles table, so that one is compared with the
/// single pass and across thread counts only).
fn single_pass_tables(case: &str) -> Vec<&'static str> {
    let mut v = TABLES.to_vec();
    if case.starts_with("veh") {
        v.push("vehicles");
    }
    if case.starts_with("se_regional") {
        v.push("escort_bundles");
    }
    v
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tm-run-batched-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// One engine, every step, and the trip matrices.
fn single_pass(case: &str, data: &[PathBuf], sk: &InMemorySkims) -> Pipeline {
    let config = Pack::open(pack_dir())
        .unwrap()
        .config_with_overrides(&config_dirs(case))
        .unwrap();
    let models = config.settings().models().unwrap().unwrap();
    let mut p = Pipeline::new(config, data).unwrap();
    p.set_no_destination_for_empty_segments(true);
    p.load_skims(sk).unwrap();
    for m in models.iter().take_while(|m| *m != "write_data_dictionary") {
        p.run_model(m).unwrap_or_else(|e| panic!("{m}: {e}"));
    }
    p.run_step(
        "write_trip_matrices",
        tm_abm::steps::trip_matrices::write_trip_matrices,
    )
    .unwrap();
    p
}

/// The main engine and all its worker engines must share one load.
struct CountedSkims<'a>(&'a InMemorySkims, AtomicUsize);

impl SkimSource for CountedSkims<'_> {
    fn shape(&self) -> (usize, usize) {
        self.0.shape()
    }
    fn zone_ids(&self) -> Option<Vec<i64>> {
        self.0.zone_ids()
    }
    fn matrix_names(&self) -> Vec<String> {
        self.0.matrix_names()
    }
    fn read_matrix(&self, name: &str) -> tm_abm::Result<Vec<f64>> {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.read_matrix(name)
    }
}

fn batched(
    case: &str,
    data: &[PathBuf],
    sk: &InMemorySkims,
    prices: &Path,
    threads: usize,
) -> DemandRun {
    let mut times = Vec::new();
    let par = Parallel {
        threads,
        households_per_chunk: HOUSEHOLDS,
        choosers_per_chunk: CHOOSERS,
    };
    let checked = CountedSkims(sk, AtomicUsize::new(0));
    let result = run_demand_with(
        &checked,
        &pack_dir(),
        &config_dirs(case),
        data,
        1,
        prices,
        true,
        par,
        None,
        &tm_run::CancelFlag::new(),
        &mut |_, _, _| {},
        &mut times,
    )
    .unwrap_or_else(|e| panic!("{case}: the batched run failed: {e}"));
    assert_eq!(
        checked.1.load(Ordering::Relaxed),
        sk.matrices.len(),
        "one load per skim for {case}"
    );
    result
}

fn bits(t: &Table) -> Vec<Vec<String>> {
    (0..t.len())
        .map(|r| {
            let mut v = vec![t.index()[r].to_string()];
            for c in t.column_names() {
                let col = t.column(c).unwrap();
                v.push(match col {
                    Column::F64(x) => format!("{:x}", x[r].to_bits()),
                    Column::F32(x) => format!("{:x}", x[r].to_bits()),
                    _ => tm_run::tables::cell(col, r),
                });
            }
            v
        })
        .collect()
}

/// A tally of one comparison, for the ledger.
#[derive(Default)]
struct Tally {
    compared: usize,
    failures: usize,
    max_abs: f64,
    max_rel: f64,
    first: Option<(usize, String, String)>,
    /// Float cells that differ within the tolerance.
    last_bit: usize,
    rows: usize,
}

impl Tally {
    fn fail(&mut self, what: String, got: String, want: String) {
        if self.first.is_none() {
            self.first = Some((self.compared, format!("{what}: {got}"), want));
        }
        self.failures += 1;
    }

    fn comparison(&self, criterion: &str) -> Comparison {
        Comparison {
            criterion: criterion.to_string(),
            count: self.compared,
            failures: self.failures,
            max_abs_err: self.max_abs,
            max_rel_err: self.max_rel,
            first_failure: self.first.clone(),
        }
    }
}

/// The batched tables against the single pass's: IDs, columns, and
/// non-float cells exact; floats within 1e-12 relative.
fn against_single_pass(case: &str, single: &Pipeline, tables: &[Table]) -> Tally {
    let mut t = Tally::default();
    for name in single_pass_tables(case) {
        let source = single.table(name).unwrap();
        let a = if name == "escort_bundles" {
            sorted_by_index(&tm_run::school_escorting::results_table(source).unwrap())
        } else {
            sorted_by_index(&concat_tables(&[source]).unwrap())
        };
        let b = tables
            .iter()
            .find(|x| x.name() == name)
            .unwrap_or_else(|| panic!("{case}: the batched run has no {name} table"));
        t.compared += 2;
        if a.column_names() != b.column_names() {
            t.fail(
                format!("{name} columns"),
                format!("{:?}", b.column_names()),
                format!("{:?}", a.column_names()),
            );
            continue;
        }
        if a.index() != b.index() {
            t.fail(
                format!("{name} IDs"),
                format!("{} rows", b.len()),
                format!("{} rows", a.len()),
            );
            continue;
        }
        let before = t.last_bit;
        for c in a.column_names() {
            let (x, y) = (a.column(c).unwrap(), b.column(c).unwrap());
            if x.dtype().is_float() {
                let (fx, fy) = (x.to_f64().unwrap(), y.to_f64().unwrap());
                for (r, (u, v)) in fx.iter().zip(&fy).enumerate() {
                    t.compared += 1;
                    if u.to_bits() == v.to_bits() || (u.is_nan() && v.is_nan()) {
                        continue;
                    }
                    let abs = (u - v).abs();
                    let rel = abs / u.abs().max(v.abs());
                    if abs.is_finite() {
                        t.max_abs = t.max_abs.max(abs);
                        t.max_rel = t.max_rel.max(rel);
                    }
                    if abs <= 1e-12 * u.abs().max(v.abs()) {
                        t.last_bit += 1;
                    } else {
                        t.fail(
                            format!("{name}.{c} at {}", a.index()[r]),
                            v.to_string(),
                            u.to_string(),
                        );
                    }
                }
            } else {
                for r in 0..a.len() {
                    t.compared += 1;
                    let (u, v) = (tm_run::tables::cell(x, r), tm_run::tables::cell(y, r));
                    if u != v {
                        t.fail(format!("{name}.{c} at {}", a.index()[r]), v, u);
                    }
                }
            }
        }
        t.rows += a.len();
        eprintln!(
            "{case} {name}: {} rows against the single pass; {} float cells differ in the last bits (within 1e-12 relative)",
            a.len(),
            t.last_bit - before
        );
    }
    t
}

/// One reference cell against ours: the same text, the same boolean, the
/// same missing value, or numbers within 1e-8 + 1e-6 x reference. Returns the absolute and
/// relative difference when both are numbers.
fn same_cell(ours: &str, reference: &str) -> (bool, Option<(f64, f64)>) {
    if ours == reference {
        return (true, None);
    }
    // The reference files write booleans in lower case.
    if (ours == "True" && reference == "true") || (ours == "False" && reference == "false") {
        return (true, None);
    }
    let missing = |s: &str| s.is_empty() || s.eq_ignore_ascii_case("nan");
    if missing(ours) || missing(reference) {
        return (missing(ours) && missing(reference), None);
    }
    match (ours.parse::<f64>(), reference.parse::<f64>()) {
        (Ok(a), Ok(b)) => {
            let abs = (a - b).abs();
            let rel = if b != 0.0 { abs / b.abs() } else { 0.0 };
            (abs <= 1e-8 + 1e-6 * b.abs(), Some((abs, rel)))
        }
        _ => (false, None),
    }
}

/// The batched tables against ActivitySim's own final tables.
fn against_activitysim(case: &str, tables: &[Table]) -> Tally {
    let mut t = Tally::default();
    for name in TABLES {
        let path = fixtures::path(&format!("prototype_mtc/{case}/output/final_{name}.csv"));
        let mut rd =
            csv::Reader::from_path(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let header: Vec<String> = rd.headers().unwrap().iter().map(str::to_string).collect();
        let ours = tables.iter().find(|x| x.name() == name).unwrap();
        let id_col = header
            .iter()
            .position(|h| h == ours.index_name())
            .unwrap_or_else(|| panic!("{name}: the reference has no {} column", ours.index_name()));
        let mut rows: Vec<(i64, Vec<String>)> = rd
            .records()
            .map(|r| {
                let r = r.unwrap();
                (
                    r[id_col].parse().unwrap(),
                    r.iter().map(str::to_string).collect(),
                )
            })
            .collect();
        rows.sort_by_key(|r| r.0);
        t.compared += 1;
        let ref_ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
        if ref_ids != ours.index() {
            t.fail(
                format!("{name} IDs"),
                format!("{} rows", ours.len()),
                format!("{} rows", rows.len()),
            );
            continue;
        }
        for (k, h) in header.iter().enumerate() {
            if k == id_col {
                continue;
            }
            let Ok(col) = ours.column(h) else {
                t.compared += 1;
                t.fail(
                    format!("{name}.{h}"),
                    "no such column".into(),
                    "a column".into(),
                );
                continue;
            };
            for (r, (id, cells)) in rows.iter().enumerate() {
                t.compared += 1;
                let mine = tm_run::tables::cell(col, r);
                let (mut ok, diff) = same_cell(&mine, &cells[k]);
                // CSV loses type information. Never accept a nearby but
                // different integer ID or choice as a floating-point match.
                if !col.dtype().is_float() || h.ends_with("_id") {
                    if let (Ok(a), Ok(b)) = (mine.parse::<i64>(), cells[k].parse::<i64>()) {
                        ok = a == b;
                    } else if diff.is_some() {
                        ok = diff.is_some_and(|(abs, _)| abs == 0.0);
                    }
                }
                if let Some((abs, rel)) = diff
                    && abs.is_finite()
                {
                    t.max_abs = t.max_abs.max(abs);
                    t.max_rel = t.max_rel.max(rel);
                }
                if !ok {
                    t.fail(format!("{name}.{h} at {id}"), mine, cells[k].clone());
                }
            }
        }
        t.rows += rows.len();
    }
    t
}

fn case_label(case: &str) -> String {
    format!("{case}, {HOUSEHOLDS}-household batches and {CHOOSERS}-chooser batches")
}

/// Runs the three comparisons for a case and returns the batched run and
/// the single pass's work-from-home report, if the case has the step.
fn compare(
    case: &str,
) -> (
    DemandRun,
    Option<tm_run::work_from_home::WorkFromHomeRecord>,
) {
    let data = vec![fixtures::path("prototype_mtc/inputs")];
    let sk = skims();
    let prices = scratch(case);
    let single = single_pass(case, &data, &sk);
    let many = batched(case, &data, &sk, &prices, 0);
    // The batches are real: three of them, the short last one joined to the
    // one before it, and nobody reading a household in another batch.
    assert_eq!(many.batching.batches, 3, "{case}: {:?}", many.batching);
    assert_eq!(
        (many.batching.smallest, many.batching.largest),
        (1_666, 1_668),
        "{case}: the two households left over join the last batch"
    );
    assert_eq!(many.batching.persons_reading_another_batch, 0);
    let tables = many.tables.as_ref().unwrap();

    // 1. Against ActivitySim's own final tables.
    let asim = against_activitysim(case, tables);
    eprintln!(
        "{case}: {} rows and {} values against ActivitySim's final tables; {} outside the criterion",
        asim.rows, asim.compared, asim.failures
    );
    tm_parity::ledger::check(
        ASIM,
        PIECE,
        &case_label(case),
        &asim.comparison(
            "IDs, row counts, integers, booleans, and text of the final households, persons, tours, trips, and joint tour participants exact; floats within 1e-8 + 1e-6 x reference",
        ),
        if case.starts_with("se_regional") {
            "Every example household, with school escorting and work from home. ActivitySim and Rust both count an empty passenger list as zero. Compared with ActivitySim's final tables."
        } else {
            "Every household of the example, with location choice split into batches of choosers and the later steps run on household batches. Compared with ActivitySim's final tables."
        },
    );

    // 2. Against the engine's single pass.
    let s = against_single_pass(case, &single, tables);
    let mut cells = 0usize;
    let mut worst: f64 = 0.0;
    let mut matrix_failures = 0usize;
    let single_matrices = single.trip_matrices().unwrap();
    assert_eq!(
        single_matrices.files.len(),
        many.matrices.as_ref().unwrap().files.len()
    );
    for (fa, fb) in single_matrices
        .files
        .iter()
        .zip(&many.matrices.as_ref().expect("matrices").files)
    {
        assert_eq!(fa.zones, fb.zones);
        assert_eq!(fa.file_name, fb.file_name);
        assert_eq!(fa.matrices.len(), fb.matrices.len());
        for ((na, ma), (nb, mb)) in fa.matrices.iter().zip(&fb.matrices) {
            assert_eq!(na, nb);
            assert_eq!(ma.len(), mb.len());
            for (x, y) in ma.iter().zip(mb) {
                if !x.is_finite() || !y.is_finite() || (x - y).abs() > 1e-9 * x.abs() {
                    matrix_failures += 1;
                }
                worst = worst.max((x - y).abs());
                cells += 1;
            }
        }
    }
    let mut both = s.comparison(
        "IDs, columns, integers, booleans, and text exact; floats within 1e-12 relative; trip matrix cells within 1e-9 relative",
    );
    both.count += cells;
    both.failures += matrix_failures;
    tm_parity::ledger::check(
        SINGLE_PASS,
        PIECE,
        &case_label(case),
        &both,
        &format!(
            "Against one engine running every household (itself proven against ActivitySim 1.6.0). {} float cells differ in the last bits, within 1e-12 relative: a logsum's terms are added in an order that depends on the widest sample in the batch. Worst trip matrix difference {worst:e}.",
            s.last_bit
        ),
    );
    // Shadow pricing ran the same passes to the same result of the pack's
    // own test.
    let serial = single.shadow_pricing_reports();
    assert_eq!(many.shadow_pricing.len(), serial.len());
    for (a, b) in many.shadow_pricing.iter().zip(serial) {
        assert_eq!(a.passes, b.iterations_run(), "{case} {}: passes", a.step);
        let shares: Vec<f64> = b
            .iterations
            .iter()
            .filter_map(|i| i.fit.as_ref().map(|f| f.share_failing()))
            .collect();
        assert_eq!(a.method_test_share_outside, shares, "{case} {}", a.step);
        assert_eq!(a.fit.len(), a.passes, "{case} {}: a fit per pass", a.step);
    }
    eprintln!(
        "{case}: {} table rows and {cells} matrix cells against the single pass (worst matrix difference {worst:e}); shadow pricing: {}",
        s.rows,
        many.shadow_pricing
            .iter()
            .map(|x| x.text.clone())
            .collect::<Vec<_>>()
            .join(" | ")
    );

    // 3. The thread count changes nothing.
    let one = batched(case, &data, &sk, &prices, 1);
    assert_eq!(
        one.matrices, many.matrices,
        "{case}: matrices differ between 1 thread and all threads"
    );
    assert_eq!(one.tables.as_ref().unwrap().len(), tables.len());
    for (a, b) in one.tables.as_ref().unwrap().iter().zip(tables) {
        assert_eq!(a.name(), b.name());
        assert_eq!(a.column_names(), b.column_names());
        assert_eq!(
            bits(a),
            bits(b),
            "{case}: {} differs between 1 thread and all threads",
            a.name()
        );
    }
    assert_eq!(
        one.work_from_home, many.work_from_home,
        "{case}: the work-from-home step differs between 1 thread and all threads"
    );
    std::fs::remove_dir_all(&prices).ok();
    let wfh = single
        .work_from_home_reports()
        .last()
        .map(tm_run::work_from_home::WorkFromHomeRecord::from_report);
    (many, wfh)
}

#[test]
fn batched_run_without_shadow_pricing() {
    compare("seed0_all");
}

#[test]
fn batched_run_with_shadow_pricing() {
    compare("sp_seed0");
}

/// Explicit error terms (`use_explicit_error_terms: true`, `sample_method`
/// unset, so location sampling is Poisson) with the simulation method of
/// shadow pricing, as `travel-model run --explicit-error-terms` sets them
/// (decision 144). Each person's error terms come from their own random
/// streams, so batches must make the same choices as one engine and as
/// ActivitySim, and the thread count must change nothing.
#[test]
fn batched_run_with_explicit_error_terms() {
    let (many, _) = compare("sp_eet_simulation_seed0");
    // The case is the explicit error terms case, and its location steps
    // ran shadow pricing passes.
    let config = Pack::open(pack_dir())
        .unwrap()
        .config_with_overrides(&config_dirs("sp_eet_simulation_seed0"))
        .unwrap();
    assert_eq!(
        config
            .settings()
            .get("use_explicit_error_terms")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(config.settings().get("sample_method").is_none());
    assert!(!many.shadow_pricing.is_empty());
}

/// The vehicles option with work from home, as `travel-model run
/// --vehicles` runs it (decision 153). Vehicle type choice runs inside the
/// household batches, and tour and trip mode choice read
/// `vehicles.groupby('vehicle_type')['auto_operating_cost'].mean()` over the
/// batch's vehicles, which can differ from the whole population's mean in
/// its last binary digit. The batched run must still match ActivitySim's
/// final tables and make the single pass's choices, with the vehicles table
/// the same, and give the same bits at one thread and many.
#[test]
fn batched_run_with_vehicles() {
    let (many, _) = compare("veh_wfh_seed0");
    let tables = many.tables.as_ref().unwrap();
    let v = tables
        .iter()
        .find(|t| t.name() == "vehicles")
        .expect("the batched run keeps the vehicles table");
    let hh = tables.iter().find(|t| t.name() == "households").unwrap();
    let autos: i64 = hh
        .column("auto_ownership")
        .unwrap()
        .to_i64()
        .unwrap()
        .iter()
        .sum();
    assert_eq!(v.len() as i64, autos, "one vehicle per auto owned");
    let tours = tables.iter().find(|t| t.name() == "tours").unwrap();
    assert!(
        tours.has("selected_vehicle"),
        "tour mode choice ran with the option"
    );
}

#[test]
fn batched_run_with_regional_school_escorting() {
    use tm_run::school_escorting::{FILE, summarize, write_override};
    let dir = scratch("escort-correction");
    write_override(&pack_dir(), &dir).unwrap();
    for case in [
        "se_regional_seed0",
        "se_regional_seed1",
        "se_regional_eet_seed0",
    ] {
        assert_eq!(
            std::fs::read(dir.join(FILE)).unwrap(),
            std::fs::read(override_dir(case).join(FILE)).unwrap()
        );
        let (many, _) = compare(case);
        let tables = many.tables.unwrap();
        let t = |name| tables.iter().find(|t| t.name() == name).unwrap();
        let bundles = t("escort_bundles");
        let stats = summarize(bundles).unwrap();
        assert!(stats.students > 0 && stats.households > 0);
        assert_eq!(stats.pickups + stats.drop_offs, bundles.len());
        assert_eq!(stats.dedicated + stats.on_another_tour, bundles.len());
        let trips = t("trips");
        let mode = trips.column("trip_mode").unwrap();
        let drive_alone = (0..trips.len())
            .filter(|&i| tm_run::tables::cell(mode, i).starts_with("DRIVEALONE"))
            .count();
        assert!(
            drive_alone > 0,
            "{case} incorrectly excludes every drive-alone trip"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The work-from-home option tunes one constant over every worker.
/// Tuning each batch independently would change the choices.
#[test]
fn batched_run_with_work_from_home_target() {
    let (many, single) = compare("wfh_seed0");
    let single = single.expect("the single pass ran work_from_home");
    let batched = many
        .work_from_home
        .as_ref()
        .expect("the batched run reports work_from_home");
    assert_eq!(batched, &single, "the target-share loop differs");
    assert!(batched.target.is_some() && batched.reached, "{batched:?}");
    assert!(batched.passes.len() >= 2, "{batched:?}");
    eprintln!(
        "wfh_seed0: {} of {} workers at home after {} passes, batched and single pass alike",
        batched.working_from_home,
        batched.workers,
        batched.passes.len()
    );
}

/// Rewrites one CSV column through `f`.
fn rewrite(src: &Path, dst: &Path, f: &dyn Fn(&str, &str) -> Option<String>) {
    let mut rd = csv::Reader::from_path(src).unwrap();
    let header = rd.headers().unwrap().clone();
    let mut w = csv::Writer::from_path(dst).unwrap();
    w.write_record(&header).unwrap();
    for rec in rd.records() {
        let rec = rec.unwrap();
        let out: Vec<String> = header
            .iter()
            .zip(rec.iter())
            .map(|(h, v)| f(h, v).unwrap_or_else(|| v.to_string()))
            .collect();
        w.write_record(&out).unwrap();
    }
    w.flush().unwrap();
}

/// The example with households numbered 1 to N and persons numbered from
/// `first_person` in file order. Households are numbered in file order, or
/// with every one-person household first. Returns the data folder.
fn renumbered(
    name: &str,
    first_person: &dyn Fn(usize) -> usize,
    one_person_households_first: bool,
) -> (PathBuf, usize) {
    let inputs = fixtures::path("prototype_mtc/inputs");
    let dir = scratch(name);
    let mut rd = csv::Reader::from_path(inputs.join("households.csv")).unwrap();
    let header = rd.headers().unwrap().clone();
    let hh = header.iter().position(|h| h == "HHID").unwrap();
    let size = header.iter().position(|h| h == "PERSONS").unwrap();
    let mut rows: Vec<(String, bool)> = rd
        .records()
        .map(|r| {
            let r = r.unwrap();
            (r[hh].to_string(), &r[size] == "1")
        })
        .collect();
    if one_person_households_first {
        // A stable sort: one-person households, then the rest, each in file
        // order.
        rows.sort_by_key(|r| !r.1);
    }
    let ids: std::collections::HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r.0.clone(), i + 1))
        .collect();
    let n = ids.len();
    rewrite(
        &inputs.join("households.csv"),
        &dir.join("households.csv"),
        &|h, v| (h == "HHID").then(|| ids[v].to_string()),
    );
    let next = std::cell::Cell::new(first_person(n));
    rewrite(
        &inputs.join("persons.csv"),
        &dir.join("persons.csv"),
        &|h, v| match h {
            "PERID" => {
                let id = next.get();
                next.set(id + 1);
                Some(id.to_string())
            }
            "household_id" => Some(ids[v].to_string()),
            _ => None,
        },
    );
    (dir, n)
}

fn renumbered_case(
    name: &str,
    first_person: &dyn Fn(usize) -> usize,
    one_person_households_first: bool,
) -> (DemandRun, Tally) {
    let case = "seed0_all";
    let (dir, _) = renumbered(name, first_person, one_person_households_first);
    let data = vec![dir.clone(), fixtures::path("prototype_mtc/inputs")];
    let sk = skims();
    let prices = scratch(&format!("{name}-prices"));
    let single = single_pass(case, &data, &sk);
    let many = batched(case, &data, &sk, &prices, 0);
    let t = against_single_pass(name, &single, many.tables.as_ref().unwrap());
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&prices).ok();
    (many, t)
}

#[test]
fn persons_numbered_like_households_run_in_one_batch() {
    // Households 1 to 5,000 and persons 1 to 8,212: persons 1 to 5,000 each
    // read the household that has their number.
    let (many, t) = renumbered_case("dense", &|_| 1, false);
    assert!(
        many.batching.persons_reading_another_batch > 1_000,
        "{:?}",
        many.batching
    );
    assert_eq!(
        t.failures, 0,
        "choices differ from the single pass: {:?}",
        t.first
    );
    assert_eq!(
        many.batching.batches, 1,
        "a person reading a household in another batch means one batch: {:?}",
        many.batching
    );
    eprintln!(
        "dense IDs: {} persons would read a household in another batch; one batch of {} households; {} rows equal the single pass",
        many.batching.persons_reading_another_batch, many.batching.largest, t.rows
    );
}

#[test]
fn persons_numbered_above_households_batch_like_a_single_pass() {
    // Households 1 to 5,000 and persons 5,001 to 13,212: no person ID is a
    // household ID, so the donor's lookup finds nothing in any batching.
    let (many, t) = renumbered_case("above", &|n| n + 1, false);
    assert_eq!(many.batching.persons_reading_another_batch, 0);
    assert_eq!(many.batching.batches, 3, "{:?}", many.batching);
    tm_parity::ledger::check(
        SINGLE_PASS,
        PIECE,
        &format!(
            "seed0_all renumbered (households 1 to N, persons N+1 to N+M), {HOUSEHOLDS}-household batches and {CHOOSERS}-chooser batches"
        ),
        &t.comparison(
            "IDs, columns, integers, booleans, and text exact; floats within 1e-12 relative",
        ),
        &format!(
            "The example renumbered so that no person ID is a household ID, as the population builder numbers a region. The donor's stop frequency spec looks up a household count by person ID; with these IDs it finds nothing in any batching. {} float cells differ in the last bits.",
            t.last_bit
        ),
    );
}

#[test]
fn a_batch_with_no_household_for_joint_tours_skips_the_model() {
    // The example's one-person households numbered first: the first batch
    // of 1,666 households holds only people who live alone, as a batch of
    // dormitory or barracks residents does in a county with a large campus
    // or base. Joint tour frequency has no household to choose for there.
    // ActivitySim, and the engine by default, stop at such a model; a batch
    // engine skips it, and every household still gets what one engine
    // running everyone gives it.
    let (many, t) = renumbered_case("alone-first", &|n| n + 1, true);
    assert_eq!(many.batching.batches, 3, "{:?}", many.batching);
    assert!(
        many.batching
            .models_without_choosers
            .iter()
            .any(|(m, batches)| m.contains("joint_tour_frequency") && *batches >= 1),
        "the batch of one-person households has no chooser for joint tour frequency: {:?}",
        many.batching
    );
    tm_parity::ledger::check(
        SINGLE_PASS,
        PIECE,
        &format!(
            "seed0_all renumbered with one-person households first, {HOUSEHOLDS}-household batches and {CHOOSERS}-chooser batches"
        ),
        &t.comparison(
            "IDs, columns, integers, booleans, and text exact; floats within 1e-12 relative",
        ),
        &format!(
            "A batch that holds only one-person households, so some models have no chooser there and are skipped ({:?}); every household's rows equal the single pass's. {} float cells differ in the last bits.",
            many.batching.models_without_choosers, t.last_bit
        ),
    );
}

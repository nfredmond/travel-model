//! The whole demand model, from raw inputs to trips and trip matrices.
//!
//! Two checks that no single step test makes:
//!
//! 1. Trip matrices at the end of the chain. All 29 model steps run from the
//!    input files, each feeding the next, and then `write_trip_matrices` runs
//!    on the Rust engine's own trips. Every cell is compared with the matrices
//!    ActivitySim wrote for the same case.
//!
//! 2. ActivitySim's own regression file. ActivitySim ships the trips it
//!    expects from its 10-household test
//!    (`examples/prototype_mtc/test/regress/final_trips.csv`) and checks its
//!    own runs against that file. Here the Rust engine's trips for the same
//!    10 households are held to the same file, with discrete values exact and
//!    floats at ActivitySim's own test tolerance (rtol 1e-5, atol 1e-8).

mod pipeline_support;

use pipeline_support::{ASIM, case_config, new_pipeline, skim_source};
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::step_function;
use tm_abm::steps::trip_matrices::write_trip_matrices;
use tm_core::table::Column;
use tm_parity::{Comparison, Tolerance, compare_f64, fixtures, ledger, tolerances};

const LAST_CHOICE_STEP: &str = "trip_mode_choice";
const MATRIX_FILES: [&str; 5] = ["trips_ea", "trips_am", "trips_md", "trips_pm", "trips_ev"];

/// Run every model step from raw inputs through trip mode choice.
fn run_demand_model(case: &str) -> Pipeline {
    let models = case_config(case)
        .settings()
        .models()
        .expect("models list")
        .expect("settings list the models");
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    let mut ran = 0usize;
    for step in &models {
        assert!(
            step_function(step).is_some(),
            "{step} is not implemented, so the model cannot run end to end"
        );
        p.run_model(step)
            .unwrap_or_else(|e| panic!("{step} failed: {e}"));
        ran += 1;
        if step == LAST_CHOICE_STEP {
            break;
        }
    }
    assert_eq!(ran, 29, "the model has 29 steps through {LAST_CHOICE_STEP}");
    p
}

/// A comparison built up from structural checks and float cells.
struct Tally {
    criterion: String,
    checks: usize,
    failures: usize,
    max_abs: f64,
    max_rel: f64,
    first_failure: Option<(usize, String, String)>,
}

impl Tally {
    fn new(criterion: &str) -> Tally {
        Tally {
            criterion: criterion.to_string(),
            checks: 0,
            failures: 0,
            max_abs: 0.0,
            max_rel: 0.0,
            first_failure: None,
        }
    }

    fn exact<T: PartialEq + std::fmt::Debug>(&mut self, what: &str, ours: &T, reference: &T) {
        self.checks += 1;
        if ours != reference {
            self.failures += 1;
            if self.first_failure.is_none() {
                self.first_failure = Some((
                    self.checks,
                    format!("{what}: {ours:?}"),
                    format!("{reference:?}"),
                ));
            }
        }
    }

    fn floats(&mut self, what: &str, ours: &[f64], reference: &[f64], tol: Tolerance) {
        let cmp = compare_f64(ours, reference, tol);
        self.checks += cmp.count;
        self.failures += cmp.failures;
        self.max_abs = self.max_abs.max(cmp.max_abs_err);
        self.max_rel = self.max_rel.max(cmp.max_rel_err);
        if self.first_failure.is_none()
            && let Some((i, a, e)) = cmp.first_failure
        {
            self.first_failure = Some((i, format!("{what} [{i}]: {a}"), e));
        }
    }

    fn comparison(&self) -> Comparison {
        Comparison {
            criterion: self.criterion.clone(),
            count: self.checks,
            failures: self.failures,
            max_abs_err: self.max_abs,
            max_rel_err: self.max_rel,
            first_failure: self.first_failure.clone(),
        }
    }
}

fn trip_matrices_from_raw_inputs(case: &str) {
    let mut p = run_demand_model(case);
    p.run_step("write_trip_matrices", write_trip_matrices)
        .unwrap_or_else(|e| panic!("write_trip_matrices failed: {e}"));
    let ours = p.trip_matrices().expect("matrices kept in memory");

    let mut tally = Tally::new(
        "matrix files, zone order, and matrix names exact; cells within 1e-8 + 1e-6 x reference",
    );
    let mut matrices = 0usize;
    let mut reference_trips = 0.0f64;
    for stem in MATRIX_FILES {
        let meta = fixtures::read_json(&format!("prototype_mtc/{case}/trip_matrices/{stem}.json"));
        let frame = tm_parity::parquet::read(&format!(
            "prototype_mtc/{case}/trip_matrices/{stem}.parquet"
        ));
        let source = meta["source_file"].as_str().expect("source_file");
        let Some(mine) = ours.file(source) else {
            tally.exact(&format!("file {source}"), &"missing", &"present");
            continue;
        };
        let zones: Vec<i64> = meta["zones"]
            .as_array()
            .expect("zones")
            .iter()
            .map(|z| z.as_i64().expect("zone"))
            .collect();
        tally.exact(&format!("{source} zone order"), &mine.zones, &zones);
        let mut reference_names: Vec<String> = meta["matrices"]
            .as_array()
            .expect("matrices")
            .iter()
            .map(|m| m.as_str().expect("name").to_string())
            .collect();
        reference_names.sort();
        let mut our_names: Vec<String> = mine.matrices.iter().map(|(n, _)| n.clone()).collect();
        our_names.sort();
        tally.exact(
            &format!("{source} matrix names"),
            &our_names,
            &reference_names,
        );
        if mine.zones != zones {
            continue;
        }
        for name in &reference_names {
            let Some(values) = mine.matrix(name) else {
                continue;
            };
            let theirs = frame.f64(name);
            reference_trips += theirs.iter().sum::<f64>();
            tally.floats(
                &format!("{source} {name}"),
                values,
                &theirs,
                tolerances::ACTIVITYSIM_FLOAT,
            );
            matrices += 1;
        }
    }
    let note = format!(
        "29 steps from raw inputs, then write_trip_matrices; {matrices} matrices in 5 files; reference matrices sum to {reference_trips:.3}"
    );
    eprintln!(
        "{case}: {} checks, {} failures; {note}",
        tally.checks, tally.failures
    );
    ledger::check(
        ASIM,
        "End to end: trip matrices from raw inputs",
        case,
        &tally.comparison(),
        &note,
    );
}

/// Text of a discrete column's values, as pandas writes them to CSV.
fn csv_text(column: &Column, row: usize) -> String {
    match column {
        Column::Bool(v) => if v[row] { "True" } else { "False" }.to_string(),
        Column::I8(v) => v[row].to_string(),
        Column::I16(v) => v[row].to_string(),
        Column::I32(v) => v[row].to_string(),
        Column::I64(v) => v[row].to_string(),
        Column::U8(v) => v[row].to_string(),
        Column::U16(v) => v[row].to_string(),
        Column::U32(v) => v[row].to_string(),
        Column::U64(v) => v[row].to_string(),
        Column::Str(v) => v[row].clone().unwrap_or_default(),
        Column::Cat {
            codes, categories, ..
        } => {
            if codes[row] < 0 {
                String::new()
            } else {
                categories[codes[row] as usize].clone()
            }
        }
        Column::F16(_) | Column::F32(_) | Column::F64(_) => {
            unreachable!("floats compare as numbers")
        }
    }
}

#[test]
fn activitysim_regression_file() {
    let file = fixtures::workspace_root()
        .join("reference/upstream/activitysim/activitysim/examples/prototype_mtc/test/regress/final_trips.csv");
    assert!(
        file.exists(),
        "ActivitySim's regression file is missing; run `python reference/setup.py`"
    );
    let expected = fixtures::Table::read_path(&file);
    assert_eq!(expected.len(), 79, "the regression file holds 79 trips");

    let p = run_demand_model("regress10");
    let trips = p.table("trips").expect("trips");

    // The regression file is sorted by trip ID. Put ours in the same order.
    let mut order: Vec<usize> = (0..trips.len()).collect();
    order.sort_by_key(|&row| trips.index()[row]);

    // ActivitySim's own regression test: pandas `assert_frame_equal` defaults.
    let asim_tolerance = Tolerance::new(1e-8, 1e-5);
    let mut tally = Tally::new(
        "trip set, IDs, and discrete columns exact; floats within 1e-8 + 1e-5 x reference (ActivitySim's own test tolerance)",
    );

    let our_ids: Vec<i64> = order.iter().map(|&row| trips.index()[row]).collect();
    tally.exact("trip_id", &our_ids, &expected.i64("trip_id"));
    let same_trips = our_ids == expected.i64("trip_id");

    let mut float_columns = Vec::new();
    for name in expected.headers.iter().filter(|h| *h != "trip_id") {
        let column = trips
            .column(name)
            .unwrap_or_else(|_| panic!("the trips table has no column '{name}'"));
        if !same_trips {
            break;
        }
        if column.dtype().is_float() {
            let all = column.to_f64().expect("float column");
            let ours: Vec<f64> = order.iter().map(|&row| all[row]).collect();
            // A whole-number float column (a period or a zone) may be written
            // as an integer in the file; compare by value either way.
            tally.floats(name, &ours, &expected.f64(name), asim_tolerance);
            float_columns.push(name.clone());
        } else {
            let ours: Vec<String> = order.iter().map(|&row| csv_text(column, row)).collect();
            tally.exact(name, &ours, &expected.text(name).to_vec());
        }
    }
    let note = format!(
        "79 trips, 10 households, {} columns; compared as floats: {}",
        expected.headers.len(),
        float_columns.join(", ")
    );
    eprintln!(
        "regression file: {} checks, {} failures; {note}",
        tally.checks, tally.failures
    );
    ledger::check(
        ASIM,
        "ActivitySim's own regression file",
        "prototype_mtc test/regress/final_trips.csv, Rust engine run from raw inputs",
        &tally.comparison(),
        &note,
    );
}

/// Whether two columns hold the same type and the same bits. Floats are
/// compared by bit pattern, so NaN equals NaN and 0.0 differs from -0.0.
fn same_bits(a: &Column, b: &Column) -> bool {
    match (a, b) {
        (Column::F16(x), Column::F16(y)) | (Column::F32(x), Column::F32(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| p.to_bits() == q.to_bits())
        }
        (Column::F64(x), Column::F64(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| p.to_bits() == q.to_bits())
        }
        _ => a.dtype() == b.dtype() && a == b,
    }
}

/// Every table a run wrote, by name, in a fixed order.
fn tables_written(p: &Pipeline) -> Vec<String> {
    let mut names: Vec<String> = p
        .checkpoints()
        .iter()
        .flat_map(|c| c.tables.iter().cloned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Same inputs, same seed, same answer: two runs of the whole model give
/// identical tables, bit for bit. And a different seed gives a different
/// answer, so the first claim is not true by accident.
#[test]
fn same_seed_same_answer() {
    let first = run_demand_model("seed0_all");
    let second = run_demand_model("seed0_all");
    let names = tables_written(&first);
    assert_eq!(names, tables_written(&second));
    let mut columns = 0usize;
    let mut values = 0usize;
    for name in &names {
        let a = first.table(name).expect("table");
        let b = second.table(name).expect("table");
        assert_eq!(a.index(), b.index(), "{name}: index differs between runs");
        assert_eq!(
            a.column_names(),
            b.column_names(),
            "{name}: columns differ between runs"
        );
        for column in a.column_names() {
            let (x, y) = (a.column(column).unwrap(), b.column(column).unwrap());
            assert!(
                same_bits(x, y),
                "{name}.{column} differs between two runs with the same seed"
            );
            columns += 1;
            values += x.len();
        }
    }
    assert!(values > 1_000_000, "compared only {values} values");

    let other = run_demand_model("seed1_all");
    let (a, b) = (
        first.table("trips").expect("trips"),
        other.table("trips").expect("trips"),
    );
    assert_ne!(
        a.index(),
        b.index(),
        "seeds 0 and 1 gave the same trips, so the seed is not reaching the model"
    );
    eprintln!(
        "same seed, same answer: {} tables, {columns} columns, {values} values identical bit for bit; seed 1 gives {} trips against {}",
        names.len(),
        b.len(),
        a.len()
    );
}

#[test]
fn trip_matrices_from_raw_inputs_seed0_all() {
    trip_matrices_from_raw_inputs("seed0_all");
}

#[test]
fn trip_matrices_from_raw_inputs_seed1_all() {
    trip_matrices_from_raw_inputs("seed1_all");
}

#[test]
fn trip_matrices_from_raw_inputs_regress10() {
    trip_matrices_from_raw_inputs("regress10");
}

/// With shadow pricing on (the pack's ctramp settings, 10 iterations in
/// each location step).
#[test]
fn trip_matrices_from_raw_inputs_sp_seed0() {
    trip_matrices_from_raw_inputs("sp_seed0");
}

/// Two households in five, each with `sample_rate` 0.4 in the households
/// file: `write_trip_matrices` divides every trip by it
/// (`HH_EXPANSION_WEIGHT_COL`), so the matrices hold 2.5 trips per trip made.
#[test]
fn trip_matrices_from_raw_inputs_sampled_seed0() {
    trip_matrices_from_raw_inputs("sampled_seed0");
}

/// Land use with an `access_dist_transit` column, which tour mode choice
/// reads for walk access to transit (none in every fifth zone).
#[test]
fn trip_matrices_from_raw_inputs_access_dist_seed0() {
    trip_matrices_from_raw_inputs("access_dist_seed0");
}

/// With the shadow pricing settings a real run uses (ctramp, size tables
/// scaled to the choosers).
#[test]
fn trip_matrices_from_raw_inputs_sp_scaled_seed0() {
    trip_matrices_from_raw_inputs("sp_scaled_seed0");
}

/// With explicit error terms on (Poisson destination sampling, Gumbel
/// argmax choices, exact nested logit error terms), at two seeds.
#[test]
fn trip_matrices_from_raw_inputs_eet_seed0() {
    trip_matrices_from_raw_inputs("eet_seed0");
}

#[test]
fn trip_matrices_from_raw_inputs_eet_seed1() {
    trip_matrices_from_raw_inputs("eet_seed1");
}

/// Explicit error terms with the pack's ctramp shadow pricing: every pass
/// after the first resets the choosers' random offsets.
#[test]
fn trip_matrices_from_raw_inputs_sp_eet_seed0() {
    trip_matrices_from_raw_inputs("sp_eet_seed0");
}

/// Explicit error terms with shadow pricing by the simulation method, the
/// method a real run uses: workplace and then school location each register
/// and drop the channel their re-simulation draws come from.
#[test]
fn trip_matrices_from_raw_inputs_sp_eet_simulation_seed0() {
    trip_matrices_from_raw_inputs("sp_eet_simulation_seed0");
}

#[test]
fn trip_matrices_from_raw_inputs_sp_eet_simulation_seed1() {
    trip_matrices_from_raw_inputs("sp_eet_simulation_seed1");
}

//! `write_trip_matrices` against the trip matrices ActivitySim 1.6.0 wrote,
//! for all 5,000 households at seeds 0 and 1 and the 10-household sample.
//!
//! The reference matrices are OMX (HDF5) files; the Rust side has no HDF5
//! reader by design, so `reference/activitysim/export_trip_matrices.py`
//! copies each one to `<case>/trip_matrices/<stem>.parquet` with a JSON
//! sidecar holding the zone mapping and matrix names.
//!
//! Each test starts from every reference table current after
//! `trip_mode_choice`, runs the Rust step, and compares:
//!
//! - the tables written at the step's checkpoint (none: `SAVE_TRIPS_TABLE`
//!   is off), as every step test does;
//! - per matrix file: the zone mapping's name and its zone order exactly,
//!   the set of matrix names exactly (HDF5 lists them sorted, so their
//!   creation order is not in the reference), and every cell of every
//!   matrix within `ACTIVITYSIM_FLOAT`;
//! - the files the step wrote, read back, equal to the matrices in memory
//!   bit for bit.

mod pipeline_support;

use std::path::PathBuf;
use std::time::Instant;

use pipeline_support::{ASIM, ReferenceCheckpoints, Totals, new_pipeline, skim_source};
use tm_abm::steps::trip_matrices::write_trip_matrices;
use tm_abm::trips::matrices::read_matrix_file;
use tm_parity::{Comparison, tolerances};

const STEP: &str = "write_trip_matrices";
const FILES: [&str; 5] = ["trips_ea", "trips_am", "trips_md", "trips_pm", "trips_ev"];

fn matrix_test(case: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    let before = "trip_mode_choice";
    p.restore_checkpoint(before, reference.tables_at(before))
        .expect("restore");
    let out_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("trip_matrices")
        .join(case.replace('/', "_"));
    let _ = std::fs::remove_dir_all(&out_dir);
    p.set_output_dir(Some(out_dir.clone()));
    let t0 = Instant::now();
    p.run_step(STEP, write_trip_matrices)
        .unwrap_or_else(|e| panic!("{STEP} failed: {e}"));
    let elapsed = t0.elapsed();
    eprintln!("{case} {STEP}: {elapsed:.2?}");

    // Tables written at the checkpoint.
    let mut tables = Totals::default();
    let last = p.last_checkpoint().expect("checkpoint");
    tables.table_set(&last.tables, &reference.written(STEP));
    for t in reference.written(STEP) {
        tables.table(p.table(&t).ok(), &reference.table(STEP, &t), &t);
    }

    let ours = p.trip_matrices().expect("matrices kept in memory");
    let mut checks = tables.checks;
    let mut failures = tables.failures;
    let mut problems: Vec<String> = tables.problems.clone();
    let mut first_failure = tables.first_failure.clone();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let mut cell_where: Vec<String> = Vec::new();
    let mut matrices = 0usize;
    let mut total_reference = 0.0f64;
    let mut fail = |what: String, a: String, e: String, checks: usize| {
        if problems.len() < 20 {
            problems.push(format!("{what}: ours {a}, reference {e}"));
        }
        if first_failure.is_none() {
            first_failure = Some((checks, format!("{what}: {a}"), e));
        }
    };
    let mut roundtrip_differences = 0usize;
    for stem in FILES {
        let meta = tm_parity::fixtures::read_json(&format!(
            "prototype_mtc/{case}/trip_matrices/{stem}.json"
        ));
        let frame = tm_parity::parquet::read(&format!(
            "prototype_mtc/{case}/trip_matrices/{stem}.parquet"
        ));
        let source = meta["source_file"].as_str().expect("source_file");
        let Some(mine) = ours.file(source) else {
            checks += 1;
            failures += 1;
            fail(
                format!("file {source}"),
                "missing".into(),
                "present".into(),
                checks,
            );
            continue;
        };
        // Zone mapping name and order.
        checks += 1;
        let mapping = meta["mapping_name"].as_str().expect("mapping_name");
        if mine.mapping_name != mapping {
            failures += 1;
            fail(
                format!("{source} mapping name"),
                mine.mapping_name.clone(),
                mapping.into(),
                checks,
            );
        }
        checks += 1;
        let zones: Vec<i64> = meta["zones"]
            .as_array()
            .expect("zones")
            .iter()
            .map(|z| z.as_i64().expect("zone"))
            .collect();
        if mine.zones != zones {
            failures += 1;
            fail(
                format!("{source} zone order"),
                format!("{:?}", mine.zones),
                format!("{zones:?}"),
                checks,
            );
            continue;
        }
        // Matrix names.
        checks += 1;
        let ref_names: Vec<String> = meta["matrices"]
            .as_array()
            .expect("matrices")
            .iter()
            .map(|m| m.as_str().expect("name").to_string())
            .collect();
        let mut our_names: Vec<String> = mine.matrices.iter().map(|(n, _)| n.clone()).collect();
        our_names.sort();
        let mut sorted_ref = ref_names.clone();
        sorted_ref.sort();
        if our_names != sorted_ref {
            failures += 1;
            fail(
                format!("{source} matrix names"),
                format!("{our_names:?}"),
                format!("{sorted_ref:?}"),
                checks,
            );
        }
        // Cells, row-major in mapping order (the Parquet rows' order).
        let n = zones.len();
        let o = frame.i64("origin");
        let d = frame.i64("destination");
        for (r, (&oi, &di)) in o.iter().zip(&d).enumerate() {
            assert_eq!(
                (oi, di),
                (zones[r / n], zones[r % n]),
                "{source}: row order"
            );
        }
        for name in &ref_names {
            let Some(values) = mine.matrix(name) else {
                continue;
            };
            matrices += 1;
            let theirs = frame.f64(name);
            for (i, (&a, &e)) in values.iter().zip(&theirs).enumerate() {
                actual.push(a);
                expected.push(e);
                cell_where.push(format!(
                    "{source} {name} [{}, {}]",
                    zones[i / n],
                    zones[i % n]
                ));
                total_reference += e;
            }
        }
        // The files written, read back.
        let back = read_matrix_file(&out_dir.join(format!("{stem}.json"))).expect("read back");
        if back != *mine {
            roundtrip_differences += 1;
        }
    }
    let cmp_cells = tm_parity::compare_f64(&actual, &expected, tolerances::ACTIVITYSIM_FLOAT);
    if let Some((i, a, e)) = &cmp_cells.first_failure {
        // compare_f64 reports the 0-based position of the first failure.
        let at = (*i).min(cell_where.len().saturating_sub(1));
        fail(
            format!("cell {}", cell_where.get(at).cloned().unwrap_or_default()),
            a.clone(),
            e.clone(),
            checks,
        );
    }
    checks += cmp_cells.count + 1;
    failures += cmp_cells.failures + roundtrip_differences;
    let note = format!(
        "{} matrices in 5 files, {} cells (reference total {:.3} trips); written files read back with {roundtrip_differences} differences; {} tables written at the checkpoint",
        matrices,
        cmp_cells.count,
        total_reference,
        last.tables.len()
    );
    eprintln!(
        "{STEP} / {case}: {failures} failures; {note}; worst abs {:e} rel {:e}; problems {problems:?}",
        cmp_cells.max_abs_err, cmp_cells.max_rel_err
    );
    tm_parity::ledger::check(
        ASIM,
        &format!("Model step: {STEP}"),
        &format!("{case}, step test"),
        &Comparison {
            criterion: "tables at the checkpoint, matrix files, mapping name, zone order, and matrix names exact; cells within 1e-8 + 1e-6 x reference".to_string(),
            count: checks,
            failures,
            max_abs_err: cmp_cells.max_abs_err,
            max_rel_err: cmp_cells.max_rel_err,
            first_failure,
        },
        &note,
    );
    assert_eq!(failures, 0, "{case}: trip matrices differ");
}

#[test]
fn write_trip_matrices_seed0_all() {
    matrix_test("seed0_all");
}

#[test]
fn write_trip_matrices_seed1_all() {
    matrix_test("seed1_all");
}

#[test]
fn write_trip_matrices_regress10() {
    matrix_test("regress10");
}

//! Same-input proof against actual ActivitySim 1.6.0 parking workflow functions.
//! Data are synthetic; all specification coefficients are shipped upstream.

use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::path::PathBuf;
use tm_abm::config::Config;
use tm_abm::los::InMemorySkims;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::parking_location::{self as parking, ParkingSimulation};
use tm_core::table::Table;
use tm_expr::Frame;
use tm_parity::{
    compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, parquet, tolerances,
};

const NORMAL: &[&str] = &[
    "base0",
    "base1",
    "arc0",
    "arc1",
    "eet",
    "nochoice_eet",
    "nochoice",
    "filtered",
    "empty",
    "onealt",
    "listpre",
    "altpre",
    "lower_wins",
    "annotate",
    "period",
    "chunk",
    "chunk_absolute",
    "chunk_ignored",
];
const FAILURES: &[&str] = &[
    "raw",
    "arcraw",
    "unknown",
    "bad_spec",
    "missing_coeff",
    "wrong_segment",
    "emptyalts",
    "nanutility",
    "bad_filter",
    "duplicate",
];
fn dir(case: &str) -> PathBuf {
    fixtures::path(&format!("parking_location/{case}"))
}
fn expected(case: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir(case).join("expected.json")).unwrap())
        .unwrap()
}
fn ints(v: &Value) -> Vec<i64> {
    v.as_array()
        .expect("integer array")
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect()
}
fn floats(v: &Value) -> Vec<f64> {
    v.as_array()
        .expect("float array")
        .iter()
        .map(|v| {
            v.as_str()
                .map(|s| s.parse().unwrap())
                .unwrap_or_else(|| v.as_f64().unwrap())
        })
        .collect()
}
fn check(case: &str, piece: &str, cmp: tm_parity::Comparison) {
    ledger::check(
        "ActivitySim 1.6.0",
        &format!("Parking location: {piece}"),
        case,
        &cmp,
        "Pinned 8ca6741c; actual parking_location and parking_destination_simulate. Synthetic inputs; unchanged shipped test/parking_location and prototype_arc coefficients. AUTO_MODES supplied explicitly where missing in shipped YAML.",
    );
}
fn exact<T: PartialEq + Debug>(case: &str, piece: &str, a: &[T], b: &[T]) {
    check(
        case,
        &format!("{piece} length"),
        compare_exact(&[a.len()], &[b.len()]),
    );
    if !a.is_empty() {
        check(case, piece, compare_exact(a, b));
    }
}
fn numbers(case: &str, piece: &str, a: &[f64], b: &[f64], rng: bool) {
    exact(case, &format!("{piece} size"), &[a.len()], &[b.len()]);
    if !a.is_empty() {
        check(
            case,
            piece,
            if rng {
                compare_f64_bitwise(a, b)
            } else {
                compare_f64(a, b, tolerances::ACTIVITYSIM_FLOAT)
            },
        );
    }
}
fn load(case: &str, name: &str, file: &str, index: &str) -> Table {
    parquet::read_path(&dir(case).join(file)).into_table(name, index)
}
fn pipeline(case: &str) -> (Pipeline, Table, Table) {
    let folder = dir(case);
    let mut p = Pipeline::new(
        Config::open(&[folder.join("configs")]).unwrap(),
        &[folder.join("data")],
    )
    .unwrap();
    let mut tables = Vec::new();
    for (name, index) in [
        ("land_use", "zone_id"),
        ("trips", "trip_id"),
        ("tours", "tour_id"),
        ("persons", "person_id"),
    ] {
        let table = load(case, name, &format!("input_{name}.parquet"), index);
        p.add_table(table.clone()).unwrap();
        tables.push(table);
    }
    let land = tables[0].clone();
    let trips = tables[1].clone();
    let mut seen = BTreeSet::new();
    let unique = trips.take(
        &trips
            .index()
            .iter()
            .enumerate()
            .filter_map(|(i, &id)| seen.insert(id).then_some(i))
            .collect::<Vec<_>>(),
    );
    p.add_channel("trips", &unique).unwrap();
    let data: Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("skims.json")).unwrap()).unwrap();
    p.load_skims(&InMemorySkims {
        shape: (5, 5),
        zone_ids: Some(land.index().to_vec()),
        matrices: data
            .as_object()
            .unwrap()
            .iter()
            .map(|(n, v)| (n.clone(), floats(v)))
            .collect(),
    })
    .unwrap();
    (p, trips, land)
}
fn math(case: &str, sims: &[ParkingSimulation], e: &Value) {
    exact(
        case,
        "chunk sizes",
        &sims
            .iter()
            .map(|s| s.chooser_ids.len() as i64)
            .collect::<Vec<_>>(),
        &ints(&e["math"]["chunk_sizes"]),
    );
    let ids: Vec<_> = sims
        .iter()
        .flat_map(|s| s.chooser_ids.iter().copied())
        .collect();
    exact(
        case,
        "active chooser IDs",
        &ids,
        &ints(&e["math"]["active_ids"]),
    );
    let sample: Vec<_> = sims
        .iter()
        .flat_map(|s| s.sample_chooser_ids.iter().copied())
        .collect();
    exact(
        case,
        "sample chooser IDs",
        &sample,
        &ints(&e["math"]["sample_ids"]),
    );
    for (piece, key, rng) in [
        ("utilities", "utilities", false),
        ("probabilities", "probabilities", false),
        ("uniforms", "uniforms", true),
    ] {
        let values: Vec<_> = sims
            .iter()
            .flat_map(|s| {
                match key {
                    "utilities" => s.utilities.iter(),
                    "probabilities" => s.probabilities.iter(),
                    _ => s.uniforms.iter(),
                }
                .copied()
            })
            .collect();
        numbers(case, piece, &values, &floats(&e["math"][key]), rng);
    }
}

#[test]
fn parking_workflow_choices_math_rng_and_registered_step_match() {
    for &case in NORMAL {
        let e = expected(case);
        assert_eq!(e["status"], "ok", "{case}: {e}");
        let (mut p, trips, land) = pipeline(case);
        let settings = parking::read_settings(&p, "parking_location_choice.yaml").unwrap();
        let tours = p.dataframe("tours").unwrap();
        let merged = tm_abm::steps::tables::simple_table_join(&trips, &tours, "tour_id").unwrap();
        p.rng_mut().begin_step("parking_location").unwrap();
        let result = parking::run(&mut p, &merged, &land, &settings)
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        exact(
            case,
            "trip IDs",
            &result.chooser_ids,
            &ints(&e["chooser_ids"]),
        );
        exact(
            case,
            "parking zone IDs",
            &result.choices,
            &ints(&e["choices"]),
        );
        math(case, &result.simulations, &e);
        if !trips.is_empty() {
            let probe = p
                .rng_mut()
                .random_for_ids("trips", trips.index(), 2)
                .unwrap();
            numbers(case, "post choice RNG", &probe, &floats(&e["probe"]), true);
        }
        p.rng_mut().end_step("parking_location").unwrap();
        let (mut p, trips, _) = pipeline(case);
        // Alternate an explicit merged table and the native trips/tours join.
        if case.ends_with('1') {
            let mut merged = merged.clone();
            tm_abm::pipeline::rename_table(&mut merged, "trips_merged");
            p.add_table(merged).unwrap();
        }
        let mut probe = Vec::new();
        p.run_step("parking_location", |p| {
            tm_abm::steps::step_function("parking_location").expect("registered step")(p)?;
            if !trips.is_empty() {
                probe = p
                    .rng_mut()
                    .random_for_ids("trips", trips.index(), 2)
                    .unwrap();
            }
            Ok(())
        })
        .unwrap_or_else(|error| panic!("registered {case}: {error}"));
        let actual = p.dataframe("trips").unwrap();
        let reference = load(case, "trips", "after.parquet", "trip_id");
        exact(
            case,
            "registered trip IDs",
            actual.index(),
            reference.index(),
        );
        exact(
            case,
            "registered columns",
            actual.column_names(),
            reference.column_names(),
        );
        for name in reference.column_names() {
            exact(
                case,
                &format!("registered {name}"),
                &[actual.column(name).unwrap()],
                &[reference.column(name).unwrap()],
            );
        }
        if !trips.is_empty() {
            numbers(case, "registered RNG", &probe, &floats(&e["probe"]), true);
        }
        assert_eq!(p.checkpoints().last().unwrap().name, "parking_location");
    }
}

#[test]
fn sparse_samples_zero_probability_and_eet_match() {
    for case in ["sparse0", "sparse1", "sparse_eet"] {
        let e = expected(case);
        assert_eq!(e["status"], "ok");
        let (mut p, trips, land) = pipeline(case);
        let settings = parking::read_settings(&p, "parking_location_choice.yaml").unwrap();
        let choosers = Frame::from_table(&load(
            case,
            "choosers",
            "sparse_choosers.parquet",
            "trip_id",
        ));
        let sample = Frame::from_table(&load(case, "sample", "sparse_sample.parquet", "trip_id"));
        let spec = p
            .config()
            .spec(&settings.req_str("SPECIFICATION").unwrap())
            .unwrap()
            .select_columns(&["no_segmentation"])
            .unwrap();
        let coeffs = p
            .config()
            .coefficients(&settings.req_str("COEFFICIENTS").unwrap())
            .unwrap();
        let spec = p.config().coefficient_matrix(&spec, &coeffs).unwrap();
        let mut locals = parking::wrap_skims(&settings).unwrap();
        locals.push(("timeframe".into(), tm_expr::Value::str("trip")));
        locals.push(("PARKING".into(), tm_expr::Value::str("parking_zone")));
        p.rng_mut().begin_step("parking_location").unwrap();
        let r = parking::parking_destination_simulate(
            &mut p,
            &choosers,
            &sample,
            &spec,
            "parking_zone",
            &locals,
            land.index(),
        )
        .unwrap();
        let kept: Vec<_> = r
            .choices
            .iter()
            .enumerate()
            .filter_map(|(i, &c)| (c != -1).then_some(i))
            .collect();
        exact(
            case,
            "sparse surviving IDs",
            &kept.iter().map(|&i| r.chooser_ids[i]).collect::<Vec<_>>(),
            &ints(&e["chooser_ids"]),
        );
        exact(
            case,
            "sparse parking IDs",
            &kept.iter().map(|&i| r.choices[i]).collect::<Vec<_>>(),
            &ints(&e["choices"]),
        );
        assert!(
            r.choices.contains(&-1),
            "must exercise the no-choice sentinel"
        );
        math(case, &[r], &e);
        let probe = p
            .rng_mut()
            .random_for_ids("trips", trips.index(), 2)
            .unwrap();
        numbers(
            case,
            "sparse post choice RNG",
            &probe,
            &floats(&e["probe"]),
            true,
        );
        p.rng_mut().end_step("parking_location").unwrap();
    }
}

#[test]
fn actual_upstream_failures_are_rejected_and_sample_export_is_explicit() {
    for &case in FAILURES {
        let e = expected(case);
        assert_eq!(
            e["status"], "error",
            "{case}: reference unexpectedly succeeded"
        );
        let (mut p, trips, _) = pipeline(case);
        p.rng_mut().begin_step("parking_location").unwrap();
        let error = tm_abm::steps::step_function("parking_location").unwrap()(&mut p)
            .expect_err(case)
            .to_string();
        let fragment = match case {
            "raw" | "arcraw" => "AUTO_MODES",
            "unknown" => "unknown setting",
            "bad_spec" => "SPEC must be null",
            "missing_coeff" => "absent.csv",
            "wrong_segment" => "absent",
            "emptyalts" => "no alternatives",
            "nanutility" => "NaN",
            "bad_filter" => "bool",
            "duplicate" => "duplicate",
            _ => unreachable!(),
        };
        assert!(
            error.to_lowercase().contains(&fragment.to_lowercase()),
            "{case}: wrong failure: {error}"
        );
        check(
            case,
            "upstream failure rejected",
            compare_exact(&[true], &[true]),
        );
        let mut seen = BTreeSet::new();
        let ids: Vec<_> = trips
            .index()
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect();
        let probe = p.rng_mut().random_for_ids("trips", &ids, 2).unwrap();
        numbers(
            case,
            "post failure RNG",
            &probe,
            &floats(&e["error_probe"]),
            true,
        );
        p.rng_mut().end_step("parking_location").unwrap();
    }
    let (mut p, _, _) = pipeline("sample_export");
    assert_eq!(
        expected("sample_export")["status"],
        "ok",
        "reference sample export must succeed before claiming a native limitation"
    );
    let error = p.run_model("parking_location").unwrap_err().to_string();
    assert!(
        error.contains("two-level index is not supported"),
        "{error}"
    );
}

#[test]
fn parking_matrix_endpoints_restoration_and_neutral_workflow_match() {
    for case in [
        "matrix_parking",
        "matrix_neutral",
        "matrix_save",
        "matrix_numeric",
        "matrix_interleaved",
        "matrix_original",
        "matrix_custom",
    ] {
        let e = expected(case);
        assert_eq!(e["status"], "ok");
        let (mut p, trips, _) = pipeline(case);
        p.add_table(load(
            case,
            "households",
            "input_households.parquet",
            "household_id",
        ))
        .unwrap();
        p.add_checkpoint("inputs");
        let mut probe = Vec::new();
        p.run_step("write_trip_matrices", |p| {
            tm_abm::steps::trip_matrices::write_trip_matrices(p)?;
            probe = p
                .rng_mut()
                .random_for_ids("trips", trips.index(), 2)
                .unwrap();
            Ok(())
        })
        .unwrap_or_else(|error| panic!("{case}: {error}"));
        let actual = p
            .trip_matrices()
            .expect("registered matrix step retains its result");
        let reference = e["files"].as_array().unwrap();
        exact(
            case,
            "matrix file count",
            &[actual.files.len()],
            &[reference.len()],
        );
        for (file, r) in actual.files.iter().zip(reference) {
            exact(
                case,
                "matrix filename",
                &[file.file_name.as_str()],
                &[r["file_name"].as_str().unwrap()],
            );
            exact(
                case,
                "matrix mapping",
                &[file.mapping_name.as_str()],
                &[r["mapping_name"].as_str().unwrap()],
            );
            exact(case, "matrix zone order", &file.zones, &ints(&r["zones"]));
            let mut names: Vec<_> = file.matrices.iter().map(|(n, _)| n.as_str()).collect();
            names.sort();
            let mut expected_names: Vec<_> = r["matrices"]
                .as_object()
                .unwrap()
                .keys()
                .map(|s| s.as_str())
                .collect();
            expected_names.sort();
            exact(case, "matrix names", &names, &expected_names);
            for name in names {
                numbers(
                    case,
                    &format!("matrix {name}"),
                    file.matrix(name).unwrap(),
                    &floats(&r["matrices"][name]),
                    false,
                );
            }
        }
        let after = p.dataframe("trips").unwrap();
        let reference = load(case, "trips", "after_matrix.parquet", "trip_id");
        exact(
            case,
            "matrix restored trip IDs",
            after.index(),
            reference.index(),
        );
        exact(
            case,
            "matrix output columns",
            after.column_names(),
            reference.column_names(),
        );
        for name in reference.column_names() {
            exact(
                case,
                &format!("matrix trips {name}"),
                &[after.column(name).unwrap()],
                &[reference.column(name).unwrap()],
            );
        }
        for name in ["origin", "destination"] {
            exact(
                case,
                &format!("restored original {name}"),
                &[after.column(name).unwrap()],
                &[trips.column(name).unwrap()],
            );
        }
        assert!(!after.has("true_origin") && !after.has("true_destination"));
        let written = &p.last_checkpoint().unwrap().tables;
        exact(
            case,
            "matrix checkpoint writes",
            written,
            &if case == "matrix_save" {
                vec!["trips".to_string()]
            } else {
                Vec::new()
            },
        );
        numbers(case, "matrix RNG", &probe, &floats(&e["probe"]), true);
    }
}

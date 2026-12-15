//! Same-input actual upstream trip timing workflows, unchanged ARC specs.
use serde_json::Value;
use std::fmt::Debug;
use std::path::PathBuf;
use tm_abm::steps::trip_scheduling_choice::support::TimingBatch;
use tm_abm::steps::{trip_departure_choice, trip_scheduling_choice};
use tm_abm::{config::Config, los::InMemorySkims, pipeline::Pipeline};
use tm_core::table::{Column, Table};
use tm_parity::{
    compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, parquet, tolerances,
};

const NORMAL: &[&str] = &[
    "arc0",
    "arc1",
    "eet0",
    "eet1",
    "direct",
    "one_side",
    "sorted",
    "chunk",
    "nl_ignored",
    "float_duration",
    "chunk_fraction",
    "chunk_eet",
    "skip_enabled",
    "preprocessors",
    "departure_bad_utilities",
];
fn folder(case: &str) -> PathBuf {
    fixtures::path(&format!("trip_timing/{case}"))
}
fn expected(case: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(folder(case).join("expected.json")).unwrap())
        .unwrap()
}
fn numbers(v: &Value) -> Vec<f64> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|v| {
            v.as_str()
                .map(|s| s.parse().unwrap())
                .unwrap_or_else(|| v.as_f64().unwrap())
        })
        .collect()
}
fn integers(v: &Value) -> Vec<i64> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect()
}
fn record(case: &str, piece: &str, cmp: tm_parity::Comparison) {
    ledger::check(
        "ActivitySim 1.6.0",
        &format!("Trip timing choices: {piece}"),
        case,
        &cmp,
        "Pinned 8ca6741c actual trip_scheduling_choice and trip_departure_choice workflows. ARC specs, with labeled synthetic preprocessor extensions and error controls. Synthetic inputs, not regional calibration.",
    );
}
fn exact<T: PartialEq + Debug>(case: &str, piece: &str, a: &[T], b: &[T]) {
    record(
        case,
        &format!("{piece} shape"),
        compare_exact(&[a.len()], &[b.len()]),
    );
    if !a.is_empty() {
        record(case, piece, compare_exact(a, b));
    }
}
fn floats(case: &str, piece: &str, a: &[f64], b: &[f64], rng: bool) {
    exact(case, &format!("{piece} lengths"), &[a.len()], &[b.len()]);
    if !a.is_empty() {
        record(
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
fn load(case: &str, name: &str, prefix: &str) -> Table {
    let index = match name {
        "tours" => "tour_id",
        "persons" => "person_id",
        _ => "trip_id",
    };
    parquet::read_path(&folder(case).join(format!("{prefix}_{name}.parquet")))
        .into_table(name, index)
}
fn pipeline(case: &str) -> Pipeline {
    let dir = folder(case);
    let config = Config::open(&[dir.join("configs")]).unwrap();
    let mut p = Pipeline::new(config, &[dir.join("data")]).unwrap();
    for name in ["tours", "trips", "persons"] {
        let df = load(case, name, "input");
        if name != "persons" {
            p.add_channel(name, &df).unwrap();
        }
        p.add_table(df).unwrap();
    }
    let skims: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("skims.json")).unwrap()).unwrap();
    p.load_skims(&InMemorySkims {
        shape: (3, 3),
        zone_ids: Some(vec![11, 12, 13]),
        matrices: skims
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), numbers(v)))
            .collect(),
    })
    .unwrap();
    p
}
fn batches(case: &str, step: &str, actual: &[TimingBatch], e: &Value) {
    let expected = e[step]["batches"].as_array().unwrap();
    exact(
        case,
        &format!("{step} batch count"),
        &[actual.len()],
        &[expected.len()],
    );
    for (j, (a, b)) in actual.iter().zip(expected).enumerate() {
        let label = format!("{step} batch {j}");
        exact(case, &format!("{label} IDs"), &a.ids, &integers(&b["ids"]));
        exact(
            case,
            &format!("{label} positions"),
            &a.choices.iter().map(|&v| v as i64).collect::<Vec<_>>(),
            &integers(&b["choices"]),
        );
        floats(
            case,
            &format!("{label} utilities"),
            &a.utilities,
            &numbers(&b["utilities"]),
            false,
        );
        floats(
            case,
            &format!("{label} probabilities"),
            &a.probabilities,
            &numbers(&b["probabilities"]),
            false,
        );
        floats(
            case,
            &format!("{label} uniforms"),
            &a.uniforms,
            &numbers(&b["uniforms"]),
            true,
        );
    }
}
fn table(fixture: &str, case: &str, name: &str, p: &mut Pipeline) {
    let a = p.dataframe(name).unwrap();
    let b = load(fixture, name, "expected");
    exact(case, &format!("{name} IDs"), a.index(), b.index());
    exact(
        case,
        &format!("{name} columns"),
        a.column_names(),
        b.column_names(),
    );
    for column in b.column_names() {
        let x = a.column(column).unwrap();
        let y = b.column(column).unwrap();
        exact(
            case,
            &format!("{name}.{column} dtype"),
            &[x.dtype()],
            &[y.dtype()],
        );
        match (x, y) {
            (Column::F32(_) | Column::F64(_), _) => floats(
                case,
                &format!("{name}.{column}"),
                &x.to_f64().unwrap(),
                &y.to_f64().unwrap(),
                false,
            ),
            _ => exact(case, &format!("{name}.{column}"), &[x], &[y]),
        }
    }
}
fn probe(case: &str, p: &mut Pipeline, e: &Value, step: &str, channel: &str) {
    let ids = integers(&e[step]["probe_ids"]);
    let actual = p.rng_mut().random_for_ids(channel, &ids, 2).unwrap();
    floats(
        case,
        &format!("{step} subsequent RNG"),
        &actual,
        &numbers(&e[step]["probe"]),
        true,
    );
}
#[test]
fn actual_arc_timing_workflows_match_outputs_math_and_rng() {
    for &case in NORMAL {
        let e = expected(case);
        let mut p = pipeline(case);
        let step = "trip_scheduling_choice";
        assert_eq!(e[step]["status"], "ok");
        p.rng_mut().begin_step(step).unwrap();
        let a = trip_scheduling_choice::run(&mut p)
            .unwrap_or_else(|err| panic!("{case} {step}: {err}"));
        batches(case, step, &a, &e);
        table(case, case, "tours", &mut p);
        probe(case, &mut p, &e, step, "tours");
        p.rng_mut().end_step(step).unwrap();
        let step = "trip_departure_choice";
        assert_eq!(e[step]["status"], "ok");
        p.rng_mut().begin_step(step).unwrap();
        let a =
            trip_departure_choice::run(&mut p).unwrap_or_else(|err| panic!("{case} {step}: {err}"));
        batches(case, step, &a, &e);
        table(case, case, "trips", &mut p);
        probe(case, &mut p, &e, step, "tour_legs");
        p.rng_mut().end_step(step).unwrap();
    }
}
#[test]
fn actual_upstream_errors_are_not_silently_accepted() {
    for case in [
        "empty",
        "negative",
        "bad_segment",
        "unknown",
        "bad_utilities",
    ] {
        let e = expected(case);
        assert_eq!(e["trip_scheduling_choice"]["status"], "error");
        let mut p = pipeline(case);
        p.rng_mut().begin_step("trip_scheduling_choice").unwrap();
        let result = trip_scheduling_choice::run(&mut p);
        record(
            case,
            "upstream rejection",
            compare_exact(&[result.is_err()], &[true]),
        );
    }
    for case in ["departure_bad_segment", "departure_unknown"] {
        let e = expected(case);
        assert_eq!(e["trip_departure_choice"]["status"], "error");
        let mut p = pipeline(case);
        p.run_model("trip_scheduling_choice").unwrap();
        let result = p.run_model("trip_departure_choice");
        record(
            case,
            "departure upstream rejection",
            compare_exact(&[result.is_err()], &[true]),
        );
    }
}
#[test]
fn steps_are_registered_and_execute_through_pipeline_dispatch() {
    let case = "arc1";
    let mut p = pipeline(case);
    for step in ["trip_scheduling_choice", "trip_departure_choice"] {
        p.run_model(step).unwrap();
    }
    let dispatch = format!("{case} via registered steps");
    table(case, &dispatch, "tours", &mut p);
    table(case, &dispatch, "trips", &mut p);
}

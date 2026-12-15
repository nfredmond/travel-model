//! Same-input real ActivitySim tour OD calls, pinned 8ca6741c.
//! All inputs and specifications are synthetic tests, not calibrated models.

use std::fmt::Debug;
use std::path::PathBuf;

use serde_json::Value;
use tm_abm::config::Config;
use tm_abm::los::InMemorySkims;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::tour_od_choice::{OdResult, run};
use tm_core::table::{Column, Table};
use tm_parity::{
    compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, parquet, tolerances,
};

const SUCCESS: &[&str] = &[
    "seed0",
    "seed1",
    "full",
    "disabled",
    "clamped",
    "external",
    "nologsum",
    "logsums",
    "preprocessors",
    "numeric",
    "published",
    "wideids",
    "floatpoe",
    "missingperson",
    "unknownsegment",
];
const REJECTIONS: &[&str] = &[
    "badfilter",
    "missingfilter",
    "badquery",
    "duplicatehousehold",
    "noorigins",
    "nodestinations",
    "emptytours",
    "badutility",
];

fn folder(case: &str) -> PathBuf {
    fixtures::path(&format!("tour_od/{case}"))
}
fn expected(case: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(folder(case).join("expected.json")).unwrap())
        .unwrap()
}
fn floats(values: &Value) -> Vec<f64> {
    values
        .as_array()
        .expect("array")
        .iter()
        .map(|x| {
            if x.is_null() {
                f64::NAN
            } else if let Some(s) = x.as_str() {
                s.parse().unwrap()
            } else {
                x.as_f64().unwrap()
            }
        })
        .collect()
}
fn strings(values: &Value) -> Vec<Option<String>> {
    values
        .as_array()
        .expect("array")
        .iter()
        .map(|x| x.as_str().map(str::to_owned))
        .collect()
}
fn ints(values: &Value) -> Vec<i64> {
    values
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect()
}
fn check(case: &str, piece: &str, comparison: tm_parity::Comparison) {
    ledger::check(
        "ActivitySim 1.6.0",
        &format!("Tour OD: {piece}"),
        case,
        &comparison,
        "Pinned 8ca6741c. Real upstream tour_od_choice and tour_od methods on synthetic, uncalibrated test specifications; no replaced model results.",
    );
}
fn exact<T: Debug + PartialEq>(case: &str, piece: &str, actual: &[T], reference: &[T]) {
    check(
        case,
        &format!("{piece} shape"),
        compare_exact(&[actual.len()], &[reference.len()]),
    );
    if !actual.is_empty() {
        check(case, piece, compare_exact(actual, reference));
    }
}
fn floating(case: &str, piece: &str, actual: &[f64], reference: &[f64], rng: bool) {
    exact(
        case,
        &format!("{piece} lengths"),
        &[actual.len()],
        &[reference.len()],
    );
    if !actual.is_empty() {
        check(
            case,
            piece,
            if rng {
                compare_f64_bitwise(actual, reference)
            } else {
                compare_f64(actual, reference, tolerances::ACTIVITYSIM_FLOAT)
            },
        );
    }
}
fn read_table(case: &str, name: &str, prefix: &str) -> Table {
    let index = match name {
        "tours" => "tour_id",
        "persons" => "person_id",
        "households" => "household_id",
        _ => "zone_id",
    };
    parquet::read_path(&folder(case).join(format!("{prefix}_{name}.parquet")))
        .into_table(name, index)
}
fn pipeline(case: &str) -> (Pipeline, Table) {
    let folder = folder(case);
    let cfg = Config::open(&[folder.join("configs")]).unwrap();
    let mut pipeline = Pipeline::new(cfg, &[folder.join("data")]).unwrap();
    let land = read_table(case, "land_use", "input");
    let tours = read_table(case, "tours", "input");
    pipeline.add_channel("tours", &tours).unwrap();
    let matrix: Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("skims.json")).unwrap()).unwrap();
    let skims = InMemorySkims {
        zone_ids: Some(land.index().to_vec()),
        shape: (land.len(), land.len()),
        matrices: vec![("DIST".into(), floats(&matrix))],
    };
    pipeline.load_skims(&skims).unwrap();
    for name in ["land_use", "tours", "persons", "households"] {
        pipeline.add_table(read_table(case, name, "input")).unwrap();
    }
    (pipeline, tours)
}
fn table_snapshot(case: &str, piece: &str, actual: &Table, reference: &Value, key_index: bool) {
    let data = &reference["data"];
    let expected_names = reference["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    let mut actual_names = actual.column_names().to_vec();
    if !key_index {
        actual_names.insert(0, actual.index_name().into());
    }
    exact(
        case,
        &format!("{piece} columns"),
        &actual_names,
        &expected_names,
    );
    if !key_index {
        exact(
            case,
            &format!("{piece} index"),
            actual.index(),
            &ints(&data[actual.index_name()]),
        );
    }
    for name in actual.column_names() {
        let field = format!("{piece} {name}");
        let col = actual.column(name).unwrap();
        match col {
            Column::Str(v) => exact(case, &field, v, &strings(&data[name])),
            Column::Bool(v) => exact(
                case,
                &field,
                v,
                &data[name]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_bool().unwrap())
                    .collect::<Vec<_>>(),
            ),
            _ if col.dtype().is_integer() => {
                exact(case, &field, &col.to_i64().unwrap(), &ints(&data[name]))
            }
            _ => {
                let actual = col.to_f64().unwrap();
                let reference = floats(&data[name]);
                let a_nan = actual.iter().map(|x| x.is_nan()).collect::<Vec<_>>();
                let r_nan = reference.iter().map(|x| x.is_nan()).collect::<Vec<_>>();
                exact(case, &format!("{field} missing"), &a_nan, &r_nan);
                let a = actual
                    .iter()
                    .filter(|x| !x.is_nan())
                    .copied()
                    .collect::<Vec<_>>();
                let r = reference
                    .iter()
                    .filter(|x| !x.is_nan())
                    .copied()
                    .collect::<Vec<_>>();
                if col.dtype().is_integer() {
                    exact(case, &field, &a, &r);
                } else {
                    floating(case, &field, &a, &r, false);
                }
            }
        }
    }
}
fn compare_result(case: &str, actual: &OdResult, expected: &Value) {
    exact(
        case,
        "segment count",
        &[actual.segments.len()],
        &[expected["math"]["sample"].as_array().unwrap().len()],
    );
    let mut probability_at = 0;
    let mut uniform_at = 0;
    for (i, part) in actual.segments.iter().enumerate() {
        let piece = |s: &str| format!("{} {s}", part.segment);
        table_snapshot(
            case,
            &piece("alternatives"),
            &part.alternatives,
            &expected["math"]["alts"][i],
            true,
        );
        table_snapshot(
            case,
            &piece("sample"),
            &part.sample,
            &expected["math"]["sample"][i],
            false,
        );
        floating(
            case,
            &piece("sampling utilities"),
            &part.sample_utilities,
            &floats(&expected["math"]["utilities"][2 * i]),
            false,
        );
        floating(
            case,
            &piece("simulation utilities"),
            &part.simulation_utilities,
            &floats(&expected["math"]["utilities"][2 * i + 1]),
            false,
        );
        if !part.sample_probabilities.is_empty() {
            floating(
                case,
                &piece("sampling probabilities"),
                &part.sample_probabilities,
                &floats(&expected["math"]["probabilities"][probability_at]),
                false,
            );
            floating(
                case,
                &piece("sampling uniforms"),
                &part.sample_uniforms,
                &floats(&expected["math"]["uniforms"][uniform_at]),
                true,
            );
            probability_at += 1;
            uniform_at += 1;
        }
        floating(
            case,
            &piece("simulation probabilities"),
            &part.simulation_probabilities,
            &floats(&expected["math"]["probabilities"][probability_at]),
            false,
        );
        floating(
            case,
            &piece("simulation uniforms"),
            &part.simulation_uniforms,
            &floats(&expected["math"]["uniforms"][uniform_at]),
            true,
        );
        probability_at += 1;
        uniform_at += 1;
        if case == "logsums" {
            floating(
                case,
                &piece("mode logsums"),
                &part.mode_logsums,
                &floats(&expected["math"]["logsums"][i]["data"]["tour_mode_choice_logsum"]),
                false,
            );
        }
        let simulation = &expected["math"]["simulate"][i]["data"];
        exact(
            case,
            &piece("chooser order"),
            &part.chooser_ids,
            &ints(&simulation["tour_id"]),
        );
        exact(
            case,
            &piece("choices"),
            &part.choices.iter().cloned().map(Some).collect::<Vec<_>>(),
            &strings(&simulation["choice"]),
        );
        if let Some(logsums) = &part.logsums {
            floating(
                case,
                &piece("choice logsums"),
                logsums,
                &floats(&simulation["logsum"]),
                false,
            );
        }
        // Sampling frequency is tested by every pick_count and an independent
        // per-chooser sum against min(SAMPLE_SIZE, total OD alternatives).
        let picks = part.sample.column("pick_count").unwrap().to_i64().unwrap();
        let per_chooser = part
            .chooser_ids
            .iter()
            .map(|id| {
                part.sample
                    .index()
                    .iter()
                    .zip(&picks)
                    .filter(|(c, _)| *c == id)
                    .map(|(_, n)| n)
                    .sum::<i64>()
            })
            .collect::<Vec<_>>();
        let ref_data = &expected["math"]["sample"][i]["data"];
        let ref_ids = ints(&ref_data["tour_id"]);
        let ref_picks = ints(&ref_data["pick_count"]);
        let reference = part
            .chooser_ids
            .iter()
            .map(|id| {
                ref_ids
                    .iter()
                    .zip(&ref_picks)
                    .filter(|(c, _)| *c == id)
                    .map(|(_, n)| n)
                    .sum::<i64>()
            })
            .collect::<Vec<_>>();
        exact(case, &piece("sampling frequency"), &per_chooser, &reference);
    }
}

#[test]
fn tour_od_choice_real_upstream_successes() {
    for &case in SUCCESS {
        let expected = expected(case);
        assert_eq!(expected["status"], "ok");
        let (mut p, tours) = pipeline(case);
        let mut result = None;
        let mut probe = Vec::new();
        p.run_step("tour_od_choice", |p| {
            result = Some(run(p, "tour_od_choice.yaml")?);
            probe = p
                .rng_mut()
                .random_for_ids("tours", tours.index(), 3)
                .unwrap();
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{case}: {e}"));
        compare_result(case, &result.unwrap(), &expected);
        floating(
            case,
            "post-step RNG probe",
            &probe,
            &floats(&expected["probe"]),
            true,
        );
        for name in ["tours", "persons", "households"] {
            let actual = p.table(name).unwrap();
            let reference = read_table(case, name, "after");
            exact(
                case,
                &format!("{name} resulting dtypes"),
                &actual
                    .column_names()
                    .iter()
                    .map(|n| actual.column(n).unwrap().dtype())
                    .collect::<Vec<_>>(),
                &reference
                    .column_names()
                    .iter()
                    .map(|n| reference.column(n).unwrap().dtype())
                    .collect::<Vec<_>>(),
            );
            table_snapshot(case, name, actual, &expected[name], false);
        }
    }
}

#[test]
fn tour_od_choice_real_upstream_rejections() {
    for &case in REJECTIONS {
        let expected = expected(case);
        assert_eq!(expected["status"], "error");
        let (mut p, tours) = pipeline(case);
        let mut probe = Vec::new();
        let error = p
            .run_step("tour_od_choice", |p| {
                let outcome = run(p, "tour_od_choice.yaml");
                if !tours.is_empty() {
                    probe = p
                        .rng_mut()
                        .random_for_ids("tours", tours.index(), 3)
                        .unwrap();
                }
                outcome.map(|_| ())
            })
            .expect_err(case);
        let reason = match case {
            "badfilter" | "missingfilter" => "ORIG_FILTER",
            "badquery" => "unknown",
            "duplicatehousehold" => "duplicate",
            "noorigins" | "nodestinations" => "no alternatives",
            "emptytours" => "no chooser segments",
            "badutility" => "NaN",
            _ => unreachable!(),
        };
        assert!(
            error
                .to_string()
                .to_lowercase()
                .contains(&reason.to_lowercase()),
            "{case}: wrong rejection: {error}"
        );
        check(
            case,
            "real upstream rejection",
            compare_exact(&[true], &[!error.to_string().is_empty()]),
        );
        if !tours.is_empty() {
            floating(
                case,
                "rejection RNG probe",
                &probe,
                &floats(&expected["probe"]),
                true,
            );
        }
        for name in ["tours", "persons", "households"] {
            let input = read_table(case, name, "input");
            exact(
                case,
                &format!("{name} rejected write-back columns"),
                p.table(name).unwrap().column_names(),
                input.column_names(),
            );
        }
    }
}

#[test]
fn tour_od_registered_step_matches_direct_call() {
    let (mut p, _) = pipeline("seed1");
    p.run_model("tour_od_choice").unwrap();
    let expected = expected("seed1");
    for name in ["tours", "persons", "households"] {
        table_snapshot(
            "registered_seed1",
            name,
            p.table(name).unwrap(),
            &expected[name],
            false,
        );
    }
}

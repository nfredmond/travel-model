//! Same-input pinned ActivitySim 1.6.0 input tours and probabilistic workflow.
use serde_json::Value;
use std::fmt::Debug;
use std::path::PathBuf;
use tm_abm::{config::Config, pipeline::Pipeline, steps::tour_scheduling_probabilistic};
use tm_core::table::{Column, Table};
use tm_parity::{compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, tolerances};

fn folder() -> PathBuf {
    fixtures::path("input_tours")
}
fn json(path: PathBuf) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("input tours fixture")).unwrap()
}
fn ints(v: &Value) -> Vec<i64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect()
}
fn floats(v: &Value) -> Vec<f64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|v| {
            if v.is_null() {
                f64::NAN
            } else if let Some(s) = v.as_str() {
                s.parse().unwrap()
            } else {
                v.as_f64().unwrap()
            }
        })
        .collect()
}
fn read_table(v: &Value, name: &str) -> Table {
    let mut t = Table::new(name, v["index_name"].as_str().unwrap(), ints(&v["ids"]));
    for c in v["columns"].as_array().unwrap() {
        let values = &c["values"];
        let col = match c["dtype"].as_str().unwrap() {
            "int64" => Column::I64(ints(values)),
            "int32" => Column::I32(ints(values).iter().map(|v| *v as i32).collect()),
            "float64" => Column::F64(floats(values)),
            "category" => Column::Cat {
                codes: ints(&c["codes"]).into_iter().map(|v| v as i32).collect(),
                categories: c["categories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap().to_string())
                    .collect(),
                ordered: c["ordered"].as_bool().unwrap(),
            },
            "bool" => Column::Bool(
                values
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_bool().unwrap())
                    .collect(),
            ),
            "object" | "str" => Column::Str(
                values
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().map(str::to_string))
                    .collect(),
            ),
            other => panic!("unsupported fixture dtype {other}"),
        };
        t.set(c["name"].as_str().unwrap(), col).unwrap();
    }
    t
}
fn record(case: &str, piece: &str, cmp: tm_parity::Comparison) {
    ledger::check(
        "ActivitySim 1.6.0",
        &format!("Input tours: {piece}"),
        case,
        &cmp,
        "Pinned 8ca6741c actual initialize_tours and tour_scheduling_probabilistic calls. Synthetic one-zone inputs and scheduling probabilities; published MTC canonical ID configs and joint_tours annotation. No calibrated regional behavior claimed.",
    );
}
fn exact<T: PartialEq + Debug>(case: &str, piece: &str, a: &[T], b: &[T]) {
    record(
        case,
        &format!("{piece} length"),
        compare_exact(&[a.len()], &[b.len()]),
    );
    if !a.is_empty() {
        record(case, piece, compare_exact(a, b));
    }
}
fn numeric(case: &str, piece: &str, a: &[f64], b: &[f64], rng: bool) {
    exact(case, &format!("{piece} length"), &[a.len()], &[b.len()]);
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
fn compare_table(case: &str, t: &Table, expected: &Value) {
    let e = read_table(expected, "tours");
    exact(
        case,
        "table index name",
        &[t.index_name()],
        &[e.index_name()],
    );
    exact(case, "table IDs", t.index(), e.index());
    exact(
        case,
        "column names and order",
        t.column_names(),
        e.column_names(),
    );
    for c in t.column_names() {
        let a = t.column(c).unwrap();
        let b = e.column(c).unwrap();
        exact(case, &format!("{c} dtype"), &[a.dtype()], &[b.dtype()]);
        if a.dtype().is_float() {
            numeric(case, c, &a.to_f64().unwrap(), &b.to_f64().unwrap(), false);
        } else {
            exact(case, c, &[a], &[b]);
        }
    }
}
fn pipeline(dir: &std::path::Path, e: &Value, schedule: bool) -> Pipeline {
    let cfg = Config::open(&[dir.join("configs")]).unwrap();
    let mut p = Pipeline::new(cfg, &[dir.join("data")]).unwrap();
    for name in ["persons", "households"] {
        p.add_table(read_table(&e["inputs"][name], name)).unwrap();
    }
    let mut land = Table::new("land_use", "zone_id", vec![11]);
    land.set("value", Column::I64(vec![1])).unwrap();
    p.add_table(land).unwrap();
    if schedule {
        let t = read_table(&e["inputs"]["tours"], "tours");
        p.add_channel("tours", &t).unwrap();
        p.add_table(t).unwrap();
    }
    p
}
fn cases(step: &str) {
    assert!(
        tm_abm::steps::step_function(step).is_some(),
        "step registration missing"
    );
    let manifest = json(folder().join("manifest.json"));
    assert_eq!(
        manifest["commit"],
        "8ca6741c83e44e70fbfe718cb91066dece989805"
    );
    let mut seen = std::collections::HashSet::new();
    let mut successes = 0;
    for case in manifest["cases"].as_array().unwrap() {
        if case["step"] != step {
            continue;
        }
        let name = case["name"].as_str().unwrap();
        assert!(seen.insert(name), "duplicate case {name}");
        let dir = folder().join(name);
        let e = json(dir.join("expected.json"));
        assert_eq!(case["status"], e["status"], "manifest outcome for {name}");
        match e["status"].as_str() {
            Some("ok") => successes += 1,
            Some("error") => {}
            _ => panic!("unknown outcome for {name}"),
        }
        let schedule = step == "tour_scheduling_probabilistic";
        let mut p = pipeline(&dir, &e, schedule);
        let mut batch = None;
        let result = p.run_step(step, |p| {
            if e.get("predraw").is_some() {
                let ids = ints(&e["predraw_ids"]);
                let draws = p
                    .rng_mut()
                    .random_for_ids("tours", &ids, e["predraw_n"].as_u64().unwrap() as usize)
                    .map_err(|err| tm_abm::Error::new(err.to_string()))?;
                numeric(name, "predraw", &draws, &floats(&e["predraw"]), true);
            }
            if schedule {
                batch = Some(tour_scheduling_probabilistic::run(p)?);
                Ok(())
            } else {
                tm_abm::steps::initialize_tours::initialize_tours(p)
            }
        });
        if let Err(error) = &result {
            eprintln!("{name}: {error}");
        }
        // run_step ends the RNG step on success. Use the same active step
        // for probes by executing them inside a second replay below.
        exact(
            name,
            "workflow success/rejection",
            &[result.is_ok()],
            &[e["status"] == "ok"],
        );
        exact(
            name,
            "skipped households",
            &p.skipped_household_ids(),
            &ints(&e["skipped_households"]),
        );
        if let Some(batch) = batch {
            let b = &e["batches"][0];
            exact(name, "batch IDs", &batch.ids, &ints(&b["ids"]));
            exact(
                name,
                "choice positions",
                &batch
                    .choices
                    .iter()
                    .map(|v| i64::from(*v))
                    .collect::<Vec<_>>(),
                &ints(&b["choices"]),
            );
            numeric(
                name,
                "probabilities",
                &batch.probabilities,
                &floats(&b["probabilities"]),
                false,
            );
            numeric(
                name,
                "uniform draws",
                &batch.uniforms,
                &floats(&b["uniforms"]),
                true,
            );
        }
        exact(
            name,
            "stored tours presence",
            &[p.has_table("tours")],
            &[e.get("output").is_some()],
        );
        if let Some(output) = e.get("output") {
            compare_table(name, p.table("tours").unwrap(), output);
        }
        // Replay with manually controlled step lifetime to inspect offsets
        // after both successful and rejected actual workflow calls.
        let mut q = pipeline(&dir, &e, schedule);
        q.rng_mut().begin_step(step).unwrap();
        if e.get("predraw").is_some() {
            let ids = ints(&e["predraw_ids"]);
            q.rng_mut()
                .random_for_ids("tours", &ids, e["predraw_n"].as_u64().unwrap() as usize)
                .unwrap();
        }
        let _ = if schedule {
            tour_scheduling_probabilistic::tour_scheduling_probabilistic(&mut q)
        } else {
            tm_abm::steps::initialize_tours::initialize_tours(&mut q)
        };
        if let Some(probe) = e.get("probe") {
            let ids = ints(&e["probe_ids"]);
            let offsets = ids
                .iter()
                .map(|id| q.rng().channel("tours").unwrap().offset(*id).unwrap() as i64)
                .collect::<Vec<_>>();
            exact(
                name,
                "RNG offsets before probe",
                &offsets,
                &ints(&e["offsets_before_probe"]),
            );
            let actual = q.rng_mut().random_for_ids("tours", &ids, 2).unwrap();
            numeric(name, "post-step RNG probe", &actual, &floats(probe), true);
        } else {
            exact(
                name,
                "no tours channel",
                &[q.rng().channel("tours").is_none()],
                &[true],
            );
        }
    }
    let expected = match step {
        "initialize_tours" => (15, 15),
        "tour_scheduling_probabilistic" => (25, 17),
        _ => panic!("unexpected reference step {step}"),
    };
    assert_eq!(
        (successes, seen.len() - successes),
        expected,
        "incomplete reference cases for {step}"
    );
}

#[test]
fn initialize_tours_workflow_parity() {
    cases("initialize_tours");
}

#[test]
fn patch_tour_ids_core_parity() {
    let manifest = json(folder().join("manifest.json"));
    let mut count = 0;
    for case in manifest["cases"].as_array().unwrap() {
        if case["step"] != "initialize_tours" {
            continue;
        }
        let name = case["name"].as_str().unwrap();
        let dir = folder().join(name);
        let e = json(dir.join("expected.json"));
        let Some(expected) = e.get("patch_only") else {
            continue;
        };
        count += 1;
        let label = format!("{name}-direct-patch");
        let p = pipeline(&dir, &e, false);
        let input = read_table(&e["inputs"]["tours"], "tours");
        let result = tm_abm::steps::initialize_tours::patch_tour_ids(&p, &input);
        exact(
            &label,
            "patch success/rejection",
            &[result.is_ok()],
            &[expected["status"] == "ok"],
        );
        if let Ok(output) = result {
            compare_table(&label, &output, &expected["output"]);
        }
    }
    assert_eq!(count, 15, "direct pinned patch cases missing");
}

#[test]
fn probabilistic_tour_workflow_parity() {
    cases("tour_scheduling_probabilistic");
}

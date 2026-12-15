//! Spec coefficients against every `eval_coefficients` call in the trace:
//! the upstream spec file is read with `tm_expr::spec`, each cell evaluated
//! with the recorded coefficients, cast to float32, and all-zero rows
//! dropped. The kept rows and every float32 value must match exactly.

mod common;

use tm_core::table::Column;
use tm_expr::{simulate, spec};
use tm_parity::{Comparison, ledger, parquet};

#[test]
fn coefficients_match_activitysim() {
    let configs = tm_parity::fixtures::workspace_root()
        .join("reference/upstream/activitysim/activitysim/examples/prototype_mtc/configs");
    let root = tm_parity::fixtures::path(common::TRACE);
    let mut dirs: Vec<_> = std::fs::read_dir(&root)
        .expect("trace")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.join("index.json").exists())
        .collect();
    dirs.sort();
    let (mut calls, mut values, mut failures) = (0usize, 0usize, Vec::new());
    for dir in dirs {
        let index: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("index.json")).expect("index"))
                .expect("json");
        for call in index["calls"].as_array().expect("calls") {
            if call["kind"] != "eval_coefficients" {
                continue;
            }
            let Some(file) = call["spec_file"].as_str() else {
                continue;
            };
            calls += 1;
            let label = format!(
                "{} call {} ({file})",
                dir.file_name().expect("name").to_string_lossy(),
                call["id"]
            );
            let table = spec::read_csv(&configs.join(file)).expect("spec file");
            let mut model = spec::model_spec(&table).expect("model spec");
            // Segmented specs (one column per segment) pass ActivitySim one
            // column at a time; keep the columns the trace used, by name.
            let used =
                parquet::read_path(&dir.join(call["files"]["spec_used"].as_str().expect("file")));
            let used_alts: Vec<String> = used
                .names
                .iter()
                .filter(|n| {
                    !matches!(n.as_str(), "Expression" | "Label") && !n.starts_with("__index")
                })
                .cloned()
                .collect();
            if used_alts != model.alternatives {
                let pick: Vec<usize> = used_alts
                    .iter()
                    .map(|a| {
                        model
                            .alternatives
                            .iter()
                            .position(|m| m == a)
                            .expect("segment column in the spec")
                    })
                    .collect();
                model.alternatives = used_alts.clone();
                for r in &mut model.rows {
                    r.coefficients = pick.iter().map(|&p| r.coefficients[p].clone()).collect();
                }
            }
            let coef_frame = parquet::read_path(
                &dir.join(call["files"]["coefficients"].as_str().expect("file")),
            );
            let Column::Str(names) = coef_frame.column("name") else {
                panic!("names")
            };
            let vals = coef_frame.f64("value");
            let coefs: Vec<(String, f64)> = names
                .iter()
                .map(|n| n.clone().unwrap_or_default())
                .zip(vals)
                .collect();
            let (kept, mine) = match simulate::eval_coefficients(&model, &coefs) {
                Ok(x) => x,
                Err(e) => {
                    failures.push(format!("{label}: {e}"));
                    continue;
                }
            };
            let rows: Vec<usize> = kept.iter().map(|&k| model.rows[k].spec_row).collect();
            let want_rows: Vec<usize> = call["spec_rows"]
                .as_array()
                .expect("spec_rows")
                .iter()
                .map(|v| v.as_u64().expect("row") as usize)
                .collect();
            if rows != want_rows {
                failures.push(format!(
                    "{label}: kept rows {rows:?}, trace kept {want_rows:?}"
                ));
                continue;
            }
            let alts: Vec<&Column> = used
                .names
                .iter()
                .zip(&used.columns)
                .filter(|(n, _)| {
                    !matches!(n.as_str(), "Expression" | "Label") && !n.starts_with("__index")
                })
                .map(|(_, c)| c)
                .collect();
            if alts.len() != model.alternatives.len() {
                failures.push(format!(
                    "{label}: {} alternatives, trace has {}",
                    model.alternatives.len(),
                    alts.len()
                ));
                continue;
            }
            for (a, col) in alts.iter().enumerate() {
                let Column::F32(want) = col else {
                    failures.push(format!(
                        "{label}: trace coefficients are {}, not float32",
                        col.dtype()
                    ));
                    continue;
                };
                for (r, w) in want.iter().enumerate() {
                    values += 1;
                    if mine[r][a].to_bits() != w.to_bits() {
                        failures.push(format!(
                            "{label}: row {} alternative {a}: {} vs {w}",
                            rows[r], mine[r][a]
                        ));
                    }
                }
            }
        }
    }
    let cmp = Comparison {
        criterion: "exact (float32 bits, and the same rows kept)".into(),
        count: values,
        failures: failures.len(),
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: failures.first().map(|f| (0, f.clone(), String::new())),
    };
    for f in failures.iter().take(12) {
        println!("{f}");
    }
    println!(
        "{calls} eval_coefficients calls, {values} coefficients compared, {} failures",
        failures.len()
    );
    ledger::check(
        "ActivitySim 1.6.0",
        "Spec coefficients",
        "every eval_coefficients call in the prototype_mtc trace",
        &cmp,
        &format!("{calls} calls; spec files read with tm_expr::spec, cells evaluated with tm_expr"),
    );
}

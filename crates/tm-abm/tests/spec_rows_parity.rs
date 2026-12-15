//! For every recorded `eval_utilities`, `eval_interaction_utilities`, and
//! `assign_variables` call, the rows the Rust loader returns for that spec
//! file match the recorded rows, in order, as exact text.
//!
//! Simulate and interaction calls see the spec after rows were dropped (all
//! zero coefficients, or a segment column selection), so each recorded row
//! carries its file position (`spec_row`); the test looks that position up in
//! the Rust spec and requires the positions to increase. Annotation specs are
//! never filtered, so their rows must match one to one. Specs that
//! ActivitySim builds in code (cdap's household-size specs) have no file and
//! are counted, not compared.

mod common;

use common::{ASIM, compare_lines, pack_configs, step_index, trace_steps};
use serde_json::Value as Json;
use tm_abm::config::{AssignmentSpec, Config, Spec};
use tm_parity::ledger;

fn text(v: &Json) -> String {
    match v {
        Json::Null => "<none>".to_string(),
        Json::String(s) => s.clone(),
        other => format!("<{other}>"),
    }
}

#[test]
fn every_recorded_spec_row_matches_the_loader() {
    let config = Config::open(&[pack_configs()]).unwrap();
    let mut specs: Vec<(String, Spec)> = Vec::new();
    let mut assigns: Vec<(String, AssignmentSpec)> = Vec::new();

    let kinds = [
        "eval_utilities",
        "eval_interaction_utilities",
        "assign_variables",
    ];
    let mut lines: Vec<(Vec<String>, Vec<String>)> = vec![(Vec::new(), Vec::new()); 3];
    let mut calls = [0usize; 3];
    let mut built_in_code: Vec<String> = Vec::new();

    for step in trace_steps(true) {
        let index = step_index(&step);
        for call in index["calls"].as_array().unwrap() {
            let Some(k) = kinds.iter().position(|k| call["kind"] == *k) else {
                continue;
            };
            let id = call["id"].as_i64().unwrap();
            let rows = call["rows"].as_array().unwrap();
            let Some(file) = call["spec_file"].as_str() else {
                built_in_code.push(format!(
                    "{step} call {id} ({}, {} rows, label {})",
                    kinds[k],
                    rows.len(),
                    text(&call["label"])
                ));
                continue;
            };
            calls[k] += 1;
            let (act, exp) = &mut lines[k];
            if k == 2 {
                assert_eq!(
                    call["spec_match"], "exact",
                    "{step} call {id}: spec matched only by targets"
                );
                if !assigns.iter().any(|(f, _)| f == file) {
                    assigns.push((
                        file.to_string(),
                        config
                            .assignment_spec(file)
                            .unwrap_or_else(|e| panic!("{file}: {e}")),
                    ));
                }
                let spec = &assigns.iter().find(|(f, _)| f == file).unwrap().1;
                exp.push(format!("{step}\t{id}\t{file}\trows {}", rows.len()));
                act.push(format!("{step}\t{id}\t{file}\trows {}", spec.rows.len()));
                for (i, r) in rows.iter().enumerate() {
                    exp.push(format!(
                        "{step}\t{id}\t{i}\t{}\t{}",
                        text(&r["target"]),
                        text(&r["expression"])
                    ));
                    let got = spec
                        .rows
                        .get(i)
                        .map_or("<missing>\t<missing>".to_string(), |row| {
                            format!(
                                "{}\t{}",
                                row.target.as_deref().unwrap_or("<none>"),
                                row.expression.as_deref().unwrap_or("<none>")
                            )
                        });
                    act.push(format!("{step}\t{id}\t{i}\t{got}"));
                }
                continue;
            }
            if !specs.iter().any(|(f, _)| f == file) {
                specs.push((
                    file.to_string(),
                    config.spec(file).unwrap_or_else(|e| panic!("{file}: {e}")),
                ));
            }
            let spec = &specs.iter().find(|(f, _)| f == file).unwrap().1;
            let mut last: Option<i64> = None;
            for (i, r) in rows.iter().enumerate() {
                let pos = r["spec_row"]
                    .as_i64()
                    .unwrap_or_else(|| panic!("{step} call {id} row {i}: no file position"));
                let increasing = last.is_none_or(|l| pos > l);
                last = Some(pos);
                let mut want = format!(
                    "{step}\t{id}\t{i}\t{pos}\tincreasing\t{}\t{}",
                    text(&r["expression"]),
                    text(&r["label"])
                );
                if k == 1 {
                    want.push_str(&format!("\t{}", text(&r["target"])));
                }
                exp.push(want);
                let got = match spec.rows.iter().find(|row| row.file_row as i64 == pos) {
                    None => format!("{step}\t{id}\t{i}\t{pos}\t<no such row>"),
                    Some(row) => {
                        // Interaction specs without a Label column use the expression as the label.
                        let label = match (row.label_text(), k) {
                            (Some(l), _) => l,
                            (None, 1) => row.expression.clone(),
                            (None, _) => "<none>".to_string(),
                        };
                        let mut g = format!(
                            "{step}\t{id}\t{i}\t{pos}\t{}\t{}\t{label}",
                            if increasing {
                                "increasing"
                            } else {
                                "OUT OF ORDER"
                            },
                            row.expression
                        );
                        if k == 1 {
                            g.push_str(&format!("\t{}", row.temp_target().unwrap_or("<none>")));
                        }
                        g
                    }
                };
                act.push(got);
            }
        }
    }
    println!("specs built in code, not compared: {}", built_in_code.len());
    for b in &built_in_code {
        println!("  {b}");
    }
    let cases = [
        (
            "Spec rows, simulate",
            "every recorded eval_utilities call with a spec file",
        ),
        (
            "Spec rows, interaction",
            "every recorded eval_interaction_utilities call",
        ),
        (
            "Spec rows, annotation",
            "every recorded assign_variables call",
        ),
    ];
    for (k, (piece, case)) in cases.iter().enumerate() {
        let note = if k == 0 {
            format!(
                "{} calls; expression (uniquified), label, file position, order; {} calls on specs built in code skipped",
                calls[k],
                built_in_code.len()
            )
        } else if k == 1 {
            format!(
                "{} calls; expression, label, temporary target, file position, order",
                calls[k]
            )
        } else {
            format!(
                "{} calls; target and expression after strip, one row per file row",
                calls[k]
            )
        };
        ledger::check(
            ASIM,
            piece,
            case,
            &compare_lines(&lines[k].0, &lines[k].1),
            &note,
        );
    }
}

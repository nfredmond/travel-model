//! Every `eval_coefficients` call the trace recorded, reproduced from the
//! pack's own files: the coefficient values that went in, and the float32
//! matrix, row labels, and column labels that came out.
//!
//! The trace records each call's coefficient mapping and the spec as used.
//! The test reads every coefficients file and coefficient template the pack's
//! model settings name, builds each candidate mapping (a file, or a template
//! segment mapped through its file), and requires the recorded mapping to be
//! one of them exactly: same names, same order, same float64 bits. That
//! candidate then drives the Rust `eval_coefficients` on the recorded spec
//! file. Which segment a call used is found this way, by matching, because
//! the trace does not name it; a wrong reader or template mapping matches no
//! candidate and fails.

mod common;

use common::{ASIM, compare_lines, pack_configs, step_index, trace_steps};
use tm_abm::config::{CoefficientTemplate, Coefficients, Config, Spec};
use tm_abm::yaml::Value;
use tm_core::table::Column;
use tm_parity::{compare_f64_bitwise, ledger, parquet};

struct Candidate {
    label: String,
    coefs: Coefficients,
}

/// Every coefficient mapping the pack's settings can produce.
fn candidates(config: &Config) -> Vec<Candidate> {
    fn walk(v: &Value, file: &str, config: &Config, out: &mut Vec<Candidate>) {
        match v {
            Value::Map(m) => {
                for (k, val) in m.iter() {
                    let (Some(k), Some(name)) = (k.as_str(), val.as_str()) else {
                        continue;
                    };
                    // read_model_coefficients reads only the COEFFICIENTS setting;
                    // cdap's INTERACTION_COEFFICIENTS file has another layout.
                    if k == "COEFFICIENTS" && name.ends_with(".csv") {
                        if config.dirs().find(name).is_none() {
                            // trip_scheduling.yaml names trip_scheduling_coefficients.csv, which the
                            // example does not ship and abm/models/trip_scheduling.py never reads.
                            println!("{file}: COEFFICIENTS names {name}, which is not in the pack");
                            continue;
                        }
                        let coefs = config
                            .coefficients(name)
                            .unwrap_or_else(|e| panic!("{file} {k}: {e}"));
                        out.push(Candidate {
                            label: format!("{file}: {name}"),
                            coefs: coefs.clone(),
                        });
                        if let Some(t) = m.get("COEFFICIENT_TEMPLATE").and_then(|t| t.as_str()) {
                            let template: CoefficientTemplate = config
                                .coefficient_template(t)
                                .unwrap_or_else(|e| panic!("{file}: {e}"));
                            for seg in &template.segments {
                                let c = template
                                    .segment_coefficients(&coefs, seg)
                                    .unwrap_or_else(|e| panic!("{file}: {e}"));
                                out.push(Candidate {
                                    label: format!("{file}: {t} segment {seg}"),
                                    coefs: c,
                                });
                            }
                        }
                    }
                }
                for (_, val) in m.iter() {
                    walk(val, file, config, out);
                }
            }
            Value::Seq(items) => items.iter().for_each(|i| walk(i, file, config, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    let mut files: Vec<String> = std::fs::read_dir(pack_configs())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".yaml"))
        .collect();
    files.sort();
    for f in files {
        let s = config
            .model_settings(&f)
            .unwrap_or_else(|e| panic!("{f}: {e}"));
        walk(&Value::Map(s.values), &f, config, &mut out);
    }
    out
}

fn coef_lines(names: &[String], values: &[f64]) -> Vec<String> {
    names
        .iter()
        .zip(values)
        .map(|(n, v)| format!("{n}\t{:016x}", v.to_bits()))
        .collect()
}

fn str_col(c: &Column) -> Vec<String> {
    match c {
        Column::Str(v) => v
            .iter()
            .map(|s| s.clone().unwrap_or_else(|| "<NaN>".into()))
            .collect(),
        other => panic!("expected a string column, found {}", other.dtype()),
    }
}

#[test]
fn every_recorded_coefficient_cast_is_reproduced() {
    let config = Config::open(&[pack_configs()]).unwrap();
    let cands = candidates(&config);
    assert!(
        cands.len() > 40,
        "only {} candidate coefficient mappings found",
        cands.len()
    );

    let mut in_lines = (Vec::new(), Vec::new());
    let mut label_lines = (Vec::new(), Vec::new());
    let mut values = (Vec::new(), Vec::new());
    let mut calls = 0;
    let mut by_folder = Vec::new();
    let mut unmatched = Vec::new();
    let mut sources: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for step in trace_steps(true) {
        let index = step_index(&step);
        let mut n_step = 0;
        for call in index["calls"].as_array().unwrap() {
            if call["kind"] != "eval_coefficients" {
                continue;
            }
            calls += 1;
            n_step += 1;
            let id = call["id"].as_i64().unwrap();
            let spec_file = call["spec_file"]
                .as_str()
                .unwrap_or_else(|| panic!("{step} call {id}: no spec file recorded"));
            let base = format!("prototype_mtc/trace/{step}");

            // Coefficients that went in.
            let rec = parquet::read(&format!(
                "{base}/{}",
                call["files"]["coefficients"].as_str().unwrap()
            ));
            let rec_names = str_col(rec.column("name"));
            let rec_values = rec.f64("value");
            let want = coef_lines(&rec_names, &rec_values);
            let matched = cands
                .iter()
                .find(|c| coef_lines(&c.coefs.names, &c.coefs.values) == want);
            let Some(cand) = matched else {
                unmatched.push(format!("{step} call {id} ({spec_file})"));
                in_lines
                    .0
                    .push(format!("{step}\t{id}\tno candidate matches"));
                in_lines
                    .1
                    .push(format!("{step}\t{id}\trecorded {} names", rec_names.len()));
                continue;
            };
            *sources.entry(cand.label.clone()).or_default() += 1;
            in_lines
                .0
                .extend(want.iter().map(|l| format!("{step}\t{id}\t{l}")));
            in_lines
                .1
                .extend(want.iter().map(|l| format!("{step}\t{id}\t{l}")));

            // The spec as used and the float32 matrix that came out.
            let used = parquet::read(&format!(
                "{base}/{}",
                call["files"]["spec_used"].as_str().unwrap()
            ));
            let alt_cols: Vec<String> = used
                .names
                .iter()
                .filter(|n| *n != "Expression" && *n != "Label")
                .cloned()
                .collect();
            let spec: Spec = config
                .spec(spec_file)
                .unwrap_or_else(|e| panic!("{spec_file}: {e}"));
            let spec = if spec.columns == alt_cols {
                spec
            } else {
                let names: Vec<&str> = alt_cols.iter().map(String::as_str).collect();
                spec.select_columns(&names)
                    .unwrap_or_else(|e| panic!("{step} call {id}: {e}"))
            };
            let m = spec
                .eval_coefficients(&cand.coefs, false)
                .unwrap_or_else(|e| panic!("{step} call {id}: {e}"));

            let exprs = str_col(used.column("Expression"));
            let labels: Vec<String> = if used.has("Label") {
                str_col(used.column("Label"))
            } else {
                vec!["<none>".into(); exprs.len()]
            };
            let spec_rows: Vec<String> = call["spec_rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.to_string())
                .collect();
            for (k, ((e, l), r)) in exprs.iter().zip(&labels).zip(&spec_rows).enumerate() {
                label_lines
                    .1
                    .push(format!("{step}\t{id}\trow {k}\t{r}\t{e}\t{l}"));
            }
            for (k, row) in m.rows.iter().enumerate() {
                let l = row.label_text().unwrap_or_else(|| "<none>".into());
                label_lines.0.push(format!(
                    "{step}\t{id}\trow {k}\t{}\t{}\t{l}",
                    row.file_row, row.expression
                ));
            }
            label_lines
                .0
                .push(format!("{step}\t{id}\tcolumns {:?}", m.columns));
            label_lines
                .1
                .push(format!("{step}\t{id}\tcolumns {alt_cols:?}"));

            if m.rows.len() == exprs.len() && m.columns == alt_cols {
                for (j, c) in alt_cols.iter().enumerate() {
                    let rec_col = match used.column(c) {
                        Column::F32(v) => v.iter().map(|&x| f64::from(x)).collect::<Vec<_>>(),
                        other => panic!(
                            "{step} call {id}: column {c} is {}, not float32",
                            other.dtype()
                        ),
                    };
                    values.1.extend(rec_col);
                    values
                        .0
                        .extend(m.values.iter().map(|row| f64::from(row[j])));
                }
            }
        }
        by_folder.push((step, n_step));
    }
    let outside = by_folder
        .iter()
        .find(|(s, _)| s == "00_outside_steps")
        .map_or(0, |x| x.1);
    let folders_with_calls = by_folder
        .iter()
        .filter(|(s, n)| *n > 0 && s != "00_outside_steps")
        .count();
    println!(
        "eval_coefficients calls: {calls} ({outside} at startup in 00_outside_steps; the rest in {folders_with_calls} step folders)"
    );
    println!(
        "candidate coefficient mappings from the pack: {}",
        cands.len()
    );
    for (label, n) in &sources {
        println!("  {n:>3} calls matched {label}");
    }
    assert!(
        unmatched.is_empty(),
        "recorded coefficient mappings with no match in the pack: {unmatched:?}"
    );

    let note = format!(
        "{calls} calls ({outside} at startup, the rest in {folders_with_calls} step folders)"
    );
    ledger::check(
        ASIM,
        "Coefficient values going into eval_coefficients",
        "every recorded call, matched to a pack coefficients file or template segment",
        &compare_lines(&in_lines.0, &in_lines.1),
        &format!("names, order, and float64 bits exact; pandas precise_xstrtod parsing; {note}"),
    );
    ledger::check(
        ASIM,
        "Coefficient matrix row and column labels",
        "every recorded eval_coefficients call",
        &compare_lines(&label_lines.0, &label_lines.1),
        &format!(
            "file row, uniquified expression, label, and column order after the all-zero row drop; {note}"
        ),
    );
    ledger::check(
        ASIM,
        "Coefficient matrix values (float32 cast)",
        "every recorded eval_coefficients call",
        &compare_f64_bitwise(&values.0, &values.1),
        &format!("float32 bit patterns, core/simulate.py:550; {note}"),
    );
}

/// A nest as one line per node: depth, name, coefficient bits, leaves.
fn nest_lines(n: &tm_abm::config::Nest, depth: usize, out: &mut Vec<String>) {
    use tm_abm::config::NestNode;
    out.push(format!(
        "{depth}\t{}\t{:016x}",
        n.name,
        n.coefficient.to_bits()
    ));
    for a in &n.alternatives {
        match a {
            NestNode::Alternative(s) => out.push(format!("{}\tleaf {s}", depth + 1)),
            NestNode::Nest(c) => nest_lines(c, depth + 1, out),
        }
    }
}

/// The same lines from a recorded `LogitNestSpec.model_dump()`.
fn recorded_nest_lines(v: &serde_json::Value, depth: usize, out: &mut Vec<String>) {
    let c = v["coefficient"]
        .as_f64()
        .expect("evaluated nest coefficient");
    out.push(format!(
        "{depth}\t{}\t{:016x}",
        v["name"].as_str().unwrap(),
        c.to_bits()
    ));
    for a in v["alternatives"].as_array().unwrap() {
        match a {
            serde_json::Value::String(s) => out.push(format!("{}\tleaf {s}", depth + 1)),
            _ => recorded_nest_lines(a, depth + 1, out),
        }
    }
}

#[test]
fn every_recorded_nest_structure_is_reproduced() {
    let config = Config::open(&[pack_configs()]).unwrap();
    // Every nest the pack can produce: each mode choice model's NESTS under
    // each segment's coefficients.
    let mut cands: Vec<(String, Vec<String>)> = Vec::new();
    for file in ["tour_mode_choice.yaml", "trip_mode_choice.yaml"] {
        let logit =
            tm_abm::config::LogitSettings::from_settings(&config.model_settings(file).unwrap())
                .unwrap();
        let template = config
            .coefficient_template(logit.coefficient_template.as_ref().unwrap())
            .unwrap();
        for seg in &template.segments {
            let coefs = config.segment_coefficients(&logit, seg).unwrap();
            let nest = config
                .nests(&logit, &coefs)
                .unwrap()
                .expect("NL model has nests");
            let mut lines = Vec::new();
            nest_lines(&nest, 0, &mut lines);
            cands.push((format!("{file} {seg}"), lines));
        }
    }
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let mut calls = 0;
    for step in trace_steps(true) {
        for call in step_index(&step)["calls"].as_array().unwrap() {
            let Some(spec) = call.get("nest_spec") else {
                continue;
            };
            calls += 1;
            let id = call["id"].as_i64().unwrap();
            let mut want = Vec::new();
            recorded_nest_lines(spec, 0, &mut want);
            let got = cands.iter().find(|(_, l)| *l == want).map_or_else(
                || vec!["no pack nest matches".to_string()],
                |(_, l)| l.clone(),
            );
            expected.extend(want.iter().map(|l| format!("{step}\t{id}\t{l}")));
            actual.extend(got.iter().map(|l| format!("{step}\t{id}\t{l}")));
        }
    }
    println!("nested logit calls with a recorded nest structure: {calls}");
    ledger::check(
        ASIM,
        "Nest structure and nest coefficients",
        "every recorded nested_exp_utilities call",
        &compare_lines(&actual, &expected),
        &format!(
            "{calls} calls; names, order, leaves, coefficients as float64 bits (not cast to float32), matched to a mode choice model and segment"
        ),
    );
}

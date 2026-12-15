//! Every expression cell in every spec CSV under the upstream
//! `prototype_mtc/configs` folder must parse.
//!
//! Annotation rows and `@` rows parse in the Python dialect, other simulate
//! and interaction rows in the pandas dialect, and `_name@expr` rows (the
//! interaction temporaries) parse their right side in the Python dialect.
//! String arguments of `.query(...)` calls parse in the pandas dialect.
//! Coefficient cells that are not plain numbers parse in the Python dialect.

use std::path::{Path, PathBuf};

use tm_expr::ast::{Expr, ExprKind};
use tm_expr::spec::{self, RowForm};
use tm_expr::{Dialect, parse};

fn configs_dir() -> PathBuf {
    let p = tm_parity::fixtures::workspace_root()
        .join("reference/upstream/activitysim/activitysim/examples/prototype_mtc/configs");
    assert!(
        p.exists(),
        "missing upstream ActivitySim clone at {}; run `python reference/setup.py`",
        p.display()
    );
    p
}

fn csv_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
        .map(|e| e.expect("directory entry").path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            csv_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "csv") {
            out.push(p);
        }
    }
}

/// String arguments of `.query(...)` calls anywhere in the tree.
fn query_strings(e: &Expr, out: &mut Vec<String>) {
    match &e.kind {
        ExprKind::Call { func, args, kwargs } => {
            // `.query('...')`, and the first string argument of the `_UPPER`
            // helper lambdas that pass it on to `.query` (for example
            // `_PERSON_COUNT('16 <= age', persons, households)`).
            let is_query = match &func.kind {
                ExprKind::Attribute(_, name) => name == "query",
                ExprKind::Name(n) => {
                    n.starts_with('_') && n.chars().any(|c| c.is_ascii_uppercase())
                }
                _ => false,
            };
            if is_query && let Some(ExprKind::Str(s)) = args.first().map(|a| &a.kind) {
                out.push(s.clone());
            }
            query_strings(func, out);
            for a in args {
                query_strings(a, out);
            }
            for (_, a) in kwargs {
                query_strings(a, out);
            }
        }
        ExprKind::Attribute(x, _) | ExprKind::Unary(_, x) => query_strings(x, out),
        ExprKind::Subscript(a, b) | ExprKind::Binary(_, a, b) => {
            query_strings(a, out);
            query_strings(b, out);
        }
        ExprKind::Compare(a, rest) => {
            query_strings(a, out);
            for (_, b) in rest {
                query_strings(b, out);
            }
        }
        ExprKind::BoolOp(_, v) | ExprKind::List(v) | ExprKind::Tuple(v) => {
            for x in v {
                query_strings(x, out);
            }
        }
        ExprKind::IfExp { test, body, orelse } => {
            query_strings(test, out);
            query_strings(body, out);
            query_strings(orelse, out);
        }
        ExprKind::Lambda { body, .. } => query_strings(body, out),
        ExprKind::Dict(items) => {
            for (k, v) in items {
                query_strings(k, out);
                query_strings(v, out);
            }
        }
        ExprKind::DictComp {
            key,
            value,
            generators,
        } => {
            query_strings(key, out);
            query_strings(value, out);
            for g in generators {
                query_strings(&g.iter, out);
            }
        }
        ExprKind::ListComp {
            element,
            generators,
        } => {
            query_strings(element, out);
            for g in generators {
                query_strings(&g.iter, out);
            }
        }
        _ => {}
    }
}

#[test]
fn every_prototype_mtc_expression_parses() {
    let dir = configs_dir();
    let mut files = Vec::new();
    csv_files(&dir, &mut files);
    let mut spec_files = 0;
    let (mut python, mut pandas, mut queries, mut coefficients) = (0usize, 0usize, 0usize, 0usize);
    let mut failures = Vec::new();
    for f in &files {
        let table = spec::read_csv(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let name = f.strip_prefix(&dir).unwrap_or(f).display().to_string();
        let Some(ecol) = table.column_position("Expression") else {
            continue;
        };
        spec_files += 1;
        let is_assign = table.column_position("Target").is_some();
        let skip_cols: Vec<usize> = ["Label", "Description", "Expression", "Target"]
            .iter()
            .filter_map(|c| table.column_position(c))
            .collect();
        for (row, cells) in table.rows.iter().enumerate() {
            let Some(text) = cells.get(ecol).and_then(|c| c.as_deref()) else {
                continue;
            };
            let text = text.trim();
            let (src, dialect) = if is_assign {
                (text, Dialect::Python)
            } else {
                match spec::row_form(text, true) {
                    RowForm::Python(s) => (s, Dialect::Python),
                    RowForm::Temp { expression, .. } => (expression, Dialect::Python),
                    RowForm::Pandas(s) => (s, Dialect::Pandas),
                }
            };
            match parse(src, dialect) {
                Ok(e) => {
                    match dialect {
                        Dialect::Python => python += 1,
                        Dialect::Pandas => pandas += 1,
                    }
                    let mut qs = Vec::new();
                    query_strings(&e, &mut qs);
                    for q in qs {
                        queries += 1;
                        if let Err(err) = parse(&q, Dialect::Pandas) {
                            failures.push(format!("{name} row {row} query '{q}': {err}"));
                        }
                    }
                }
                Err(err) => failures.push(format!("{name} row {row} ({dialect:?}) '{src}': {err}")),
            }
            if !is_assign {
                for (c, cell) in cells.iter().enumerate() {
                    if skip_cols.contains(&c) {
                        continue;
                    }
                    let Some(cell) = cell.as_deref().map(str::trim) else {
                        continue;
                    };
                    if cell.parse::<f64>().is_ok() {
                        continue;
                    }
                    coefficients += 1;
                    if let Err(err) = parse(cell, Dialect::Python) {
                        failures.push(format!("{name} row {row} coefficient '{cell}': {err}"));
                    }
                }
            }
        }
    }
    println!(
        "parsed {} expression cells in {spec_files} spec files ({python} Python dialect, {pandas} pandas dialect), \
         {queries} query strings, and {coefficients} coefficient cells",
        python + pandas
    );
    assert!(
        failures.is_empty(),
        "{} cells did not parse:\n{}",
        failures.len(),
        failures.join("\n")
    );
    // The census in docs/plan.md counted 2,906 expressions in 67 files; this
    // count includes the legacy folder and every row, so it must be at least that.
    assert!(
        python + pandas >= 2_906,
        "only {} expressions found",
        python + pandas
    );
}

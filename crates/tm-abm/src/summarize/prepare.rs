//! Private-copy preparation, mirroring ActivitySim 1.6.0 summarize.py:287-384
//! and wrap_skims:17-58. ActivitySim contributors, BSD-3-Clause.
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::{Value as ExprValue, value::Frame};

use super::{Cell, SummaryTable as Data, classify, operations};
use crate::config::ModelSettings;
use crate::host::skim_wrapper;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{assign_in_place, assignment_rows, compute_rows};
use crate::yaml::{Mapping, Value};
use crate::{Error, Result};

const INPUTS: [&str; 7] = [
    "persons",
    "persons_merged",
    "households",
    "households_merged",
    "trips",
    "tours_merged",
    "land_use",
];
const LOCALS: [&str; 9] = [
    "persons",
    "persons_merged",
    "households",
    "households_merged",
    "trips",
    "trips_merged",
    "tours",
    "tours_merged",
    "land_use",
];

fn map<'a>(v: &'a Value, context: &str) -> Result<&'a Mapping> {
    v.as_map()
        .ok_or_else(|| Error::new(format!("summarize.yaml: {context} must be a mapping")))
}
fn text(m: &Mapping, key: &str) -> Result<String> {
    m.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::new(format!("summarize.yaml: {key} must be a string")))
}
fn scalar(v: &Value) -> Result<Cell> {
    match v {
        Value::Int(i) => Ok(Cell::Int(*i)),
        Value::Float(x) if x.is_finite() => Ok(Cell::Float(*x)),
        Value::Str(s) => Ok(Cell::Text(s.clone())),
        Value::Bool(b) => Ok(Cell::Bool(*b)),
        Value::Null => Ok(Cell::Null),
        _ => Err(Error::new(
            "summarize.yaml: unsupported classification scalar",
        )),
    }
}
fn number(m: &Mapping, key: &str) -> Result<f64> {
    let x = scalar(
        m.get(key)
            .ok_or_else(|| Error::new(format!("summarize.yaml: missing {key}")))?,
    )?
    .number()?;
    if !x.is_finite() {
        return Err(Error::new(format!("summarize.yaml: {key} must be finite")));
    }
    Ok(x)
}
fn bins(m: &Mapping) -> Result<usize> {
    match m.get("bins") {
        Some(Value::Int(n)) if (1..=10000).contains(n) => Ok(*n as usize),
        _ => Err(Error::new(
            "summarize.yaml: bins must be an integer in 1..10000",
        )),
    }
}
fn list(m: &Mapping, key: &str) -> Result<Vec<Cell>> {
    let values = m
        .get(key)
        .and_then(Value::as_seq)
        .ok_or_else(|| Error::new(format!("summarize.yaml: {key} must be a list")))?;
    if values.len() > 100001 {
        return Err(Error::new("summarize.yaml: excessive classification list"));
    }
    values.iter().map(scalar).collect()
}
fn keys(m: &Mapping, allowed: &[&str]) -> Result<()> {
    for (k, _) in m.iter() {
        if !k.as_str().is_some_and(|s| allowed.contains(&s)) {
            return Err(Error::new(format!(
                "summarize.yaml: unsupported preparation setting {k:?}"
            )));
        }
    }
    Ok(())
}

pub(super) fn validate(settings: &ModelSettings) -> Result<()> {
    let mut allowed = LOCALS.to_vec();
    allowed.extend([
        "SPECIFICATION",
        "OUTPUT",
        "EXPORT_PIPELINE_TABLES",
        "preprocessor",
    ]);
    keys(&settings.values, &allowed)?;
    if let Some(v) = settings.get("preprocessor").filter(|v| !v.is_null()) {
        keys(map(v, "preprocessor")?, &["DF", "SPEC", "TABLES"])?;
    }
    for name in LOCALS {
        let Some(meta) = settings.get(name) else {
            continue;
        };
        let meta = map(meta, name)?;
        keys(meta, &["AGGREGATE", "BIN"])?;
        for kind in ["AGGREGATE", "BIN"] {
            let Some(v) = meta.get(kind).filter(|v| !v.is_null()) else {
                continue;
            };
            let items = v
                .as_seq()
                .ok_or_else(|| Error::new(format!("{name}.{kind} must be a list")))?;
            if items.len() > 1000 {
                return Err(Error::new("summarize.yaml: excessive classification rules"));
            }
            for item in items {
                let item = map(item, kind)?;
                if kind == "AGGREGATE" {
                    keys(item, &["column", "label", "map"])?;
                } else {
                    let ty = text(item, "type")?;
                    let params: &[&str] = match ty.as_str() {
                        "manual_breaks" => &["column", "label", "type", "bin_breaks", "bin_labels"],
                        "quantiles" | "equal_intervals" => {
                            &["column", "label", "type", "bins", "label_format"]
                        }
                        "spaced_intervals" => &[
                            "column",
                            "label",
                            "type",
                            "lower_bound",
                            "interval",
                            "label_format",
                        ],
                        _ => {
                            return Err(Error::new(format!(
                                "unsupported summary classification type {ty:?}"
                            )));
                        }
                    };
                    keys(item, params)?;
                }
            }
        }
    }
    Ok(())
}

// The existing expression engine takes core tables. No numeric ID is converted
// to float; ambiguous/mixed object columns stop instead of guessing a dtype.
fn core(name: &str, d: &Data) -> Result<Table> {
    d.validate()?;
    if d.series || d.index_names.len() != 1 {
        return Err(Error::new(
            "summary preprocessor needs a single integer index",
        ));
    }
    let ids = d
        .index
        .iter()
        .map(|k| match k[0] {
            Cell::Int(i) => Ok(i),
            _ => Err(Error::new("summary preprocessor needs integer IDs")),
        })
        .collect::<Result<Vec<_>>>()?;
    let mut t = Table::new(name, d.index_names[0].as_deref().unwrap_or(""), ids);
    for (j, n) in d.columns.iter().enumerate() {
        let Cell::Text(n) = n else {
            return Err(Error::new("summary preprocessor needs text columns"));
        };
        let cells = d.rows.iter().map(|r| &r[j]).collect::<Vec<_>>();
        let c = if let Some(levels) = d.categories.get(&j) {
            let categories = levels
                .iter()
                .map(|c| match c {
                    Cell::Text(s) => Ok(s.clone()),
                    _ => Err(Error::new("summary preprocessor needs text categories")),
                })
                .collect::<Result<Vec<_>>>()?;
            Column::Cat {
                codes: cells
                    .iter()
                    .map(|c| levels.iter().position(|v| v == *c).map_or(-1, |i| i as i32))
                    .collect(),
                categories,
                ordered: true,
            }
        } else if cells.iter().all(|c| matches!(c, Cell::Int(_))) {
            Column::I64(
                cells
                    .iter()
                    .map(|c| {
                        if let Cell::Int(i) = c {
                            *i
                        } else {
                            unreachable!()
                        }
                    })
                    .collect(),
            )
        } else if cells.iter().all(|c| matches!(c, Cell::Bool(_))) {
            Column::Bool(
                cells
                    .iter()
                    .map(|c| matches!(c, Cell::Bool(true)))
                    .collect(),
            )
        } else if cells
            .iter()
            .all(|c| matches!(c, Cell::Text(_) | Cell::Null))
            && cells.iter().any(|c| matches!(c, Cell::Text(_)))
        {
            Column::Str(
                cells
                    .iter()
                    .map(|c| {
                        if let Cell::Text(s) = c {
                            Some(s.clone())
                        } else {
                            None
                        }
                    })
                    .collect(),
            )
        } else if cells
            .iter()
            .all(|c| matches!(c, Cell::Int(_) | Cell::Float(_) | Cell::Null))
        {
            if cells
                .iter()
                .any(|c| matches!(c, Cell::Int(i) if i.unsigned_abs() > (1u64 << 53)))
            {
                return Err(Error::new(
                    "summary preprocessor refuses lossy integer promotion",
                ));
            }
            Column::F64(cells.iter().map(|c| c.number()).collect::<Result<_>>()?)
        } else {
            return Err(Error::new(format!(
                "summary preprocessor unsupported mixed column {n}"
            )));
        };
        t.set(n, c)?;
    }
    Ok(t)
}

fn assign(d: &mut Data, label: &str, value: Data) -> Result<()> {
    if !value.series {
        return Err(Error::new("classification must return a Series"));
    }
    let values = if d.index == value.index {
        value.rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>()
    } else {
        let mut lookup = BTreeMap::new();
        for (k, r) in value.index.iter().zip(&value.rows) {
            if lookup
                .insert(operations::Key(k.clone()), r[0].clone())
                .is_some()
            {
                return Err(Error::new(
                    "summary classification cannot realign duplicate indexes",
                ));
            }
        }
        d.index
            .iter()
            .map(|k| {
                lookup
                    .get(&operations::Key(k.clone()))
                    .cloned()
                    .unwrap_or(Cell::Null)
            })
            .collect()
    };
    let key = Cell::Text(label.into());
    let j = if let Some(j) = d.columns.iter().position(|c| c == &key) {
        j
    } else {
        d.columns.push(key);
        for r in &mut d.rows {
            r.push(Cell::Null);
        }
        d.columns.len() - 1
    };
    for (r, c) in d.rows.iter_mut().zip(values) {
        r[j] = c;
    }
    d.categories.remove(&j);
    if let Some(levels) = value.categories.get(&0) {
        d.categories.insert(j, levels.clone());
    }
    Ok(())
}

fn metadata(d: &mut Data, meta: &Mapping) -> Result<()> {
    if let Some(items) = meta.get("AGGREGATE").and_then(Value::as_seq) {
        for item in items {
            let item = map(item, "AGGREGATE")?;
            let column = text(item, "column")?;
            let label = text(item, "label")?;
            let mapping = map(
                item.get("map")
                    .ok_or_else(|| Error::new("aggregate needs map"))?,
                "map",
            )?;
            let pairs = mapping
                .iter()
                .map(|(k, v)| Ok((scalar(k)?, scalar(v)?)))
                .collect::<Result<Vec<_>>>()?;
            let j = d.position(&Cell::Text(column))?;
            // Categorical.map retains categories for a complete one-to-one
            // map. A many-to-one or partial map yields ordinary values, as
            // required for the donor's mode aggregations (summarize.py:304).
            if pairs.len() > 10000
                || pairs.iter().any(|(k, v)| {
                    !matches!(k, Cell::Text(_) | Cell::Null)
                        || !matches!(v, Cell::Text(_) | Cell::Null)
                })
                || d.rows
                    .iter()
                    .any(|r| !matches!(r[j], Cell::Text(_) | Cell::Null))
            {
                return Err(Error::new(
                    "unsupported summary aggregate input, expected strings and at most 10000 string map entries",
                ));
            }
            if let Some(levels) = d.categories.get(&j) {
                let mut seen = std::collections::BTreeSet::new();
                if levels.iter().all(|level| {
                    pairs
                        .iter()
                        .find(|(k, _)| k == level)
                        .is_some_and(|(_, v)| matches!(v, Cell::Text(s) if seen.insert(s)))
                }) {
                    return Err(Error::new(
                        "unsupported summary aggregate input, one-to-one categorical map with fillna",
                    ));
                }
            }
            let values = d
                .rows
                .iter()
                .map(|r| {
                    pairs
                        .iter()
                        .find(|(k, _)| k == &r[j])
                        .map(|(_, v)| v)
                        .filter(|v| !v.missing())
                        .cloned()
                        .unwrap_or_else(|| r[j].clone())
                })
                .collect();
            let value = operations::series(d.index.clone(), d.index_names.clone(), values, None);
            assign(d, &label, value)?;
        }
    }
    if let Some(items) = meta.get("BIN").and_then(Value::as_seq) {
        for item in items {
            let item = map(item, "BIN")?;
            let column = text(item, "column")?;
            let label = text(item, "label")?;
            let data = operations::select(d, &[Cell::Text(column)], true)?;
            let ty = text(item, "type")?;
            let format = || text(item, "label_format");
            let value = match ty.as_str() {
                "manual_breaks" => {
                    let breaks = list(item, "bin_breaks")?
                        .iter()
                        .map(Cell::number)
                        .collect::<Result<Vec<_>>>()?;
                    let labels = list(item, "bin_labels")?;
                    classify::cut(&data, &breaks, Some(&labels), classify::DEFAULT)?
                }
                "quantiles" => classify::quantiles(&data, bins(item)?, &format()?)?,
                "equal_intervals" => classify::equal(&data, bins(item)?, &format()?)?,
                "spaced_intervals" => {
                    let lower = if item.get("lower_bound").and_then(Value::as_str) == Some("min") {
                        classify::minimum(&data)?
                    } else {
                        number(item, "lower_bound")?
                    };
                    classify::spaced(&data, lower, number(item, "interval")?, &format()?)?
                }
                _ => return Err(Error::new("unsupported summary classification")),
            };
            assign(d, &label, value)?;
        }
    }
    Ok(())
}

pub(super) fn tables(p: &mut Pipeline, settings: &ModelSettings) -> Result<BTreeMap<String, Data>> {
    validate(settings)?;
    let mut tables = BTreeMap::new();
    for name in INPUTS {
        // Merged tables are transient ActivitySim broadcasts. Rebuild them
        // at this checkpoint unless the caller supplied a prepared table.
        let input = match name {
            "persons_merged" if !p.has_table(name) => crate::steps::tables::persons_merged(p)?,
            "households_merged" if !p.has_table(name) => {
                crate::steps::tables::households_merged(p)?
            }
            "tours_merged" if !p.has_table(name) => {
                crate::steps::trip_destination::tours_merged(p)?
            }
            _ => p.dataframe(name)?,
        };
        tables.insert(name.to_string(), Data::from_table(&input)?);
    }
    tables.insert("tours".into(), tables["tours_merged"].clone());
    let mut merged = operations::merge_trips(&tables["trips"], &tables["tours_merged"])?;
    for (source, target) in [
        ("start", "start_tour_period"),
        ("end", "end_tour_period"),
        ("depart", "trip_period"),
    ] {
        let j = merged.position(&Cell::Text(source.into()))?;
        let values = merged
            .rows
            .iter()
            .map(|r| r[j].number())
            .collect::<Result<Vec<_>>>()?;
        let labels = p
            .time_periods()
            .label_series(&values)
            .into_iter()
            .map(|s| Cell::Text(s.unwrap_or("nan").into()))
            .collect();
        let value = operations::series(
            merged.index.clone(),
            merged.index_names.clone(),
            labels,
            None,
        );
        assign(&mut merged, target, value)?;
    }
    if let Some(pre) = settings.preprocessor("preprocessor")? {
        let rows = assignment_rows(p, &pre.spec).map_err(|e| {
            e.context("summarize.yaml: unsupported preparation setting or preprocessor input")
        })?;
        if rows.len() > 1000 {
            return Err(Error::new("summary preprocessor exceeds 1000 assignments"));
        }
        let mut references = BTreeSet::new();
        for row in &rows {
            let ast = super::engine::checked_expression(&row.expression)
                .map_err(|e| e.context(format!("{} row {}", pre.spec, row.spec_row)))?;
            check_preprocessor(&ast, &mut references)?;
        }
        let mut df = core("trips_merged", &merged)?;
        // The donor refers to the merged trip frame under a second name.
        // Share it, then release all input frames before materializing the
        // annotated result. Do not copy unrelated population tables.
        drop(merged);
        let input = Rc::new(Frame::from_table(&df));
        let mut locals = vec![("trips_merged".to_string(), ExprValue::Frame(input.clone()))];
        for (n, d) in &tables {
            if references.contains(n) {
                locals.push((
                    n.clone(),
                    ExprValue::Frame(Rc::new(Frame::from_table(&core(n, d)?))),
                ));
            }
        }
        for (name, orig, dest, period) in [
            (
                "tour_odt_skims",
                "origin_tour",
                "destination_tour",
                Some("start_tour_period"),
            ),
            (
                "tour_dot_skims",
                "destination_tour",
                "origin_tour",
                Some("end_tour_period"),
            ),
            (
                "trip_odt_skims",
                "origin_trip",
                "destination_trip",
                Some("trip_period"),
            ),
            ("tour_od_skims", "origin_tour", "destination_tour", None),
            ("trip_od_skims", "origin_trip", "destination_trip", None),
        ] {
            locals.push((name.into(), skim_wrapper(orig, dest, period, None)));
        }
        let results = compute_rows(p, input, &pre, &locals, rows).map_err(|e| {
            e.context("summarize.yaml: unsupported preparation setting or preprocessor input")
        })?;
        drop(locals);
        assign_in_place(&mut df, &results)?;
        drop(results);
        merged = Data::from_table(&df)?;
    }
    tables.insert("trips_merged".into(), merged);
    for name in LOCALS {
        if let Some(meta) = settings.get(name) {
            let d = tables.get_mut(name).expect("summary local");
            metadata(d, map(meta, name)?)
                .map_err(|e| e.context(format!("summarize.yaml table {name}")))?;
            if name == "tours" || name == "tours_merged" {
                let value = tables[name].clone();
                tables.insert(
                    if name == "tours" {
                        "tours_merged"
                    } else {
                        "tours"
                    }
                    .into(),
                    value,
                );
            }
        }
    }
    Ok(tables)
}

// The donor uses scalar constants, elementwise arithmetic/comparisons, column
// and skim selection, and np.maximum. Other calls stop before the generic
// annotation interpreter can allocate a user-configured array or draw RNGs.
fn check_preprocessor(e: &tm_expr::ast::Expr, references: &mut BTreeSet<String>) -> Result<()> {
    use tm_expr::ast::ExprKind as E;
    match &e.kind {
        E::Name(name) => {
            references.insert(name.clone());
            Ok(())
        }
        E::Int(_) | E::Float(_) | E::Bool(_) | E::NoneLit => Ok(()),
        E::Subscript(base, key) => {
            if !matches!(&base.kind, E::Name(_)) || !matches!(&key.kind, E::Str(_)) {
                return Err(Error::new(
                    "unsupported summary preprocessor selection; use named table/skim and a column key",
                ));
            }
            check_preprocessor(base, references)
        }
        E::Binary(
            tm_expr::ast::BinOp::Add
            | tm_expr::ast::BinOp::Sub
            | tm_expr::ast::BinOp::Mul
            | tm_expr::ast::BinOp::Div,
            a,
            b,
        ) => {
            check_preprocessor(a, references)?;
            check_preprocessor(b, references)
        }
        E::Unary(tm_expr::ast::UnaryOp::Neg | tm_expr::ast::UnaryOp::Pos, a) => {
            check_preprocessor(a, references)
        }
        E::Compare(a, rest) => {
            if !matches!(&a.kind, E::Str(_)) {
                check_preprocessor(a, references)?;
            }
            for (_, b) in rest {
                if !matches!(&b.kind, E::Str(_)) {
                    check_preprocessor(b, references)?;
                }
            }
            Ok(())
        }
        E::Call { func, args, kwargs }
            if args.len() == 2
                && kwargs.is_empty()
                && matches!(&func.kind,E::Attribute(base,name) if name=="maximum" && matches!(&base.kind,E::Name(n) if n=="np")) =>
        {
            for a in args {
                check_preprocessor(a, references)?;
            }
            Ok(())
        }
        _ => Err(Error::new(format!(
            "unsupported summary preprocessor syntax {}",
            e.node_name()
        ))),
    }
}

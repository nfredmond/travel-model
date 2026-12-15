//! The alternative CREATE_TABLES example in the prototype_mtc_extended
//! configuration. ActivitySim 1.6.0, abm/models/disaggregate_accessibility.py
//! lines 480-550 and 628-717, and core/util.py named_product.
use super::population::integers;
use super::{HH, HID, PID, PP, TID, TT};
use crate::config::ModelSettings;
use crate::error::{Error, Result, bail};
use crate::yaml::{Mapping, Value};
use std::collections::BTreeMap;
use std::rc::Rc;
use tm_core::table::{Column, Table};
use tm_expr::ast::{BinOp, Expr, ExprKind, UnaryOp};

fn mapping<'a>(v: Option<&'a Value>, what: &str) -> Result<&'a Mapping> {
    v.and_then(Value::as_map)
        .ok_or_else(|| Error::new(format!("expected {what} mapping")))
}

fn key(v: &Value) -> Result<&str> {
    v.as_str()
        .ok_or_else(|| Error::new("expected prototype field name"))
}

fn definition<'a>(tables: &'a Mapping, name: &str, index: &str) -> Result<&'a Mapping> {
    let d = mapping(tables.get(&name.to_ascii_uppercase()), name)?;
    for k in d.keys() {
        if !matches!(
            key(k)?,
            "index_col"
                | "zone_col"
                | "VARIABLES"
                | "JOIN_ON"
                | "mapped_fields"
                | "filter_rows"
                | "rename_columns"
        ) {
            bail!("unknown {name} table setting {}", key(k)?);
        }
    }
    if d.get("index_col").and_then(Value::as_str) != Some(index) {
        bail!("expected {name}.index_col to be {index}");
    }
    if name == HH && d.get("zone_col").and_then(Value::as_str) != Some("home_zone_id") {
        bail!("expected proto_households.zone_col to be home_zone_id");
    }
    Ok(d)
}

// Products can grow exponentially even with a short YAML configuration.
// Check the cell count before allocating table columns or row permutations.
fn count(a: usize, b: usize, ncols: usize) -> Result<usize> {
    let n = a
        .checked_mul(b)
        .ok_or_else(|| Error::new("prototype product row count overflow"))?;
    if n == 0 || n.checked_mul(ncols).is_none_or(|cells| cells > 50_000_000) {
        bail!("expected a nonempty prototype product of at most 50 million cells per table");
    }
    Ok(n)
}

fn ids(n: usize) -> Vec<i64> {
    (1..=n as i64).collect()
}

fn mapped(table: &Table, from: &str, map: &Mapping) -> Result<Column> {
    let keys = integers(table, from)?;
    let values = keys
        .iter()
        .map(|&x| map.get_key(&Value::Int(x)))
        .collect::<Vec<_>>();
    if values.iter().all(|v| matches!(v, Some(Value::Int(_)))) {
        return Ok(Column::I64(
            values
                .iter()
                .map(|v| v.and_then(Value::as_i64).unwrap())
                .collect(),
        ));
    }
    if values.iter().all(|v| {
        matches!(
            v,
            None | Some(Value::Int(_) | Value::Float(_) | Value::Null)
        )
    }) {
        return Ok(Column::F64(
            values
                .iter()
                .map(|v| v.and_then(Value::as_f64).unwrap_or(f64::NAN))
                .collect(),
        ));
    }
    if values
        .iter()
        .all(|v| matches!(v, None | Some(Value::Str(_) | Value::Null)))
    {
        return Ok(Column::Str(
            values
                .iter()
                .map(|v| v.and_then(Value::as_str).map(str::to_owned))
                .collect(),
        ));
    }
    bail!("unsupported mapped values for {from}")
}

fn allowed(e: &Expr) -> bool {
    use ExprKind::*;
    match &e.kind {
        Int(_) | Float(_) | Str(_) | Bool(_) => true,
        Attribute(frame, _) => matches!(&frame.kind,Name(s) if s=="df"),
        Unary(UnaryOp::Invert | UnaryOp::Neg | UnaryOp::Pos, x) => allowed(x),
        Binary(BinOp::BitAnd | BinOp::BitOr, a, b) => allowed(a) && allowed(b),
        Compare(a, others) => others.len() == 1 && allowed(a) && allowed(&others[0].1),
        _ => false,
    }
}

fn check_filter(t: &Table, source: &str) -> Result<()> {
    let error = |e: tm_expr::ParseError| Error::new(format!("filter_rows {source}: {e}"));
    if source.len() > 4096 || tm_expr::lexer::tokenize(source).map_err(error)?.len() > 128 {
        bail!("prototype filter_rows expression too large");
    }
    let ast = tm_expr::parse(source, tm_expr::Dialect::Python).map_err(error)?;
    if !allowed(&ast) {
        bail!("unsupported prototype filter_rows expression {source}");
    }
    let mut host = tm_expr::host::EmptyHost;
    let mut interp = tm_expr::eval::Interp::new(&mut host);
    interp.locals.set(
        "df",
        tm_expr::Value::Frame(Rc::new(tm_expr::value::Frame::from_table(t))),
    );
    let result = interp
        .eval(&ast)
        .map_err(|e| Error::new(format!("filter_rows {source}: {e}")))?;
    if !matches!(result,tm_expr::Value::Array(s) if matches!(&s.data,Column::Bool(v) if v.len()==t.len()))
    {
        bail!("expected a boolean mask in filter_rows");
    }
    // Line 547 evaluates df[mask].reset_index(...) without assigning
    // the result. Errors propagate but no rows are removed.
    Ok(())
}

fn generate(name: &str, def: &Mapping, zones: Option<&[i64]>) -> Result<Table> {
    let vars = mapping(def.get("VARIABLES"), "VARIABLES")?;
    let mut axes: Vec<(&str, Vec<i64>)> = Vec::new();
    for (k, v) in vars.iter() {
        let field = key(k)?;
        if matches!(field, HID | PID | TID) || zones.is_some() && field == "zone_id" {
            bail!("reserved prototype field {field}");
        }
        let levels = v.as_seq().unwrap_or_else(|| std::slice::from_ref(v));
        let levels = levels
            .iter()
            .map(|v| {
                v.as_i64()
                    .ok_or_else(|| Error::new(format!("expected integer levels for {field}")))
            })
            .collect::<Result<Vec<_>>>()?;
        axes.push((field, levels));
    }
    if let Some(zones) = zones {
        axes.push(("zone_id", zones.to_vec()));
    }
    if axes.is_empty() {
        bail!("empty {name} VARIABLES");
    }
    let n = axes
        .iter()
        .try_fold(1, |n, (_, levels)| count(n, levels.len(), axes.len()))?;
    let mut table = Table::new(name, "", (0..n as i64).collect());
    let mut stride = n;
    for (field, levels) in axes {
        stride /= levels.len();
        table.set(
            field,
            Column::I64(
                (0..n)
                    .map(|i| levels[(i / stride) % levels.len()])
                    .collect(),
            ),
        )?;
    }
    if let Some(raw) = def.get("mapped_fields") {
        for (from, fields) in mapping(Some(raw), "mapped_fields")?.iter() {
            for (to, map) in mapping(Some(fields), "field names")?.iter() {
                count(n, 1, table.column_names().len() + 1)?;
                table.set(
                    key(to)?,
                    mapped(&table, key(from)?, mapping(Some(map), "field map")?)?,
                )?;
            }
        }
    }
    if let Some(raw) = def.get("filter_rows") {
        for filter in raw
            .as_seq()
            .ok_or_else(|| Error::new("filter_rows must be a list"))?
        {
            check_filter(&table, key(filter)?)?;
        }
    }
    Ok(table)
}

fn rename(t: Table, def: &Mapping) -> Result<Table> {
    let Some(settings) = def.get("rename_columns") else {
        return Ok(t);
    };
    let names = mapping(Some(settings), "rename_columns")?;
    let mut out = Table::new(t.name(), t.index_name(), t.index().to_vec());
    for n in t.column_names() {
        let new = names.get(n).map(key).transpose()?.unwrap_or(n);
        if out.has(new) {
            bail!("duplicate field after rename_columns: {new}");
        }
        out.set(new, t.column(n)?.clone())?;
    }
    Ok(out)
}

pub(super) fn expand(s: &ModelSettings, zones: &[i64]) -> Result<[Table; 3]> {
    let tables = mapping(s.get("CREATE_TABLES"), "CREATE_TABLES")?;
    let hd = definition(tables, HH, HID)?;
    let pd = definition(tables, PP, PID)?;
    let td = definition(tables, TT, TID)?;
    let h = generate(HH, hd, Some(zones))?;
    let p = generate(PP, pd, None)?;
    let t = generate(TT, td, None)?;
    let mut households = Table::new(HH, HID, ids(h.len()));
    for name in h.column_names() {
        households.set(name, h.column(name)?.clone())?;
    }
    for key in [HID, "household_serial_no"] {
        households.set(key, Column::I64(households.index().to_vec()))?;
    }

    // The join uses increasing household ID, then the original position
    // of each person template, independent of their person-number values.
    let n = count(h.len(), p.len(), p.column_names().len() + 2)?;
    let mut persons = Table::new(PP, PID, ids(n));
    let order = (0..n).map(|i| i % p.len()).collect::<Vec<_>>();
    let owners = (0..n).map(|i| (i / p.len() + 1) as i64).collect::<Vec<_>>();
    persons.set(HID, Column::I64(owners.clone()))?;
    for name in p.column_names() {
        persons.set(name, p.column(name)?.take(&order))?;
    }
    persons.set(PID, Column::I64(persons.index().to_vec()))?;

    let join = mapping(td.get("JOIN_ON"), "PROTO_TOURS.JOIN_ON")?;
    if join.len() != 1 {
        bail!("expected one PROTO_TOURS.JOIN_ON key");
    }
    let (left, right) = join.iter().next().unwrap();
    let (left, right) = (key(left)?, key(right)?);
    if left != right && t.has(right) {
        bail!("ambiguous join column {right} on proto_tours");
    }
    let mut alternatives = BTreeMap::<i64, Vec<usize>>::new();
    for (i, id) in integers(&t, left)?.into_iter().enumerate() {
        alternatives.entry(id).or_default().push(i);
    }
    let mut rows = Vec::new();
    let mut hh = Vec::new();
    let mut pp = Vec::new();
    for (i, id) in integers(&persons, right)?.into_iter().enumerate() {
        if let Some(indices) = alternatives.get(&id) {
            let len = rows
                .len()
                .checked_add(indices.len())
                .ok_or_else(|| Error::new("tour count overflow"))?;
            count(len, 1, t.column_names().len() + 3)?;
            for &row in indices {
                rows.push(row);
                hh.push(owners[i]);
                pp.push(persons.index()[i]);
            }
        }
    }
    let mut tours = Table::new(TT, TID, ids(rows.len()));
    tours.set(TID, Column::I64(tours.index().to_vec()))?;
    for name in t.column_names() {
        if name != right {
            tours.set(name, t.column(name)?.take(&rows))?;
        }
    }
    tours.set(HID, Column::I64(hh))?;
    tours.set(PID, Column::I64(pp))?;
    Ok([
        rename(households, hd)?,
        rename(persons, pd)?,
        rename(tours, td)?,
    ])
}

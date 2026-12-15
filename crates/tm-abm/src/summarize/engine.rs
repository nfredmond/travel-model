use super::{Cell, SummaryRow, SummaryTable as Data, operations as op};
use crate::{Error, Result};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use tm_expr::ast::{BinOp, CmpOp, Expr, ExprKind, UnaryOp};

#[derive(Clone, Debug)]
// Read-only references to the prepared population stay borrowed, even
// inside a groupby or a subscript. Only a derived result or a mutation
// needs to own a table.
pub(super) enum Val<'a> {
    Scalar(Cell),
    Data(Cow<'a, Data>),
    List(Vec<Cell>),
    Group {
        data: Cow<'a, Data>,
        keys: Vec<Cell>,
        selected: Option<(Vec<Cell>, bool)>,
    },
}

impl<'a> Val<'a> {
    pub(super) fn owned(data: Data) -> Self {
        Self::Data(Cow::Owned(data))
    }
    fn as_data(&self) -> Result<&Data> {
        if let Self::Data(d) = self {
            Ok(d)
        } else {
            Err(Error::new("summary requires a Series or DataFrame"))
        }
    }
    fn data(self) -> Result<Cow<'a, Data>> {
        if let Self::Data(d) = self {
            Ok(d)
        } else {
            Err(Error::new("summary requires a Series or DataFrame"))
        }
    }
    fn scalar(&self) -> Result<&Cell> {
        if let Self::Scalar(c) = self {
            Ok(c)
        } else {
            Err(Error::new("summary requires a scalar argument"))
        }
    }
    fn names(self) -> Result<Vec<Cell>> {
        match self {
            Self::List(v) => Ok(v),
            Self::Scalar(v @ Cell::Text(_)) => Ok(vec![v]),
            _ => Err(Error::new("summary requires column names")),
        }
    }
}

pub(super) fn compute(
    file: &str,
    rows: &[SummaryRow],
    tables: &BTreeMap<String, Data>,
) -> Result<Vec<(String, Data)>> {
    if rows.len() > 10000 {
        return Err(Error::new(
            "summary specification exceeds 10000 expressions",
        ));
    }
    let mut locals = BTreeMap::new();
    for (name, table) in tables {
        table.validate().map_err(|e| e.context(name))?;
        locals.insert(name.clone(), Val::Data(Cow::Borrowed(table)));
    }
    let mut outputs = Vec::new();
    for row in rows {
        let run = || -> Result<Val<'_>> {
            super::valid_name(&row.output)?;
            let ast = checked_expression(&row.expression)?;
            eval(&ast, &locals)
        };
        let value = run().map_err(|e| {
            e.context(format!(
                "{file}: summary row {} Output='{}' Expression={:?}",
                row.line, row.output, row.expression
            ))
        })?;
        if row.output.starts_with('_') {
            locals.insert(row.output.clone(), value);
        } else {
            if outputs.iter().any(|(n, _)| n == &row.output) {
                return Err(Error::new(format!(
                    "{file}: duplicate summary output '{}'",
                    row.output
                )));
            }
            let data = value.data().map_err(|e| {
                e.context(format!("{file}: row {} output '{}'", row.line, row.output))
            })?;
            data.validate()?;
            outputs.push((row.output.clone(), data.into_owned()));
        }
    }
    Ok(outputs)
}

/// Bound syntax before recursive parsing/evaluation. No generated allocations
/// or recursive Python calls are admitted by this summary expression subset.
pub(super) fn checked_expression(source: &str) -> Result<Expr> {
    use tm_expr::lexer::Tok;
    if source.len() > 16384 {
        return Err(Error::new("summary expression exceeds 16384 bytes"));
    }
    let tokens = tm_expr::lexer::tokenize(source).map_err(|e| Error::new(e.to_string()))?;
    if tokens.len() > 1024 {
        return Err(Error::new("summary expression exceeds 1024 tokens"));
    }
    let mut depth = 0usize;
    let mut unary = 0usize;
    for token in tokens {
        match token.tok {
            Tok::Op("(" | "[" | "{") => {
                depth += 1;
                unary = 0;
            }
            Tok::Op(")" | "]" | "}") => {
                depth = depth.saturating_sub(1);
                unary = 0;
            }
            Tok::Op("+" | "-" | "~" | "not") => {
                unary += 1;
            }
            Tok::Op("**") => return Err(Error::new("unsupported summary exponentiation")),
            _ => unary = 0,
        }
        if depth > 32 || unary > 32 {
            return Err(Error::new("summary expression nesting exceeds 32"));
        }
    }
    let ast =
        tm_expr::parse(source, tm_expr::Dialect::Python).map_err(|e| Error::new(e.to_string()))?;
    fn check(e: &Expr, depth: usize) -> Result<()> {
        if depth > 64 {
            return Err(Error::new("summary expression AST depth exceeds 64"));
        }
        let next = |e: &Expr| check(e, depth + 1);
        match &e.kind {
            ExprKind::Name(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::NoneLit => Ok(()),
            ExprKind::Attribute(a, _) | ExprKind::Unary(_, a) => next(a),
            ExprKind::Subscript(a, b) | ExprKind::Binary(_, a, b) => {
                next(a)?;
                next(b)
            }
            ExprKind::Compare(a, rest) => {
                next(a)?;
                for (_, b) in rest {
                    next(b)?;
                }
                Ok(())
            }
            ExprKind::List(items) | ExprKind::Tuple(items) => {
                for item in items {
                    next(item)?;
                }
                Ok(())
            }
            ExprKind::Call { func, args, kwargs } => {
                next(func)?;
                for a in args {
                    next(a)?;
                }
                for (_, v) in kwargs {
                    next(v)?;
                }
                Ok(())
            }
            _ => Err(Error::new(format!(
                "unsupported summary syntax {}",
                e.node_name()
            ))),
        }
    }
    check(&ast, 0)?;
    Ok(ast)
}

fn eval<'a>(e: &Expr, locals: &BTreeMap<String, Val<'a>>) -> Result<Val<'a>> {
    let failure = |reason: &str| {
        Error::new(format!(
            "unsupported summary {reason} at bytes {}..{}",
            e.span.start, e.span.end
        ))
    };
    match &e.kind {
        ExprKind::Name(n) => locals
            .get(n)
            .cloned()
            .ok_or_else(|| Error::new(format!("summary name '{n}' is not bound"))),
        ExprKind::Int(v) => Ok(Val::Scalar(Cell::Int(*v))),
        ExprKind::Float(v) => Ok(Val::Scalar(Cell::Float(*v))),
        ExprKind::Str(v) => Ok(Val::Scalar(Cell::Text(v.clone()))),
        ExprKind::Bool(v) => Ok(Val::Scalar(Cell::Bool(*v))),
        ExprKind::NoneLit => Ok(Val::Scalar(Cell::Null)),
        ExprKind::List(items) | ExprKind::Tuple(items) => Ok(Val::List(
            items
                .iter()
                .map(|v| Ok(eval(v, locals)?.scalar()?.clone()))
                .collect::<Result<_>>()?,
        )),
        ExprKind::Attribute(base, name) => {
            let value = eval(base, locals)?;
            if name == "T" {
                return Ok(Val::owned(op::transpose(value.as_data()?)?));
            }
            select(value, Val::Scalar(Cell::Text(name.clone())))
        }
        ExprKind::Subscript(base, key) => select(eval(base, locals)?, eval(key, locals)?),
        ExprKind::Binary(operator, a, b) => binary(*operator, eval(a, locals)?, eval(b, locals)?),
        ExprKind::Compare(a, comparisons) if comparisons.len() == 1 => {
            let (cmp, b) = &comparisons[0];
            compare(*cmp, eval(a, locals)?, eval(b, locals)?)
        }
        ExprKind::Unary(UnaryOp::Neg, x) => match eval(x, locals)? {
            Val::Scalar(Cell::Int(x)) => Ok(Val::Scalar(Cell::Int(
                x.checked_neg().ok_or_else(|| failure("integer overflow"))?,
            ))),
            Val::Scalar(c) => Ok(Val::Scalar(Cell::numeric(-c.number()?))),
            _ => Err(failure("unary negation on tables")),
        },
        ExprKind::Call { func, args, kwargs } => {
            let a = args
                .iter()
                .map(|e| eval(e, locals))
                .collect::<Result<Vec<_>>>()?;
            let kw = kwargs
                .iter()
                .map(|(k, e)| Ok((k.clone(), eval(e, locals)?)))
                .collect::<Result<BTreeMap<_, _>>>()?;
            match &func.kind {
                ExprKind::Name(name) => function(name, a, kw),
                ExprKind::Attribute(base, name) if matches!(&base.kind,ExprKind::Name(n) if n == "pd") => {
                    function(&format!("pd.{name}"), a, kw)
                }
                ExprKind::Attribute(base, name) => method(eval(base, locals)?, name, a, kw),
                _ => Err(failure("call target")),
            }
        }
        _ => Err(failure(e.node_name())),
    }
}

fn select<'a>(base: Val<'a>, key: Val<'a>) -> Result<Val<'a>> {
    match (base, key) {
        (Val::Data(d), Val::Data(mask)) => {
            if !mask.series || mask.index != d.index {
                return Err(Error::new(
                    "summary boolean indexing requires identical row indexes",
                ));
            }
            let mut positions = Vec::new();
            for (i, r) in mask.rows.iter().enumerate() {
                match r[0] {
                    Cell::Bool(true) => positions.push(i),
                    Cell::Bool(false) => {}
                    _ => return Err(Error::new("summary mask is not boolean")),
                }
            }
            Ok(Val::owned(d.take(&positions)))
        }
        (Val::Data(d), key) => {
            let series = !matches!(key, Val::List(_));
            Ok(Val::owned(op::select(&d, &key.names()?, series)?))
        }
        (Val::Group { data, keys, .. }, key) => {
            let series = !matches!(key, Val::List(_));
            Ok(Val::Group {
                data,
                keys,
                selected: Some((key.names()?, series)),
            })
        }
        _ => Err(Error::new("unsupported summary subscript")),
    }
}

fn no_args(name: &str, a: &[Val<'_>], kw: &BTreeMap<String, Val<'_>>) -> Result<()> {
    if !a.is_empty() || !kw.is_empty() {
        return Err(Error::new(format!(
            "summary {name} does not support these arguments"
        )));
    }
    Ok(())
}
fn string_arg(a: &[Val<'_>], i: usize) -> Result<String> {
    match a
        .get(i)
        .ok_or_else(|| Error::new("summary missing argument"))?
        .scalar()?
    {
        Cell::Text(s) => Ok(s.clone()),
        _ => Err(Error::new("summary expected a string argument")),
    }
}
fn number_arg(a: &[Val<'_>], i: usize) -> Result<f64> {
    a.get(i)
        .ok_or_else(|| Error::new("summary missing numeric argument"))?
        .scalar()?
        .number()
}

fn method<'a>(
    value: Val<'a>,
    name: &str,
    a: Vec<Val<'a>>,
    kw: BTreeMap<String, Val<'a>>,
) -> Result<Val<'a>> {
    if let Val::Group {
        data,
        keys,
        selected,
    } = value
    {
        no_args(name, &a, &kw)?;
        if !["size", "sum", "count", "min", "max", "mean", "nunique"].contains(&name) {
            return Err(Error::new(format!(
                "unsupported summary groupby method '{name}'"
            )));
        }
        return Ok(Val::owned(op::group(
            &data,
            &keys,
            selected.as_ref().map(|(k, s)| (k.as_slice(), *s)),
            name,
        )?));
    }
    let d = value.data()?;
    if name == "groupby" {
        if a.len() != 1 || !kw.is_empty() {
            return Err(Error::new(
                "summary groupby supports one by argument and pandas defaults",
            ));
        }
        return Ok(Val::Group {
            data: d,
            keys: a[0].clone().names()?,
            selected: None,
        });
    }
    if ["sum", "count", "nunique", "min", "max", "mean"].contains(&name) {
        no_args(name, &a, &kw)?;
        return op::reduce(&d, name);
    }
    let mut d = d.into_owned();
    match name {
        "rename" => {
            if !d.series || a.len() != 1 || !kw.is_empty() {
                return Err(Error::new("summary rename supports a Series name only"));
            }
            d.name = Some(string_arg(&a, 0)?);
            d.columns = vec![Cell::Text(d.name.clone().unwrap())];
        }
        "fillna" => {
            if a.len() != 1 || !kw.is_empty() {
                return Err(Error::new("summary fillna requires one scalar"));
            }
            let v = a[0].scalar()?;
            for row in &mut d.rows {
                for c in row {
                    if c.missing() {
                        *c = v.clone();
                    }
                }
            }
        }
        "reset_index" => {
            no_args(name, &a, &kw)?;
            d = op::reset_index(&d)?;
        }
        "sort_index" => {
            no_args(name, &a, &kw)?;
            let mut p: Vec<usize> = (0..d.rows.len()).collect();
            p.sort_by(|&a, &b| op::key_cmp(&d.index[a], &d.index[b]));
            d = d.take(&p);
        }
        "drop_duplicates" => {
            no_args(name, &a, &kw)?;
            let mut p = Vec::new();
            let mut seen = BTreeSet::new();
            for (i, r) in d.rows.iter().enumerate() {
                if seen.insert(op::Key(r.clone())) {
                    p.push(i);
                }
            }
            d = d.take(&p);
        }
        "unstack" => {
            if a.len() > 1 || !kw.is_empty() {
                return Err(Error::new("summary unstack accepts one level"));
            }
            let level = a
                .first()
                .map(|v| v.scalar())
                .transpose()?
                .cloned()
                .unwrap_or(Cell::Int(-1));
            let Cell::Int(level) = level else {
                return Err(Error::new("summary unstack requires integer level"));
            };
            d = op::unstack(&d, level)?;
        }
        "value_counts" => {
            no_args(name, &a, &kw)?;
            if !d.series || !d.categories.is_empty() {
                return Err(Error::new(
                    "summary value_counts supports a noncategorical Series",
                ));
            }
            let mut vals: Vec<(Cell, i64)> = Vec::new();
            for r in &d.rows {
                if r[0].missing() {
                    continue;
                }
                if let Some((_, n)) = vals.iter_mut().find(|(v, _)| *v == r[0]) {
                    *n += 1;
                } else {
                    vals.push((r[0].clone(), 1));
                }
            }
            vals.sort_by_key(|v| std::cmp::Reverse(v.1));
            d = op::series(
                vals.iter().map(|(v, _)| vec![v.clone()]).collect(),
                vec![d.name.clone()],
                vals.iter().map(|(_, n)| Cell::Int(*n)).collect(),
                Some("count".into()),
            );
        }
        _ => return Err(Error::new(format!("unsupported summary method '{name}'"))),
    }
    Ok(Val::owned(d))
}

fn function<'a>(name: &str, a: Vec<Val<'a>>, kw: BTreeMap<String, Val<'a>>) -> Result<Val<'a>> {
    match name {
        "len" => {
            if a.len() != 1 || !kw.is_empty() {
                return Err(Error::new("summary len requires one table"));
            }
            Ok(Val::Scalar(Cell::Int(a[0].as_data()?.rows.len() as i64)))
        }
        "pd.Series" => {
            if a.len() != 1 || kw.keys().any(|k| k != "name") {
                return Err(Error::new("summary pd.Series supports data and name only"));
            }
            let name = kw
                .get("name")
                .map(|v| v.scalar().map(Cell::text))
                .transpose()?;
            let mut d = match a[0].clone() {
                Val::Data(d) if d.series => d.into_owned(),
                Val::Scalar(c) => op::series(vec![vec![Cell::Int(0)]], vec![None], vec![c], None),
                _ => return Err(Error::new("summary pd.Series requires scalar or Series")),
            };
            d.columns = vec![name.clone().map_or(Cell::Int(0), Cell::Text)];
            d.name = name;
            Ok(Val::owned(d))
        }
        "pd.merge" => {
            let expected = ["left_on", "right_index"];
            if a.len() != 2
                || kw.len() != 2
                || kw.keys().any(|k| !expected.contains(&k.as_str()))
                || !matches!(kw.get("right_index"), Some(Val::Scalar(Cell::Bool(true))))
            {
                return Err(Error::new(
                    "summary pd.merge supports left_on and right_index=True, default inner join",
                ));
            }
            let on = kw["left_on"].scalar()?.text();
            Ok(Val::owned(op::merge(
                a[0].as_data()?,
                a[1].as_data()?,
                &on,
                false,
                false,
            )?))
        }
        "quantiles" => {
            if a.len() != 3 || !kw.is_empty() {
                return Err(Error::new(
                    "summary quantiles requires data, bins, label format",
                ));
            }
            let Cell::Int(bins) = a[1].scalar()? else {
                return Err(Error::new("summary quantiles bins must be an integer"));
            };
            let bins = usize::try_from(*bins)
                .map_err(|_| Error::new("summary quantile bins must be positive"))?;
            Ok(Val::owned(op::quantiles(
                a[0].as_data()?,
                bins,
                &string_arg(&a, 2)?,
            )?))
        }
        "spaced_intervals" => {
            if !(3..=4).contains(&a.len()) || !kw.is_empty() {
                return Err(Error::new(
                    "summary spaced_intervals requires data, lower_bound, interval, optional format",
                ));
            }
            let format = if a.len() == 4 {
                string_arg(&a, 3)?
            } else {
                "{left:,.2f} - {right:,.2f}".into()
            };
            Ok(Val::owned(op::spaced(
                a[0].as_data()?,
                number_arg(&a, 1)?,
                number_arg(&a, 2)?,
                &format,
            )?))
        }
        _ => Err(Error::new(format!("unsupported summary function '{name}'"))),
    }
}

fn arithmetic(op: BinOp, a: &Cell, b: &Cell) -> Result<Cell> {
    if let (Cell::Int(x), Cell::Int(y)) = (a, b) {
        let value = match op {
            BinOp::Add => x.checked_add(*y),
            BinOp::Sub => x.checked_sub(*y),
            BinOp::Mul => x.checked_mul(*y),
            BinOp::Div => None,
            _ => {
                return Err(Error::new(format!(
                    "unsupported summary operator {}",
                    op.symbol()
                )));
            }
        };
        if op != BinOp::Div {
            return value
                .map(Cell::Int)
                .ok_or_else(|| Error::new("summary integer arithmetic overflow is unsupported"));
        }
    }
    let (x, y) = (a.number()?, b.number()?);
    Ok(Cell::numeric(match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        BinOp::Div => x / y,
        _ => {
            return Err(Error::new(format!(
                "unsupported summary operator {}",
                op.symbol()
            )));
        }
    }))
}

fn binary<'a>(op: BinOp, a: Val<'a>, b: Val<'a>) -> Result<Val<'a>> {
    match (a, b) {
        (Val::Scalar(a), Val::Scalar(b)) => Ok(Val::Scalar(arithmetic(op, &a, &b)?)),
        (Val::Data(d), Val::Scalar(c)) => {
            let mut d = d.into_owned();
            for r in &mut d.rows {
                for v in r {
                    *v = arithmetic(op, v, &c)?;
                }
            }
            d.categories.clear();
            Ok(Val::owned(d))
        }
        (Val::Scalar(c), Val::Data(d)) => {
            let mut d = d.into_owned();
            for r in &mut d.rows {
                for v in r {
                    *v = arithmetic(op, &c, v)?;
                }
            }
            d.categories.clear();
            Ok(Val::owned(d))
        }
        (Val::Data(a), Val::Data(b)) if a.series && b.series => {
            // Same indexes retain their order. Otherwise pandas aligns the
            // union in sorted order. Ambiguous duplicate alignment is rejected.
            let identical = a.index == b.index;
            let index = if identical {
                a.index.clone()
            } else {
                for d in [&a, &b] {
                    for i in 0..d.index.len() {
                        if d.index[..i].contains(&d.index[i]) {
                            return Err(Error::new(
                                "summary alignment with duplicate labels is unsupported",
                            ));
                        }
                    }
                }
                let mut v = a.index.clone();
                v.extend(b.index.clone());
                v.sort_by(|a, b| op::key_cmp(a, b));
                v.dedup();
                v
            };
            let values = index
                .iter()
                .enumerate()
                .map(|(position, k)| {
                    if identical {
                        return arithmetic(op, &a.rows[position][0], &b.rows[position][0]);
                    }
                    let va = a
                        .index
                        .iter()
                        .position(|i| i == k)
                        .map_or(&Cell::Null, |i| &a.rows[i][0]);
                    let vb = b
                        .index
                        .iter()
                        .position(|i| i == k)
                        .map_or(&Cell::Null, |i| &b.rows[i][0]);
                    arithmetic(op, va, vb)
                })
                .collect::<Result<_>>()?;
            let name = if a.name == b.name {
                a.name.clone()
            } else {
                None
            };
            Ok(Val::owned(op::series(
                index,
                a.index_names.clone(),
                values,
                name,
            )))
        }
        _ => Err(Error::new(
            "summary arithmetic supports scalars and Series; DataFrame alignment is unsupported",
        )),
    }
}

fn compare<'a>(cmp: CmpOp, a: Val<'a>, b: Val<'a>) -> Result<Val<'a>> {
    fn cell(cmp: CmpOp, a: &Cell, b: &Cell) -> Result<Cell> {
        if a.missing() || b.missing() {
            return Ok(Cell::Bool(cmp == CmpOp::Ne));
        }
        let ord = a.cmp(b);
        let result = match cmp {
            CmpOp::Eq => ord.is_eq(),
            CmpOp::Ne => !ord.is_eq(),
            CmpOp::Lt => ord.is_lt(),
            CmpOp::Le => !ord.is_gt(),
            CmpOp::Gt => ord.is_gt(),
            CmpOp::Ge => !ord.is_lt(),
            _ => return Err(Error::new("unsupported summary comparison")),
        };
        Ok(Cell::Bool(result))
    }
    match (a, b) {
        (Val::Data(d), Val::Scalar(b)) if d.series => {
            let mut d = d.into_owned();
            for r in &mut d.rows {
                r[0] = cell(cmp, &r[0], &b)?;
            }
            d.categories.clear();
            Ok(Val::owned(d))
        }
        (Val::Scalar(a), Val::Scalar(b)) => Ok(Val::Scalar(cell(cmp, &a, &b)?)),
        _ => Err(Error::new(
            "summary comparisons support Series against scalar",
        )),
    }
}

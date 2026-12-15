//! CSV subset of core/steps/output.py:373-577 and core/steps/_decode.py.
//! Sort and decode a projection of the source table. A later summarize step
//! must still see the original row order, integer codes and backup columns.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::io::Write;
use tm_core::table::{Column, Table};

use super::{History, destination, quoted, save};
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::yaml::{Mapping, Value};

#[derive(Clone, Copy)]
enum Cell<'a> {
    Int(i128),
    Float(f64),
    Single(f32),
    Text(&'a str),
    Bool(bool),
    Null,
}

impl Cell<'_> {
    fn compare(self, b: Self) -> Ordering {
        use Cell::*;
        match (self, b) {
            (Int(a), Int(b)) => a.cmp(&b),
            (Float(a), Float(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
            (Single(a), Single(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
            (Text(a), Text(b)) => a.cmp(b),
            (Bool(a), Bool(b)) => a.cmp(&b),
            (Null, Null) => Ordering::Equal,
            (Null, _) => Ordering::Greater,
            (_, Null) => Ordering::Less,
            _ => unreachable!("sorting precedes decoding and uses a single typed field"),
        }
    }

    fn code(self) -> Result<i64> {
        let number = match self {
            Self::Int(i) => {
                return i64::try_from(i).map_err(|_| Error::new("decode integer overflow"));
            }
            Self::Bool(b) => return Ok(i64::from(b)),
            Self::Text(s) => {
                return s
                    .trim()
                    .parse()
                    .map_err(|_| Error::new(format!("invalid decode value {s:?}")));
            }
            Self::Single(v) => f64::from(v),
            Self::Float(v) => v,
            Self::Null => bail!("cannot decode a missing value without nullable_nonnegative"),
        };
        if !number.is_finite() || number < i64::MIN as f64 || number >= -(i64::MIN as f64) {
            bail!("out-of-range decode value {number}");
        }
        Ok(number.trunc() as i64)
    }

    fn write(self, w: &mut dyn Write) -> std::io::Result<()> {
        match self {
            Self::Int(i) => write!(w, "{i}"),
            Self::Bool(b) => write!(w, "{b}"),
            Self::Float(v) => write!(w, "{v}"),
            Self::Single(v) => write!(w, "{v}"),
            Self::Text(s) => write!(w, "{}", quoted(s)),
            Self::Null => Ok(()),
        }
    }
}

enum Data<'a> {
    Column(&'a Column),
    Index(&'a [i64]),
    Labels(&'a [String]),
    Decoded(Vec<Cell<'a>>),
}
impl<'a> Data<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Column(c) => c.len(),
            Self::Index(v) => v.len(),
            Self::Labels(v) => v.len(),
            Self::Decoded(v) => v.len(),
        }
    }

    fn cell(&self, row: usize) -> Cell<'a> {
        let c = match self {
            Self::Column(c) => *c,
            Self::Index(v) => return Cell::Int(v[row].into()),
            Self::Labels(v) => return Cell::Text(&v[row]),
            Self::Decoded(v) => return v[row],
        };
        match c {
            Column::I8(v) => Cell::Int(v[row].into()),
            Column::I16(v) => Cell::Int(v[row].into()),
            Column::I32(v) => Cell::Int(v[row].into()),
            Column::I64(v) => Cell::Int(v[row].into()),
            Column::U8(v) => Cell::Int(v[row].into()),
            Column::U16(v) => Cell::Int(v[row].into()),
            Column::U32(v) => Cell::Int(v[row].into()),
            Column::U64(v) => Cell::Int(v[row].into()),
            Column::Bool(v) => Cell::Bool(v[row]),
            Column::F16(v) | Column::F32(v) if !v[row].is_nan() => Cell::Single(v[row]),
            Column::F64(v) if !v[row].is_nan() => Cell::Float(v[row]),
            Column::F16(_) | Column::F32(_) | Column::F64(_) => Cell::Null,
            Column::Str(v) => v[row].as_deref().map_or(Cell::Null, Cell::Text),
            Column::Cat {
                codes, categories, ..
            } => categories
                .get(codes[row] as usize)
                .map_or(Cell::Null, |s| Cell::Text(s)),
        }
    }
}

struct Projection<'a> {
    fields: Vec<(&'a str, Data<'a>)>,
    rows: Vec<usize>,
}

impl<'a> Projection<'a> {
    fn new(t: &'a Table) -> Result<Self> {
        let mut fields = Vec::new();
        for key in t.column_names() {
            fields.push((key.as_str(), Data::Column(t.column(key)?)));
        }
        let index = if t.index_name().is_empty() || t.has(t.index_name()) {
            "__index_level_0__"
        } else {
            t.index_name()
        };
        if t.has(index) {
            bail!("ambiguous output index {index}");
        }
        fields.push((index, Data::Index(t.index())));
        Ok(Self {
            fields,
            rows: (0..t.len()).collect(),
        })
    }

    fn field(&self, key: &str) -> Option<&Data<'a>> {
        self.fields.iter().find(|(k, _)| *k == key).map(|(_, d)| d)
    }

    fn sort(&mut self, table: &Table) -> Result<()> {
        // core/steps/output.py:478-505 checks names against dt.columns.
        // PyArrow returns arrays there, so the nontraceable branch also
        // sorts on the index, even with household_id or person_id fields.
        let Some((_, values)) = self
            .fields
            .iter()
            .find(|(key, _)| *key == table.index_name())
        else {
            bail!("cannot sort {} without a named index", table.name());
        };
        self.rows
            .sort_by(|&a, &b| values.cell(a).compare(values.cell(b)));
        Ok(())
    }

    fn decode(
        &mut self,
        p: &'a Pipeline,
        table: &'a Table,
        key: &str,
        instruction: &str,
    ) -> Result<()> {
        let (filter, lookup) = instruction
            .split_once('|')
            .map_or((None, instruction), |(f, k)| (Some(f.trim()), k.trim()));
        let nullable = filter == Some("nullable_nonnegative");
        if !matches!(filter, None | Some("nonnegative" | "nullable_nonnegative")) {
            bail!("unknown decode_filter {}", filter.unwrap());
        }
        let (source, field) = lookup.split_once('.').unwrap_or((table.name(), lookup));
        let backup = format!("_original_{field}");
        let other;
        let periods = Data::Labels(&p.time_periods().labels);
        let (map, local) = if lookup == "time_period" {
            (&periods, false)
        } else {
            // A qualified name always reads the untouched pipeline table,
            // even when it names the table currently being exported.
            let parent = if lookup.contains('.') {
                other = Self::new(p.table(source)?)?;
                &other
            } else {
                &*self
            };
            let values = parent
                .field(&backup)
                .or_else(|| parent.field(field))
                .ok_or_else(|| Error::new(format!("no decode field {source}.{field}")))?;
            (values, !lookup.contains('.'))
        };
        if let Some(pos) = self.fields.iter().position(|(k, _)| *k == key) {
            let (name, values) = &self.fields[pos];
            let mut decoded = Vec::with_capacity(values.len());
            for row in 0..values.len() {
                let input = values.cell(row);
                if nullable && matches!(input, Cell::Null) {
                    decoded.push(Cell::Null);
                    continue;
                }
                let i = input.code()?;
                if filter.is_some() && i < 0 {
                    decoded.push(Cell::Int(i.into()));
                    continue;
                }
                // Python permits negative positional subscripts only when
                // no filter intercepted the sentinel.
                let j = if i < 0 { map.len() as i64 + i } else { i };
                if j < 0 || j as usize >= map.len() {
                    bail!("decode index {i} out of bounds for {source}.{field}");
                }
                let j = j as usize;
                decoded.push(map.cell(if local { self.rows[j] } else { j }));
            }
            let name = *name;
            self.fields.remove(pos);
            self.fields.push((name, Data::Decoded(decoded)));
        } else if lookup == "time_period" {
            bail!("missing time_period output field {key}");
        }
        if source == table.name() && lookup != "time_period" {
            self.fields.retain(|(k, _)| *k != backup);
        }
        Ok(())
    }

    fn csv(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for (i, (key, _)) in self.fields.iter().enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            w.write_all(quoted(key).as_bytes())?;
        }
        writeln!(w)?;
        for &row in &self.rows {
            for (i, (_, data)) in self.fields.iter().enumerate() {
                if i > 0 {
                    w.write_all(b",")?;
                }
                data.cell(row).write(w)?;
            }
            writeln!(w)?;
        }
        Ok(())
    }
}

fn boolean(options: &Mapping, key: &str) -> Result<bool> {
    match options.get(key) {
        None => Ok(false),
        Some(Value::Bool(v)) => Ok(*v),
        _ => bail!("output_tables.{key} must be true or false"),
    }
}

fn text<'a>(options: &'a Mapping, key: &str, default: &'a str) -> Result<&'a str> {
    match options.get(key) {
        None => Ok(default),
        Some(Value::Str(v)) => Ok(v),
        _ => bail!("output_tables.{key} must be a string"),
    }
}

fn selected<'a>(
    options: &'a Mapping,
    registered: &'a [String],
) -> Result<Vec<(&'a str, Option<&'a Mapping>)>> {
    let action = text(options, "action", "")?;
    let list = match options.get("tables") {
        None | Some(Value::Null) => None,
        Some(Value::Seq(items)) => Some(items),
        _ => bail!("output_tables.tables must be a list"),
    };
    match action {
        "skip" => {
            let entries = list.ok_or_else(|| Error::new("skip requires output_tables.tables"))?;
            let mut skip = BTreeSet::new();
            for table in entries {
                skip.insert(
                    table
                        .as_str()
                        .ok_or_else(|| Error::new("output_tables.skip requires table names"))?,
                );
            }
            Ok(registered
                .iter()
                .filter(|k| !skip.contains(k.as_str()))
                .map(|k| (k.as_str(), None))
                .collect())
        }
        "include" => {
            let Some(entries) = list else {
                return Ok(registered.iter().map(|k| (k.as_str(), None)).collect());
            };
            entries
                .iter()
                .map(|item| match item {
                    Value::Str(s) => Ok((s.as_str(), None)),
                    Value::Map(map) => {
                        let name = text(map, "tablename", "")?;
                        if name.is_empty() {
                            bail!("missing output tablename");
                        }
                        let decode = match map.get("decode_columns") {
                            None | Some(Value::Null) => None,
                            Some(Value::Map(m)) => Some(m),
                            _ => bail!("decode_columns must be a mapping"),
                        };
                        Ok((name, decode))
                    }
                    _ => bail!("invalid output table entry"),
                })
                .collect()
        }
        _ => bail!("expected action '{action}' to be either 'include' or 'skip'"),
    }
}

/// CSV exports of in-memory tables in configuration order. With no
/// output_tables setting the source performs no work.
pub fn write_tables(p: &mut Pipeline) -> Result<()> {
    let settings = p.config().settings();
    let options = match settings.get("output_tables") {
        None => return Ok(()),
        Some(Value::Map(m)) => m,
        _ => bail!("output_tables must be a mapping"),
    };
    if boolean(options, "h5_store")? || text(options, "file_type", "csv")? != "csv" {
        bail!("write_tables supports CSV only");
    }
    let sort = boolean(options, "sort")?;
    let recode = settings.recode_pipeline_columns()?;
    let prefix = text(options, "prefix", "final_")?;
    let registered = p.table_names();
    let mut files = BTreeSet::new();
    let mut pending = Vec::new();
    for (name, decode) in selected(options, &registered)? {
        if name != "checkpoints" && !p.has_table(name) {
            continue;
        }
        let file = format!("{prefix}{name}.csv");
        destination(p, &file)?;
        if !files.insert(file.to_lowercase()) {
            bail!("duplicate output file {file}");
        }
        pending.push((file, name, decode));
    }
    for (file, name, decode) in pending {
        if name == "checkpoints" {
            History::inventory(p, &file)?;
            continue;
        }
        let t = p.table(name)?;
        let mut frame = Projection::new(t)?;
        if sort {
            frame.sort(t)?;
        }
        if recode && let Some(columns) = decode {
            for (key, instruction) in columns.iter() {
                let (Some(k), Some(s)) = (key.as_str(), instruction.as_str()) else {
                    bail!("non-string decode_columns entry");
                };
                frame
                    .decode(p, t, k, s)
                    .map_err(|e| e.context(format!("{name}.{k}")))?;
            }
        }
        save(p, &file, |w| frame.csv(w))?;
    }
    Ok(())
}

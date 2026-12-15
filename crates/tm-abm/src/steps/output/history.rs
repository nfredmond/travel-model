//! Field lineage for core/steps/output.py:101-232. A discarded column
//! retains its original checkpoint if a later step brings it back.
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::yaml::Value;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use tm_core::table::Table;

use super::{destination, quoted, save};

type Fields = BTreeMap<String, BTreeMap<String, String>>;

#[derive(Default)]
pub(crate) struct History {
    incomplete: bool,
    first: Fields,
    pending: Vec<String>,
    rows: Vec<(String, SystemTime, Vec<String>)>,
}

fn fields(t: &Table) -> impl Iterator<Item = (&str, &'static str)> {
    let i = t.index_name();
    (!i.is_empty() && !t.has(i))
        .then_some((i, "int64"))
        .into_iter()
        .chain(
            t.column_names()
                .iter()
                .map(|key| (key.as_str(), t.column(key).unwrap().dtype().numpy_name())),
        )
}

impl History {
    pub(crate) fn new(incomplete: bool) -> Self {
        Self {
            incomplete,
            ..Default::default()
        }
    }

    pub(crate) fn observe(
        &mut self,
        step: &str,
        changed: &[String],
        tables: &BTreeMap<String, Table>,
        selection: Option<&Value>,
    ) {
        for name in changed {
            if !self.pending.contains(name) {
                self.pending.push(name.clone());
            }
        }
        match selection {
            Some(Value::Bool(false)) => return,
            Some(Value::Seq(steps)) if !steps.iter().any(|s| s.as_str() == Some(step)) => return,
            Some(Value::Bool(_) | Value::Seq(_)) | None => {}
            _ => {
                self.incomplete = true;
                return;
            }
        }
        // Use the current version when only selected steps checkpoint.
        let mut versions = std::mem::take(&mut self.pending);
        versions.retain(|name| tables.contains_key(name));
        for name in &versions {
            let columns = self.first.entry(name.clone()).or_default();
            for (key, _) in fields(&tables[name]) {
                if !columns.contains_key(key) {
                    columns.insert(key.into(), step.into());
                }
            }
        }
        self.rows
            .push((step.to_owned(), SystemTime::now(), versions));
    }

    pub(super) fn require_tracking(p: &Pipeline) -> Result<&Self> {
        let h = p
            .output_history
            .as_ref()
            .ok_or_else(|| Error::new("set an output directory before running the model"))?;
        if h.incomplete {
            bail!("checkpoint history is incomplete. Configure output before the first model step");
        }
        Ok(h)
    }

    fn get(p: &Pipeline) -> Result<&Self> {
        let h = Self::require_tracking(p)?;
        if p.checkpoints().iter().any(|c| c.restored) {
            bail!(
                "checkpoint history is incomplete. Configure output before the first step of a fresh run"
            );
        }
        Ok(h)
    }

    // Match Checkpoints.get_inventory. Wall-clock time is metadata. Use UTC
    // so a daylight saving change cannot reverse the checkpoint sequence.
    pub(super) fn inventory(p: &Pipeline, file: &str) -> Result<()> {
        let history = Self::get(p)?;
        if history.rows.is_empty() {
            bail!("no checkpoint inventory available");
        }
        let mut names = Vec::new();
        for (_, _, changed) in &history.rows {
            for name in changed {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        save(p, file, |w| {
            write!(w, "\"checkpoint_name\",\"timestamp\"")?;
            for name in &names {
                write!(w, ",{}", quoted(name))?;
            }
            writeln!(w, ",\"__index_level_0__\"")?;
            let mut last = vec![""; names.len()];
            for (index, (step, time, changed)) in history.rows.iter().enumerate() {
                write!(w, "{},{}", quoted(step), timestamp(*time))?;
                for (k, name) in names.iter().enumerate() {
                    if changed.contains(name) {
                        last[k] = step;
                    }
                    write!(w, ",{}", quoted(last[k]))?;
                }
                writeln!(w, ",{index}")?;
            }
            Ok(())
        })
    }
}

// Gregorian conversion as in tm-data/src/utc.rs (Hinnant's civil calendar).
fn timestamp(time: SystemTime) -> String {
    let dt = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dt.as_secs() as i64;
    let z = secs / 86400 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:06}000",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60,
        dt.subsec_micros()
    )
}

fn csv(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        quoted(field)
    } else {
        field.into()
    }
}

/// Current column types, table shapes and the checkpoint where each
/// column was first present. The index counts in the schema, not the shape.
pub fn write_data_dictionary(p: &mut Pipeline) -> Result<()> {
    let options = p.config().model_settings("write_data_dictionary")?;
    let name = |key: &str, default: &str| -> Result<Option<String>> {
        let file = match options.get(key) {
            None => Some(default.to_owned()),
            Some(Value::Bool(false) | Value::Null) => None,
            _ => options.opt_str(key)?.filter(|s| !s.is_empty()),
        };
        if let Some(f) = &file {
            destination(p, f)?;
        }
        Ok(file)
    };
    let txt = name("txt_format", "data_dict.txt")?;
    let sheet = name("csv_format", "data_dict.csv")?;
    if txt.is_none() && sheet.is_none() {
        return Ok(());
    }
    if let (Some(a), Some(b)) = (&txt, &sheet)
        && a.eq_ignore_ascii_case(b)
    {
        bail!("dictionary file names must differ");
    }
    let history = History::get(p)?;
    let names = match options.get("tables") {
        None | Some(Value::Null) => p.table_names(),
        Some(Value::Seq(v)) if v.is_empty() => p.table_names(),
        _ => options
            .str_list("tables")?
            .into_iter()
            .filter(|k| p.has_table(k))
            .collect(),
    };
    if names.is_empty() {
        bail!("no registered tables for write_data_dictionary");
    }
    let mut widths = [0; 3];
    let mut rows = Vec::new();
    for name in &names {
        let t = p.table(name)?;
        let mut entries = Vec::new();
        for (key, dtype) in fields(t) {
            let first = history
                .first
                .get(name)
                .and_then(|m| m.get(key))
                .map_or("", String::as_str);
            let row = [key, dtype, first];
            for (w, v) in widths.iter_mut().zip(row) {
                *w = (*w).max(v.chars().count() + 2);
            }
            entries.push(row);
        }
        rows.push((t, entries));
    }
    if let Some(file) = sheet {
        save(p, &file, |w| {
            writeln!(w, "table_name,column_name,dtype,checkpoint")?;
            for (t, entries) in &rows {
                for [k, dtype, first] in entries {
                    writeln!(w, "{},{},{},{}", csv(t.name()), csv(k), dtype, csv(first))?;
                }
            }
            Ok(())
        })?;
    }
    if let Some(file) = txt {
        let header = ["column_name", "dtype", "checkpoint"];
        save(p, &file, |w| {
            for (t, entries) in &rows {
                writeln!(
                    w,
                    "###\n### {} ({}, {})\n###\n",
                    t.name(),
                    t.len(),
                    t.column_names().len()
                )?;
                for row in std::iter::once(&header).chain(entries) {
                    for (i, field) in row.iter().enumerate() {
                        if i > 0 {
                            write!(w, " ")?;
                        }
                        let padded = format!("{field:<width$}", width = widths[i]);
                        write!(w, "{padded:>width$}", width = header[i].len())?;
                    }
                    writeln!(w)?;
                }
                writeln!(w)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utc_inventory_includes_leap_day() {
        let t = UNIX_EPOCH + std::time::Duration::new(951_782_400, 123_456_123);
        assert_eq!(timestamp(t), "2000-02-29 00:00:00.123456000");
    }
}

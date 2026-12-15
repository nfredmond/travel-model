//! The person timetable and the tour departure and duration alternatives
//! as scheduling uses them (`abm/tables/time_windows.py`).
//!
//! The `person_windows` table holds one int8 column per period, named by
//! the period ("4" to "24" in `prototype_mtc`). The timetable is rebuilt from
//! it at the start of a scheduling step (upstream caches one `TimeTable`
//! built from the same table, `time_windows.py:69-74`) and written back with
//! [`replace_table`] (`core/timetable.py:449-473`).

use tm_core::table::{Column, Table};
use tm_expr::value::{Frame, Index};
use tm_timetable::{TddAlts, TimeTable, Windows};

use crate::error::{Error, Result, bail};
use crate::pandas_csv::CsvColumn;
use crate::pipeline::Pipeline;

/// The name of the person windows table.
pub const PERSON_WINDOWS: &str = "person_windows";

fn tt_err(e: tm_timetable::TimetableError) -> Error {
    Error::new(format!("timetable: {e}"))
}

/// `tdd_alts` (`abm/tables/time_windows.py:16-29`): start, end, and
/// `duration = end - start`, narrowed to int8.
pub fn tdd_alts(p: &Pipeline) -> Result<TddAlts> {
    let (start, end) = crate::steps::tables::tdd_alts(p)?;
    TddAlts::new(&start, &end).map_err(tt_err)
}

/// The alternatives as the DataFrame upstream passes around: columns
/// `start`, `end`, `duration` (int8), indexed 0..n with no index name.
pub fn tdd_alts_frame(alts: &TddAlts) -> Frame {
    let mut f = Frame::new(Index::new(None, (0..alts.len() as i64).collect()));
    f.set("start", Column::I8(alts.start.clone()));
    f.set("end", Column::I8(alts.end.clone()));
    f.set("duration", Column::I8(alts.duration.clone()));
    f
}

/// One row of `tour_departure_and_duration_segments.csv`: a tour purpose
/// (blank for any purpose), a time period label, and the representative
/// start and end hours of that period (int8, `time_windows.py:48-50`).
#[derive(Clone, Debug, PartialEq)]
pub struct TddSegment {
    pub tour_purpose: Option<String>,
    pub time_period: Option<String>,
    pub start: i8,
    pub end: i8,
}

/// `tdd_alt_segments` (`abm/tables/time_windows.py:32-55`): the segments
/// file, or `None` when the config folders do not have it.
pub fn tdd_alt_segments(p: &Pipeline) -> Result<Option<Vec<TddSegment>>> {
    let file = "tour_departure_and_duration_segments.csv";
    if p.config().dirs().find(file).is_none() {
        return Ok(None);
    }
    let f = p.config().csv(file)?;
    let text = |name: &str| -> Result<Vec<Option<String>>> {
        match f.column(name) {
            Some(CsvColumn::Str(v)) => Ok(v.clone()),
            // a column with every value blank reads as float NaN
            Some(CsvColumn::Float(v)) if v.iter().all(|x| x.is_nan()) => Ok(vec![None; v.len()]),
            Some(other) => bail!("{file}: '{name}' is {}, not text", other.dtype_name()),
            None => Ok(vec![None; f.len()]),
        }
    };
    let ints = |name: &str| -> Result<Vec<i8>> {
        match f.column(name) {
            // astype(np.int8)
            Some(CsvColumn::Int(v)) => Ok(v.iter().map(|&x| x as i8).collect()),
            Some(other) => bail!("{file}: '{name}' is {}, not integer", other.dtype_name()),
            None => bail!("{file} has no '{name}' column"),
        }
    };
    let purpose = if f.position("tour_purpose").is_some() {
        text("tour_purpose")?
    } else {
        vec![None; f.len()]
    };
    let has_purpose = f.position("tour_purpose").is_some();
    let period = text("time_period")?;
    let start = ints("start")?;
    let end = ints("end")?;
    let rows = (0..f.len())
        .map(|i| TddSegment {
            tour_purpose: if has_purpose {
                purpose[i].clone()
            } else {
                None
            },
            time_period: period[i].clone(),
            start: start[i],
            end: end[i],
        })
        .collect();
    Ok(Some(rows))
}

/// Windows from a window table: the index as row IDs, each column name
/// parsed as its period.
pub fn windows_from_table(t: &Table) -> Result<Windows> {
    let mut periods = Vec::with_capacity(t.column_names().len());
    let mut cols: Vec<&Vec<i8>> = Vec::with_capacity(t.column_names().len());
    for name in t.column_names() {
        let Ok(period) = name.parse::<i64>() else {
            bail!("{}: column '{name}' is not a period", t.name());
        };
        periods.push(period);
        match t.column(name)? {
            Column::I8(v) => cols.push(v),
            other => bail!("{}.{name} is {}, not int8", t.name(), other.dtype()),
        }
    }
    let n = t.len();
    let mut values = Vec::with_capacity(n * periods.len());
    for r in 0..n {
        values.extend(cols.iter().map(|c| c[r]));
    }
    Windows::new(t.index().to_vec(), periods, values).map_err(tt_err)
}

/// A window table from windows, with one int8 column per period named by
/// the period (`get_windows_df`, `core/timetable.py:441-447`).
pub fn windows_table(name: &str, index_name: &str, w: &Windows) -> Result<Table> {
    let mut t = Table::new(name, index_name, w.row_ids.clone());
    let np = w.periods.len();
    for (j, period) in w.periods.iter().enumerate() {
        let col: Vec<i8> = (0..w.row_ids.len()).map(|r| w.values[r * np + j]).collect();
        t.set(&period.to_string(), Column::I8(col))?;
    }
    Ok(t)
}

/// The persons timetable (`timetable` injectable, `time_windows.py:69-74`)
/// built from the `person_windows` table, created first if needed. Returns
/// the timetable and the table's index name.
pub fn person_timetable(p: &mut Pipeline, alts: &TddAlts) -> Result<(TimeTable, String)> {
    let t = p.dataframe(PERSON_WINDOWS)?;
    let w = windows_from_table(&t)?;
    let tt = TimeTable::new(w, alts, Some(PERSON_WINDOWS)).map_err(tt_err)?;
    Ok((tt, t.index_name().to_string()))
}

/// `TimeTable.replace_table(state)` (`core/timetable.py:449-473`): store the
/// windows as the timetable's table. Refused for a timetable without a
/// table name and during a transaction.
pub fn replace_table(p: &mut Pipeline, tt: &TimeTable, index_name: &str) -> Result<()> {
    let (name, w) = tt.replace_table().map_err(tt_err)?;
    let t = windows_table(&name, index_name, &w)?;
    p.add_table(t)
}

/// `tt.create_timetable_windows(rows, alts)` and `tt.TimeTable(windows,
/// alts)` for the nonce timetables of joint tours and subtours
/// (`vectorize_tour_scheduling.py:1237-1238`, `:1312-1313`): empty windows,
/// one row per ID, and no table name.
pub fn nonce_timetable(row_ids: &[i64], alts: &TddAlts) -> Result<TimeTable> {
    let w = tm_timetable::create_timetable_windows(row_ids, alts);
    TimeTable::new(w, alts, None).map_err(tt_err)
}

/// Put a timetable where expressions see it as `tt` for the length of `f`,
/// then take it back, restoring whatever was there before.
pub fn with_timetable<T>(
    p: &mut Pipeline,
    tt: TimeTable,
    f: impl FnOnce(&mut Pipeline) -> Result<T>,
) -> Result<(T, TimeTable)> {
    let before = p.set_timetable(Some(tt));
    let r = f(p);
    let tt = p
        .set_timetable(before)
        .ok_or_else(|| Error::new("the timetable went missing during scheduling"))?;
    r.map(|v| (v, tt))
}

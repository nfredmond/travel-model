//! Mode choice logsums by time of day for the scheduling alternatives
//! (`compute_tour_scheduling_logsums`, `dedupe_alt_tdd`, and
//! `_compute_logsums`, `abm/models/util/vectorize_tour_scheduling.py:140-526`).
//!
//! Each available (tour, departure, arrival) alternative gets the tour mode
//! choice logsum for its departure (`out_period`) and arrival (`in_period`)
//! skim periods. Many alternatives share a period pair, so upstream computes
//! one logsum per (tour, out_period, in_period) and copies it back. When
//! `tour_departure_and_duration_segments.csv` exists, the logsum for a period
//! pair uses that file's representative start and end hours; otherwise the
//! pairs are also split by duration.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::value::Frame;

use crate::config::TourModeSettings;
use crate::error::{Error, Result, bail};
use crate::location::frames::join_sampled_alternatives;
use crate::location::logsums::{LogsumModel, setup_skims};
use crate::pipeline::{Pipeline, table_from_frame};
use crate::scheduling::settings::{DestinationForPurpose, TourSchedulingSettings};
use crate::scheduling::timetable::{TddSegment, tdd_alt_segments};
use crate::steps::expressions::assign_columns;
use crate::steps::simulate::simple_simulate_logsums;

/// `end - start` with NumPy's type for two columns of one integer type
/// (int8 for the alternatives, `vectorize_tour_scheduling.py:431`, `:352-354`).
pub fn duration_column(end: &Column, start: &Column) -> Result<Column> {
    Ok(match (end, start) {
        (Column::I8(e), Column::I8(s)) => {
            Column::I8(e.iter().zip(s).map(|(a, b)| a.wrapping_sub(*b)).collect())
        }
        (e, s) => {
            let t =
                tm_expr::dtype::promote(e.dtype(), s.dtype()).map_err(|x| Error::new(x.message))?;
            tm_expr::array::arith(tm_expr::array::Arith::Sub, e, s, t)
                .map_err(|x| Error::new(x.message))?
        }
    })
}

/// `network_los.skim_time_period_label(series, as_cat=True)`
/// (`core/los.py:663-676`): the period of each hour as a categorical over
/// the period labels.
fn period_labels(p: &Pipeline, hours: &Column, what: &str) -> Result<Column> {
    let t = hours
        .to_f64()
        .ok_or_else(|| Error::new(format!("{what} is not numeric")))?;
    let tp = p.time_periods();
    Ok(Column::Cat {
        codes: tp.label_codes(&t),
        categories: tp.categories().iter().map(|c| c.to_string()).collect(),
        ordered: false,
    })
}

fn cat_codes(c: &Column, what: &str) -> Result<Vec<i32>> {
    match c {
        Column::Cat { codes, .. } => Ok(codes.clone()),
        other => bail!("{what} is {}, not categorical", other.dtype()),
    }
}

fn cat_categories(c: &Column) -> Vec<String> {
    match c {
        Column::Cat { categories, .. } => categories.clone(),
        _ => Vec::new(),
    }
}

/// The key a deduplicated row is matched back by: tour, out period, in
/// period, and (without segments) duration.
type RedupeKey = (i64, i32, i32, Option<i64>);

/// `dedupe_alt_tdd` (`vectorize_tour_scheduling.py:266-392`): the distinct
/// (tour, period pair) rows to compute logsums for, and whether duration is
/// part of the key.
///
/// With segments: the segments for the tour purpose (or, when none, those
/// with no purpose, `:289-302`) give each row a representative `start` from
/// its out period and `end` from its in period (left merges, `:305-323`);
/// duplicates are dropped keeping the first (`:346-348`), and `duration =
/// end - start` (`:352-354`). Without segments: distinct (out_period,
/// in_period, duration) per tour (`:365-382`).
pub fn dedupe_alt_tdd(
    alt_tdd: &Frame,
    segments: Option<&[TddSegment]>,
    tour_purpose: &str,
) -> Result<(Frame, bool)> {
    let out = alt_tdd
        .column("out_period")
        .ok_or_else(|| Error::new("alt_tdd has no out_period"))?;
    let inp = alt_tdd
        .column("in_period")
        .ok_or_else(|| Error::new("alt_tdd has no in_period"))?;
    let out_codes = cat_codes(out, "out_period")?;
    let in_codes = cat_codes(inp, "in_period")?;
    let cats = cat_categories(out);
    let ids = &alt_tdd.index.values;
    let n = ids.len();
    let mut keep: Vec<usize> = Vec::new();
    match segments {
        Some(segs) => {
            // vectorize_tour_scheduling.py:289-302
            let mut rows: Vec<&TddSegment> = segs
                .iter()
                .filter(|s| s.tour_purpose.as_deref() == Some(tour_purpose))
                .collect();
            if rows.is_empty() {
                rows = segs.iter().filter(|s| s.tour_purpose.is_none()).collect();
            }
            if rows.is_empty() {
                bail!(
                    "no segments found for tour purpose {tour_purpose} in tour_departure_and_duration_segments"
                );
            }
            // vectorize_tour_scheduling.py:274-276: astype(out_period dtype)
            // turns a label that is not a period into NaN, which never matches.
            let rep = |code: i32, pick: fn(&TddSegment) -> i8| -> Result<i8> {
                let label = (code >= 0).then(|| cats[code as usize].as_str());
                let hits: Vec<i8> = rows
                    .iter()
                    .filter(|s| label.is_some() && s.time_period.as_deref() == label)
                    .map(|s| pick(s))
                    .collect();
                match hits.as_slice() {
                    [one] => Ok(*one),
                    [] => bail!(
                        "tour_departure_and_duration_segments has no row for period {label:?} of purpose {tour_purpose} (upstream would carry NaN)"
                    ),
                    _ => bail!(
                        "tour_departure_and_duration_segments has several rows for period {label:?} of purpose {tour_purpose}"
                    ),
                }
            };
            let mut start = Vec::with_capacity(n);
            let mut end = Vec::with_capacity(n);
            for i in 0..n {
                start.push(rep(out_codes[i], |s| s.start)?);
                end.push(rep(in_codes[i], |s| s.end)?);
            }
            // vectorize_tour_scheduling.py:346: drop_duplicates over
            // (tour_id, out_period, in_period, start, end), keeping the first.
            let mut seen: std::collections::HashSet<(i64, i32, i32, i8, i8)> =
                std::collections::HashSet::new();
            for i in 0..n {
                if seen.insert((ids[i], out_codes[i], in_codes[i], start[i], end[i])) {
                    keep.push(i);
                }
            }
            let mut f = Frame::new(Rc::new(tm_expr::Index {
                name: alt_tdd.index.name.clone(),
                values: keep.iter().map(|&i| ids[i]).collect(),
            }));
            f.set("out_period", out.take(&keep));
            f.set("in_period", inp.take(&keep));
            let s = Column::I8(keep.iter().map(|&i| start[i]).collect());
            let e = Column::I8(keep.iter().map(|&i| end[i]).collect());
            // vectorize_tour_scheduling.py:352-354
            let d = duration_column(&e, &s)?;
            f.set("start", s);
            f.set("end", e);
            f.set("duration", d);
            Ok((f, false))
        }
        None => {
            // vectorize_tour_scheduling.py:368-382
            let dur = alt_tdd
                .column("duration")
                .and_then(Column::to_i64)
                .ok_or_else(|| Error::new("alt_tdd has no integer duration"))?;
            let mut seen: std::collections::HashSet<(i64, i32, i32, i64)> =
                std::collections::HashSet::new();
            for i in 0..n {
                if seen.insert((ids[i], out_codes[i], in_codes[i], dur[i])) {
                    keep.push(i);
                }
            }
            let mut f = Frame::new(Rc::new(tm_expr::Index {
                name: alt_tdd.index.name.clone(),
                values: keep.iter().map(|&i| ids[i]).collect(),
            }));
            f.set("out_period", out.take(&keep));
            f.set("in_period", inp.take(&keep));
            f.set(
                "duration",
                alt_tdd.column("duration").expect("checked").take(&keep),
            );
            Ok((f, true))
        }
    }
}

fn redupe_keys(f: &Frame, with_duration: bool) -> Result<Vec<RedupeKey>> {
    let out = cat_codes(f.column("out_period").expect("present"), "out_period")?;
    let inp = cat_codes(f.column("in_period").expect("present"), "in_period")?;
    let dur = if with_duration {
        Some(
            f.column("duration")
                .and_then(Column::to_i64)
                .ok_or_else(|| Error::new("no integer duration"))?,
        )
    } else {
        None
    };
    Ok((0..f.len())
        .map(|i| {
            (
                f.index.values[i],
                out[i],
                inp[i],
                dur.as_ref().map(|d| d[i]),
            )
        })
        .collect())
}

/// `_compute_logsums` (`vectorize_tour_scheduling.py:140-263`) without
/// park-and-ride: the tour mode choice logsum of each row of `alt_tdd`
/// (joined with its tour, `:161`) for `tour_purpose`, after the logsum
/// preprocessor named by `LOGSUM_PREPROCESSOR` (`:218-235`, which draws the
/// lognormal wait times from the `tours` channel). The skim wrappers read
/// `home_zone_id` and the purpose's destination column (`:194-201`).
pub fn compute_logsums(
    p: &mut Pipeline,
    alt_tdd: &Frame,
    tours_merged: &Frame,
    tour_purpose: &str,
    model: &TourSchedulingSettings,
) -> Result<Vec<f64>> {
    let Some(logsum_file) = &model.logsum_settings else {
        bail!("{}: logsums need LOGSUM_SETTINGS", model.file);
    };
    let logsum_settings =
        TourModeSettings::from_settings(&p.config().model_settings(logsum_file)?)?;
    // vectorize_tour_scheduling.py:161
    let choosers = join_sampled_alternatives(alt_tdd, tours_merged)?;
    // vectorize_tour_scheduling.py:168-176
    let dest_col_name = match &model.destination_for_tour_purpose {
        Some(d) => match d.get(tour_purpose) {
            Some(c) => c.to_string(),
            None => bail!(
                "{}: DESTINATION_FOR_TOUR_PURPOSE has no column for purpose {tour_purpose}",
                model.file
            ),
        },
        None => bail!(
            "expected string or dict DESTINATION_FOR_TOUR_PURPOSE model_setting for {tour_purpose}"
        ),
    };
    let logsum_model = LogsumModel::load(
        p,
        logsum_file,
        &logsum_settings,
        tour_purpose,
        &model.logsum_preprocessor,
    )?;
    // vectorize_tour_scheduling.py:204-214: constants, skims, coefficients.
    // The three sets of names do not overlap, so their order does not matter.
    let mut locals = logsum_model.locals.clone();
    locals.extend(setup_skims("home_zone_id", &dest_col_name));
    let mut table = table_from_frame("choosers", &choosers)?;
    if let Some(pre) = &logsum_model.preprocessor {
        assign_columns(p, &mut table, pre, &locals)?;
    }
    let frame = Rc::new(Frame::from_table(&table));
    simple_simulate_logsums(
        p,
        frame,
        &logsum_model.spec,
        logsum_model.nest.as_ref(),
        &locals,
    )
}

/// `compute_tour_scheduling_logsums` (`vectorize_tour_scheduling.py:395-526`):
/// adds `out_period`, `in_period`, and `duration` to `alt_tdd` (`:424-431`),
/// computes logsums for the deduplicated period pairs, and returns one
/// logsum per row of `alt_tdd` (`:478-499`).
pub fn compute_tour_scheduling_logsums(
    p: &mut Pipeline,
    alt_tdd: &mut Frame,
    tours_merged: &Frame,
    tour_purpose: &str,
    model: &TourSchedulingSettings,
) -> Result<Vec<f64>> {
    // vectorize_tour_scheduling.py:421-431
    if alt_tdd.has("out_period") || alt_tdd.has("in_period") {
        bail!("alt_tdd already has out_period or in_period");
    }
    let start = alt_tdd
        .column("start")
        .ok_or_else(|| Error::new("alt_tdd has no start"))?
        .clone();
    let end = alt_tdd
        .column("end")
        .ok_or_else(|| Error::new("alt_tdd has no end"))?
        .clone();
    alt_tdd.set("out_period", period_labels(p, &start, "start")?);
    alt_tdd.set("in_period", period_labels(p, &end, "end")?);
    alt_tdd.set("duration", duration_column(&end, &start)?);

    let segments = tdd_alt_segments(p)?;
    let (deduped, with_duration) = dedupe_alt_tdd(alt_tdd, segments.as_deref(), tour_purpose)?;
    let deduped_logsums = compute_logsums(p, &deduped, tours_merged, tour_purpose, model)?;
    if deduped_logsums.len() != deduped.len() {
        bail!("logsums do not line up with the deduplicated alternatives");
    }
    // vectorize_tour_scheduling.py:478-499: a left merge on the keys.
    let mut by_key: HashMap<RedupeKey, f64> = HashMap::with_capacity(deduped.len());
    for (k, v) in redupe_keys(&deduped, with_duration)?
        .into_iter()
        .zip(deduped_logsums)
    {
        if by_key.insert(k, v).is_some() {
            bail!("deduplicated alternatives repeat a key; upstream's merge would add rows");
        }
    }
    Ok(redupe_keys(alt_tdd, with_duration)?
        .iter()
        .map(|k| by_key.get(k).copied().unwrap_or(f64::NAN))
        .collect())
}

/// Whether the settings ask for a destination column per purpose in a form
/// upstream accepts (`skims_for_logsums`, `vectorize_tour_scheduling.py:103-111`).
pub fn check_destination_setting(model: &TourSchedulingSettings, purpose: &str) -> Result<()> {
    match &model.destination_for_tour_purpose {
        Some(DestinationForPurpose::One(_)) | Some(DestinationForPurpose::ByPurpose(_)) => Ok(()),
        None => bail!(
            "expected string or dict DESTINATION_FOR_TOUR_PURPOSE model_setting for {purpose}"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_expr::Index;

    fn cat(codes: Vec<i32>) -> Column {
        Column::Cat {
            codes,
            categories: ["EA", "AM", "MD", "PM", "EV"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ordered: false,
        }
    }

    fn seg(purpose: Option<&str>, period: &str, start: i8, end: i8) -> TddSegment {
        TddSegment {
            tour_purpose: purpose.map(str::to_string),
            time_period: Some(period.to_string()),
            start,
            end,
        }
    }

    #[test]
    fn dedupe_with_segments_keeps_first_period_pairs() {
        let mut f = Frame::new(Index::new(Some("tour_id"), vec![7, 7, 7, 9]));
        f.set("start", Column::I8(vec![6, 7, 7, 6]));
        f.set("end", Column::I8(vec![10, 10, 11, 10]));
        f.set("out_period", cat(vec![1, 1, 1, 1]));
        f.set("in_period", cat(vec![2, 2, 2, 2]));
        let segs = vec![
            seg(Some("work"), "AM", 6, 8),
            seg(Some("work"), "MD", 10, 13),
            seg(None, "AM", 1, 2),
            seg(None, "MD", 3, 4),
        ];
        let (d, dur) = dedupe_alt_tdd(&f, Some(&segs), "work").unwrap();
        assert!(!dur);
        assert_eq!(d.index.values, vec![7, 9]);
        assert_eq!(
            d.names,
            ["out_period", "in_period", "start", "end", "duration"]
        );
        assert_eq!(d.column("duration"), Some(&Column::I8(vec![7, 7])));
        // a purpose with no rows falls back to the rows with no purpose
        let (d2, _) = dedupe_alt_tdd(&f, Some(&segs), "univ").unwrap();
        assert_eq!(d2.column("start"), Some(&Column::I8(vec![1, 1])));
        assert_eq!(d2.column("duration"), Some(&Column::I8(vec![3, 3])));
    }

    #[test]
    fn dedupe_without_segments_splits_by_duration() {
        let mut f = Frame::new(Index::new(Some("tour_id"), vec![7, 7, 7]));
        f.set("duration", Column::I8(vec![4, 4, 5]));
        f.set("out_period", cat(vec![1, 1, 1]));
        f.set("in_period", cat(vec![2, 2, 2]));
        let (d, dur) = dedupe_alt_tdd(&f, None, "work").unwrap();
        assert!(dur);
        assert_eq!(d.len(), 2);
        assert_eq!(d.names, ["out_period", "in_period", "duration"]);
    }
}

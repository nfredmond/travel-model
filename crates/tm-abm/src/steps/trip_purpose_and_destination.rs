//! `trip_purpose_and_destination`
//! (`abm/models/trip_purpose_and_destination.py:61-271`): reruns trip
//! purpose and trip destination for trips that failed in
//! `trip_destination`, together with their leg mates, up to
//! `MAX_ITERATIONS` times, then drops the trips that still fail and repairs
//! their legs ([`crate::trips::cleanup_failed_trips`]).
//!
//! When `trip_destination` left a `failed` column with no failed trip (as in
//! every `prototype_mtc` reference run), the step only drops `failed`.
//!
//! Not ported (refused): saved destination sample tables and estimation.

use tm_core::table::{Column, Table};

use crate::config::Preprocessor;
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_tables, assign_in_place};
use crate::steps::trip_destination::{TripDestinationSettings, run_trip_destination, tours_merged};
use crate::steps::trip_purpose::{TripPurposeSettings, run_trip_purpose};
use crate::trips::{cleanup_failed_trips, flag_failed_trip_leg_mates};

/// `TRIP_RESULT_COLUMNS` (`trip_purpose_and_destination.py:149`).
const TRIP_RESULT_COLUMNS: [&str; 4] = ["purpose", "destination", "origin", "failed"];

fn bools(t: &Table, name: &str) -> Result<Vec<bool>> {
    match t.column(name)? {
        Column::Bool(v) => Ok(v.clone()),
        other => bail!("{}.{name} is {}, expected bool", t.name(), other.dtype()),
    }
}

/// `tours_merged_df[tours_merged_df.index.isin(trips_df.tour_id)]`.
fn tours_of(tours_merged: &Table, trips: &Table) -> Result<Table> {
    let Some(mut ids) = trips.column("tour_id")?.to_i64() else {
        bail!("trips.tour_id is not an integer column");
    };
    ids.sort_unstable();
    ids.dedup();
    let rows: Vec<usize> = (0..tours_merged.len())
        .filter(|&i| ids.binary_search(&tours_merged.index()[i]).is_ok())
        .collect();
    Ok(tours_merged.take(&rows))
}

/// `trips_df[TRIP_RESULT_COLUMNS]` for the rows at `rows`.
fn result_columns(t: &Table, rows: &[usize]) -> Result<Table> {
    let mut out = Table::new(
        t.name(),
        t.index_name(),
        rows.iter().map(|&i| t.index()[i]).collect(),
    );
    for c in TRIP_RESULT_COLUMNS {
        let col = t
            .column(c)
            .map_err(|e| Error::new(e.to_string()).context("trips_df[TRIP_RESULT_COLUMNS]"))?;
        out.set(c, col.take(rows))?;
    }
    Ok(out)
}

/// `pd.concat` of two columns: same dtypes concatenate; categoricals with
/// different categories become object strings, as pandas does.
fn concat_column(a: &Column, b: &Column) -> Result<Column> {
    macro_rules! join {
        ($v:ident, $x:expr, $y:expr) => {{
            let mut out = $x.clone();
            out.extend($y.iter().cloned());
            Column::$v(out)
        }};
    }
    Ok(match (a, b) {
        (Column::Bool(x), Column::Bool(y)) => join!(Bool, x, y),
        (Column::I32(x), Column::I32(y)) => join!(I32, x, y),
        (Column::I64(x), Column::I64(y)) => join!(I64, x, y),
        (Column::F64(x), Column::F64(y)) => join!(F64, x, y),
        (Column::Str(x), Column::Str(y)) => join!(Str, x, y),
        (
            Column::Cat {
                codes: x,
                categories: cx,
                ordered: ox,
            },
            Column::Cat {
                codes: y,
                categories: cy,
                ordered: oy,
            },
        ) if cx == cy && ox == oy => {
            let mut codes = x.clone();
            codes.extend(y.iter().copied());
            Column::Cat {
                codes,
                categories: cx.clone(),
                ordered: *ox,
            }
        }
        (x, y)
            if matches!(x, Column::Cat { .. } | Column::Str(_))
                && matches!(y, Column::Cat { .. } | Column::Str(_)) =>
        {
            let mut l = tm_expr::array::labels(x).map_err(|e| Error::new(e.message))?;
            l.extend(tm_expr::array::labels(y).map_err(|e| Error::new(e.message))?);
            Column::Str(l)
        }
        (x, y) => bail!(
            "concatenating a {} column with a {} column is not supported",
            x.dtype(),
            y.dtype()
        ),
    })
}

fn concat_tables(parts: &[Table]) -> Result<Table> {
    let Some(first) = parts.first() else {
        bail!("no processed trips to concatenate");
    };
    let mut out = first.clone();
    for t in &parts[1..] {
        let mut index = out.index().to_vec();
        index.extend_from_slice(t.index());
        let mut next = Table::new(out.name(), out.index_name(), index);
        for c in out.column_names() {
            next.set(c, concat_column(out.column(c)?, t.column(c)?)?)?;
        }
        out = next;
    }
    Ok(out)
}

/// `run_trip_purpose_and_destination`
/// (`trip_purpose_and_destination.py:22-51`): purpose, then destination.
/// The table passed in keeps the new purposes (`trips_df["purpose"] =
/// choices`) and any new `primary_purpose` category, as upstream's frame
/// does; the destination model returns a new, sorted table.
fn run_trip_purpose_and_destination(
    p: &mut Pipeline,
    trips: &mut Table,
    tours_merged: &Table,
    purpose_settings: &TripPurposeSettings,
    destination_settings: &TripDestinationSettings,
    trace_label: &str,
) -> Result<Table> {
    let choices = run_trip_purpose(
        p,
        trips,
        purpose_settings,
        &format!("{trace_label}.purpose"),
    )?;
    trips.set("purpose", choices)?;
    run_trip_destination(
        p,
        trips,
        tours_merged,
        destination_settings,
        &format!("{trace_label}.destination"),
    )
}

/// The `trip_purpose_and_destination` step
/// (`trip_purpose_and_destination.py:61-271`) without estimation or saved
/// sample tables.
pub fn trip_purpose_and_destination(p: &mut Pipeline) -> Result<()> {
    let trace_label = "trip_purpose_and_destination";
    let raw = p
        .config()
        .model_settings("trip_purpose_and_destination.yaml")?;
    let max_iterations = raw.opt_i64("MAX_ITERATIONS")?.unwrap_or(5);
    // trip_purpose_and_destination.py:80-87
    let td_raw = p.config().model_settings("trip_destination.yaml")?;
    let want_samples = p
        .config()
        .settings()
        .get("want_dest_choice_sample_tables")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if want_samples && td_raw.opt_str("DEST_CHOICE_SAMPLE_TABLE_NAME")?.is_some() {
        bail!(
            "want_dest_choice_sample_tables (saving the trip destination sample) is not supported"
        );
    }

    let mut trips = p.dataframe("trips")?;
    // trip_purpose_and_destination.py:94-96
    if trips.is_empty() {
        return Ok(());
    }
    // trip_purpose_and_destination.py:100
    if max_iterations <= 0 {
        bail!("MAX_ITERATIONS must be positive (found {max_iterations})");
    }
    let mut tm = tours_merged(p)?;
    // `trips_df` starts as the pipeline's own frame (`trips_df = trips`), so
    // until it is reassigned every change to it is a change to `trips`.
    let mut work = trips.clone();
    let mut aliased = true;

    // trip_purpose_and_destination.py:102-129
    if trips.has("destination") {
        if !trips.has("failed") {
            return Ok(());
        }
        let failed = bools(&trips, "failed")?;
        if !failed.iter().any(|&f| f) {
            trips.drop("failed")?;
            return p.add_table(trips);
        }
        flag_failed_trip_leg_mates(&mut trips, "failed")?;
        let failed = bools(&trips, "failed")?;
        let rows: Vec<usize> = (0..trips.len()).filter(|&i| failed[i]).collect();
        work = trips.take(&rows);
        aliased = false;
        tm = tours_of(&tm, &work)?;
    }

    let purpose_settings = TripPurposeSettings::read(p, "trip_purpose.yaml")?;
    let destination_settings = TripDestinationSettings::read(p, "trip_destination.yaml")?;
    let testing_fail = p
        .config()
        .settings()
        .get("testing_fail_trip_destination")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // trip_purpose_and_destination.py:146-218
    let mut processed: Vec<Table> = Vec::new();
    let mut i = 0i64;
    loop {
        i += 1;
        for c in TRIP_RESULT_COLUMNS {
            if work.has(c) {
                work.drop(c)?;
            }
        }
        let label = format!("{trace_label}.i{i}");
        let mut purposed = work.clone();
        let result = run_trip_purpose_and_destination(
            p,
            &mut purposed,
            &tm,
            &purpose_settings,
            &destination_settings,
            &label,
        );
        if aliased {
            // The deletions, the purpose column, and the primary_purpose
            // categories reached the pipeline's frame.
            trips = purposed;
            aliased = false;
        }
        work = result?;

        // trip_purpose_and_destination.py:166-174
        if testing_fail && i == 1 && !bools(&work, "failed")?.iter().any(|&f| f) {
            let num = crate::steps::trip_purpose::ints(&work, "trip_num")?;
            let count = crate::steps::trip_purpose::ints(&work, "trip_count")?;
            let origin = crate::steps::trip_purpose::ints(&work, "origin")?;
            let fail_o = (0..work.len())
                .filter(|&r| num[r] < count[r])
                .map(|r| origin[r])
                .max();
            let f: Vec<bool> = (0..work.len())
                .map(|r| Some(origin[r]) == fail_o && num[r] < count[r])
                .collect();
            work.set("failed", Column::Bool(f))?;
        }

        let failed = bools(&work, "failed")?;
        let all: Vec<usize> = (0..work.len()).collect();
        // trip_purpose_and_destination.py:178-184
        if !failed.iter().any(|&f| f) {
            processed.push(result_columns(&work, &all)?);
            break;
        }
        // trip_purpose_and_destination.py:194-204: give up, keeping the
        // failures, before leg mates are failed.
        if i >= max_iterations {
            processed.push(result_columns(&work, &all)?);
            break;
        }
        // trip_purpose_and_destination.py:207-214
        flag_failed_trip_leg_mates(&mut work, "failed")?;
        let failed = bools(&work, "failed")?;
        let good: Vec<usize> = (0..work.len()).filter(|&r| !failed[r]).collect();
        processed.push(result_columns(&work, &good)?);
        let bad: Vec<usize> = (0..work.len()).filter(|&r| failed[r]).collect();
        work = work.take(&bad);
        tm = tours_of(&tm, &work)?;
    }

    // trip_purpose_and_destination.py:221-243
    let processed = concat_tables(&processed)?;
    let frame = tm_expr::value::Frame::from_table(&processed);
    assign_in_place(&mut trips, &frame)?;
    let trips = cleanup_failed_trips(trips)?;
    p.add_table(trips)?;

    // trip_purpose_and_destination.py:266-271
    let annotate: Vec<(&'static str, Option<Preprocessor>)> =
        ["trips", "tours", "vehicles", "persons", "households"]
            .into_iter()
            .map(|t| Ok((t, raw.preprocessor(&format!("annotate_{t}"))?)))
            .collect::<Result<_>>()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &[])
}

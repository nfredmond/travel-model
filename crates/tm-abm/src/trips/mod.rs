//! Trips: creation from tours, cleanup of failed trips, and probabilistic
//! scheduling, ported from ActivitySim 1.6.0.
//!
//! - This file ports all of `abm/models/util/trip.py`:
//!   [`failed_trip_cohorts`], [`flag_failed_trip_leg_mates`],
//!   [`cleanup_failed_trips`], [`generate_alternative_sizes`],
//!   [`get_time_windows`], [`stop_frequency_alts`], and
//!   [`initialize_from_tours`].
//! - [`probabilistic_scheduling`] ports
//!   `abm/models/util/probabilistic_scheduling.py` (departure-based mode).
//! - [`matrices`] holds the trip matrices `write_trip_matrices` builds, and
//!   their on-disk form.
//!
//! Trip tables are [`Table`]s indexed by `trip_id` with the columns upstream
//! gives them: `person_id`, `household_id`, `primary_purpose`, `trip_num`,
//! `outbound`, `trip_count`, `destination`, `origin`, `failed`, `tour_id`.

pub mod matrices;
pub mod probabilistic_scheduling;

use std::collections::HashMap;

use tm_core::table::{Column, Table};
use tm_expr::value::{Frame, Index};

use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::steps::expressions::assign_in_place;
use crate::tours::canonical_ids::set_trip_index_with;
use crate::tours::frequency::{AltLabel, FrequencyAlts};

/// The stop frequency alternatives file (`trip.py:157-163`).
pub const STOP_FREQUENCY_ALTS_FILE: &str = "stop_frequency_alternatives.csv";

/// The alternatives column that marks outbound legs (`OUTBOUND_ALT`,
/// `trip.py:177`).
pub const OUTBOUND_ALT: &str = "out";

fn bools(t: &Table, name: &str) -> Result<Vec<bool>> {
    match t.column(name)? {
        Column::Bool(v) => Ok(v.clone()),
        other => bail!("{}.{name} is {}, not bool", t.name(), other.dtype()),
    }
}

fn ints(t: &Table, name: &str) -> Result<Vec<i64>> {
    t.column(name)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{}.{name} is not an integer column", t.name())))
}

/// `failed_trip_cohorts(trips, failed)` (`trip.py:17-30`): outbound trips of
/// tours with a failed outbound trip, and inbound trips of tours with a
/// failed inbound trip. `failed` is aligned with the rows of `trips`.
pub fn failed_trip_cohorts(trips: &Table, failed: &[bool]) -> Result<Vec<bool>> {
    if failed.len() != trips.len() {
        bail!(
            "failed_trip_cohorts: {} flags for {} trips",
            failed.len(),
            trips.len()
        );
    }
    let tour_id = ints(trips, "tour_id")?;
    let outbound = bools(trips, "outbound")?;
    // trip.py:19-26: tours with a failed trip in each direction. A sorted
    // list keeps lookups deterministic.
    let mut bad_out: Vec<i64> = Vec::new();
    let mut bad_in: Vec<i64> = Vec::new();
    for i in 0..trips.len() {
        if failed[i] {
            if outbound[i] {
                bad_out.push(tour_id[i]);
            } else {
                bad_in.push(tour_id[i]);
            }
        }
    }
    bad_out.sort_unstable();
    bad_in.sort_unstable();
    Ok((0..trips.len())
        .map(|i| {
            let set = if outbound[i] { &bad_out } else { &bad_in };
            set.binary_search(&tour_id[i]).is_ok()
        })
        .collect())
}

/// `flag_failed_trip_leg_mates(trips_df, col_name)` (`trip.py:33-41`): set
/// the bool column `col_name` to true for the trips that did not fail but
/// share a tour and direction with a trip that did (the `failed` column).
pub fn flag_failed_trip_leg_mates(trips: &mut Table, col_name: &str) -> Result<()> {
    let failed = bools(trips, "failed")?;
    let cohorts = failed_trip_cohorts(trips, &failed)?;
    // trip.py:41: trips_df.loc[mask, col_name] = True
    let mut col = match trips.column(col_name) {
        Ok(Column::Bool(v)) => v.clone(),
        Ok(other) => bail!(
            "flag_failed_trip_leg_mates: {}.{col_name} is {}, not bool",
            trips.name(),
            other.dtype()
        ),
        Err(_) => bail!(
            "flag_failed_trip_leg_mates: {} has no column '{col_name}' (pandas would add an object column)",
            trips.name()
        ),
    };
    for i in 0..trips.len() {
        if cohorts[i] && !failed[i] {
            col[i] = true;
        }
    }
    trips.set(col_name, Column::Bool(col))?;
    Ok(())
}

/// The rows of a table at `positions`, keeping its name and index name.
fn take_rows(t: &Table, positions: &[usize]) -> Table {
    t.take(positions)
}

/// `cleanup_failed_trips(state, trips)` (`trip.py:54-105`): drop the trips
/// whose `failed` flag is set and repair their leg mates.
///
/// When any trip failed: the leg mates of failed trips (`patch`, from
/// [`flag_failed_trip_leg_mates`]) get `trip_num` renumbered from 1 in
/// `trip_id` order within each tour and direction (`grouped.cumcount() + 1`,
/// `:79-80`) and `trip_count` set to the size of that group (`:82-84`),
/// merged back with `assign_in_place` (`:86-91`). Then every trip's `origin`
/// becomes the destination of the trip before it in the same tour, in table
/// order (`groupby("tour_id")["destination"].shift()`), except the first
/// outbound trip, which keeps its origin (`:95-99`). The `failed` column is
/// dropped in every case (`:103`).
pub fn cleanup_failed_trips(trips: Table) -> Result<Table> {
    let failed = bools(&trips, "failed")?;
    let mut trips = trips;
    if failed.iter().any(|&f| f) {
        // trip.py:69-70
        trips.set("patch", Column::Bool(vec![false; trips.len()]))?;
        flag_failed_trip_leg_mates(&mut trips, "patch")?;
        // trip.py:73
        let keep: Vec<usize> = (0..trips.len()).filter(|&i| !failed[i]).collect();
        trips = take_rows(&trips, &keep);
        // trip.py:76: increasing trip_id order
        let patch = bools(&trips, "patch")?;
        let mut patch_rows: Vec<usize> = (0..trips.len()).filter(|&i| patch[i]).collect();
        let ids = trips.index().to_vec();
        // sort_index is a stable sort; trip IDs are unique.
        patch_rows.sort_by_key(|&i| ids[i]);
        let tour_id = ints(&trips, "tour_id")?;
        let outbound = bools(&trips, "outbound")?;
        // trip.py:79-84: cumcount from the front and from the back.
        let mut sizes: HashMap<(i64, bool), i64> = HashMap::new();
        for &i in &patch_rows {
            *sizes.entry((tour_id[i], outbound[i])).or_insert(0) += 1;
        }
        let mut seen: HashMap<(i64, bool), i64> = HashMap::new();
        let mut trip_num = Vec::with_capacity(patch_rows.len());
        let mut trip_count = Vec::with_capacity(patch_rows.len());
        for &i in &patch_rows {
            let key = (tour_id[i], outbound[i]);
            let c = seen.entry(key).or_insert(0);
            *c += 1;
            let n = *c;
            trip_num.push(n);
            // trip_num + cumcount(ascending=False) = n + (size - n)
            trip_count.push(n + (sizes[&key] - n));
        }
        let mut patch_frame = Frame::new(Index::new(
            Some(trips.index_name()),
            patch_rows.iter().map(|&i| ids[i]).collect(),
        ));
        patch_frame.set("trip_num", Column::I64(trip_num));
        patch_frame.set("trip_count", Column::I64(trip_count));
        // trip.py:86-91
        assign_in_place(&mut trips, &patch_frame)?;

        // trip.py:95-99
        let trip_num = ints(&trips, "trip_num")?;
        let origin = ints(&trips, "origin")?;
        let destination = trips
            .column("destination")?
            .to_f64()
            .ok_or_else(|| Error::new("trips.destination is not numeric"))?;
        let mut previous: HashMap<i64, f64> = HashMap::new();
        let mut new_origin = Vec::with_capacity(trips.len());
        for i in 0..trips.len() {
            let shifted = previous.insert(tour_id_at(&trips, i)?, destination[i]);
            if trip_num[i] == 1 && outbound_at(&trips, i)? {
                new_origin.push(origin[i]);
            } else {
                // astype(int) of the float result: NaN (no earlier trip in the
                // tour) casts to i64::MIN as NumPy does on this platform.
                new_origin.push(match shifted {
                    Some(d) if d.is_finite() => d as i64,
                    _ => i64::MIN,
                });
            }
        }
        trips.set("origin", Column::I64(new_origin))?;
        // trip.py:101
        trips.drop("patch")?;
    }
    // trip.py:103
    trips.drop("failed")?;
    Ok(trips)
}

fn tour_id_at(t: &Table, i: usize) -> Result<i64> {
    match t.column("tour_id")? {
        Column::I64(v) => Ok(v[i]),
        other => other
            .to_i64()
            .map(|v| v[i])
            .ok_or_else(|| Error::new("trips.tour_id is not an integer column")),
    }
}

fn outbound_at(t: &Table, i: usize) -> Result<bool> {
    match t.column("outbound")? {
        Column::Bool(v) => Ok(v[i]),
        other => bail!("trips.outbound is {}, not bool", other.dtype()),
    }
}

/// `generate_alternative_sizes(max_duration, max_trips)` (`trip.py:108-135`):
/// `levels[trips - 1][duration]`, the number of ways to place `trips` trips in
/// a leg of `duration` periods. Level 0 is `1, 2, ...`; each further level is
/// the running sum of the level before, shifted one place.
pub fn generate_alternative_sizes(max_duration: usize, max_trips: usize) -> Vec<Vec<i64>> {
    let width = max_duration + max_trips;
    let mut levels: Vec<Vec<i64>> = Vec::with_capacity(max_trips);
    if max_trips == 0 {
        return levels;
    }
    // trip.py:128
    levels.push((1..=width as i64).collect());
    for level in 1..max_trips {
        // trip.py:131-133: np_shift(cumsum(np_shift(prev, 1)), -1). The
        // trailing NaN of the left shift falls outside the kept columns.
        let prev = &levels[level - 1];
        let mut shifted_right = vec![0i64; width];
        shifted_right[1..].copy_from_slice(&prev[..width - 1]);
        let mut cum = Vec::with_capacity(width);
        let mut s = 0i64;
        for x in shifted_right {
            s += x;
            cum.push(s);
        }
        let mut next = cum[1..].to_vec();
        next.push(0);
        levels.push(next);
    }
    // trip.py:135
    levels
        .into_iter()
        .map(|l| l[..=max_duration].to_vec())
        .collect()
}

/// `get_time_windows(residual, level)` (`trip.py:138-154`): every way to
/// split at most `residual` periods among `level` legs, as `level` rows of
/// equal length (one column per split), in upstream's order.
pub fn get_time_windows(residual: usize, level: usize) -> Vec<Vec<i64>> {
    if level <= 1 {
        // trip.py:152-153
        return vec![(0..=residual as i64).collect()];
    }
    let mut out: Vec<Vec<i64>> = vec![Vec::new(); level];
    for a in 0..=residual {
        let windows = get_time_windows(residual - a, level - 1);
        let width = windows[0].len();
        // trip.py:151: vstack([repeat(a, width), windows])
        out[0].extend(std::iter::repeat_n(a as i64, width));
        for (r, w) in windows.into_iter().enumerate() {
            out[r + 1].extend(w);
        }
    }
    out
}

/// `stop_frequency_alts` (`trip.py:157-163`): the alternatives file indexed
/// by `alt`.
pub fn stop_frequency_alts(p: &Pipeline) -> Result<FrequencyAlts> {
    FrequencyAlts::read(p, STOP_FREQUENCY_ALTS_FILE, Some("alt"))
}

/// The label of an alternative as `str` gives it.
fn alt_label(l: &AltLabel) -> String {
    match l {
        AltLabel::Str(s) => s.clone(),
        AltLabel::Int(i) => i.to_string(),
    }
}

/// `initialize_from_tours(state, tours, stop_frequency_alts,
/// addtl_tour_cols_to_preserve)` (`trip.py:166-296`): one trip per leg of
/// each tour's chosen stop frequency.
///
/// Each tour's `stop_frequency` label selects its alternatives row
/// (`stop_frequency_alts.loc[...]`, `:185`). Rows are stacked in tour order,
/// then alternatives column order (`out`, `in`, `:206`), each leg repeated
/// one more time than its stop count (`:210`, `:225`), and numbered from 1
/// within each tour and direction in row order (`cumcount() + 1`,
/// `:228-229`). Person, household, primary purpose, and the extra columns
/// come from the tour (`:231-240`). Outbound trips run from the tour origin
/// to its destination and inbound trips back (`:269-274`, both cast to
/// int64). `failed` starts false (`:275`). Trip IDs follow
/// [`set_trip_index_with`] on `tour_id`, or on the tour's row position when
/// `tour_id` repeats (pseudo-tours for logsums, `:285-293`).
pub fn initialize_from_tours(
    p: &Pipeline,
    tours: &Table,
    stop_frequency_alts: &FrequencyAlts,
    addtl_tour_cols_to_preserve: &[&str],
) -> Result<Table> {
    let max_trips_per_leg = crate::tours::canonical_ids::determine_max_trips_per_leg(p)?;
    initialize_from_tours_with(
        tours,
        stop_frequency_alts,
        addtl_tour_cols_to_preserve,
        max_trips_per_leg,
    )
}

/// [`initialize_from_tours`] with `max_trips_per_leg` given.
pub fn initialize_from_tours_with(
    tours: &Table,
    stop_frequency_alts: &FrequencyAlts,
    addtl_tour_cols_to_preserve: &[&str],
    max_trips_per_leg: i64,
) -> Result<Table> {
    // trip.py:179
    if !stop_frequency_alts
        .columns
        .iter()
        .any(|c| c == OUTBOUND_ALT)
    {
        bail!("{STOP_FREQUENCY_ALTS_FILE} has no '{OUTBOUND_ALT}' column");
    }
    let labels: Vec<String> = stop_frequency_alts.labels.iter().map(alt_label).collect();
    // trip.py:185: .loc by label; a missing label raises KeyError.
    let stop_frequency =
        crate::tours::table::labels(tours.column("stop_frequency")?, "tours.stop_frequency")?;
    let mut alt_rows = Vec::with_capacity(tours.len());
    for (i, sf) in stop_frequency.iter().enumerate() {
        let Some(sf) = sf else {
            bail!(
                "tour {} has no stop_frequency (upstream raises KeyError)",
                tours.index()[i]
            );
        };
        // .loc on a non-unique label would return several rows; the labels
        // of the alternatives file are unique.
        let Some(r) = labels.iter().position(|l| l == sf) else {
            bail!("stop_frequency '{sf}' is not an alternative in {STOP_FREQUENCY_ALTS_FILE}");
        };
        alt_rows.push(r);
    }
    // trip.py:206-229: stack, add one, repeat, number.
    let n_cols = stop_frequency_alts.columns.len();
    let mut tour_temp_index: Vec<i64> = Vec::new();
    let mut outbound: Vec<bool> = Vec::new();
    let mut trip_count: Vec<i64> = Vec::new();
    let mut trip_num: Vec<i64> = Vec::new();
    let mut counter: HashMap<(i64, bool), i64> = HashMap::new();
    for (t, &r) in alt_rows.iter().enumerate() {
        for j in 0..n_cols {
            let is_out = stop_frequency_alts.columns[j] == OUTBOUND_ALT;
            // trip.py:210
            let count = stop_frequency_alts.values[r][j] + 1;
            for _ in 0..count.max(0) {
                let c = counter.entry((t as i64, is_out)).or_insert(0);
                *c += 1;
                tour_temp_index.push(t as i64);
                outbound.push(is_out);
                trip_count.push(count);
                trip_num.push(*c);
            }
        }
    }
    let positions: Vec<usize> = tour_temp_index.iter().map(|&t| t as usize).collect();
    let n = positions.len();
    // trip.py:231-240: reindex(unique_tours[col], tour_temp_index) keeps dtypes.
    let tour_col = |name: &str| -> Result<Column> { Ok(tours.column(name)?.take(&positions)) };
    let mut trips = Table::new("trips", "", (0..n as i64).collect());
    trips.set("person_id", tour_col("person_id")?)?;
    trips.set("household_id", tour_col("household_id")?)?;
    trips.set("tour_temp_index", Column::I64(tour_temp_index.clone()))?;
    trips.set("primary_purpose", tour_col("primary_purpose")?)?;
    trips.set("trip_num", Column::I64(trip_num))?;
    trips.set("outbound", Column::Bool(outbound.clone()))?;
    trips.set("trip_count", Column::I64(trip_count))?;
    for c in addtl_tour_cols_to_preserve {
        trips.set(c, tour_col(c)?)?;
    }
    // trip.py:269-274: .astype(np.int64) of the tour origin and destination.
    let as_int64 = |name: &str| -> Result<Vec<i64>> {
        let v = tours
            .column(name)?
            .to_f64()
            .ok_or_else(|| Error::new(format!("tours.{name} is not numeric")))?;
        positions
            .iter()
            .map(|&p| {
                let x = v[p];
                if x.is_finite() {
                    Ok(x.trunc() as i64)
                } else {
                    bail!(
                        "tour {} has {name} {x}, which astype(np.int64) cannot convert",
                        tours.index()[p]
                    )
                }
            })
            .collect()
    };
    let tour_destination = as_int64("destination")?;
    let tour_origin = as_int64("origin")?;
    let destination: Vec<i64> = (0..n)
        .map(|i| {
            if outbound[i] {
                tour_destination[i]
            } else {
                tour_origin[i]
            }
        })
        .collect();
    let origin: Vec<i64> = (0..n)
        .map(|i| {
            if outbound[i] {
                tour_origin[i]
            } else {
                tour_destination[i]
            }
        })
        .collect();
    trips.set("destination", Column::I64(destination))?;
    trips.set("origin", Column::I64(origin))?;
    trips.set("failed", Column::Bool(vec![false; n]))?;
    // trip.py:278: replace the temporary tour identifier with tour_id.
    let tour_ids: Vec<i64> = positions.iter().map(|&p| tours.index()[p]).collect();
    trips.set("tour_id", Column::I64(tour_ids.clone()))?;
    // trip.py:285-291: tour_id repeats only for pseudo-tours.
    let trip_num = ints(&trips, "trip_num")?;
    let mut keys: Vec<(i64, bool, i64)> = (0..n)
        .map(|i| (tour_ids[i], outbound[i], trip_num[i]))
        .collect();
    keys.sort_unstable();
    let repeats = keys.windows(2).any(|w| w[0] == w[1]);
    let index_column = if repeats {
        "tour_temp_index"
    } else {
        "tour_id"
    };
    // trip.py:293-294
    set_trip_index_with(&mut trips, index_column, max_trips_per_leg)?;
    trips.drop("tour_temp_index")?;
    Ok(trips)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trips_table() -> Table {
        // Tour 10: outbound 1, 2 (2 failed), inbound 1, 2, 3 (1 failed).
        // Tour 20: outbound 1, inbound 1, nothing failed.
        let mut t = Table::new("trips", "trip_id", vec![81, 82, 85, 86, 87, 161, 165]);
        t.set("tour_id", Column::I64(vec![10, 10, 10, 10, 10, 20, 20]))
            .unwrap();
        t.set(
            "outbound",
            Column::Bool(vec![true, true, false, false, false, true, false]),
        )
        .unwrap();
        t.set("trip_num", Column::I64(vec![1, 2, 1, 2, 3, 1, 1]))
            .unwrap();
        t.set("trip_count", Column::I64(vec![2, 2, 3, 3, 3, 1, 1]))
            .unwrap();
        t.set("origin", Column::I64(vec![1, 5, 2, 6, 7, 3, 4]))
            .unwrap();
        t.set("destination", Column::I64(vec![5, 2, 6, 7, 1, 4, 3]))
            .unwrap();
        t.set(
            "failed",
            Column::Bool(vec![false, true, true, false, false, false, false]),
        )
        .unwrap();
        t
    }

    #[test]
    fn cohorts_follow_tour_and_direction() {
        let t = trips_table();
        let failed = bools(&t, "failed").unwrap();
        let c = failed_trip_cohorts(&t, &failed).unwrap();
        assert_eq!(c, vec![true, true, true, true, true, false, false]);
        let only_in = vec![false, false, false, true, false, false, false];
        let c = failed_trip_cohorts(&t, &only_in).unwrap();
        assert_eq!(c, vec![false, false, true, true, true, false, false]);
    }

    #[test]
    fn leg_mates_are_flagged() {
        let mut t = trips_table();
        t.set("patch", Column::Bool(vec![false; 7])).unwrap();
        flag_failed_trip_leg_mates(&mut t, "patch").unwrap();
        assert_eq!(
            t.column("patch").unwrap(),
            &Column::Bool(vec![true, false, false, true, true, false, false])
        );
        assert!(flag_failed_trip_leg_mates(&mut t, "missing").is_err());
    }

    /// Worked through pandas by hand: failed trips go, leg mates renumber,
    /// origins chain from the previous destination in the tour.
    #[test]
    fn cleanup_drops_and_repairs() {
        let out = cleanup_failed_trips(trips_table()).unwrap();
        assert_eq!(out.index(), [81, 86, 87, 161, 165]);
        assert_eq!(
            out.column_names(),
            [
                "tour_id",
                "outbound",
                "trip_num",
                "trip_count",
                "origin",
                "destination"
            ]
        );
        assert_eq!(
            out.column("trip_num").unwrap(),
            &Column::I64(vec![1, 1, 2, 1, 1])
        );
        assert_eq!(
            out.column("trip_count").unwrap(),
            &Column::I64(vec![1, 2, 2, 1, 1])
        );
        // 81 keeps its origin; 86 follows 81 (dest 5); 87 follows 86 (dest 7);
        // 161 keeps; 165 follows 161 (dest 4).
        assert_eq!(
            out.column("origin").unwrap(),
            &Column::I64(vec![1, 5, 7, 3, 4])
        );
    }

    #[test]
    fn cleanup_without_failures_only_drops_the_flag() {
        let mut t = trips_table();
        t.set("failed", Column::Bool(vec![false; 7])).unwrap();
        let out = cleanup_failed_trips(t.clone()).unwrap();
        assert_eq!(out.index(), t.index());
        assert!(!out.has("failed"));
        assert_eq!(out.column("origin").unwrap(), t.column("origin").unwrap());
    }

    /// The counts in ActivitySim's own test
    /// (`abm/test/test_misc/test_trip_utils.py`).
    #[test]
    fn time_windows_match_upstream_counts() {
        for (duration, levels, expected) in [
            (24, 3, 2925),
            (24, 2, 325),
            (24, 1, 25),
            (48, 3, 20825),
            (48, 2, 1225),
            (48, 1, 49),
        ] {
            let w = get_time_windows(duration, levels);
            assert_eq!(w.len(), levels);
            assert_eq!(w[0].len(), expected);
            let mut cols: Vec<Vec<i64>> = (0..expected)
                .map(|j| w.iter().map(|r| r[j]).collect())
                .collect();
            assert!(
                cols.iter()
                    .all(|c| c.iter().sum::<i64>() <= duration as i64)
            );
            cols.sort();
            cols.dedup();
            assert_eq!(cols.len(), expected);
        }
        assert_eq!(
            get_time_windows(2, 2),
            vec![vec![0, 0, 0, 1, 1, 2], vec![0, 1, 2, 0, 1, 0]]
        );
    }

    /// `generate_alternative_sizes(4, 3)` as NumPy computes it.
    #[test]
    fn alternative_sizes() {
        assert_eq!(
            generate_alternative_sizes(4, 3),
            vec![
                vec![1, 2, 3, 4, 5],
                vec![1, 3, 6, 10, 15],
                vec![1, 4, 10, 20, 35],
            ]
        );
    }

    #[test]
    fn trips_from_tours() {
        let alts = FrequencyAlts {
            labels: vec![
                AltLabel::Str("0out_0in".into()),
                AltLabel::Str("1out_2in".into()),
            ],
            columns: vec!["out".into(), "in".into()],
            values: vec![vec![0, 0], vec![1, 2]],
        };
        let mut tours = Table::new("tours", "tour_id", vec![100, 7]);
        tours
            .set(
                "stop_frequency",
                Column::Str(vec![Some("1out_2in".into()), Some("0out_0in".into())]),
            )
            .unwrap();
        tours.set("person_id", Column::I64(vec![3, 4])).unwrap();
        tours.set("household_id", Column::I64(vec![1, 2])).unwrap();
        tours
            .set(
                "primary_purpose",
                Column::Str(vec![Some("work".into()), Some("eat".into())]),
            )
            .unwrap();
        tours.set("origin", Column::F64(vec![1.0, 2.0])).unwrap();
        tours
            .set("destination", Column::F64(vec![9.0, 8.0]))
            .unwrap();
        let t = initialize_from_tours_with(&tours, &alts, &[], 4).unwrap();
        assert_eq!(
            t.column_names(),
            [
                "person_id",
                "household_id",
                "primary_purpose",
                "trip_num",
                "outbound",
                "trip_count",
                "destination",
                "origin",
                "failed",
                "tour_id"
            ]
        );
        // tour 100: 2 outbound, 3 inbound; tour 7: 1 and 1.
        assert_eq!(t.index(), [801, 802, 805, 806, 807, 57, 61]);
        assert_eq!(t.index_name(), "trip_id");
        assert_eq!(
            t.column("trip_count").unwrap(),
            &Column::I64(vec![2, 2, 3, 3, 3, 1, 1])
        );
        assert_eq!(
            t.column("destination").unwrap(),
            &Column::I64(vec![9, 9, 1, 1, 1, 8, 2])
        );
        assert_eq!(
            t.column("origin").unwrap(),
            &Column::I64(vec![1, 1, 9, 9, 9, 2, 8])
        );
    }
}

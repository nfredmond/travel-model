//! `trip_scheduling` (`abm/models/trip_scheduling.py`): each trip gets a
//! departure period from probability tables by tour purpose, direction,
//! tour hour, and trip number, inside its tour's window.

use std::collections::{HashMap, HashSet};

use tm_core::table::{Column, Table};

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::pipeline::Pipeline;
use crate::steps::expressions::annotate_tables;
use crate::tours::table::labels;
use crate::trips::probabilistic_scheduling::{
    JoinKey, PROBS_JOIN_COLUMNS_DEPARTURE_BASED, ProbsSpec, SchedulingChoices, SchedulingChoosers,
    join_keys, make_scheduling_choices,
};
use crate::trips::{cleanup_failed_trips, failed_trip_cohorts};

/// `NO_TRIP_ID` (`trip_scheduling.py:33`).
const NO_TRIP_ID: i64 = 0;

/// `FAILFIX` choices (`trip_scheduling.py:38-41`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failfix {
    /// `choose_most_initial`: in the last iteration a trip without a choice
    /// departs at its earliest (outbound) or latest (inbound) period.
    ChooseMostInitial,
    /// `drop_and_cleanup`: trips without a choice are dropped and their leg
    /// mates repaired ([`cleanup_failed_trips`]).
    DropAndCleanup,
    /// Any other value: unscheduled trips are an error after the last
    /// iteration (`trip_scheduling.py:660-664`).
    Other,
}

/// `TripSchedulingSettings` (`trip_scheduling.py:430-459`).
#[derive(Clone, Debug)]
pub struct TripSchedulingSettings {
    pub raw: ModelSettings,
    pub probs_spec: String,
    pub failfix: Failfix,
    pub max_iterations: i64,
    pub depart_alt_base: i64,
    pub probs_join_cols: Vec<String>,
    /// `logic_version`, 1 when unset (`_logic_version`, `:56-69`).
    pub logic_version: i64,
}

impl TripSchedulingSettings {
    pub fn read(p: &Pipeline, file: &str) -> Result<TripSchedulingSettings> {
        let raw = p.config().model_settings(file)?;
        let mode = raw
            .opt_str("scheduling_mode")?
            .unwrap_or_else(|| "departure".to_string());
        if mode != "departure" {
            bail!("{file}: scheduling_mode '{mode}' is not supported; only 'departure' is ported");
        }
        // The preprocessor annotates the trips of each leg before each trip
        // number (:288-296); prototype_mtc sets none.
        if raw.preprocessor("preprocessor")?.is_some() {
            bail!("{file}: a trip scheduling preprocessor is not supported");
        }
        let failfix = match raw.opt_str("FAILFIX")?.as_deref() {
            None | Some("choose_most_initial") => Failfix::ChooseMostInitial,
            Some("drop_and_cleanup") => Failfix::DropAndCleanup,
            Some(_) => Failfix::Other,
        };
        let probs_join_cols = match raw.get("probs_join_cols") {
            None | Some(crate::yaml::Value::Null) => PROBS_JOIN_COLUMNS_DEPARTURE_BASED
                .iter()
                .map(|s| s.to_string())
                .collect(),
            Some(_) => raw.str_list("probs_join_cols")?,
        };
        let logic_version = raw.opt_i64("logic_version")?.unwrap_or(1);
        if logic_version < 1 {
            bail!("{file}: bad logic_version {logic_version}");
        }
        let max_iterations = raw.opt_i64("MAX_ITERATIONS")?.unwrap_or(1);
        // trip_scheduling.py:573
        if max_iterations <= 0 {
            bail!("{file}: MAX_ITERATIONS must be positive");
        }
        Ok(TripSchedulingSettings {
            probs_spec: raw
                .opt_str("PROBS_SPEC")?
                .unwrap_or_else(|| "trip_scheduling_probs.csv".to_string()),
            failfix,
            max_iterations,
            depart_alt_base: raw.opt_i64("DEPART_ALT_BASE")?.unwrap_or(5),
            probs_join_cols,
            logic_version,
            raw,
        })
    }

    /// The `annotate_<table>` preprocessors, for `annotate_tables`.
    pub fn annotate(&self) -> Result<Vec<(&'static str, Option<Preprocessor>)>> {
        ["trips", "tours", "vehicles", "persons", "households"]
            .into_iter()
            .map(|t| Ok((t, self.raw.preprocessor(&format!("annotate_{t}"))?)))
            .collect()
    }
}

/// The dtype of a pandas Series of choices as it passes through the
/// concatenations: `tour_hour` is int8, choices from `make_choices` are
/// int32 (`choices + depart_alt_base` keeps int32), and a reindex that
/// leaves a gap makes float64. Ordered by NumPy promotion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChoiceDtype {
    I8,
    I32,
    F64,
}

/// A Series of choices: trip IDs, periods (as f64), and the dtype pandas
/// would give it.
#[derive(Clone, Debug)]
struct Piece {
    ids: Vec<i64>,
    values: Vec<f64>,
    dtype: ChoiceDtype,
}

impl Piece {
    fn new(dtype: ChoiceDtype) -> Piece {
        Piece {
            ids: Vec::new(),
            values: Vec::new(),
            dtype,
        }
    }

    fn len(&self) -> usize {
        self.ids.len()
    }
}

/// `pd.concat(pieces)`: values in order; the dtype is the common type of
/// the non-empty pieces, since pandas 2.3 still excludes empty entries when
/// it determines the result dtype (it warns that this will change).
fn concat(pieces: Vec<Piece>) -> Piece {
    let nonempty = pieces.iter().filter(|p| p.len() > 0).map(|p| p.dtype).max();
    let dtype = nonempty
        .or_else(|| pieces.iter().map(|p| p.dtype).max())
        .unwrap_or(ChoiceDtype::F64);
    let mut out = Piece::new(dtype);
    for p in pieces {
        out.ids.extend(p.ids);
        out.values.extend(p.values);
    }
    out
}

/// One `make_scheduling_choices` call, for diagnostics: its trace label
/// (`trip_scheduling.i<iteration>.<leg>.num_<n>`), chooser IDs, and result.
pub struct SchedulingCall<'a> {
    pub label: String,
    pub ids: &'a [i64],
    pub result: &'a SchedulingChoices,
}

/// The fixed attributes of the trips being scheduled, by row position in
/// the trips table.
struct Trips {
    ids: Vec<i64>,
    tour_id: Vec<i64>,
    person_id: Vec<i64>,
    outbound: Vec<bool>,
    trip_num: Vec<i64>,
    trip_count: Vec<i64>,
    is_atwork: Vec<bool>,
    /// Join keys from trip columns, per join column (`None` for
    /// `tour_hour`, which is set each iteration).
    static_keys: Vec<Option<Vec<JoinKey>>>,
}

/// Tour start and end, and the windows of at-work subtours
/// (`set_tour_hour`, `trip_scheduling.py:72-117`).
struct TourWindows {
    start: HashMap<i64, f64>,
    end: HashMap<i64, f64>,
    /// Parents of at-work subtours.
    has_subtours: HashSet<i64>,
    /// Start of each parent's subtour with `tour_num == 1`.
    first_subtour_start: HashMap<i64, f64>,
    /// End of each parent's subtour with `tour_num == tour_count`.
    last_subtour_end: HashMap<i64, f64>,
}

impl TourWindows {
    fn new(tours: &Table) -> Result<TourWindows> {
        let floats = |c: &str| -> Result<Vec<f64>> {
            tours
                .column(c)?
                .to_f64()
                .ok_or_else(|| Error::new(format!("tours.{c} is not numeric")))
        };
        let start_v = floats("start")?;
        let end_v = floats("end")?;
        let ids = tours.index();
        let start: HashMap<i64, f64> = ids.iter().copied().zip(start_v.iter().copied()).collect();
        let end: HashMap<i64, f64> = ids.iter().copied().zip(end_v.iter().copied()).collect();
        // trip_scheduling.py:96-103
        let purpose = labels(tours.column("primary_purpose")?, "tours.primary_purpose")?;
        let tour_num = floats("tour_num")?;
        let tour_count = floats("tour_count")?;
        let parent = floats("parent_tour_id")?;
        let int16 = |x: f64, what: &str| -> Result<f64> {
            // astype(np.int16) of a float truncates; NaN has no value.
            if !x.is_finite() {
                bail!(
                    "set_tour_hour: subtour {what} is {x}, which astype(np.int16) cannot convert"
                );
            }
            Ok(f64::from(x.trunc() as i16))
        };
        let mut has_subtours = HashSet::new();
        let mut first_subtour_start = HashMap::new();
        let mut last_subtour_end = HashMap::new();
        for i in 0..tours.len() {
            if purpose[i].as_deref() != Some("atwork") {
                continue;
            }
            if !parent[i].is_finite() {
                bail!("set_tour_hour: subtour {} has no parent_tour_id", ids[i]);
            }
            let parent_id = parent[i].trunc() as i64;
            let (num, count) = (
                int16(tour_num[i], "tour_num")?,
                int16(tour_count[i], "tour_count")?,
            );
            let (s, e) = (int16(start_v[i], "start")?, int16(end_v[i], "end")?);
            has_subtours.insert(parent_id);
            // reindex raises on a duplicated index label.
            if num == 1.0 && first_subtour_start.insert(parent_id, s).is_some() {
                bail!("set_tour_hour: tour {parent_id} has two first subtours");
            }
            if num == count && last_subtour_end.insert(parent_id, e).is_some() {
                bail!("set_tour_hour: tour {parent_id} has two last subtours");
            }
        }
        Ok(TourWindows {
            start,
            end,
            has_subtours,
            first_subtour_start,
            last_subtour_end,
        })
    }
}

/// The run of the scheduling iterations: fixed trip attributes, the
/// probability table, and the per-trip windows that change as it runs.
struct Scheduler<'a, 'o> {
    trips: &'a Trips,
    windows: &'a TourWindows,
    spec: &'a ProbsSpec,
    settings: &'a TripSchedulingSettings,
    channel: String,
    skip_failed_choices: bool,
    rng: &'a mut tm_core::rng::Random,
    /// Per trip position: earliest, latest, tour_hour.
    earliest: Vec<f64>,
    latest: Vec<f64>,
    tour_hour: Vec<i64>,
    observer: Option<&'o mut dyn FnMut(&SchedulingCall<'_>)>,
}

impl Scheduler<'_, '_> {
    /// `set_tour_hour(trips, tours)` (`trip_scheduling.py:72-117`) for the
    /// trips of a chunk.
    fn set_tour_hour(&mut self, chunk: &[usize]) -> Result<()> {
        let t = self.trips;
        for &r in chunk {
            let tour = t.tour_id[r];
            // :87-88 reindex: a missing tour gives NaN.
            let mut earliest = self.windows.start.get(&tour).copied().unwrap_or(f64::NAN);
            let mut latest = self.windows.end.get(&tour).copied().unwrap_or(f64::NAN);
            // :91-93
            let hour = if t.outbound[r] { earliest } else { latest };
            if !hour.is_finite() {
                bail!(
                    "set_tour_hour: trip {} has tour hour {hour}, which astype(np.int8) cannot convert",
                    t.ids[r]
                );
            }
            self.tour_hour[r] = i64::from(hour.trunc() as i8);
            // :106-117
            if self.windows.has_subtours.contains(&tour) {
                if t.outbound[r] {
                    latest = self
                        .windows
                        .first_subtour_start
                        .get(&tour)
                        .copied()
                        .unwrap_or(f64::NAN);
                } else {
                    earliest = self
                        .windows
                        .last_subtour_end
                        .get(&tour)
                        .copied()
                        .unwrap_or(f64::NAN);
                }
            }
            self.earliest[r] = earliest;
            self.latest[r] = latest;
        }
        Ok(())
    }

    /// The join key of a trip, in the spec's join column order.
    fn key(&self, r: usize) -> Vec<JoinKey> {
        self.trips
            .static_keys
            .iter()
            .map(|k| match k {
                Some(v) => v[r].clone(),
                None => JoinKey::Int(self.tour_hour[r]),
            })
            .collect()
    }

    /// `schedule_trips_in_leg` (`trip_scheduling.py:196-362`) for the trips
    /// of one direction, `leg` in chunk order.
    fn schedule_trips_in_leg(
        &mut self,
        outbound: bool,
        leg: &[usize],
        is_last_iteration: bool,
        trace_label: &str,
    ) -> Result<Piece> {
        let t = self.trips;
        if leg.is_empty() {
            bail!("{trace_label}: no trips in the leg");
        }
        // :253-257: trips to or from the tour origin, and at-work trips,
        // depart at the tour hour.
        let do_not_schedule: Vec<bool> = leg
            .iter()
            .map(|&r| {
                let end_trip = if outbound {
                    t.trip_num[r] == 1
                } else {
                    t.trip_num[r] == t.trip_count[r]
                };
                end_trip || t.is_atwork[r]
            })
            .collect();
        let mut first = Piece::new(ChoiceDtype::I8);
        for (k, &r) in leg.iter().enumerate() {
            if do_not_schedule[k] {
                first.ids.push(t.ids[r]);
                first.values.push(self.tour_hour[r] as f64);
            }
        }
        // :259-260
        if do_not_schedule.iter().all(|&b| b) {
            return Ok(first);
        }
        let mut pieces = vec![first];
        // :263-266: the rest, in trip ID order (sort_index is stable).
        let mut rows: Vec<usize> = leg
            .iter()
            .zip(&do_not_schedule)
            .filter(|(_, d)| !**d)
            .map(|(&r, _)| r)
            .collect();
        rows.sort_by_key(|&r| t.ids[r]);
        let m = rows.len();
        // :267-278: the next trip whose window a choice constrains.
        let next: Vec<Option<usize>> = (0..m)
            .map(|k| {
                let r = rows[k];
                let (nk, is_final) = if outbound {
                    ((k + 1) % m, t.trip_num[r] == t.trip_count[r])
                } else {
                    ((k + m - 1) % m, t.trip_num[r] == 1)
                };
                // next_trip_id.where(~is_final, NO_TRIP_ID), then compared
                // with NO_TRIP_ID (:343).
                if is_final || t.ids[rows[nk]] == NO_TRIP_ID {
                    None
                } else {
                    Some(nk)
                }
            })
            .collect();
        // Local copies of the windows; the leg's frame is a copy upstream.
        let mut earliest: Vec<f64> = rows.iter().map(|&r| self.earliest[r]).collect();
        let mut latest: Vec<f64> = rows.iter().map(|&r| self.latest[r]).collect();
        let lo = rows.iter().map(|&r| t.trip_num[r]).min().expect("rows");
        let hi = rows.iter().map(|&r| t.trip_num[r]).max().expect("rows");
        let mut first_trip_in_leg = true;
        // :285
        for i in lo..=hi {
            let nth_trace_label = format!("{trace_label}.num_{i}");
            // :298-307: outbound in ascending trip number; inbound in
            // descending order, counting back from the last trip.
            let nth: Vec<usize> = (0..m)
                .filter(|&k| {
                    let r = rows[k];
                    if outbound {
                        t.trip_num[r] == i
                    } else {
                        t.trip_num[r] == t.trip_count[r] - i
                    }
                })
                .collect();
            let ids: Vec<i64> = nth.iter().map(|&k| t.ids[rows[k]]).collect();
            let keys: Vec<Vec<JoinKey>> = nth.iter().map(|&k| self.key(rows[k])).collect();
            let e: Vec<f64> = nth.iter().map(|&k| earliest[k]).collect();
            let l: Vec<f64> = nth.iter().map(|&k| latest[k]).collect();
            // :309-320
            let result = {
                let choosers = SchedulingChoosers {
                    ids: &ids,
                    keys: &keys,
                    earliest: &e,
                    latest: &l,
                };
                make_scheduling_choices(
                    self.rng,
                    &self.channel,
                    &choosers,
                    self.spec,
                    self.settings.depart_alt_base,
                    first_trip_in_leg,
                    self.skip_failed_choices,
                )
                .map_err(|err| err.context(&nth_trace_label))?
            };
            if let Some(obs) = self.observer.as_mut()
                && !ids.is_empty()
            {
                obs(&SchedulingCall {
                    label: nth_trace_label.clone(),
                    ids: &ids,
                    result: &result,
                });
            }
            let adjust = |k: usize, earliest: &[f64], latest: &[f64]| -> f64 {
                if outbound { earliest[k] } else { latest[k] }
            };
            // The choice of each nth trip as the update below reads it.
            let mut chosen: Vec<Option<f64>> =
                result.depart.iter().map(|d| d.map(|x| x as f64)).collect();
            let piece = if is_last_iteration && self.settings.failfix == Failfix::ChooseMostInitial
            {
                // :323-329: choices.reindex(nth_trips.index).fillna(trips[ADJUST])
                let gap = chosen.iter().any(Option::is_none);
                let mut p = Piece::new(if gap {
                    ChoiceDtype::F64
                } else {
                    ChoiceDtype::I32
                });
                for (j, &k) in nth.iter().enumerate() {
                    let v = chosen[j].unwrap_or_else(|| adjust(k, &earliest, &latest));
                    chosen[j] = if v.is_nan() { None } else { Some(v) };
                    p.ids.push(ids[j]);
                    p.values.push(v);
                }
                p
            } else {
                // :353-355 choices[~failed]
                let mut p = Piece::new(ChoiceDtype::I32);
                for (j, c) in chosen.iter().enumerate() {
                    if let Some(v) = c {
                        p.ids.push(ids[j]);
                        p.values.push(*v);
                    }
                }
                p
            };
            // :342-351: each choice (or, failing one, the trip's own bound)
            // becomes the next trip's earliest (outbound) or latest (inbound).
            let mut updates = Vec::new();
            for (j, &k) in nth.iter().enumerate() {
                if let Some(nk) = next[k] {
                    let v = chosen[j].unwrap_or_else(|| adjust(k, &earliest, &latest));
                    updates.push((nk, v));
                }
            }
            for (nk, v) in updates {
                if outbound {
                    earliest[nk] = v;
                } else {
                    latest[nk] = v;
                }
            }
            pieces.push(piece);
            first_trip_in_leg = false;
        }
        Ok(concat(pieces))
    }

    /// `update_tour_earliest(trips, outbound_choices, logic_version)`
    /// (`trip_scheduling.py:133-193`): every inbound trip of the chunk gets
    /// as its earliest period the latest outbound departure among the
    /// chunk's trips of the same person and tour. With logic version 1 this
    /// happens even when the tour has no outbound departure in the chunk,
    /// which leaves NaN and so no allowed period (`:178-181`); version 2
    /// keeps the old value then (`:182-187`).
    fn update_tour_earliest(&mut self, chunk: &[usize], outbound_choices: &Piece) {
        let t = self.trips;
        let by_id: HashMap<i64, f64> = outbound_choices
            .ids
            .iter()
            .copied()
            .zip(outbound_choices.values.iter().copied())
            .collect();
        // :163-165 groupby(["person_id", "tour_id"]).max(), skipping NaN.
        let mut max_departure: HashMap<(i64, i64), f64> = HashMap::new();
        for &r in chunk {
            let key = (t.person_id[r], t.tour_id[r]);
            let v = by_id.get(&t.ids[r]).copied().unwrap_or(f64::NAN);
            let slot = max_departure.entry(key).or_insert(f64::NAN);
            if !v.is_nan() && (slot.is_nan() || v > *slot) {
                *slot = v;
            }
        }
        for &r in chunk {
            if t.outbound[r] {
                continue;
            }
            let m = max_departure[&(t.person_id[r], t.tour_id[r])];
            if self.settings.logic_version == 1 || !m.is_nan() {
                self.earliest[r] = m;
            }
        }
    }

    /// `run_trip_scheduling` (`trip_scheduling.py:365-427`): fresh windows
    /// from the tours, the outbound leg, the inbound windows from the
    /// outbound choices, then the inbound leg.
    fn run_trip_scheduling(
        &mut self,
        chunk: &[usize],
        is_last_iteration: bool,
        trace_label: &str,
    ) -> Result<Piece> {
        // :377-378
        self.set_tour_hour(chunk)?;
        let t = self.trips;
        let mut result = Vec::new();
        // :387-406
        let outbound: Vec<usize> = chunk.iter().copied().filter(|&r| t.outbound[r]).collect();
        if !outbound.is_empty() {
            let choices = self.schedule_trips_in_leg(
                true,
                &outbound,
                is_last_iteration,
                &format!("{trace_label}.outbound"),
            )?;
            self.update_tour_earliest(chunk, &choices);
            result.push(choices);
        }
        // :408-423
        let inbound: Vec<usize> = chunk.iter().copied().filter(|&r| !t.outbound[r]).collect();
        if !inbound.is_empty() {
            let choices = self.schedule_trips_in_leg(
                false,
                &inbound,
                is_last_iteration,
                &format!("{trace_label}.inbound"),
            )?;
            result.push(choices);
        }
        // :425
        Ok(concat(result))
    }
}

/// The departure period of each trip, and the dtype upstream gives the
/// column, from the scheduling iterations (`trip_scheduling.py:575-631`).
struct Departures {
    by_id: HashMap<i64, f64>,
    dtype: ChoiceDtype,
    iterations: i64,
}

fn run_iterations(
    p: &mut Pipeline,
    trips: &Table,
    tours: &Table,
    settings: &TripSchedulingSettings,
    spec: &ProbsSpec,
    trace_label: &str,
    observer: Option<&mut dyn FnMut(&SchedulingCall<'_>)>,
) -> Result<Departures> {
    let ids = trips.index().to_vec();
    let ints = |c: &str| -> Result<Vec<i64>> {
        trips
            .column(c)?
            .to_i64()
            .ok_or_else(|| Error::new(format!("trips.{c} is not an integer column")))
    };
    let outbound = match trips.column("outbound")? {
        Column::Bool(v) => v.clone(),
        other => bail!("trips.outbound is {}, not bool", other.dtype()),
    };
    let purpose = labels(trips.column("primary_purpose")?, "trips.primary_purpose")?;
    let mut static_keys = Vec::new();
    for c in &spec.join_cols {
        static_keys.push(match c.as_str() {
            "tour_hour" => None,
            "earliest" | "latest" | "stop_num" | "chunk_id" => {
                bail!("probs_join_cols: joining on '{c}' is not supported")
            }
            other => Some(join_keys(trips.column(other)?, &format!("trips.{other}"))?),
        });
    }
    let data = Trips {
        tour_id: ints("tour_id")?,
        person_id: ints("person_id")?,
        trip_num: ints("trip_num")?,
        trip_count: ints("trip_count")?,
        is_atwork: purpose
            .iter()
            .map(|l| l.as_deref() == Some("atwork"))
            .collect(),
        outbound,
        static_keys,
        ids,
    };
    let windows = TourWindows::new(tours)?;
    let channel = p.channel_for_index(trips.index_name())?.to_string();
    let skip_failed_choices = p.skip_failed_choices()?;
    let n = data.ids.len();
    let mut s = Scheduler {
        trips: &data,
        windows: &windows,
        spec,
        settings,
        channel,
        skip_failed_choices,
        rng: p.rng_mut(),
        earliest: vec![f64::NAN; n],
        latest: vec![f64::NAN; n],
        tour_hour: vec![0; n],
        observer,
    };

    // :577-584: with chunk_size 0, one chunk of every trip in table order.
    let mut chunk: Vec<usize> = (0..n).collect();
    let mut choices_list: Vec<Piece> = Vec::new();
    let max_iterations = settings.max_iterations;
    let mut i = 0;
    // :586
    while i < max_iterations && !chunk.is_empty() {
        i += 1;
        let is_last_iteration = i == max_iterations;
        let trace_label_i = format!("{trace_label}.i{i}");
        let choices = s.run_trip_scheduling(&chunk, is_last_iteration, &trace_label_i)?;
        // :617 failed = choices.reindex(trips_chunk.index).isnull()
        let chosen: HashMap<i64, f64> = choices
            .ids
            .iter()
            .copied()
            .zip(choices.values.iter().copied())
            .collect();
        let failed: Vec<bool> = chunk
            .iter()
            .map(|&r| chosen.get(&data.ids[r]).is_none_or(|v| v.is_nan()))
            .collect();
        let choices = if is_last_iteration {
            choices
        } else {
            // :625-629: reschedule whole legs that had a failure.
            let mut sub = Table::new(
                "trips",
                "trip_id",
                chunk.iter().map(|&r| data.ids[r]).collect(),
            );
            sub.set(
                "tour_id",
                Column::I64(chunk.iter().map(|&r| data.tour_id[r]).collect()),
            )?;
            sub.set(
                "outbound",
                Column::Bool(chunk.iter().map(|&r| data.outbound[r]).collect()),
            )?;
            let cohorts = failed_trip_cohorts(&sub, &failed)?;
            let in_cohort: HashSet<i64> = chunk
                .iter()
                .zip(&cohorts)
                .filter(|(_, c)| **c)
                .map(|(&r, _)| data.ids[r])
                .collect();
            chunk = chunk
                .iter()
                .zip(&cohorts)
                .filter(|(_, c)| **c)
                .map(|(&r, _)| r)
                .collect();
            let mut kept = Piece::new(choices.dtype);
            for (id, v) in choices.ids.iter().zip(&choices.values) {
                if !in_cohort.contains(id) {
                    kept.ids.push(*id);
                    kept.values.push(*v);
                }
            }
            kept
        };
        choices_list.push(choices);
    }
    // :642 pd.concat(choices_list)
    let all = concat(choices_list);
    let mut by_id = HashMap::with_capacity(all.len());
    for (id, v) in all.ids.iter().zip(&all.values) {
        if by_id.insert(*id, *v).is_some() {
            bail!("{trace_label}: trip {id} was scheduled twice (reindex would raise)");
        }
    }
    Ok(Departures {
        by_id,
        dtype: all.dtype,
        iterations: i,
    })
}

/// `trip_scheduling` (`trip_scheduling.py:462-696`) without estimation.
/// See [`trip_scheduling_observed`].
pub fn trip_scheduling(p: &mut Pipeline) -> Result<()> {
    trip_scheduling_observed(p, None)
}

/// [`trip_scheduling`], passing every `make_scheduling_choices` call with
/// choosers to `observer` (for tests that replay a trace).
///
/// The iterations (`:575-631`): all trips are scheduled; the trips of any
/// tour leg with a trip that could not be scheduled (the probabilities in
/// its window were all zero) are scheduled again, with fresh windows and
/// new draws from the trips channel, up to `MAX_ITERATIONS` passes. In the
/// last pass, with `FAILFIX: choose_most_initial`, a trip still without a
/// choice departs at its earliest period (outbound) or latest (inbound).
/// Each trip keeps the choice of the pass in which its whole leg succeeded.
///
/// The `depart` column is int32 when every choice came from `make_choices`
/// and float64 when the last pass had to fill one in (`:323-329`), as
/// pandas types it. With `FAILFIX: drop_and_cleanup`, unscheduled trips are
/// dropped with [`cleanup_failed_trips`] (`:654-668`). With school
/// escorting, escort trips are not scheduled: they keep the escort model's
/// departures, and `depart` becomes int64 (`:525-530`, `:672-684`).
pub fn trip_scheduling_observed(
    p: &mut Pipeline,
    observer: Option<&mut dyn FnMut(&SchedulingCall<'_>)>,
) -> Result<()> {
    let trace_label = "trip_scheduling";
    let settings = TripSchedulingSettings::read(p, "trip_scheduling.yaml")?;
    let trips = p.dataframe("trips")?;
    // :525-530: escort trips keep the departures the escort model gave them.
    let full_index = trips.index().to_vec();
    let (trips, escort) = if p.has_table("school_escort_trips") {
        let (rest, esc) =
            crate::steps::school_escorting::split_out_school_escorting_trips(p, &trips)?;
        (rest, Some(esc))
    } else {
        (trips, None)
    };
    let tours = p.dataframe("tours")?;
    // :556-559
    let csv = p.config().csv(&settings.probs_spec)?;
    let spec = ProbsSpec::from_csv(&csv, &settings.probs_join_cols, &settings.probs_spec)?;

    let departures = run_iterations(p, &trips, &tours, &settings, &spec, trace_label, observer)?;

    // :633-643 choices.reindex(trips_df.index)
    let mut trips_df = trips;
    let mut values: Vec<f64> = trips_df
        .index()
        .iter()
        .map(|id| departures.by_id.get(id).copied().unwrap_or(f64::NAN))
        .collect();
    let mut dtype = departures.dtype;
    if values.iter().any(|v| v.is_nan()) {
        dtype = ChoiceDtype::F64;
        // :654-668
        if settings.failfix != Failfix::DropAndCleanup {
            bail!(
                "{trace_label}: {} of {} trips could not be scheduled after {} iterations, and FAILFIX setting 'drop_and_cleanup' not enabled in settings",
                values.iter().filter(|v| v.is_nan()).count(),
                values.len(),
                departures.iterations
            );
        }
        let failed: Vec<bool> = values.iter().map(|v| v.is_nan()).collect();
        trips_df.set("failed", Column::Bool(failed))?;
        trips_df = cleanup_failed_trips(trips_df)?;
        values = trips_df
            .index()
            .iter()
            .map(|id| departures.by_id.get(id).copied().unwrap_or(f64::NAN))
            .collect();
    }
    // :670
    let depart = match dtype {
        ChoiceDtype::F64 => Column::F64(values),
        ChoiceDtype::I32 => Column::I32(values.iter().map(|&v| v as i32).collect()),
        ChoiceDtype::I8 => Column::I8(values.iter().map(|&v| v as i8).collect()),
    };
    trips_df.set("depart", depart)?;
    // :672-684
    if let Some(mut esc) = escort {
        if trips_df.len() + esc.len() != full_index.len() {
            // Dropped trips leave NaN departures that astype(int) refuses
            // (:678) before the index is narrowed.
            bail!(
                "{trace_label}: trips were dropped, and upstream cannot convert their missing departures to int"
            );
        }
        let ids = esc.index().to_vec();
        let d = crate::steps::school_escorting::school_escort_trip_column(p, "depart", &ids)?;
        esc.set("depart", d)?;
        let mut joined = crate::steps::school_escorting::rejoin_school_escorting_trips(
            &full_index,
            &trips_df,
            &esc,
        )?;
        // astype(int)
        let depart: Vec<i64> = joined
            .column("depart")?
            .to_f64()
            .ok_or_else(|| Error::new("trips.depart is not numeric"))?
            .iter()
            .map(|&x| {
                if x.is_finite() {
                    Ok(x as i64)
                } else {
                    bail!("a trip departure is NaN; astype(int) cannot convert it")
                }
            })
            .collect::<Result<_>>()?;
        joined.set("depart", Column::I64(depart))?;
        trips_df = joined;
    }
    // :688
    p.add_table(trips_df)?;
    // :690-696
    let annotate = settings.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(n: usize, dtype: ChoiceDtype) -> Piece {
        Piece {
            ids: (0..n as i64).collect(),
            values: vec![1.0; n],
            dtype,
        }
    }

    /// pandas 2.3: `pd.concat` of int8 and int32 Series gives int32, with
    /// float64 gives float64, and an empty float64 Series does not count.
    #[test]
    fn concat_dtypes_follow_pandas() {
        let c = concat(vec![piece(2, ChoiceDtype::I8), piece(1, ChoiceDtype::I32)]);
        assert_eq!(c.dtype, ChoiceDtype::I32);
        assert_eq!(c.len(), 3);
        let c = concat(vec![piece(2, ChoiceDtype::I8), piece(0, ChoiceDtype::F64)]);
        assert_eq!(c.dtype, ChoiceDtype::I8);
        let c = concat(vec![piece(2, ChoiceDtype::I32), piece(1, ChoiceDtype::F64)]);
        assert_eq!(c.dtype, ChoiceDtype::F64);
        let c = concat(vec![piece(0, ChoiceDtype::I8), piece(0, ChoiceDtype::I32)]);
        assert_eq!(c.dtype, ChoiceDtype::I32);
    }
}

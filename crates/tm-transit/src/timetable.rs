//! A one-day timetable built from several GTFS feeds, in the form RAPTOR
//! scans: stops, and trip patterns whose trips never overtake each other.
//!
//! Times are seconds from the start of the chosen service day `D` (GTFS's
//! "noon minus 12 hours") on the region's clock, so a trip at 25:10:00 on
//! `D` stays at 90,600 s. A feed published on another clock is moved by the
//! difference (see [`crate::timezone`]). Trips of the day before run at
//! their time minus 24 hours and trips of the day after at their time plus
//! 24 hours, and a feed whose trips run past 48:00:00 (a long-distance
//! train) is read as many days back as its longest trip needs. Only trip
//! runs that can be ridden between the window start and the window end plus
//! the longest trip allowed are kept.
//!
//! Three things happen before trips become patterns:
//!
//! - A run with the same end stops (to about 50 m), the same times, and the
//!   same number of stops as a run already taken from an earlier feed is a
//!   second copy of one vehicle and is dropped.
//! - Two trips of one vehicle block (`block_id`) where the second leaves the
//!   stop the first ends at, within the seated layover, are joined into one
//!   run, so a rider stays seated: one boarding, one fare, and the layover
//!   is time on board. Each trip is joined to the trip before and the trip
//!   after it, not into a day-long chain.
//! - Stops outside the stop box are left out of each run.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::gtfs::{GtfsDate, StopTime, route_type_label};

use crate::FeedInput;
use crate::classes::{PathClass, classify_route_type};
use crate::service_day::ServiceCalendar;
use crate::walk::haversine_m;

/// Assigns a class to one route, overriding the route-type mapping.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RouteClassOverride {
    pub feed_id: String,
    pub route_id: String,
    /// `None` leaves the route out of the skims.
    pub class: Option<PathClass>,
}

/// Settings for [`Timetable::build`].
#[derive(Clone, Debug, PartialEq)]
pub struct TimetableOptions {
    /// Earliest departure skimmed, seconds of the service day.
    pub window_start: i32,
    /// End of the last departure window, seconds of the service day.
    pub window_end: i32,
    /// Longest trip kept, in seconds; trips starting after
    /// `window_end + horizon` cannot matter.
    pub horizon: i32,
    pub route_overrides: Vec<RouteClassOverride>,
    /// Keep only stops inside this box (min lon, min lat, max lon, max lat).
    pub stop_bbox: Option<[f64; 4]>,
    /// Seconds added to every time of each feed, by input order, to put it
    /// on the region's clock (see [`crate::timezone`]). A feed past the end
    /// of the list is not moved.
    pub feed_shift_s: Vec<i32>,
    /// For each feed, by input order, the day of its own calendar that is
    /// read as the service day: `Some` for a feed whose service has ended
    /// and whose last weeks stand in (see [`crate::service_day`]). `None`,
    /// or a feed past the end of the list, reads the service day itself.
    pub feed_dates: Vec<Option<GtfsDate>>,
    /// A rider stays seated when the next trip of the same vehicle block
    /// leaves the stop where a trip ends within this many seconds. `None`
    /// reads no blocks.
    pub seated_layover_s: Option<i32>,
}

/// 20 minutes: the longest layover a rider is taken to sit through on a
/// vehicle that continues as the next trip of its block. GTFS says riders
/// can stay on board between trips of a block but gives no limit (trips.txt
/// `block_id`, GTFS Schedule reference, read 2026-11-15).
/// `[VERIFY: operators differ on whether riders may stay aboard through a
/// layover; 20 minutes is this program's assumption]`
pub const DEFAULT_SEATED_LAYOVER_S: i32 = 1_200;

/// A feed's trips are read at most this many service days before and after
/// the service day.
pub const MAX_DAYS_BACK: i64 = 7;

impl TimetableOptions {
    /// A window with no route overrides, no stop box, no feed moved, and the
    /// default seated layover.
    pub fn window(window_start: i32, window_end: i32, horizon: i32) -> Self {
        Self {
            window_start,
            window_end,
            horizon,
            route_overrides: Vec::new(),
            stop_bbox: None,
            feed_shift_s: Vec::new(),
            feed_dates: Vec::new(),
            seated_layover_s: Some(DEFAULT_SEATED_LAYOVER_S),
        }
    }
}

/// A stop in the timetable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TtStop {
    /// Index of the feed in the input list.
    pub feed: u16,
    /// Index into the feed's `stops`.
    pub gtfs_stop: u32,
    pub stop_id: String,
    pub name: String,
    pub lon: f64,
    pub lat: f64,
    /// `zone_id` from stops.txt, for fares.
    pub fare_zone: Option<String>,
}

/// A route as the skims see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TtRoute {
    pub feed: u16,
    /// Index into the feed's `routes`.
    pub gtfs_route: u32,
    pub route_id: String,
    pub route_type: u16,
    pub class: PathClass,
    pub ferry: bool,
    /// "feed-id 86 Montpelier LINK Express".
    pub label: String,
    pub agency_id: Option<String>,
}

/// Where a trip instance came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TripRef {
    /// Index into the feed's `trips`; for two trips joined where the rider
    /// stays seated, the first.
    pub gtfs_trip: u32,
    /// The service day the trip belongs to: -1 the day before `D`, 0 `D`,
    /// 1 the day after, -2 two days before, and so on.
    pub day_offset: i8,
    /// For a trip from frequencies.txt, this instance's first departure
    /// (seconds of its own service day).
    pub frequency_start: Option<i32>,
}

/// Trips that visit the same stops in the same order with the same boarding
/// and alighting rules, sorted so no trip overtakes another.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pattern {
    /// Index into [`Timetable::routes`].
    pub route: u32,
    pub stops: Vec<u32>,
    pub board: Vec<bool>,
    pub alight: Vec<bool>,
    pub trips: Vec<TripRef>,
    /// Trip-major (arrival, departure) pairs, `stops.len()` per trip.
    pub times: Vec<(i32, i32)>,
    /// For each position, the route (index into [`Timetable::routes`]) of
    /// the trip that leaves it; the last position has the route that reaches
    /// it. All equal `route` unless a rider stays seated onto a trip of
    /// another route.
    pub route_at: Vec<u32>,
    /// Trip-major, `stops.len()` per trip: the GTFS trip (index into the
    /// feed's `trips`) that leaves each position; the last position has the
    /// trip that reaches it.
    pub trip_at: Vec<u32>,
}

impl Pattern {
    pub fn n_stops(&self) -> usize {
        self.stops.len()
    }
    #[inline]
    pub fn arr(&self, trip: usize, pos: usize) -> i32 {
        self.times[trip * self.stops.len() + pos].0
    }
    #[inline]
    pub fn dep(&self, trip: usize, pos: usize) -> i32 {
        self.times[trip * self.stops.len() + pos].1
    }
    /// The first trip leaving position `pos` at or after `t`.
    pub fn first_trip_departing(&self, pos: usize, t: i32) -> Option<usize> {
        let n = self.trips.len();
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.dep(mid, pos) < t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo < n).then_some(lo)
    }
}

/// Counts for the planner.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TimetableStats {
    /// (feed ID, trips of the feed running on `D`, by row of trips.txt), in
    /// input order. For a feed read on a day of its own (see
    /// [`TimetableOptions::feed_dates`]), `D` is that day.
    pub trips_on_day: Vec<(String, usize)>,
    /// Trip instances kept, all days.
    pub instances: usize,
    /// Instances generated from frequencies.txt.
    pub frequency_instances: usize,
    /// Instances from the day before and the day after.
    pub adjacent_day_instances: usize,
    /// (reason, trips) skipped.
    pub skipped: Vec<(String, usize)>,
    /// (route type, label, routes) left out of the skims.
    pub excluded_route_types: Vec<(u16, String, usize)>,
    /// Stop times whose time was filled in between timepoints.
    pub interpolated_stop_times: usize,
    /// Patterns split so trips do not overtake each other.
    pub overtaking_splits: usize,
    /// Runs made of two trips of one vehicle block, on which a rider stays
    /// seated.
    #[serde(default)]
    pub seated_continuations: usize,
    /// (feed kept, feed whose runs were dropped, runs): runs with the same
    /// end stops and times in two feeds, used once.
    #[serde(default)]
    pub duplicate_runs: Vec<(String, String, usize)>,
    /// The earliest service day read, in days before the service day (1 is
    /// the day before).
    #[serde(default)]
    pub days_back: u32,
}

/// The timetable for one service day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Timetable {
    pub date: GtfsDate,
    pub feed_ids: Vec<String>,
    pub stops: Vec<TtStop>,
    pub routes: Vec<TtRoute>,
    pub patterns: Vec<Pattern>,
    /// For each stop, the (pattern, position) pairs that serve it, sorted.
    pub stop_patterns: Vec<Vec<(u32, u32)>>,
    pub stats: TimetableStats,
}

/// One trip instance before grouping.
struct Instance {
    route: u32,
    /// (feed, gtfs stop index).
    stops: Vec<u32>,
    board: Vec<bool>,
    alight: Vec<bool>,
    times: Vec<(i32, i32)>,
    route_at: Vec<u32>,
    trip_at: Vec<u32>,
    trip: TripRef,
}

/// One trip of a feed before it is placed on a day: every stop, with times
/// on the feed's own clock.
struct Leg {
    ti: usize,
    route: u32,
    /// The day offsets it runs on.
    runs: Vec<i8>,
    stops: Vec<u32>,
    board: Vec<bool>,
    alight: Vec<bool>,
    times: Vec<(i32, i32)>,
}

/// One vehicle run as a rider can use it: a trip, or two trips of a block
/// joined where the rider stays seated.
struct Run {
    stops: Vec<u32>,
    board: Vec<bool>,
    alight: Vec<bool>,
    times: Vec<(i32, i32)>,
    route_at: Vec<u32>,
    trip_at: Vec<u32>,
}

impl Run {
    fn single(l: &Leg) -> Run {
        let n = l.stops.len();
        Run {
            stops: l.stops.clone(),
            board: l.board.clone(),
            alight: l.alight.clone(),
            times: l.times.clone(),
            route_at: vec![l.route; n],
            trip_at: vec![l.ti as u32; n],
        }
    }

    /// `a` then `b`, which leaves the stop `a` ends at: the rider arrives on
    /// `a` and leaves on `b` without getting off.
    fn joined(a: &Leg, b: &Leg) -> Run {
        let n = a.stops.len();
        let more = b.stops.len() - 1;
        let mut r = Run::single(a);
        r.board[n - 1] = b.board[0];
        r.times[n - 1] = (a.times[n - 1].0, b.times[0].1);
        r.route_at[n - 1] = b.route;
        r.trip_at[n - 1] = b.ti as u32;
        r.stops.extend_from_slice(&b.stops[1..]);
        r.board.extend_from_slice(&b.board[1..]);
        r.alight.extend_from_slice(&b.alight[1..]);
        r.times.extend_from_slice(&b.times[1..]);
        r.route_at.extend(std::iter::repeat_n(b.route, more));
        r.trip_at.extend(std::iter::repeat_n(b.ti as u32, more));
        r
    }
}

/// (first stop place, first departure, last stop place, last arrival, stops)
/// of a run on the region's clock, to find the same run in two feeds.
type RunKey = ((i64, i64), i32, (i64, i64), i32, usize);

/// Adds `run`, moved by `d` seconds, to the instances if at least two of its
/// stops are kept and it can be ridden in the window. Returns whether it was
/// added.
fn place_run(
    run: &Run,
    d: i32,
    trip: TripRef,
    keep: &dyn Fn(u32) -> bool,
    (lo, hi): (i32, i32),
    instances: &mut Vec<Instance>,
) -> bool {
    let kept: Vec<usize> = (0..run.stops.len())
        .filter(|&i| keep(run.stops[i]))
        .collect();
    if kept.len() < 2 {
        return false;
    }
    let first = run.times[kept[0]].1 + d;
    let last = run.times[kept[kept.len() - 1]].0 + d;
    if last < lo || first > hi {
        return false;
    }
    instances.push(Instance {
        route: run.route_at[kept[0]],
        stops: kept.iter().map(|&i| run.stops[i]).collect(),
        board: kept.iter().map(|&i| run.board[i]).collect(),
        alight: kept.iter().map(|&i| run.alight[i]).collect(),
        times: kept
            .iter()
            .map(|&i| (run.times[i].0 + d, run.times[i].1 + d))
            .collect(),
        route_at: kept.iter().map(|&i| run.route_at[i]).collect(),
        trip_at: kept.iter().map(|&i| run.trip_at[i]).collect(),
        trip,
    });
    true
}

/// (arrival, departure) per stop, and how many were filled in.
pub type FilledTimes = (Vec<(i32, i32)>, usize);

/// Fills a trip's times: arrival or departure stands in for the other, and
/// times between timepoints are interpolated by straight-line distance along
/// the stops (evenly by stop count when the stops coincide). Returns the
/// times and how many were filled, or why the trip cannot be used.
pub fn fill_times(
    sts: &[StopTime],
    coords: &dyn Fn(u32) -> Option<(f64, f64)>,
) -> Result<FilledTimes, &'static str> {
    let n = sts.len();
    if n < 2 {
        return Err("fewer than two stop times");
    }
    let mut t: Vec<Option<(i32, i32)>> = sts
        .iter()
        .map(|s| {
            let a = s.arrival.or(s.departure)?;
            let d = s.departure.or(s.arrival)?;
            Some((a as i32, d as i32))
        })
        .collect();
    if t[0].is_none() || t[n - 1].is_none() {
        return Err("no time at the first or last stop");
    }
    // Cumulative distance along the stops.
    let mut cum = vec![0.0f64; n];
    for i in 1..n {
        let d = match (coords(sts[i - 1].stop), coords(sts[i].stop)) {
            (Some(a), Some(b)) => haversine_m(a.0, a.1, b.0, b.1),
            _ => 0.0,
        };
        cum[i] = cum[i - 1] + d;
    }
    let mut filled = 0usize;
    let mut i = 0usize;
    while i < n {
        if t[i].is_some() {
            i += 1;
            continue;
        }
        let a = i - 1; // t[0] is known
        let mut b = i;
        while t[b].is_none() {
            b += 1; // t[n-1] is known
        }
        let t0 = t[a].expect("known").1 as i64;
        let t1 = t[b].expect("known").0 as i64;
        let span_d = cum[b] - cum[a];
        for j in i..b {
            let f = if span_d > 0.0 {
                (cum[j] - cum[a]) / span_d
            } else {
                (j - a) as f64 / (b - a) as f64
            };
            let v = t0 + ((t1 - t0) as f64 * f).round() as i64;
            t[j] = Some((v as i32, v as i32));
            filled += 1;
        }
        i = b;
    }
    let times: Vec<(i32, i32)> = t.into_iter().map(|x| x.expect("filled")).collect();
    for i in 0..n {
        if times[i].1 < times[i].0 || (i + 1 < n && times[i + 1].0 < times[i].1) {
            return Err("times go backward along the trip");
        }
    }
    Ok((times, filled))
}

impl Timetable {
    /// Builds the timetable for service day `date`.
    ///
    /// Feeds are read in input order, except that a feed read on a day of
    /// its own ([`TimetableOptions::feed_dates`]) is read after the feeds
    /// that run on the service day. A run two feeds publish is used once,
    /// from the feed read first, so a current feed's copy is kept over an
    /// expired feed's.
    pub fn build(feeds: &[FeedInput<'_>], date: GtfsDate, opts: &TimetableOptions) -> Timetable {
        let mut stats = TimetableStats::default();
        let mut skipped: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut excluded: BTreeMap<u16, usize> = BTreeMap::new();
        let mut routes: Vec<TtRoute> = Vec::new();
        let mut instances: Vec<Instance> = Vec::new();
        let lo = opts.window_start;
        let hi = opts.window_end.saturating_add(opts.horizon);
        // Runs already taken, and the feed each came from.
        let mut seen_runs: BTreeMap<RunKey, u16> = BTreeMap::new();
        let mut duplicates: BTreeMap<(u16, u16), usize> = BTreeMap::new();

        let own_date = |fi: usize| opts.feed_dates.get(fi).copied().flatten();
        let order = (0..feeds.len())
            .filter(|&fi| own_date(fi).is_none())
            .chain((0..feeds.len()).filter(|&fi| own_date(fi).is_some()));
        let mut trips_on_day = vec![0usize; feeds.len()];
        for fi in order {
            let fin = &feeds[fi];
            let f = fin.feed;
            let shift = opts.feed_shift_s.get(fi).copied().unwrap_or(0);
            // The day of the feed's calendar read as the service day.
            let date = own_date(fi).unwrap_or(date);
            let cal = ServiceCalendar::new(f);
            // Route classes, with overrides.
            let mut route_ix: Vec<Option<u32>> = vec![None; f.routes.len()];
            for (ri, r) in f.routes.iter().enumerate() {
                let rule = classify_route_type(r.route_type);
                let over = opts
                    .route_overrides
                    .iter()
                    .find(|o| o.feed_id == fin.id && o.route_id == r.route_id);
                let class = match over {
                    Some(o) => o.class,
                    None => rule.class,
                };
                match class {
                    None => *excluded.entry(r.route_type).or_default() += 1,
                    Some(class) => {
                        route_ix[ri] = Some(routes.len() as u32);
                        let name = [r.short_name.as_str(), r.long_name.as_str()]
                            .iter()
                            .filter(|s| !s.is_empty())
                            .copied()
                            .collect::<Vec<_>>()
                            .join(" ");
                        routes.push(TtRoute {
                            feed: fi as u16,
                            gtfs_route: ri as u32,
                            route_id: r.route_id.clone(),
                            route_type: r.route_type,
                            class,
                            ferry: rule.ferry && class == PathClass::Lrf,
                            label: format!("{} {}", fin.id, name),
                            agency_id: r.agency_id.clone(),
                        });
                    }
                }
            }
            let mut freq_of: BTreeMap<u32, Vec<&tm_data::gtfs::Frequency>> = BTreeMap::new();
            for fr in &f.frequencies {
                freq_of.entry(fr.trip).or_default().push(fr);
            }
            let coords = |s: u32| {
                let st = &f.stops[s as usize];
                Some((st.lon?, st.lat?))
            };
            let keep_stop = |s: u32| {
                let Some((lon, lat)) = coords(s) else {
                    return false;
                };
                match opts.stop_bbox {
                    None => true,
                    Some(b) => lon >= b[0] && lat >= b[1] && lon <= b[2] && lat <= b[3],
                }
            };
            // About 50 m: two feeds that publish one stop give it one place.
            let place = |s: u32| {
                let (lon, lat) = coords(s)?;
                Some((
                    (lat * 2_000.0).round() as i64,
                    (lon * 2_000.0).round() as i64,
                ))
            };

            // The service days whose trips can be on the road in the window:
            // a trip of day D + o is at its own time, plus the feed's clock
            // shift, plus o days.
            let max_stop_t = f
                .stop_times
                .iter()
                .filter_map(|s| s.arrival.max(s.departure))
                .max()
                .unwrap_or(0) as i64;
            let max_freq_end = f.frequencies.iter().map(|x| x.end).max().unwrap_or(0) as i64;
            let max_t = max_stop_t + max_freq_end;
            let o_min = (lo as i64 - max_t - shift as i64)
                .div_euclid(86_400)
                .max(-MAX_DAYS_BACK);
            let o_max = (hi as i64 - shift as i64)
                .div_euclid(86_400)
                .min(MAX_DAYS_BACK);
            let days: Vec<(i8, GtfsDate)> = (o_min..=o_max)
                .map(|o| (o as i8, GtfsDate::from_days(date.days() + o)))
                .collect();
            stats.days_back = stats.days_back.max((-o_min).max(0) as u32);

            // Every trip that runs on one of those days, with all its stops.
            let mut legs: Vec<Leg> = Vec::new();
            let mut on_day = 0usize;
            for (ti, trip) in f.trips.iter().enumerate() {
                let Some(route) = route_ix[trip.route as usize] else {
                    continue;
                };
                let runs: Vec<i8> = days
                    .iter()
                    .filter(|(_, d)| cal.runs(&trip.service_id, *d))
                    .map(|(o, _)| *o)
                    .collect();
                if runs.contains(&0) {
                    on_day += 1;
                }
                if runs.is_empty() {
                    continue;
                }
                let sts = f.stop_times_of(ti);
                let (times, filled) = match fill_times(sts, &coords) {
                    Ok(x) => x,
                    Err(why) => {
                        *skipped.entry(why).or_default() += 1;
                        continue;
                    }
                };
                stats.interpolated_stop_times += filled;
                if sts.iter().filter(|s| keep_stop(s.stop)).count() < 2 {
                    *skipped
                        .entry("fewer than two of its stops are in the area kept")
                        .or_default() += 1;
                    continue;
                }
                legs.push(Leg {
                    ti,
                    route,
                    runs,
                    stops: sts.iter().map(|s| s.stop).collect(),
                    board: sts.iter().map(|s| s.pickup_type != 1).collect(),
                    alight: sts.iter().map(|s| s.drop_off_type != 1).collect(),
                    times,
                });
            }

            let mut paired = vec![false; legs.len()];
            for &(o, _) in &days {
                let day_shift = shift + o as i32 * 86_400;
                // The day's trips, less runs an earlier feed already gave.
                let mut today: Vec<usize> = Vec::new();
                for (li, leg) in legs.iter().enumerate() {
                    if !leg.runs.contains(&o) {
                        continue;
                    }
                    let n = leg.stops.len();
                    if !freq_of.contains_key(&(leg.ti as u32))
                        && let (Some(a), Some(b)) = (place(leg.stops[0]), place(leg.stops[n - 1]))
                    {
                        let key: RunKey = (
                            a,
                            leg.times[0].1 + day_shift,
                            b,
                            leg.times[n - 1].0 + day_shift,
                            n,
                        );
                        match seen_runs.get(&key) {
                            Some(&other) if other != fi as u16 => {
                                // Counted when the run could be ridden in
                                // the window, so the count is of runs the
                                // skims would otherwise have used twice.
                                if key.3 >= lo && key.1 <= hi {
                                    *duplicates.entry((other, fi as u16)).or_default() += 1;
                                }
                                continue;
                            }
                            Some(_) => {}
                            None => {
                                seen_runs.insert(key, fi as u16);
                            }
                        }
                    }
                    today.push(li);
                }
                // Trips of one block that continue from the same stop: the
                // rider stays seated.
                paired.fill(false);
                if let Some(limit) = opts.seated_layover_s {
                    let mut blocks: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
                    for &li in &today {
                        let leg = &legs[li];
                        if freq_of.contains_key(&(leg.ti as u32)) {
                            continue;
                        }
                        if let Some(b) = f.trips[leg.ti].block_id.as_deref() {
                            blocks.entry(b).or_default().push(li);
                        }
                    }
                    for v in blocks.values_mut() {
                        v.sort_by_key(|&li| (legs[li].times[0].1, legs[li].ti));
                        for w in v.windows(2) {
                            let (a, b) = (&legs[w[0]], &legs[w[1]]);
                            let na = a.stops.len();
                            let gap = b.times[0].1 - a.times[na - 1].0;
                            let (ra, rb) = (&routes[a.route as usize], &routes[b.route as usize]);
                            if a.stops[na - 1] != b.stops[0]
                                || !(0..=limit).contains(&gap)
                                || ra.class != rb.class
                                || ra.ferry != rb.ferry
                            {
                                continue;
                            }
                            paired[w[0]] = true;
                            paired[w[1]] = true;
                            let trip = TripRef {
                                gtfs_trip: a.ti as u32,
                                day_offset: o,
                                frequency_start: None,
                            };
                            if place_run(
                                &Run::joined(a, b),
                                day_shift,
                                trip,
                                &keep_stop,
                                (lo, hi),
                                &mut instances,
                            ) {
                                stats.seated_continuations += 1;
                                if o != 0 {
                                    stats.adjacent_day_instances += 1;
                                }
                            }
                        }
                    }
                }
                for &li in &today {
                    if paired[li] {
                        continue;
                    }
                    let leg = &legs[li];
                    let run = Run::single(leg);
                    // Start offsets on the trip's own service day. A
                    // frequency's start time is the time at the trip's first
                    // stop, whether or not that stop is in the area kept.
                    let starts: Vec<(i32, Option<i32>)> = match freq_of.get(&(leg.ti as u32)) {
                        None => vec![(0, None)],
                        Some(frs) => {
                            let mut v = Vec::new();
                            for fr in frs {
                                let h = fr.headway_secs as i32;
                                let mut s = fr.start as i32;
                                while s < fr.end as i32 {
                                    v.push((s - leg.times[0].1, Some(s)));
                                    s += h;
                                }
                            }
                            v
                        }
                    };
                    for &(off, fs) in &starts {
                        let trip = TripRef {
                            gtfs_trip: leg.ti as u32,
                            day_offset: o,
                            frequency_start: fs,
                        };
                        if place_run(
                            &run,
                            day_shift + off,
                            trip,
                            &keep_stop,
                            (lo, hi),
                            &mut instances,
                        ) {
                            if fs.is_some() {
                                stats.frequency_instances += 1;
                            }
                            if o != 0 {
                                stats.adjacent_day_instances += 1;
                            }
                        }
                    }
                }
            }
            trips_on_day[fi] = on_day;
        }
        stats.trips_on_day = feeds
            .iter()
            .zip(trips_on_day)
            .map(|(f, n)| (f.id.to_string(), n))
            .collect();
        stats.duplicate_runs = duplicates
            .into_iter()
            .map(|((kept, dropped), n)| {
                (
                    feeds[kept as usize].id.to_string(),
                    feeds[dropped as usize].id.to_string(),
                    n,
                )
            })
            .collect();

        // Global stop numbering, sorted by (feed, stop index).
        let mut used: BTreeMap<(u16, u32), u32> = BTreeMap::new();
        for inst in &instances {
            let feed = routes[inst.route as usize].feed;
            for &s in &inst.stops {
                used.insert((feed, s), 0);
            }
        }
        let mut stops: Vec<TtStop> = Vec::with_capacity(used.len());
        for (i, ((feed, s), v)) in used.iter_mut().enumerate() {
            *v = i as u32;
            let st = &feeds[*feed as usize].feed.stops[*s as usize];
            stops.push(TtStop {
                feed: *feed,
                gtfs_stop: *s,
                stop_id: st.stop_id.clone(),
                name: st.name.clone(),
                lon: st.lon.expect("kept stops have coordinates"),
                lat: st.lat.expect("kept stops have coordinates"),
                fare_zone: st.zone_id.clone(),
            });
        }

        // Group into patterns.
        type Key = (u32, Vec<u32>, Vec<bool>, Vec<bool>, Vec<u32>);
        let mut groups: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
        for (i, inst) in instances.iter_mut().enumerate() {
            let feed = routes[inst.route as usize].feed;
            for s in inst.stops.iter_mut() {
                *s = used[&(feed, *s)];
            }
            groups
                .entry((
                    inst.route,
                    inst.stops.clone(),
                    inst.board.clone(),
                    inst.alight.clone(),
                    inst.route_at.clone(),
                ))
                .or_default()
                .push(i);
        }
        let mut patterns: Vec<Pattern> = Vec::new();
        for ((route, pstops, board, alight, route_at), mut members) in groups {
            members.sort_by(|&a, &b| {
                let (x, y) = (&instances[a], &instances[b]);
                x.times
                    .cmp(&y.times)
                    .then(x.trip.day_offset.cmp(&y.trip.day_offset))
                    .then(x.trip.gtfs_trip.cmp(&y.trip.gtfs_trip))
                    .then(x.trip.frequency_start.cmp(&y.trip.frequency_start))
            });
            // Split into sub-patterns in which no trip overtakes another.
            let mut subs: Vec<Vec<usize>> = Vec::new();
            for m in members {
                let t = &instances[m].times;
                let slot = subs.iter().position(|sub| {
                    let last = &instances[*sub.last().expect("non-empty")].times;
                    t.iter().zip(last).all(|(a, b)| a.0 >= b.0 && a.1 >= b.1)
                });
                match slot {
                    Some(k) => subs[k].push(m),
                    None => subs.push(vec![m]),
                }
            }
            stats.overtaking_splits += subs.len() - 1;
            for sub in subs {
                let mut times = Vec::with_capacity(sub.len() * pstops.len());
                let mut trip_at = Vec::with_capacity(sub.len() * pstops.len());
                for &m in &sub {
                    times.extend_from_slice(&instances[m].times);
                    trip_at.extend_from_slice(&instances[m].trip_at);
                }
                patterns.push(Pattern {
                    route,
                    stops: pstops.clone(),
                    board: board.clone(),
                    alight: alight.clone(),
                    trips: sub.iter().map(|&m| instances[m].trip).collect(),
                    times,
                    route_at: route_at.clone(),
                    trip_at,
                });
            }
        }
        let mut stop_patterns: Vec<Vec<(u32, u32)>> = vec![Vec::new(); stops.len()];
        for (pi, p) in patterns.iter().enumerate() {
            for (pos, &s) in p.stops.iter().enumerate() {
                stop_patterns[s as usize].push((pi as u32, pos as u32));
            }
        }
        stats.instances = instances.len();
        stats.skipped = skipped
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        stats.excluded_route_types = excluded
            .into_iter()
            .map(|(t, n)| (t, route_type_label(t).to_string(), n))
            .collect();
        Timetable {
            date,
            feed_ids: feeds.iter().map(|f| f.id.to_string()).collect(),
            stops,
            routes,
            patterns,
            stop_patterns,
            stats,
        }
    }

    /// Routes of each class that run at least one kept trip.
    pub fn classes_present(&self) -> Vec<PathClass> {
        let mut v: Vec<PathClass> = self
            .patterns
            .iter()
            .map(|p| self.routes[p.route as usize].class)
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// The trip ID of an instance (the first trip, where two are joined).
    pub fn trip_id<'a>(&self, feeds: &'a [FeedInput<'a>], pattern: usize, trip: usize) -> &'a str {
        let p = &self.patterns[pattern];
        let feed = self.routes[p.route as usize].feed as usize;
        &feeds[feed].feed.trips[p.trips[trip].gtfs_trip as usize].trip_id
    }

    /// The ID of the trip that leaves position `pos` of an instance (for
    /// the last position, the trip that reaches it).
    pub fn trip_id_at<'a>(
        &self,
        feeds: &'a [FeedInput<'a>],
        pattern: usize,
        trip: usize,
        pos: usize,
    ) -> &'a str {
        let p = &self.patterns[pattern];
        let feed = self.routes[p.route as usize].feed as usize;
        let gtfs_trip = p.trip_at[trip * p.stops.len() + pos];
        &feeds[feed].feed.trips[gtfs_trip as usize].trip_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testfeed::FeedBuilder;

    fn opts() -> TimetableOptions {
        TimetableOptions::window(3 * 3600, 27 * 3600, 2 * 3600)
    }

    const WK: [bool; 7] = [true, true, true, true, true, false, false];

    #[test]
    fn interpolates_between_timepoints_by_distance() {
        let mut b = FeedBuilder::new();
        // S1 to S2 is 1 unit of longitude, S2 to S3 is 3 units (at the
        // equator, distances are proportional to longitude).
        b.stop("S1", 0.0, 0.0);
        b.stop("S2", 0.0, 0.001);
        b.stop("S3", 0.0, 0.004);
        b.calendar("WK", WK, 20261101, 20261130);
        b.trip_times(
            "R1",
            3,
            "WK",
            "T1",
            &[
                ("S1", Some("08:00:00"), Some("08:00:00")),
                ("S2", None, None),
                ("S3", Some("08:08:00"), None),
            ],
        );
        let f = b.build();
        let coords = |s: u32| Some((f.stops[s as usize].lon?, f.stops[s as usize].lat?));
        let (t, filled) = fill_times(f.stop_times_of(0), &coords).unwrap();
        assert_eq!(filled, 1);
        assert_eq!(
            t[1],
            (8 * 3600 + 120, 8 * 3600 + 120),
            "a quarter of the way"
        );
        assert_eq!(
            t[2],
            (8 * 3600 + 480, 8 * 3600 + 480),
            "departure taken from arrival"
        );
    }

    #[test]
    fn rejects_trips_without_end_times_or_going_backward() {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        b.trip_times(
            "R1",
            3,
            "WK",
            "T1",
            &[
                ("S1", None, None),
                ("S2", Some("08:00:00"), Some("08:00:00")),
            ],
        );
        b.trip(
            "R1",
            3,
            "WK",
            "T2",
            &[("S1", "08:10:00"), ("S2", "08:05:00")],
        );
        let f = b.build();
        let coords = |_: u32| None;
        assert!(fill_times(f.stop_times_of(0), &coords).is_err());
        assert!(fill_times(f.stop_times_of(1), &coords).is_err());
        let tt = Timetable::build(
            &[FeedInput { id: "f", feed: &f }],
            GtfsDate(20261104),
            &opts(),
        );
        assert!(tt.patterns.is_empty());
        let skipped: usize = tt.stats.skipped.iter().map(|x| x.1).sum();
        assert_eq!(skipped, 2, "{:?}", tt.stats.skipped);
    }

    #[test]
    fn frequencies_expand_into_trips() {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        b.trip(
            "R1",
            3,
            "WK",
            "T1",
            &[("S1", "00:00:00"), ("S2", "00:12:00")],
        );
        b.frequency("T1", "07:00:00", "08:00:00", 1200, true);
        let f = b.build();
        let tt = Timetable::build(
            &[FeedInput { id: "f", feed: &f }],
            GtfsDate(20261104),
            &opts(),
        );
        assert_eq!(tt.patterns.len(), 1);
        let p = &tt.patterns[0];
        // 07:00, 07:20, 07:40; 08:00 is the end and is not included.
        let deps: Vec<i32> = (0..p.trips.len()).map(|i| p.dep(i, 0)).collect();
        assert_eq!(deps, vec![25_200, 26_400, 27_600]);
        assert_eq!(p.arr(2, 1), 27_600 + 720, "run time kept");
        assert_eq!(tt.stats.frequency_instances, 3);
    }

    #[test]
    fn trips_past_midnight_and_adjacent_days() {
        let mut b = FeedBuilder::new();
        // WK runs Tuesday to Thursday only; MON only Monday the 2nd.
        b.calendar(
            "WK",
            [false, true, true, true, false, false, false],
            20261101,
            20261130,
        );
        b.calendar(
            "MON",
            [true, false, false, false, false, false, false],
            20261101,
            20261130,
        );
        b.trip(
            "R1",
            3,
            "WK",
            "LATE",
            &[("S1", "25:30:00"), ("S2", "25:50:00")],
        );
        b.trip(
            "R1",
            3,
            "WK",
            "EARLY",
            &[("S1", "05:00:00"), ("S2", "05:20:00")],
        );
        b.trip(
            "R1",
            3,
            "MON",
            "MONLATE",
            &[("S1", "27:40:00"), ("S2", "28:00:00")],
        );
        let f = b.build();
        let feeds = [FeedInput { id: "f", feed: &f }];
        // Tuesday 2026-11-03: Monday's late trip arrives at 04:00 Tuesday,
        // inside the window that starts at 03:00.
        let tt = Timetable::build(&feeds, GtfsDate(20261103), &opts());
        let mut seen: Vec<(String, i8, i32)> = Vec::new();
        for (pi, p) in tt.patterns.iter().enumerate() {
            for (ti, tr) in p.trips.iter().enumerate() {
                seen.push((
                    tt.trip_id(&feeds, pi, ti).to_string(),
                    tr.day_offset,
                    p.dep(ti, 0),
                ));
            }
        }
        seen.sort();
        assert_eq!(
            seen,
            vec![
                // Wednesday's early trip, 24 hours later.
                ("EARLY".to_string(), 0, 5 * 3600),
                ("EARLY".to_string(), 1, 29 * 3600),
                ("LATE".to_string(), 0, 25 * 3600 + 1800),
                ("MONLATE".to_string(), -1, 3 * 3600 + 2400),
            ]
        );
        assert_eq!(tt.stats.adjacent_day_instances, 2);
        assert_eq!(tt.stats.trips_on_day, vec![("f".to_string(), 2)]);
    }

    #[test]
    fn overtaking_trips_split_patterns_and_route_types_map() {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        // The 08:05 express overtakes the 08:00 local on the same stops.
        b.trip(
            "R1",
            3,
            "WK",
            "LOCAL",
            &[("S1", "08:00:00"), ("S2", "08:30:00")],
        );
        b.trip(
            "R1",
            3,
            "WK",
            "FAST",
            &[("S1", "08:05:00"), ("S2", "08:20:00")],
        );
        b.trip(
            "R1",
            3,
            "WK",
            "NEXT",
            &[("S1", "09:00:00"), ("S2", "09:30:00")],
        );
        b.trip(
            "AIR",
            1100,
            "WK",
            "PLANE",
            &[("S1", "09:00:00"), ("S2", "09:30:00")],
        );
        b.trip(
            "FERRY",
            4,
            "WK",
            "BOAT",
            &[("S1", "09:00:00"), ("S2", "09:30:00")],
        );
        let f = b.build();
        let mut o = opts();
        o.route_overrides.push(RouteClassOverride {
            feed_id: "f".into(),
            route_id: "FERRY".into(),
            class: Some(PathClass::Lrf),
        });
        let tt = Timetable::build(&[FeedInput { id: "f", feed: &f }], GtfsDate(20261104), &o);
        assert_eq!(tt.stats.overtaking_splits, 1);
        for p in &tt.patterns {
            for i in 1..p.trips.len() {
                for pos in 0..p.n_stops() {
                    assert!(
                        p.dep(i, pos) >= p.dep(i - 1, pos) && p.arr(i, pos) >= p.arr(i - 1, pos)
                    );
                }
            }
        }
        assert_eq!(
            tt.stats.excluded_route_types,
            vec![(1100, "other".to_string(), 1)]
        );
        let boat = tt.routes.iter().find(|r| r.route_id == "FERRY").unwrap();
        assert!(boat.ferry && boat.class == PathClass::Lrf);
        assert_eq!(tt.classes_present(), vec![PathClass::Loc, PathClass::Lrf]);
    }

    #[test]
    fn pickup_and_drop_off_rules_and_window() {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        b.trip_rules(
            "R1",
            3,
            "WK",
            "T1",
            &[
                ("S1", "08:00:00", 0, 1),
                ("S2", "08:10:00", 1, 0),
                ("S3", "08:20:00", 0, 0),
            ],
        );
        // Runs only on the service day and ends before the 03:00 window
        // start: dropped. (On a day that also ran the next day, its next-day
        // run at 25:00 would be kept for the evening period.)
        b.calendar_date("ONLY", 20261104, 1);
        b.trip(
            "R1",
            3,
            "ONLY",
            "T0",
            &[("S1", "01:00:00"), ("S2", "01:10:00")],
        );
        let f = b.build();
        let tt = Timetable::build(
            &[FeedInput { id: "f", feed: &f }],
            GtfsDate(20261104),
            &opts(),
        );
        assert_eq!(tt.patterns.len(), 1);
        let p = &tt.patterns[0];
        assert_eq!(p.board, vec![true, false, true]);
        assert_eq!(p.alight, vec![false, true, true]);
        assert_eq!(p.first_trip_departing(0, 8 * 3600), Some(0));
        assert_eq!(p.first_trip_departing(0, 8 * 3600 + 1), None);
    }

    #[test]
    fn a_frequency_starts_at_the_trips_first_stop_even_when_that_stop_is_left_out() {
        // The trip starts at FAR, an hour before S1. Its frequency starts
        // at 07:00 and 08:00 at FAR, so it leaves S1 at 08:00 and 09:00
        // whether or not FAR is inside the stop box.
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        b.stop("FAR", 44.5, -75.00);
        b.stop("S1", 44.5, -73.20);
        b.stop("S2", 44.5, -73.16);
        b.trip(
            "R1",
            3,
            "WK",
            "T1",
            &[("FAR", "00:00:00"), ("S1", "01:00:00"), ("S2", "01:10:00")],
        );
        b.frequency("T1", "07:00:00", "09:00:00", 3600, true);
        let f = b.build();
        let mut o = opts();
        o.stop_bbox = Some([-73.5, 44.0, -73.0, 45.0]);
        let tt = Timetable::build(&[FeedInput { id: "f", feed: &f }], GtfsDate(20261104), &o);
        assert_eq!(tt.patterns.len(), 1);
        let p = &tt.patterns[0];
        assert_eq!(p.n_stops(), 2, "FAR is outside the box");
        let deps: Vec<i32> = (0..p.trips.len()).map(|j| p.dep(j, 0)).collect();
        assert_eq!(deps, vec![8 * 3600, 9 * 3600]);
    }

    #[test]
    fn a_feed_on_another_clock_is_moved_and_long_trips_are_read_days_back() {
        // A feed published on Eastern time, used in a Pacific region: every
        // time moves three hours earlier. Times are those of Amtrak's feed
        // for trains 6 and 5 at Emeryville, Truckee, and Sacramento.
        let mut b = FeedBuilder::new();
        b.calendar("ALL", [true; 7], 20261101, 20261231);
        b.trip(
            "TRAIN6",
            2,
            "ALL",
            "EB",
            &[("EMY", "11:25:00"), ("TRU", "17:01:00")],
        );
        // Westbound: leaves Chicago at 15:00:00 and is at Truckee at
        // 62:44:00 on the feed's clock, 11:44 Pacific two days later.
        b.trip(
            "TRAIN5",
            2,
            "ALL",
            "WB",
            &[
                ("CHI", "15:00:00"),
                ("TRU", "62:44:00"),
                ("SAC", "67:22:00"),
            ],
        );
        let f = b.build();
        let feeds = [FeedInput {
            id: "amtrak",
            feed: &f,
        }];
        let mut o = TimetableOptions::window(5 * 3600, 24 * 3600, 2 * 3600);
        o.feed_shift_s = vec![-3 * 3600];
        let tt = Timetable::build(&feeds, GtfsDate(20261208), &o);
        // (trip, service day, stop, departure on the region's clock).
        let mut seen: Vec<(String, i8, String, i32)> = Vec::new();
        for (pi, p) in tt.patterns.iter().enumerate() {
            for (ti, tr) in p.trips.iter().enumerate() {
                for (pos, &s) in p.stops.iter().enumerate() {
                    seen.push((
                        tt.trip_id(&feeds, pi, ti).to_string(),
                        tr.day_offset,
                        tt.stops[s as usize].stop_id.clone(),
                        p.dep(ti, pos),
                    ));
                }
            }
        }
        let at = |trip: &str, day: i8, stop: &str| {
            seen.iter()
                .find(|x| x.0 == trip && x.1 == day && x.2 == stop)
                .map(|x| x.3)
        };
        // Train 6 leaves Emeryville at 08:25 Pacific and is at Truckee at
        // 14:01, in the midday period.
        assert_eq!(at("EB", 0, "EMY"), Some(8 * 3600 + 25 * 60));
        assert_eq!(at("EB", 0, "TRU"), Some(14 * 3600 + 60));
        // The train 5 that is at Truckee on the service day left Chicago two
        // service days earlier.
        assert_eq!(at("WB", -2, "TRU"), Some(11 * 3600 + 44 * 60));
        assert_eq!(at("WB", -2, "SAC"), Some(16 * 3600 + 22 * 60));
        assert_eq!(tt.stats.days_back, 3);
    }

    #[test]
    fn a_rider_stays_seated_where_a_block_continues_from_the_same_stop() {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        // Vehicle V1 reaches B at 08:30:00 as route R1 and leaves B at
        // 08:30:00 as route R2. Vehicle V2 waits 25 minutes at B, longer
        // than the seated layover, so its two trips stay apart.
        b.trip("R1", 3, "WK", "a1", &[("A", "08:10:00"), ("B", "08:30:00")]);
        b.trip("R2", 3, "WK", "b1", &[("B", "08:30:00"), ("C", "08:50:00")]);
        b.block("a1", "V1");
        b.block("b1", "V1");
        b.trip("R1", 3, "WK", "a2", &[("A", "09:10:00"), ("B", "09:30:00")]);
        b.trip("R2", 3, "WK", "b2", &[("B", "09:55:00"), ("C", "10:15:00")]);
        b.block("a2", "V2");
        b.block("b2", "V2");
        let f = b.build();
        let feeds = [FeedInput { id: "f", feed: &f }];
        let tt = Timetable::build(&feeds, GtfsDate(20261104), &opts());
        assert_eq!(tt.stats.seated_continuations, 1);
        assert_eq!(tt.patterns.len(), 3, "A-B-C joined, A-B, and B-C");
        let joined = tt.patterns.iter().position(|p| p.n_stops() == 3).unwrap();
        let p = &tt.patterns[joined];
        assert_eq!(p.trips.len(), 1);
        assert_eq!(
            (p.arr(0, 1), p.dep(0, 1)),
            (8 * 3600 + 1800, 8 * 3600 + 1800)
        );
        assert_eq!(tt.trip_id_at(&feeds, joined, 0, 0), "a1");
        assert_eq!(tt.trip_id_at(&feeds, joined, 0, 1), "b1");
        assert_eq!(tt.trip_id_at(&feeds, joined, 0, 2), "b1");
        let routes: Vec<&str> = p
            .route_at
            .iter()
            .map(|&r| tt.routes[r as usize].route_id.as_str())
            .collect();
        assert_eq!(routes, vec!["R1", "R2", "R2"]);
        // With blocks not read, each trip stands alone.
        let mut off = opts();
        off.seated_layover_s = None;
        let tt = Timetable::build(&feeds, GtfsDate(20261104), &off);
        assert_eq!((tt.stats.seated_continuations, tt.patterns.len()), (0, 2));
    }

    #[test]
    fn a_feed_read_on_a_day_of_its_own_runs_on_the_service_day() {
        // The current feed runs on the service day, Wednesday 2026-11-04.
        // The expired feed's only service ran Wednesday 2026-01-21 (and a
        // trip the night before that ends after midnight).
        let mut cur = FeedBuilder::new();
        cur.calendar_date("NOW", 20261104, 1);
        cur.stop("A", 44.0, -73.0);
        cur.stop("B", 44.0, -72.99);
        cur.trip(
            "R1",
            3,
            "NOW",
            "c1",
            &[("A", "08:00:00"), ("B", "08:10:00")],
        );
        cur.trip(
            "R1",
            3,
            "NOW",
            "c2",
            &[("A", "09:00:00"), ("B", "09:10:00")],
        );
        let cur = cur.build();
        let mut old = FeedBuilder::new();
        old.calendar_date("THEN", 20260121, 1);
        old.calendar_date("EVE", 20260120, 1);
        old.stop("C", 44.5, -73.0);
        old.stop("D", 44.5, -72.99);
        old.stop("A2", 44.0, -73.0);
        old.stop("B2", 44.0, -72.99);
        old.trip(
            "R9",
            3,
            "THEN",
            "o1",
            &[("C", "07:00:00"), ("D", "07:20:00")],
        );
        old.trip(
            "R9",
            3,
            "EVE",
            "late",
            &[("C", "29:30:00"), ("D", "29:50:00")],
        );
        // The same run as the current feed's c1, at the same place.
        old.trip(
            "R8",
            3,
            "THEN",
            "copy",
            &[("A2", "08:00:00"), ("B2", "08:10:00")],
        );
        let old = old.build();
        // The expired feed comes first in input order.
        let feeds = [
            FeedInput {
                id: "old",
                feed: &old,
            },
            FeedInput {
                id: "cur",
                feed: &cur,
            },
        ];
        let date = GtfsDate(20261104);
        // Read on the service day alone, the expired feed has no trips.
        let plain = Timetable::build(&feeds, date, &opts());
        assert_eq!(
            plain.stats.trips_on_day,
            vec![("old".to_string(), 0), ("cur".to_string(), 2)]
        );
        assert_eq!(plain.stats.instances, 2);
        // Read on its own day, its trips run at their published times, and
        // the trip of the night before is there at 05:30.
        let mut o = opts();
        o.feed_dates = vec![Some(GtfsDate(20260121)), None];
        let tt = Timetable::build(&feeds, date, &o);
        assert_eq!(tt.date, date);
        assert_eq!(
            tt.stats.trips_on_day,
            vec![("old".to_string(), 2), ("cur".to_string(), 2)]
        );
        let mut runs: Vec<(String, i32)> = tt
            .patterns
            .iter()
            .flat_map(|p| {
                let label = tt.routes[p.route as usize].label.clone();
                (0..p.trips.len()).map(move |t| (label.clone(), p.dep(t, 0)))
            })
            .collect();
        runs.sort();
        assert_eq!(
            runs,
            vec![
                ("cur R1".to_string(), 8 * 3600),
                ("cur R1".to_string(), 9 * 3600),
                ("old R9".to_string(), 5 * 3600 + 1800),
                ("old R9".to_string(), 7 * 3600),
            ]
        );
        // The run both feeds publish is kept from the current feed, though
        // the expired feed is first in input order.
        assert_eq!(
            tt.stats.duplicate_runs,
            vec![("cur".to_string(), "old".to_string(), 1)]
        );
    }

    #[test]
    fn a_run_published_by_two_feeds_is_used_once() {
        let feed = |extra: (&str, &str, &str)| {
            let mut b = FeedBuilder::new();
            b.calendar("WK", WK, 20261101, 20261130);
            b.trip(
                "R1",
                3,
                "WK",
                "T1",
                &[("S1", "08:00:00"), ("S2", "08:10:00")],
            );
            b.trip("R1", 3, "WK", extra.0, &[("S1", extra.1), ("S2", extra.2)]);
            b.build()
        };
        let a = feed(("T2", "09:00:00", "09:10:00"));
        let b = feed(("T3", "10:00:00", "10:10:00"));
        let feeds = [
            FeedInput { id: "a", feed: &a },
            FeedInput { id: "b", feed: &b },
        ];
        let tt = Timetable::build(&feeds, GtfsDate(20261104), &opts());
        assert_eq!(
            tt.stats.duplicate_runs,
            vec![("a".to_string(), "b".to_string(), 1)]
        );
        assert_eq!(tt.stats.instances, 3, "08:00 once, 09:00, and 10:00");
    }
}

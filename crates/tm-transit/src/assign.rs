//! Transit assignment: a trip table loaded onto the paths the skims chose,
//! giving boardings and alightings by route and stop, passenger miles and
//! hours by route, transfers, and park-and-ride lot use.
//!
//! **Rule.** For each zone pair, period, and path (`WLK_LOC_WLK`,
//! `DRV_EXP_WLK`, ...), the skim is the mean of the paths chosen at a set of
//! departure minutes: every minute of the period with a path on the class's
//! own mode, or, where the skim holds the lower-class path of a premium
//! class, every minute with that path. The trips are spread evenly over
//! those same minutes, and each minute's share rides that minute's path. So
//! the loaded trips reproduce the skim exactly: boardings per trip equal
//! `BOARDS`, in-vehicle hours per trip equal `TOTIVT`, and so on. A minute
//! the skim leaves out (no path that day, or a minute whose best path is
//! another class) gets no trips; its share goes to the other minutes. The
//! demand model gives each trip's hour, not its minute, so trips are spread
//! over the whole period.
//!
//! **Counts.** A linked trip is one trip from the table. Each ride of its
//! path is one boarding, so a linked trip with one transfer makes two
//! boardings. A rider who stays seated when the vehicle continues as the next
//! trip of its block makes one boarding, on the route boarded, and the
//! continuation's miles and hours count on the route that runs them.
//!
//! **Miles.** Passenger miles use the straight-line distance between
//! successive stops, because `shapes.txt` is not read; winding routes have
//! more miles than this shows.
//!
//! The paths come from the same sweep as the skims
//! ([`TransitSkimmer::skim_with`]), so they cannot drift apart. Results do
//! not depend on the thread count: each origin's paths are kept and added in
//! origin order.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::classes::PathClass;
use crate::drive::{DriveAccess, DriveLink, LotKind, class_ix};
use crate::notice::TransitNotice;
use crate::raptor::{Label, PathMode, RideRef};
use crate::skims::{
    PathEnds, Period, Rec, RecordedPaths, SkimOptions, SweepSet, TransitSkimmer, Wants,
    alight_stop, board_stop, drive_link, held_variant,
};
use crate::walk::{METERS_PER_MILE, WalkLinks, Zone, haversine_m};

/// One row of a transit trip table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitTrip {
    /// Zone IDs, as in [`Zone::id`].
    pub origin: i64,
    pub destination: i64,
    /// A skim period label (`EA`, `AM`, `MD`, `PM`, `EV`).
    pub period: String,
    /// The skim the trip's mode reads: `WLK_LOC_WLK`, `DRV_EXP_WLK`,
    /// `WLK_COM_DRV`, and so on ([`path_for_trip_mode`]).
    pub path: String,
    /// Person trips (may be fractional).
    pub trips: f64,
}

/// The skim a donor trip mode reads (trip_mode_choice.csv): `WALK_LOC`
/// reads `WLK_LOC_WLK`; `DRIVE_LOC` reads `DRV_LOC_WLK` going out
/// (`outbound`) and `WLK_LOC_DRV` coming home. `None` for a mode that is not
/// transit.
pub fn path_for_trip_mode(trip_mode: &str, outbound: bool) -> Option<String> {
    let (access, class) = trip_mode.split_once('_')?;
    let class = PathClass::ALL.into_iter().find(|c| c.code() == class)?;
    let ends = match access {
        "WALK" => PathEnds::WalkWalk,
        "DRIVE" if outbound => PathEnds::DriveWalk,
        "DRIVE" => PathEnds::WalkDrive,
        _ => return None,
    };
    Some(ends.path_name(PathMode::Class(class)))
}

/// The period a departure hour (0 to 23, as the demand model's `depart`)
/// falls in, by the periods' start and end.
pub fn period_of_hour(periods: &[Period], hour: i32) -> Option<String> {
    let t = hour * 3_600;
    periods
        .iter()
        .find(|p| p.start <= t && t < p.end)
        .map(|p| p.label.clone())
}

/// Loads on one route in one period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RouteLoad {
    pub feed_id: String,
    pub route_id: String,
    /// "feed-id 86 Montpelier LINK Express".
    pub route_label: String,
    pub agency_id: Option<String>,
    pub agency_name: String,
    /// `LOC` ... `COM`.
    pub class: String,
    pub route_type: u16,
    pub period: String,
    pub boardings: f64,
    pub alightings: f64,
    /// Boardings that are a transfer from another vehicle.
    pub transfer_boardings: f64,
    pub passenger_miles: f64,
    pub passenger_hours: f64,
}

/// Loads at one stop in one period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StopLoad {
    pub feed_id: String,
    pub stop_id: String,
    pub stop_name: String,
    pub lon: f64,
    pub lat: f64,
    pub period: String,
    pub boardings: f64,
    pub alightings: f64,
    pub transfer_boardings: f64,
}

/// Transfers from one route to another in one period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransferLoad {
    pub period: String,
    pub from_feed_id: String,
    pub from_route_id: String,
    pub from_route_label: String,
    pub to_feed_id: String,
    pub to_route_id: String,
    pub to_route_label: String,
    pub transfers: f64,
}

/// Linked trips through one lot or station in one period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LotLoad {
    pub lot_id: String,
    pub lot_name: String,
    pub kind: LotKind,
    pub period: String,
    /// `DRV_LOC_WLK` (drive to the lot) or `WLK_LOC_DRV` (drive home).
    pub path: String,
    pub trips: f64,
}

/// The road portion of one selected transit path at one departure minute.
/// One linked person trip contributes one drive leg, even with transfers.
/// These are road zone endpoints, not road network edges. Access runs from
/// the transit origin to the lot's zone; egress runs from the lot's zone
/// to the transit destination. A road leg may be intrazonal even though a
/// transit path from a zone to itself is unavailable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriveLegLoad {
    pub origin: i64,
    pub destination: i64,
    /// The original transit OD, retained for occupancy conversion.
    pub transit_origin: i64,
    pub transit_destination: i64,
    pub lot_id: String,
    pub path: String,
    pub period: String,
    /// Departure minute of the transit path, seconds of the service day.
    /// This is not the time a returning rider leaves the lot.
    pub depart: i32,
    /// Directed drive time charged by the selected link, excluding walking.
    pub drive_seconds: u32,
    pub drive_miles: f64,
    /// Linked person trips assigned to this minute, before occupancy conversion.
    pub trips: f64,
}

/// All selected drive minutes for fixed timetable, options, zones, walking
/// links, and drive links. Build once with [`TransitSkimmer::prepare_drive_legs`].
/// Loading new demand performs no routing and does not change this snapshot.
/// Rebuild after changing any of those inputs, including road-derived drive
/// times or lot choices. No approximation or sampling of minutes is used.
#[derive(Clone, Debug)]
pub struct DriveLegPlan {
    zone_of: BTreeMap<i64, usize>,
    zone_ids: Vec<i64>,
    lots: Vec<(String, i64)>,
    periods: Vec<String>,
    cells: BTreeMap<DemandKey, Vec<DriveMinute>>,
}

/// Keep strings and OD metadata once per plan, not once per minute.
#[derive(Clone, Copy, Debug)]
struct DriveMinute {
    depart: i32,
    lot: u32,
    drive_seconds: u32,
    drive_miles: f64,
}

impl DriveLegPlan {
    /// Load valid drive rows onto the prepared paths. Walk rows, invalid rows,
    /// and pairs without a skim path produce no road legs. For unloaded-trip
    /// diagnostics and transit loads, use [`TransitSkimmer::assign_with_drive_legs`].
    /// Duplicate rows are summed in table order, then cells and minutes are
    /// emitted in the same fixed order as assignment. Each weight is computed
    /// as `cell_trips / selected_minutes`, exactly as assignment computes it.
    pub fn load(&self, trips: &[TransitTrip]) -> Vec<DriveLegLoad> {
        let mut demand: BTreeMap<DemandKey, f64> = BTreeMap::new();
        for r in trips {
            if !(r.trips.is_finite() && r.trips >= 0.0) {
                continue;
            }
            let Some((ends, mode)) = PathEnds::parse(&r.path) else {
                continue;
            };
            let (Some(&o), Some(&d)) = (
                self.zone_of.get(&r.origin),
                self.zone_of.get(&r.destination),
            ) else {
                continue;
            };
            let Some(pi) = self.periods.iter().position(|p| *p == r.period) else {
                continue;
            };
            let key = (ends, mode, o, d, pi);
            if self.cells.contains_key(&key) {
                *demand.entry(key).or_default() += r.trips;
            }
        }
        let mut out = Vec::new();
        for (key, cell_trips) in demand {
            let minutes = &self.cells[&key];
            let w = cell_trips / minutes.len() as f64;
            let (ends, mode, o, d, pi) = key;
            out.extend(minutes.iter().map(|minute| {
                let (lot_id, lot_zone) = &self.lots[minute.lot as usize];
                let (origin, destination) = match ends {
                    PathEnds::DriveWalk => (self.zone_ids[o], *lot_zone),
                    PathEnds::WalkDrive => (*lot_zone, self.zone_ids[d]),
                    PathEnds::WalkWalk => unreachable!("only drive cells are prepared"),
                };
                DriveLegLoad {
                    origin,
                    destination,
                    transit_origin: self.zone_ids[o],
                    transit_destination: self.zone_ids[d],
                    lot_id: lot_id.clone(),
                    path: ends.path_name(mode),
                    period: self.periods[pi].clone(),
                    depart: minute.depart,
                    drive_seconds: minute.drive_seconds,
                    drive_miles: minute.drive_miles,
                    trips: w,
                }
            }));
        }
        out
    }
}

/// Totals for one path and period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PathLoad {
    pub period: String,
    pub path: String,
    /// Trips in the table.
    pub trips_given: f64,
    /// Trips loaded (linked trips).
    pub linked_trips: f64,
    pub boardings: f64,
    pub transfer_boardings: f64,
    pub passenger_miles: f64,
    pub passenger_hours: f64,
}

/// Trips that could not be loaded, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnloadedTrips {
    pub period: String,
    pub path: String,
    pub reason: String,
    pub trips: f64,
    /// Table rows (or zone pairs, for a pair without a path).
    pub rows: usize,
}

/// Boardings by agency and class, for the comparison with the National
/// Transit Database (which reports boardings by agency and mode).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgencyBoardings {
    pub feed_id: String,
    pub agency_id: Option<String>,
    pub agency_name: String,
    pub class: String,
    pub boardings: f64,
}

/// A trip table loaded onto the transit paths.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitLoads {
    /// Period labels in skim order.
    pub periods: Vec<String>,
    /// Routes with any load, by route then period.
    pub routes: Vec<RouteLoad>,
    /// Stops with any boarding or alighting, by stop then period.
    pub stops: Vec<StopLoad>,
    pub transfers: Vec<TransferLoad>,
    pub lots: Vec<LotLoad>,
    /// Every path and period in the table.
    pub paths: Vec<PathLoad>,
    pub unloaded: Vec<UnloadedTrips>,
    /// Linked trips loaded, all periods.
    pub linked_trips: f64,
    /// Boardings, all periods.
    pub boardings: f64,
    pub notices: Vec<TransitNotice>,
}

impl TransitLoads {
    /// Route loads summed over the periods ("DAY"), by route.
    pub fn routes_for_day(&self) -> Vec<RouteLoad> {
        let mut out: Vec<RouteLoad> = Vec::new();
        for r in &self.routes {
            match out
                .iter_mut()
                .find(|x| x.feed_id == r.feed_id && x.route_id == r.route_id)
            {
                Some(x) => {
                    x.boardings += r.boardings;
                    x.alightings += r.alightings;
                    x.transfer_boardings += r.transfer_boardings;
                    x.passenger_miles += r.passenger_miles;
                    x.passenger_hours += r.passenger_hours;
                }
                None => {
                    let mut x = r.clone();
                    x.period = "DAY".into();
                    out.push(x);
                }
            }
        }
        out
    }

    /// Stop loads summed over the periods ("DAY"), by stop.
    pub fn stops_for_day(&self) -> Vec<StopLoad> {
        let mut out: Vec<StopLoad> = Vec::new();
        for s in &self.stops {
            match out
                .iter_mut()
                .find(|x| x.feed_id == s.feed_id && x.stop_id == s.stop_id)
            {
                Some(x) => {
                    x.boardings += s.boardings;
                    x.alightings += s.alightings;
                    x.transfer_boardings += s.transfer_boardings;
                }
                None => {
                    let mut x = s.clone();
                    x.period = "DAY".into();
                    out.push(x);
                }
            }
        }
        out
    }

    /// Boardings by feed, agency, and class over the day, sorted by feed,
    /// agency, and class.
    pub fn boardings_by_agency_and_class(&self) -> Vec<AgencyBoardings> {
        let mut m: BTreeMap<(String, Option<String>, String, String), f64> = BTreeMap::new();
        for r in &self.routes {
            *m.entry((
                r.feed_id.clone(),
                r.agency_id.clone(),
                r.agency_name.clone(),
                r.class.clone(),
            ))
            .or_default() += r.boardings;
        }
        m.into_iter()
            .map(
                |((feed_id, agency_id, agency_name, class), boardings)| AgencyBoardings {
                    feed_id,
                    agency_id,
                    agency_name,
                    class,
                    boardings,
                },
            )
            .collect()
    }
}

/// Accumulators keyed by index, summed in a fixed order.
#[derive(Default, Clone, Copy)]
struct RouteAcc {
    boardings: f64,
    alightings: f64,
    transfer_boardings: f64,
    miles: f64,
    hours: f64,
}

#[derive(Default, Clone, Copy)]
struct StopAcc {
    boardings: f64,
    alightings: f64,
    transfer_boardings: f64,
}

#[derive(Default, Clone, Copy)]
struct PathAcc {
    given: f64,
    linked: f64,
    boardings: f64,
    transfer_boardings: f64,
    miles: f64,
    hours: f64,
}

/// Recorded paths of one origin by (destination, period, variant).
type RecsByCell<'a> = BTreeMap<(u32, u8, u8), Vec<&'a Rec>>;

/// Key of a demand cell: (ends, mode, origin, destination, period).
type DemandKey = (PathEnds, PathMode, usize, usize, usize);

/// One rider path recorded at a departure minute, for checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedPath {
    pub path: String,
    pub origin: usize,
    pub destination: usize,
    pub period: String,
    /// Departure minute, seconds of the service day.
    pub depart: i32,
    /// 0: the class's own path; 1: the best lower-class path.
    pub variant: u8,
    pub rides: Vec<RideRef>,
}

/// The rides of a label.
pub(crate) fn rides_of(l: &Label) -> Vec<RideRef> {
    l.rides[..l.boards as usize].to_vec()
}

/// The same availability and held-variant rule for direct and prepared loads.
fn selected_variant(
    set: &SweepSet,
    o: usize,
    d: usize,
    pi: usize,
    opts: &SkimOptions,
) -> Result<(usize, f64), &'static str> {
    let Some(sums) = set.results[o].as_ref() else {
        return Err("the origin zone has no way to reach a stop for this path");
    };
    let np = opts.periods.len();
    let n = set.results.len();
    let per = &opts.periods[pi];
    let n_minutes = ((per.end - per.start) as f64 / opts.departure_step as f64).ceil();
    let served = |v: usize| sums[((v * np + pi) * n + d) * set.nc + crate::skims::C_SERVED];
    let lower = match set.mode {
        PathMode::Class(c) if c != PathClass::Loc => Some(served(1)),
        _ => None,
    };
    let v = held_variant(served(0), lower, n_minutes, opts.min_served_share).ok_or(
        "the pair has no path in at least the share of the period's minutes the skims \
         require, so its skim is 0",
    )?;
    Ok((v, served(v)))
}

/// Resolve the same first/last stop link used for the lot tally.
fn selected_drive_link<'a>(
    sk: &TransitSkimmer<'_>,
    dr: &'a DriveAccess,
    key: DemandKey,
    r: &Rec,
) -> Option<&'a DriveLink> {
    let (ends, PathMode::Class(c), o, d, _) = key else {
        return None;
    };
    let ci = class_ix(c);
    match ends {
        PathEnds::DriveWalk => Some(drive_link(
            &dr.access[ci][o],
            board_stop(&sk.timetable, &r.choice.label),
        )),
        PathEnds::WalkDrive => Some(drive_link(
            &dr.egress[ci][d],
            alight_stop(&sk.timetable, &r.choice.label),
        )),
        PathEnds::WalkWalk => None,
    }
}

fn drive_leg(
    zones: &[Zone],
    dr: &DriveAccess,
    key: DemandKey,
    per: &Period,
    r: &Rec,
    link: &DriveLink,
    trips: f64,
) -> DriveLegLoad {
    let (ends, mode, o, d, _) = key;
    let lot = &dr.lots[link.lot as usize];
    let (origin, destination) = match ends {
        PathEnds::DriveWalk => (zones[o].id, lot.zone_id),
        PathEnds::WalkDrive => (lot.zone_id, zones[d].id),
        PathEnds::WalkWalk => unreachable!("a drive link has a drive end"),
    };
    DriveLegLoad {
        origin,
        destination,
        transit_origin: zones[o].id,
        transit_destination: zones[d].id,
        lot_id: lot.id.clone(),
        path: ends.path_name(mode),
        period: per.label.clone(),
        depart: r.t,
        drive_seconds: link.drive_s,
        drive_miles: link.drive_mi,
        trips,
    }
}

impl TransitSkimmer<'_> {
    /// Loads `trips` onto the paths the skims choose, with the same
    /// walking table and drive access links as [`TransitSkimmer::skim_with`]
    /// (`drive` may be `None` when the table has no drive access trips).
    ///
    /// How the run calls it, after the demand model, with the skimmer and
    /// walking table it skimmed with:
    ///
    /// ```ignore
    /// let periods = tm_transit::mtc_tm1_periods();
    /// let trips: Vec<tm_transit::TransitTrip> = trips_csv_rows
    ///     .filter_map(|r| {
    ///         let path = tm_transit::assign::path_for_trip_mode(&r.trip_mode, r.outbound)?;
    ///         Some(tm_transit::TransitTrip {
    ///             origin: r.origin,
    ///             destination: r.destination,
    ///             period: tm_transit::assign::period_of_hour(&periods, r.depart)?,
    ///             path,
    ///             trips: 1.0,
    ///         })
    ///     })
    ///     .collect();
    /// let loads = skimmer.assign(&zones, &walk, Some(&drive), &trips);
    /// ```
    pub fn assign(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
        trips: &[TransitTrip],
    ) -> TransitLoads {
        self.assign_inner(zones, walk, drive, trips, false).0
    }

    /// Assign transit and return each selected drive leg with its minute load.
    /// This uses one sweep and the same path records for both results. The
    /// existing [`TransitLoads`] layout and [`Self::assign`] output are unchanged.
    pub fn assign_with_drive_legs(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
        trips: &[TransitTrip],
    ) -> (TransitLoads, Vec<DriveLegLoad>) {
        let (loads, _, legs) = self.assign_inner(zones, walk, drive, trips, true);
        (loads, legs)
    }

    /// Prepare every drive OD, period, class, and selected minute in one sweep
    /// for repeated demand loading. This is an explicit, caller-owned snapshot,
    /// not a global cache. Walking-only callers pay no preparation cost.
    ///
    /// ```ignore
    /// let plan = skimmer.prepare_drive_legs(&zones, &walk, &drive);
    /// for trips in feedback_trip_tables {
    ///     let road_legs = plan.load(&trips); // no transit search
    /// }
    /// // Rebuild the plan if feedback changes drive times or links.
    /// ```
    pub fn prepare_drive_legs(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: &DriveAccess,
    ) -> DriveLegPlan {
        let wants = self.drive_plan_wants(zones.len());
        let (sets, recorded) = self.sweep_all(zones, walk, Some(drive), Some(&wants));
        self.drive_plan_from_sweep(zones, drive, &sets, &recorded)
    }

    pub(crate) fn drive_plan_wants(&self, n: usize) -> Wants {
        let np = self.options().periods.len();
        let mut wants = Wants::default();
        for c in self.timetable.classes_present() {
            for ends in [PathEnds::DriveWalk, PathEnds::WalkDrive] {
                let origins = wants.map.entry((ends, PathMode::Class(c))).or_default();
                for o in 0..n {
                    origins.insert(o, vec![true; n * np]);
                }
            }
        }
        wants
    }

    pub(crate) fn drive_plan_from_sweep(
        &self,
        zones: &[Zone],
        drive: &DriveAccess,
        sets: &[SweepSet],
        recorded: &[RecordedPaths],
    ) -> DriveLegPlan {
        let mut cells = BTreeMap::new();
        for rp in recorded {
            if rp.ends == PathEnds::WalkWalk {
                continue;
            }
            let set = sets
                .iter()
                .find(|s| s.ends == rp.ends && s.mode == rp.mode)
                .expect("sweep set");
            let mut grouped: RecsByCell<'_> = BTreeMap::new();
            for r in &rp.recs {
                grouped.entry((r.z, r.pi, r.variant)).or_default().push(r);
            }
            for ((d, pi, variant), recs) in grouped {
                let (d, pi) = (d as usize, pi as usize);
                let Ok((v, count)) = selected_variant(set, rp.origin, d, pi, self.options()) else {
                    continue;
                };
                if variant as usize != v || recs.is_empty() {
                    continue;
                }
                assert_eq!(
                    recs.len() as f64,
                    count,
                    "every selected minute is recorded"
                );
                let key = (rp.ends, rp.mode, rp.origin, d, pi);
                let minutes = recs
                    .into_iter()
                    .map(|r| {
                        let link = selected_drive_link(self, drive, key, r).expect("drive path");
                        DriveMinute {
                            depart: r.t,
                            lot: link.lot,
                            drive_seconds: link.drive_s,
                            drive_miles: link.drive_mi,
                        }
                    })
                    .collect();
                cells.insert(key, minutes);
            }
        }
        DriveLegPlan {
            zone_of: zones.iter().enumerate().map(|(i, z)| (z.id, i)).collect(),
            zone_ids: zones.iter().map(|z| z.id).collect(),
            lots: drive
                .lots
                .iter()
                .map(|l| (l.id.clone(), l.zone_id))
                .collect(),
            periods: self
                .options()
                .periods
                .iter()
                .map(|p| p.label.clone())
                .collect(),
            cells,
        }
    }

    /// Every path recorded while loading `trips`, one per departure minute
    /// and variant, for checking the loads against an independent search.
    #[doc(hidden)]
    pub fn recorded_paths(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
        trips: &[TransitTrip],
    ) -> Vec<RecordedPath> {
        self.assign_inner(zones, walk, drive, trips, false).1
    }

    fn assign_inner(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
        trips: &[TransitTrip],
        collect_drive: bool,
    ) -> (TransitLoads, Vec<RecordedPath>, Vec<DriveLegLoad>) {
        let tt = &self.timetable;
        let opts = self.options();
        let periods = &opts.periods;
        let np = periods.len();
        let n = zones.len();
        let zone_of: BTreeMap<i64, usize> =
            zones.iter().enumerate().map(|(i, z)| (z.id, i)).collect();
        let present = tt.classes_present();

        // The table, summed by cell in table order.
        let mut demand: BTreeMap<DemandKey, f64> = BTreeMap::new();
        let mut given: BTreeMap<(usize, String), f64> = BTreeMap::new();
        let mut unloaded: BTreeMap<(String, String, String), (f64, usize)> = BTreeMap::new();
        let mut miss = |period: &str, path: &str, why: &str, t: f64| {
            let e = unloaded
                .entry((period.to_string(), path.to_string(), why.to_string()))
                .or_insert((0.0, 0));
            e.0 += t;
            e.1 += 1;
        };
        for r in trips {
            let pi = periods.iter().position(|p| p.label == r.period);
            if let Some(pi) = pi {
                *given.entry((pi, r.path.clone())).or_default() += r.trips;
            }
            let Some(pi) = pi else {
                miss(
                    &r.period,
                    &r.path,
                    "the period is not a skim period",
                    r.trips,
                );
                continue;
            };
            let Some((ends, mode)) = PathEnds::parse(&r.path) else {
                miss(
                    &r.period,
                    &r.path,
                    "the path is not a transit skim name",
                    r.trips,
                );
                continue;
            };
            let (Some(&o), Some(&d)) = (zone_of.get(&r.origin), zone_of.get(&r.destination)) else {
                miss(&r.period, &r.path, "a zone ID is not a skim zone", r.trips);
                continue;
            };
            if o == d {
                miss(
                    &r.period,
                    &r.path,
                    "origin and destination are the same zone, which has no transit path",
                    r.trips,
                );
                continue;
            }
            if !(r.trips.is_finite() && r.trips >= 0.0) {
                miss(
                    &r.period,
                    &r.path,
                    "the trips are not a number of 0 or more",
                    r.trips,
                );
                continue;
            }
            let has_class = match mode {
                PathMode::Class(c) => present.contains(&c),
                PathMode::AnyTransit => true,
            };
            if !has_class {
                miss(&r.period, &r.path, "no route of the class runs", r.trips);
                continue;
            }
            if ends != PathEnds::WalkWalk && drive.is_none() {
                miss(
                    &r.period,
                    &r.path,
                    "drive access was not given, so drive access paths are not skimmed",
                    r.trips,
                );
                continue;
            }
            *demand.entry((ends, mode, o, d, pi)).or_default() += r.trips;
        }

        // Record the paths of every cell with demand.
        let mut wants = Wants::default();
        for &(ends, mode, o, d, pi) in demand.keys() {
            wants
                .map
                .entry((ends, mode))
                .or_default()
                .entry(o)
                .or_insert_with(|| vec![false; n * np])[d * np + pi] = true;
        }
        let (sets, recorded) = self.sweep_all(zones, walk, drive, Some(&wants));
        let set_of = |ends: PathEnds, mode: PathMode| {
            sets.iter()
                .find(|s| s.ends == ends && s.mode == mode)
                .expect("a sweep set per mode and ends")
        };
        // (ends, mode, origin) -> recorded paths grouped by (z, pi, variant).
        let mut by_cell: BTreeMap<(PathEnds, PathMode, usize), RecsByCell<'_>> = BTreeMap::new();
        for rp in &recorded {
            let m = by_cell.entry((rp.ends, rp.mode, rp.origin)).or_default();
            for r in &rp.recs {
                m.entry((r.z, r.pi, r.variant)).or_default().push(r);
            }
        }

        // Segment miles of every pattern.
        let seg_mi: Vec<Vec<f64>> = tt
            .patterns
            .iter()
            .map(|p| {
                p.stops
                    .windows(2)
                    .map(|w| {
                        let (a, b) = (&tt.stops[w[0] as usize], &tt.stops[w[1] as usize]);
                        haversine_m(a.lon, a.lat, b.lon, b.lat) / METERS_PER_MILE
                    })
                    .collect()
            })
            .collect();
        let nr = tt.routes.len();
        let ns = tt.stops.len();
        let mut route_acc = vec![RouteAcc::default(); nr * np];
        let mut stop_acc = vec![StopAcc::default(); ns * np];
        let mut xfer_acc: BTreeMap<(usize, u32, u32), f64> = BTreeMap::new();
        let mut lot_acc: BTreeMap<(u32, usize, PathEnds, PathMode), f64> = BTreeMap::new();
        let mut path_acc: BTreeMap<(usize, PathEnds, PathMode), PathAcc> = BTreeMap::new();
        let mut checks = Vec::new();
        let mut drive_legs = Vec::new();
        for (&(ends, mode, o, d, pi), &cell_trips) in &demand {
            let per = &periods[pi];
            let pa = path_acc.entry((pi, ends, mode)).or_default();
            let set = set_of(ends, mode);
            let (v, count) = match selected_variant(set, o, d, pi, opts) {
                Ok(selected) => selected,
                Err(reason) => {
                    miss(&per.label, &ends.path_name(mode), reason, cell_trips);
                    continue;
                }
            };
            let empty = Vec::new();
            let recs = by_cell
                .get(&(ends, mode, o))
                .and_then(|m| m.get(&(d as u32, pi as u8, v as u8)))
                .unwrap_or(&empty);
            debug_assert_eq!(recs.len() as f64, count);
            let w = cell_trips / count;
            for r in recs {
                let l = &r.choice.label;
                checks.push(RecordedPath {
                    path: ends.path_name(mode),
                    origin: o,
                    destination: d,
                    period: per.label.clone(),
                    depart: r.t,
                    variant: r.variant,
                    rides: rides_of(l),
                });
                pa.linked += w;
                pa.boardings += w * l.boards as f64;
                pa.transfer_boardings += w * (l.boards as f64 - 1.0);
                let mut prev_route: Option<u32> = None;
                for (i, rr) in l.rides[..l.boards as usize].iter().enumerate() {
                    let p = &tt.patterns[rr.pattern as usize];
                    let (j, b, a) = (
                        rr.trip as usize,
                        rr.board_pos as usize,
                        rr.alight_pos as usize,
                    );
                    let (rb, ra) = (p.route_at[b] as usize, p.route_at[a - 1] as usize);
                    let (sb, sa) = (p.stops[b] as usize, p.stops[a] as usize);
                    route_acc[rb * np + pi].boardings += w;
                    route_acc[ra * np + pi].alightings += w;
                    stop_acc[sb * np + pi].boardings += w;
                    stop_acc[sa * np + pi].alightings += w;
                    if i > 0 {
                        route_acc[rb * np + pi].transfer_boardings += w;
                        stop_acc[sb * np + pi].transfer_boardings += w;
                        if let Some(from) = prev_route {
                            *xfer_acc.entry((pi, from, rb as u32)).or_default() += w;
                        }
                    }
                    for pos in b..a {
                        let ru = p.route_at[pos] as usize;
                        let end = if pos + 1 == a {
                            p.arr(j, a)
                        } else {
                            p.dep(j, pos + 1)
                        };
                        let h = (end - p.dep(j, pos)) as f64 / 3_600.0;
                        route_acc[ru * np + pi].miles += w * seg_mi[rr.pattern as usize][pos];
                        route_acc[ru * np + pi].hours += w * h;
                        pa.miles += w * seg_mi[rr.pattern as usize][pos];
                        pa.hours += w * h;
                    }
                    prev_route = Some(ra as u32);
                }
                if let Some(dr) = drive {
                    let key = (ends, mode, o, d, pi);
                    if let Some(link) = selected_drive_link(self, dr, key, r) {
                        *lot_acc.entry((link.lot, pi, ends, mode)).or_default() += w;
                        if collect_drive {
                            drive_legs.push(drive_leg(zones, dr, key, per, r, link, w));
                        }
                    }
                }
            }
        }

        // Tables.
        let feed_id = |f: u16| tt.feed_ids.get(f as usize).cloned().unwrap_or_default();
        let agency_name = |r: &crate::timetable::TtRoute| -> String {
            let ags = &self.feeds()[r.feed as usize].feed.agencies;
            let hit = match &r.agency_id {
                Some(id) => ags
                    .iter()
                    .find(|a| a.agency_id.as_deref() == Some(id.as_str())),
                None => None,
            };
            hit.or(ags.first())
                .map(|a| a.name.trim().to_string())
                .unwrap_or_default()
        };
        let mut routes = Vec::new();
        for (ri, r) in tt.routes.iter().enumerate() {
            for (pi, per) in periods.iter().enumerate() {
                let a = route_acc[ri * np + pi];
                if a.boardings == 0.0 && a.alightings == 0.0 && a.miles == 0.0 {
                    continue;
                }
                routes.push(RouteLoad {
                    feed_id: feed_id(r.feed),
                    route_id: r.route_id.clone(),
                    route_label: r.label.clone(),
                    agency_id: r.agency_id.clone(),
                    agency_name: agency_name(r),
                    class: r.class.code().to_string(),
                    route_type: r.route_type,
                    period: per.label.clone(),
                    boardings: a.boardings,
                    alightings: a.alightings,
                    transfer_boardings: a.transfer_boardings,
                    passenger_miles: a.miles,
                    passenger_hours: a.hours,
                });
            }
        }
        let mut stops = Vec::new();
        for (si, s) in tt.stops.iter().enumerate() {
            for (pi, per) in periods.iter().enumerate() {
                let a = stop_acc[si * np + pi];
                if a.boardings == 0.0 && a.alightings == 0.0 {
                    continue;
                }
                stops.push(StopLoad {
                    feed_id: feed_id(s.feed),
                    stop_id: s.stop_id.clone(),
                    stop_name: s.name.clone(),
                    lon: s.lon,
                    lat: s.lat,
                    period: per.label.clone(),
                    boardings: a.boardings,
                    alightings: a.alightings,
                    transfer_boardings: a.transfer_boardings,
                });
            }
        }
        let transfers = xfer_acc
            .into_iter()
            .map(|((pi, a, b), x)| {
                let (ra, rb) = (&tt.routes[a as usize], &tt.routes[b as usize]);
                TransferLoad {
                    period: periods[pi].label.clone(),
                    from_feed_id: feed_id(ra.feed),
                    from_route_id: ra.route_id.clone(),
                    from_route_label: ra.label.clone(),
                    to_feed_id: feed_id(rb.feed),
                    to_route_id: rb.route_id.clone(),
                    to_route_label: rb.label.clone(),
                    transfers: x,
                }
            })
            .collect();
        let lots = match drive {
            Some(dr) => lot_acc
                .into_iter()
                .map(|((lot, pi, ends, mode), x)| {
                    let l = &dr.lots[lot as usize];
                    LotLoad {
                        lot_id: l.id.clone(),
                        lot_name: l.name.clone(),
                        kind: l.kind,
                        period: periods[pi].label.clone(),
                        path: ends.path_name(mode),
                        trips: x,
                    }
                })
                .collect(),
            None => Vec::new(),
        };
        for ((pi, path), g) in &given {
            if let Some((ends, mode)) = PathEnds::parse(path) {
                path_acc.entry((*pi, ends, mode)).or_default().given += g;
            }
        }
        let paths: Vec<PathLoad> = path_acc
            .iter()
            .map(|(&(pi, ends, mode), a)| PathLoad {
                period: periods[pi].label.clone(),
                path: ends.path_name(mode),
                trips_given: a.given,
                linked_trips: a.linked,
                boardings: a.boardings,
                transfer_boardings: a.transfer_boardings,
                passenger_miles: a.miles,
                passenger_hours: a.hours,
            })
            .collect();
        let unloaded: Vec<UnloadedTrips> = unloaded
            .into_iter()
            .map(|((period, path, reason), (trips, rows))| UnloadedTrips {
                period,
                path,
                reason,
                trips,
                rows,
            })
            .collect();
        // + 0.0: an empty sum is -0.0, which would print as "-0".
        let linked_trips: f64 = paths.iter().map(|p| p.linked_trips).sum::<f64>() + 0.0;
        let boardings: f64 = paths.iter().map(|p| p.boardings).sum::<f64>() + 0.0;
        let total: f64 = trips.iter().map(|t| t.trips).sum();
        let notices = load_notices(total, &unloaded, linked_trips, boardings);
        (
            TransitLoads {
                periods: periods.iter().map(|p| p.label.clone()).collect(),
                routes,
                stops,
                transfers,
                lots,
                paths,
                unloaded,
                linked_trips,
                boardings,
                notices,
            },
            checks,
            drive_legs,
        )
    }
}

fn load_notices(
    total: f64,
    unloaded: &[UnloadedTrips],
    linked: f64,
    boardings: f64,
) -> Vec<TransitNotice> {
    let mut v = vec![
        TransitNotice::info(
            "transit-loads",
            "Transit trips are loaded onto the paths the skims chose. For each zone pair, period, \
             and path, the trips are spread evenly over the departure minutes the skim averages, \
             and each minute's share rides that minute's path, so the loads reproduce the skims \
             (boardings per trip equal BOARDS, hours on board equal TOTIVT). A minute the skim \
             leaves out gets no trips. The demand model gives each trip's hour, not its minute, \
             so trips are spread over the whole period. Vehicle capacity does not limit loads, \
             and crowding does not change paths.",
        ),
        TransitNotice::info(
            "transit-loads",
            format!(
                "Linked trips and boardings are counted apart: a trip with one transfer is one \
                 linked trip and two boardings. {linked:.0} linked trips make {boardings:.0} \
                 boardings ({:.3} boardings per linked trip). A rider who stays seated when the \
                 vehicle continues as another trip makes one boarding, on the route boarded. \
                 Passenger miles use straight-line distance between successive stops, because \
                 the route shapes are not read, so they understate miles on winding routes.",
                if linked > 0.0 {
                    boardings / linked
                } else {
                    0.0
                }
            ),
        ),
    ];
    let lost: f64 = unloaded.iter().map(|u| u.trips).sum();
    if lost > 0.0 {
        let list: Vec<String> = unloaded
            .iter()
            .map(|u| format!("{} {} {:.0} ({})", u.path, u.period, u.trips, u.reason))
            .collect();
        v.push(TransitNotice::warning(
            "transit-loads",
            format!(
                "{lost:.0} of {total:.0} transit trips could not be loaded and are not in the \
                 boardings: {}.",
                list.join("; ")
            ),
        ));
    }
    v
}

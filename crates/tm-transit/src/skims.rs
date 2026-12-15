//! Period skims in the layout of MTC Travel Model One as ActivitySim's
//! `prototype_mtc` reads them.
//!
//! What the specs in `packs/mtc-tm1/configs` need, and how this module
//! provides it:
//!
//! - Names: `WLK_<class>_WLK_<field>__<period>` for the five classes and five
//!   periods, the drive-access forms `DRV_<class>_WLK_*` and
//!   `WLK_<class>_DRV_*`, and the accessibility path `WLK_TRN_WLK_*` for AM,
//!   MD, and PM, exactly the 718 transit columns of the example's
//!   `skims.omx`.
//! - Units: times in hundredths of a minute and fares in year-2000 cents
//!   ("time (minutes x 100)", "Fare, cents ($2000)", TransitSkims.job); the
//!   specs divide times by `TRANSIT_SCALE_FACTOR: 100` (constants.yaml) and
//!   use fares as they are. Boardings are a count. Drive distance is
//!   hundredths of a mile.
//! - Unavailable: every skim of a class is 0 where the class has no path.
//!   tour_mode_choice_annotate_choosers_preprocessor.csv makes a walk class
//!   available only when `TOTIVT/TRANSIT_SCALE_FACTOR > 0` both ways and,
//!   above local bus, `KEYIVT` summed over both ways is above 0;
//!   trip_mode_choice_annotate_trips_preprocessor.csv tests `TOTIVT > 0` for
//!   local bus and `KEYIVT > 0` for the others.
//! - A premium class with no usable path on its own mode holds the best
//!   lower-class path with `KEYIVT` 0, as TM1's skims do (in the example
//!   skims `WLK_EXP_WLK_TOTIVT__AM` is above 0 with `KEYIVT` 0 in all 600
//!   zone pairs). The tour rule above then lets a tour ride the class one way
//!   and a lower class back.
//! - `WAIT` is `IWAIT + XWAIT` (TransitSkims.job: "Total wait time"; the
//!   example skims satisfy it to 1e-13).
//! - `WAUX` is the walk between stops plus the path's walk to its first stop
//!   and from its last stop beyond the two zones' nearest-stop walks, which
//!   are what the specs charge for access and egress.
//!
//! A period's skim describes the average rider over the whole period. Every
//! departure minute counts: a rider who leaves when no vehicle is due waits
//! for the next one that day, and the wait is initial wait. A pair is
//! written for a period only when at least
//! [`SkimOptions::min_served_share`] of its departure minutes has a path.
//!
//! Size, for very large regions (deferred): the result is 718 matrices of
//! zones squared 64-bit values, and 500 of them are the drive-access skims,
//! all zero today. That is 5.7 GB at 1,000 zones and 36 GB at 2,500. While
//! skimming, each origin also holds 13 sums per destination and period for
//! each path variant, about 3.6 GB at 1,000 zones with all five classes
//! present and 23 GB at 2,500. Storing only the non-zero matrices as 32-bit
//! values and writing each origin's row as it finishes would cut both, but
//! changes the type the run crate reads.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::gtfs::{EXPIRED_FEED_MONTHS, GtfsDate, format_gtfs_time};

use crate::FeedInput;
use crate::classes::{PathClass, classify_route_type, looks_like_express};
use crate::drive::{DriveAccess, DriveLink, DriveParams, ParkRideLot, RoadSkim, class_ix};
use crate::fares::{FareConversion, FareSystem};
use crate::notice::{TransitNotice, sources};
use crate::raptor::{
    Engine, Label, PathLeg, PathMode, PathRule, RaptorParams, RideRef, Source, better,
};
use crate::service_day::{
    EXPIRED_DAY_RULE, ExpiredOutcome, ServiceDayChoice, WINDOW_DAYS, choose_service_day_from,
    reference_date, settle_expired,
};
use crate::timetable::{
    DEFAULT_SEATED_LAYOVER_S, RouteClassOverride, Timetable, TimetableOptions, TimetableStats,
};
use crate::timezone::{RegionClock, canonical_zone, region_clock, shift_to_region_s};
use crate::walk::{METERS_PER_MILE, WalkLink, WalkLinks, WalkParams, Zone};

/// A skim time period: departures from `start` (inclusive) to `end`
/// (exclusive), seconds of the service day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Period {
    pub label: String,
    pub start: i32,
    pub end: i32,
}

/// The departure minutes averaged into each of MTC Travel Model One's five
/// periods: early AM 05:00 to 05:59, AM peak 06:00 to 09:59, midday 10:00 to
/// 14:59, PM peak 15:00 to 18:59, and evening 19:00 to 23:59.
///
/// The labels and the three daytime periods are TM1's (`skim_time_periods`
/// in packs/mtc-tm1/configs/network_los.yaml, hour breaks 0, 3, 5, 9, 14,
/// 18, 24, each hour h meaning h:00 to h:59; TransitSkims.job: "early AM,
/// before 6 am; AM peak period, 6 am to 10 am; midday, 10 am to 3 pm; PM
/// peak period, 3 pm to 7 pm; evening, after 7 pm"). TM1's early period
/// runs 03:00 to 06:00 and its evening period 19:00 to 03:00, but the demand
/// model schedules a trip only in hours 5 through 23
/// (tour_departure_and_duration_alternatives.csv). A skim that describes the
/// average rider must average the minutes a rider can leave, so the early
/// period is the hour from 05:00 and the evening period ends at midnight.
/// Averaging the evening to 03:00 would count three hours with almost no
/// service and no modeled trips. [`tm1_clock_periods`] gives TM1's own
/// spans.
pub fn mtc_tm1_periods() -> Vec<Period> {
    hour_periods(&[
        ("EA", 5, 6),
        ("AM", 6, 10),
        ("MD", 10, 15),
        ("PM", 15, 19),
        ("EV", 19, 24),
    ])
}

/// TM1's periods by the clock, with the early period from 03:00 and the
/// evening period to 03:00 the next morning. Not the default; see
/// [`mtc_tm1_periods`].
pub fn tm1_clock_periods() -> Vec<Period> {
    hour_periods(&[
        ("EA", 3, 6),
        ("AM", 6, 10),
        ("MD", 10, 15),
        ("PM", 15, 19),
        ("EV", 19, 27),
    ])
}

fn hour_periods(v: &[(&str, i32, i32)]) -> Vec<Period> {
    v.iter()
        .map(|&(label, a, b)| Period {
            label: label.into(),
            start: a * 3_600,
            end: b * 3_600,
        })
        .collect()
}

/// Settings for the skims. Build with [`SkimOptions::new`].
#[derive(Clone, Debug, PartialEq)]
pub struct SkimOptions {
    pub periods: Vec<Period>,
    /// Periods with the accessibility path `WLK_TRN_WLK` (AM, MD, PM in the
    /// example).
    pub accessibility_periods: Vec<String>,
    pub walk: WalkParams,
    pub raptor: RaptorParams,
    /// Seconds between departure minutes (60, as R5's `DEPARTURE_STEP_SEC`).
    pub departure_step: i32,
    /// Seconds added per transfer when choosing among the fastest paths
    /// with 1, 2, ... rides.
    pub transfer_penalty: i32,
    pub fare_conversion: FareConversion,
    /// (feed ID, US dollars per boarding) for feeds without fare files.
    pub fallback_fares: Vec<(String, f64)>,
    pub route_overrides: Vec<RouteClassOverride>,
    /// Stops farther than this from the zones' bounding box are dropped.
    pub stop_buffer_m: f64,
    /// Worker threads; 0 uses every available core. Results do not depend on
    /// it.
    pub threads: usize,
    /// Skim this date instead of the rule's choice.
    pub service_date: Option<GtfsDate>,
    /// A class is written for a zone pair in a period only when at least
    /// this share of the period's departure minutes has a path
    /// ([`DEFAULT_MIN_SERVED_SHARE`]).
    pub min_served_share: f64,
    /// The first day of the four weeks searched for the service day,
    /// normally the date the feeds were retrieved. With `None` it is the
    /// latest start of validity among the feeds; it is never today's date.
    pub reference_date: Option<GtfsDate>,
    /// The region's time zone (IANA name, for example `America/Denver`).
    /// With `None` it is the time zone of the stops near the zones, never
    /// the zone of the largest feed (see [`crate::timezone::region_clock`]).
    pub region_timezone: Option<String>,
    /// A rider stays seated when the next trip of the same vehicle block
    /// leaves the stop where a trip ends within this many seconds; `None`
    /// reads no blocks.
    pub seated_layover_s: Option<i32>,
}

/// 10 minutes: the donor pack weighs each transfer like 10 minutes of
/// in-vehicle time (`xfers_wlk_multiplier: 10` in tour_mode_choice.yaml).
pub const DEFAULT_TRANSFER_PENALTY_S: i32 = 600;

/// 50 km around the zones.
pub const DEFAULT_STOP_BUFFER_M: f64 = 50_000.0;

/// One half: a class is available for a zone pair in a period when a path
/// exists for at least half of the period's departure minutes, that is,
/// when most riders leaving in the period could use it. The value is this
/// program's choice.
///
/// Constructed cases it must separate: an hourly bus whose last trip leaves
/// at 19:05 has a path in 5 of the evening's 300 minutes (2%), and one trip
/// a day at 06:02 in 2 of the AM peak's 240 (1%); both must be unavailable.
/// An hourly bus that stops at 22:05 has a path in 185 of 300 evening
/// minutes (62%), and a bus every four hours in every daytime minute; both
/// must stay available. Any value from 3% to 61% does that.
///
/// Chittenden County, Vermont (schedules of 2026-12-08, 120 block groups),
/// local bus pairs with a path in any minute, by share of minutes: AM under
/// 25% 20, 25 to 50% 83, 50 to 75% 39, above 75% 4,325; midday 0, 48, 46,
/// 4,231; PM 5, 374, 527, 3,325; evening 162, 157, 1,722, 1,045. In the AM
/// and midday the choice between 25% and 75% moves under 3% of pairs. In
/// the PM it moves 21% and in the evening 61%, because service ends partway
/// through those periods and the share measures how late the last trip
/// runs: at one half, an evening pair needs a trip after 21:30. So the
/// evening result depends on this value, and a planner may want to test
/// another.
pub const DEFAULT_MIN_SERVED_SHARE: f64 = 0.5;

/// 1.5: the weight on in-vehicle time off the class's own mode when a path
/// on the class's own mode is compared with the best lower-class path
/// (TransitSkims.job `modefac`: "slow down non-key modes by 50 percent";
/// the job uses 1.1 or 1.2 for some pairs of premium modes, and 1.5 is used
/// for all here). Walk and wait weigh 2.0 (`modefac` for support links,
/// `iwaitfac`, `xwaitfac`).
pub const OTHER_MODE_IVT_WEIGHT: f64 = 1.5;

impl SkimOptions {
    pub fn new(fare_conversion: FareConversion) -> Self {
        Self {
            periods: mtc_tm1_periods(),
            accessibility_periods: vec!["AM".into(), "MD".into(), "PM".into()],
            walk: WalkParams::default(),
            raptor: RaptorParams::default(),
            departure_step: 60,
            transfer_penalty: DEFAULT_TRANSFER_PENALTY_S,
            fare_conversion,
            fallback_fares: Vec::new(),
            route_overrides: Vec::new(),
            stop_buffer_m: DEFAULT_STOP_BUFFER_M,
            threads: 0,
            service_date: None,
            min_served_share: DEFAULT_MIN_SERVED_SHARE,
            reference_date: None,
            region_timezone: None,
            seated_layover_s: Some(DEFAULT_SEATED_LAYOVER_S),
        }
    }
}

/// Why skims could not be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitError {
    NoZones,
    NoFeeds,
    /// No feed runs on any Tuesday, Wednesday, or Thursday.
    NoWeekdayService,
    /// No feed has a schedule that can be used, and at least one was left
    /// out because it ended too long ago. The text names each such feed,
    /// its agencies, and its last day of service.
    NoCurrentFeed(String),
    BadOption(String),
}

impl std::fmt::Display for TransitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransitError::NoZones => write!(f, "no zones were given"),
            TransitError::NoFeeds => write!(f, "no transit feeds were given"),
            TransitError::NoWeekdayService => write!(
                f,
                "no feed runs on any Tuesday, Wednesday, or Thursday, so no service day can be chosen"
            ),
            TransitError::NoCurrentFeed(m) => write!(f, "{m}"),
            TransitError::BadOption(m) => write!(f, "{m}"),
        }
    }
}

/// "Agency A, Agency B", or the feed ID when the feed names no agency.
fn agency_words(agencies: &[String], id: &str) -> String {
    if agencies.is_empty() {
        format!("the agency of feed {id}")
    } else {
        agencies.join(", ")
    }
}

/// Why no service day could be chosen: the feeds that ended too long ago,
/// when there are any.
fn no_service_day(feeds: &[FeedInput<'_>], reference: Option<GtfsDate>) -> TransitError {
    let Some((reference, _)) = reference_date(feeds, reference) else {
        return TransitError::NoWeekdayService;
    };
    let limit = reference.months_before(EXPIRED_FEED_MONTHS);
    let old: Vec<String> = feeds
        .iter()
        .filter_map(|f| {
            let ended = f.feed.service_span()?.1;
            let names: Vec<String> = f
                .feed
                .agencies
                .iter()
                .map(|a| a.name.trim().to_string())
                .filter(|n| !n.is_empty())
                .collect();
            (ended < limit).then(|| {
                format!(
                    "{} ({}, last day of service {})",
                    f.id,
                    agency_words(&names, f.id),
                    ended.iso()
                )
            })
        })
        .collect();
    if old.is_empty() {
        return TransitError::NoWeekdayService;
    }
    TransitError::NoCurrentFeed(format!(
        "no feed has a schedule that can be used: {} feed(s) ended more than \
         {EXPIRED_FEED_MONTHS} months before {} and are left out, so their agencies are not \
         modeled: {}",
        old.len(),
        reference.iso(),
        old.join("; ")
    ))
}

impl std::error::Error for TransitError {}

/// Path counts for one period and path mode.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PathSummary {
    pub period: String,
    /// `LOC` ... `COM`, or `TRN`.
    pub mode: String,
    /// Origin-destination pairs (not the same zone) whose skim holds a path
    /// on the class's own mode, so the class can be chosen for the trip.
    pub pairs_with_path: usize,
    pub pairs: usize,
    /// Mean, over those pairs, of the share of departure minutes that had
    /// such a path.
    pub mean_served_share: f64,
    /// Share of those pairs' departure minutes whose fare was unknown.
    pub unknown_fare_share: f64,
    /// Pairs of a premium class whose skim holds the best lower-class path
    /// with `KEYIVT` 0.
    #[serde(default)]
    pub pairs_lower_class: usize,
    /// Pairs with a path in some departure minutes but fewer than the
    /// share required, left unavailable.
    #[serde(default)]
    pub pairs_too_sparse: usize,
}

/// The skims and everything the planner needs to read them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitSkims {
    /// Zone IDs in matrix order.
    pub zone_ids: Vec<i64>,
    /// MTC-named matrices, origins by destinations, row-major.
    /// The demand-only path omits matrices whose cells are all zero.
    pub matrices: Vec<(String, Vec<f64>)>,
    /// Share of departure minutes with a path on the class's own mode,
    /// named like `WLK_LOC_WLK_SERVED__AM` (not a model input). It is kept
    /// for every pair, also those left unavailable for too small a share.
    /// The demand-only path omits this diagnostic.
    pub served_share: Vec<(String, Vec<f64>)>,
    pub service_day: ServiceDayChoice,
    /// Zones with at least one stop within walking distance.
    pub zones_with_access: usize,
    /// Walking distance in miles from each zone point to its nearest stop,
    /// `None` beyond the limit: what the donor's land-use column
    /// `access_dist_transit` holds.
    pub zone_access_miles: Vec<Option<f64>>,
    pub summaries: Vec<PathSummary>,
    /// Path counts of the drive access forms (`DRV_LOC_WLK`, `WLK_LOC_DRV`,
    /// ...), when drive access was skimmed.
    #[serde(default)]
    pub drive_summaries: Vec<DriveSummary>,
    pub notices: Vec<TransitNotice>,
    pub timetable_stats: TimetableStats,
}

/// Path counts for one drive access form, class, and period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DriveSummary {
    /// `DRV_LOC_WLK`, `WLK_EXP_DRV`, and so on.
    pub path: String,
    pub summary: PathSummary,
}

impl TransitSkims {
    pub fn matrix(&self, name: &str) -> Option<&[f64]> {
        self.matrices
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, m)| m.as_slice())
    }
    pub fn served(&self, name: &str) -> Option<&[f64]> {
        self.served_share
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, m)| m.as_slice())
    }
}

/// Fields of a class skim, in the example's order of appearance.
pub fn class_fields(class: PathClass, drive: bool) -> Vec<&'static str> {
    let mut v = vec!["TOTIVT"];
    if class != PathClass::Loc {
        v.push("KEYIVT");
    }
    if class == PathClass::Lrf {
        v.push("FERRYIVT");
    }
    v.extend(["FAR", "IWAIT", "XWAIT", "WAIT", "WAUX", "BOARDS"]);
    if drive {
        v.extend(["DTIM", "DDIST"]);
    }
    v
}

/// Fields of the accessibility path.
pub const TRN_FIELDS: [&str; 6] = ["IVT", "IWAIT", "XWAIT", "WACC", "WAUX", "WEGR"];

/// Every transit skim name, `BASE__PERIOD`.
pub fn skim_names(periods: &[Period], accessibility_periods: &[String]) -> Vec<String> {
    let mut v = Vec::new();
    for c in PathClass::ALL {
        for (pre, post, drive) in [
            ("WLK", "WLK", false),
            ("DRV", "WLK", true),
            ("WLK", "DRV", true),
        ] {
            for f in class_fields(c, drive) {
                for p in periods {
                    v.push(format!("{pre}_{}_{post}_{f}__{}", c.code(), p.label));
                }
            }
        }
    }
    for f in TRN_FIELDS {
        for p in accessibility_periods {
            v.push(format!("WLK_TRN_WLK_{f}__{p}"));
        }
    }
    v
}

// Accumulator slots.
const C_IVT: usize = 0;
const C_KEY: usize = 1;
const C_FERRY: usize = 2;
const C_IWAIT: usize = 3;
const C_XWAIT: usize = 4;
const C_WAUX: usize = 5;
const C_BOARDS: usize = 6;
const C_FARE: usize = 7;
const C_WACC: usize = 8;
const C_WEGR: usize = 9;
pub(crate) const C_SERVED: usize = 10;
const C_UNKNOWN: usize = 11;
/// Walk to the first stop and from the last stop beyond the two zones'
/// nearest-stop walks.
const C_XWALK: usize = 12;
const NC: usize = 13;
/// Drive time and distance, for drive access and egress paths.
const C_DTIM: usize = 13;
const C_DDIST: usize = 14;
const NC_DRIVE: usize = 15;

/// One origin's sums: [variant][period][destination][slot]. Variant 0 is
/// the path on the class's own mode; variant 1, for the premium classes, is
/// the best lower-class path.
type OriginSums = Vec<f64>;

/// How a path reaches transit and leaves it: the `WLK_..._WLK`,
/// `DRV_..._WLK`, and `WLK_..._DRV` forms of MTC's skim names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PathEnds {
    /// Walk to transit, walk from it.
    WalkWalk,
    /// Drive to a lot or station, walk at the other end (going out).
    DriveWalk,
    /// Walk to transit, drive home from a lot or station (coming home).
    WalkDrive,
}

impl PathEnds {
    pub const ALL: [PathEnds; 3] = [PathEnds::WalkWalk, PathEnds::DriveWalk, PathEnds::WalkDrive];

    /// (`WLK` or `DRV` before the class, `WLK` or `DRV` after it).
    pub fn codes(self) -> (&'static str, &'static str) {
        match self {
            PathEnds::WalkWalk => ("WLK", "WLK"),
            PathEnds::DriveWalk => ("DRV", "WLK"),
            PathEnds::WalkDrive => ("WLK", "DRV"),
        }
    }

    /// The skim name stem, for example `DRV_EXP_WLK` or `WLK_TRN_WLK`.
    pub fn path_name(self, mode: PathMode) -> String {
        let (a, b) = self.codes();
        format!("{a}_{}_{b}", mode.code())
    }

    /// Reads a stem such as `WLK_LOC_WLK` or `DRV_COM_WLK`.
    pub fn parse(name: &str) -> Option<(PathEnds, PathMode)> {
        let mut it = name.split('_');
        let (a, m, b) = (it.next()?, it.next()?, it.next()?);
        if it.next().is_some() {
            return None;
        }
        let ends = PathEnds::ALL.into_iter().find(|e| e.codes() == (a, b))?;
        let mode = if m == "TRN" {
            PathMode::AnyTransit
        } else {
            PathMode::Class(PathClass::ALL.into_iter().find(|c| c.code() == m)?)
        };
        if mode == PathMode::AnyTransit && ends != PathEnds::WalkWalk {
            return None;
        }
        Some((ends, mode))
    }

    fn drives(self) -> bool {
        self != PathEnds::WalkWalk
    }
}

/// The access side of a sweep: per zone, the stops a rider starts from
/// (walk links, or drive links as walking-table rows) and, for drive
/// access, what each link is made of.
pub(crate) struct AccessSide<'e> {
    pub rows: &'e [Vec<WalkLink>],
    pub drive: Option<&'e [Vec<DriveLink>]>,
}

/// One way of reaching the destination zones in a sweep.
pub(crate) struct EndSide<'e> {
    pub ends: PathEnds,
    /// Per zone, the stops it is reached from.
    pub rows: &'e [Vec<WalkLink>],
    /// Per stop, the zones it reaches.
    pub by_stop: &'e [Vec<u32>],
    /// Drive egress detail per zone (sorted by stop).
    pub drive: Option<&'e [Vec<DriveLink>]>,
    /// Accumulator slots.
    pub nc: usize,
}

/// One departure minute's chosen path, kept for loading trips.
#[derive(Clone, Copy)]
pub(crate) struct Rec {
    pub end: u8,
    pub z: u32,
    pub pi: u8,
    pub variant: u8,
    pub t: i32,
    pub choice: Choice,
}

/// One sweep's output for an origin: sums per end, and the recorded paths.
pub(crate) type SweepOut = (usize, Vec<OriginSums>, Vec<Rec>);

/// The variant a skim holds for a pair and period, by the served minutes
/// of the class's own path (`own`) and of the lower-class path (`lower`,
/// premium classes only): the own path where at least `min_share` of the
/// period's minutes have one, else the lower-class path where enough have
/// that, else none.
pub(crate) fn held_variant(
    own: f64,
    lower: Option<f64>,
    n_minutes: f64,
    min_share: f64,
) -> Option<usize> {
    if own / n_minutes >= min_share {
        Some(0)
    } else if lower.is_some_and(|l| l / n_minutes >= min_share) {
        Some(1)
    } else {
        None
    }
}

/// The stop a path boards first.
pub(crate) fn board_stop(tt: &Timetable, l: &Label) -> u32 {
    let r = &l.rides[0];
    tt.patterns[r.pattern as usize].stops[r.board_pos as usize]
}

/// The stop a path leaves its last vehicle at.
pub(crate) fn alight_stop(tt: &Timetable, l: &Label) -> u32 {
    let r = &l.rides[l.boards as usize - 1];
    tt.patterns[r.pattern as usize].stops[r.alight_pos as usize]
}

/// The drive link of a zone to or from `stop`.
pub(crate) fn drive_link(links: &[DriveLink], stop: u32) -> &DriveLink {
    let i = links
        .binary_search_by_key(&stop, |l| l.stop)
        .expect("a drive path starts or ends at a stop with a drive link");
    &links[i]
}

/// Per stop, the zones whose rows include it.
fn rows_by_stop(rows: &[Vec<WalkLink>], ns: usize) -> Vec<Vec<u32>> {
    let mut v: Vec<Vec<u32>> = vec![Vec::new(); ns];
    for (z, links) in rows.iter().enumerate() {
        for l in links {
            v[l.stop as usize].push(z as u32);
        }
    }
    v
}

/// The sums of one sweep kind for every origin.
pub(crate) struct SweepSet {
    pub mode: PathMode,
    pub ends: PathEnds,
    pub nc: usize,
    pub results: Vec<Option<OriginSums>>,
}

/// The paths recorded for one origin, mode, and pair of ends.
pub(crate) struct RecordedPaths {
    pub ends: PathEnds,
    pub mode: PathMode,
    pub origin: usize,
    pub recs: Vec<Rec>,
}

/// Paths loading needs recorded: per (ends, mode) and origin, flags over
/// `destination * periods + period`.
#[derive(Default)]
pub(crate) struct Wants {
    pub map: BTreeMap<(PathEnds, PathMode), BTreeMap<usize, Vec<bool>>>,
}

/// [`Wants`] for the ends of one sweep.
pub(crate) struct SweepWants<'w> {
    per_end: Vec<Option<&'w BTreeMap<usize, Vec<bool>>>>,
}

impl Wants {
    fn for_sweep<'w>(&'w self, mode: PathMode, ends: &[EndSide<'_>]) -> SweepWants<'w> {
        SweepWants {
            per_end: ends.iter().map(|e| self.map.get(&(e.ends, mode))).collect(),
        }
    }
}

impl SweepWants<'_> {
    fn origin_wanted(&self, o: usize) -> bool {
        self.per_end
            .iter()
            .any(|m| m.is_some_and(|m| m.contains_key(&o)))
    }

    fn for_origin(&self, o: usize) -> Vec<Option<&Vec<bool>>> {
        self.per_end
            .iter()
            .map(|m| m.and_then(|m| m.get(&o)))
            .collect()
    }
}

/// The walking a path does beyond the two zones' nearest-stop walks, at
/// its access and egress ends (for a driven end, the walk between lot and
/// stop), and its drive in (seconds, miles).
pub(crate) fn path_ends(
    tt: &Timetable,
    c: &Choice,
    o: usize,
    z: usize,
    access: &AccessSide<'_>,
    e: &EndSide<'_>,
    near: &[u32],
) -> (u32, u32, Option<(u32, f64)>) {
    let l = &c.label;
    let (xa, da) = match access.drive {
        None => (l.access.saturating_sub(near[o]), None),
        Some(d) => {
            let k = drive_link(&d[o], board_stop(tt, l));
            (k.walk_s, Some((k.drive_s, k.drive_mi)))
        }
    };
    let (xe, de) = match e.drive {
        None => (c.egress.saturating_sub(near[z]), None),
        Some(d) => {
            let k = drive_link(&d[z], alight_stop(tt, l));
            (k.walk_s, Some((k.drive_s, k.drive_mi)))
        }
    };
    (xa, xe, da.or(de))
}

/// The path chosen for one destination.
#[derive(Clone, Copy)]
pub(crate) struct Choice {
    /// Arrival at the zone plus the transfer charge, seconds: what paths
    /// are ranked by.
    pub cost: i64,
    pub label: Label,
    /// Walk from the last stop to the zone (for drive egress, the walk to
    /// the lot plus the drive).
    pub egress: u32,
}

/// The best path of copy `flag` to a zone for a rider who leaves at `t`:
/// the least arrival time plus `pen` per transfer, among arrivals within
/// `max_trip` of `t`.
fn best_at(
    eng: &Engine<'_>,
    flag: usize,
    egress: &[WalkLink],
    t: i32,
    (kmax, max_trip, pen): (usize, i64, i64),
) -> Option<Choice> {
    let mut best: Option<Choice> = None;
    for k in 1..=kmax {
        for e in egress {
            let l = eng.ride_label(k, flag, e.stop as usize);
            if !l.reached() {
                continue;
            }
            let arrive = l.arr as i64 + e.seconds as i64;
            if arrive - t as i64 > max_trip {
                continue;
            }
            let cost = arrive + pen * (l.boards as i64 - 1);
            if best.is_none_or(|b| cost < b.cost) {
                best = Some(Choice {
                    cost,
                    label: *l,
                    egress: e.seconds,
                });
            }
        }
    }
    best
}

/// Whether the best path from this departure minute replaces the one
/// carried from the minute after: a lower cost, or the same arrival by the
/// same last stop with a label the router's tie rules prefer (a shorter
/// walk from the zone, then more time on board).
fn replaces(new: &Choice, old: &Choice) -> bool {
    new.cost < old.cost
        || (new.cost == old.cost
            && new.label.arr == old.label.arr
            && new.egress == old.egress
            && better(&new.label, &old.label))
}

/// Twice the path's time by TM1's path weights, for a rider who leaves at
/// `t`: walk and wait at 2.0, in-vehicle time on the class's own mode at
/// 1.0 and on other modes at [`OTHER_MODE_IVT_WEIGHT`], plus the transfer
/// charge. Twice, so it stays a whole number.
fn tm1_weighted(c: &Choice, t: i32, pen: i64) -> i64 {
    let l = &c.label;
    let iwait = (l.first_board - t) as i64 - l.access as i64;
    let walk = l.access as i64 + l.waux as i64 + c.egress as i64;
    let other = (l.ivt - l.key_ivt) as i64;
    4 * (iwait + l.xwait as i64 + walk)
        + 2 * l.key_ivt as i64
        + (2.0 * OTHER_MODE_IVT_WEIGHT) as i64 * other
        + 2 * pen * (l.boards as i64 - 1)
}

/// Adds one departure minute's path to a destination's sums. `x_access`
/// and `x_egress` are the walking charged beyond the zones' nearest-stop
/// walks (for a driven end, the walk between lot and stop); `drive` is the
/// drive's seconds and miles.
fn add_minute(
    a: &mut [f64],
    c: &Choice,
    t: i32,
    x_access: u32,
    x_egress: u32,
    drive: Option<(u32, f64)>,
) {
    let l = &c.label;
    a[C_IVT] += l.ivt as f64;
    a[C_KEY] += l.key_ivt as f64;
    a[C_FERRY] += l.ferry_ivt as f64;
    a[C_IWAIT] += (l.first_board - t - l.access as i32) as f64;
    a[C_XWAIT] += l.xwait as f64;
    a[C_WAUX] += l.waux as f64;
    a[C_BOARDS] += l.boards as f64;
    a[C_FARE] += l.fare.cents as f64;
    a[C_WACC] += l.access as f64;
    a[C_WEGR] += c.egress as f64;
    a[C_XWALK] += (x_access + x_egress) as f64;
    a[C_SERVED] += 1.0;
    if l.fare.unknown {
        a[C_UNKNOWN] += 1.0;
    }
    if let Some((s, mi)) = drive {
        a[C_DTIM] += s as f64;
        a[C_DDIST] += mi;
    }
}

/// Path variants a mode keeps: 2 for the premium classes.
fn variants(mode: PathMode) -> usize {
    match mode {
        PathMode::Class(c) if c != PathClass::Loc => 2,
        _ => 1,
    }
}

/// A readable path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Itinerary {
    pub mode: String,
    pub depart: String,
    pub arrive: String,
    /// One line per leg.
    pub legs: Vec<String>,
    pub total_min: f64,
    pub access_min: f64,
    pub initial_wait_min: f64,
    pub in_vehicle_min: f64,
    pub transfer_wait_min: f64,
    pub transfer_walk_min: f64,
    pub egress_min: f64,
    pub boardings: u8,
    /// In the feeds' dollars; `None` when a ride had no applicable fare.
    pub fare_usd: Option<f64>,
    /// False when the path of a premium class is the best lower-class path
    /// (no ride on the class's own mode).
    #[serde(default = "yes")]
    pub rides_own_class: bool,
}

fn yes() -> bool {
    true
}

/// A feed's clock.
#[derive(Clone, Debug, PartialEq)]
struct FeedClock {
    zone: String,
    /// Seconds added to the feed's times.
    shift: i32,
    /// False when the zone is not one this program knows.
    known: bool,
}

/// Builds skims from feeds: chooses the service day and builds the
/// timetable and fares once, then skims any zone set.
pub struct TransitSkimmer<'a> {
    feeds: &'a [FeedInput<'a>],
    opts: SkimOptions,
    pub service_day: ServiceDayChoice,
    pub timetable: Timetable,
    pub fares: FareSystem,
    clock: RegionClock,
    clocks: Vec<FeedClock>,
    notices: Vec<TransitNotice>,
}

fn minutes(s: f64) -> f64 {
    s / 60.0
}

/// "3 hours earlier", "1 hour later", "30 minutes later".
fn shift_words(s: i32) -> String {
    let dir = if s < 0 { "earlier" } else { "later" };
    let a = s.unsigned_abs();
    if a.is_multiple_of(3_600) {
        let h = a / 3_600;
        format!("{h} hour{} {dir}", if h == 1 { "" } else { "s" })
    } else {
        format!("{} minutes {dir}", a / 60)
    }
}

impl<'a> TransitSkimmer<'a> {
    /// `zones` set the area of stops kept (their bounding box plus
    /// `stop_buffer_m`).
    pub fn new(
        feeds: &'a [FeedInput<'a>],
        zones: &[Zone],
        opts: SkimOptions,
    ) -> Result<Self, TransitError> {
        if zones.is_empty() {
            return Err(TransitError::NoZones);
        }
        if feeds.is_empty() {
            return Err(TransitError::NoFeeds);
        }
        if opts.periods.is_empty() || opts.periods.iter().any(|p| p.end <= p.start) {
            return Err(TransitError::BadOption(
                "every period must end after it starts".into(),
            ));
        }
        if !(opts.fare_conversion.to_2000_dollars.is_finite()
            && opts.fare_conversion.to_2000_dollars > 0.0)
        {
            return Err(TransitError::BadOption(
                "the fare conversion factor must be a positive number".into(),
            ));
        }
        if opts.departure_step <= 0
            || opts.raptor.max_rides == 0
            || opts.raptor.max_rides > crate::raptor::MAX_RIDES_LIMIT
        {
            return Err(TransitError::BadOption(format!(
                "the departure step must be positive and the most rides between 1 and {}",
                crate::raptor::MAX_RIDES_LIMIT
            )));
        }
        if !(opts.min_served_share > 0.0 && opts.min_served_share <= 1.0) {
            return Err(TransitError::BadOption(
                "the share of departure minutes a pair must have a path in must be above 0 and \
                 at most 1"
                    .into(),
            ));
        }
        let Some(chosen) = choose_service_day_from(feeds, opts.reference_date) else {
            return Err(no_service_day(feeds, opts.reference_date));
        };
        let mut service_day = match opts.service_date {
            None => chosen,
            Some(d) => {
                let mut c = chosen;
                c.reason = format!(
                    "{} {} was set by the user (the rule would choose {})",
                    tm_data::gtfs::WEEKDAYS[d.weekday()],
                    d.iso(),
                    c.date.iso()
                );
                c.date = d;
                c.weekday = tm_data::gtfs::WEEKDAYS[d.weekday()].to_string();
                let cals: Vec<_> = feeds
                    .iter()
                    .map(|f| crate::service_day::ServiceCalendar::new(f.feed))
                    .collect();
                c.trips_by_feed = feeds
                    .iter()
                    .zip(&cals)
                    .map(|(f, cal)| {
                        (
                            f.id.to_string(),
                            crate::service_day::trips_on(f.feed, cal, d),
                        )
                    })
                    .collect();
                c.feeds_without_service = c
                    .trips_by_feed
                    .iter()
                    .filter(|x| x.1 == 0)
                    .map(|x| x.0.clone())
                    .collect();
                c.feeds_not_in_window = c
                    .feeds_without_service
                    .iter()
                    .map(|id| (id.clone(), format!("it has no trips on {}", d.iso())))
                    .collect();
                c.in_window = true;
                c.expired_basis = None;
                c
            }
        };
        // Feeds that ended before the service day: which stand in with a
        // day of their own, and which are left out.
        settle_expired(feeds, &mut service_day);
        let feed_dates = service_day.feed_dates();

        // The area of stops kept: the zones' bounding box and a buffer.
        let m_per_deg = crate::walk::EARTH_RADIUS_M * std::f64::consts::PI / 180.0;
        let (mut lo_lon, mut lo_lat, mut hi_lon, mut hi_lat) =
            (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for z in zones {
            lo_lon = lo_lon.min(z.lon);
            hi_lon = hi_lon.max(z.lon);
            lo_lat = lo_lat.min(z.lat);
            hi_lat = hi_lat.max(z.lat);
        }
        let dlat = opts.stop_buffer_m / m_per_deg;
        let max_lat = (lo_lat.abs().max(hi_lat.abs()) + dlat).min(89.0);
        let dlon = dlat / libm::cos(max_lat.to_radians());
        let stop_area = [lo_lon - dlon, lo_lat - dlat, hi_lon + dlon, hi_lat + dlat];

        // The region's clock and each feed's shift to it.
        let feed_zone = |f: &FeedInput<'_>| -> String {
            f.feed
                .agencies
                .iter()
                .map(|a| a.timezone.trim())
                .find(|z| !z.is_empty())
                .unwrap_or("")
                .to_string()
        };
        let zones_of: Vec<String> = feeds.iter().map(feed_zone).collect();
        let clock = match &opts.region_timezone {
            Some(z) => RegionClock {
                zone: z.trim().to_string(),
                rule: "the zone given for the region".to_string(),
                certain: true,
                tally: Vec::new(),
            },
            None => {
                // Trips each feed brings to the skims: on the service day,
                // or on its own day for an expired feed that stands in.
                let trips: Vec<usize> = service_day
                    .trips_by_feed
                    .iter()
                    .map(|(id, n)| {
                        service_day
                            .expired
                            .iter()
                            .find_map(|x| match &x.outcome {
                                ExpiredOutcome::Used { trips, .. } if &x.id == id => Some(*trips),
                                _ => None,
                            })
                            .unwrap_or(*n)
                    })
                    .collect();
                region_clock(
                    feeds,
                    zones,
                    opts.walk.max_access_m / opts.walk.circuity,
                    stop_area,
                    opts.stop_buffer_m / 1_000.0,
                    &trips,
                )
            }
        };
        let region_zone = clock.zone.clone();
        let clocks: Vec<FeedClock> = zones_of
            .iter()
            .map(|z| {
                if z.is_empty() || region_zone.is_empty() || z.eq_ignore_ascii_case(&region_zone) {
                    return FeedClock {
                        zone: z.clone(),
                        shift: 0,
                        known: true,
                    };
                }
                match shift_to_region_s(z, &region_zone, service_day.date) {
                    Some(shift) => FeedClock {
                        zone: z.clone(),
                        shift,
                        known: true,
                    },
                    None => FeedClock {
                        zone: z.clone(),
                        shift: 0,
                        known: false,
                    },
                }
            })
            .collect();

        let window_start = opts.periods.iter().map(|p| p.start).min().expect("periods");
        let window_end = opts.periods.iter().map(|p| p.end).max().expect("periods");
        let timetable = Timetable::build(
            feeds,
            service_day.date,
            &TimetableOptions {
                window_start,
                window_end,
                horizon: opts.raptor.max_trip,
                route_overrides: opts.route_overrides.clone(),
                stop_bbox: Some(stop_area),
                feed_shift_s: clocks.iter().map(|c| c.shift).collect(),
                feed_dates,
                seated_layover_s: opts.seated_layover_s,
            },
        );
        let fares = FareSystem::build(feeds, &timetable, &opts.fallback_fares);
        let mut s = TransitSkimmer {
            feeds,
            opts,
            service_day,
            timetable,
            fares,
            clock,
            clocks,
            notices: Vec::new(),
        };
        s.notices = s.base_notices();
        Ok(s)
    }

    pub fn options(&self) -> &SkimOptions {
        &self.opts
    }

    /// The region's time zone, as given or as taken from the stops near
    /// the zones.
    pub fn region_timezone(&self) -> &str {
        &self.clock.zone
    }

    /// The region's clock and the rule that chose it.
    pub fn region_clock(&self) -> &RegionClock {
        &self.clock
    }

    /// Stop points (longitude, latitude) in timetable order.
    pub fn stop_points(&self) -> Vec<(f64, f64)> {
        self.timetable
            .stops
            .iter()
            .map(|s| (s.lon, s.lat))
            .collect()
    }

    /// The straight-line walking table for these zones.
    pub fn straight_line_walk(&self, zones: &[Zone]) -> WalkLinks {
        WalkLinks::straight_line(zones, &self.stop_points(), &self.opts.walk)
    }

    fn base_notices(&self) -> Vec<TransitNotice> {
        let o = &self.opts;
        let tt = &self.timetable;
        let mut v = Vec::new();
        let sd = &self.service_day;
        v.push(TransitNotice::info(
            "service-day",
            format!(
                "Transit skims use the schedule of {}. Rule: {}.",
                sd.reason, sd.rule
            ),
        ));
        if !sd.in_window && o.service_date.is_none() {
            let reference = sd.reference_date.map(|d| d.iso()).unwrap_or_default();
            let days = sd
                .reference_date
                .map(|r| sd.date.days() - r.days())
                .unwrap_or(0);
            let text = match &sd.expired_basis {
                Some((id, ended)) => format!(
                    "No feed has a schedule for {reference} or later: every feed's service has \
                     ended. The schedule used is from {}, {} days before that date, in the last \
                     weeks of feed {id}, whose last day of service is {}. The skims may describe \
                     service that has changed. Check with the agency for its current schedule.",
                    sd.date.iso(),
                    days.abs(),
                    ended.iso()
                ),
                None => format!(
                    "No feed runs in the {WINDOW_DAYS} days from {reference}. The schedule used \
                     is from {}, {} days {} that date, so the skims may describe service that \
                     has changed.",
                    sd.date.iso(),
                    days.abs(),
                    if days < 0 { "before" } else { "after" }
                ),
            };
            v.push(TransitNotice::warning("service-day", text));
        }
        // Feeds whose service ended before the service day.
        for x in &sd.expired {
            let who = agency_words(&x.agencies, &x.id);
            let ended = x.ended.iso();
            let reference = sd.reference_date.map(|d| d.iso()).unwrap_or_default();
            v.push(match &x.outcome {
                ExpiredOutcome::Used {
                    date,
                    weekday,
                    trips,
                } => TransitNotice::warning(
                    "expired-feed",
                    format!(
                        "Feed {} ({who}) has no schedule for the service day: its last day of \
                         service is {ended}. No feed that runs carries its agency or half of its \
                         stops, so its schedule of {weekday} {} ({trips} scheduled trips) is used \
                         as if it ran on the service day. Its routes, times, and fares may be out \
                         of date. Check with the agency for its current schedule. Rule for the \
                         day: {EXPIRED_DAY_RULE}.",
                        x.id,
                        date.iso()
                    ),
                ),
                ExpiredOutcome::TooOld => TransitNotice::warning(
                    "expired-feed",
                    format!(
                        "Feed {} ({who}) is left out: its last day of service is {ended}, more \
                         than {EXPIRED_FEED_MONTHS} months before {reference}, and no feed that \
                         runs carries its agency or half of its stops. {who} is not modeled. If \
                         it still runs, its service is missing from the skims.",
                        x.id
                    ),
                ),
                ExpiredOutcome::NoWeekdayService => TransitNotice::warning(
                    "expired-feed",
                    format!(
                        "Feed {} ({who}) is left out: its last day of service is {ended}, and it \
                         has no Tuesday, Wednesday, or Thursday trips in its last \
                         {WINDOW_DAYS} days of service. {who} is not modeled.",
                        x.id
                    ),
                ),
                ExpiredOutcome::Replaced { why } => TransitNotice::info(
                    "expired-feed",
                    format!(
                        "Feed {} ({who}) is left out: its last day of service is {ended}, and \
                         {why}.",
                        x.id
                    ),
                ),
            });
        }
        // Feeds with no trips on the service day for another reason.
        let idle: Vec<&String> = sd
            .feeds_without_service
            .iter()
            .filter(|id| !sd.expired.iter().any(|x| &x.id == *id))
            .collect();
        if !idle.is_empty() {
            let list: Vec<String> = idle
                .iter()
                .map(
                    |id| match sd.feeds_not_in_window.iter().find(|x| &x.0 == *id) {
                        Some((_, why)) => format!("{id} ({why})"),
                        None => id.to_string(),
                    },
                )
                .collect();
            v.push(TransitNotice::warning(
                "service-day",
                format!(
                    "{} feed(s) have no trips on {}, so their service is not in the skims: {}.",
                    idle.len(),
                    sd.date.iso(),
                    list.join("; ")
                ),
            ));
        }

        // Clocks.
        let clock = &self.clock;
        if !clock.zone.is_empty() {
            v.push(
                TransitNotice::info(
                    "time-zone",
                    format!(
                        "Skim periods and schedules are on the clock of {}. Rule: {}. GTFS times \
                         are on each feed's own clock (agency_timezone), so a feed published in \
                         another zone is moved to this one.",
                        clock.zone, clock.rule
                    ),
                )
                .with_source(sources::GTFS_REFERENCE),
            );
            if !clock.certain {
                v.push(TransitNotice::warning(
                    "time-zone",
                    format!(
                        "The region's clock, {}, is a guess: no stop near the zones states its \
                         time zone and no feed is local, so the clock is the one a feed publishes \
                         on. A national feed publishes on the clock of its head office, which \
                         can be hours from the region's, and then every schedule falls in the \
                         wrong period. [VERIFY: the region keeps {} time]",
                        clock.zone, clock.zone
                    ),
                ));
            }
            // Stops counted under another clock (a different name for the
            // same clock does not count).
            let others: Vec<String> = clock
                .tally
                .iter()
                .filter(|(z, _)| canonical_zone(z) != canonical_zone(&clock.zone))
                .map(|(z, n)| format!("{n} on {z}"))
                .collect();
            if clock.certain && !others.is_empty() {
                v.push(TransitNotice::warning(
                    "time-zone",
                    format!(
                        "Stops near the zones are on more than one clock: {} on {}, {}. The \
                         skims use {} for the whole region, so the periods are off by the \
                         difference wherever another clock is kept.",
                        clock.tally[0].1,
                        clock.zone,
                        others.join(", "),
                        clock.zone
                    ),
                ));
            }
        }
        for (f, c) in self.feeds.iter().zip(&self.clocks) {
            if !c.known {
                v.push(TransitNotice::warning(
                    "time-zone",
                    format!(
                        "Feed {} names the time zone {:?}, which this program does not know. Its \
                         times are used as published. [VERIFY: that feed {}'s clock matches {}]",
                        f.id, c.zone, f.id, clock.zone
                    ),
                ));
            } else if c.shift != 0 {
                v.push(TransitNotice::warning(
                    "time-zone",
                    format!(
                        "Feed {} publishes its times in {}. They were moved {} to the region's \
                         clock.",
                        f.id,
                        c.zone,
                        shift_words(c.shift)
                    ),
                ));
            }
        }

        let pl: Vec<String> = o
            .periods
            .iter()
            .map(|p| {
                format!(
                    "{} {} to {}",
                    p.label,
                    &format_gtfs_time(p.start as u32)[..5],
                    &format_gtfs_time(p.end as u32)[..5]
                )
            })
            .collect();
        let hours_note = if o.periods == mtc_tm1_periods() {
            " TM1's early period runs 03:00 to 06:00 and its evening period 19:00 to 03:00, but \
             the demand model schedules trips only in hours 5 through 23, so the early skim \
             averages 05:00 to 06:00 and the evening skim 19:00 to 24:00, the minutes a modeled \
             trip can leave."
        } else {
            ""
        };
        v.push(
            TransitNotice::info(
                "periods",
                format!(
                    "Each period's skim summarizes a departure every {} seconds within it: {}.{} \
                     Trips that run past midnight can still be ridden.",
                    o.departure_step,
                    pl.join("; "),
                    hours_note
                ),
            )
            .with_source(format!(
                "{}; {}",
                sources::PACK_TOUR_HOURS,
                sources::TM1_TRANSIT_SKIMS
            )),
        );
        v.push(
            TransitNotice::info(
                "initial-wait",
                "Initial wait (IWAIT) is the mean, over the period's departure minutes, of the \
                 time between reaching the first stop and boarding. A rider who leaves when no \
                 vehicle is due waits for the next one that day, and that wait counts in full; \
                 it is not capped. For a bus every 60 minutes the mean is about 30 minutes, half \
                 the headway, and for a bus every two hours about 60. The donor's bus skims use \
                 the same half-headway rule with no cap. TM1 caps initial wait at 25 minutes for \
                 Caltrain and for ferries only; no cap is applied here, so infrequent rail and \
                 ferry service shows a longer wait than TM1's skims would. The specs weigh wait \
                 beyond 10 minutes (waitThresh) at half the rate of the first 10. A rider who \
                 times arrival to the schedule waits less than this skim shows. Transfer wait \
                 (XWAIT) is the scheduled wait, so a timed transfer counts as short.",
            )
            .with_source(format!(
                "{}; {}; {}",
                sources::BENTLEY_TRNBUILD,
                sources::TM1_COMBINED_HEADWAYS,
                sources::PACK_TOUR_MODE_CHOICE
            )),
        );
        v.push(TransitNotice::info(
            "sparse-service",
            format!(
                "A departure minute has a path when a rider who leaves then, or who waits for a \
                 later vehicle that day, reaches the destination within {} minutes of the minute \
                 they would leave to catch that vehicle. A class is written for a zone pair in a \
                 period only when at least {:.0}% of the period's departure minutes have a path. \
                 Below that the class is unavailable for the pair in that period, because most \
                 riders leaving in the period could not use it. The share for every pair is in \
                 the SERVED tables. The {:.0}% is this program's choice.",
                o.raptor.max_trip / 60,
                100.0 * o.min_served_share,
                100.0 * o.min_served_share
            ),
        ));
        v.push(
            TransitNotice::info(
                "path-choice",
                format!(
                    "For each departure minute the router finds the earliest arrival with at most \
                     1 to {} rides (RAPTOR, as in Conveyal R5) and keeps the one with the least \
                     travel time plus {} minutes per transfer. Among paths that arrive together \
                     it keeps the shortest walk from the zone, then the most time on board. A \
                     vehicle must leave at least {} seconds after the rider reaches the stop. \
                     TM1's own path builder charges 20, 45, 50, and 60 perceived minutes for the \
                     second through fifth boarding, so these paths transfer more readily than \
                     TM1's.",
                    o.raptor.max_rides,
                    o.transfer_penalty / 60,
                    o.raptor.min_board_wait,
                ),
            )
            .with_source(format!(
                "transfer weight: xfers_wlk_multiplier in {}; boarding wait, trip length, and \
                 departure step: {}; TM1 boarding penalties (factor boardpen = 0, 20, 45, 50, \
                 60): {}",
                sources::PACK_TOUR_MODE_CHOICE,
                sources::R5_RAPTOR,
                sources::TM1_TRANSIT_SKIMS
            )),
        );
        // Classes.
        // Routes with at least one trip in the timetable.
        let mut running: Vec<u32> = tt
            .patterns
            .iter()
            .flat_map(|p| p.route_at.iter().copied())
            .collect();
        running.sort_unstable();
        running.dedup();
        let mut by_class: BTreeMap<PathClass, usize> = BTreeMap::new();
        for &r in &running {
            *by_class.entry(tt.routes[r as usize].class).or_default() += 1;
        }
        let counts: Vec<String> = PathClass::ALL
            .iter()
            .map(|c| format!("{} {}", by_class.get(c).copied().unwrap_or(0), c.label()))
            .collect();
        v.push(
            TransitNotice::info(
                "classes",
                format!(
                    "Routes running near the zones on the service day, sorted into MTC's five \
                     path classes by GTFS route type: {}. A path of one class may ride its own \
                     class and those below it (commuter rail, heavy rail, express bus, light \
                     rail and ferry, local bus). For a class above local bus, a departure minute \
                     counts toward the class when a path that rides the class's own mode is no \
                     worse than the best lower-class path by TM1's path weights (walk and wait \
                     2.0, in-vehicle time on other modes {OTHER_MODE_IVT_WEIGHT}). Where at \
                     least {:.0}% of a period's minutes count, the skim describes those paths. \
                     Otherwise the skim holds the best lower-class path with KEYIVT 0, as TM1's \
                     skims do. The donor's tour mode choice then allows the class when the other \
                     direction of the tour rides it (KEYIVT summed over both directions above \
                     0), and trip mode choice does not allow it for that trip (KEYIVT above 0 \
                     for the trip). TM1 weights other modes 1.1 to 1.5 depending on the pair of \
                     modes; {OTHER_MODE_IVT_WEIGHT} is used for all.",
                    counts.join(", "),
                    100.0 * o.min_served_share
                ),
            )
            .with_source(format!(
                "{}; {}",
                sources::TM1_TRANSIT_SKIMS,
                sources::PACK_AVAILABILITY
            )),
        );
        let present = tt.classes_present();
        let missing: Vec<&str> = PathClass::ALL
            .iter()
            .filter(|c| !present.contains(c))
            .map(|c| c.label())
            .collect();
        if !missing.is_empty() {
            v.push(TransitNotice::info(
                "classes",
                format!(
                    "No {} runs on the service day, so those classes are unavailable everywhere.",
                    missing.join(", no ")
                ),
            ));
        }
        let express: Vec<String> = running
            .iter()
            .map(|&r| &tt.routes[r as usize])
            .filter(|r| r.class == PathClass::Loc)
            .filter(|r| {
                let rr = &self.feeds[r.feed as usize].feed.routes[r.gtfs_route as usize];
                looks_like_express(&rr.short_name, &rr.long_name)
            })
            .map(|r| r.label.clone())
            .collect();
        if !express.is_empty() {
            v.push(TransitNotice::warning(
                "classes",
                format!(
                    "{} bus route(s) are named like express or commuter service but are coded as \
                     ordinary bus (GTFS route type 3), so they are skimmed as local bus: {}. A \
                     route can be reassigned to express bus with a route class override.",
                    express.len(),
                    express.join("; ")
                ),
            ));
        }
        let by_default: Vec<String> = running
            .iter()
            .map(|&r| &tt.routes[r as usize])
            .filter(|r| {
                classify_route_type(r.route_type)
                    .reason
                    .starts_with("this route type")
            })
            .map(|r| format!("{} (type {})", r.label, r.route_type))
            .collect();
        if !by_default.is_empty() {
            v.push(TransitNotice::warning(
                "classes",
                format!(
                    "{} route(s) have a route type that is a taxi or miscellaneous service or is \
                     not in the GTFS tables. They are skimmed as local bus: {}. A route class \
                     override can reassign a route or leave it out.",
                    by_default.len(),
                    by_default.join("; ")
                ),
            ));
        }
        if !tt.stats.excluded_route_types.is_empty() {
            let x: Vec<String> = tt
                .stats
                .excluded_route_types
                .iter()
                .map(|(t, l, n)| format!("{n} route(s) of type {t} ({l})"))
                .collect();
            v.push(TransitNotice::info(
                "classes",
                format!("Left out of the skims: {}.", x.join(", ")),
            ));
        }
        // Timetable.
        let st = &tt.stats;
        v.push(TransitNotice::info(
            "timetable",
            format!(
                "The timetable holds {} stops, {} routes, {} trip patterns, and {} trip runs \
                 ({} generated from frequencies.txt, {} from other service days, reading back \
                 {} day(s) for trips that run past midnight). {} stop times between timepoints \
                 were filled in by distance along the route. Stops more than {:.0} km outside \
                 the zones' bounding box are left out.",
                tt.stops.len(),
                tt.routes.len(),
                tt.patterns.len(),
                st.instances,
                st.frequency_instances,
                st.adjacent_day_instances,
                st.days_back,
                st.interpolated_stop_times,
                o.stop_buffer_m / 1000.0
            ),
        ));
        let outside = "fewer than two of its stops are in the area kept";
        if let Some((_, n)) = st.skipped.iter().find(|(r, _)| r == outside) {
            v.push(TransitNotice::info(
                "timetable",
                format!(
                    "{n} trip(s) run entirely or almost entirely outside the area kept and are \
                     not used."
                ),
            ));
        }
        let bad: Vec<String> = st
            .skipped
            .iter()
            .filter(|(r, _)| r != outside)
            .map(|(r, n)| format!("{n} ({r})"))
            .collect();
        if !bad.is_empty() {
            v.push(TransitNotice::warning(
                "timetable",
                format!(
                    "Trips not used because their stop times cannot be read as a schedule: {}.",
                    bad.join(", ")
                ),
            ));
        }
        let inexact: usize = self
            .feeds
            .iter()
            .map(|f| f.feed.frequencies.iter().filter(|x| !x.exact_times).count())
            .sum();
        if inexact > 0 {
            v.push(TransitNotice::info(
                "timetable",
                format!(
                    "{inexact} frequencies.txt row(s) give a headway without exact times; their \
                     trips are placed at the start time and every headway after it."
                ),
            ));
        }
        let flex: u64 = self.feeds.iter().map(|f| f.feed.flex_stop_time_rows).sum();
        if flex > 0 {
            v.push(TransitNotice::info(
                "timetable",
                format!(
                    "{flex} demand-responsive (GTFS-Flex) stop time row(s) are not in the skims. \
                     Dial-a-ride and other service without fixed stops is not modeled."
                ),
            ));
        }
        // Blocks.
        let any_block = self
            .feeds
            .iter()
            .any(|f| f.feed.trips.iter().any(|t| t.block_id.is_some()));
        match o.seated_layover_s {
            Some(limit) if any_block => v.push(
                TransitNotice::info(
                    "blocks",
                    format!(
                        "{} trip run(s) continue as the next trip of the same vehicle (block_id) \
                         from the stop where they end, within {} minutes. A rider stays seated \
                         there: one boarding, one fare by the route boarded, and the layover \
                         counts as time on board. [VERIFY: operators differ on whether riders \
                         may stay aboard through a layover; {} minutes is this program's \
                         assumption]",
                        st.seated_continuations,
                        limit / 60,
                        limit / 60
                    ),
                )
                .with_source(sources::GTFS_REFERENCE),
            ),
            _ => v.push(TransitNotice::info(
                "blocks",
                format!(
                    "No vehicle blocks are read ({}), so a rider cannot stay on a vehicle that \
                     continues as another trip. Such a connection needs the {}-second boarding \
                     wait, and a continuation that leaves at once is missed.",
                    if any_block {
                        "the option is off"
                    } else {
                        "no feed gives block_id"
                    },
                    o.raptor.min_board_wait
                ),
            )),
        }
        // The same service in two feeds.
        for (kept, dropped, n) in &st.duplicate_runs {
            v.push(TransitNotice::warning(
                "duplicate-feeds",
                format!(
                    "Feed {dropped} repeats {n} trip run(s) of feed {kept} (same end stops, \
                     times, and number of stops). They are used once, from {kept}, with its \
                     fares."
                ),
            ));
        }
        let names = |f: &FeedInput<'_>| -> Vec<String> {
            let mut v: Vec<String> = f
                .feed
                .agencies
                .iter()
                .map(|a| a.name.trim().to_ascii_lowercase())
                .filter(|n| !n.is_empty())
                .collect();
            v.sort();
            v.dedup();
            v
        };
        for (i, a) in self.feeds.iter().enumerate() {
            for b in &self.feeds[i + 1..] {
                let (na, nb) = (names(a), names(b));
                if let Some(shared) = na.iter().find(|n| nb.contains(n)) {
                    let name = a
                        .feed
                        .agencies
                        .iter()
                        .map(|x| x.name.trim())
                        .find(|x| x.to_ascii_lowercase() == *shared)
                        .unwrap_or(shared);
                    v.push(TransitNotice::warning(
                        "duplicate-feeds",
                        format!(
                            "Feeds {} and {} both carry the agency {:?}. Runs with the same end \
                             stops and times are used once. If the feeds are two versions of one \
                             schedule, their other runs are all in the skims and that service is \
                             counted twice; leave one feed out if so.",
                            a.id, b.id, name
                        ),
                    ));
                }
            }
        }
        v.push(TransitNotice::info(
            "timetable",
            "GTFS transfers.txt and pathways.txt are not read: transfers are walks between stops \
             (or waits at the same stop), with the minimum boarding wait.",
        ));
        // Fares.
        let conv = &o.fare_conversion;
        v.push(
            TransitNotice::info(
                "fares",
                format!(
                    "Fares come from each feed's fare_attributes.txt and fare_rules.txt (GTFS \
                     Fares v1): the cheapest fare that applies to each ride, with free transfers \
                     as the fare allows. Each ride is priced on its own; a fare set by the first \
                     origin and last destination of a trip with a transfer is not modeled. They \
                     are converted to year-2000 cents, the model's unit, at {:.4} year-2000 \
                     dollars per dollar.",
                    conv.to_2000_dollars
                ),
            )
            .with_source(conv.source.clone()),
        );
        for (fi, f) in self.feeds.iter().enumerate() {
            let fi = fi as u16;
            if self.fares.feed_has_fares(fi) {
                continue;
            }
            let msg = if self.fares.feed_has_fallback(fi) {
                let usd = o
                    .fallback_fares
                    .iter()
                    .find(|x| x.0 == f.id)
                    .map(|x| x.1)
                    .unwrap_or(0.0);
                format!(
                    "Feed {} has no fares in US dollars; the fare given for it, ${usd:.2} per \
                     boarding, is used.",
                    f.id
                )
            } else {
                format!(
                    "Feed {} has no fares in US dollars and no fare was given for it, so its \
                     rides cost nothing in the skims (FAR understates the cost).",
                    f.id
                )
            };
            v.push(TransitNotice::warning("fares", msg));
        }
        for (id, m) in &self.fares.findings {
            v.push(TransitNotice::warning("fares", format!("Feed {id}: {m}.")));
        }
        v.push(TransitNotice::info(
            "drive-access",
            "Drive access to transit is not modeled yet: every DRV_*_WLK_* and WLK_*_DRV_* skim, \
             including DTIM and DDIST, is 0, which the mode choice specs read as unavailable.",
        ));
        v.push(TransitNotice::info(
            "units",
            "Skim times are hundredths of a minute and fares are year-2000 cents, as in MTC \
             Travel Model One; BOARDS is a count. A zone to itself has no transit path (all 0), \
             as in the example skims.",
        ));
        v
    }

    /// Skims for `zones` with walking table `walk` (built for this
    /// skimmer's stops). The drive access skims stay 0; see
    /// [`TransitSkimmer::skim_with`].
    pub fn skim(&self, zones: &[Zone], walk: &WalkLinks) -> TransitSkims {
        self.skim_with(zones, walk, None)
    }

    /// Skims for `zones` with walking table `walk` and, when `drive` is
    /// given, the drive access skims (`DRV_*_WLK_*` and `WLK_*_DRV_*`) from
    /// its lots ([`TransitSkimmer::drive_access`]). The walk access skims do
    /// not depend on `drive`.
    pub fn skim_with(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
    ) -> TransitSkims {
        let sets = self.sweep_all(zones, walk, drive, None).0;
        self.assemble(zones, walk, sets, drive, false)
    }

    /// The regional demand model already knows every valid skim name.
    /// It supplies zero for a missing matrix and uses the path summaries,
    /// so it does not need a dense buffer for each inactive mode or a copy
    /// of the departure shares for every origin and destination.
    pub fn skim_for_demand(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
    ) -> TransitSkims {
        let sets = self.sweep_all(zones, walk, drive, None).0;
        self.assemble(zones, walk, sets, drive, true)
    }

    /// Build skims and reusable drive-minute weights in the same sweep.
    /// [`crate::DriveLegPlan::load`] then loads any demand table without another
    /// search. Keep the plan only while all routing inputs stay fixed; rebuild
    /// it alongside skims when feedback changes road-derived drive links.
    /// Unlike [`Self::skim_with`], this retains every selected drive minute.
    pub fn skim_with_drive_plan(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: &DriveAccess,
    ) -> (TransitSkims, crate::DriveLegPlan) {
        let mut wants = self.drive_plan_wants(zones.len());
        // Walk origins must still run for every skim mode, including TRN.
        // False cell flags request the sweep without recording walk paths.
        for mode in self.skim_modes() {
            let origins = wants.map.entry((PathEnds::WalkWalk, mode)).or_default();
            for o in 0..zones.len() {
                origins.insert(o, vec![false; zones.len() * self.opts.periods.len()]);
            }
        }
        let (sets, recorded) = self.sweep_all(zones, walk, Some(drive), Some(&wants));
        let plan = self.drive_plan_from_sweep(zones, drive, &sets, &recorded);
        (self.assemble(zones, walk, sets, Some(drive), false), plan)
    }

    /// The drive access links for `zones` from the park-and-ride lots
    /// `lots` and the zone-to-zone road skim `road` (zone order as
    /// `zones`), with the rules in [`crate::drive`].
    pub fn drive_access(
        &self,
        zones: &[Zone],
        lots: &[ParkRideLot],
        road: RoadSkim<'_>,
        params: &DriveParams,
    ) -> DriveAccess {
        DriveAccess::build(&self.timetable, zones, &self.opts.walk, lots, road, params)
    }

    /// The modes skimmed: each class with service, then the generic path.
    fn skim_modes(&self) -> Vec<PathMode> {
        let tt = &self.timetable;
        let present = tt.classes_present();
        let mut modes: Vec<PathMode> = PathClass::ALL
            .iter()
            .filter(|c| present.contains(c))
            .map(|&c| PathMode::Class(c))
            .collect();
        if !tt.patterns.is_empty() {
            modes.push(PathMode::AnyTransit);
        }
        modes
    }

    fn threads_for(&self, n: usize) -> usize {
        if self.opts.threads == 0 {
            std::thread::available_parallelism().map_or(1, |x| x.get())
        } else {
            self.opts.threads
        }
        .clamp(1, n.max(1))
    }

    /// Every sweep of the skims: for each mode, walk access to the walk and
    /// drive ends, then drive access to the walk end. With `wants`, only
    /// the origins it names are swept, and the paths it names are recorded.
    pub(crate) fn sweep_all(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
        wants: Option<&Wants>,
    ) -> (Vec<SweepSet>, Vec<RecordedPaths>) {
        let n = zones.len();
        let tt = &self.timetable;
        let ns = tt.stops.len();
        let egress_by_stop = rows_by_stop(&walk.egress, ns);
        let drive_by_stop: Vec<Vec<Vec<u32>>> = drive
            .map(|d| d.egress_rows.iter().map(|r| rows_by_stop(r, ns)).collect())
            .unwrap_or_default();
        let near = nearest_stop_seconds(walk);
        let threads = self.threads_for(n);
        let walk_origins: Vec<usize> = (0..n).filter(|&o| !walk.access[o].is_empty()).collect();
        let mut sets: Vec<SweepSet> = Vec::new();
        let mut later: Vec<SweepSet> = Vec::new();
        let mut recs: Vec<RecordedPaths> = Vec::new();
        for mode in self.skim_modes() {
            let rule = PathRule::new(tt, mode);
            let in_mode = self.mode_periods(mode);
            let any = in_mode.iter().any(|x| *x);
            let ci = match mode {
                PathMode::Class(c) => Some(class_ix(c)),
                PathMode::AnyTransit => None,
            };
            // Walk access: the walk end, and the drive end when given.
            let mut ends = vec![EndSide {
                ends: PathEnds::WalkWalk,
                rows: &walk.egress,
                by_stop: &egress_by_stop,
                drive: None,
                nc: NC,
            }];
            if let (Some(d), Some(ci)) = (drive, ci) {
                ends.push(EndSide {
                    ends: PathEnds::WalkDrive,
                    rows: &d.egress_rows[ci],
                    by_stop: &drive_by_stop[ci],
                    drive: Some(&d.egress[ci]),
                    nc: NC_DRIVE,
                });
            }
            let access = AccessSide {
                rows: &walk.access,
                drive: None,
            };
            let want = wants.map(|w| w.for_sweep(mode, &ends));
            let mut res: Vec<Vec<Option<OriginSums>>> = vec![vec![None; n]; ends.len()];
            if any {
                let origins: Vec<usize> = walk_origins
                    .iter()
                    .copied()
                    .filter(|&o| want.as_ref().is_none_or(|w| w.origin_wanted(o)))
                    .collect();
                for (o, sums, r) in self.run_sweeps(
                    &rule,
                    &in_mode,
                    &walk.transfers,
                    &access,
                    &ends,
                    &origins,
                    &near,
                    threads,
                    want.as_ref(),
                ) {
                    for (ei, e) in ends.iter().enumerate() {
                        let mine: Vec<Rec> =
                            r.iter().filter(|x| x.end as usize == ei).copied().collect();
                        if !mine.is_empty() {
                            recs.push(RecordedPaths {
                                ends: e.ends,
                                mode,
                                origin: o,
                                recs: mine,
                            });
                        }
                    }
                    for (ei, s) in sums.into_iter().enumerate() {
                        res[ei][o] = Some(s);
                    }
                }
            }
            let mut res = res.into_iter();
            sets.push(SweepSet {
                mode,
                ends: PathEnds::WalkWalk,
                nc: NC,
                results: res.next().expect("walk end"),
            });
            if let Some(r) = res.next() {
                later.push(SweepSet {
                    mode,
                    ends: PathEnds::WalkDrive,
                    nc: NC_DRIVE,
                    results: r,
                });
            }
            // Drive access to the walk end.
            if let (Some(d), Some(ci)) = (drive, ci) {
                let ends = [EndSide {
                    ends: PathEnds::DriveWalk,
                    rows: &walk.egress,
                    by_stop: &egress_by_stop,
                    drive: None,
                    nc: NC_DRIVE,
                }];
                let access = AccessSide {
                    rows: &d.access_rows[ci],
                    drive: Some(&d.access[ci]),
                };
                let want = wants.map(|w| w.for_sweep(mode, &ends));
                let mut res: Vec<Option<OriginSums>> = vec![None; n];
                if any {
                    let origins: Vec<usize> = (0..n)
                        .filter(|&o| !d.access_rows[ci][o].is_empty())
                        .filter(|&o| want.as_ref().is_none_or(|w| w.origin_wanted(o)))
                        .collect();
                    for (o, sums, r) in self.run_sweeps(
                        &rule,
                        &in_mode,
                        &walk.transfers,
                        &access,
                        &ends,
                        &origins,
                        &near,
                        threads,
                        want.as_ref(),
                    ) {
                        res[o] = sums.into_iter().next();
                        if !r.is_empty() {
                            recs.push(RecordedPaths {
                                ends: PathEnds::DriveWalk,
                                mode,
                                origin: o,
                                recs: r,
                            });
                        }
                    }
                }
                later.push(SweepSet {
                    mode,
                    ends: PathEnds::DriveWalk,
                    nc: NC_DRIVE,
                    results: res,
                });
            }
        }
        // The drive sets after the walk sets: drive access, then drive
        // egress, each in class order.
        later.sort_by_key(|s| (s.ends, s.mode));
        sets.extend(later);
        recs.sort_by_key(|r| (r.ends, r.mode, r.origin));
        (sets, recs)
    }

    /// Runs one mode's sweeps for `origins` on `threads` workers. The
    /// result is in origin order and does not depend on the thread count.
    #[allow(clippy::too_many_arguments)]
    fn run_sweeps(
        &self,
        rule: &PathRule,
        in_mode: &[bool],
        transfers: &[Vec<WalkLink>],
        access: &AccessSide<'_>,
        ends: &[EndSide<'_>],
        origins: &[usize],
        near: &[u32],
        threads: usize,
        want: Option<&SweepWants<'_>>,
    ) -> Vec<SweepOut> {
        let tt = &self.timetable;
        let threads = threads.clamp(1, origins.len().max(1));
        let chunks: Vec<Vec<SweepOut>> = std::thread::scope(|sc| {
            let handles: Vec<_> = (0..threads)
                .map(|w| {
                    sc.spawn(move || {
                        let mut eng =
                            Engine::new(tt, transfers, &self.fares, rule, self.opts.raptor);
                        let mut out = Vec::new();
                        for (i, &o) in origins.iter().enumerate() {
                            if i % threads != w {
                                continue;
                            }
                            eng.reset();
                            let mut recs = Vec::new();
                            let wo = want.map(|x| x.for_origin(o));
                            let sums = self.sweep(
                                &mut eng,
                                o,
                                access,
                                ends,
                                in_mode,
                                near,
                                wo.as_deref(),
                                &mut recs,
                            );
                            out.push((o, sums, recs));
                        }
                        out
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("worker"))
                .collect()
        });
        let mut all: Vec<SweepOut> = chunks.into_iter().flatten().collect();
        all.sort_by_key(|x| x.0);
        all
    }

    /// Whether a mode is skimmed in each period: every period for a class,
    /// the accessibility periods for the generic path.
    fn mode_periods(&self, mode: PathMode) -> Vec<bool> {
        self.opts
            .periods
            .iter()
            .map(|p| match mode {
                PathMode::AnyTransit => self.opts.accessibility_periods.contains(&p.label),
                PathMode::Class(_) => true,
            })
            .collect()
    }

    /// (departure minute, period index) for every period, latest first.
    /// Every mode sweeps all of them, so a rider in one period can wait for
    /// a vehicle in a later one.
    fn departure_minutes(&self) -> Vec<(i32, usize)> {
        let mut minutes: Vec<(i32, usize)> = Vec::new();
        for (pi, p) in self.opts.periods.iter().enumerate() {
            let mut t = p.start;
            while t < p.end {
                minutes.push((t, pi));
                t += self.opts.departure_step;
            }
        }
        minutes.sort_by(|a, b| b.cmp(a));
        minutes
    }

    /// One origin, one mode: range RAPTOR from the last departure minute to
    /// the first, adding each minute's chosen path to its period's sums, for
    /// each end in `ends`.
    ///
    /// The path for a minute is the best of the paths a rider can make by
    /// leaving then (arriving within the longest trip of that minute) and
    /// the path chosen for the minute after: a rider with nothing to catch
    /// waits for the next vehicle, and the wait is initial wait. A minute
    /// has no path only when no later minute that day has one.
    ///
    /// `want[end]`, when given, flags `destination * periods + period`
    /// whose chosen paths are pushed to `recs`.
    #[allow(clippy::too_many_arguments)]
    fn sweep(
        &self,
        eng: &mut Engine<'_>,
        o: usize,
        access: &AccessSide<'_>,
        ends: &[EndSide<'_>],
        in_mode: &[bool],
        near: &[u32],
        want: Option<&[Option<&Vec<bool>>]>,
        recs: &mut Vec<Rec>,
    ) -> Vec<OriginSums> {
        let n = access.rows.len();
        let np = self.opts.periods.len();
        let nf = eng.rule().flags();
        let lim = (
            self.opts.raptor.max_rides,
            self.opts.raptor.max_trip as i64,
            self.opts.transfer_penalty as i64,
        );
        let pen = lim.2;
        // Chosen path per end, copy, and destination: [end][copy][destination].
        let mut caches: Vec<Vec<Option<Choice>>> =
            ends.iter().map(|_| vec![None; nf * n]).collect();
        let mut dirty: Vec<Vec<bool>> = ends.iter().map(|_| vec![true; n]).collect();
        let mut sums: Vec<OriginSums> = ends
            .iter()
            .map(|e| vec![0.0f64; nf * np * n * e.nc])
            .collect();
        let mut sources: Vec<Source> = Vec::with_capacity(access.rows[o].len());
        for &(t, pi) in &self.departure_minutes() {
            sources.clear();
            sources.extend(access.rows[o].iter().map(|l| Source {
                stop: l.stop,
                time: t + l.seconds as i32,
                access: l.seconds,
            }));
            eng.run(t, &sources);
            for (ei, e) in ends.iter().enumerate() {
                let (cache, dirty, sums) = (&mut caches[ei], &mut dirty[ei], &mut sums[ei]);
                for &s in eng.changed_stops() {
                    for &z in &e.by_stop[s as usize] {
                        dirty[z as usize] = true;
                    }
                }
                let want_e = want.and_then(|w| w[ei]);
                for z in 0..n {
                    if z == o || e.rows[z].is_empty() {
                        continue;
                    }
                    if dirty[z] {
                        dirty[z] = false;
                        for f in 0..nf {
                            if let Some(c) = best_at(eng, f, &e.rows[z], t, lim)
                                && cache[f * n + z].is_none_or(|old| replaces(&c, &old))
                            {
                                cache[f * n + z] = Some(c);
                            }
                        }
                    }
                    if !in_mode[pi] {
                        continue;
                    }
                    // The last copy is the path on the class's own mode. For
                    // a premium class the first copy is the lower-class path.
                    let own = cache[(nf - 1) * n + z];
                    let lower = if nf == 2 { cache[z] } else { None };
                    let rec = want_e.is_some_and(|w| w[z * np + pi]);
                    let nc = e.nc;
                    if let Some(c) = lower {
                        let b = ((np + pi) * n + z) * nc;
                        self.add_path(&mut sums[b..b + nc], &c, t, o, z, access, e, near);
                        if rec {
                            recs.push(Rec {
                                end: ei as u8,
                                z: z as u32,
                                pi: pi as u8,
                                variant: 1,
                                t,
                                choice: c,
                            });
                        }
                    }
                    if let Some(c) = own
                        && lower
                            .is_none_or(|l| tm1_weighted(&c, t, pen) <= tm1_weighted(&l, t, pen))
                    {
                        let b = (pi * n + z) * nc;
                        self.add_path(&mut sums[b..b + nc], &c, t, o, z, access, e, near);
                        if rec {
                            recs.push(Rec {
                                end: ei as u8,
                                z: z as u32,
                                pi: pi as u8,
                                variant: 0,
                                t,
                                choice: c,
                            });
                        }
                    }
                }
            }
        }
        sums
    }

    /// Adds one minute's path from `o` to `z` to the sums, with the walking
    /// and driving of its two ends.
    #[allow(clippy::too_many_arguments)]
    fn add_path(
        &self,
        a: &mut [f64],
        c: &Choice,
        t: i32,
        o: usize,
        z: usize,
        access: &AccessSide<'_>,
        e: &EndSide<'_>,
        near: &[u32],
    ) {
        let (xa, xe, drive) = path_ends(&self.timetable, c, o, z, access, e, near);
        add_minute(a, c, t, xa, xe, drive);
    }

    fn assemble(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        sets: Vec<SweepSet>,
        drive: Option<&DriveAccess>,
        demand_only: bool,
    ) -> TransitSkims {
        let n = zones.len();
        let periods = &self.opts.periods;
        let np = periods.len();
        let names = skim_names(periods, &self.opts.accessibility_periods);
        let mut mats: BTreeMap<String, Vec<f64>> =
            names.iter().map(|nm| (nm.clone(), Vec::new())).collect();
        let mut served_share = Vec::new();
        let mut summaries = Vec::new();
        let mut drive_summaries = Vec::new();
        let to_hmin = 100.0 / 60.0;
        let conv = self.opts.fare_conversion.to_2000_dollars;
        let step = self.opts.departure_step as f64;
        let min_share = self.opts.min_served_share;
        let modes: Vec<PathMode> = sets
            .iter()
            .filter(|s| s.ends == PathEnds::WalkWalk)
            .map(|s| s.mode)
            .collect();
        for set in sets {
            let mode = &set.mode;
            let nc = set.nc;
            let (pre, post) = set.ends.codes();
            let nv = variants(*mode);
            for (pi, per) in periods.iter().enumerate() {
                if *mode == PathMode::AnyTransit
                    && !self.opts.accessibility_periods.contains(&per.label)
                {
                    continue;
                }
                let n_minutes = ((per.end - per.start) as f64 / step).ceil();
                let mut share = (!demand_only).then(|| vec![0.0; n * n]);
                let (mut with_path, mut lower_class, mut too_sparse) = (0usize, 0usize, 0usize);
                let (mut share_sum, mut served_total, mut unknown_total) = (0.0, 0.0, 0.0);
                let mut put = |field: &str, cell: usize, v: f64| {
                    let name = format!("{pre}_{}_{post}_{field}__{}", mode.code(), per.label);
                    if let Some(m) = mats.get_mut(&name) {
                        if m.is_empty() {
                            // A negative zero in a populated array must retain its bits.
                            if v.to_bits() == 0 {
                                return;
                            }
                            m.resize(n * n, 0.0);
                        }
                        m[cell] = v;
                    }
                };
                for (o, r) in set.results.iter().enumerate() {
                    let Some(sums) = r else { continue };
                    for d in 0..n {
                        let slot = |v: usize| {
                            let b = ((v * np + pi) * n + d) * nc;
                            &sums[b..b + nc]
                        };
                        let own = slot(0);
                        let cell = o * n + d;
                        let own_share = own[C_SERVED] / n_minutes;
                        if let Some(share) = &mut share {
                            share[cell] = own_share;
                        }
                        // The class's own path where enough minutes have
                        // one; else, for a premium class, the lower-class
                        // path where enough minutes have that.
                        let lower = (nv == 2).then(|| slot(1)[C_SERVED]);
                        let (a, on_own_mode) =
                            match held_variant(own[C_SERVED], lower, n_minutes, min_share) {
                                Some(0) => (own, true),
                                Some(_) => (slot(1), false),
                                None => {
                                    if own[C_SERVED] > 0.0 || lower.is_some_and(|l| l > 0.0) {
                                        too_sparse += 1;
                                    }
                                    continue;
                                }
                            };
                        let served = a[C_SERVED];
                        let mean = |c: usize| a[c] / served;
                        if on_own_mode {
                            with_path += 1;
                            share_sum += own_share;
                            served_total += served;
                            unknown_total += a[C_UNKNOWN];
                        } else {
                            lower_class += 1;
                        }
                        let (iw, xw) = (mean(C_IWAIT) * to_hmin, mean(C_XWAIT) * to_hmin);
                        match mode {
                            PathMode::AnyTransit => {
                                put("IVT", cell, mean(C_IVT) * to_hmin);
                                put("IWAIT", cell, iw);
                                put("XWAIT", cell, xw);
                                put("WACC", cell, mean(C_WACC) * to_hmin);
                                put("WAUX", cell, mean(C_WAUX) * to_hmin);
                                put("WEGR", cell, mean(C_WEGR) * to_hmin);
                            }
                            PathMode::Class(_) => {
                                put("TOTIVT", cell, mean(C_IVT) * to_hmin);
                                put("KEYIVT", cell, mean(C_KEY) * to_hmin);
                                put("FERRYIVT", cell, mean(C_FERRY) * to_hmin);
                                put("FAR", cell, mean(C_FARE) * conv);
                                put("IWAIT", cell, iw);
                                put("XWAIT", cell, xw);
                                put("WAIT", cell, iw + xw);
                                // The specs charge each zone's nearest-stop
                                // walk for access and egress; the walking
                                // the path does beyond that goes here.
                                put("WAUX", cell, (mean(C_WAUX) + mean(C_XWALK)) * to_hmin);
                                put("BOARDS", cell, mean(C_BOARDS));
                                if set.ends.drives() {
                                    put("DTIM", cell, mean(C_DTIM) * to_hmin);
                                    put("DDIST", cell, mean(C_DDIST) * 100.0);
                                }
                            }
                        }
                    }
                }
                let pairs = n * n.saturating_sub(1);
                let summary = PathSummary {
                    period: per.label.clone(),
                    mode: mode.code().to_string(),
                    pairs_with_path: with_path,
                    pairs,
                    mean_served_share: if with_path > 0 {
                        share_sum / with_path as f64
                    } else {
                        0.0
                    },
                    unknown_fare_share: if served_total > 0.0 {
                        unknown_total / served_total
                    } else {
                        0.0
                    },
                    pairs_lower_class: lower_class,
                    pairs_too_sparse: too_sparse,
                };
                if set.ends == PathEnds::WalkWalk {
                    summaries.push(summary);
                } else {
                    drive_summaries.push(DriveSummary {
                        path: set.ends.path_name(*mode),
                        summary,
                    });
                }
                if let Some(share) = share {
                    served_share.push((
                        format!("{pre}_{}_{post}_SERVED__{}", mode.code(), per.label),
                        share,
                    ));
                }
            }
        }
        // Classes with no service: summaries of zero.
        for c in PathClass::ALL {
            if !modes.contains(&PathMode::Class(c)) {
                for per in periods {
                    summaries.push(PathSummary {
                        period: per.label.clone(),
                        mode: c.code().to_string(),
                        pairs_with_path: 0,
                        pairs: n * n.saturating_sub(1),
                        mean_served_share: 0.0,
                        unknown_fare_share: 0.0,
                        pairs_lower_class: 0,
                        pairs_too_sparse: 0,
                    });
                }
            }
        }
        let matrices: Vec<(String, Vec<f64>)> = names
            .into_iter()
            .filter_map(|nm| {
                let mut m = mats.remove(&nm).expect("named");
                if demand_only {
                    if !m.iter().any(|&v| v != 0.0) {
                        return None;
                    }
                } else if m.is_empty() {
                    m.resize(n * n, 0.0);
                }
                Some((nm, m))
            })
            .collect();
        let zone_access_miles: Vec<Option<f64>> = walk
            .access
            .iter()
            .map(|v| {
                v.iter()
                    .map(|l| l.meters)
                    .min_by(|a, b| a.total_cmp(b))
                    .map(|m| m / METERS_PER_MILE)
            })
            .collect();
        let mut notices = self.notices.clone();
        if let Some(d) = drive {
            // The drive access notices replace the one that says drive
            // access is not modeled, in its place.
            let at = notices
                .iter()
                .position(|x| x.topic == "drive-access")
                .unwrap_or(notices.len());
            notices.retain(|x| x.topic != "drive-access");
            let mut add = d.notices.clone();
            let rows: Vec<String> = drive_summaries
                .iter()
                .filter(|s| s.summary.pairs_with_path > 0)
                .map(|s| {
                    format!(
                        "{} {} {}",
                        s.path, s.summary.period, s.summary.pairs_with_path
                    )
                })
                .collect();
            add.push(TransitNotice::info(
                "drive-access",
                if rows.is_empty() {
                    "No zone pair has a drive access path in any period, so every \
                     DRV_*_WLK_* and WLK_*_DRV_* skim is 0."
                        .to_string()
                } else {
                    format!(
                        "Zone pairs with a drive access path on the class's own mode (path, \
                         period, pairs): {}. The same rules as walk access apply: half the \
                         period's departure minutes must have a path, and the wait for the \
                         next vehicle counts in full.",
                        rows.join(", ")
                    )
                },
            ));
            let at = at.min(notices.len());
            notices.splice(at..at, add);
        }
        let zw = walk.zones_with_access();
        let walk_text = format!(
            "Walking to, from, and between stops uses {}. It ignores rivers, freeways, and other \
             barriers. {} of {} zones have a stop within walking distance of the zone's point; \
             the other {} have no transit path. A zone is in or out as a whole: TM1 gives walk \
             access to the share of each zone's activity within two-thirds of a mile of transit, \
             and that method is deferred, so residents far from the point of a zone that is in \
             are counted as having access and residents near a stop in a zone that is out are \
             not. The number of residents with access is not known at this step.",
            walk.method,
            zw,
            n,
            n - zw
        );
        let walk_source = format!(
            "speed: {} and {}; circuity: {}; zone-to-stop limit: longWalk in {} and {}; \
             stop-to-stop limit: {}",
            sources::TM1_TRANSIT_SKIMS,
            sources::PACK_TOUR_MODE_CHOICE,
            sources::BOEING_CIRCUITY,
            sources::PACK_TOUR_MODE_CHOICE,
            sources::TM1_WALK_BUFFERS,
            sources::TM1_NETWORK_CODING
        );
        // Fewer than half the zones in reach of a stop is worth a warning.
        let walk_notice = if 2 * zw < n {
            TransitNotice::warning(
                "walk",
                format!(
                    "Only {zw} of {n} zones have a stop within walking distance, so transit is \
                     unavailable for most of the region. Check that every agency's feed was \
                     found and is current. {walk_text}"
                ),
            )
        } else {
            TransitNotice::info("walk", walk_text)
        };
        notices.push(walk_notice.with_source(walk_source));
        notices.push(
            TransitNotice::info(
                "walk",
                "The class skims carry no walk access or egress time. The donor's tour mode \
                 choice charges each zone's walk to its nearest stop (the land-use column \
                 access_dist_transit, which zone_access_miles supplies), and its trip mode \
                 choice charges a 1/3-mile walk (shortWalk) at each end whatever the zone. A \
                 path often boards or leaves at a stop farther away than the nearest. That \
                 extra walking, the path's walk to its first stop and from its last stop beyond \
                 the two zones' nearest-stop walks, is added to WAUX (walk other time), so the \
                 walking the path does is charged in tour mode choice. Trip mode choice still \
                 charges its fixed 1/3 mile in place of the nearest-stop walk.",
            )
            .with_source(sources::PACK_AVAILABILITY),
        );
        let list = |f: &dyn Fn(&PathSummary) -> usize| -> Vec<String> {
            summaries
                .iter()
                .filter(|s| f(s) > 0)
                .map(|s| format!("{} {} {}", s.mode, s.period, f(s)))
                .collect()
        };
        let sparse = list(&|s: &PathSummary| s.pairs_too_sparse);
        if !sparse.is_empty() {
            notices.push(TransitNotice::info(
                "sparse-service",
                format!(
                    "Zone pairs with a path in some departure minutes but fewer than {:.0}% of \
                     the period's, left unavailable (class, period, pairs): {}.",
                    100.0 * min_share,
                    sparse.join(", ")
                ),
            ));
        }
        let lower = list(&|s: &PathSummary| s.pairs_lower_class);
        if !lower.is_empty() {
            notices.push(TransitNotice::info(
                "classes",
                format!(
                    "Zone pairs whose premium class skim holds the best lower-class path with \
                     KEYIVT 0 (class, period, pairs): {}.",
                    lower.join(", ")
                ),
            ));
        }
        let unknown: Vec<String> = summaries
            .iter()
            .filter(|s| s.unknown_fare_share > 0.0)
            .map(|s| {
                format!(
                    "{} {} {:.0}%",
                    s.mode,
                    s.period,
                    100.0 * s.unknown_fare_share
                )
            })
            .collect();
        if !unknown.is_empty() {
            notices.push(TransitNotice::warning(
                "fares",
                format!(
                    "Some paths ride a route that no fare in its feed covers; those rides cost \
                     nothing in FAR. Share of skimmed departures affected: {}.",
                    unknown.join(", ")
                ),
            ));
        }
        TransitSkims {
            zone_ids: zones.iter().map(|z| z.id).collect(),
            matrices,
            served_share,
            service_day: self.service_day.clone(),
            zones_with_access: zw,
            zone_access_miles,
            summaries,
            drive_summaries,
            notices,
            timetable_stats: self.timetable.stats.clone(),
        }
    }

    /// The path a rider leaving zone `o` at `depart` takes to zone `d` by
    /// `mode` with the access and egress of `ends`, found by a search of its
    /// own (one pair, every minute evaluated, no shortcuts): the chosen path,
    /// whether it rides the class's own mode, and the (own, lower-class)
    /// candidates.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn choose_at(
        &self,
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
        o: usize,
        d: usize,
        mode: PathMode,
        ends: PathEnds,
        depart: i32,
    ) -> Option<(Choice, bool, (Option<Choice>, Option<Choice>))> {
        if o == d {
            return None;
        }
        let tt = &self.timetable;
        let ci = match mode {
            PathMode::Class(c) => Some(class_ix(c)),
            PathMode::AnyTransit => None,
        };
        let (access, egress): (&[WalkLink], &[WalkLink]) = match (ends, drive, ci) {
            (PathEnds::WalkWalk, _, _) => (&walk.access[o], &walk.egress[d]),
            (PathEnds::DriveWalk, Some(dr), Some(ci)) => (&dr.access_rows[ci][o], &walk.egress[d]),
            (PathEnds::WalkDrive, Some(dr), Some(ci)) => (&walk.access[o], &dr.egress_rows[ci][d]),
            _ => return None,
        };
        let rule = PathRule::new(tt, mode);
        let mut eng = Engine::new(tt, &walk.transfers, &self.fares, &rule, self.opts.raptor);
        let mut sweep_minutes: Vec<i32> = self
            .departure_minutes()
            .into_iter()
            .map(|m| m.0)
            .filter(|&t| t > depart)
            .collect();
        sweep_minutes.push(depart);
        let nf = rule.flags();
        let lim = (
            self.opts.raptor.max_rides,
            self.opts.raptor.max_trip as i64,
            self.opts.transfer_penalty as i64,
        );
        let mut cache: Vec<Option<Choice>> = vec![None; nf];
        for &t in &sweep_minutes {
            let sources: Vec<Source> = access
                .iter()
                .map(|l| Source {
                    stop: l.stop,
                    time: t + l.seconds as i32,
                    access: l.seconds,
                })
                .collect();
            eng.run(t, &sources);
            for (f, slot) in cache.iter_mut().enumerate() {
                if let Some(c) = best_at(&eng, f, egress, t, lim)
                    && slot.is_none_or(|old| replaces(&c, &old))
                {
                    *slot = Some(c);
                }
            }
        }
        let own = cache[nf - 1];
        let lower = if nf == 2 { cache[0] } else { None };
        let (choice, rides_own_class) = match (own, lower) {
            (Some(c), None) => (c, true),
            (Some(c), Some(l))
                if tm1_weighted(&c, depart, lim.2) <= tm1_weighted(&l, depart, lim.2) =>
            {
                (c, true)
            }
            (_, Some(l)) => (l, false),
            (None, None) => return None,
        };
        Some((choice, rides_own_class, (own, lower)))
    }

    /// The rides of the class's own path and of the best lower-class path
    /// for a rider leaving `o` at `depart` for `d`, found by
    /// [`TransitSkimmer::itinerary`]'s single-pair search: an independent
    /// check of the paths [`TransitSkimmer::assign`] loads.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn paths_at(
        &self,
        walk: &WalkLinks,
        drive: Option<&DriveAccess>,
        o: usize,
        d: usize,
        mode: PathMode,
        ends: PathEnds,
        depart: i32,
    ) -> (Option<Vec<RideRef>>, Option<Vec<RideRef>>) {
        match self.choose_at(walk, drive, o, d, mode, ends, depart) {
            Some((_, _, (own, lower))) => (
                own.map(|c| crate::assign::rides_of(&c.label)),
                lower.map(|c| crate::assign::rides_of(&c.label)),
            ),
            None => (None, None),
        }
    }

    /// The feeds the skimmer was built from.
    pub fn feeds(&self) -> &[FeedInput<'_>] {
        self.feeds
    }

    /// The path a rider leaving zone `o` at `depart` (seconds of the service
    /// day) would take to zone `d` by `mode`, chosen as the skims choose it:
    /// the search sweeps the skims' departure minutes from the latest down
    /// to `depart`, so the rider waits for a later vehicle when there is
    /// nothing to catch, and ties between paths arriving at the same time
    /// resolve as in the skims. For a premium class the path is the one on
    /// the class's own mode unless the best lower-class path is better by
    /// TM1's path weights or no path on the class's own mode exists
    /// (`rides_own_class` says which). `None` for a zone to itself, which
    /// the skims treat as having no transit path.
    pub fn itinerary(
        &self,
        zones: &[Zone],
        walk: &WalkLinks,
        o: usize,
        d: usize,
        mode: PathMode,
        depart: i32,
    ) -> Option<Itinerary> {
        if o == d {
            return None;
        }
        let tt = &self.timetable;
        let (choice, rides_own_class, _) =
            self.choose_at(walk, None, o, d, mode, PathEnds::WalkWalk, depart)?;
        let rule = PathRule::new(tt, mode);
        let eng = Engine::new(tt, &walk.transfers, &self.fares, &rule, self.opts.raptor);
        let l = choice.label;
        let egress = choice.egress;
        let name = |s: u32| tt.stops[s as usize].name.clone();
        let hm = |t: i32| format_gtfs_time(t.max(0) as u32);
        let mut legs = Vec::new();
        let mut last_stop = 0u32;
        for leg in eng.path_of(&l) {
            match leg {
                PathLeg::Access { stop, seconds } => legs.push(format!(
                    "walk {:.1} min from zone {} to {}",
                    minutes(seconds as f64),
                    zones[o].id,
                    name(stop)
                )),
                PathLeg::Walk { from, to, seconds } => legs.push(format!(
                    "walk {:.1} min from {} to {}",
                    minutes(seconds as f64),
                    name(from),
                    name(to)
                )),
                PathLeg::Ride {
                    pattern,
                    trip,
                    board_pos,
                    alight_pos,
                } => {
                    let p = &tt.patterns[pattern as usize];
                    let (j, b, a) = (trip as usize, board_pos as usize, alight_pos as usize);
                    let r = &tt.routes[p.route_at[b] as usize];
                    let first = tt.trip_id_at(self.feeds, pattern as usize, j, b);
                    let last = tt.trip_id_at(self.feeds, pattern as usize, j, a - 1);
                    let trips = if first == last {
                        format!("trip {first}")
                    } else {
                        format!("trip {first}, staying on board as trip {last}")
                    };
                    legs.push(format!(
                        "ride {} ({trips}) from {} at {} to {} at {}",
                        r.label,
                        name(p.stops[b]),
                        hm(p.dep(j, b)),
                        name(p.stops[a]),
                        hm(p.arr(j, a))
                    ));
                    last_stop = p.stops[a];
                }
            }
        }
        legs.push(format!(
            "walk {:.1} min from {} to zone {}",
            minutes(egress as f64),
            name(last_stop),
            zones[d].id
        ));
        let arrive = l.arr + egress as i32;
        Some(Itinerary {
            mode: mode.code().to_string(),
            depart: hm(depart),
            arrive: hm(arrive),
            legs,
            total_min: minutes((arrive - depart) as f64),
            access_min: minutes(l.access as f64),
            initial_wait_min: minutes((l.first_board - depart - l.access as i32) as f64),
            in_vehicle_min: minutes(l.ivt as f64),
            transfer_wait_min: minutes(l.xwait as f64),
            transfer_walk_min: minutes(l.waux as f64),
            egress_min: minutes(egress as f64),
            boardings: l.boards,
            fare_usd: (!l.fare.unknown).then(|| l.fare.cents as f64 / 100.0),
            rides_own_class,
        })
    }
}

/// Seconds to walk from each zone's point to its nearest stop; 0 for a zone
/// with no stop in reach (it has no paths, so the value is never used).
pub fn nearest_stop_seconds(walk: &WalkLinks) -> Vec<u32> {
    walk.access
        .iter()
        .map(|v| v.iter().map(|l| l.seconds).min().unwrap_or(0))
        .collect()
}

/// Chooses the service day, builds the timetable, the straight-line walking
/// table, and the skims.
pub fn build_transit_skims(
    feeds: &[FeedInput<'_>],
    zones: &[Zone],
    opts: SkimOptions,
) -> Result<TransitSkims, TransitError> {
    let sk = TransitSkimmer::new(feeds, zones, opts)?;
    let walk = sk.straight_line_walk(zones);
    Ok(sk.skim(zones, &walk))
}

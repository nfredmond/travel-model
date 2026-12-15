//! Schedule-based transit skims from GTFS, for the MTC Travel Model One
//! demand model (ActivitySim's `prototype_mtc`).
//!
//! Small agencies run buses every 30 to 60 minutes, where a path read from
//! the timetable describes the trip a rider can make better than a
//! frequency-based expected value. The skims here come from RAPTOR on the
//! GTFS timetable, the method Conveyal's R5 (MIT) uses, written new for this
//! crate.
//!
//! The steps:
//!
//! 1. [`service_day::choose_service_day`] picks one representative weekday
//!    from the feeds' calendars by a fixed rule. A feed whose service ended
//!    before that day stands in with a day from its own last four weeks when
//!    it ended within 24 months and no feed that runs replaces it
//!    ([`service_day::settle_expired`]); the skims warn about each one.
//! 2. [`timezone::region_clock`] takes the region's clock from the time zone
//!    of the stops near the zones, never from the feed with the most trips,
//!    and each feed's times are moved to it.
//! 3. [`timetable::Timetable`] turns every feed's trips on that day (and the
//!    days either side, for trips past midnight) into trip patterns, with
//!    `frequencies.txt` expanded and times between timepoints filled in.
//! 4. [`walk::WalkLinks`] holds the walking links. The straight-line
//!    estimate here can be replaced by a street-network table.
//! 5. [`raptor::Engine`] runs range RAPTOR for every origin zone and every
//!    departure minute, once per MTC path class.
//! 6. [`skims::TransitSkimmer::skim`] averages each period's minutes into the
//!    MTC skims (`WLK_LOC_WLK_TOTIVT__AM` and the rest), with
//!    [`notice::TransitNotice`]s stating every default and gap.
//!
//! [`verify::brute_force_arrivals`] is an independent timetable search used
//! to check the router.
//!
//! [`frequency`] turns the same timetable into the tables AequilibraE's
//! frequency-based (optimal strategies) assignment reads, for comparison
//! with the RAPTOR loads.

pub mod assign;
pub mod classes;
pub mod drive;
pub mod fares;
pub mod frequency;
pub mod notice;
pub mod raptor;
pub mod service_day;
pub mod skims;
#[doc(hidden)]
pub mod testfeed;
pub mod timetable;
pub mod timezone;
pub mod verify;
pub mod walk;

use tm_data::gtfs::GtfsFeed;

/// One GTFS feed and the ID used for it in notices and overrides (the
/// Mobility Database ID, for example `mdb-629`).
#[derive(Clone, Copy, Debug)]
pub struct FeedInput<'a> {
    pub id: &'a str,
    pub feed: &'a GtfsFeed,
}

pub use assign::{DriveLegLoad, DriveLegPlan, TransitLoads, TransitTrip};
pub use classes::PathClass;
pub use drive::{DriveAccess, DriveParams, ParkRideLot, RoadSkim};
pub use fares::FareConversion;
pub use notice::{Severity, TransitNotice};
pub use raptor::{PathMode, RaptorParams};
pub use service_day::{ExpiredFeed, ExpiredOutcome, ServiceDayChoice};
pub use skims::{
    DriveSummary, Itinerary, PathEnds, PathSummary, Period, SkimOptions, TransitError,
    TransitSkimmer, TransitSkims, build_transit_skims, mtc_tm1_periods, skim_names,
    tm1_clock_periods,
};
pub use timetable::RouteClassOverride;
pub use walk::{WalkLinks, WalkParams, Zone};

//! Transit in the run: the skimmer's inputs (shared by the skims stage and
//! the transit assignment, so both read the same timetable with the same
//! options), park-and-ride lots for drive access, and the transit
//! assignment after the final demand iteration (decision 129).
//!
//! **Drive access.** The skims stage reads park-and-ride lots from
//! OpenStreetMap (`DataSession::osm_park_and_ride`; a failure to read them
//! is a warning, and drive access then uses premium-route stations alone),
//! builds the drive access links on the free-flow car skim
//! (`TransitSkimmer::drive_access`, Travel Model One's rules), saves them
//! to `work/state/drive_access.json`, and skims with them. The skims and the
//! assignment both use the saved file as read back, so a resumed run and an
//! uninterrupted one load the same links.
//!
//! **Assignment.** Each transit trip of `results/trips.csv` reads the skim
//! of its mode and direction (`tm_transit::assign::path_for_trip_mode`) in
//! the period of its departure hour, and counts `1 / sample_rate` x the
//! tour's `number_of_participants` person trips, as the reality check's
//! transit comparison counts them. `TransitSkimmer::assign` loads them on
//! the skims' own paths. Results go to `results/transit_*.csv`.
//! Work and at-work trips retain `1 - out_share` of their weight, using
//! the household home zone and the same LODES shares as road loading.
//! Transit trips to outside workplaces are not modeled. The accounting
//! table records the original, removed, and retained linked-trip weights.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tm_transit::assign::{TransitLoads, TransitTrip};
use tm_transit::{DriveAccess, ParkRideLot, Period, SkimOptions, TransitSkimmer, Zone};

use crate::context::{RunContext, read_json, write_file, write_json};
use crate::regionbuild::RegionState;
use crate::tables::{CsvOut, float};
use crate::{MODEL_STATUS, Result, RunError, Stage};

mod accounting;
pub use accounting::{ACCOUNTING_FILE, TripAccounting, accounted_transit_trips};

/// The saved drive access links, under `work/state/`.
pub const DRIVE_ACCESS_FILE: &str = "drive_access.json";

/// What the transit skimmer is built from.
pub struct TransitInputs {
    pub feeds: tm_data::gtfs::TransitFeeds,
    pub zones: Vec<Zone>,
    pub opts: SkimOptions,
}

impl TransitInputs {
    pub fn feed_inputs(&self) -> Vec<tm_transit::FeedInput<'_>> {
        self.feeds
            .feeds
            .iter()
            .map(|f| tm_transit::FeedInput {
                id: f.entry.id.as_str(),
                feed: &f.feed,
            })
            .collect()
    }
}

/// The date of a retrieval time such as `2026-11-15T04:17:27Z`.
pub fn retrieval_date(utc: &str) -> Option<tm_data::gtfs::GtfsDate> {
    tm_data::gtfs::GtfsDate::parse(&utc.get(..10)?.replace('-', ""))
}

/// The skim zones: each zone's ID and centroid.
pub fn skim_zones(st: &RegionState) -> Vec<Zone> {
    st.zones()
        .zones
        .iter()
        .map(|zz| Zone {
            id: zz.zone_id as i64,
            lon: zz.centroid.lon,
            lat: zz.centroid.lat,
        })
        .collect()
}

/// Reads the region's feeds from the cache and sets the skim options.
/// `None` when no feed serves the region. With `say`, raises the notice on
/// the service day's reference date (the skims stage does; the
/// assignment, which rebuilds the same skimmer, does not repeat it).
pub fn prepare(
    ctx: &mut RunContext<'_>,
    st: &RegionState,
    stage: Stage,
    say: bool,
) -> Result<Option<TransitInputs>> {
    let region = st.region().clone();
    let mut s = ctx.session(false)?;
    // The feed validity check compares each feed's dates with "today". The
    // run uses the date the transit catalog was read instead of the clock,
    // so the same cache gives the same notices on any day.
    let first = s
        .transit_feeds(&region, &tm_data::gtfs::GtfsOptions::default())
        .map_err(|e| RunError::stage(stage, format!("reading transit feeds: {e}")))?;
    let _ = s.take_ledger();
    let today = retrieval_date(&first.catalog_retrieved_utc);
    let feeds = s
        .transit_feeds(
            &region,
            &tm_data::gtfs::GtfsOptions {
                today,
                ..tm_data::gtfs::GtfsOptions::default()
            },
        )
        .map_err(|e| RunError::stage(stage, format!("reading transit feeds: {e}")))?;
    ctx.take_ledger(&mut s);
    if feeds.feeds.is_empty() {
        return Ok(None);
    }
    // Fares: feeds publish today's fares; the model's dollar year is 2000.
    let cpi = tm_data::cpi::BUILTIN_CPI_U;
    let v = |y: u16| cpi.iter().find(|(yy, _)| *yy == y).map(|(_, v)| *v);
    let (c2000, c2025) = (
        v(2000).expect("2000 in table"),
        v(2025).expect("2025 in table"),
    );
    let fare = tm_transit::FareConversion {
        to_2000_dollars: c2000 / c2025,
        source: format!(
            "BLS CPI-U (series CUUR0000SA0) annual averages, 2000 = {c2000} and 2025 = {c2025}, built into this program; fares in the feeds are taken as 2025 dollars, the latest full year"
        ),
    };
    let mut o = SkimOptions::new(fare);
    o.threads = ctx.opts.threads;
    // The service day is searched from the date the feeds were retrieved
    // (the latest feed's, from its provenance record), never from today's
    // date, so one cache gives one service day on any day it is run.
    o.reference_date = feeds
        .feeds
        .iter()
        .filter_map(|f| retrieval_date(&f.retrieved_utc))
        .max_by_key(|d| d.iso());
    if say && let Some(d) = o.reference_date {
        ctx.info(
            "service-day-reference",
            format!(
                "The transit service day is searched in the four weeks from {}, the date the newest transit feed was downloaded into the data cache, not from the date of the run. A run on the same cache gives the same service day on any day.",
                d.iso()
            ),
        );
    }
    Ok(Some(TransitInputs {
        feeds,
        zones: skim_zones(st),
        opts: o,
    }))
}

/// Park-and-ride lots from OpenStreetMap, as drive access reads them. A
/// failure to read them is a warning, and drive access then uses
/// premium-route stations alone.
pub fn park_and_ride_lots(ctx: &mut RunContext<'_>, st: &RegionState) -> Result<Vec<ParkRideLot>> {
    let mut s = ctx.session(false)?;
    let got = s.osm_park_and_ride(st.region(), &tm_data::osm::OsmOptions::default());
    ctx.take_ledger(&mut s);
    match got {
        Ok(p) => {
            ctx.info(
                "park-and-ride",
                format!(
                    "Park-and-ride lots: {} mapped in OpenStreetMap ({}) in the region's counties and the buffer around them, from the {} extract dated {}. {} lot(s) mapped as multipolygon relations are not read, and {} way(s) with a node missing from the extract are left out. A lot's capacity, where mapped, is listed but does not limit demand.",
                    p.lots.len(),
                    p.rule,
                    p.source.extract_name,
                    p.source.data_timestamp_utc,
                    p.relations_skipped,
                    p.incomplete_ways
                ),
            );
            Ok(p.lots.iter().map(lot_of).collect())
        }
        Err(e) => {
            ctx.warning(
                "park-and-ride",
                format!(
                    "Park-and-ride lots could not be read from the OpenStreetMap extract ({e}), so drive access to transit uses the stops of premium routes (express bus, light rail, ferry, heavy rail, commuter rail) alone."
                ),
            );
            Ok(Vec::new())
        }
    }
}

/// An OpenStreetMap lot as drive access takes it: ID `osm:{type}/{id}`.
pub fn lot_of(l: &tm_data::osm::OsmParkRideLot) -> ParkRideLot {
    ParkRideLot {
        id: format!("osm:{}/{}", l.osm_type, l.osm_id),
        name: l.name.clone(),
        lon: l.lon,
        lat: l.lat,
        capacity: l.capacity,
        source: format!(
            "OpenStreetMap {} {} (park_ride={})",
            l.osm_type, l.osm_id, l.park_ride
        ),
    }
}

/// Saves the drive access links and reads them back, so the skims use
/// exactly what a later assignment reads.
pub fn save_drive_access(ctx: &RunContext<'_>, d: &DriveAccess) -> Result<DriveAccess> {
    let path = ctx.state_path(DRIVE_ACCESS_FILE);
    write_json(&path, d)?;
    read_json(&path)
}

/// `inputs/park_and_ride_lots.csv`: every lot and station drive access
/// considered, used or left out.
pub fn lots_csv(d: &DriveAccess) -> Vec<u8> {
    let mut out = CsvOut::new(&[
        "lot_id",
        "name",
        "kind",
        "lon",
        "lat",
        "capacity",
        "source",
        "used",
        "nearest_zone_id",
        "meters_to_zone_point",
        "classes",
        "stops_in_walking_reach",
        "why_left_out",
        "model_status",
    ]);
    for l in &d.lots {
        out.row(&[
            l.id.clone(),
            l.name.clone(),
            kind(l.kind).into(),
            format!("{:.7}", l.lon),
            format!("{:.7}", l.lat),
            l.capacity.map(|c| c.to_string()).unwrap_or_default(),
            l.source.clone(),
            "true".into(),
            l.zone_id.to_string(),
            format!("{:.0}", l.zone_m),
            l.classes
                .iter()
                .map(|c| c.code())
                .collect::<Vec<_>>()
                .join(" "),
            l.stops.len().to_string(),
            String::new(),
            MODEL_STATUS.into(),
        ]);
    }
    for (id, why) in &d.dropped {
        let mut row = vec![String::new(); 14];
        row[0] = id.clone();
        row[7] = "false".into();
        row[12] = why.clone();
        row[13] = MODEL_STATUS.into();
        out.row(&row);
    }
    out.finish()
}

fn kind(k: tm_transit::drive::LotKind) -> &'static str {
    match k {
        tm_transit::drive::LotKind::ParkAndRide => "park_and_ride",
        tm_transit::drive::LotKind::Station => "station",
    }
}

// ---------------------------------------------------------------------------
// The trip table
// ---------------------------------------------------------------------------

/// One row of `results/trips.csv`, as the assignment reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct TripRow {
    pub household_id: i64,
    pub home_zone_id: i64,
    pub tour_id: i64,
    pub primary_purpose: String,
    pub trip_mode: String,
    pub origin: i64,
    pub destination: i64,
    /// Departure hour, 0 to 23.
    pub depart: i32,
    pub outbound: bool,
}

/// The transit trip table: each transit trip on the skim of its mode and
/// direction, in the period of its departure hour, counting `1 /
/// sample_rate` x the tour's participants person trips. A trip whose hour
/// is in no skim period keeps the label `hour H`, which the assignment
/// reports as not loaded. Rows sum into one entry per cell, in row order.
pub fn transit_trips(
    rows: &[TripRow],
    sample_rate: &BTreeMap<i64, f64>,
    participants: &BTreeMap<i64, f64>,
    periods: &[Period],
) -> std::result::Result<Vec<TransitTrip>, String> {
    accounted_transit_trips(rows, sample_rate, participants, periods, &[]).map(|(trips, _)| trips)
}

/// Transit trip rows, sample rates by household, and participants by
/// tour.
pub type TripInputs = (Vec<TripRow>, BTreeMap<i64, f64>, BTreeMap<i64, f64>);

/// Reads the columns the assignment needs from the final tables in
/// `results/`.
pub fn read_trip_rows(results: &Path) -> std::result::Result<TripInputs, String> {
    fn open(
        p: &Path,
    ) -> std::result::Result<(csv::Reader<std::fs::File>, csv::StringRecord), String> {
        let mut r = csv::Reader::from_path(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let h = r
            .headers()
            .map_err(|e| format!("{}: {e}", p.display()))?
            .clone();
        Ok((r, h))
    }
    let at = |h: &csv::StringRecord, p: &Path, c: &str| {
        h.iter()
            .position(|x| x == c)
            .ok_or_else(|| format!("{}: no column {c}", p.display()))
    };
    let num = |p: &Path, c: &str, v: &str| -> std::result::Result<f64, String> {
        v.trim()
            .parse::<f64>()
            .map_err(|_| format!("{}: {c} is {v:?}, not a number", p.display()))
    };
    // Households: sample rate (1 when the column is absent).
    let p = results.join("households.csv");
    let (mut r, h) = open(&p)?;
    let ih = at(&h, &p, "household_id")?;
    let iz = at(&h, &p, "home_zone_id")?;
    let ir = h.iter().position(|x| x == "sample_rate");
    let mut rate = BTreeMap::new();
    let mut home = BTreeMap::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| format!("{}: {e}", p.display()))?;
        let id = num(&p, "household_id", &rec[ih])? as i64;
        let v = match ir {
            Some(i) => num(&p, "sample_rate", &rec[i])?,
            None => 1.0,
        };
        rate.insert(id, v);
        home.insert(id, num(&p, "home_zone_id", &rec[iz])? as i64);
    }
    // Tours: participants.
    let p = results.join("tours.csv");
    let (mut r, h) = open(&p)?;
    let (it, ip) = (
        at(&h, &p, "tour_id")?,
        at(&h, &p, "number_of_participants")?,
    );
    let mut parts = BTreeMap::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| format!("{}: {e}", p.display()))?;
        parts.insert(
            num(&p, "tour_id", &rec[it])? as i64,
            num(&p, "number_of_participants", &rec[ip])?,
        );
    }
    // Trips.
    let p = results.join("trips.csv");
    let (mut r, h) = open(&p)?;
    let cols: Vec<usize> = [
        "household_id",
        "tour_id",
        "trip_mode",
        "origin",
        "destination",
        "depart",
        "outbound",
        "primary_purpose",
    ]
    .iter()
    .map(|c| at(&h, &p, c))
    .collect::<std::result::Result<_, _>>()?;
    let mut rows = Vec::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| format!("{}: {e}", p.display()))?;
        let mode = rec[cols[2]].to_string();
        if !mode.starts_with("WALK_") && !mode.starts_with("DRIVE_") {
            continue;
        }
        let household_id = num(&p, "household_id", &rec[cols[0]])? as i64;
        let home_zone_id = *home.get(&household_id).ok_or_else(|| {
            format!(
                "{}: a trip names household {household_id}, which has no row",
                p.display()
            )
        })?;
        rows.push(TripRow {
            household_id,
            home_zone_id,
            tour_id: num(&p, "tour_id", &rec[cols[1]])? as i64,
            primary_purpose: rec[cols[7]].to_string(),
            trip_mode: mode,
            origin: num(&p, "origin", &rec[cols[3]])? as i64,
            destination: num(&p, "destination", &rec[cols[4]])? as i64,
            depart: num(&p, "depart", &rec[cols[5]])?.round() as i32,
            outbound: matches!(rec[cols[6]].trim(), "True" | "true" | "1"),
        });
    }
    Ok((rows, rate, parts))
}

// ---------------------------------------------------------------------------
// The assignment
// ---------------------------------------------------------------------------

/// One route's daily boardings, for the summary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BusyRoute {
    pub route: String,
    pub agency: String,
    pub class: String,
    pub boardings: f64,
}

/// The transit section of `summary.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitSummary {
    pub about: String,
    /// Person trips in the table, and those loaded (linked trips).
    pub person_trips: f64,
    pub linked_trips: f64,
    pub boardings: f64,
    pub boardings_per_linked_trip: f64,
    pub not_loaded: f64,
    pub busiest_routes: Vec<BusyRoute>,
    pub drive_access_trips: f64,
    /// Linked-trip demand weights before routing, not vehicle boardings.
    #[serde(default)]
    pub trip_accounting: Option<TripAccounting>,
    pub files: String,
}

/// The files the assignment writes, under `results/`.
pub const FILES: [&str; 5] = [
    "transit_routes.csv",
    "transit_stops.csv",
    "transit_transfers.csv",
    "transit_lots.csv",
    "transit_paths.csv",
];

/// Said with the transit results, and raised as a notice.
pub const LIMITS: &str = "Transit loads remove the LODES out-commuter share of work and at-work linked-trip weights by household home zone, as road loading does. Transit travel to outside workplaces is not modeled, including any local transit segment; removed weights are not trips without a route. Raw trips.csv keeps the donor model's internal workplaces, modes, and schedules. Drive access treats every stop of an express bus, light rail, ferry, heavy rail, or commuter rail route as a station a rider can park at, without evidence of parking there [VERIFY: parking at each station listed in inputs/park_and_ride_lots.csv]; one free-flow road skim serves the drive to the lot in every period; the model assigns one car per party from the trip end to the parking zone or back in the transit departure period; and kiss-and-ride to local bus stops, which Travel Model One builds, is not built. Passenger miles use the straight line between stops. Results are uncalibrated.";

/// Runs the transit assignment for the final tables in `results/` and
/// writes the five load tables and the linked-trip accounting table.
/// `None` when the region has no transit feed or its timetable cannot build.
pub fn assign_step(ctx: &mut RunContext<'_>, st: &RegionState) -> Result<Option<TransitSummary>> {
    let stage = Stage::WriteOutputs;
    let t0 = std::time::Instant::now();
    ctx.step("transit assignment: trips on the skims' paths", 0, 1);
    let results = ctx.paths.results.clone();
    let (rows, rate, parts) = read_trip_rows(&results)
        .map_err(|e| RunError::stage(stage, format!("transit assignment: {e}")))?;
    let Some(inp) = prepare(ctx, st, stage, false)? else {
        return Ok(None);
    };
    let feeds = inp.feed_inputs();
    let sk = match TransitSkimmer::new(&feeds, &inp.zones, inp.opts.clone()) {
        Ok(s) => s,
        Err(e) => {
            ctx.warning(
                "transit-assignment",
                format!("Transit trips were not loaded onto routes: the timetable could not be built ({e})."),
            );
            return Ok(None);
        }
    };
    let out_share = st
        .external
        .as_ref()
        .map_or(&[][..], |s| s.out_share.as_slice());
    let (trips, accounting) =
        accounted_transit_trips(&rows, &rate, &parts, &sk.options().periods, out_share)
            .map_err(|e| RunError::stage(stage, format!("transit assignment: {e}")))?;
    let drive_file = ctx.state_path(DRIVE_ACCESS_FILE);
    let drive: Option<DriveAccess> = if drive_file.is_file() {
        Some(read_json(&drive_file)?)
    } else {
        None
    };
    let walk = sk.straight_line_walk(&inp.zones);
    let loads = sk.assign(&inp.zones, &walk, drive.as_ref(), &trips);
    for n in &loads.notices {
        ctx.notice(crate::notice::from_transit(stage.id(), n));
    }
    write_tables(&results, &loads, &ctx.model_status)?;
    write_file(
        &results.join(ACCOUNTING_FILE),
        accounting.csv(&ctx.model_status),
    )?;
    let mut summary = summarize(&loads, &trips);
    ctx.info("transit-trip-accounting", format!(
        "Transit linked-trip weights before routing: {} original, {} removed on work tours and {} removed on at-work subtours, {} retained. Shares use each household's home zone, as road loading does. Details: results/{ACCOUNTING_FILE}. Transit travel to outside workplaces is not modeled.",
        float(accounting.original_linked_trip_weight),
        float(accounting.removed_work_weight),
        float(accounting.removed_atwork_weight),
        float(accounting.retained_linked_trip_weight),
    ));
    summary.trip_accounting = Some(accounting);
    ctx.info(
        "transit-assignment",
        format!(
            "Transit assignment: {} linked transit trips loaded onto the skims' own paths make {} boardings ({:.2} boardings per linked trip); {} person trips could not be loaded (results/transit_paths.csv gives the reason for each). The five busiest routes by daily boardings: {}. {LIMITS}",
            tm_check::report::thousands(summary.linked_trips),
            tm_check::report::thousands(summary.boardings),
            summary.boardings_per_linked_trip,
            tm_check::report::thousands(summary.not_loaded),
            summary
                .busiest_routes
                .iter()
                .map(|r| format!("{} ({})", r.route, tm_check::report::thousands(r.boardings)))
                .collect::<Vec<_>>()
                .join("; ")
        ),
    );
    ctx.time_step(None, "transit_assignment", t0.elapsed().as_secs_f64());
    Ok(Some(summary))
}

/// The summary figures of a loading.
pub fn summarize(loads: &TransitLoads, trips: &[TransitTrip]) -> TransitSummary {
    let given: f64 = trips.iter().map(|t| t.trips).sum::<f64>() + 0.0;
    // Plus 0.0: an empty sum of floats is -0.0.
    let not_loaded: f64 = loads.unloaded.iter().map(|u| u.trips).sum::<f64>() + 0.0;
    let mut day = loads.routes_for_day();
    day.sort_by(|a, b| {
        b.boardings
            .total_cmp(&a.boardings)
            .then(a.feed_id.cmp(&b.feed_id))
            .then(a.route_id.cmp(&b.route_id))
    });
    let drive_access_trips: f64 = loads
        .paths
        .iter()
        .filter(|p| p.path.starts_with("DRV_") || p.path.ends_with("_DRV"))
        .map(|p| p.linked_trips)
        .sum();
    TransitSummary {
        about: "Transit trips of the final iteration loaded onto the paths the transit skims chose. A linked trip is one trip from origin to destination; each vehicle boarded is a boarding. Uncalibrated.".into(),
        person_trips: given,
        linked_trips: loads.linked_trips + 0.0,
        boardings: loads.boardings + 0.0,
        boardings_per_linked_trip: if loads.linked_trips > 0.0 {
            loads.boardings / loads.linked_trips
        } else {
            0.0
        },
        not_loaded,
        busiest_routes: day
            .iter()
            .take(5)
            .map(|r| BusyRoute {
                route: r.route_label.clone(),
                agency: r.agency_name.clone(),
                class: r.class.clone(),
                boardings: r.boardings,
            })
            .collect(),
        drive_access_trips: drive_access_trips + 0.0,
        trip_accounting: None,
        files: FILES
            .iter()
            .chain(std::iter::once(&ACCOUNTING_FILE))
            .map(|f| format!("results/{f}"))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// Writes the five transit tables to `results/`.
pub fn write_tables(results: &Path, loads: &TransitLoads, status: &str) -> Result<()> {
    // Routes: each period, then the day.
    let mut out = CsvOut::new(&[
        "period",
        "feed_id",
        "route_id",
        "route_label",
        "agency_id",
        "agency_name",
        "class",
        "route_type",
        "boardings",
        "alightings",
        "transfer_boardings",
        "passenger_miles",
        "passenger_hours",
        "model_status",
    ]);
    for r in loads.routes.iter().chain(loads.routes_for_day().iter()) {
        out.row(&[
            r.period.clone(),
            r.feed_id.clone(),
            r.route_id.clone(),
            r.route_label.clone(),
            r.agency_id.clone().unwrap_or_default(),
            r.agency_name.clone(),
            r.class.clone(),
            r.route_type.to_string(),
            float(r.boardings),
            float(r.alightings),
            float(r.transfer_boardings),
            float(r.passenger_miles),
            float(r.passenger_hours),
            status.into(),
        ]);
    }
    write_file(&results.join(FILES[0]), out.finish())?;
    // Stops.
    let mut out = CsvOut::new(&[
        "period",
        "feed_id",
        "stop_id",
        "stop_name",
        "lon",
        "lat",
        "boardings",
        "alightings",
        "transfer_boardings",
        "model_status",
    ]);
    for s in loads.stops.iter().chain(loads.stops_for_day().iter()) {
        out.row(&[
            s.period.clone(),
            s.feed_id.clone(),
            s.stop_id.clone(),
            s.stop_name.clone(),
            format!("{:.7}", s.lon),
            format!("{:.7}", s.lat),
            float(s.boardings),
            float(s.alightings),
            float(s.transfer_boardings),
            status.into(),
        ]);
    }
    write_file(&results.join(FILES[1]), out.finish())?;
    // Transfers.
    let mut out = CsvOut::new(&[
        "period",
        "from_feed_id",
        "from_route_id",
        "from_route_label",
        "to_feed_id",
        "to_route_id",
        "to_route_label",
        "transfers",
        "model_status",
    ]);
    for t in &loads.transfers {
        out.row(&[
            t.period.clone(),
            t.from_feed_id.clone(),
            t.from_route_id.clone(),
            t.from_route_label.clone(),
            t.to_feed_id.clone(),
            t.to_route_id.clone(),
            t.to_route_label.clone(),
            float(t.transfers),
            status.into(),
        ]);
    }
    write_file(&results.join(FILES[2]), out.finish())?;
    // Lots.
    let mut out = CsvOut::new(&[
        "period",
        "lot_id",
        "lot_name",
        "kind",
        "path",
        "linked_trips",
        "model_status",
    ]);
    for l in &loads.lots {
        out.row(&[
            l.period.clone(),
            l.lot_id.clone(),
            l.lot_name.clone(),
            kind(l.kind).into(),
            l.path.clone(),
            float(l.trips),
            status.into(),
        ]);
    }
    write_file(&results.join(FILES[3]), out.finish())?;
    // Paths, with the trips not loaded.
    let mut out = CsvOut::new(&[
        "period",
        "path",
        "loaded",
        "reason_not_loaded",
        "person_trips",
        "linked_trips",
        "boardings",
        "transfer_boardings",
        "passenger_miles",
        "passenger_hours",
        "table_rows",
        "model_status",
    ]);
    for p in &loads.paths {
        out.row(&[
            p.period.clone(),
            p.path.clone(),
            "true".into(),
            String::new(),
            float(p.trips_given),
            float(p.linked_trips),
            float(p.boardings),
            float(p.transfer_boardings),
            float(p.passenger_miles),
            float(p.passenger_hours),
            String::new(),
            status.into(),
        ]);
    }
    for u in &loads.unloaded {
        out.row(&[
            u.period.clone(),
            u.path.clone(),
            "false".into(),
            u.reason.clone(),
            float(u.trips),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            u.rows.to_string(),
            status.into(),
        ]);
    }
    write_file(&results.join(FILES[4]), out.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(mode: &str, depart: i32, outbound: bool, hh: i64, tour: i64) -> TripRow {
        TripRow {
            household_id: hh,
            home_zone_id: hh,
            tour_id: tour,
            primary_purpose: "work".into(),
            trip_mode: mode.into(),
            origin: 1,
            destination: 2,
            depart,
            outbound,
        }
    }

    #[test]
    fn transit_trips_take_their_skim_period_and_weight() {
        let periods = tm_transit::mtc_tm1_periods();
        let rows = vec![
            row("WALK_LOC", 7, true, 1, 10),
            // A joint tour of three in a household sampled at one half.
            row("WALK_LOC", 8, true, 2, 20),
            // Drive access going out and coming home.
            row("DRIVE_EXP", 7, true, 1, 10),
            row("DRIVE_EXP", 17, false, 1, 10),
            // Not transit.
            row("DRIVEALONEFREE", 7, true, 1, 10),
            // An hour in no skim period.
            row("WALK_LOC", 3, true, 1, 10),
        ];
        let rate = BTreeMap::from([(1, 1.0), (2, 0.5)]);
        let parts = BTreeMap::from([(10, 1.0), (20, 3.0)]);
        let t = transit_trips(&rows, &rate, &parts, &periods).unwrap();
        let get = |period: &str, path: &str| {
            t.iter()
                .find(|x| x.period == period && x.path == path)
                .map(|x| x.trips)
        };
        // 1 + 3 / 0.5 on the AM walk path.
        assert_eq!(get("AM", "WLK_LOC_WLK"), Some(7.0));
        assert_eq!(get("AM", "DRV_EXP_WLK"), Some(1.0));
        assert_eq!(get("PM", "WLK_EXP_DRV"), Some(1.0));
        assert_eq!(get("hour 3", "WLK_LOC_WLK"), Some(1.0));
        assert_eq!(t.len(), 4);
        // An unknown household is an error, not a silent zero.
        assert!(
            transit_trips(&[row("WALK_LOC", 7, true, 9, 10)], &rate, &parts, &periods).is_err()
        );
    }

    #[test]
    fn osm_lots_take_their_type_and_id() {
        let l = tm_data::osm::OsmParkRideLot {
            osm_type: "way".into(),
            osm_id: 123,
            name: "Exit 12 Park and Ride".into(),
            lon: -73.1,
            lat: 44.4,
            capacity: Some(40),
            park_ride: "yes".into(),
        };
        let p = lot_of(&l);
        assert_eq!(p.id, "osm:way/123");
        assert_eq!(p.capacity, Some(40));
    }
}

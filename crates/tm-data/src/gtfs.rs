//! Transit schedules: GTFS feeds found through the Mobility Database catalog.
//!
//! [`DataSession::transit_feeds`] reads the catalog (`feeds_v2.csv`), lists
//! the US GTFS schedule feeds whose bounding box meets the region's buffered
//! bounding box, downloads those that need no account, checks that each is a
//! readable GTFS zip, parses it, and keeps it only if at least one stop lies
//! in the buffered region. Every feed considered is listed with what happened
//! to it and why.
//!
//! The reader is written here on top of the `csv` and `zip` crates rather
//! than with `gtfs-structures`, which would add a second major version of
//! `zip` and about fifteen other crates, and which rejects a whole file on one
//! bad row. Here a malformed row is skipped and counted, so a planner sees how
//! much of a feed was read.
//!
//! Stop times are seconds since the start of the service day (noon minus 12
//! hours), so times past 24:00:00 stay as published.
//!
//! Feed terms vary. The terms recorded for each feed are what the catalog and
//! the feed's own `feed_info.txt` state, or [`TERMS_NOT_STATED`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cache::NetworkMode;
use crate::error::{DataError, MissingItem, Result};
use crate::fetch::Expect;
use crate::geo::{BBox, RegionShape};
use crate::provenance::Severity;
use crate::region::{LonLat, Region};
use crate::session::{CachedFile, DataSession};
use crate::snapshot::{SnapshotMeta, age_secs, stamp_of};
use crate::tiger::{Boundaries, TigerLayer};
use crate::utc;
use crate::vintage::YearChoice;

/// The Mobility Database catalog of feeds, version 2.
pub const MOBILITY_CATALOG_URL: &str = "https://files.mobilitydatabase.org/feeds_v2.csv";

/// Publisher of the catalog.
pub const MOBILITY_PUBLISHER: &str = "MobilityData (Mobility Database)";

/// The catalog's own terms, from its repository's README (checked
/// 2026-11-14 at https://github.com/MobilityData/mobility-database-catalogs).
pub const MOBILITY_CATALOG_TERMS: &str = "Mobility Database catalog metadata is made available \
     under Creative Commons CC0 (public domain dedication), per \
     https://github.com/MobilityData/mobility-database-catalogs. Individual transit feeds are \
     subject to the terms and conditions of their own data providers.";

/// Shown when neither the catalog nor the feed states any terms.
pub const TERMS_NOT_STATED: &str = "not stated";

/// Default buffer around the counties, in meters.
pub const DEFAULT_BUFFER_M: f64 = 5_000.0;

// ------------------------------------------------------------------ dates

/// A service date, `YYYYMMDD` as GTFS writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GtfsDate(pub u32);

impl GtfsDate {
    /// Parses `YYYYMMDD`, checking the calendar.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v: u32 = s.parse().ok()?;
        let d = Self(v);
        let (y, m, day) = d.ymd();
        if !(1..=12).contains(&m) || day < 1 || y < 1900 {
            return None;
        }
        // Round trip through day numbers to reject 20260230.
        (Self::from_days(d.days()) == d).then_some(d)
    }

    fn ymd(self) -> (i64, u32, u32) {
        ((self.0 / 10_000) as i64, self.0 / 100 % 100, self.0 % 100)
    }

    /// Days since 1970-01-01.
    pub fn days(self) -> i64 {
        let (y, m, d) = self.ymd();
        utc::days_from_civil(y, m, d)
    }

    pub fn from_days(z: i64) -> Self {
        let (y, m, d) = utc::civil_from_days(z);
        Self(y as u32 * 10_000 + m * 100 + d)
    }

    /// Day of the week, Monday = 0 through Sunday = 6.
    pub fn weekday(self) -> usize {
        (self.days() + 3).rem_euclid(7) as usize
    }

    /// Today's date in UTC.
    pub fn today_utc() -> Self {
        Self::from_days(utc::unix_now().div_euclid(86_400))
    }

    /// `2026-10-30`.
    pub fn iso(self) -> String {
        let (y, m, d) = self.ymd();
        format!("{y:04}-{m:02}-{d:02}")
    }

    /// The same day of the month `months` calendar months earlier, or the
    /// last day of that month when it is shorter: 2026-03-31 less one month
    /// is 2026-02-28.
    pub fn months_before(self, months: u32) -> Self {
        let (y, m, d) = self.ymd();
        let total = y * 12 + (m as i64 - 1) - months as i64;
        let (ny, nm) = (total.div_euclid(12), total.rem_euclid(12) as u32 + 1);
        // The month's last day: the day before the first of the next month.
        let (fy, fm) = if nm == 12 { (ny + 1, 1) } else { (ny, nm + 1) };
        let (_, _, last) = utc::civil_from_days(utc::days_from_civil(fy, fm, 1) - 1);
        Self(ny as u32 * 10_000 + nm * 100 + d.min(last))
    }
}

/// Weekday names, Monday first.
pub const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Parses a GTFS time (`H:MM:SS` or `HH:MM:SS`, hours may pass 24) to
/// seconds since the start of the service day.
pub fn parse_gtfs_time(s: &str) -> Option<u32> {
    let mut it = s.trim().split(':');
    let (h, m, sec) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() || h.is_empty() || h.len() > 3 || m.len() != 2 || sec.len() != 2 {
        return None;
    }
    let all_digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    if !(all_digits(h) && all_digits(m) && all_digits(sec)) {
        return None;
    }
    let (h, m, sec): (u32, u32, u32) = (h.parse().ok()?, m.parse().ok()?, sec.parse().ok()?);
    if m > 59 || sec > 59 {
        return None;
    }
    Some(h * 3600 + m * 60 + sec)
}

/// Seconds since the start of the service day as `HH:MM:SS` (hours may pass 24).
pub fn format_gtfs_time(t: u32) -> String {
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

// ---------------------------------------------------------------- catalog

/// One GTFS schedule feed in the Mobility Database catalog.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Catalog ID, for example `mdb-629`.
    pub id: String,
    pub provider: String,
    pub name: String,
    /// `active`, `inactive`, `deprecated`, `future`, `development`, or empty.
    pub status: String,
    pub country_code: String,
    pub subdivision: String,
    pub municipality: String,
    pub is_official: String,
    /// The producer's URL.
    pub direct_download_url: String,
    /// The catalog's mirrored copy of the latest version.
    pub latest_url: String,
    /// 0 none, 1 API key, 2 HTTP header (catalog codes).
    pub authentication_type: u8,
    pub authentication_info: String,
    pub license_url: String,
    pub bbox: Option<BBox>,
    pub bbox_extracted_on: String,
    pub features: String,
    /// For a deprecated feed, the feed that replaced it.
    pub redirect_id: String,
}

impl CatalogEntry {
    /// The mirrored latest URL when present, else the producer's URL.
    pub fn download_url(&self) -> Option<&str> {
        [self.latest_url.as_str(), self.direct_download_url.as_str()]
            .into_iter()
            .find(|u| !u.trim().is_empty())
    }

    /// "Provider (name, id)" for messages.
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            format!("{} ({})", self.provider, self.id)
        } else {
            format!("{}, {} ({})", self.provider, self.name, self.id)
        }
    }
}

/// Columns of `feeds_v2.csv` this module reads (verified against the file on
/// 2026-11-14). Parsing fails, naming them, if any is missing.
pub const CATALOG_COLUMNS: [&str; 20] = [
    "id",
    "data_type",
    "location.country_code",
    "location.subdivision_name",
    "location.municipality",
    "provider",
    "is_official",
    "name",
    "urls.direct_download",
    "urls.authentication_type",
    "urls.authentication_info",
    "urls.latest",
    "urls.license",
    "location.bounding_box.minimum_latitude",
    "location.bounding_box.maximum_latitude",
    "location.bounding_box.minimum_longitude",
    "location.bounding_box.maximum_longitude",
    "location.bounding_box.extracted_on",
    "status",
    "redirect.id",
];

/// Parses the catalog and returns its GTFS schedule rows (not GTFS
/// Realtime), sorted by ID, with the total row count.
pub fn parse_mobility_catalog(text: &str) -> Result<(Vec<CatalogEntry>, usize)> {
    let file = "Mobility Database feeds_v2.csv";
    let mut rd = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(text.trim_start_matches('\u{feff}').as_bytes());
    let headers: Vec<String> = rd
        .headers()
        .map_err(|e| DataError::parse(file, e.to_string()))?
        .iter()
        .map(|h| h.trim().to_string())
        .collect();
    let missing: Vec<&str> = CATALOG_COLUMNS
        .iter()
        .copied()
        .filter(|c| !headers.iter().any(|h| h == c))
        .collect();
    if !missing.is_empty() {
        return Err(DataError::parse(
            file,
            format!(
                "the catalog has no column(s) {}; its layout may have changed",
                missing.join(", ")
            ),
        ));
    }
    let col = |name: &str| {
        headers
            .iter()
            .position(|h| h == name)
            .expect("checked above")
    };
    let idx: BTreeMap<&str, usize> = CATALOG_COLUMNS.iter().map(|c| (*c, col(c))).collect();
    let i_features = headers.iter().position(|h| h == "features");
    let mut out = Vec::new();
    let mut total = 0usize;
    for rec in rd.records() {
        let rec = rec.map_err(|e| DataError::parse(file, e.to_string()))?;
        total += 1;
        let g = |c: &str| rec.get(idx[c]).unwrap_or("").trim().to_string();
        if g("data_type") != "gtfs" {
            continue;
        }
        let num = |c: &str| g(c).parse::<f64>().ok().filter(|v| v.is_finite());
        let bbox = match (
            num("location.bounding_box.minimum_longitude"),
            num("location.bounding_box.minimum_latitude"),
            num("location.bounding_box.maximum_longitude"),
            num("location.bounding_box.maximum_latitude"),
        ) {
            (Some(a), Some(b), Some(c), Some(d)) => Some(BBox {
                min_lon: a,
                min_lat: b,
                max_lon: c,
                max_lat: d,
            }),
            _ => None,
        };
        out.push(CatalogEntry {
            id: g("id"),
            provider: g("provider"),
            name: g("name"),
            status: g("status"),
            country_code: g("location.country_code"),
            subdivision: g("location.subdivision_name"),
            municipality: g("location.municipality"),
            is_official: g("is_official"),
            direct_download_url: g("urls.direct_download"),
            latest_url: g("urls.latest"),
            authentication_type: g("urls.authentication_type").parse().unwrap_or(0),
            authentication_info: g("urls.authentication_info"),
            license_url: g("urls.license"),
            bbox,
            bbox_extracted_on: g("location.bounding_box.extracted_on"),
            features: i_features
                .and_then(|i| rec.get(i))
                .unwrap_or("")
                .trim()
                .to_string(),
            redirect_id: g("redirect.id"),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((out, total))
}

/// The catalog rows that may serve a region.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogMatch {
    /// US GTFS feeds whose bounding box meets the region's box, by ID.
    pub matched: Vec<CatalogEntry>,
    /// US GTFS feeds with no bounding box listed in one of the region's
    /// states: they cannot be matched by location.
    pub unlocated_in_states: Vec<CatalogEntry>,
    pub us_feeds: usize,
    pub us_without_bbox: usize,
}

/// Filters catalog rows to US feeds whose bounding box intersects `region`.
pub fn match_catalog(
    entries: &[CatalogEntry],
    region: &BBox,
    state_names: &[&str],
) -> CatalogMatch {
    let us: Vec<&CatalogEntry> = entries.iter().filter(|e| e.country_code == "US").collect();
    CatalogMatch {
        matched: us
            .iter()
            .filter(|e| e.bbox.is_some_and(|b| b.intersects(region)))
            .map(|e| (*e).clone())
            .collect(),
        unlocated_in_states: us
            .iter()
            .filter(|e| e.bbox.is_none() && state_names.contains(&e.subdivision.as_str()))
            .map(|e| (*e).clone())
            .collect(),
        us_feeds: us.len(),
        us_without_bbox: us.iter().filter(|e| e.bbox.is_none()).count(),
    }
}

// -------------------------------------------------------------- the feed

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Agency {
    pub agency_id: Option<String>,
    pub name: String,
    pub url: String,
    pub timezone: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub route_id: String,
    pub agency_id: Option<String>,
    pub short_name: String,
    pub long_name: String,
    /// GTFS route type, including extended types (100 to 1700).
    pub route_type: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub stop_id: String,
    pub name: String,
    /// WGS84 degrees. Absent for generic nodes and boarding areas.
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// 0 stop or platform, 1 station, 2 entrance, 3 generic node, 4 boarding area.
    pub location_type: u8,
    pub parent_station: Option<String>,
    /// Fare zone (`zone_id`), which `fare_rules.txt` refers to.
    #[serde(default)]
    pub zone_id: Option<String>,
    /// The time zone where the stop is (`stop_timezone`), when the feed
    /// gives one. Stop times are still on the agency's clock; this says
    /// where the stop is, which a national feed's `agency_timezone` does not.
    #[serde(default)]
    pub timezone: Option<String>,
}

impl Stop {
    pub fn lonlat(&self) -> Option<LonLat> {
        Some(LonLat {
            lon: self.lon?,
            lat: self.lat?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trip {
    pub trip_id: String,
    /// Index into [`GtfsFeed::routes`].
    pub route: u32,
    pub service_id: String,
    pub direction_id: Option<u8>,
    pub headsign: String,
    pub shape_id: Option<String>,
    /// The vehicle block (`block_id`): trips of one block that run on the
    /// same day are made by one vehicle, one after another.
    #[serde(default)]
    pub block_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StopTime {
    /// Index into [`GtfsFeed::trips`].
    pub trip: u32,
    /// Index into [`GtfsFeed::stops`].
    pub stop: u32,
    pub stop_sequence: u32,
    /// Seconds since the start of the service day; absent between timepoints.
    pub arrival: Option<u32>,
    pub departure: Option<u32>,
    pub pickup_type: u8,
    pub drop_off_type: u8,
    pub timepoint: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Calendar {
    pub service_id: String,
    /// Monday first.
    pub days: [bool; 7],
    pub start: GtfsDate,
    pub end: GtfsDate,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalendarDate {
    pub service_id: String,
    pub date: GtfsDate,
    /// 1 service added, 2 service removed.
    pub exception_type: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frequency {
    /// Index into [`GtfsFeed::trips`].
    pub trip: u32,
    pub start: u32,
    pub end: u32,
    pub headway_secs: u32,
    pub exact_times: bool,
}

/// One row of `fare_attributes.txt` (GTFS Fares v1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FareAttribute {
    pub fare_id: String,
    /// Price in `currency_type` units, as published.
    pub price: f64,
    /// ISO 4217 code, for example `USD`.
    pub currency_type: String,
    /// 0 paid on board, 1 paid before boarding.
    pub payment_method: u8,
    /// Transfers allowed on this fare; `None` (empty) means unlimited. GTFS
    /// defines 0, 1, and 2. A larger number is kept as published, so the
    /// fare's price is not lost; readers decide how to treat it.
    pub transfers: Option<u8>,
    pub agency_id: Option<String>,
    /// Seconds a transfer stays valid; `None` when not stated.
    pub transfer_duration: Option<u32>,
}

/// One row of `fare_rules.txt` (GTFS Fares v1). Empty fields match anything.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FareRule {
    pub fare_id: String,
    pub route_id: Option<String>,
    /// Fare zones (`stops.zone_id`).
    pub origin_id: Option<String>,
    pub destination_id: Option<String>,
    pub contains_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedInfo {
    pub publisher_name: String,
    pub publisher_url: String,
    pub lang: String,
    pub version: Option<String>,
    pub start: Option<GtfsDate>,
    pub end: Option<GtfsDate>,
    /// A `feed_license` column, which some publishers add (not in the spec).
    pub license: Option<String>,
    pub contact_email: Option<String>,
}

/// A row that was skipped, or a file that was not as expected.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Problem {
    pub file: String,
    /// Line in the file (the header is line 1); 0 for a file-level problem.
    pub line: u64,
    pub message: String,
}

/// A parsed GTFS feed. Tables keep the file's row order, except stop times,
/// which are sorted by trip and stop sequence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GtfsFeed {
    /// Member names in the zip, in archive order.
    pub files: Vec<String>,
    /// Optional files the feed does not have.
    pub optional_missing: Vec<String>,
    pub agencies: Vec<Agency>,
    pub routes: Vec<Route>,
    pub stops: Vec<Stop>,
    pub trips: Vec<Trip>,
    pub stop_times: Vec<StopTime>,
    pub calendars: Vec<Calendar>,
    pub calendar_dates: Vec<CalendarDate>,
    pub frequencies: Vec<Frequency>,
    /// `fare_attributes.txt`, empty when the feed has none.
    #[serde(default)]
    pub fare_attributes: Vec<FareAttribute>,
    /// `fare_rules.txt`, empty when the feed has none.
    #[serde(default)]
    pub fare_rules: Vec<FareRule>,
    pub feed_info: Option<FeedInfo>,
    /// Up to 20 problems per file, in file order.
    pub problems: Vec<Problem>,
    /// Rows skipped per file, sorted by file name.
    pub skipped_rows: Vec<(String, u64)>,
    /// Rows of stop_times.txt that serve a GTFS-Flex zone or stop group
    /// (`location_id` or `location_group_id` instead of `stop_id`). They are
    /// valid demand-responsive service that this reader does not model, so
    /// they are counted here, not read and not counted as malformed.
    pub flex_stop_time_rows: u64,
}

impl GtfsFeed {
    /// The first and last date any service in the feed can run: the span of
    /// calendar.txt and of the dates calendar_dates.txt adds.
    pub fn service_span(&self) -> Option<(GtfsDate, GtfsDate)> {
        let dates = self.calendars.iter().flat_map(|c| [c.start, c.end]).chain(
            self.calendar_dates
                .iter()
                .filter(|d| d.exception_type == 1)
                .map(|d| d.date),
        );
        let mut span: Option<(GtfsDate, GtfsDate)> = None;
        for d in dates {
            span = Some(match span {
                None => (d, d),
                Some((a, b)) => (a.min(d), b.max(d)),
            });
        }
        span
    }

    pub fn trip_index(&self, trip_id: &str) -> Option<usize> {
        self.trips.iter().position(|t| t.trip_id == trip_id)
    }

    /// Stop times of one trip, in stop-sequence order.
    pub fn stop_times_of(&self, trip: usize) -> &[StopTime] {
        let t = trip as u32;
        let lo = self.stop_times.partition_point(|s| s.trip < t);
        let hi = self.stop_times.partition_point(|s| s.trip <= t);
        &self.stop_times[lo..hi]
    }
}

/// Limits that keep a damaged or hostile zip from exhausting memory or disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZipLimits {
    pub max_entries: usize,
    /// Largest uncompressed size of one member.
    pub max_entry_bytes: u64,
    /// Largest uncompressed size of all members together.
    pub max_total_bytes: u64,
    /// Largest uncompressed-to-compressed ratio for a member at least
    /// `ratio_min_bytes` long. Text compresses about 5 to 20 times; a zip
    /// bomb compresses about 1,000 times.
    pub max_ratio: u64,
    pub ratio_min_bytes: u64,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            max_entries: 10_000,
            max_entry_bytes: 4 << 30,
            max_total_bytes: 16 << 30,
            max_ratio: 200,
            ratio_min_bytes: 1 << 20,
        }
    }
}

/// True when a zip member name could point outside the archive.
fn unsafe_name(name: &str) -> bool {
    name.starts_with('/')
        || name.starts_with('\\')
        || name.contains(':')
        || name.contains('\0')
        || name.split(['/', '\\']).any(|c| c == "..")
}

/// Stops reading past a member's declared size.
struct Limited<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n as u64 > self.left {
            return Err(std::io::Error::other(
                "the member is larger than the zip directory says",
            ));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

const REQUIRED: [&str; 5] = [
    "agency.txt",
    "stops.txt",
    "routes.txt",
    "trips.txt",
    "stop_times.txt",
];
const OPTIONAL: [&str; 4] = [
    "calendar.txt",
    "calendar_dates.txt",
    "frequencies.txt",
    "feed_info.txt",
];
const MAX_PROBLEMS_PER_FILE: usize = 20;

struct Problems {
    list: Vec<Problem>,
    counts: BTreeMap<String, u64>,
}

impl Problems {
    fn add(&mut self, file: &str, line: u64, message: String) {
        let c = self.counts.entry(file.to_string()).or_default();
        *c += 1;
        if *c as usize <= MAX_PROBLEMS_PER_FILE {
            self.list.push(Problem {
                file: file.to_string(),
                line,
                message,
            });
        }
    }
}

/// One CSV row with columns found by name.
struct Row<'a> {
    rec: &'a csv::StringRecord,
    cols: &'a BTreeMap<String, usize>,
}

impl Row<'_> {
    /// The trimmed field, or `None` when absent or empty.
    fn get(&self, name: &str) -> Option<&str> {
        let i = *self.cols.get(name)?;
        self.rec.get(i).map(str::trim).filter(|s| !s.is_empty())
    }
    fn req(&self, name: &str) -> std::result::Result<&str, String> {
        self.get(name).ok_or_else(|| format!("{name} is empty"))
    }
    fn num<T: std::str::FromStr>(&self, name: &str) -> std::result::Result<Option<T>, String> {
        match self.get(name) {
            None => Ok(None),
            Some(s) => s
                .parse()
                .map(Some)
                .map_err(|_| format!("{name} {s:?} is not a valid number")),
        }
    }
}

/// An open GTFS zip with its member layout checked.
struct GtfsZip<R: Read + Seek> {
    zip: zip::ZipArchive<R>,
    /// Lowercase file name to member name.
    members: BTreeMap<String, String>,
    sizes: BTreeMap<String, u64>,
    names: Vec<String>,
    label: String,
}

impl<R: Read + Seek> GtfsZip<R> {
    fn open(reader: R, label: &str, limits: &ZipLimits, problems: &mut Problems) -> Result<Self> {
        let err = |m: String| DataError::parse(label, m);
        let mut zip = zip::ZipArchive::new(reader)
            .map_err(|e| err(format!("not a readable zip file: {e}")))?;
        if zip.len() > limits.max_entries {
            return Err(err(format!(
                "the zip has {} members, more than the {} allowed",
                zip.len(),
                limits.max_entries
            )));
        }
        let mut names = Vec::new();
        let mut sizes = BTreeMap::new();
        let mut total = 0u64;
        for i in 0..zip.len() {
            let f = zip
                .by_index_raw(i)
                .map_err(|e| err(format!("member {i} cannot be read: {e}")))?;
            let name = f
                .name()
                .map_err(|e| err(format!("member {i} has an unreadable name: {e}")))?
                .to_string();
            if unsafe_name(&name) {
                return Err(err(format!(
                    "the zip has a member named {name:?}, which points outside the archive; the \
                     feed was not read"
                )));
            }
            let (size, packed) = (f.size(), f.compressed_size());
            if size > limits.max_entry_bytes {
                return Err(err(format!(
                    "member {name} expands to {size} bytes, more than the {} allowed",
                    limits.max_entry_bytes
                )));
            }
            if size >= limits.ratio_min_bytes && size > packed.saturating_mul(limits.max_ratio) {
                return Err(err(format!(
                    "member {name} expands from {packed} to {size} bytes, more than {} times; \
                     the feed was not read",
                    limits.max_ratio
                )));
            }
            total = total.saturating_add(size);
            sizes.insert(name.clone(), size);
            names.push(name);
        }
        if total > limits.max_total_bytes {
            return Err(err(format!(
                "the zip expands to {total} bytes, more than the {} allowed",
                limits.max_total_bytes
            )));
        }
        // GTFS files sit at the root. Some publishers put them in one folder;
        // that is accepted with a note.
        let mut members = BTreeMap::new();
        let mut prefix = String::new();
        let at_root = names.iter().any(|n| n.eq_ignore_ascii_case("stops.txt"));
        if !at_root {
            let dirs: BTreeSet<String> = names
                .iter()
                .filter(|n| n.to_ascii_lowercase().ends_with("/stops.txt"))
                .map(|n| n[..n.len() - "stops.txt".len()].to_string())
                .collect();
            if dirs.len() == 1 {
                prefix = dirs.into_iter().next().expect("one");
                problems.add(
                    "(zip)",
                    0,
                    format!(
                        "the GTFS files are in the folder {prefix:?} instead of the zip's root"
                    ),
                );
            }
        }
        for n in &names {
            if let Some(rest) = n.strip_prefix(&prefix)
                && !rest.contains('/')
                && !rest.is_empty()
            {
                members.insert(rest.to_ascii_lowercase(), n.clone());
            }
        }
        Ok(Self {
            zip,
            members,
            sizes,
            names,
            label: label.to_string(),
        })
    }

    fn has(&self, file: &str) -> bool {
        self.members.contains_key(file)
    }

    /// Reads one table, calling `row` for each record. Rows that `row`
    /// rejects are counted as problems.
    fn table(
        &mut self,
        file: &str,
        problems: &mut Problems,
        mut row: impl FnMut(&Row<'_>) -> std::result::Result<(), String>,
    ) -> Result<()> {
        let Some(member) = self.members.get(file).cloned() else {
            return Ok(());
        };
        let size = self.sizes.get(&member).copied().unwrap_or(0);
        let label = format!("{} {file}", self.label);
        let f = self
            .zip
            .by_name(&member)
            .map_err(|e| DataError::parse(&label, e.to_string()))?;
        let limited = Limited {
            inner: f,
            left: size,
        };
        let mut rd = csv::ReaderBuilder::new()
            .flexible(true)
            .has_headers(true)
            .from_reader(BufReader::with_capacity(1 << 16, limited));
        let headers = match rd.headers() {
            Ok(h) => h.clone(),
            Err(e) => {
                problems.add(file, 1, format!("the header cannot be read: {e}"));
                return Ok(());
            }
        };
        let cols: BTreeMap<String, usize> = headers
            .iter()
            .enumerate()
            .map(|(i, h)| {
                (
                    h.trim().trim_start_matches('\u{feff}').trim().to_string(),
                    i,
                )
            })
            .collect();
        let mut rec = csv::StringRecord::new();
        loop {
            match rd.read_record(&mut rec) {
                Ok(false) => break,
                Ok(true) => {
                    let line = rec.position().map(|p| p.line()).unwrap_or(0);
                    if rec.iter().all(|f| f.trim().is_empty()) {
                        continue;
                    }
                    if let Err(m) = row(&Row {
                        rec: &rec,
                        cols: &cols,
                    }) {
                        problems.add(file, line, m);
                    }
                }
                Err(e) => {
                    if let csv::ErrorKind::Io(io) = e.kind() {
                        return Err(DataError::parse(&label, io.to_string()));
                    }
                    let line = e.position().map(|p| p.line()).unwrap_or(0);
                    problems.add(file, line, format!("the row cannot be read: {e}"));
                }
            }
        }
        Ok(())
    }
}

/// Reads a GTFS zip from a file.
pub fn read_gtfs_zip(path: &Path, limits: &ZipLimits) -> Result<GtfsFeed> {
    let f = File::open(path).map_err(|e| DataError::io(path, &e))?;
    read_gtfs(BufReader::new(f), &path.display().to_string(), limits)
}

/// Reads a GTFS feed from a zip. Fails when the zip is unreadable or unsafe,
/// or a required file is missing; otherwise skips and counts bad rows.
pub fn read_gtfs<R: Read + Seek>(reader: R, label: &str, limits: &ZipLimits) -> Result<GtfsFeed> {
    let mut problems = Problems {
        list: Vec::new(),
        counts: BTreeMap::new(),
    };
    let mut z = GtfsZip::open(reader, label, limits, &mut problems)?;
    let missing: Vec<&str> = REQUIRED.iter().copied().filter(|f| !z.has(f)).collect();
    if !missing.is_empty() {
        return Err(DataError::parse(
            label,
            format!("required GTFS file(s) missing: {}", missing.join(", ")),
        ));
    }
    if !z.has("calendar.txt") && !z.has("calendar_dates.txt") {
        return Err(DataError::parse(
            label,
            "the feed has neither calendar.txt nor calendar_dates.txt, so its service days are unknown",
        ));
    }
    let optional_missing: Vec<String> = OPTIONAL
        .iter()
        .filter(|f| !z.has(f))
        .map(|f| f.to_string())
        .collect();

    let mut agencies = Vec::new();
    z.table("agency.txt", &mut problems, |r| {
        agencies.push(Agency {
            agency_id: r.get("agency_id").map(str::to_string),
            name: r.req("agency_name")?.to_string(),
            url: r.get("agency_url").unwrap_or("").to_string(),
            timezone: r.get("agency_timezone").unwrap_or("").to_string(),
        });
        Ok(())
    })?;

    let mut stops = Vec::new();
    let mut stop_ix: BTreeMap<String, u32> = BTreeMap::new();
    z.table("stops.txt", &mut problems, |r| {
        let id = r.req("stop_id")?.to_string();
        if stop_ix.contains_key(&id) {
            return Err(format!("stop_id {id:?} appears twice"));
        }
        let location_type: u8 = r.num("location_type")?.unwrap_or(0);
        let lat: Option<f64> = r.num("stop_lat")?;
        let lon: Option<f64> = r.num("stop_lon")?;
        if let (Some(a), Some(o)) = (lat, lon)
            && !((-90.0..=90.0).contains(&a) && (-180.0..=180.0).contains(&o))
        {
            return Err(format!(
                "stop {id:?} has coordinates out of range ({a}, {o})"
            ));
        }
        if location_type <= 2 && (lat.is_none() || lon.is_none()) {
            return Err(format!("stop {id:?} has no coordinates"));
        }
        stop_ix.insert(id.clone(), stops.len() as u32);
        stops.push(Stop {
            stop_id: id,
            name: r.get("stop_name").unwrap_or("").to_string(),
            lat,
            lon,
            location_type,
            parent_station: r.get("parent_station").map(str::to_string),
            zone_id: r.get("zone_id").map(str::to_string),
            timezone: r.get("stop_timezone").map(str::to_string),
        });
        Ok(())
    })?;

    let mut routes = Vec::new();
    let mut route_ix: BTreeMap<String, u32> = BTreeMap::new();
    z.table("routes.txt", &mut problems, |r| {
        let id = r.req("route_id")?.to_string();
        if route_ix.contains_key(&id) {
            return Err(format!("route_id {id:?} appears twice"));
        }
        let route_type: u16 = r.num("route_type")?.ok_or("route_type is empty")?;
        route_ix.insert(id.clone(), routes.len() as u32);
        routes.push(Route {
            route_id: id,
            agency_id: r.get("agency_id").map(str::to_string),
            short_name: r.get("route_short_name").unwrap_or("").to_string(),
            long_name: r.get("route_long_name").unwrap_or("").to_string(),
            route_type,
        });
        Ok(())
    })?;

    let mut trips = Vec::new();
    let mut trip_ix: BTreeMap<String, u32> = BTreeMap::new();
    z.table("trips.txt", &mut problems, |r| {
        let id = r.req("trip_id")?.to_string();
        if trip_ix.contains_key(&id) {
            return Err(format!("trip_id {id:?} appears twice"));
        }
        let rid = r.req("route_id")?;
        let route = *route_ix
            .get(rid)
            .ok_or_else(|| format!("route_id {rid:?} is not in routes.txt"))?;
        trip_ix.insert(id.clone(), trips.len() as u32);
        trips.push(Trip {
            trip_id: id,
            route,
            service_id: r.req("service_id")?.to_string(),
            direction_id: r.num("direction_id")?,
            headsign: r.get("trip_headsign").unwrap_or("").to_string(),
            shape_id: r.get("shape_id").map(str::to_string),
            block_id: r.get("block_id").map(str::to_string),
        });
        Ok(())
    })?;

    let mut stop_times = Vec::new();
    let mut flex_stop_time_rows = 0u64;
    z.table("stop_times.txt", &mut problems, |r| {
        if r.get("stop_id").is_none()
            && (r.get("location_id").is_some() || r.get("location_group_id").is_some())
        {
            flex_stop_time_rows += 1;
            return Ok(());
        }
        let tid = r.req("trip_id")?;
        let trip = *trip_ix
            .get(tid)
            .ok_or_else(|| format!("trip_id {tid:?} is not in trips.txt"))?;
        let sid = r.req("stop_id")?;
        let stop = *stop_ix
            .get(sid)
            .ok_or_else(|| format!("stop_id {sid:?} is not in stops.txt"))?;
        let time = |name: &str| -> std::result::Result<Option<u32>, String> {
            match r.get(name) {
                None => Ok(None),
                Some(s) => parse_gtfs_time(s)
                    .map(Some)
                    .ok_or_else(|| format!("{name} {s:?} is not a GTFS time")),
            }
        };
        stop_times.push(StopTime {
            trip,
            stop,
            stop_sequence: r.num("stop_sequence")?.ok_or("stop_sequence is empty")?,
            arrival: time("arrival_time")?,
            departure: time("departure_time")?,
            pickup_type: r.num("pickup_type")?.unwrap_or(0),
            drop_off_type: r.num("drop_off_type")?.unwrap_or(0),
            timepoint: r.num("timepoint")?,
        });
        Ok(())
    })?;
    stop_times.sort_by_key(|s| (s.trip, s.stop_sequence));

    let mut calendars = Vec::new();
    z.table("calendar.txt", &mut problems, |r| {
        let mut days = [false; 7];
        for (i, d) in [
            "monday",
            "tuesday",
            "wednesday",
            "thursday",
            "friday",
            "saturday",
            "sunday",
        ]
        .iter()
        .enumerate()
        {
            days[i] = match r.get(d) {
                Some("1") => true,
                Some("0") => false,
                other => return Err(format!("{d} is {other:?}, not 0 or 1")),
            };
        }
        let date = |name: &str| {
            let s = r.req(name)?;
            GtfsDate::parse(s).ok_or_else(|| format!("{name} {s:?} is not a date"))
        };
        calendars.push(Calendar {
            service_id: r.req("service_id")?.to_string(),
            days,
            start: date("start_date")?,
            end: date("end_date")?,
        });
        Ok(())
    })?;

    let mut calendar_dates = Vec::new();
    z.table("calendar_dates.txt", &mut problems, |r| {
        let s = r.req("date")?;
        let date = GtfsDate::parse(s).ok_or_else(|| format!("date {s:?} is not a date"))?;
        let exception_type: u8 = r.num("exception_type")?.ok_or("exception_type is empty")?;
        if !(exception_type == 1 || exception_type == 2) {
            return Err(format!("exception_type {exception_type} is not 1 or 2"));
        }
        calendar_dates.push(CalendarDate {
            service_id: r.req("service_id")?.to_string(),
            date,
            exception_type,
        });
        Ok(())
    })?;

    let mut frequencies = Vec::new();
    z.table("frequencies.txt", &mut problems, |r| {
        let tid = r.req("trip_id")?;
        let trip = *trip_ix
            .get(tid)
            .ok_or_else(|| format!("trip_id {tid:?} is not in trips.txt"))?;
        let t = |name: &str| {
            let s = r.req(name)?;
            parse_gtfs_time(s).ok_or_else(|| format!("{name} {s:?} is not a GTFS time"))
        };
        let headway_secs: u32 = r.num("headway_secs")?.ok_or("headway_secs is empty")?;
        if headway_secs == 0 {
            return Err("headway_secs is 0".into());
        }
        frequencies.push(Frequency {
            trip,
            start: t("start_time")?,
            end: t("end_time")?,
            headway_secs,
            exact_times: r.get("exact_times") == Some("1"),
        });
        Ok(())
    })?;

    let mut fare_attributes = Vec::new();
    z.table("fare_attributes.txt", &mut problems, |r| {
        let price: f64 = r.num("price")?.ok_or("price is empty")?;
        if !(price.is_finite() && price >= 0.0) {
            return Err(format!("price {price} is not a non-negative number"));
        }
        // GTFS defines 0, 1, 2, and empty. Some feeds publish a larger
        // count; the row is kept so the fare's price is not lost.
        let transfers: Option<u8> = r.num("transfers")?;
        fare_attributes.push(FareAttribute {
            fare_id: r.req("fare_id")?.to_string(),
            price,
            currency_type: r.req("currency_type")?.to_string(),
            payment_method: r.num("payment_method")?.unwrap_or(0),
            transfers,
            agency_id: r.get("agency_id").map(str::to_string),
            transfer_duration: r.num("transfer_duration")?,
        });
        Ok(())
    })?;

    let mut fare_rules = Vec::new();
    z.table("fare_rules.txt", &mut problems, |r| {
        fare_rules.push(FareRule {
            fare_id: r.req("fare_id")?.to_string(),
            route_id: r.get("route_id").map(str::to_string),
            origin_id: r.get("origin_id").map(str::to_string),
            destination_id: r.get("destination_id").map(str::to_string),
            contains_id: r.get("contains_id").map(str::to_string),
        });
        Ok(())
    })?;

    let mut feed_info = None;
    z.table("feed_info.txt", &mut problems, |r| {
        if feed_info.is_some() {
            return Err("feed_info.txt has more than one row; the first is used".into());
        }
        let date = |name: &str| -> std::result::Result<Option<GtfsDate>, String> {
            match r.get(name) {
                None => Ok(None),
                Some(s) => GtfsDate::parse(s)
                    .map(Some)
                    .ok_or_else(|| format!("{name} {s:?} is not a date")),
            }
        };
        feed_info = Some(FeedInfo {
            publisher_name: r.get("feed_publisher_name").unwrap_or("").to_string(),
            publisher_url: r.get("feed_publisher_url").unwrap_or("").to_string(),
            lang: r.get("feed_lang").unwrap_or("").to_string(),
            version: r.get("feed_version").map(str::to_string),
            start: date("feed_start_date")?,
            end: date("feed_end_date")?,
            license: r.get("feed_license").map(str::to_string),
            contact_email: r.get("feed_contact_email").map(str::to_string),
        });
        Ok(())
    })?;

    let mut list = problems.list;
    list.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
    Ok(GtfsFeed {
        files: z.names,
        optional_missing,
        agencies,
        routes,
        stops,
        trips,
        stop_times,
        calendars,
        calendar_dates,
        frequencies,
        fare_attributes,
        fare_rules,
        feed_info,
        problems: list,
        skipped_rows: problems.counts.into_iter().collect(),
        flex_stop_time_rows,
    })
}

// ---------------------------------------------------------------- summary

/// Plain-language name of a GTFS route type.
pub fn route_type_label(t: u16) -> &'static str {
    match t {
        0 => "tram, streetcar, or light rail",
        1 => "subway or metro",
        2 => "rail",
        3 => "bus",
        4 => "ferry",
        5 => "cable tram",
        6 => "aerial lift",
        7 => "funicular",
        11 => "trolleybus",
        12 => "monorail",
        100..=199 => "rail (extended type)",
        200..=299 => "coach (extended type)",
        400..=499 => "urban rail (extended type)",
        700..=799 => "bus (extended type)",
        900..=999 => "tram (extended type)",
        1000..=1099 => "water transport (extended type)",
        1300..=1399 => "aerial lift (extended type)",
        1500..=1599 => "taxi (extended type)",
        _ => "other",
    }
}

/// How the typical weekday is chosen.
pub const TYPICAL_WEEKDAY_RULE: &str = "the Tuesday, Wednesday, or Thursday within the feed's \
     validity window with the most scheduled trips (the earliest such date on a tie)";

/// What the app shows a planner about one feed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedSummary {
    pub agency_names: Vec<String>,
    pub routes: usize,
    /// (route type, label, routes), sorted by type.
    pub routes_by_type: Vec<(u16, String, usize)>,
    /// Stops and platforms (location type 0).
    pub stops: usize,
    pub stops_in_counties: usize,
    pub stops_in_buffer: usize,
    pub trips: usize,
    pub stop_times: usize,
    pub validity_start: Option<GtfsDate>,
    pub validity_end: Option<GtfsDate>,
    /// Where the validity window came from.
    pub validity_source: String,
    pub today: GtfsDate,
    /// Whether the validity window includes `today`.
    pub covers_today: Option<bool>,
    pub typical_weekday: Option<GtfsDate>,
    /// Always [`TYPICAL_WEEKDAY_RULE`].
    pub typical_weekday_rule: String,
    /// Trips (rows of trips.txt) running on the typical weekday.
    pub weekday_trips: usize,
    /// Extra departures that frequencies.txt implies on that day.
    pub weekday_frequency_departures: u64,
    /// Earliest and latest time on that day, seconds since the start of the
    /// service day.
    pub weekday_first: Option<u32>,
    pub weekday_last: Option<u32>,
    /// Rows skipped while reading, all files.
    pub skipped_rows: u64,
    /// Demand-responsive (GTFS-Flex) stop-time rows not read.
    pub flex_stop_time_rows: u64,
}

/// Which services run on which dates.
struct ServiceDays<'a> {
    calendars: BTreeMap<&'a str, Vec<&'a Calendar>>,
    exceptions: BTreeMap<(&'a str, GtfsDate), u8>,
}

impl<'a> ServiceDays<'a> {
    fn new(f: &'a GtfsFeed) -> Self {
        let mut calendars: BTreeMap<&str, Vec<&Calendar>> = BTreeMap::new();
        for c in &f.calendars {
            calendars.entry(c.service_id.as_str()).or_default().push(c);
        }
        let exceptions = f
            .calendar_dates
            .iter()
            .map(|d| ((d.service_id.as_str(), d.date), d.exception_type))
            .collect();
        Self {
            calendars,
            exceptions,
        }
    }

    fn runs(&self, service: &str, date: GtfsDate) -> bool {
        match self.exceptions.get(&(service, date)) {
            Some(1) => return true,
            Some(_) => return false,
            None => {}
        }
        let wd = date.weekday();
        self.calendars.get(service).is_some_and(|cs| {
            cs.iter()
                .any(|c| c.start <= date && date <= c.end && c.days[wd])
        })
    }
}

/// Summarizes a feed for the region. `counties` has no buffer; `buffered`
/// has the region's buffer.
pub fn summarize(
    f: &GtfsFeed,
    counties: &RegionShape,
    buffered: &RegionShape,
    today: GtfsDate,
) -> FeedSummary {
    let mut by_type: BTreeMap<u16, usize> = BTreeMap::new();
    for r in &f.routes {
        *by_type.entry(r.route_type).or_default() += 1;
    }
    let platforms: Vec<&Stop> = f.stops.iter().filter(|s| s.location_type == 0).collect();
    let inside = |shape: &RegionShape| {
        platforms
            .iter()
            .filter(|s| s.lonlat().is_some_and(|p| shape.contains(p)))
            .count()
    };

    // Validity window.
    let fi = f.feed_info.as_ref();
    let (start, end, source) = match (fi.and_then(|i| i.start), fi.and_then(|i| i.end)) {
        (Some(s), Some(e)) => (
            Some(s),
            Some(e),
            "feed_start_date and feed_end_date in feed_info.txt".to_string(),
        ),
        _ => {
            let dates = f.calendars.iter().flat_map(|c| [c.start, c.end]).chain(
                f.calendar_dates
                    .iter()
                    .filter(|d| d.exception_type == 1)
                    .map(|d| d.date),
            );
            let (mut lo, mut hi): (Option<GtfsDate>, Option<GtfsDate>) = (None, None);
            for d in dates {
                lo = Some(lo.map_or(d, |x| x.min(d)));
                hi = Some(hi.map_or(d, |x| x.max(d)));
            }
            (
                lo,
                hi,
                "the earliest and latest service dates in calendar.txt and calendar_dates.txt \
                 (feed_info.txt gives no dates)"
                    .to_string(),
            )
        }
    };
    let covers_today = match (start, end) {
        (Some(s), Some(e)) => Some(s <= today && today <= e),
        _ => None,
    };

    // Trips per service, and each trip's first and last time.
    let mut per_service: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, t) in f.trips.iter().enumerate() {
        per_service
            .entry(t.service_id.as_str())
            .or_default()
            .push(i);
    }
    let days = ServiceDays::new(f);
    let mut best: Option<(GtfsDate, usize)> = None;
    if let (Some(s), Some(e)) = (start, end) {
        // Bounded so a feed claiming centuries of service stays quick.
        let last = e.days().min(s.days() + 3 * 366);
        for z in s.days()..=last {
            let d = GtfsDate::from_days(z);
            if !(1..=3).contains(&d.weekday()) {
                continue;
            }
            let n: usize = per_service
                .iter()
                .filter(|(svc, _)| days.runs(svc, d))
                .map(|(_, v)| v.len())
                .sum();
            if n > 0 && best.is_none_or(|(_, b)| n > b) {
                best = Some((d, n));
            }
        }
    }
    let (mut weekday_first, mut weekday_last, mut freq_deps) = (None::<u32>, None::<u32>, 0u64);
    if let Some((d, _)) = best {
        let mut first = vec![None::<u32>; f.trips.len()];
        let mut last = vec![None::<u32>; f.trips.len()];
        for st in &f.stop_times {
            let t = st.trip as usize;
            for v in [st.arrival, st.departure].into_iter().flatten() {
                first[t] = Some(first[t].map_or(v, |x| x.min(v)));
                last[t] = Some(last[t].map_or(v, |x| x.max(v)));
            }
        }
        let mut freq_of: BTreeMap<u32, Vec<&Frequency>> = BTreeMap::new();
        for fr in &f.frequencies {
            freq_of.entry(fr.trip).or_default().push(fr);
        }
        for (i, t) in f.trips.iter().enumerate() {
            if !days.runs(&t.service_id, d) {
                continue;
            }
            let (Some(a), Some(b)) = (first[i], last[i]) else {
                continue;
            };
            let mut lo = a;
            let mut hi = b;
            if let Some(frs) = freq_of.get(&(i as u32)) {
                let run = b - a;
                for fr in frs {
                    let n = if fr.end > fr.start {
                        (fr.end - fr.start).div_ceil(fr.headway_secs) as u64
                    } else {
                        0
                    };
                    freq_deps += n.saturating_sub(1);
                    lo = lo.min(fr.start);
                    hi = hi.max(fr.end.saturating_sub(1).max(fr.start) + run);
                }
            }
            weekday_first = Some(weekday_first.map_or(lo, |x| x.min(lo)));
            weekday_last = Some(weekday_last.map_or(hi, |x| x.max(hi)));
        }
    }

    let mut agency_names: Vec<String> = f.agencies.iter().map(|a| a.name.clone()).collect();
    agency_names.dedup();
    FeedSummary {
        agency_names,
        routes: f.routes.len(),
        routes_by_type: by_type
            .into_iter()
            .map(|(t, n)| (t, route_type_label(t).to_string(), n))
            .collect(),
        stops: platforms.len(),
        stops_in_counties: inside(counties),
        stops_in_buffer: inside(buffered),
        trips: f.trips.len(),
        stop_times: f.stop_times.len(),
        validity_start: start,
        validity_end: end,
        validity_source: source,
        today,
        covers_today,
        typical_weekday: best.map(|b| b.0),
        typical_weekday_rule: TYPICAL_WEEKDAY_RULE.to_string(),
        weekday_trips: best.map(|b| b.1).unwrap_or(0),
        weekday_frequency_departures: freq_deps,
        weekday_first,
        weekday_last,
        skipped_rows: f.skipped_rows.iter().map(|(_, n)| n).sum(),
        flex_stop_time_rows: f.flex_stop_time_rows,
    }
}

// ------------------------------------------------- inactive catalog feeds

/// Two stops this close, in meters, count as one place when deciding whether
/// an active feed already covers a feed the catalog marks inactive.
pub const SAME_STOP_M: f64 = 150.0;

/// An inactive feed is taken as replaced when active feeds serve at least
/// this share of its stops.
pub const COVERED_STOP_SHARE: f64 = 0.5;

/// Whether a feed the Mobility Database catalog marks inactive or deprecated
/// should be used anyway. `Ok` gives the reason to use it, `Err` the reason
/// to leave it out.
///
/// The catalog's status describes the catalog's link to the publisher, not
/// the service: a feed can be marked inactive while the agency still runs
/// the schedule in it, and dropping it leaves that agency's riders with no
/// transit (Nevada County, California had transit access in 4 of 80 zones
/// for that reason). So an inactive feed is used when its own validity
/// window (`validity`, as [`FeedSummary`] gives it) covers `today`, the date
/// the data were retrieved, and no active feed already kept covers the same
/// agency (by name) or at least [`COVERED_STOP_SHARE`] of its stops (within
/// [`SAME_STOP_M`]). Otherwise it is left out. The two limits are this
/// program's choices.
pub fn inactive_feed_decision(
    feed: &GtfsFeed,
    validity: (Option<GtfsDate>, Option<GtfsDate>),
    today: GtfsDate,
    active: &[(&str, &GtfsFeed)],
) -> std::result::Result<String, String> {
    let (start, end) = match validity {
        (Some(s), Some(e)) => (s, e),
        _ => return Err("it gives no dates of service".into()),
    };
    if !(start <= today && today <= end) {
        return Err(format!(
            "its service dates, {} to {}, do not include {}",
            start.iso(),
            end.iso(),
            today.iso()
        ));
    }
    let cov = feed_coverage(feed, active);
    if let Some(why) = cov.why_replaced("active") {
        return Err(why);
    }
    Ok(format!(
        "its service dates, {} to {}, include {}, and no active feed carries its agency or \
         serves half of its stops ({} of {} are within {SAME_STOP_M:.0} m of an active \
         feed's stop)",
        start.iso(),
        end.iso(),
        today.iso(),
        cov.stops_covered,
        cov.stops
    ))
}

/// How much of one feed other feeds already carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedCoverage {
    /// (feed ID, agency name) of the first other feed with an agency of the
    /// same name, ignoring case.
    pub same_agency: Option<(String, String)>,
    /// The feed's stops within [`SAME_STOP_M`] of a stop of another feed.
    pub stops_covered: usize,
    /// The feed's stops (location type 0, with coordinates).
    pub stops: usize,
}

impl FeedCoverage {
    /// Whether the other feeds stand in for the feed: one carries the same
    /// agency, or together they serve at least [`COVERED_STOP_SHARE`] of
    /// its stops.
    pub fn replaces(&self) -> bool {
        self.same_agency.is_some()
            || (self.stops > 0
                && self.stops_covered as f64 >= COVERED_STOP_SHARE * self.stops as f64)
    }

    /// Why the other feeds stand in for the feed, with `kind` naming them
    /// ("current", "active"); `None` when they do not.
    pub fn why_replaced(&self, kind: &str) -> Option<String> {
        if let Some((id, shown)) = &self.same_agency {
            return Some(format!("{kind} feed {id} carries the same agency, {shown}"));
        }
        self.replaces().then(|| {
            format!(
                "{kind} feeds serve {} of its {} stops (within {SAME_STOP_M:.0} m)",
                self.stops_covered, self.stops
            )
        })
    }
}

/// Compares `feed` with `others` (feed ID, feed), in the order given: the
/// first with an agency of the same name, and how many of `feed`'s stops
/// have a stop of another feed within [`SAME_STOP_M`].
pub fn feed_coverage(feed: &GtfsFeed, others: &[(&str, &GtfsFeed)]) -> FeedCoverage {
    let names = |f: &GtfsFeed| -> Vec<String> {
        f.agencies
            .iter()
            .map(|a| a.name.trim().to_lowercase())
            .filter(|n| !n.is_empty())
            .collect()
    };
    let mine = names(feed);
    let mut same_agency = None;
    for (id, f) in others {
        if let Some(n) = names(f).iter().find(|n| mine.contains(n)) {
            let shown = feed
                .agencies
                .iter()
                .map(|a| a.name.trim())
                .find(|a| a.to_lowercase() == *n)
                .unwrap_or(n);
            same_agency = Some((id.to_string(), shown.to_string()));
            break;
        }
    }
    // Stops of the other feeds on a grid of cells wider than SAME_STOP_M
    // (0.002 degrees of latitude is 222 m; 0.004 of longitude is 157 m at
    // 69 degrees north).
    let cell = |p: LonLat| {
        (
            (p.lat / 0.002).floor() as i64,
            (p.lon / 0.004).floor() as i64,
        )
    };
    let mut grid: BTreeMap<(i64, i64), Vec<LonLat>> = BTreeMap::new();
    for (_, f) in others {
        for p in f.stops.iter().filter_map(|s| s.lonlat()) {
            grid.entry(cell(p)).or_default().push(p);
        }
    }
    let stops: Vec<LonLat> = feed
        .stops
        .iter()
        .filter(|s| s.location_type == 0)
        .filter_map(|s| s.lonlat())
        .collect();
    let stops_covered = stops
        .iter()
        .filter(|&&p| {
            let (cy, cx) = cell(p);
            (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    grid.get(&(cy + dy, cx + dx)).is_some_and(|v| {
                        v.iter()
                            .any(|&q| crate::geo::haversine_m(p, q) <= SAME_STOP_M)
                    })
                })
            })
        })
        .count();
    FeedCoverage {
        same_agency,
        stops_covered,
        stops: stops.len(),
    }
}

// ------------------------------------------------------------ expired feeds

/// An expired feed stands in for its agency for this many calendar months
/// after its last day of service. The limit is the project owner's decision
/// of 2026-11-16: a schedule up to two years old describes an agency that
/// still runs better than no transit at all, and an older one is not
/// trusted.
pub const EXPIRED_FEED_MONTHS: u32 = 24;

/// What to do with a feed whose last day of service is before the date the
/// schedules are wanted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpiredFeedUse {
    /// No other feed carries its agency or half of its stops, and it ended
    /// within [`EXPIRED_FEED_MONTHS`]: its last weeks of service are used.
    Use,
    /// Another feed carries its agency or at least half of its stops, so it
    /// is left out and nothing is lost.
    Replaced,
    /// It ended more than [`EXPIRED_FEED_MONTHS`] before the reference
    /// date and nothing replaces it: left out, and its agency is not
    /// modeled.
    TooOld,
}

/// The rule for a feed whose last day of service, `ended`, is before
/// `reference` (the date the data were retrieved). `coverage` compares the
/// feed with the feeds that do run. A feed that is replaced is left out
/// whatever its age, so the planner is warned only when service is missing.
pub fn expired_feed_decision(
    ended: GtfsDate,
    reference: GtfsDate,
    coverage: &FeedCoverage,
) -> ExpiredFeedUse {
    if coverage.replaces() {
        ExpiredFeedUse::Replaced
    } else if ended < reference.months_before(EXPIRED_FEED_MONTHS) {
        ExpiredFeedUse::TooOld
    } else {
        ExpiredFeedUse::Use
    }
}

// ---------------------------------------------------------------- session

/// Settings for [`DataSession::transit_feeds`].
#[derive(Clone, Debug)]
pub struct GtfsOptions {
    /// Buffer around the counties, in meters, for matching and for the stop
    /// test.
    pub buffer_m: f64,
    /// Download a feed again when the cached copy was retrieved longer ago
    /// than this (default 7 days). Offline mode uses any cached copy.
    pub max_age: Option<Duration>,
    /// Use every feed the catalog marks inactive or deprecated. When false
    /// (the default) such a feed is still read, and used only when
    /// [`inactive_feed_decision`] says so.
    pub include_inactive: bool,
    /// The date "today" for the validity check; UTC today when `None`.
    pub today: Option<GtfsDate>,
    pub limits: ZipLimits,
}

impl Default for GtfsOptions {
    fn default() -> Self {
        Self {
            buffer_m: DEFAULT_BUFFER_M,
            max_age: Some(Duration::from_secs(7 * 24 * 3600)),
            include_inactive: false,
            today: None,
            limits: ZipLimits::default(),
        }
    }
}

/// What happened to a feed the catalog listed for the region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedOutcome {
    /// Downloaded, read, and at least one stop is in the buffered region.
    /// This includes an expired feed that stands in for an agency with no
    /// current feed (see [`expired_feed_decision`]).
    Kept,
    /// Downloaded and read, but no stop is in the buffered region.
    NoStopsInRegion,
    /// The catalog says the feed needs an account or key; not downloaded.
    NeedsAuthentication,
    /// Not used because it is not current. Either the catalog marks it
    /// inactive or deprecated and an active feed covers it, its dates start
    /// after the retrieval date, or no copy could be read; or its last day
    /// of service is before the retrieval date and another feed replaces it
    /// or it ended more than [`EXPIRED_FEED_MONTHS`] months earlier.
    NotCurrent,
    /// The catalog gives no download URL.
    NoDownloadUrl,
    /// No bounding box in the catalog, so it could not be matched; listed
    /// because the catalog places it in one of the region's states.
    NoBoundingBox,
    /// Downloaded but not a readable GTFS feed.
    Unreadable,
    /// The download failed.
    DownloadFailed,
}

/// One feed the catalog listed, and what happened to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedCandidate {
    pub entry: CatalogEntry,
    pub outcome: FeedOutcome,
    /// Why, in plain language.
    pub reason: String,
}

/// A kept feed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitFeed {
    pub entry: CatalogEntry,
    pub feed: GtfsFeed,
    pub summary: FeedSummary,
    /// The terms to display: what the catalog and feed_info state, or
    /// [`TERMS_NOT_STATED`].
    pub terms: String,
    /// The feed's vintage: its version and validity dates.
    pub vintage: String,
    pub cache_path: String,
    pub retrieved_utc: String,
}

/// Transit feeds for a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitFeeds {
    pub catalog_url: String,
    pub catalog_retrieved_utc: String,
    /// Always [`MOBILITY_CATALOG_TERMS`].
    pub catalog_terms: String,
    pub catalog_rows: usize,
    pub us_feeds: usize,
    pub us_feeds_without_bbox: usize,
    pub buffer_m: f64,
    /// Every feed considered, by catalog ID.
    pub candidates: Vec<FeedCandidate>,
    /// Kept feeds, by catalog ID.
    pub feeds: Vec<TransitFeed>,
}

impl TransitFeeds {
    pub fn feed(&self, id: &str) -> Option<&TransitFeed> {
        self.feeds.iter().find(|f| f.entry.id == id)
    }
    pub fn candidate(&self, id: &str) -> Option<&FeedCandidate> {
        self.candidates.iter().find(|c| c.entry.id == id)
    }
}

/// The terms to display for a feed.
pub fn feed_terms(entry: &CatalogEntry, info: Option<&FeedInfo>) -> String {
    let mut parts = Vec::new();
    let catalog = entry.license_url.trim();
    if !catalog.is_empty() {
        parts.push(format!(
            "license named in the Mobility Database catalog: {catalog}"
        ));
    }
    if let Some(l) = info
        .and_then(|i| i.license.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("feed_license in the feed's feed_info.txt: {l}"));
    }
    if parts.is_empty() {
        TERMS_NOT_STATED.to_string()
    } else {
        parts.join("; ")
    }
}

fn feed_vintage(f: &GtfsFeed) -> (String, String) {
    let fi = f.feed_info.as_ref();
    let ver = fi.and_then(|i| i.version.clone());
    let span = |a: Option<GtfsDate>, b: Option<GtfsDate>| match (a, b) {
        (Some(a), Some(b)) => Some(format!("{} to {}", a.iso(), b.iso())),
        _ => None,
    };
    if let Some(s) = span(fi.and_then(|i| i.start), fi.and_then(|i| i.end)) {
        let v = match ver {
            Some(v) => format!("version {v}, valid {s}"),
            None => format!("valid {s}"),
        };
        return (
            v,
            "feed_version, feed_start_date, and feed_end_date in feed_info.txt".into(),
        );
    }
    let dates: Vec<GtfsDate> = f
        .calendars
        .iter()
        .flat_map(|c| [c.start, c.end])
        .chain(f.calendar_dates.iter().map(|d| d.date))
        .collect();
    let (lo, hi) = (dates.iter().min().copied(), dates.iter().max().copied());
    let s = span(lo, hi).unwrap_or_else(|| "no service dates".into());
    let v = match ver {
        Some(v) => format!("version {v}, service {s}"),
        None => format!("service {s}"),
    };
    (v, "feed_info.txt gives no validity dates; the span of calendar.txt and calendar_dates.txt is used".into())
}

fn dataset_slug(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// A feed that was read and whose last day of service is before the
/// retrieval date, waiting to be judged against the feeds that run.
struct ExpiredRead<'a> {
    entry: &'a CatalogEntry,
    /// ", and the catalog marks this feed inactive", or empty for a feed the
    /// catalog lists as current.
    status: String,
    feed: GtfsFeed,
    summary: FeedSummary,
    cache_path: String,
    retrieved_utc: String,
    /// The last day any service runs.
    ended: GtfsDate,
}

/// Result of getting one feed file.
enum Got {
    File(Box<CachedFile>),
    Missing(MissingItem),
    Failed(String),
}

impl DataSession {
    /// Transit feeds for a region, using its TIGER/Line county polygons
    /// (newest year).
    pub fn transit_feeds(&mut self, region: &Region, opts: &GtfsOptions) -> Result<TransitFeeds> {
        let counties = self.tiger_boundaries(TigerLayer::County, region, YearChoice::Latest)?;
        self.transit_feeds_in(region, &counties, opts)
    }

    /// As [`DataSession::transit_feeds`], with county polygons supplied.
    pub fn transit_feeds_in(
        &mut self,
        region: &Region,
        counties: &Boundaries,
        opts: &GtfsOptions,
    ) -> Result<TransitFeeds> {
        let polygon = RegionShape::from_boundaries(counties, 0.0)?;
        let buffered = RegionShape::from_boundaries(counties, opts.buffer_m)?;
        let today = opts.today.unwrap_or_else(GtfsDate::today_utc);
        let cat = self.catalog_text(
            MOBILITY_CATALOG_URL,
            "Mobility Database feed catalog",
            Expect::Data,
            "mobilitydatabase-catalog",
            SnapshotMeta {
                title: "Mobility Database catalog of transit feeds (feeds_v2.csv)".into(),
                publisher: MOBILITY_PUBLISHER.into(),
                license: MOBILITY_CATALOG_TERMS.into(),
                attribution:
                    "Feed list from the Mobility Database (MobilityData), accessed {accessed}."
                        .into(),
                vintage: String::new(),
                vintage_method: "the catalog as retrieved; re-read after the session's index age \
                                 (24 hours by default)"
                    .into(),
            },
        )?;
        let (entries, rows) = parse_mobility_catalog(&cat.text)?;
        let states: Vec<&str> = region.states().iter().map(|s| s.name()).collect();
        let m = match_catalog(&entries, &buffered.buffered_bbox(), &states);

        let mut candidates = Vec::new();
        let mut feeds = Vec::new();
        let mut missing = Vec::new();
        let mut expired: Vec<ExpiredRead<'_>> = Vec::new();
        // Current feeds first, so a feed the catalog marks inactive can be
        // judged against them.
        let is_current = |e: &CatalogEntry| {
            matches!(e.status.as_str(), "active" | "future" | "development" | "")
        };
        let ordered = m
            .matched
            .iter()
            .filter(|e| is_current(e))
            .chain(m.matched.iter().filter(|e| !is_current(e)));
        for e in ordered {
            let current = is_current(e);
            // An inactive feed is read and used only if nothing current
            // covers it.
            let on_trial = !current && !opts.include_inactive;
            let marked = || {
                let mut r = format!("the catalog marks this feed {}", e.status);
                if !e.redirect_id.is_empty() {
                    r.push_str(&format!(" (replaced by {})", e.redirect_id));
                }
                r
            };
            let (outcome, reason) = if e.authentication_type != 0 {
                let how = if e.authentication_type == 1 {
                    "an API key"
                } else {
                    "an HTTP header with a key"
                };
                (
                    FeedOutcome::NeedsAuthentication,
                    format!(
                        "the catalog says this feed needs {how} (details: {}); it was not downloaded",
                        if e.authentication_info.is_empty() {
                            "none given"
                        } else {
                            &e.authentication_info
                        }
                    ),
                )
            } else if e.download_url().is_none() {
                (
                    FeedOutcome::NoDownloadUrl,
                    "the catalog gives no download URL".into(),
                )
            } else {
                match self.gtfs_file(e, opts) {
                    Got::Missing(_) if on_trial => (
                        FeedOutcome::NotCurrent,
                        format!(
                            "{}, and no copy is in the cache, so it could not be checked for use",
                            marked()
                        ),
                    ),
                    Got::Missing(item) => {
                        missing.push(item);
                        continue;
                    }
                    Got::Failed(why) if on_trial => (
                        FeedOutcome::NotCurrent,
                        format!("{}, and it could not be downloaded ({why})", marked()),
                    ),
                    Got::Failed(why) => (FeedOutcome::DownloadFailed, why),
                    Got::File(cf) => match read_gtfs_zip(&cf.path, &opts.limits) {
                        Err(err) => (
                            FeedOutcome::Unreadable,
                            format!("the file is not a readable GTFS feed: {err}"),
                        ),
                        Ok(feed) => {
                            let s = summarize(&feed, &polygon, &buffered, today);
                            // The last day any service runs, when it is
                            // before the retrieval date.
                            let ended = feed.service_span().map(|x| x.1).filter(|d| *d < today);
                            if s.stops_in_buffer == 0 {
                                (
                                    FeedOutcome::NoStopsInRegion,
                                    format!(
                                        "none of its {} stops lies in the region or within {:.1} km of it",
                                        s.stops,
                                        opts.buffer_m / 1000.0
                                    ),
                                )
                            } else if let Some(ended) = ended {
                                // Judged after every feed that runs is
                                // known, whatever the catalog says of it.
                                expired.push(ExpiredRead {
                                    entry: e,
                                    status: if current {
                                        String::new()
                                    } else {
                                        format!(", and {}", marked())
                                    },
                                    feed,
                                    summary: s,
                                    cache_path: cf.record.cache_path.clone(),
                                    retrieved_utc: cf.record.retrieved_utc.clone(),
                                    ended,
                                });
                                continue;
                            } else {
                                let trial = on_trial.then(|| {
                                    let active: Vec<(&str, &GtfsFeed)> = feeds
                                        .iter()
                                        .filter(|f: &&TransitFeed| is_current(&f.entry))
                                        .map(|f| (f.entry.id.as_str(), &f.feed))
                                        .collect();
                                    inactive_feed_decision(
                                        &feed,
                                        (s.validity_start, s.validity_end),
                                        today,
                                        &active,
                                    )
                                });
                                match trial {
                                    Some(Err(why)) => (
                                        FeedOutcome::NotCurrent,
                                        format!("{}, and {why}", marked()),
                                    ),
                                    trial => {
                                        let warning = trial.and_then(|t| t.ok()).map(|why| {
                                            format!(
                                                "GTFS feed {} ({}) is used although {}: {why}. Check \
                                                 with the agency that this schedule is still run.",
                                                e.id,
                                                e.provider,
                                                marked()
                                            )
                                        });
                                        let (kept, reason) = self.keep_feed(
                                            e,
                                            feed,
                                            s,
                                            (
                                                cf.record.cache_path.clone(),
                                                cf.record.retrieved_utc.clone(),
                                            ),
                                            today,
                                            warning,
                                        );
                                        feeds.push(kept);
                                        (FeedOutcome::Kept, reason)
                                    }
                                }
                            }
                        }
                    },
                }
            };
            if outcome != FeedOutcome::Kept {
                let sev = match outcome {
                    FeedOutcome::DownloadFailed | FeedOutcome::Unreadable => Severity::Warning,
                    _ => Severity::Info,
                };
                self.add_notice(
                    &format!("gtfs-{}", dataset_slug(&e.id)),
                    sev,
                    format!("Transit feed {} was not used: {reason}.", e.label()),
                );
            }
            candidates.push(FeedCandidate {
                entry: e.clone(),
                outcome,
                reason,
            });
        }
        if !missing.is_empty() {
            return Err(DataError::MissingFromCache { items: missing });
        }
        // Feeds whose last day of service is before the retrieval date, the
        // most recent first (a tie keeps the order read: feeds the catalog
        // lists as current, then the others, each in catalog order). Each is
        // judged against the feeds in service on the retrieval date and then
        // against the expired feeds already taken, so an agency gets its
        // most recent schedule once. A kept feed that starts later does not
        // count as a replacement here: the transit skims decide that once
        // the service day is known.
        expired.sort_by_key(|x| std::cmp::Reverse(x.ended));
        let mut taken: Vec<String> = Vec::new();
        for x in expired {
            let e = x.entry;
            let ds = format!("gtfs-{}", dataset_slug(&e.id));
            let (cov, later) = {
                let pairs = |want_taken: bool| -> Vec<(&str, &GtfsFeed)> {
                    feeds
                        .iter()
                        .filter(|f: &&TransitFeed| taken.contains(&f.entry.id) == want_taken)
                        .filter(|f| {
                            want_taken || f.feed.service_span().is_some_and(|s| s.0 <= today)
                        })
                        .map(|f| (f.entry.id.as_str(), &f.feed))
                        .collect()
                };
                (
                    feed_coverage(&x.feed, &pairs(false)),
                    feed_coverage(&x.feed, &pairs(true)),
                )
            };
            let ended = format!("its last day of service is {}", x.ended.iso());
            let uncovered = format!(
                "No current feed carries its agency or serves half of its stops ({} of {} are \
                 within {SAME_STOP_M:.0} m of a current feed's stop)",
                cov.stops_covered, cov.stops
            );
            let replaced = cov
                .why_replaced("current")
                .or_else(|| later.why_replaced("more recent expired"));
            let decision = if replaced.is_some() {
                ExpiredFeedUse::Replaced
            } else {
                expired_feed_decision(x.ended, today, &cov)
            };
            let (outcome, reason) = match decision {
                ExpiredFeedUse::Replaced => {
                    let why = replaced.unwrap_or_else(|| "another feed replaces it".into());
                    let reason = format!("{ended}, before {}{}, and {why}", today.iso(), x.status);
                    self.add_notice(
                        &ds,
                        Severity::Info,
                        format!("Transit feed {} was not used: {reason}.", e.label()),
                    );
                    (FeedOutcome::NotCurrent, reason)
                }
                ExpiredFeedUse::TooOld => {
                    let names = if x.summary.agency_names.is_empty() {
                        e.provider.clone()
                    } else {
                        x.summary.agency_names.join(", ")
                    };
                    let reason = format!(
                        "{ended}, more than {EXPIRED_FEED_MONTHS} months before {}{}. {uncovered}, \
                         so {names} is not modeled. If it still runs, its service is missing",
                        today.iso(),
                        x.status
                    );
                    self.add_notice(
                        &ds,
                        Severity::Warning,
                        format!("Transit feed {} was not used: {reason}.", e.label()),
                    );
                    (FeedOutcome::NotCurrent, reason)
                }
                ExpiredFeedUse::Use => {
                    let warning = format!(
                        "GTFS feed {} ({}) is used although its schedule has expired: {ended}, \
                         before {}{}. {uncovered}, so the transit skims use its last four weeks of \
                         service. Its routes and times may be out of date. Check with the agency \
                         for its current schedule.",
                        e.id,
                        e.provider,
                        today.iso(),
                        x.status
                    );
                    let (kept, reason) = self.keep_feed(
                        e,
                        x.feed,
                        x.summary,
                        (x.cache_path, x.retrieved_utc),
                        today,
                        Some(warning),
                    );
                    taken.push(e.id.clone());
                    feeds.push(kept);
                    (FeedOutcome::Kept, reason)
                }
            };
            candidates.push(FeedCandidate {
                entry: e.clone(),
                outcome,
                reason,
            });
        }
        for e in &m.unlocated_in_states {
            let reason = format!(
                "the catalog lists it in {} but gives no bounding box, so it could not be matched to the region",
                e.subdivision
            );
            self.add_notice(
                "mobilitydatabase-catalog",
                Severity::Info,
                format!("Transit feed {} was not checked: {reason}.", e.label()),
            );
            candidates.push(FeedCandidate {
                entry: e.clone(),
                outcome: FeedOutcome::NoBoundingBox,
                reason,
            });
        }
        candidates.sort_by(|a, b| a.entry.id.cmp(&b.entry.id));
        // Kept feeds in the catalog's order, wherever an inactive one was
        // judged.
        let place = |id: &str| m.matched.iter().position(|e| e.id == id);
        feeds.sort_by_key(|f| place(&f.entry.id));
        if m.us_without_bbox > 0 {
            self.add_notice(
                "mobilitydatabase-catalog",
                Severity::Info,
                format!(
                    "{} of {} US GTFS feeds in the catalog have no bounding box and cannot be \
                     matched to a region by location.",
                    m.us_without_bbox, m.us_feeds
                ),
            );
        }
        Ok(TransitFeeds {
            catalog_url: MOBILITY_CATALOG_URL.into(),
            catalog_retrieved_utc: cat.retrieved_utc,
            catalog_terms: MOBILITY_CATALOG_TERMS.into(),
            catalog_rows: rows,
            us_feeds: m.us_feeds,
            us_feeds_without_bbox: m.us_without_bbox,
            buffer_m: opts.buffer_m,
            candidates,
            feeds,
        })
    }

    /// Records a kept feed and its notices. `warning` says why a feed that
    /// would not normally be used is used; with one, the plain notice that
    /// the feed's dates do not include `today` is left out, because the
    /// warning already says so. `cached` is the feed file's cache path and
    /// retrieval time. Returns the feed and the reason it was kept.
    fn keep_feed(
        &mut self,
        e: &CatalogEntry,
        feed: GtfsFeed,
        s: FeedSummary,
        cached: (String, String),
        today: GtfsDate,
        warning: Option<String>,
    ) -> (TransitFeed, String) {
        let ds = format!("gtfs-{}", dataset_slug(&e.id));
        let label = format!("GTFS feed {}", e.id);
        let (vintage, _) = feed_vintage(&feed);
        let terms = feed_terms(e, feed.feed_info.as_ref());
        let reason = format!(
            "{} of its {} stops lie in the buffered region ({} inside the counties)",
            s.stops_in_buffer, s.stops, s.stops_in_counties
        );
        let warned = warning.is_some();
        if let Some(w) = warning {
            self.add_notice(&ds, Severity::Warning, w);
        }
        if s.skipped_rows > 0 {
            self.add_notice(
                &ds,
                Severity::Warning,
                format!(
                    "{label} ({}): {} malformed row(s) were skipped.",
                    e.provider, s.skipped_rows
                ),
            );
        }
        if s.flex_stop_time_rows > 0 {
            self.add_notice(
                &ds,
                Severity::Info,
                format!(
                    "{label} ({}): {} stop-time row(s) describe demand-responsive (GTFS-Flex) service by zone or stop group; only fixed stops are read, so that service is not in the model.",
                    e.provider, s.flex_stop_time_rows
                ),
            );
        }
        if s.covers_today == Some(false) && !warned {
            self.add_notice(
                &ds,
                Severity::Warning,
                format!(
                    "{label} ({}) is valid {} to {}, which does not include {}.",
                    e.provider,
                    s.validity_start.map(|d| d.iso()).unwrap_or_default(),
                    s.validity_end.map(|d| d.iso()).unwrap_or_default(),
                    today.iso()
                ),
            );
        }
        let (cache_path, retrieved_utc) = cached;
        (
            TransitFeed {
                entry: e.clone(),
                summary: s,
                feed,
                terms,
                vintage,
                cache_path,
                retrieved_utc,
            },
            reason,
        )
    }

    /// The feed's zip: a cached copy if recent enough (any age offline), else
    /// a download. A failed download is reported, not raised, so one broken
    /// feed does not stop the others.
    fn gtfs_file(&mut self, e: &CatalogEntry, opts: &GtfsOptions) -> Got {
        let ds = format!("gtfs-{}", dataset_slug(&e.id));
        let url = e.download_url().unwrap_or_default().to_string();
        let (snaps, bad) = self.snapshots(&ds, ".zip");
        for b in bad {
            self.add_notice(
                &ds,
                Severity::Info,
                format!("A cached feed was not used: {b}"),
            );
        }
        if let Some(newest) = snaps.into_iter().next() {
            let fresh = match opts.max_age {
                None => true,
                Some(m) => age_secs(&newest.record.retrieved_utc)
                    .is_some_and(|a| a >= 0 && (a as u64) <= m.as_secs()),
            };
            if fresh || self.mode() == NetworkMode::Offline {
                let mut cf = newest;
                // Terms may have changed in the catalog since the download.
                let info = read_gtfs_zip(&cf.path, &opts.limits).ok();
                cf.record.license = feed_terms(e, info.as_ref().and_then(|f| f.feed_info.as_ref()));
                return Got::File(Box::new(self.reuse_snapshot(cf)));
            }
        }
        if self.mode() == NetworkMode::Offline {
            return Got::Missing(MissingItem {
                what: format!("GTFS feed {}", e.label()),
                url,
                cache_path: format!("{ds}/<retrieval time>/gtfs.zip"),
                reason: None,
            });
        }
        let incoming = match self.incoming_path(&ds, "gtfs.zip") {
            Ok(p) => p,
            Err(err) => return Got::Failed(err.to_string()),
        };
        let label = format!("transit feed, {}", e.provider);
        let info = match self
            .fetcher
            .download_to_file(&url, false, Expect::Data, &label, &incoming)
        {
            Ok(i) => i,
            Err(DataError::Cancelled) => return Got::Failed("the download was cancelled".into()),
            Err(err) => return Got::Failed(format!("the download failed: {err}")),
        };
        let parsed = read_gtfs_zip(&incoming, &opts.limits);
        let (vintage, method) = match &parsed {
            Ok(f) => feed_vintage(f),
            Err(_) => (
                "unknown (the file could not be read)".to_string(),
                "the file is not a readable GTFS feed".to_string(),
            ),
        };
        let terms = feed_terms(e, parsed.as_ref().ok().and_then(|f| f.feed_info.as_ref()));
        let now = utc::now_rfc3339();
        let result = self.commit_snapshot(
            &incoming,
            &info,
            &ds,
            &stamp_of(&now),
            "gtfs.zip",
            &url,
            SnapshotMeta {
                title: format!("GTFS schedule feed: {}", e.label()),
                publisher: e.provider.clone(),
                license: terms,
                attribution: format!(
                    "Transit schedule data from {} (GTFS), via the Mobility Database feed {}, accessed {{accessed}}.",
                    e.provider, e.id
                ),
                vintage,
                vintage_method: method,
            },
            None,
            Vec::new(),
        );
        match result {
            Ok(cf) => Got::File(Box::new(cf)),
            Err(err) => Got::Failed(err.to_string()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// Builds a zip in memory from (name, contents) pairs.
    pub(crate) fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in files {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(body).unwrap();
        }
        zw.finish().unwrap().into_inner()
    }

    const AGENCY: &[u8] = b"agency_id,agency_name,agency_url,agency_timezone\n\
        A1,\"Test Transit, Inc.\",https://t.test,America/New_York\n";
    // Stop S1 in the test county; S2 500 m east (in the 1 km buffer); S3 far away.
    const STOPS: &[u8] =
        b"\xef\xbb\xbfstop_id,stop_name,stop_lat,stop_lon,location_type,parent_station\n\
        S1,Main St,44.5,-73.1,0,\n\
        S2,East,44.5,-72.9937,,\n\
        S3,Far,40.0,-80.0,0,\n\
        ST,Station,44.51,-73.1,1,\n";
    const ROUTES: &[u8] = b"route_id,agency_id,route_short_name,route_long_name,route_type\n\
        R1,A1,1,Main,3\n\
        R2,A1,F,Ferry,4\n";
    const TRIPS: &[u8] = b"route_id,service_id,trip_id,trip_headsign,direction_id\n\
        R1,WK,T1,Downtown,0\n\
        R1,WK,T2,Downtown,0\n\
        R2,SAT,T3,Island,1\n\
        R1,WK,T4,Frequent,0\n";
    // T2 runs past midnight; one row has a bad time (malformed).
    const STOP_TIMES: &[u8] = b"trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
        T1,06:00:00,06:00:00,S1,1\n\
        T1,,,S2,2\n\
        T1,06:20:00,06:21:00,S3,3\n\
        T2,23:50:00,23:50:00,S1,1\n\
        T2,25:10:00,25:10:00,S2,2\n\
        T2,26:1x:00,26:10:00,S3,3\n\
        T3,10:00:00,10:00:00,S1,1\n\
        T3,10:30:00,10:30:00,S2,2\n\
        T4,07:00:00,07:00:00,S1,1\n\
        T4,07:10:00,07:10:00,S2,2\n";
    const CALENDAR: &[u8] = b"service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
        WK,1,1,1,1,1,0,0,20261101,20261130\n\
        SAT,0,0,0,0,0,1,0,20261101,20261130\n";
    // No WK service on Tuesday 2026-11-03, so Wednesday the 4th is the
    // first Tuesday-to-Thursday date with all three weekday trips.
    const CALENDAR_DATES: &[u8] = b"service_id,date,exception_type\n\
        WK,20261103,2\n";
    const FREQ: &[u8] = b"trip_id,start_time,end_time,headway_secs,exact_times\n\
        T4,07:00:00,09:00:00,1200,1\n";
    const FEED_INFO: &[u8] = b"feed_publisher_name,feed_publisher_url,feed_lang,feed_version,feed_start_date,feed_end_date,feed_license\n\
        Pub,https://p.test,en,v42,20261101,20261130,CC BY 4.0\n";

    pub(crate) fn full_feed() -> Vec<u8> {
        zip_of(&[
            ("agency.txt", AGENCY),
            ("stops.txt", STOPS),
            ("routes.txt", ROUTES),
            ("trips.txt", TRIPS),
            ("stop_times.txt", STOP_TIMES),
            ("calendar.txt", CALENDAR),
            ("calendar_dates.txt", CALENDAR_DATES),
            ("frequencies.txt", FREQ),
            ("feed_info.txt", FEED_INFO),
        ])
    }

    fn read(bytes: &[u8]) -> Result<GtfsFeed> {
        read_gtfs(
            std::io::Cursor::new(bytes.to_vec()),
            "test feed",
            &ZipLimits::default(),
        )
    }

    fn shapes(buffer: f64) -> (RegionShape, RegionShape) {
        let rings = crate::osm::tests::county_rings();
        (
            RegionShape::new(&rings, 0.0).unwrap(),
            RegionShape::new(&rings, buffer).unwrap(),
        )
    }

    #[test]
    fn times_and_dates() {
        assert_eq!(parse_gtfs_time("06:00:00"), Some(21_600));
        assert_eq!(parse_gtfs_time("6:00:00"), Some(21_600));
        assert_eq!(parse_gtfs_time(" 25:10:00 "), Some(90_600));
        assert_eq!(parse_gtfs_time("48:00:00"), Some(172_800));
        assert_eq!(parse_gtfs_time("26:1x:00"), None);
        assert_eq!(parse_gtfs_time("12:60:00"), None);
        assert_eq!(parse_gtfs_time("12:00"), None);
        assert_eq!(format_gtfs_time(90_600), "25:10:00");
        assert_eq!(GtfsDate::parse("20261103").unwrap().weekday(), 1, "Tuesday");
        assert_eq!(
            GtfsDate::parse("19700101").unwrap().weekday(),
            3,
            "Thursday"
        );
        assert!(GtfsDate::parse("20260230").is_none());
        assert!(GtfsDate::parse("2026-11-03").is_none());
        assert_eq!(GtfsDate(20261103).iso(), "2026-11-03");
    }

    #[test]
    fn parses_full_feed_with_late_times_and_a_bad_row() {
        let f = read(&full_feed()).unwrap();
        assert_eq!(f.agencies[0].name, "Test Transit, Inc.");
        assert_eq!(f.stops.len(), 4);
        assert_eq!(f.stops[0].stop_id, "S1", "BOM stripped from the header");
        assert_eq!(f.stops[1].location_type, 0, "empty location_type means 0");
        assert_eq!(f.routes.len(), 2);
        assert_eq!(f.trips.len(), 4);
        // The bad row was skipped and counted with its line number.
        assert_eq!(f.stop_times.len(), 9);
        assert_eq!(f.skipped_rows, vec![("stop_times.txt".to_string(), 1)]);
        assert_eq!(f.problems[0].line, 7);
        assert!(
            f.problems[0].message.contains("26:1x:00"),
            "{:?}",
            f.problems
        );
        // Times past midnight are kept, not wrapped.
        let t2 = f.trip_index("T2").unwrap();
        let st = f.stop_times_of(t2);
        assert_eq!(st.len(), 2);
        assert_eq!(st[1].arrival, Some(25 * 3600 + 600));
        // Empty times between timepoints stay empty.
        let t1 = f.trip_index("T1").unwrap();
        assert_eq!(f.stop_times_of(t1)[1].arrival, None);
        let fi = f.feed_info.as_ref().unwrap();
        assert_eq!(fi.version.as_deref(), Some("v42"));
        assert_eq!(fi.license.as_deref(), Some("CC BY 4.0"));
        assert!(f.optional_missing.is_empty());
    }

    #[test]
    fn an_inactive_feed_is_used_only_when_current_and_not_covered() {
        // The test feed: agency "Test Transit, Inc.", stops S1, S2, S3,
        // service 2026-11-01 to 2026-11-30.
        let feed = read(&zip_of(&[
            ("agency.txt", AGENCY),
            ("stops.txt", STOPS),
            ("routes.txt", ROUTES),
            ("trips.txt", TRIPS),
            ("stop_times.txt", STOP_TIMES),
            ("calendar.txt", CALENDAR),
        ]))
        .unwrap();
        let dates = (Some(GtfsDate(20261101)), Some(GtfsDate(20261130)));
        let today = GtfsDate(20261115);
        // Nothing else serves the area: used.
        let why = inactive_feed_decision(&feed, dates, today, &[]).unwrap();
        assert!(why.contains("include 2026-11-15"), "{why}");
        // Its dates do not cover the retrieval date: left out.
        let why = inactive_feed_decision(&feed, dates, GtfsDate(20270115), &[]).unwrap_err();
        assert!(why.contains("do not include 2027-01-15"), "{why}");
        assert!(inactive_feed_decision(&feed, (None, None), today, &[]).is_err());
        // An active feed with the same agency name: left out.
        let why = inactive_feed_decision(&feed, dates, today, &[("mdb-1", &feed)]).unwrap_err();
        assert!(
            why.contains("active feed mdb-1 carries the same agency"),
            "{why}"
        );
        // Another agency at two of the three stops (S1, and S2 moved 100 m):
        // left out, because active feeds serve half of its stops.
        let other = |stops: &[u8]| {
            read(&zip_of(&[
                (
                    "agency.txt",
                    b"agency_id,agency_name,agency_url,agency_timezone\nA1,Other Bus,https://o.test,America/New_York\n",
                ),
                ("stops.txt", stops),
                ("routes.txt", ROUTES),
                ("trips.txt", TRIPS),
                ("stop_times.txt", STOP_TIMES),
                ("calendar.txt", CALENDAR),
            ]))
            .unwrap()
        };
        let near = other(
            b"stop_id,stop_name,stop_lat,stop_lon\nS1,a,44.5,-73.1\nS2,b,44.5009,-72.9937\nS3,c,41.0,-81.0\n",
        );
        let why = inactive_feed_decision(&feed, dates, today, &[("mdb-2", &near)]).unwrap_err();
        assert!(why.contains("active feeds serve 2 of its 3 stops"), "{why}");
        // Another agency somewhere else: used.
        let far = other(
            b"stop_id,stop_name,stop_lat,stop_lon\nS1,a,45.5,-73.1\nS2,b,45.5,-72.9937\nS3,c,41.0,-81.0\n",
        );
        let why = inactive_feed_decision(&feed, dates, today, &[("mdb-3", &far)]).unwrap();
        assert!(why.contains("0 of 3 are within 150 m"), "{why}");
    }

    #[test]
    fn reads_fares_v1_and_stop_zones() {
        let stops =
            b"stop_id,stop_name,stop_lat,stop_lon,zone_id\nS1,A,44.5,-73.1,Z1\nS2,B,44.5,-73.0,\n";
        let fa =
            b"fare_id,price,currency_type,payment_method,transfers,transfer_duration,agency_id\n\
            F1,2.00,USD,0,,5400,A1\n\
            F2,1.50,USD,1,0,,\n\
            F3,-1,USD,0,,,\n\
            F4,1,USD,0,3,,\n";
        let fr = b"fare_id,route_id,origin_id,destination_id,contains_id\nF1,R1,,,\nF2,,Z1,Z2,\n";
        let z = zip_of(&[
            ("agency.txt", AGENCY),
            ("stops.txt", stops),
            ("routes.txt", ROUTES),
            ("trips.txt", TRIPS),
            ("stop_times.txt", STOP_TIMES),
            ("calendar.txt", CALENDAR),
            ("fare_attributes.txt", fa),
            ("fare_rules.txt", fr),
        ]);
        let f = read(&z).unwrap();
        assert_eq!(f.stops[0].zone_id.as_deref(), Some("Z1"));
        assert_eq!(f.stops[1].zone_id, None);
        assert_eq!(f.fare_attributes.len(), 3, "{:?}", f.problems);
        let a = &f.fare_attributes[0];
        assert_eq!(
            (
                a.fare_id.as_str(),
                a.price,
                a.transfers,
                a.transfer_duration
            ),
            ("F1", 2.0, None, Some(5400))
        );
        assert_eq!(a.agency_id.as_deref(), Some("A1"));
        assert_eq!(f.fare_attributes[1].transfers, Some(0));
        assert_eq!(f.fare_attributes[1].payment_method, 1);
        // The negative price is a skipped row. The transfers value of 3 is
        // outside GTFS's 0, 1, 2, but the fare and its price are kept.
        assert!(
            f.skipped_rows
                .contains(&("fare_attributes.txt".to_string(), 1))
        );
        assert_eq!(
            (
                f.fare_attributes[2].fare_id.as_str(),
                f.fare_attributes[2].transfers
            ),
            ("F4", Some(3))
        );
        assert_eq!(f.fare_rules.len(), 2);
        assert_eq!(f.fare_rules[0].route_id.as_deref(), Some("R1"));
        assert_eq!(f.fare_rules[1].origin_id.as_deref(), Some("Z1"));
        assert_eq!(f.fare_rules[1].destination_id.as_deref(), Some("Z2"));
        assert_eq!(f.fare_rules[1].contains_id, None);
    }

    #[test]
    fn summary_for_the_planner() {
        let f = read(&full_feed()).unwrap();
        let (c, b) = shapes(1_000.0);
        let s = summarize(&f, &c, &b, GtfsDate(20261114));
        assert_eq!(s.agency_names, vec!["Test Transit, Inc."]);
        assert_eq!(
            s.routes_by_type,
            vec![(3, "bus".to_string(), 1), (4, "ferry".to_string(), 1)]
        );
        assert_eq!(s.stops, 3, "the station is not counted as a stop");
        assert_eq!((s.stops_in_counties, s.stops_in_buffer), (1, 2));
        assert_eq!(s.validity_start, Some(GtfsDate(20261101)));
        assert_eq!(s.covers_today, Some(true));
        // Tuesday 2026-11-03 has no weekday service; Wednesday the 4th is
        // the first Tuesday-to-Thursday date with all three weekday trips.
        assert_eq!(s.typical_weekday, Some(GtfsDate(20261104)));
        assert_eq!(s.weekday_trips, 3);
        // T4 runs every 20 minutes from 07:00 to 09:00: 6 departures, 5 extra.
        assert_eq!(s.weekday_frequency_departures, 5);
        assert_eq!(s.weekday_first, Some(6 * 3600));
        assert_eq!(s.weekday_last, Some(25 * 3600 + 600));
        assert_eq!(s.skipped_rows, 1);
        let s2 = summarize(&f, &c, &b, GtfsDate(20261201));
        assert_eq!(s2.covers_today, Some(false));
    }

    #[test]
    fn calendar_dates_only_feed_and_missing_optional_files() {
        let cal_dates = b"service_id,date,exception_type\nD,20261110,1\nD,20261111,1\nD,20261112,1\nE,20261112,1\n";
        let trips = b"route_id,service_id,trip_id\nR1,D,T1\nR1,E,T2\n";
        // The last row serves a GTFS-Flex zone: counted, not read, not malformed.
        let st = b"trip_id,arrival_time,departure_time,stop_id,stop_sequence,location_id\nT1,08:00:00,08:00:00,S1,1,\nT2,09:00:00,09:00:00,S1,1,\nT2,,,,2,zone_9\n";
        let z = zip_of(&[
            ("agency.txt", AGENCY),
            ("stops.txt", STOPS),
            ("routes.txt", ROUTES),
            ("trips.txt", trips),
            ("stop_times.txt", st),
            ("calendar_dates.txt", cal_dates),
        ]);
        let f = read(&z).unwrap();
        assert_eq!(
            f.optional_missing,
            vec!["calendar.txt", "frequencies.txt", "feed_info.txt"]
        );
        assert!(f.calendars.is_empty() && f.feed_info.is_none());
        assert_eq!(f.flex_stop_time_rows, 1);
        assert!(f.skipped_rows.is_empty(), "{:?}", f.problems);
        assert_eq!(f.stop_times.len(), 2);
        let (c, b) = shapes(1_000.0);
        let s = summarize(&f, &c, &b, GtfsDate(20261111));
        assert!(s.validity_source.contains("calendar_dates.txt"));
        assert_eq!(
            (s.validity_start, s.validity_end),
            (Some(GtfsDate(20261110)), Some(GtfsDate(20261112)))
        );
        // Thursday the 12th has both services.
        assert_eq!(s.typical_weekday, Some(GtfsDate(20261112)));
        assert_eq!(s.weekday_trips, 2);
    }

    #[test]
    fn refuses_unsafe_or_incomplete_zips() {
        // Path traversal.
        let z = zip_of(&[("agency.txt", AGENCY), ("../evil.txt", b"x")]);
        let e = read(&z).unwrap_err().to_string();
        assert!(e.contains("points outside the archive"), "{e}");
        let z = zip_of(&[("agency.txt", AGENCY), ("C:/evil.txt", b"x")]);
        assert!(read(&z).is_err());
        // Absurd expansion: 4 MB of zeros compress about 1,000 times.
        let zeros = vec![0u8; 4 << 20];
        let e = read(&zip_of(&[
            ("shapes.txt", &zeros[..]),
            ("agency.txt", AGENCY),
        ]))
        .unwrap_err()
        .to_string();
        assert!(e.contains("more than 200 times"), "{e}");
        // A member larger than the per-member limit.
        let small = ZipLimits {
            max_entry_bytes: 100,
            ..ZipLimits::default()
        };
        let e = read_gtfs(std::io::Cursor::new(full_feed()), "t", &small)
            .unwrap_err()
            .to_string();
        assert!(e.contains("more than the 100 allowed"), "{e}");
        // Missing required file.
        let z = zip_of(&[("agency.txt", AGENCY), ("stops.txt", STOPS)]);
        let e = read(&z).unwrap_err().to_string();
        assert!(e.contains("routes.txt, trips.txt, stop_times.txt"), "{e}");
        // Not a zip at all.
        assert!(read(b"<html>not found</html>").is_err());
        // Files in one folder are accepted with a note.
        let z = zip_of(&[
            ("feed/agency.txt", AGENCY),
            ("feed/stops.txt", STOPS),
            ("feed/routes.txt", ROUTES),
            ("feed/trips.txt", TRIPS),
            ("feed/stop_times.txt", STOP_TIMES),
            ("feed/calendar.txt", CALENDAR),
        ]);
        let f = read(&z).unwrap();
        assert_eq!(f.trips.len(), 4);
        assert!(f.problems.iter().any(|p| p.message.contains("folder")));
    }

    const CATALOG: &str = "id,data_type,entity_type,location.country_code,location.subdivision_name,location.municipality,provider,is_official,name,note,feed_contact_email,static_reference,urls.direct_download,urls.authentication_type,urls.authentication_info,urls.api_key_parameter_name,urls.latest,urls.license,location.bounding_box.minimum_latitude,location.bounding_box.maximum_latitude,location.bounding_box.minimum_longitude,location.bounding_box.maximum_longitude,location.bounding_box.extracted_on,status,features,redirect.id,redirect.comment\n\
mdb-1,gtfs,,US,Vermont,Burlington,Local Bus,True,,,,,https://p.test/local.zip,0,,,https://m.test/mdb-1/latest.zip,,44.3,44.7,-73.3,-72.9,2026-01-01,active,Shapes,,\n\
mdb-2,gtfs,,US,California,,National Rail,True,,,,,https://p.test/rail.zip,0,,,https://m.test/mdb-2/latest.zip,https://lic.test/odbl,25.0,55.0,-124.0,-70.0,2026-01-01,active,,,\n\
mdb-3,gtfs,,US,Vermont,,Keyed Feed,True,,,,,https://p.test/k.zip,1,https://p.test/signup,,,,44.0,45.0,-74.0,-72.0,,active,,,\n\
mdb-4,gtfs,,US,Vermont,,Old Feed,True,,,,,https://p.test/o.zip,0,,,https://m.test/mdb-4/latest.zip,,44.0,45.0,-74.0,-72.0,,deprecated,,mdb-1,\n\
mdb-5,gtfs,,US,Ohio,,Elsewhere,True,,,,,https://p.test/e.zip,0,,,,,39.0,40.0,-84.0,-83.0,,active,,,\n\
mdb-6,gtfs,,US,Vermont,,No Box,True,,,,,https://p.test/n.zip,0,,,,,,,,,,active,,,\n\
mdb-7,gtfs_rt,,US,Vermont,,Realtime,True,,,,,https://p.test/rt,0,,,,,44.0,45.0,-74.0,-72.0,,active,,,\n\
mdb-8,gtfs,,CA,Quebec,,Canada,True,,,,,https://p.test/c.zip,0,,,,,44.0,46.0,-74.0,-72.0,,active,,,\n\
mdb-9,gtfs,,US,Vermont,,Far Stops,True,,,,,https://p.test/far.zip,0,,,https://m.test/mdb-9/latest.zip,,40.0,45.0,-81.0,-72.0,,active,,,\n";

    #[test]
    fn catalog_filter() {
        let (entries, rows) = parse_mobility_catalog(CATALOG).unwrap();
        assert_eq!(rows, 9);
        assert_eq!(entries.len(), 8, "the realtime row is not a schedule feed");
        let (_, b) = shapes(1_000.0);
        let m = match_catalog(&entries, &b.buffered_bbox(), &["Vermont"]);
        let ids: Vec<&str> = m.matched.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["mdb-1", "mdb-2", "mdb-3", "mdb-4", "mdb-9"]);
        assert_eq!(m.unlocated_in_states.len(), 1);
        assert_eq!(m.unlocated_in_states[0].id, "mdb-6");
        assert_eq!((m.us_feeds, m.us_without_bbox), (7, 1));
        let e1 = &m.matched[0];
        assert_eq!(e1.download_url(), Some("https://m.test/mdb-1/latest.zip"));
        let e5 = entries.iter().find(|e| e.id == "mdb-5").unwrap();
        assert_eq!(
            e5.download_url(),
            Some("https://p.test/e.zip"),
            "producer URL when no mirror"
        );
        // A changed layout is named.
        let e = parse_mobility_catalog("id,data_type\nx,gtfs\n")
            .unwrap_err()
            .to_string();
        assert!(e.contains("urls.latest"), "{e}");
    }

    #[test]
    fn terms_as_found() {
        let (entries, _) = parse_mobility_catalog(CATALOG).unwrap();
        assert_eq!(feed_terms(&entries[0], None), TERMS_NOT_STATED);
        assert!(feed_terms(&entries[1], None).contains("https://lic.test/odbl"));
        let f = read(&full_feed()).unwrap();
        assert!(feed_terms(&entries[0], f.feed_info.as_ref()).contains("CC BY 4.0"));
        let mut info = f.feed_info.unwrap();
        info.license = Some("   ".to_owned());
        let mut blank = entries[0].clone();
        blank.license_url = "   ".to_owned();
        assert_eq!(feed_terms(&blank, Some(&info)), TERMS_NOT_STATED);
        assert_eq!(
            feed_terms(&entries[1], Some(&info)),
            feed_terms(&entries[1], None)
        );
    }

    const STOPS_FAR: &[u8] = b"stop_id,stop_name,stop_lat,stop_lon\n\
        S1,A,40.0,-80.0\n\
        S2,B,40.1,-80.1\n\
        S3,C,40.2,-80.2\n";

    #[test]
    fn session_lists_every_feed_with_its_outcome() {
        use crate::fetch::tests::{Script, ok};
        use crate::osm::tests::{county_boundaries, test_region};
        use crate::provenance::CacheStatus;
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("gtfs-session");
        let far = zip_of(&[
            ("agency.txt", AGENCY),
            ("stops.txt", STOPS_FAR),
            ("routes.txt", ROUTES),
            ("trips.txt", TRIPS),
            ("stop_times.txt", STOP_TIMES),
            ("calendar.txt", CALENDAR),
        ]);
        let evil = zip_of(&[("agency.txt", AGENCY), ("../../evil.txt", b"x")]);
        // Downloads happen in catalog-ID order, current feeds first (mdb-1,
        // mdb-2, mdb-9), then mdb-4, which the catalog marks inactive and
        // which is read to see whether it should be used anyway.
        let script = Script::new(vec![
            ok(200, vec![], CATALOG.as_bytes()),
            ok(200, vec![], &full_feed()),
            ok(200, vec![], &far),
            ok(200, vec![], &evil),
            ok(200, vec![], &full_feed()),
        ]);
        let (region, bounds) = (test_region(), county_boundaries());
        let opts = GtfsOptions {
            buffer_m: 1_000.0,
            today: Some(GtfsDate(20261114)),
            ..GtfsOptions::default()
        };
        let mut s = session(&script, &root, NetworkMode::Online);
        let t = s.transit_feeds_in(&region, &bounds, &opts).unwrap();
        assert_eq!(s.stats().requests, 5);
        let outcomes: Vec<(&str, FeedOutcome)> = t
            .candidates
            .iter()
            .map(|c| (c.entry.id.as_str(), c.outcome))
            .collect();
        assert_eq!(
            outcomes,
            vec![
                ("mdb-1", FeedOutcome::Kept),
                ("mdb-2", FeedOutcome::NoStopsInRegion),
                ("mdb-3", FeedOutcome::NeedsAuthentication),
                ("mdb-4", FeedOutcome::NotCurrent),
                ("mdb-6", FeedOutcome::NoBoundingBox),
                ("mdb-9", FeedOutcome::Unreadable),
            ]
        );
        assert!(
            t.candidate("mdb-4")
                .unwrap()
                .reason
                .contains("replaced by mdb-1")
        );
        // mdb-4 is a copy of mdb-1's feed, so the active feed covers it.
        assert!(
            t.candidate("mdb-4")
                .unwrap()
                .reason
                .contains("active feed mdb-1 carries the same agency"),
            "{}",
            t.candidate("mdb-4").unwrap().reason
        );
        assert!(
            t.candidate("mdb-9")
                .unwrap()
                .reason
                .contains("outside the archive")
        );
        assert_eq!(t.feeds.len(), 1);
        let f = t.feed("mdb-1").unwrap();
        assert_eq!(f.vintage, "version v42, valid 2026-11-01 to 2026-11-30");
        assert!(f.terms.contains("CC BY 4.0"), "{}", f.terms);
        assert_eq!(f.summary.weekday_trips, 3);
        assert_eq!(
            (t.us_feeds, t.us_feeds_without_bbox, t.catalog_rows),
            (7, 1, 9)
        );

        let l = s.ledger();
        let rec = |id: &str| {
            l.records_for(id)
                .next()
                .unwrap_or_else(|| panic!("no {id}"))
                .clone()
        };
        assert_eq!(
            rec("mobilitydatabase-catalog").license,
            MOBILITY_CATALOG_TERMS
        );
        assert!(rec("gtfs-mdb-1").license.contains("CC BY 4.0"));
        assert_eq!(rec("gtfs-mdb-1").vintage, f.vintage);
        assert!(rec("gtfs-mdb-2").license.contains("https://lic.test/odbl"));
        assert_eq!(rec("gtfs-mdb-9").license, TERMS_NOT_STATED);
        assert!(l.verify(s.cache()).iter().all(|v| v.ok));
        let msgs: Vec<&str> = l.notices.iter().map(|n| n.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("malformed row")), "{msgs:?}");
        assert!(
            msgs.iter().any(|m| m.contains("needs an API key")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| m.contains("1 of 7 US GTFS feeds")),
            "{msgs:?}"
        );

        // A second online run downloads nothing and gives the same answer.
        let mut s2 = session(&script, &root, NetworkMode::Online);
        let t2 = s2.transit_feeds_in(&region, &bounds, &opts).unwrap();
        assert_eq!(s2.stats().requests, 0);
        assert_eq!(t2, t);
        assert!(
            s2.ledger()
                .records
                .iter()
                .all(|r| r.cache_status == CacheStatus::Reused)
        );

        // Offline: the same.
        let mut s3 = session(&script, &root, NetworkMode::Offline);
        assert_eq!(s3.transit_feeds_in(&region, &bounds, &opts).unwrap(), t);

        // Offline with only the catalog cached: every missing current feed
        // is named. The inactive feed is not required.
        let only = temp_dir("gtfs-only-catalog");
        let script = Script::new(vec![ok(200, vec![], CATALOG.as_bytes())]);
        let mut s4 = session(&script, &only, NetworkMode::Online);
        s4.index_text(MOBILITY_CATALOG_URL, "catalog", Expect::Data)
            .unwrap();
        s4.set_mode(NetworkMode::Offline);
        let e = s4.transit_feeds_in(&region, &bounds, &opts).unwrap_err();
        match e {
            DataError::MissingFromCache { items } => {
                let urls: Vec<&str> = items.iter().map(|i| i.url.as_str()).collect();
                assert_eq!(
                    urls,
                    vec![
                        "https://m.test/mdb-1/latest.zip",
                        "https://m.test/mdb-2/latest.zip",
                        "https://m.test/mdb-9/latest.zip"
                    ]
                );
            }
            other => panic!("{other}"),
        }
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&only).ok();
    }

    #[test]
    fn months_before_keeps_the_day_or_the_months_last() {
        assert_eq!(GtfsDate(20261116).months_before(24), GtfsDate(20241116));
        assert_eq!(GtfsDate(20260115).months_before(1), GtfsDate(20251215));
        assert_eq!(GtfsDate(20260331).months_before(1), GtfsDate(20260228));
        assert_eq!(GtfsDate(20240331).months_before(1), GtfsDate(20240229));
        assert_eq!(GtfsDate(20260228).months_before(24), GtfsDate(20240228));
        assert_eq!(GtfsDate(20261231).months_before(0), GtfsDate(20261231));
    }

    #[test]
    fn reads_the_time_zone_of_a_stop() {
        // A national feed publishes on one clock and says where each stop is.
        let stops = b"stop_id,stop_name,stop_lat,stop_lon,stop_timezone\n\
            S1,Truckee,39.33,-120.19,America/Los_Angeles\n\
            S2,Denver,39.75,-105.0, America/Denver \n\
            S3,Unstated,44.5,-73.1,\n";
        let f = read(&zip_of(&[
            ("agency.txt", AGENCY),
            ("stops.txt", stops),
            ("routes.txt", ROUTES),
            ("trips.txt", TRIPS),
            ("stop_times.txt", STOP_TIMES),
            ("calendar.txt", CALENDAR),
        ]))
        .unwrap();
        let zones: Vec<Option<&str>> = f.stops.iter().map(|s| s.timezone.as_deref()).collect();
        assert_eq!(
            zones,
            vec![Some("America/Los_Angeles"), Some("America/Denver"), None]
        );
        // A feed with no stop_timezone column reads as before.
        let f = read(&full_feed()).unwrap();
        assert!(f.stops.iter().all(|s| s.timezone.is_none()));
        assert_eq!(
            f.service_span(),
            Some((GtfsDate(20261101), GtfsDate(20261130)))
        );
    }

    /// A feed of one agency with two stops and one weekday trip, in service
    /// from `start` to `end`.
    fn agency_feed(agency: &str, stops: [(f64, f64); 2], start: u32, end: u32) -> Vec<u8> {
        let agency_txt = format!(
            "agency_id,agency_name,agency_url,agency_timezone\nA1,{agency},https://t.test,America/New_York\n"
        );
        let stops_txt = format!(
            "stop_id,stop_name,stop_lat,stop_lon\nS1,a,{},{}\nS2,b,{},{}\n",
            stops[0].0, stops[0].1, stops[1].0, stops[1].1
        );
        let calendar = format!(
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nWK,1,1,1,1,1,0,0,{start},{end}\n"
        );
        zip_of(&[
            ("agency.txt", agency_txt.as_bytes()),
            ("stops.txt", stops_txt.as_bytes()),
            ("routes.txt", ROUTES),
            ("trips.txt", b"route_id,service_id,trip_id\nR1,WK,T1\n"),
            (
                "stop_times.txt",
                b"trip_id,arrival_time,departure_time,stop_id,stop_sequence\nT1,06:00:00,06:00:00,S1,1\nT1,06:20:00,06:20:00,S2,2\n",
            ),
            ("calendar.txt", calendar.as_bytes()),
        ])
    }

    #[test]
    fn an_expired_feed_is_used_replaced_or_too_old() {
        let read_feed = |agency: &str, at: f64, end: u32| {
            read(&agency_feed(
                agency,
                [(at, -73.1), (at + 0.01, -73.1)],
                20250101,
                end,
            ))
            .unwrap()
        };
        let hill = read_feed("Hill Bus", 44.45, 20260131);
        let reference = GtfsDate(20261116);
        let alone = feed_coverage(&hill, &[]);
        assert_eq!((alone.stops_covered, alone.stops), (0, 2));
        assert!(!alone.replaces() && alone.why_replaced("current").is_none());
        // Ended within 24 months and nothing replaces it: used.
        assert_eq!(
            expired_feed_decision(GtfsDate(20260131), reference, &alone),
            ExpiredFeedUse::Use
        );
        // The limit is 24 calendar months back from the reference date:
        // 2024-11-16 is in, the day before is out.
        assert_eq!(
            expired_feed_decision(GtfsDate(20241116), reference, &alone),
            ExpiredFeedUse::Use
        );
        assert_eq!(
            expired_feed_decision(GtfsDate(20241115), reference, &alone),
            ExpiredFeedUse::TooOld
        );
        // A feed that runs carries the same agency under other stops:
        // replaced, whatever its age.
        let same_name = read_feed("hill bus ", 44.55, 20261231);
        let cov = feed_coverage(&hill, &[("mdb-7", &same_name)]);
        assert_eq!(
            cov.same_agency,
            Some(("mdb-7".to_string(), "Hill Bus".to_string()))
        );
        assert_eq!(
            cov.why_replaced("current").as_deref(),
            Some("current feed mdb-7 carries the same agency, Hill Bus")
        );
        for ended in [GtfsDate(20260131), GtfsDate(20200101)] {
            assert_eq!(
                expired_feed_decision(ended, reference, &cov),
                ExpiredFeedUse::Replaced
            );
        }
        // Another agency at one of its two stops: half of them, so replaced.
        let other = read(&agency_feed(
            "Other Bus",
            [(44.45, -73.1), (44.9, -73.1)],
            20250101,
            20261231,
        ))
        .unwrap();
        let cov = feed_coverage(&hill, &[("mdb-8", &other)]);
        assert_eq!((cov.same_agency.clone(), cov.stops_covered), (None, 1));
        assert_eq!(
            cov.why_replaced("current").as_deref(),
            Some("current feeds serve 1 of its 2 stops (within 150 m)")
        );
    }

    #[test]
    fn session_keeps_the_most_recent_expired_feed_of_an_agency_with_no_current_feed() {
        use crate::fetch::tests::{Script, ok};
        use crate::osm::tests::{county_boundaries, test_region};
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("gtfs-expired");
        let head = CATALOG.lines().next().unwrap();
        let row = |id: &str, provider: &str, status: &str| {
            format!(
                "{id},gtfs,,US,Vermont,,{provider},True,,,,,https://p.test/{id}.zip,0,,,https://m.test/{id}/latest.zip,,44.0,45.0,-74.0,-72.0,,{status},,,\n"
            )
        };
        let catalog = format!(
            "{head}\n{}{}{}{}{}{}{}",
            row("mdb-1", "Local Bus", "active"),
            row("mdb-20", "Hill Bus", "inactive"),
            row("mdb-21", "Hill Bus old", "inactive"),
            row("mdb-22", "Valley Bus", "inactive"),
            row("mdb-23", "Local Bus old", "active"),
            row("mdb-24", "River Bus", "active"),
            row("mdb-25", "Hill Bus next year", "active"),
        );
        // Requests: the catalog, then the feeds the catalog lists as current
        // (mdb-1, mdb-23, mdb-24, mdb-25), then the others (mdb-20, mdb-21,
        // mdb-22).
        let hill = [(44.45, -73.15), (44.46, -73.15)];
        let script = Script::new(vec![
            ok(200, vec![], catalog.as_bytes()),
            // mdb-1: Test Transit, Inc., in service 2026-11-01 to 2026-11-30.
            ok(200, vec![], &full_feed()),
            // mdb-23: the same agency at other stops, ended 2026-06-30.
            ok(
                200,
                vec![],
                &agency_feed(
                    "\"Test Transit, Inc.\"",
                    [(44.42, -73.18), (44.43, -73.18)],
                    20250101,
                    20260630,
                ),
            ),
            // mdb-24: listed as current, ended four days before the data
            // were retrieved.
            ok(
                200,
                vec![],
                &agency_feed(
                    "River Bus",
                    [(44.58, -73.02), (44.59, -73.02)],
                    20250101,
                    20261110,
                ),
            ),
            // mdb-25: Hill Bus again, but its service starts 2027-03-01,
            // after the data were retrieved, so it replaces nothing yet.
            ok(
                200,
                vec![],
                &agency_feed(
                    "Hill Bus",
                    [(44.52, -73.12), (44.53, -73.12)],
                    20270301,
                    20271231,
                ),
            ),
            // mdb-20 and mdb-21: one agency, ended 2026-01-31 and 2025-06-30.
            ok(
                200,
                vec![],
                &agency_feed("Hill Bus", hill, 20250701, 20260131),
            ),
            ok(
                200,
                vec![],
                &agency_feed("Hill Bus", hill, 20240701, 20250630),
            ),
            // mdb-22: ended 2023-12-31, more than 24 months earlier.
            ok(
                200,
                vec![],
                &agency_feed(
                    "Valley Bus",
                    [(44.55, -73.05), (44.56, -73.05)],
                    20230101,
                    20231231,
                ),
            ),
        ]);
        let (region, bounds) = (test_region(), county_boundaries());
        let opts = GtfsOptions {
            buffer_m: 1_000.0,
            today: Some(GtfsDate(20261114)),
            ..GtfsOptions::default()
        };
        let mut s = session(&script, &root, NetworkMode::Online);
        let t = s.transit_feeds_in(&region, &bounds, &opts).unwrap();
        assert_eq!(s.stats().requests, 8);
        let outcomes: Vec<(&str, FeedOutcome)> = t
            .candidates
            .iter()
            .map(|c| (c.entry.id.as_str(), c.outcome))
            .collect();
        assert_eq!(
            outcomes,
            vec![
                ("mdb-1", FeedOutcome::Kept),
                ("mdb-20", FeedOutcome::Kept),
                ("mdb-21", FeedOutcome::NotCurrent),
                ("mdb-22", FeedOutcome::NotCurrent),
                ("mdb-23", FeedOutcome::NotCurrent),
                ("mdb-24", FeedOutcome::Kept),
                ("mdb-25", FeedOutcome::Kept),
            ]
        );
        let kept: Vec<&str> = t.feeds.iter().map(|f| f.entry.id.as_str()).collect();
        assert_eq!(
            kept,
            vec!["mdb-1", "mdb-20", "mdb-24", "mdb-25"],
            "catalog order"
        );
        let reason = |id: &str| t.candidate(id).unwrap().reason.clone();
        assert!(
            reason("mdb-21").contains(
                "its last day of service is 2025-06-30, before 2026-11-14, and the catalog \
                 marks this feed inactive, and more recent expired feed mdb-20 carries the same \
                 agency, Hill Bus"
            ),
            "{}",
            reason("mdb-21")
        );
        assert!(
            reason("mdb-23").contains(
                "its last day of service is 2026-06-30, before 2026-11-14, and current feed \
                 mdb-1 carries the same agency, Test Transit, Inc."
            ),
            "{}",
            reason("mdb-23")
        );
        assert!(
            reason("mdb-22").contains("more than 24 months before 2026-11-14")
                && reason("mdb-22").contains("so Valley Bus is not modeled."),
            "{}",
            reason("mdb-22")
        );
        let notices = |id: &str| -> Vec<(Severity, String)> {
            s.ledger()
                .notices
                .iter()
                .filter(|n| n.dataset_id == id)
                .map(|n| (n.severity, n.message.clone()))
                .collect()
        };
        // The expired feeds that are used: one warning each, naming the
        // feed and its last day, and no second warning about its dates.
        for (id, last, status) in [
            (
                "mdb-20",
                "2026-01-31",
                ", and the catalog marks this feed inactive",
            ),
            ("mdb-24", "2026-11-10", ""),
        ] {
            let n = notices(&format!("gtfs-{id}"));
            assert_eq!(n.len(), 1, "{n:?}");
            assert_eq!(n[0].0, Severity::Warning);
            assert!(
                n[0].1.contains(&format!("GTFS feed {id} ("))
                    && n[0].1.contains(&format!(
                        "is used although its schedule has expired: its last day of service is \
                     {last}, before 2026-11-14{status}. No current feed carries its agency or \
                     serves half of its stops (0 of 2 are within 150 m of a current feed's stop), \
                     so the transit skims use its last four weeks of service."
                    ))
                    && n[0].1.contains("may be out of date"),
                "{}",
                n[0].1
            );
        }
        // Left out with service lost: a warning that names the agency.
        let n = notices("gtfs-mdb-22");
        assert_eq!(n.len(), 1, "{n:?}");
        assert_eq!(n[0].0, Severity::Warning);
        assert!(
            n[0].1
                .starts_with("Transit feed Valley Bus (mdb-22) was not used:"),
            "{}",
            n[0].1
        );
        // Left out with nothing lost: information only.
        for id in ["gtfs-mdb-21", "gtfs-mdb-23"] {
            let n = notices(id);
            assert_eq!(n.len(), 1, "{n:?}");
            assert_eq!(n[0].0, Severity::Info, "{}", n[0].1);
        }
        // The same answer from the cache, offline.
        let mut s2 = session(&script, &root, NetworkMode::Offline);
        assert_eq!(s2.transit_feeds_in(&region, &bounds, &opts).unwrap(), t);
        std::fs::remove_dir_all(&root).ok();
    }
}

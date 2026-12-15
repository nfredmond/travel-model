//! UTC offsets of the time zones United States transit feeds name, on a
//! given date, so feeds published on different clocks can be put on one.
//!
//! GTFS times are on the clock of the feed's `agency_timezone`, not of the
//! stop ("The times provided in stop_times.txt are in the timezone specified
//! by agency.agency_timezone, not stop_timezone", GTFS Schedule reference,
//! stops.txt, read 2026-11-15). A national feed such as Amtrak's publishes
//! every train on Eastern time, so a train at Truckee, California at 14:01
//! Pacific is 17:01:00 in the feed.
//!
//! The table is written in-house, with no time zone database: the standard
//! offsets of the zones in the United States and its neighbors, and the
//! daylight saving rule in force in the United States since 2007 (second
//! Sunday of March to first Sunday of November, 15 U.S.C. 260a as amended
//! by the Energy Policy Act of 2005; Canada and the Mexican border zone
//! follow the same dates). Service days are Tuesdays, Wednesdays, and
//! Thursdays, so the hour of the change, on a Sunday, never matters. A zone
//! not in the table gives `None`, and the caller leaves that feed's times
//! as published and says so.
//!
//! # The region's clock
//!
//! Skim periods are on the clock people in the region keep, so the region's
//! time zone must come from where the region is. [`region_clock`] takes it
//! from the stops near the zones, never from the size of a feed. The feed
//! with the most trips is often a national one: with Amtrak's feed, which
//! publishes on Eastern time, in a California county, the old rule (the
//! zone of the feeds with the most trips) put the region on Eastern time
//! and moved every local bus three hours.
//!
//! Each stop is counted under the time zone where it stands:
//!
//! - its `stop_timezone` (or its parent station's), which GTFS defines as
//!   the "timezone of the location" (stops.txt, GTFS Schedule reference,
//!   read 2026-11-16). Amtrak's feed gives one for every station (645 of
//!   645 in the feed retrieved 2026-11-16). Or, when the feed gives none,
//! - its feed's `agency_timezone`, but only when the feed is local: at
//!   least [`LOCAL_FEED_STOP_SHARE`] of the feed's stops lie in the area of
//!   stops kept for the region. GTFS says a stop with no `stop_timezone`
//!   has its agency's zone, and `agency_timezone` is the "timezone where
//!   the transit agency is located" (agency.txt, same reference). That is
//!   taken at its word for an agency that runs mostly here. For a national
//!   feed it names the head office, so it counts for nothing.
//!
//! The zone with the most stops wins, in this order of evidence:
//!
//! 1. stops within walking reach of a zone point, the stops the region's
//!    travelers can board;
//! 2. if none of those has a time zone, stops anywhere in the area kept;
//! 3. if still none, the `agency_timezone` of the feeds with the most stops
//!    in the area, and then of the feeds with the most trips. These two are
//!    guesses, and the skims warn that the clock must be confirmed.
//!
//! Every feed given counts, also one whose schedule has expired or is left
//! out of the skims: where its stops stand has not changed.
//!
//! No table of states or counties is used. Several states are split
//! between two time zones, so a state table would be wrong for parts of
//! them, and a county table would be a second source to keep current. The
//! stops are in the feeds already and say where they are.

use tm_data::gtfs::{GtfsDate, Stop};

use crate::FeedInput;
use crate::walk::{Zone, near_pairs};

/// (zone name, standard offset in hours, follows the US daylight saving
/// dates).
const ZONES: &[(&str, f64, bool)] = &[
    // Eastern.
    ("America/New_York", -5.0, true),
    ("America/Detroit", -5.0, true),
    ("America/Kentucky/Louisville", -5.0, true),
    ("America/Kentucky/Monticello", -5.0, true),
    ("America/Louisville", -5.0, true),
    ("America/Indiana/Indianapolis", -5.0, true),
    ("America/Indianapolis", -5.0, true),
    ("America/Fort_Wayne", -5.0, true),
    ("America/Indiana/Vincennes", -5.0, true),
    ("America/Indiana/Winamac", -5.0, true),
    ("America/Indiana/Marengo", -5.0, true),
    ("America/Indiana/Petersburg", -5.0, true),
    ("America/Indiana/Vevay", -5.0, true),
    ("America/Toronto", -5.0, true),
    ("America/Montreal", -5.0, true),
    ("US/Eastern", -5.0, true),
    ("EST5EDT", -5.0, true),
    // Central.
    ("America/Chicago", -6.0, true),
    ("America/Menominee", -6.0, true),
    ("America/Indiana/Tell_City", -6.0, true),
    ("America/Indiana/Knox", -6.0, true),
    ("America/Knox_IN", -6.0, true),
    ("America/North_Dakota/Center", -6.0, true),
    ("America/North_Dakota/New_Salem", -6.0, true),
    ("America/North_Dakota/Beulah", -6.0, true),
    ("America/Winnipeg", -6.0, true),
    ("America/Regina", -6.0, false),
    ("US/Central", -6.0, true),
    ("CST6CDT", -6.0, true),
    // Mountain.
    ("America/Denver", -7.0, true),
    ("America/Boise", -7.0, true),
    ("America/Shiprock", -7.0, true),
    ("America/Edmonton", -7.0, true),
    ("US/Mountain", -7.0, true),
    ("MST7MDT", -7.0, true),
    ("America/Phoenix", -7.0, false),
    ("US/Arizona", -7.0, false),
    ("MST", -7.0, false),
    // Pacific.
    ("America/Los_Angeles", -8.0, true),
    ("America/Vancouver", -8.0, true),
    ("America/Tijuana", -8.0, true),
    ("US/Pacific", -8.0, true),
    ("PST8PDT", -8.0, true),
    // Alaska, Hawaii, and the Aleutians.
    ("America/Anchorage", -9.0, true),
    ("America/Juneau", -9.0, true),
    ("America/Sitka", -9.0, true),
    ("America/Yakutat", -9.0, true),
    ("America/Nome", -9.0, true),
    ("America/Metlakatla", -9.0, true),
    ("US/Alaska", -9.0, true),
    ("America/Adak", -10.0, true),
    ("US/Aleutian", -10.0, true),
    ("Pacific/Honolulu", -10.0, false),
    ("US/Hawaii", -10.0, false),
    ("HST", -10.0, false),
    // Atlantic and the territories.
    ("America/Halifax", -4.0, true),
    ("America/Puerto_Rico", -4.0, false),
    ("America/St_Thomas", -4.0, false),
    ("Pacific/Guam", 10.0, false),
    ("Pacific/Saipan", 10.0, false),
    ("Pacific/Pago_Pago", -11.0, false),
    // Universal time.
    ("UTC", 0.0, false),
    ("Etc/UTC", 0.0, false),
    ("GMT", 0.0, false),
];

/// The day of the month of the `n`th Sunday (1 for the first) of a month.
fn nth_sunday(year: u32, month: u32, n: u32) -> u32 {
    // Monday = 0 through Sunday = 6.
    let wd = GtfsDate(year * 10_000 + month * 100 + 1).weekday() as u32;
    1 + (6 - wd) + 7 * (n - 1)
}

/// Whether the United States is on daylight saving time on `date`: from the
/// second Sunday of March through the day before the first Sunday of
/// November.
pub fn us_daylight_saving(date: GtfsDate) -> bool {
    let (y, md) = (date.0 / 10_000, date.0 % 10_000);
    let start = 300 + nth_sunday(y, 3, 2);
    let end = 1_100 + nth_sunday(y, 11, 1);
    md >= start && md < end
}

/// Seconds east of UTC (negative in the Americas) for `zone` on `date`, or
/// `None` for a zone not in the table.
pub fn utc_offset_s(zone: &str, date: GtfsDate) -> Option<i32> {
    let z = zone.trim();
    let (_, hours, dst) = ZONES.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(z))?;
    let mut s = (hours * 3_600.0) as i32;
    if *dst && us_daylight_saving(date) {
        s += 3_600;
    }
    Some(s)
}

/// The first name in this module's table with the same clock as `zone` (the
/// same standard offset and the same daylight saving rule): `US/Pacific`
/// and `America/Vancouver` give `America/Los_Angeles`. A zone not in the
/// table is returned trimmed.
pub fn canonical_zone(zone: &str) -> String {
    let z = zone.trim();
    let same = ZONES
        .iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case(z))
        .and_then(|(_, hours, dst)| {
            ZONES
                .iter()
                .find(|(_, h, d)| (h - hours).abs() < 1e-9 && d == dst)
        });
    match same {
        Some((name, _, _)) => name.to_string(),
        None => z.to_string(),
    }
}

/// A feed is local to a region when at least this share of its stops lies
/// in the area of stops kept for the region. One half: a feed with most of
/// its stops elsewhere is run from elsewhere. The value is this program's
/// choice.
pub const LOCAL_FEED_STOP_SHARE: f64 = 0.5;

/// The region's clock and how it was chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionClock {
    /// The time zone, by its first name in this module's table. Empty when
    /// no feed names one.
    pub zone: String,
    /// The rule that chose the zone, with the counts, as a clause that can
    /// follow "on the clock of ZONE, ".
    pub rule: String,
    /// False when the zone is a guess the planner must confirm: no stop near
    /// the zones had a time zone, so a feed's `agency_timezone` was used.
    pub certain: bool,
    /// (time zone, stops counted under it) for the evidence used, the
    /// chosen zone first.
    pub tally: Vec<(String, usize)>,
}

/// Adds `n` to `zone`'s count, keeping the order zones were first seen.
fn add_votes(tally: &mut Vec<(String, usize)>, zone: &str, n: usize) {
    match tally.iter_mut().find(|x| x.0 == zone) {
        Some(x) => x.1 += n,
        None => tally.push((zone.to_string(), n)),
    }
}

/// The zone with the most votes first (the first seen wins a tie), then the
/// others in the order seen.
fn ranked(mut tally: Vec<(String, usize)>) -> Vec<(String, usize)> {
    let mut best = 0;
    for (i, x) in tally.iter().enumerate() {
        if x.1 > tally[best].1 {
            best = i;
        }
    }
    if !tally.is_empty() {
        let top = tally.remove(best);
        tally.insert(0, top);
    }
    tally
}

/// "389 stops, all on that clock", or each zone with its count.
fn tally_words(tally: &[(String, usize)]) -> String {
    let stops = |n: usize| format!("{n} stop{}", if n == 1 { "" } else { "s" });
    match tally {
        [] => "no stops".to_string(),
        [(_, n)] => format!("{}, all on that clock", stops(*n)),
        many => many
            .iter()
            .map(|(z, n)| format!("{z} {}", stops(*n)))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// Chooses the region's clock from the feeds' stops. See the module
/// documentation for the rule.
///
/// - `reach_m`: the straight-line distance from a zone point within which a
///   stop is in walking reach.
/// - `area`: the box of stops kept for the region (min longitude, min
///   latitude, max longitude, max latitude), and `area_km` the buffer that
///   made it, for the text.
/// - `trips`: trips each feed runs on its service day, in input order, used
///   only when no stop is in the area.
///
/// The result does not depend on the order of stops or zones, and depends
/// on the order of feeds only in a tie.
pub fn region_clock(
    feeds: &[FeedInput<'_>],
    zones: &[Zone],
    reach_m: f64,
    area: [f64; 4],
    area_km: f64,
    trips: &[usize],
) -> RegionClock {
    // Per feed: the agency's zone, and each stop in the area with its own
    // zone when the feed states one.
    struct FeedStops {
        agency_zone: String,
        local: bool,
        in_area: Vec<((f64, f64), Option<String>)>,
    }
    let per_feed: Vec<FeedStops> = feeds
        .iter()
        .map(|f| {
            let agency_zone = f
                .feed
                .agencies
                .iter()
                .map(|a| a.timezone.trim())
                .find(|z| !z.is_empty())
                .map(canonical_zone)
                .unwrap_or_default();
            // A stop's own zone, or its parent station's.
            let stated = f.feed.stops.iter().any(|s| s.timezone.is_some());
            let by_id: std::collections::BTreeMap<&str, &Stop> = if stated {
                f.feed
                    .stops
                    .iter()
                    .map(|s| (s.stop_id.as_str(), s))
                    .collect()
            } else {
                Default::default()
            };
            let own = |s: &Stop| -> Option<String> {
                s.parent_station
                    .as_deref()
                    .and_then(|p| by_id.get(p))
                    .and_then(|p| p.timezone.as_deref())
                    .or(s.timezone.as_deref())
                    .map(canonical_zone)
            };
            let mut total = 0usize;
            let mut in_area = Vec::new();
            for s in f.feed.stops.iter().filter(|s| s.location_type == 0) {
                let (Some(lon), Some(lat)) = (s.lon, s.lat) else {
                    continue;
                };
                total += 1;
                if lon >= area[0] && lat >= area[1] && lon <= area[2] && lat <= area[3] {
                    in_area.push(((lon, lat), own(s)));
                }
            }
            FeedStops {
                agency_zone,
                local: total > 0 && in_area.len() as f64 >= LOCAL_FEED_STOP_SHARE * total as f64,
                in_area,
            }
        })
        .collect();

    // Stops in walking reach of a zone point.
    let zone_points: Vec<(f64, f64)> = zones.iter().map(|z| (z.lon, z.lat)).collect();
    let stop_points: Vec<(f64, f64)> = per_feed
        .iter()
        .flat_map(|f| f.in_area.iter().map(|s| s.0))
        .collect();
    let in_reach: Vec<bool> = near_pairs(&stop_points, &zone_points, reach_m)
        .iter()
        .map(|v| !v.is_empty())
        .collect();

    // The zone each stop is counted under, for the stops in reach and for
    // all the stops in the area.
    let (mut near, mut wide) = (Vec::new(), Vec::new());
    let mut k = 0usize;
    for f in &per_feed {
        for (_, own) in &f.in_area {
            let zone = match own {
                Some(z) => Some(z.as_str()),
                None if f.local && !f.agency_zone.is_empty() => Some(f.agency_zone.as_str()),
                None => None,
            };
            if let Some(z) = zone {
                add_votes(&mut wide, z, 1);
                if in_reach[k] {
                    add_votes(&mut near, z, 1);
                }
            }
            k += 1;
        }
    }
    let how = format!(
        "A stop is counted under its stop_timezone, or under its feed's agency_timezone when at \
         least half of the feed's stops lie within {area_km:.0} km of the zones; the feed with \
         the most trips does not set the clock"
    );
    if !near.is_empty() {
        let tally = ranked(near);
        return RegionClock {
            zone: tally[0].0.clone(),
            rule: format!(
                "the time zone of the stops within walking reach of the zones: {}. {how}",
                tally_words(&tally)
            ),
            certain: true,
            tally,
        };
    }
    if !wide.is_empty() {
        let tally = ranked(wide);
        return RegionClock {
            zone: tally[0].0.clone(),
            rule: format!(
                "the time zone of the stops within {area_km:.0} km of the zones, because no stop \
                 with a time zone is within walking reach of a zone: {}. {how}",
                tally_words(&tally)
            ),
            certain: true,
            tally,
        };
    }
    // Guesses: no stop in the area has a time zone of its own and no feed is
    // local. The agency zone of the feeds with the most stops in the area,
    // then of the feeds with the most trips.
    let mut by_stops = Vec::new();
    let mut by_trips = Vec::new();
    for (i, f) in per_feed.iter().enumerate() {
        if f.agency_zone.is_empty() {
            continue;
        }
        if !f.in_area.is_empty() {
            add_votes(&mut by_stops, &f.agency_zone, f.in_area.len());
        }
        add_votes(
            &mut by_trips,
            &f.agency_zone,
            trips.get(i).copied().unwrap_or(0),
        );
    }
    if !by_stops.is_empty() {
        let tally = ranked(by_stops);
        return RegionClock {
            zone: tally[0].0.clone(),
            rule: format!(
                "the agency_timezone of the feeds with the most stops within {area_km:.0} km of \
                 the zones ({}), because no stop there states its own time zone and no feed has \
                 half of its stops there",
                tally_words(&tally)
            ),
            certain: false,
            tally,
        };
    }
    let tally = ranked(by_trips);
    RegionClock {
        zone: tally.first().map(|x| x.0.clone()).unwrap_or_default(),
        rule: format!(
            "the agency_timezone of the feeds with the most trips on the service day, because no \
             feed has a stop within {area_km:.0} km of the zones"
        ),
        certain: false,
        tally,
    }
}

/// Seconds to add to a feed's times to put them on the region's clock on
/// `date`: 11:25:00 Eastern becomes 08:25:00 Pacific with a shift of
/// -10,800. `None` when either zone is not in the table.
pub fn shift_to_region_s(feed_zone: &str, region_zone: &str, date: GtfsDate) -> Option<i32> {
    Some(utc_offset_s(region_zone, date)? - utc_offset_s(feed_zone, date)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daylight_saving_follows_the_us_dates() {
        // 2026: March 8 to November 1. 2025: March 9 to November 2.
        assert!(!us_daylight_saving(GtfsDate(20260307)));
        assert!(us_daylight_saving(GtfsDate(20260308)));
        assert!(us_daylight_saving(GtfsDate(20261031)));
        assert!(!us_daylight_saving(GtfsDate(20261101)));
        assert!(!us_daylight_saving(GtfsDate(20250308)));
        assert!(us_daylight_saving(GtfsDate(20250309)));
        assert!(us_daylight_saving(GtfsDate(20251101)));
        assert!(!us_daylight_saving(GtfsDate(20251102)));
    }

    #[test]
    fn offsets_and_shifts() {
        let winter = GtfsDate(20261208);
        let summer = GtfsDate(20260708);
        assert_eq!(utc_offset_s("America/New_York", winter), Some(-18_000));
        assert_eq!(utc_offset_s("America/New_York", summer), Some(-14_400));
        assert_eq!(utc_offset_s("America/Los_Angeles", winter), Some(-28_800));
        assert_eq!(utc_offset_s("America/Los_Angeles", summer), Some(-25_200));
        // Arizona and Hawaii keep standard time.
        assert_eq!(utc_offset_s("America/Phoenix", summer), Some(-25_200));
        assert_eq!(utc_offset_s("Pacific/Honolulu", summer), Some(-36_000));
        assert_eq!(utc_offset_s("Europe/Paris", winter), None);
        // Eastern to Pacific is three hours earlier all year.
        assert_eq!(
            shift_to_region_s("America/New_York", "America/Los_Angeles", winter),
            Some(-10_800)
        );
        assert_eq!(
            shift_to_region_s("America/New_York", "America/Los_Angeles", summer),
            Some(-10_800)
        );
        // Denver to Phoenix: none in winter, one hour earlier in summer.
        assert_eq!(
            shift_to_region_s("America/Denver", "America/Phoenix", winter),
            Some(0)
        );
        assert_eq!(
            shift_to_region_s("America/Denver", "America/Phoenix", summer),
            Some(-3_600)
        );
        assert_eq!(
            shift_to_region_s("Mars/Olympus", "America/Denver", winter),
            None
        );
    }

    #[test]
    fn names_for_one_clock_are_one_zone() {
        assert_eq!(canonical_zone(" US/Pacific "), "America/Los_Angeles");
        assert_eq!(canonical_zone("america/vancouver"), "America/Los_Angeles");
        assert_eq!(canonical_zone("America/Detroit"), "America/New_York");
        // Arizona keeps standard time, so it is not Denver's clock.
        assert_eq!(canonical_zone("US/Arizona"), "America/Phoenix");
        assert_eq!(canonical_zone("America/Denver"), "America/Denver");
        assert_eq!(canonical_zone("Mars/Olympus"), "Mars/Olympus");
    }

    use crate::testfeed::FeedBuilder;
    use tm_data::gtfs::GtfsFeed;

    const WK: [bool; 7] = [true, true, true, true, true, false, false];

    /// A zone point at Truckee, California, and the box 50 km around it.
    fn truckee() -> (Vec<Zone>, [f64; 4]) {
        let z = Zone {
            id: 1,
            lon: -120.19,
            lat: 39.33,
        };
        (vec![z], [-120.8, 38.88, -119.6, 39.78])
    }

    /// A national feed on Eastern time: one station 300 m from the zone
    /// point and five across the country, with `trips` trips. With
    /// `stop_zones` each station states the time zone where it stands.
    fn national(trips: usize, stop_zones: bool) -> GtfsFeed {
        let mut b = FeedBuilder::new();
        b.agency_name("National Rail");
        b.timezone("America/New_York");
        b.calendar("WK", WK, 20261101, 20261130);
        let places = [
            ("TRU", 39.3327, -120.19, "America/Los_Angeles"),
            ("DEN", 39.75, -105.0, "America/Denver"),
            ("OMA", 41.25, -95.93, "America/Chicago"),
            ("CHI", 41.88, -87.64, "America/Chicago"),
            ("NYP", 40.75, -73.99, "America/New_York"),
            ("BOS", 42.35, -71.06, "America/New_York"),
        ];
        for (id, lat, lon, zone) in places {
            if stop_zones {
                b.stop_in_zone(id, lat, lon, zone);
            } else {
                b.stop(id, lat, lon);
            }
        }
        for i in 0..trips {
            b.trip(
                "ZEPHYR",
                2,
                "WK",
                &format!("N{i}"),
                &[("TRU", "17:01:00"), ("DEN", "40:00:00")],
            );
        }
        b.build()
    }

    /// A local bus feed with `n` stops in a line east from a point.
    fn local(agency: &str, zone: &str, lat: f64, lon: f64, n: usize) -> GtfsFeed {
        let mut b = FeedBuilder::new();
        b.agency_name(agency);
        b.timezone(zone);
        b.calendar("WK", WK, 20261101, 20261130);
        let ids: Vec<String> = (0..n).map(|i| format!("L{i}")).collect();
        for (i, id) in ids.iter().enumerate() {
            b.stop(id, lat, lon + 0.002 * i as f64);
        }
        b.trip(
            "R1",
            3,
            "WK",
            "T1",
            &[
                (ids[0].as_str(), "08:00:00"),
                (ids[n - 1].as_str(), "08:20:00"),
            ],
        );
        b.build()
    }

    /// 0.667 miles of walking at a circuity of 1.259, in a straight line.
    const REACH_M: f64 = 852.6;

    #[test]
    fn the_clock_comes_from_the_stops_near_the_zones_not_from_the_largest_feed() {
        // Nevada County, California: the national feed has 600 trips and
        // one station in reach; the local feed has 1 trip and 4 stops.
        let (zones, area) = truckee();
        let (big, small) = (
            national(600, false),
            local("Truckee Transit", "US/Pacific", 39.33, -120.192, 4),
        );
        let feeds = [
            FeedInput {
                id: "national",
                feed: &big,
            },
            FeedInput {
                id: "local",
                feed: &small,
            },
        ];
        let c = region_clock(&feeds, &zones, REACH_M, area, 50.0, &[600, 1]);
        assert_eq!(c.zone, "America/Los_Angeles", "{}", c.rule);
        assert!(c.certain);
        // The national feed's station does not vote: the feed states no
        // stop time zone and five of its six stops are far away.
        assert_eq!(c.tally, vec![("America/Los_Angeles".to_string(), 4)]);
        assert!(
            c.rule.starts_with(
                "the time zone of the stops within walking reach of the zones: 4 stops, all on \
                 that clock."
            ),
            "{}",
            c.rule
        );
        // The same whichever feed comes first.
        let swapped = [feeds[1], feeds[0]];
        let c2 = region_clock(&swapped, &zones, REACH_M, area, 50.0, &[1, 600]);
        assert_eq!((c2.zone, c2.tally), (c.zone, c.tally));
    }

    #[test]
    fn a_national_feed_alone_gives_the_zone_its_stop_states() {
        // No local feed. The station says it is on Pacific time, though the
        // feed's clock is Eastern.
        let (zones, area) = truckee();
        let f = national(600, true);
        let feeds = [FeedInput {
            id: "national",
            feed: &f,
        }];
        let c = region_clock(&feeds, &zones, REACH_M, area, 50.0, &[600]);
        assert_eq!(c.zone, "America/Los_Angeles", "{}", c.rule);
        assert!(c.certain);
        assert_eq!(c.tally, vec![("America/Los_Angeles".to_string(), 1)]);
        // With no stop time zone the feed's own zone is all there is, and
        // the result is marked as a guess.
        let f = national(600, false);
        let feeds = [FeedInput {
            id: "national",
            feed: &f,
        }];
        let c = region_clock(&feeds, &zones, REACH_M, area, 50.0, &[600]);
        assert_eq!(c.zone, "America/New_York");
        assert!(!c.certain);
        assert!(
            c.rule.starts_with(
                "the agency_timezone of the feeds with the most stops within 50 km of the zones"
            ),
            "{}",
            c.rule
        );
    }

    #[test]
    fn stops_beyond_walking_reach_decide_when_none_is_in_reach() {
        // The only local stops are 20 km east of the zone point.
        let (zones, area) = truckee();
        let f = local("Tahoe Bus", "America/Los_Angeles", 39.33, -119.96, 3);
        let n = national(10, false);
        let feeds = [
            FeedInput {
                id: "national",
                feed: &n,
            },
            FeedInput {
                id: "tahoe",
                feed: &f,
            },
        ];
        let c = region_clock(&feeds, &zones, REACH_M, area, 50.0, &[10, 1]);
        assert_eq!(c.zone, "America/Los_Angeles", "{}", c.rule);
        assert!(c.certain);
        assert!(
            c.rule
                .starts_with("the time zone of the stops within 50 km of the zones, because"),
            "{}",
            c.rule
        );
        // No stop anywhere near: the feeds with the most trips, as a guess.
        let far = [0.0, 0.0, 1.0, 1.0];
        let c = region_clock(&feeds, &zones, REACH_M, far, 50.0, &[10, 1]);
        assert_eq!(c.zone, "America/New_York");
        assert!(!c.certain);
        assert!(
            c.rule.contains("the most trips on the service day"),
            "{}",
            c.rule
        );
    }

    #[test]
    fn a_region_on_two_clocks_takes_the_one_with_more_stops_and_shows_both() {
        // Two zone points 1.5 km apart, each beside one agency's stops.
        let zones = vec![
            Zone {
                id: 1,
                lon: -114.05,
                lat: 40.74,
            },
            Zone {
                id: 2,
                lon: -114.032,
                lat: 40.74,
            },
        ];
        let area = [-114.7, 40.2, -113.4, 41.2];
        let (pacific, mountain) = (
            local("West Bus", "America/Los_Angeles", 40.74, -114.05, 2),
            local("East Bus", "America/Denver", 40.74, -114.032, 3),
        );
        let feeds = [
            FeedInput {
                id: "west",
                feed: &pacific,
            },
            FeedInput {
                id: "east",
                feed: &mountain,
            },
        ];
        let c = region_clock(&feeds, &zones, REACH_M, area, 50.0, &[1, 1]);
        assert_eq!(c.zone, "America/Denver");
        assert_eq!(
            c.tally,
            vec![
                ("America/Denver".to_string(), 3),
                ("America/Los_Angeles".to_string(), 2)
            ]
        );
        assert!(
            c.rule
                .contains("America/Denver 3 stops, America/Los_Angeles 2 stops"),
            "{}",
            c.rule
        );
    }
}

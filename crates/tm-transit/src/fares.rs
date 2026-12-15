//! Fares from GTFS Fares v1 (`fare_attributes.txt`, `fare_rules.txt`).
//!
//! Each ride on a path is priced in order:
//!
//! 1. The fares that apply to the ride are those with a rule whose
//!    `route_id`, `origin_id` (the boarding stop's `zone_id`), and
//!    `destination_id` (the alighting stop's zone) each match or are empty.
//!    A fare whose rules use `contains_id` applies when the ride passes
//!    through every one of that fare's `contains_id` zones ("all contains_id
//!    zones must be matched for the fare to apply", GTFS Schedule reference,
//!    fare_rules.txt, read 2026-11-15); passing through other zones as well
//!    does not rule it out. A fare with no rule rows at all applies to every
//!    route of its agency.
//! 2. If the ticket from an earlier ride on the same feed is one of those
//!    fares, still has transfers left (`transfers` empty means unlimited),
//!    and has not expired (`transfer_duration` seconds after it was bought),
//!    the ride is free and uses one transfer.
//! 3. Otherwise the rider buys the cheapest applicable fare, which becomes
//!    the ticket.
//!
//! A feed without fare files uses the fallback fare the caller gives for it,
//! per boarding, or none. A ride no fare covers costs nothing and marks the
//! path's fare as unknown. Only fares in US dollars are used.
//!
//! Three readings of what feeds publish, each reported in `findings`:
//!
//! - GTFS Fares v1 has no rider categories, so some feeds publish adult,
//!   reduced, and free fares as separate fares on the same rule. The
//!   cheapest is used, which can understate the adult fare.
//! - A `transfers` value above 2, which GTFS does not define, is read as
//!   that many transfers.
//! - A `transfer_duration` of 0 on a fare that allows transfers is read as
//!   no time limit, not as a transfer that expires at once.
//!
//! Each ride is priced on its own. A fare that depends on the first origin
//! and the last destination of a trip with a transfer is not modeled.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::FeedInput;
use crate::timetable::Timetable;

/// Converts fares in the feeds' dollars to the model's year-2000 dollars.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FareConversion {
    /// Year-2000 dollars per dollar of the feeds' fare year, for example a
    /// CPI-U ratio.
    pub to_2000_dollars: f64,
    /// Where the factor comes from, shown to the planner.
    pub source: String,
}

/// A ticket held after a ride.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub feed: u16,
    pub fare: u16,
    /// Transfers left; `u8::MAX` means unlimited.
    pub transfers_left: u8,
    /// Last second a transfer may board; `None` for no limit.
    pub expires: Option<i32>,
}

/// What a path has paid so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FareState {
    /// Cents in the feeds' dollars.
    pub cents: u32,
    /// A ride had no applicable fare.
    pub unknown: bool,
    pub ticket: Option<Ticket>,
}

#[derive(Clone, Debug)]
struct Fare {
    fare_id: String,
    cents: u32,
    transfers: u8,
    duration: Option<i32>,
    agency: Option<String>,
}

type RuleKey = (Option<u32>, Option<u32>, Option<u32>);
/// (fare, route, origin zone, destination zone).
type ContainsKey = (u16, Option<u32>, Option<u32>, Option<u32>);

#[derive(Clone, Debug, Default)]
struct FeedFares {
    has_fares: bool,
    fallback_cents: Option<u32>,
    fares: Vec<Fare>,
    /// (route, origin zone, destination zone) to fares, without contains.
    rules: BTreeMap<RuleKey, Vec<u16>>,
    /// Fares with contains rules: (fare, route, origin, dest) to zones.
    contains: BTreeMap<ContainsKey, BTreeSet<u32>>,
    /// Fares with no rule rows, by agency (`None` for any).
    ruleless: Vec<u16>,
    /// GTFS route index to agency.
    route_agency: Vec<Option<String>>,
    single_agency: bool,
    /// Rules naming a route the feed does not have.
    unknown_route_rules: usize,
}

/// Fares for every feed in a timetable.
#[derive(Clone, Debug)]
pub struct FareSystem {
    feeds: Vec<FeedFares>,
    /// Timetable stop to its interned fare zone.
    stop_zone: Vec<Option<u32>>,
    /// Feed-level facts for the notices: (feed ID, statement).
    pub findings: Vec<(String, String)>,
}

/// One ride, as the fare rules see it.
#[derive(Clone, Copy, Debug)]
pub struct RideLeg<'a> {
    pub feed: u16,
    /// GTFS route index in the feed.
    pub gtfs_route: u32,
    /// Timetable stops from boarding to alighting, inclusive.
    pub stops: &'a [u32],
    pub board_time: i32,
}

impl FareSystem {
    /// `fallback_usd`: (feed ID, fare per boarding) for feeds without fare
    /// files.
    pub fn build(feeds: &[FeedInput<'_>], tt: &Timetable, fallback_usd: &[(String, f64)]) -> Self {
        let mut zone_ids: BTreeMap<(u16, String), u32> = BTreeMap::new();
        let mut intern = |feed: u16, z: &str| {
            let n = zone_ids.len() as u32;
            *zone_ids.entry((feed, z.to_string())).or_insert(n)
        };
        let stop_zone: Vec<Option<u32>> = tt
            .stops
            .iter()
            .map(|s| s.fare_zone.as_deref().map(|z| intern(s.feed, z)))
            .collect();
        let mut out = Vec::new();
        let mut findings = Vec::new();
        for (fi, fin) in feeds.iter().enumerate() {
            let f = fin.feed;
            let fi16 = fi as u16;
            let mut ff = FeedFares {
                route_agency: f.routes.iter().map(|r| r.agency_id.clone()).collect(),
                single_agency: f.agencies.len() <= 1,
                fallback_cents: fallback_usd
                    .iter()
                    .find(|(id, _)| id == fin.id)
                    .map(|(_, usd)| (usd * 100.0).round() as u32),
                ..FeedFares::default()
            };
            let mut fare_ix: BTreeMap<&str, u16> = BTreeMap::new();
            let (mut non_usd, mut many_transfers, mut zero_duration) = (0usize, 0usize, 0usize);
            for a in &f.fare_attributes {
                if !a.currency_type.eq_ignore_ascii_case("USD") {
                    non_usd += 1;
                    continue;
                }
                if a.transfers.is_some_and(|t| t > 2) {
                    many_transfers += 1;
                }
                // A transfer that expires after 0 seconds can never be
                // used, so on a fare that allows transfers a 0 is taken as
                // "not stated".
                let duration = match a.transfer_duration {
                    Some(0) if a.transfers != Some(0) => {
                        zero_duration += 1;
                        None
                    }
                    d => d.map(|d| d as i32),
                };
                fare_ix.insert(a.fare_id.as_str(), ff.fares.len() as u16);
                ff.fares.push(Fare {
                    fare_id: a.fare_id.clone(),
                    cents: (a.price * 100.0).round() as u32,
                    transfers: a.transfers.unwrap_or(u8::MAX),
                    duration,
                    agency: a.agency_id.clone(),
                });
            }
            ff.has_fares = !ff.fares.is_empty();
            if non_usd > 0 {
                findings.push((
                    fin.id.to_string(),
                    format!("{non_usd} fare(s) not in US dollars were left out"),
                ));
            }
            if many_transfers > 0 {
                findings.push((
                    fin.id.to_string(),
                    format!(
                        "{many_transfers} fare(s) give a transfers value above 2, which GTFS \
                         does not define; each is read as that many transfers"
                    ),
                ));
            }
            if zero_duration > 0 {
                findings.push((
                    fin.id.to_string(),
                    format!(
                        "{zero_duration} fare(s) allow transfers but give a transfer time of 0 \
                         seconds; the 0 is read as no time limit"
                    ),
                ));
            }
            let route_ix: BTreeMap<&str, u32> = f
                .routes
                .iter()
                .enumerate()
                .map(|(i, r)| (r.route_id.as_str(), i as u32))
                .collect();
            let mut with_rules: BTreeSet<u16> = BTreeSet::new();
            for r in &f.fare_rules {
                let Some(&fare) = fare_ix.get(r.fare_id.as_str()) else {
                    continue;
                };
                with_rules.insert(fare);
                let route = match r.route_id.as_deref() {
                    None => None,
                    Some(id) => match route_ix.get(id) {
                        Some(&ix) => Some(ix),
                        None => {
                            ff.unknown_route_rules += 1;
                            continue;
                        }
                    },
                };
                let o = r.origin_id.as_deref().map(|z| intern(fi16, z));
                let d = r.destination_id.as_deref().map(|z| intern(fi16, z));
                match r.contains_id.as_deref() {
                    None => ff.rules.entry((route, o, d)).or_default().push(fare),
                    Some(c) => {
                        let c = intern(fi16, c);
                        ff.contains
                            .entry((fare, route, o, d))
                            .or_default()
                            .insert(c);
                    }
                }
            }
            for v in ff.rules.values_mut() {
                v.sort();
                v.dedup();
            }
            ff.ruleless = (0..ff.fares.len() as u16)
                .filter(|i| !with_rules.contains(i))
                .collect();
            // Rules, or the set of fares without rules, that offer one ride
            // at more than one price.
            let prices = |v: &[u16]| {
                let mut p: Vec<u32> = v.iter().map(|&i| ff.fares[i as usize].cents).collect();
                p.sort_unstable();
                p.dedup();
                p.len()
            };
            let many_prices = ff.rules.values().filter(|v| prices(v) > 1).count()
                + usize::from(prices(&ff.ruleless) > 1);
            if many_prices > 0 {
                findings.push((
                    fin.id.to_string(),
                    format!(
                        "{many_prices} fare rule(s) offer the same ride at more than one price \
                         (for example adult and reduced fares published as separate fares); the \
                         cheapest is used, so FAR may understate the adult fare"
                    ),
                ));
            }
            if ff.unknown_route_rules > 0 {
                findings.push((
                    fin.id.to_string(),
                    format!(
                        "{} fare rule(s) name routes the feed does not have and were ignored",
                        ff.unknown_route_rules
                    ),
                ));
            }
            out.push(ff);
        }
        FareSystem {
            feeds: out,
            stop_zone,
            findings,
        }
    }

    /// Whether the feed has fares in US dollars.
    pub fn feed_has_fares(&self, feed: u16) -> bool {
        self.feeds[feed as usize].has_fares
    }

    /// Whether the feed has a fallback fare.
    pub fn feed_has_fallback(&self, feed: u16) -> bool {
        self.feeds[feed as usize].fallback_cents.is_some()
    }

    /// The fares that apply to one ride, by fare index, sorted.
    pub fn applicable(&self, leg: &RideLeg<'_>) -> Vec<u16> {
        let ff = &self.feeds[leg.feed as usize];
        let o = self.stop_zone[leg.stops[0] as usize];
        let d = self.stop_zone[*leg.stops.last().expect("a ride has stops") as usize];
        // A rule field matches when it is empty or equals the ride's value.
        let either = |x: Option<u32>| -> Vec<Option<u32>> {
            match x {
                Some(_) => vec![x, None],
                None => vec![None],
            }
        };
        let mut v: Vec<u16> = Vec::new();
        for route in [Some(leg.gtfs_route), None] {
            for &oo in &either(o) {
                for &dd in &either(d) {
                    if let Some(fs) = ff.rules.get(&(route, oo, dd)) {
                        v.extend_from_slice(fs);
                    }
                }
            }
        }
        if !ff.contains.is_empty() {
            let passed: BTreeSet<u32> = leg
                .stops
                .iter()
                .filter_map(|&s| self.stop_zone[s as usize])
                .collect();
            for ((fare, r, oo, dd), zones) in &ff.contains {
                let ok = r.is_none_or(|r| r == leg.gtfs_route)
                    && oo.is_none_or(|z| Some(z) == o)
                    && dd.is_none_or(|z| Some(z) == d)
                    && zones.is_subset(&passed);
                if ok {
                    v.push(*fare);
                }
            }
        }
        let agency = ff.route_agency[leg.gtfs_route as usize].as_deref();
        for &fare in &ff.ruleless {
            let fa = ff.fares[fare as usize].agency.as_deref();
            if ff.single_agency || fa.is_none() || fa == agency {
                v.push(fare);
            }
        }
        v.sort();
        v.dedup();
        v
    }

    /// The fare state after one more ride.
    pub fn ride(&self, state: FareState, leg: &RideLeg<'_>) -> FareState {
        let ff = &self.feeds[leg.feed as usize];
        if !ff.has_fares {
            return match ff.fallback_cents {
                Some(c) => FareState {
                    cents: state.cents + c,
                    unknown: state.unknown,
                    ticket: None,
                },
                None => FareState {
                    cents: state.cents,
                    unknown: true,
                    ticket: None,
                },
            };
        }
        let cands = self.applicable(leg);
        if let Some(t) = state.ticket
            && t.feed == leg.feed
            && t.transfers_left > 0
            && t.expires.is_none_or(|e| leg.board_time <= e)
            && cands.binary_search(&t.fare).is_ok()
        {
            let left = if t.transfers_left == u8::MAX {
                u8::MAX
            } else {
                t.transfers_left - 1
            };
            return FareState {
                cents: state.cents,
                unknown: state.unknown,
                ticket: Some(Ticket {
                    transfers_left: left,
                    ..t
                }),
            };
        }
        let best = cands
            .iter()
            .copied()
            .min_by_key(|&f| (ff.fares[f as usize].cents, f));
        match best {
            None => FareState {
                cents: state.cents,
                unknown: true,
                ticket: None,
            },
            Some(f) => {
                let fare = &ff.fares[f as usize];
                FareState {
                    cents: state.cents + fare.cents,
                    unknown: state.unknown,
                    ticket: Some(Ticket {
                        feed: leg.feed,
                        fare: f,
                        transfers_left: fare.transfers,
                        expires: fare.duration.map(|d| leg.board_time + d),
                    }),
                }
            }
        }
    }

    /// The fare ID of a fare index, for itineraries.
    pub fn fare_id(&self, feed: u16, fare: u16) -> &str {
        &self.feeds[feed as usize].fares[fare as usize].fare_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testfeed::FeedBuilder;
    use crate::timetable::TimetableOptions;
    use tm_data::gtfs::GtfsDate;

    fn system(f: &tm_data::gtfs::GtfsFeed, fallback: &[(String, f64)]) -> (Timetable, FareSystem) {
        let feeds = [FeedInput { id: "f", feed: f }];
        let tt = Timetable::build(
            &feeds,
            GtfsDate(20261104),
            &TimetableOptions::window(0, 30 * 3600, 0),
        );
        let fs = FareSystem::build(&feeds, &tt, fallback);
        (tt, fs)
    }

    fn feed() -> FeedBuilder {
        let mut b = FeedBuilder::new();
        b.calendar("WK", [true; 7], 20261101, 20261130);
        b.stop_zone("A", 44.0, -73.0, Some("Z1"));
        b.stop_zone("B", 44.01, -73.0, Some("Z1"));
        b.stop_zone("C", 44.02, -73.0, Some("Z2"));
        b.stop_zone("D", 44.03, -73.0, None);
        b.trip(
            "R1",
            3,
            "WK",
            "T1",
            &[("A", "08:00:00"), ("B", "08:10:00"), ("C", "08:20:00")],
        );
        b.trip("R2", 3, "WK", "T2", &[("C", "08:30:00"), ("D", "08:40:00")]);
        b.trip("R3", 3, "WK", "T3", &[("A", "08:30:00"), ("D", "08:40:00")]);
        b
    }

    fn leg<'a>(tt: &Timetable, route: &str, stops: &'a [u32], t: i32) -> RideLeg<'a> {
        let r = tt.routes.iter().find(|r| r.route_id == route).unwrap();
        RideLeg {
            feed: 0,
            gtfs_route: r.gtfs_route,
            stops,
            board_time: t,
        }
    }

    fn sid(tt: &Timetable, id: &str) -> u32 {
        tt.stops.iter().position(|s| s.stop_id == id).unwrap() as u32
    }

    #[test]
    fn route_and_zone_rules_pick_the_cheapest_fare() {
        let mut b = feed();
        b.fare("LOCAL", 2.00, Some(1), Some(3600));
        b.fare("ZONE", 1.25, Some(0), None);
        b.fare("PRICEY", 5.00, None, None);
        b.fare_rule("LOCAL", Some("R1"), None, None, None);
        b.fare_rule("LOCAL", Some("R2"), None, None, None);
        b.fare_rule("ZONE", None, Some("Z1"), Some("Z1"), None);
        b.fare_rule("PRICEY", Some("R1"), None, None, None);
        let f = b.build();
        let (tt, fs) = system(&f, &[]);
        let (a, bb, c, d) = (sid(&tt, "A"), sid(&tt, "B"), sid(&tt, "C"), sid(&tt, "D"));
        // A to B on R1, both in Z1: LOCAL, ZONE, and PRICEY apply; ZONE is cheapest.
        let s1 = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb], 28_800));
        assert_eq!((s1.cents, s1.unknown), (125, false));
        // A to C crosses into Z2: ZONE no longer applies.
        let s2 = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb, c], 28_800));
        assert_eq!(s2.cents, 200);
        // Transfer to R2 within the hour on the LOCAL ticket: free.
        let s3 = fs.ride(s2, &leg(&tt, "R2", &[c, d], 30_600));
        assert_eq!(s3.cents, 200);
        assert_eq!(s3.ticket.unwrap().transfers_left, 0);
        // A second transfer is not allowed (transfers = 1).
        let s4 = fs.ride(s3, &leg(&tt, "R2", &[c, d], 30_700));
        assert_eq!(s4.cents, 400);
        // After the transfer expires (3,600 s), a new fare is paid.
        let s5 = fs.ride(s2, &leg(&tt, "R2", &[c, d], 28_800 + 3_601));
        assert_eq!(s5.cents, 400);
        // R3 has no rule and no zones match: unknown, costs nothing.
        let s6 = fs.ride(FareState::default(), &leg(&tt, "R3", &[a, d], 30_600));
        assert_eq!((s6.cents, s6.unknown), (0, true));
    }

    #[test]
    fn contains_rules_and_ruleless_fares() {
        let mut b = feed();
        b.fare("THROUGH", 3.00, None, None);
        b.fare_rule("THROUGH", Some("R1"), None, None, Some("Z1"));
        b.fare_rule("THROUGH", Some("R1"), None, None, Some("Z2"));
        b.fare("FLAT", 4.00, Some(0), None);
        let f = b.build();
        let (tt, fs) = system(&f, &[]);
        let (a, bb, c) = (sid(&tt, "A"), sid(&tt, "B"), sid(&tt, "C"));
        // A to C passes Z1 and Z2 exactly: THROUGH ($3) beats FLAT ($4).
        let s = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb, c], 0));
        assert_eq!(s.cents, 300);
        // A to B stays in Z1: only FLAT (no rules: applies to every route).
        let s = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb], 0));
        assert_eq!(s.cents, 400);
        // FLAT allows no transfers.
        let s2 = fs.ride(s, &leg(&tt, "R1", &[a, bb], 10));
        assert_eq!(s2.cents, 800);
    }

    #[test]
    fn a_contains_fare_applies_when_the_ride_passes_other_zones_too() {
        // THROUGH names zones Z1 and Z2. A ride from A (Z1) through C (Z2)
        // to E (Z3) passes both, so the fare applies; GTFS requires only
        // that every contains_id zone be matched.
        let mut b = FeedBuilder::new();
        b.calendar("WK", [true; 7], 20261101, 20261130);
        b.stop_zone("A", 44.0, -73.0, Some("Z1"));
        b.stop_zone("C", 44.02, -73.0, Some("Z2"));
        b.stop_zone("E", 44.04, -73.0, Some("Z3"));
        b.trip(
            "R1",
            3,
            "WK",
            "T1",
            &[("A", "08:00:00"), ("C", "08:20:00"), ("E", "08:40:00")],
        );
        b.fare("THROUGH", 3.00, None, None);
        b.fare_rule("THROUGH", Some("R1"), None, None, Some("Z1"));
        b.fare_rule("THROUGH", Some("R1"), None, None, Some("Z2"));
        let f = b.build();
        let (tt, fs) = system(&f, &[]);
        let (a, c, e) = (sid(&tt, "A"), sid(&tt, "C"), sid(&tt, "E"));
        let s = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, c, e], 0));
        assert_eq!((s.cents, s.unknown), (300, false));
        // C to E misses Z1: no fare covers it.
        let s = fs.ride(FareState::default(), &leg(&tt, "R1", &[c, e], 0));
        assert_eq!((s.cents, s.unknown), (0, true));
    }

    #[test]
    fn odd_transfer_values_are_read_and_reported() {
        let mut b = feed();
        // Unlimited transfers with a transfer time of 0: no time limit.
        b.fare("PASS", 2.00, None, Some(0));
        b.fare_rule("PASS", Some("R1"), None, None, None);
        b.fare_rule("PASS", Some("R2"), None, None, None);
        // Three transfers, which GTFS does not define.
        b.fare("THREE", 1.00, Some(3), None);
        b.fare_rule("THREE", Some("R3"), None, None, None);
        let f = b.build();
        let (tt, fs) = system(&f, &[]);
        let (a, bb, c, d) = (sid(&tt, "A"), sid(&tt, "B"), sid(&tt, "C"), sid(&tt, "D"));
        let s1 = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb, c], 28_800));
        let s2 = fs.ride(s1, &leg(&tt, "R2", &[c, d], 30_600));
        assert_eq!(s2.cents, 200, "the transfer half an hour later is free");
        let mut s = fs.ride(FareState::default(), &leg(&tt, "R3", &[a, d], 0));
        for _ in 0..3 {
            s = fs.ride(s, &leg(&tt, "R3", &[a, d], 10));
        }
        assert_eq!(s.cents, 100, "three transfers on one fare");
        let s = fs.ride(s, &leg(&tt, "R3", &[a, d], 20));
        assert_eq!(s.cents, 200, "the fourth transfer pays again");
        let text: Vec<&str> = fs.findings.iter().map(|x| x.1.as_str()).collect();
        assert!(
            text.iter().any(|t| t.contains("transfer time of 0")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|t| t.contains("transfers value above 2")),
            "{text:?}"
        );
    }

    #[test]
    fn one_ride_at_two_prices_is_reported() {
        let mut b = feed();
        b.fare("ADULT", 2.00, Some(0), None);
        b.fare("REDUCED", 1.00, Some(0), None);
        b.fare_rule("ADULT", Some("R1"), None, None, None);
        b.fare_rule("REDUCED", Some("R1"), None, None, None);
        let f = b.build();
        let (tt, fs) = system(&f, &[]);
        let (a, bb) = (sid(&tt, "A"), sid(&tt, "B"));
        let s = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb], 0));
        assert_eq!(s.cents, 100, "the cheapest applies");
        assert!(
            fs.findings.iter().any(|x| x
                .1
                .contains("1 fare rule(s) offer the same ride at more than one price")),
            "{:?}",
            fs.findings
        );
        // One fare per route: nothing to report.
        let mut b = feed();
        b.fare("ADULT", 2.00, Some(0), None);
        b.fare_rule("ADULT", Some("R1"), None, None, None);
        let f = b.build();
        let (_, fs) = system(&f, &[]);
        assert!(fs.findings.is_empty(), "{:?}", fs.findings);
    }

    #[test]
    fn feeds_without_fares_use_the_fallback_or_are_unknown() {
        let f = feed().build();
        let (tt, fs) = system(&f, &[]);
        let (a, bb) = (sid(&tt, "A"), sid(&tt, "B"));
        let s = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb], 0));
        assert_eq!((s.cents, s.unknown), (0, true));
        let (tt, fs) = system(&f, &[("f".to_string(), 1.5)]);
        let s = fs.ride(FareState::default(), &leg(&tt, "R1", &[a, bb], 0));
        let s = fs.ride(s, &leg(&tt, "R1", &[a, bb], 0));
        assert_eq!((s.cents, s.unknown), (300, false), "per boarding");
    }
}

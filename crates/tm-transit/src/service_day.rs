//! The representative service day, chosen from the feeds' own calendars by a
//! fixed rule, so the result never depends on the date the model runs.
//!
//! The search covers four weeks from a reference date: the date the feeds
//! were retrieved when the caller gives it, otherwise the latest start of
//! validity among the feeds. Dates are ranked by scheduled trips first, so a
//! large current feed is never outvoted by several small expired ones, and a
//! feed whose calendar begins years ago cannot pull the search into the
//! past.
//!
//! One day serves every feed that runs on it. A feed whose last day of
//! service is before that day has no trips on it, and dropping the feed
//! would leave its agency out of the model (Nevada County, California: the
//! only feeds of Nevada County Connects and Placer County Transit had ended,
//! and 95 of 335,665 modeled trips used transit). So such a feed stands in
//! with a day from its own last four weeks ([`EXPIRED_DAY_RULE`]), treated
//! as the service day, when it ended within
//! [`EXPIRED_FEED_MONTHS`] months of the reference date and no feed that
//! runs carries its agency or half of its stops. [`settle_expired`] decides
//! this for each feed, and the skims warn about every one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::gtfs::{
    Calendar, EXPIRED_FEED_MONTHS, ExpiredFeedUse, GtfsDate, GtfsFeed, WEEKDAYS,
    expired_feed_decision, feed_coverage,
};

use crate::FeedInput;

/// The rule, in plain language.
pub const SERVICE_DAY_RULE: &str = "the Tuesday, Wednesday, or Thursday with the most scheduled \
     trips (rows of trips.txt) across all feeds, and among those the most feeds running, in the \
     28 days that start at the reference date; the earliest such date wins a tie";

/// Days searched from the reference date: four weeks, so one holiday week
/// cannot leave only reduced schedules to choose from.
pub const WINDOW_DAYS: i64 = 28;

/// When no feed runs in the window, dates up to this many days (ten years)
/// after the reference date are searched.
pub const MAX_SEARCH_DAYS: i64 = 3_653;

/// The day that stands in for the service day in a feed whose service has
/// ended, in plain language.
pub const EXPIRED_DAY_RULE: &str = "the Tuesday, Wednesday, or Thursday with the most scheduled \
     trips (rows of trips.txt) in the 28 days that end on the feed's last day of service; the \
     latest such date wins a tie";

/// Which services run on which dates in one feed, from `calendar.txt` and
/// `calendar_dates.txt` (an exception decides a date outright).
pub struct ServiceCalendar<'a> {
    calendars: BTreeMap<&'a str, Vec<&'a Calendar>>,
    exceptions: BTreeMap<(&'a str, GtfsDate), u8>,
}

impl<'a> ServiceCalendar<'a> {
    pub fn new(f: &'a GtfsFeed) -> Self {
        let mut calendars: BTreeMap<&str, Vec<&Calendar>> = BTreeMap::new();
        for c in &f.calendars {
            calendars.entry(c.service_id.as_str()).or_default().push(c);
        }
        // A later row for the same service and date replaces an earlier one.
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

    /// Whether `service` runs on `date`.
    pub fn runs(&self, service: &str, date: GtfsDate) -> bool {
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

/// The first and last date any service in the feed can run.
pub fn service_span(f: &GtfsFeed) -> Option<(GtfsDate, GtfsDate)> {
    f.service_span()
}

/// The first date the feed is valid: `feed_start_date` in feed_info.txt, or
/// the first date any of its services can run.
pub fn validity_start(f: &GtfsFeed) -> Option<GtfsDate> {
    f.feed_info
        .as_ref()
        .and_then(|i| i.start)
        .or_else(|| service_span(f).map(|s| s.0))
}

/// Trips that run on `date`, counting each row of trips.txt once.
pub fn trips_on(f: &GtfsFeed, cal: &ServiceCalendar<'_>, date: GtfsDate) -> usize {
    let mut per_service: BTreeMap<&str, usize> = BTreeMap::new();
    for t in &f.trips {
        *per_service.entry(t.service_id.as_str()).or_default() += 1;
    }
    per_service
        .iter()
        .filter(|(s, _)| cal.runs(s, date))
        .map(|(_, n)| n)
        .sum()
}

/// The day of an expired feed that stands in for the service day, by
/// [`EXPIRED_DAY_RULE`], and the trips that run on it. `ended` is the feed's
/// last day of service. `None` when the feed has no Tuesday, Wednesday, or
/// Thursday trips in its last 28 days.
pub fn expired_feed_day(f: &GtfsFeed, ended: GtfsDate) -> Option<(GtfsDate, usize)> {
    let cal = ServiceCalendar::new(f);
    let e = ended.days();
    let mut best: Option<(GtfsDate, usize)> = None;
    for z in e - WINDOW_DAYS + 1..=e {
        let d = GtfsDate::from_days(z);
        if !(1..=3).contains(&d.weekday()) {
            continue;
        }
        let n = trips_on(f, &cal, d);
        // `>=`: the latest date wins a tie.
        if n > 0 && best.is_none_or(|(_, b)| n >= b) {
            best = Some((d, n));
        }
    }
    best
}

/// What the skims do with a feed whose last day of service is before the
/// service day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpiredOutcome {
    /// Its schedule of `date`, chosen by [`EXPIRED_DAY_RULE`], stands in for
    /// the service day.
    Used {
        date: GtfsDate,
        /// Monday through Sunday.
        weekday: String,
        /// Trips (rows of trips.txt) running on `date`.
        trips: usize,
    },
    /// Left out: a feed that runs, or a more recent expired feed, carries
    /// its agency or at least half of its stops. Nothing is lost.
    Replaced { why: String },
    /// Left out: it ended more than [`EXPIRED_FEED_MONTHS`] months before
    /// the reference date, and nothing replaces it. Its agency is not
    /// modeled.
    TooOld,
    /// Left out: it has no Tuesday, Wednesday, or Thursday trips in its
    /// last 28 days of service.
    NoWeekdayService,
}

/// A feed whose last day of service is before the service day, and what the
/// skims do with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExpiredFeed {
    pub id: String,
    /// Agency names from the feed's agency.txt.
    pub agencies: Vec<String>,
    /// The last day any service runs.
    pub ended: GtfsDate,
    pub outcome: ExpiredOutcome,
}

/// The chosen day and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceDayChoice {
    pub date: GtfsDate,
    /// Monday through Sunday.
    pub weekday: String,
    /// Always [`SERVICE_DAY_RULE`].
    pub rule: String,
    /// The reason in one sentence, with the numbers.
    pub reason: String,
    /// (feed ID, trips running on the date), in input order.
    pub trips_by_feed: Vec<(String, usize)>,
    /// Feeds with no trips on the date, in input order.
    pub feeds_without_service: Vec<String>,
    /// Tuesday, Wednesday, and Thursday dates compared.
    pub dates_considered: usize,
    /// The first day of the window searched.
    #[serde(default)]
    pub reference_date: Option<GtfsDate>,
    /// Where the reference date came from.
    #[serde(default)]
    pub reference_source: String,
    /// The last day of the window searched.
    #[serde(default)]
    pub window_end: Option<GtfsDate>,
    /// False when no feed runs in the window, so the date was taken from
    /// outside it.
    #[serde(default)]
    pub in_window: bool,
    /// (feed ID, why) for each feed with no trips on the date.
    #[serde(default)]
    pub feeds_not_in_window: Vec<(String, String)>,
    /// (feed ID, its last day of service) when every feed had ended before
    /// the reference date and the service day was taken from the last weeks
    /// of the one that ended most recently.
    #[serde(default)]
    pub expired_basis: Option<(String, GtfsDate)>,
    /// Feeds whose last day of service is before the service day, in input
    /// order, with what the skims do with each. Filled by
    /// [`settle_expired`]; empty from [`choose_service_day_from`].
    #[serde(default)]
    pub expired: Vec<ExpiredFeed>,
}

impl ServiceDayChoice {
    /// For each feed in input order, the day of its own calendar that is
    /// read as the service day: `Some` for an expired feed that stands in.
    pub fn feed_dates(&self) -> Vec<Option<GtfsDate>> {
        self.trips_by_feed
            .iter()
            .map(|(id, _)| {
                self.expired.iter().find_map(|x| match &x.outcome {
                    ExpiredOutcome::Used { date, .. } if &x.id == id => Some(*date),
                    _ => None,
                })
            })
            .collect()
    }
}

/// The first day of the search window and where it came from: `reference`
/// when given, otherwise the latest start of validity among the feeds (the
/// first in input order on a tie). `None` when no date is given and no feed
/// has one.
pub fn reference_date(
    feeds: &[FeedInput<'_>],
    reference: Option<GtfsDate>,
) -> Option<(GtfsDate, String)> {
    match reference {
        Some(d) => Some((
            d,
            "the reference date given, normally the date the feeds were retrieved".to_string(),
        )),
        None => {
            // The first feed, in input order, with the latest start.
            let mut latest: Option<(GtfsDate, &str)> = None;
            for f in feeds {
                if let Some(d) = validity_start(f.feed)
                    && latest.is_none_or(|(b, _)| d > b)
                {
                    latest = Some((d, f.id));
                }
            }
            let (d, id) = latest?;
            Some((
                d,
                format!("the latest start of validity among the feeds, that of {id}"),
            ))
        }
    }
}

/// Picks the representative weekday with the reference date taken from the
/// feeds: the latest start of validity among them. See
/// [`choose_service_day_from`].
pub fn choose_service_day(feeds: &[FeedInput<'_>]) -> Option<ServiceDayChoice> {
    choose_service_day_from(feeds, None)
}

/// Picks the representative weekday for a set of feeds by
/// [`SERVICE_DAY_RULE`].
///
/// `reference` is the first day of the window, normally the date the feeds
/// were retrieved. With `None` it is the latest start of validity among the
/// feeds, the newest schedule any of them announces. It is never today's
/// date, so the same feeds give the same day whenever the model runs.
///
/// When no feed runs on a Tuesday, Wednesday, or Thursday in the window,
/// `in_window` is false and the date comes from one of two places. If a feed
/// runs later, it is the date with the most trips among such dates up to
/// [`MAX_SEARCH_DAYS`] after the reference date, the earliest winning a tie.
/// If every feed has ended, it is taken by [`EXPIRED_DAY_RULE`] from the feed
/// that ended most recently, provided it ended within
/// [`EXPIRED_FEED_MONTHS`] months of the reference date (`expired_basis`
/// names it). A schedule that ended longer ago is never used. `None` when
/// neither gives a date.
///
/// The result says nothing yet about feeds that ended before the chosen
/// day; [`settle_expired`] adds that.
pub fn choose_service_day_from(
    feeds: &[FeedInput<'_>],
    reference: Option<GtfsDate>,
) -> Option<ServiceDayChoice> {
    let spans: Vec<Option<(GtfsDate, GtfsDate)>> =
        feeds.iter().map(|f| service_span(f.feed)).collect();
    let hi = spans.iter().flatten().map(|s| s.1).max()?;
    let (reference_date, reference_source) = reference_date(feeds, reference)?;
    let cals: Vec<ServiceCalendar<'_>> =
        feeds.iter().map(|f| ServiceCalendar::new(f.feed)).collect();
    // Trips per service, per feed.
    let per_service: Vec<BTreeMap<&str, usize>> = feeds
        .iter()
        .map(|f| {
            let mut m: BTreeMap<&str, usize> = BTreeMap::new();
            for t in &f.feed.trips {
                *m.entry(t.service_id.as_str()).or_default() += 1;
            }
            m
        })
        .collect();
    // (scheduled trips, feeds running) on a date.
    let count = |d: GtfsDate| -> (usize, usize) {
        let (mut total, mut running) = (0usize, 0usize);
        for (cal, svc) in cals.iter().zip(&per_service) {
            let n: usize = svc
                .iter()
                .filter(|(s, _)| cal.runs(s, d))
                .map(|(_, n)| n)
                .sum();
            if n > 0 {
                running += 1;
                total += n;
            }
        }
        (total, running)
    };
    let r0 = reference_date.days();
    let window_end = GtfsDate::from_days(r0 + WINDOW_DAYS - 1);
    let mut best: Option<(GtfsDate, usize, usize)> = None;
    let mut considered = 0usize;
    for z in r0..r0 + WINDOW_DAYS {
        let d = GtfsDate::from_days(z);
        if !(1..=3).contains(&d.weekday()) {
            continue;
        }
        considered += 1;
        let (total, running) = count(d);
        if total > 0 && best.is_none_or(|(_, t, r)| (total, running) > (t, r)) {
            best = Some((d, total, running));
        }
    }
    let in_window = best.is_some();
    let (mut from, mut to) = (reference_date, window_end);
    if best.is_none() {
        // No feed runs in the window. A feed that starts later: the most
        // trips on any date after the window, the earliest winning a tie.
        let a = r0 + WINDOW_DAYS;
        let b = hi.days().min(r0 + MAX_SEARCH_DAYS);
        (from, to) = (GtfsDate::from_days(a), GtfsDate::from_days(b.max(a)));
        considered = 0;
        for z in a..=b {
            let d = GtfsDate::from_days(z);
            if !(1..=3).contains(&d.weekday()) {
                continue;
            }
            considered += 1;
            let (total, running) = count(d);
            if total > 0 && best.is_none_or(|(_, t, r)| (total, running) > (t, r)) {
                best = Some((d, total, running));
            }
        }
    }
    let mut expired_basis: Option<(String, GtfsDate)> = None;
    if best.is_none() {
        // Every feed has ended. The one that ended most recently (the first
        // in input order on a tie), if within the limit, gives the day from
        // its own last weeks.
        let limit = reference_date.months_before(EXPIRED_FEED_MONTHS);
        let mut ended: Vec<(usize, GtfsDate)> = spans
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.map(|s| (i, s.1)))
            .filter(|(_, e)| *e < reference_date && *e >= limit)
            .collect();
        ended.sort_by_key(|x| std::cmp::Reverse(x.1));
        for (i, e) in ended {
            if let Some((d, _)) = expired_feed_day(feeds[i].feed, e) {
                let (total, running) = count(d);
                best = Some((d, total, running));
                expired_basis = Some((feeds[i].id.to_string(), e));
                break;
            }
        }
    }
    let (date, total, running) = best?;
    let trips_by_feed: Vec<(String, usize)> = feeds
        .iter()
        .zip(&cals)
        .map(|(f, c)| (f.id.to_string(), trips_on(f.feed, c, date)))
        .collect();
    let feeds_without_service: Vec<String> = trips_by_feed
        .iter()
        .filter(|(_, n)| *n == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let feeds_not_in_window: Vec<(String, String)> = trips_by_feed
        .iter()
        .zip(&spans)
        .filter(|((_, n), _)| *n == 0)
        .map(|((id, _), span)| {
            let why = match span {
                None => "it has no service dates".to_string(),
                Some((_, e)) if *e < reference_date => format!(
                    "its calendar ends {}, before the window that starts {}",
                    e.iso(),
                    reference_date.iso()
                ),
                Some((s, _)) if *s > window_end => format!(
                    "its calendar starts {}, after the window that ends {}",
                    s.iso(),
                    window_end.iso()
                ),
                Some(_) => format!("it has no trips on {}", date.iso()),
            };
            (id.clone(), why)
        })
        .collect();
    let weekday = WEEKDAYS[date.weekday()].to_string();
    let reason = if in_window {
        format!(
            "{weekday} {}: {total} scheduled trips in {running} of {} feeds, the most of the \
             {considered} Tuesday, Wednesday, and Thursday dates in the {WINDOW_DAYS} days from {} \
             ({reference_source})",
            date.iso(),
            feeds.len(),
            reference_date.iso()
        )
    } else if let Some((id, ended)) = &expired_basis {
        format!(
            "{weekday} {}: {total} scheduled trips in {running} of {} feeds. No feed runs on a \
             Tuesday, Wednesday, or Thursday on or after {} ({reference_source}). Feed {id} ended \
             most recently, on {}, so the date comes from its last weeks of service: \
             {EXPIRED_DAY_RULE}",
            date.iso(),
            feeds.len(),
            reference_date.iso(),
            ended.iso()
        )
    } else {
        format!(
            "{weekday} {}: {total} scheduled trips in {running} of {} feeds. No feed runs on a \
             Tuesday, Wednesday, or Thursday in the {WINDOW_DAYS} days from {} \
             ({reference_source}), so the date with the most trips, the earliest on a tie, was \
             taken from the {considered} such dates from {} to {}",
            date.iso(),
            feeds.len(),
            reference_date.iso(),
            from.iso(),
            to.iso()
        )
    };
    Some(ServiceDayChoice {
        date,
        weekday,
        rule: SERVICE_DAY_RULE.to_string(),
        reason,
        trips_by_feed,
        feeds_without_service,
        dates_considered: considered,
        reference_date: Some(reference_date),
        reference_source,
        window_end: Some(window_end),
        in_window,
        feeds_not_in_window,
        expired_basis,
        expired: Vec::new(),
    })
}

/// Decides what the skims do with each feed whose last day of service is
/// before the service day in `choice`, and records it in `choice.expired`.
///
/// Such a feed has no trips on the service day. It stands in with a day from
/// its own last weeks ([`EXPIRED_DAY_RULE`]) when it ended within
/// [`EXPIRED_FEED_MONTHS`] months of the reference date and nothing replaces
/// it. A feed is replaced when a feed that runs on the service day carries
/// an agency of the same name or serves at least half of its stops (the test
/// `tm_data::gtfs::feed_coverage` makes), or when a more recent expired feed
/// that stands in does. The feeds are judged from the most recently ended to
/// the oldest (input order on a tie), so an agency with two expired feeds is
/// skimmed once, from the newer.
///
/// The limit is measured from the reference date, not from the service day,
/// so a feed that ends inside the search window, a few days before the day
/// chosen, is always within it.
pub fn settle_expired(feeds: &[FeedInput<'_>], choice: &mut ServiceDayChoice) {
    let day = choice.date;
    let reference = choice.reference_date.unwrap_or(day);
    let runs = |i: usize| choice.trips_by_feed.get(i).is_some_and(|x| x.1 > 0);
    let running: Vec<(&str, &GtfsFeed)> = feeds
        .iter()
        .enumerate()
        .filter(|(i, _)| runs(*i))
        .map(|(_, f)| (f.id, f.feed))
        .collect();
    let mut ended: Vec<(usize, GtfsDate)> = feeds
        .iter()
        .enumerate()
        .filter(|(i, _)| !runs(*i))
        .filter_map(|(i, f)| f.feed.service_span().map(|s| (i, s.1)))
        .filter(|(_, e)| *e < day)
        .collect();
    ended.sort_by_key(|x| std::cmp::Reverse(x.1));
    let mut taken: Vec<(&str, &GtfsFeed)> = Vec::new();
    let mut out: Vec<(usize, ExpiredFeed)> = Vec::new();
    for (i, e) in ended {
        let f = &feeds[i];
        let cov = feed_coverage(f.feed, &running);
        let replaced = cov
            .why_replaced("current")
            .or_else(|| feed_coverage(f.feed, &taken).why_replaced("more recent expired"));
        let outcome = match replaced {
            Some(why) => ExpiredOutcome::Replaced { why },
            None => match expired_feed_decision(e, reference, &cov) {
                ExpiredFeedUse::TooOld => ExpiredOutcome::TooOld,
                ExpiredFeedUse::Replaced => ExpiredOutcome::Replaced {
                    why: "another feed replaces it".into(),
                },
                ExpiredFeedUse::Use => match expired_feed_day(f.feed, e) {
                    Some((date, trips)) => {
                        taken.push((f.id, f.feed));
                        ExpiredOutcome::Used {
                            date,
                            weekday: WEEKDAYS[date.weekday()].to_string(),
                            trips,
                        }
                    }
                    None => ExpiredOutcome::NoWeekdayService,
                },
            },
        };
        let agencies = f
            .feed
            .agencies
            .iter()
            .map(|a| a.name.trim().to_string())
            .filter(|n| !n.is_empty())
            .collect();
        out.push((
            i,
            ExpiredFeed {
                id: f.id.to_string(),
                agencies,
                ended: e,
                outcome,
            },
        ));
    }
    out.sort_by_key(|x| x.0);
    choice.expired = out.into_iter().map(|x| x.1).collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testfeed::FeedBuilder;

    const WK: [bool; 7] = [true, true, true, true, true, false, false];

    #[test]
    fn calendar_dates_override_calendar() {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, 20261101, 20261130);
        b.calendar_date("WK", 20261103, 2);
        b.calendar_date("EXTRA", 20261107, 1);
        let f = b.build();
        let c = ServiceCalendar::new(&f);
        assert!(c.runs("WK", GtfsDate(20261102)), "Monday");
        assert!(
            !c.runs("WK", GtfsDate(20261103)),
            "removed by calendar_dates"
        );
        assert!(!c.runs("WK", GtfsDate(20261107)), "Saturday");
        assert!(!c.runs("WK", GtfsDate(20261201)), "after end_date");
        assert!(
            c.runs("EXTRA", GtfsDate(20261107)),
            "added by calendar_dates only"
        );
        assert_eq!(
            service_span(&f),
            Some((GtfsDate(20261101), GtfsDate(20261130)))
        );
    }

    /// `n` weekday trips on route R1 between `start` and `end`.
    fn weekday_feed(n: usize, start: u32, end: u32) -> GtfsFeed {
        let mut b = FeedBuilder::new();
        b.calendar("WK", WK, start, end);
        for i in 0..n {
            let dep = tm_data::gtfs::format_gtfs_time((6 * 3600 + i * 600) as u32);
            let arr = tm_data::gtfs::format_gtfs_time((6 * 3600 + i * 600 + 300) as u32);
            b.trip(
                "R1",
                3,
                "WK",
                &format!("T{i}"),
                &[("S1", dep.as_str()), ("S2", arr.as_str())],
            );
        }
        b.build()
    }

    #[test]
    fn picks_the_weekday_with_the_most_trips_then_feeds() {
        // Feed A runs weekdays all November, with an extra trip on Thursday
        // the 12th. Feed B runs only Tuesday the 17th.
        let mut a = FeedBuilder::new();
        a.calendar("WK", WK, 20261101, 20261130);
        a.calendar_date("THU", 20261112, 1);
        a.calendar_date("WK", 20261103, 2);
        a.trip(
            "R1",
            3,
            "WK",
            "A1",
            &[("S1", "08:00:00"), ("S2", "08:10:00")],
        );
        a.trip(
            "R1",
            3,
            "THU",
            "A2",
            &[("S1", "09:00:00"), ("S2", "09:10:00")],
        );
        let a = a.build();
        let mut b = FeedBuilder::new();
        b.calendar_date("ONE", 20261117, 1);
        b.trip(
            "R9",
            3,
            "ONE",
            "B1",
            &[("S1", "08:00:00"), ("S2", "08:10:00")],
        );
        let b = b.build();

        // With no reference date the window starts where the feed does.
        let only_a = choose_service_day(&[FeedInput { id: "a", feed: &a }]).unwrap();
        assert_eq!(only_a.date, GtfsDate(20261112), "{}", only_a.reason);
        assert_eq!(only_a.weekday, "Thursday");
        assert_eq!(only_a.trips_by_feed, vec![("a".to_string(), 2)]);
        assert_eq!(only_a.reference_date, Some(GtfsDate(20261101)));
        assert_eq!(only_a.window_end, Some(GtfsDate(20261128)));
        assert!(only_a.in_window);

        // From November 1, the 12th and the 17th both have two trips; the
        // 17th has them in two feeds.
        let feeds = [
            FeedInput { id: "a", feed: &a },
            FeedInput { id: "b", feed: &b },
        ];
        let both = choose_service_day_from(&feeds, Some(GtfsDate(20261101))).unwrap();
        assert_eq!(both.date, GtfsDate(20261117), "two feeds break the tie");
        assert!(both.feeds_without_service.is_empty());
        assert!(both.reason.contains("2 of 2 feeds"), "{}", both.reason);

        // A tie on trips and feeds goes to the earliest date: Wednesday the
        // 4th (Tuesday the 3rd has no service).
        let mut c = FeedBuilder::new();
        c.calendar("WK", WK, 20261101, 20261130);
        c.calendar_date("WK", 20261103, 2);
        c.trip(
            "R1",
            3,
            "WK",
            "C1",
            &[("S1", "08:00:00"), ("S2", "08:10:00")],
        );
        let c = c.build();
        let tie = choose_service_day(&[FeedInput { id: "c", feed: &c }]).unwrap();
        assert_eq!(tie.date, GtfsDate(20261104));
    }

    #[test]
    fn two_stale_feeds_do_not_outrank_the_current_one() {
        // A current feed with 50 trips and two feeds from 2022 with 2 trips
        // each. Counting feeds first chose 2022-01-04 and left the current
        // feed with no service.
        let big = weekday_feed(50, 20260901, 20270131);
        let (s1, s2) = (
            weekday_feed(2, 20220101, 20221231),
            weekday_feed(2, 20220101, 20221231),
        );
        let feeds = [
            FeedInput {
                id: "current",
                feed: &big,
            },
            FeedInput {
                id: "stale-1",
                feed: &s1,
            },
            FeedInput {
                id: "stale-2",
                feed: &s2,
            },
        ];
        // The data were retrieved 2026-11-15, a Sunday.
        let ch = choose_service_day_from(&feeds, Some(GtfsDate(20261115))).unwrap();
        assert_eq!(ch.date, GtfsDate(20261117), "{}", ch.reason);
        assert_eq!(ch.trips_by_feed[0], ("current".to_string(), 50));
        assert_eq!(ch.feeds_without_service, vec!["stale-1", "stale-2"]);
        assert!(
            ch.feeds_not_in_window[0]
                .1
                .contains("its calendar ends 2022-12-31, before the window"),
            "{:?}",
            ch.feeds_not_in_window
        );
        // With no reference date the newest schedule sets the window.
        let ch = choose_service_day(&feeds).unwrap();
        assert_eq!(ch.date, GtfsDate(20260901), "{}", ch.reason);
        assert_eq!(ch.reference_date, Some(GtfsDate(20260901)));
    }

    #[test]
    fn more_trips_beat_more_feeds() {
        // On Wednesday the 18th the large feed does not run and two small
        // feeds run 2 trips each. Every other weekday the large feed runs
        // 50 trips alone. The day with 50 trips is chosen, not the day with
        // two feeds.
        let mut big = FeedBuilder::new();
        big.calendar("WK", WK, 20261101, 20261130);
        big.calendar_date("WK", 20261118, 2);
        for i in 0..50 {
            let dep = tm_data::gtfs::format_gtfs_time((6 * 3600 + i * 600) as u32);
            let arr = tm_data::gtfs::format_gtfs_time((6 * 3600 + i * 600 + 300) as u32);
            big.trip(
                "R1",
                3,
                "WK",
                &format!("T{i}"),
                &[("S1", dep.as_str()), ("S2", arr.as_str())],
            );
        }
        let big = big.build();
        let small = || {
            let mut b = FeedBuilder::new();
            b.calendar_date("ONE", 20261118, 1);
            b.trip(
                "R9",
                3,
                "ONE",
                "a",
                &[("S1", "08:00:00"), ("S2", "08:10:00")],
            );
            b.trip(
                "R9",
                3,
                "ONE",
                "b",
                &[("S1", "09:00:00"), ("S2", "09:10:00")],
            );
            b.build()
        };
        let (s1, s2) = (small(), small());
        let feeds = [
            FeedInput {
                id: "big",
                feed: &big,
            },
            FeedInput {
                id: "s1",
                feed: &s1,
            },
            FeedInput {
                id: "s2",
                feed: &s2,
            },
        ];
        let ch = choose_service_day_from(&feeds, Some(GtfsDate(20261115))).unwrap();
        assert_eq!(ch.date, GtfsDate(20261117), "{}", ch.reason);
        assert_eq!(ch.feeds_without_service, vec!["s1", "s2"]);
    }

    #[test]
    fn a_calendar_that_starts_years_ago_does_not_hide_the_current_feed() {
        // One feed's calendar runs 2010 to 2030. A search of ten years from
        // the earliest date ended in 2020 and never reached the other feed.
        let big = weekday_feed(50, 20260824, 20270101);
        let long = weekday_feed(3, 20100101, 20301231);
        let feeds = [
            FeedInput {
                id: "current",
                feed: &big,
            },
            FeedInput {
                id: "long-calendar",
                feed: &long,
            },
        ];
        for reference in [None, Some(GtfsDate(20261115))] {
            let ch = choose_service_day_from(&feeds, reference).unwrap();
            assert_eq!(
                ch.trips_by_feed,
                vec![
                    ("current".to_string(), 50),
                    ("long-calendar".to_string(), 3)
                ],
                "{}",
                ch.reason
            );
            assert!(ch.feeds_without_service.is_empty());
        }
    }

    #[test]
    fn every_feed_ended_takes_the_day_from_the_one_that_ended_last() {
        let reference = Some(GtfsDate(20261115));
        // The only feed ended four years before the reference date: it is
        // never used, so there is no service day.
        let old = weekday_feed(4, 20220101, 20221231);
        let only_old = [FeedInput {
            id: "old",
            feed: &old,
        }];
        assert!(choose_service_day_from(&only_old, reference).is_none());
        // A feed that ended 2026-01-31, nine and a half months before.
        // Every weekday has 4 trips, so the day is the latest Tuesday to
        // Thursday in its last 28 days: Thursday 2026-01-29.
        let recent = weekday_feed(4, 20250701, 20260131);
        let feeds = [
            only_old[0],
            FeedInput {
                id: "recent",
                feed: &recent,
            },
        ];
        let ch = choose_service_day_from(&feeds, reference).unwrap();
        assert!(!ch.in_window);
        assert_eq!(ch.date, GtfsDate(20260129), "{}", ch.reason);
        assert_eq!(
            ch.expired_basis,
            Some(("recent".to_string(), GtfsDate(20260131)))
        );
        assert_eq!(ch.trips_by_feed[1], ("recent".to_string(), 4));
        assert!(
            ch.reason
                .contains("Feed recent ended most recently, on 2026-01-31"),
            "{}",
            ch.reason
        );
        // The limit is 24 calendar months before the reference date:
        // 2024-11-15 is in, 2024-11-14 is out.
        for (end, used) in [(20241115, true), (20241114, false)] {
            let f = weekday_feed(4, 20240101, end);
            let one = [FeedInput { id: "f", feed: &f }];
            assert_eq!(
                choose_service_day_from(&one, reference).is_some(),
                used,
                "ended {end}"
            );
        }
    }

    #[test]
    fn a_feed_that_starts_after_the_window_gives_its_first_full_day() {
        // The feed starts Monday 2027-02-01, eleven weeks after the
        // reference date. Every weekday has 3 trips; the earliest wins.
        let later = weekday_feed(3, 20270201, 20270630);
        let feeds = [FeedInput {
            id: "later",
            feed: &later,
        }];
        let ch = choose_service_day_from(&feeds, Some(GtfsDate(20261115))).unwrap();
        assert!(!ch.in_window);
        assert_eq!(ch.date, GtfsDate(20270202), "{}", ch.reason);
        assert_eq!(ch.expired_basis, None);
        assert!(ch.reason.contains("the earliest on a tie"), "{}", ch.reason);
    }

    /// `n` weekday trips of one agency between two stops of its own at
    /// latitude `lat`, in service from `start` to `end`.
    fn agency_feed(agency: &str, lat: f64, n: usize, start: u32, end: u32) -> FeedBuilder {
        let mut b = FeedBuilder::new();
        b.agency_name(agency);
        b.calendar("WK", WK, start, end);
        b.stop("S1", lat, -73.0);
        b.stop("S2", lat, -72.99);
        for i in 0..n {
            let dep = tm_data::gtfs::format_gtfs_time((6 * 3600 + i * 600) as u32);
            let arr = tm_data::gtfs::format_gtfs_time((6 * 3600 + i * 600 + 300) as u32);
            b.trip(
                "R1",
                3,
                "WK",
                &format!("T{i}"),
                &[("S1", dep.as_str()), ("S2", arr.as_str())],
            );
        }
        b
    }

    /// The service day for `feeds` from 2026-11-15, with the expired feeds
    /// settled.
    fn settled(feeds: &[FeedInput<'_>]) -> ServiceDayChoice {
        let mut ch = choose_service_day_from(feeds, Some(GtfsDate(20261115))).unwrap();
        settle_expired(feeds, &mut ch);
        ch
    }

    #[test]
    fn an_expired_feed_stands_in_with_a_day_from_its_last_four_weeks() {
        // City Bus is current. County Bus, 55 km north, ended 2026-01-31.
        // It ran 4 trips each weekday and a fifth on Wednesdays, except on
        // its last Wednesday, the 28th.
        let city = agency_feed("City Bus", 44.0, 50, 20260901, 20270131).build();
        let mut county = agency_feed("County Bus", 44.5, 4, 20250725, 20260131);
        county.calendar(
            "WED",
            [false, false, true, false, false, false, false],
            20250725,
            20260131,
        );
        county.calendar_date("WED", 20260128, 2);
        county.trip(
            "R1",
            3,
            "WED",
            "extra",
            &[("S1", "12:00:00"), ("S2", "12:05:00")],
        );
        let county = county.build();
        // County Bus has a new feed that starts 2027-03-01, after the
        // window. It does not run on the service day, so it replaces
        // nothing.
        let next = agency_feed("County Bus", 44.5, 4, 20270301, 20271231).build();
        let feeds = [
            FeedInput {
                id: "city",
                feed: &city,
            },
            FeedInput {
                id: "county",
                feed: &county,
            },
            FeedInput {
                id: "county-next",
                feed: &next,
            },
        ];
        let ch = settled(&feeds);
        assert_eq!(ch.date, GtfsDate(20261117), "{}", ch.reason);
        // The most trips in 2026-01-04 to 2026-01-31 are the 5 of the
        // Wednesdays the 7th, 14th, and 21st; the latest is the 21st.
        assert_eq!(
            ch.expired,
            vec![ExpiredFeed {
                id: "county".to_string(),
                agencies: vec!["County Bus".to_string()],
                ended: GtfsDate(20260131),
                outcome: ExpiredOutcome::Used {
                    date: GtfsDate(20260121),
                    weekday: "Wednesday".to_string(),
                    trips: 5,
                },
            }]
        );
        assert_eq!(ch.feed_dates(), vec![None, Some(GtfsDate(20260121)), None]);
        assert_eq!(ch.feeds_without_service, vec!["county", "county-next"]);
        // The service day itself is the one the current feed gives.
        assert_eq!(ch.trips_by_feed[1], ("county".to_string(), 0));
        assert!(ch.in_window);
    }

    #[test]
    fn an_expired_feed_is_left_out_when_replaced_too_old_or_weekend_only() {
        let city = agency_feed("City Bus", 44.0, 50, 20260901, 20270131).build();
        // The same agency under other stops, the same stops under another
        // name, and a feed that ended more than 24 months before.
        let same_agency = agency_feed("city bus", 44.5, 4, 20250101, 20260131).build();
        let same_stops = agency_feed("Old Name", 44.0, 4, 20250101, 20260131).build();
        let too_old = agency_feed("Valley Bus", 45.0, 4, 20240101, 20241114).build();
        let just_in = agency_feed("Ridge Bus", 45.5, 4, 20240101, 20241115).build();
        let mut weekend = FeedBuilder::new();
        weekend.agency_name("Weekend Bus");
        weekend.calendar(
            "SAT",
            [false, false, false, false, false, true, false],
            20250101,
            20260131,
        );
        weekend.stop("S1", 46.0, -73.0);
        weekend.stop("S2", 46.0, -72.99);
        weekend.trip(
            "R1",
            3,
            "SAT",
            "T",
            &[("S1", "08:00:00"), ("S2", "08:10:00")],
        );
        let weekend = weekend.build();
        // Two expired feeds of one agency, the older first in input order.
        let older = agency_feed("County Bus", 44.5, 9, 20240701, 20250630).build();
        let newer = agency_feed("County Bus", 44.5, 4, 20250701, 20260131).build();
        let ids = [
            "city",
            "same-agency",
            "same-stops",
            "too-old",
            "just-in",
            "weekend",
            "older",
            "newer",
        ];
        let all = [
            &city,
            &same_agency,
            &same_stops,
            &too_old,
            &just_in,
            &weekend,
            &older,
            &newer,
        ];
        let feeds: Vec<FeedInput<'_>> = ids
            .iter()
            .zip(all)
            .map(|(id, feed)| FeedInput { id, feed })
            .collect();
        let ch = settled(&feeds);
        assert_eq!(ch.date, GtfsDate(20261117));
        let got: Vec<(&str, &ExpiredOutcome)> = ch
            .expired
            .iter()
            .map(|x| (x.id.as_str(), &x.outcome))
            .collect();
        let replaced = |why: &str| ExpiredOutcome::Replaced {
            why: why.to_string(),
        };
        let used = |date: u32| ExpiredOutcome::Used {
            date: GtfsDate(date),
            weekday: WEEKDAYS[GtfsDate(date).weekday()].to_string(),
            trips: 4,
        };
        assert_eq!(
            got,
            vec![
                (
                    "same-agency",
                    &replaced("current feed city carries the same agency, city bus")
                ),
                (
                    "same-stops",
                    &replaced("current feeds serve 2 of its 2 stops (within 150 m)")
                ),
                ("too-old", &ExpiredOutcome::TooOld),
                ("just-in", &used(20241114)),
                ("weekend", &ExpiredOutcome::NoWeekdayService),
                (
                    "older",
                    &replaced("more recent expired feed newer carries the same agency, County Bus")
                ),
                ("newer", &used(20260129)),
            ]
        );
        assert_eq!(
            ch.feed_dates(),
            vec![
                None,
                None,
                None,
                None,
                Some(GtfsDate(20241114)),
                None,
                None,
                Some(GtfsDate(20260129))
            ]
        );
    }

    #[test]
    fn a_feed_that_ends_inside_the_window_before_the_service_day_stands_in() {
        // The large feed starts Monday 2026-11-23; the small one, another
        // agency elsewhere, ends Thursday the 19th. The day with the most
        // trips is Tuesday the 24th, when the small feed no longer runs.
        let big = agency_feed("City Bus", 44.0, 50, 20261123, 20270131).build();
        let small = agency_feed("County Bus", 44.5, 3, 20260101, 20261119).build();
        let feeds = [
            FeedInput {
                id: "big",
                feed: &big,
            },
            FeedInput {
                id: "small",
                feed: &small,
            },
        ];
        let ch = settled(&feeds);
        assert_eq!(ch.date, GtfsDate(20261124), "{}", ch.reason);
        assert_eq!(ch.feeds_without_service, vec!["small"]);
        assert_eq!(
            ch.expired[0].outcome,
            ExpiredOutcome::Used {
                date: GtfsDate(20261119),
                weekday: "Thursday".to_string(),
                trips: 3,
            }
        );
        // A feed that has not started yet is not an expired feed.
        let first = [feeds[1], feeds[0]];
        let mut early = choose_service_day_from(&first, Some(GtfsDate(20261115))).unwrap();
        early.date = GtfsDate(20261117);
        early.trips_by_feed = vec![("small".to_string(), 3), ("big".to_string(), 0)];
        settle_expired(&first, &mut early);
        assert!(early.expired.is_empty(), "{:?}", early.expired);
    }

    #[test]
    fn no_weekday_service_gives_none() {
        let mut a = FeedBuilder::new();
        a.calendar(
            "SAT",
            [false, false, false, false, false, true, false],
            20261101,
            20261130,
        );
        a.trip(
            "R1",
            3,
            "SAT",
            "A1",
            &[("S1", "08:00:00"), ("S2", "08:10:00")],
        );
        let a = a.build();
        assert!(choose_service_day(&[FeedInput { id: "a", feed: &a }]).is_none());
    }
}

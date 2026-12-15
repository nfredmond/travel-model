//! Builds small GTFS feeds in memory for tests.

use std::collections::BTreeMap;

use tm_data::gtfs::{
    Agency, Calendar, CalendarDate, FareAttribute, FareRule, Frequency, GtfsDate, GtfsFeed, Route,
    Stop, StopTime, Trip, format_gtfs_time, parse_gtfs_time,
};

/// (stop, arrival, departure, pickup_type, drop_off_type).
pub type Row<'a> = (&'a str, Option<&'a str>, Option<&'a str>, u8, u8);
type OwnedRow = (String, Option<String>, Option<String>, u8, u8);
type HalfRow<'a> = (&'a str, Option<String>, Option<String>, u8, u8);

/// A feed under construction. Stops named in trips but never added are
/// placed on a line of points 0.01 degrees apart.
#[derive(Default)]
pub struct FeedBuilder {
    feed: Option<GtfsFeed>,
    stop_ix: BTreeMap<String, u32>,
    route_ix: BTreeMap<String, u32>,
    trip_ix: BTreeMap<String, u32>,
}

fn t(s: &str) -> u32 {
    parse_gtfs_time(s).unwrap_or_else(|| panic!("bad time {s}"))
}

impl FeedBuilder {
    pub fn new() -> Self {
        Self {
            feed: Some(GtfsFeed {
                files: vec![],
                optional_missing: vec![],
                agencies: vec![Agency {
                    agency_id: Some("A1".into()),
                    name: "Test".into(),
                    url: String::new(),
                    timezone: "America/New_York".into(),
                }],
                routes: vec![],
                stops: vec![],
                trips: vec![],
                stop_times: vec![],
                calendars: vec![],
                calendar_dates: vec![],
                frequencies: vec![],
                fare_attributes: vec![],
                fare_rules: vec![],
                feed_info: None,
                problems: vec![],
                skipped_rows: vec![],
                flex_stop_time_rows: 0,
            }),
            ..Default::default()
        }
    }

    fn f(&mut self) -> &mut GtfsFeed {
        self.feed.as_mut().expect("not built")
    }

    pub fn stop(&mut self, id: &str, lat: f64, lon: f64) -> u32 {
        self.stop_zone(id, lat, lon, None)
    }

    pub fn stop_zone(&mut self, id: &str, lat: f64, lon: f64, zone: Option<&str>) -> u32 {
        assert!(!self.stop_ix.contains_key(id), "stop {id} twice");
        let ix = self.f().stops.len() as u32;
        self.f().stops.push(Stop {
            stop_id: id.into(),
            name: id.into(),
            lat: Some(lat),
            lon: Some(lon),
            location_type: 0,
            parent_station: None,
            zone_id: zone.map(str::to_string),
            timezone: None,
        });
        self.stop_ix.insert(id.into(), ix);
        ix
    }

    /// A stop that states the time zone where it stands (`stop_timezone`).
    pub fn stop_in_zone(&mut self, id: &str, lat: f64, lon: f64, timezone: &str) -> u32 {
        let ix = self.stop(id, lat, lon);
        self.f().stops[ix as usize].timezone = Some(timezone.into());
        ix
    }

    fn stop_of(&mut self, id: &str) -> u32 {
        if let Some(&s) = self.stop_ix.get(id) {
            return s;
        }
        let n = self.f().stops.len() as f64;
        self.stop(id, 44.0, -73.0 + 0.01 * n)
    }

    fn route_of(&mut self, id: &str, route_type: u16) -> u32 {
        if let Some(&r) = self.route_ix.get(id) {
            return r;
        }
        let ix = self.f().routes.len() as u32;
        self.f().routes.push(Route {
            route_id: id.into(),
            agency_id: Some("A1".into()),
            short_name: id.into(),
            long_name: String::new(),
            route_type,
        });
        self.route_ix.insert(id.into(), ix);
        ix
    }

    pub fn calendar(&mut self, service: &str, days: [bool; 7], start: u32, end: u32) {
        self.f().calendars.push(Calendar {
            service_id: service.into(),
            days,
            start: GtfsDate(start),
            end: GtfsDate(end),
        });
    }

    pub fn calendar_date(&mut self, service: &str, date: u32, exception_type: u8) {
        self.f().calendar_dates.push(CalendarDate {
            service_id: service.into(),
            date: GtfsDate(date),
            exception_type,
        });
    }

    /// A trip with one time per stop (arrival equals departure).
    pub fn trip(
        &mut self,
        route: &str,
        route_type: u16,
        service: &str,
        id: &str,
        stops: &[(&str, &str)],
    ) {
        let rows: Vec<Row<'_>> = stops
            .iter()
            .map(|(s, tm)| (*s, Some(*tm), Some(*tm), 0, 0))
            .collect();
        self.trip_rows(route, route_type, service, id, &rows);
    }

    /// A trip with separate (optional) arrival and departure times.
    pub fn trip_times(
        &mut self,
        route: &str,
        route_type: u16,
        service: &str,
        id: &str,
        stops: &[(&str, Option<&str>, Option<&str>)],
    ) {
        let rows: Vec<Row<'_>> = stops.iter().map(|(s, a, d)| (*s, *a, *d, 0, 0)).collect();
        self.trip_rows(route, route_type, service, id, &rows);
    }

    /// A trip with (stop, time, pickup_type, drop_off_type) rows.
    pub fn trip_rules(
        &mut self,
        route: &str,
        route_type: u16,
        service: &str,
        id: &str,
        stops: &[(&str, &str, u8, u8)],
    ) {
        let rows: Vec<Row<'_>> = stops
            .iter()
            .map(|(s, tm, p, d)| (*s, Some(*tm), Some(*tm), *p, *d))
            .collect();
        self.trip_rows(route, route_type, service, id, &rows);
    }

    /// A trip with (stop, arrival, departure, pickup_type, drop_off_type)
    /// rows.
    pub fn trip_rows(
        &mut self,
        route: &str,
        route_type: u16,
        service: &str,
        id: &str,
        rows: &[Row<'_>],
    ) {
        let r = self.route_of(route, route_type);
        let ti = self.f().trips.len() as u32;
        assert!(
            self.trip_ix.insert(id.into(), ti).is_none(),
            "trip {id} twice"
        );
        self.f().trips.push(Trip {
            trip_id: id.into(),
            route: r,
            service_id: service.into(),
            direction_id: None,
            headsign: String::new(),
            shape_id: None,
            block_id: None,
        });
        for (seq, (s, a, d, p, dr)) in rows.iter().enumerate() {
            let stop = self.stop_of(s);
            self.f().stop_times.push(StopTime {
                trip: ti,
                stop,
                stop_sequence: seq as u32 + 1,
                arrival: a.map(t),
                departure: d.map(t),
                pickup_type: *p,
                drop_off_type: *dr,
                timepoint: None,
            });
        }
    }

    /// Puts a trip in a vehicle block.
    pub fn block(&mut self, trip: &str, block: &str) {
        let ti = self.trip_ix[trip] as usize;
        self.f().trips[ti].block_id = Some(block.into());
    }

    /// Names the feed's agency (every agency, when there are several).
    pub fn agency_name(&mut self, name: &str) {
        for a in &mut self.f().agencies {
            a.name = name.into();
        }
    }

    /// Sets the feed's time zone (every agency).
    pub fn timezone(&mut self, tz: &str) {
        for a in &mut self.f().agencies {
            a.timezone = tz.into();
        }
    }

    pub fn frequency(&mut self, trip: &str, start: &str, end: &str, headway: u32, exact: bool) {
        let ti = self.trip_ix[trip];
        self.f().frequencies.push(Frequency {
            trip: ti,
            start: t(start),
            end: t(end),
            headway_secs: headway,
            exact_times: exact,
        });
    }

    pub fn fare(&mut self, id: &str, usd: f64, transfers: Option<u8>, duration: Option<u32>) {
        self.f().fare_attributes.push(FareAttribute {
            fare_id: id.into(),
            price: usd,
            currency_type: "USD".into(),
            payment_method: 0,
            transfers,
            agency_id: None,
            transfer_duration: duration,
        });
    }

    pub fn fare_rule(
        &mut self,
        fare: &str,
        route: Option<&str>,
        origin: Option<&str>,
        dest: Option<&str>,
        contains: Option<&str>,
    ) {
        self.f().fare_rules.push(FareRule {
            fare_id: fare.into(),
            route_id: route.map(str::to_string),
            origin_id: origin.map(str::to_string),
            destination_id: dest.map(str::to_string),
            contains_id: contains.map(str::to_string),
        });
    }

    pub fn build(&mut self) -> GtfsFeed {
        let mut f = self.feed.take().expect("built once");
        f.stop_times.sort_by_key(|s| (s.trip, s.stop_sequence));
        f
    }
}

/// A small deterministic pseudo-random sequence (PCG multiplier), so the
/// constructed feed is the same on every run.
pub struct Lcg(pub u64);
impl Lcg {
    pub fn draw(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.draw() % n
    }
}

/// 40 stops on an 8 by 5 grid about 300 m apart; 14 routes of mixed types
/// with dwell times, pickup and drop-off limits, a loop, an overtaking
/// express, a frequency-based route, and trips past midnight.
pub fn random_feed(seed: u64) -> GtfsFeed {
    let mut rng = Lcg(seed);
    let mut b = FeedBuilder::new();
    let names: Vec<String> = (0..40).map(|i| format!("S{i}")).collect();
    for (i, n) in names.iter().enumerate() {
        let (x, y) = ((i % 8) as f64, (i / 8) as f64);
        b.stop(n, 44.47 + y * 0.0027, -73.22 + x * 0.0037);
    }
    b.calendar("ALL", [true; 7], 20261101, 20261130);
    let types = [3u16, 3, 3, 3, 702, 702, 0, 4, 2, 2, 1, 3, 3, 3];
    for (r, &rt) in types.iter().enumerate() {
        let len = 4 + rng.below(7) as usize;
        let mut seq: Vec<usize> = Vec::new();
        let mut cur = rng.below(40) as usize;
        while seq.len() < len {
            if !seq.contains(&cur) || (r == 13 && seq.len() == len - 1) {
                seq.push(cur);
            }
            let (x, y) = ((cur % 8) as i64, (cur / 8) as i64);
            let (dx, dy) = match rng.below(4) {
                0 => (1, 0),
                1 => (-1, 0),
                2 => (0, 1),
                _ => (0, -1),
            };
            let (nx, ny) = ((x + dx).clamp(0, 7), (y + dy).clamp(0, 4));
            cur = (ny * 8 + nx) as usize;
            if r == 13 && seq.len() == len - 1 {
                cur = seq[0]; // route 13 ends where it began (a loop)
            }
        }
        let runs: Vec<i32> = (0..len).map(|_| 60 + rng.below(240) as i32).collect();
        let dwell: Vec<i32> = (0..len).map(|_| rng.below(3) as i32 * 30).collect();
        let headway = [420, 600, 900, 1200, 1800, 2700, 3600][rng.below(7) as usize];
        let route = format!("R{r}");
        let mut start = 5 * 3600 + rng.below(1800) as i32;
        let mut ti = 0;
        while start < 25 * 3600 + 1800 {
            let mut t = start;
            let mut rows: Vec<OwnedRow> = Vec::new();
            for i in 0..len {
                let arr = t;
                let dep = t + dwell[i];
                let pickup = if r == 2 && i == 1 { 1 } else { 0 };
                let drop = if r == 3 && i == 2 { 1 } else { 0 };
                rows.push((
                    names[seq[i]].clone(),
                    Some(format_gtfs_time(arr as u32)),
                    Some(format_gtfs_time(dep as u32)),
                    pickup,
                    drop,
                ));
                t = dep + runs[i];
            }
            let refs: Vec<Row<'_>> = rows
                .iter()
                .map(|(s, a, d, p, q)| (s.as_str(), a.as_deref(), d.as_deref(), *p, *q))
                .collect();
            b.trip_rows(&route, rt, "ALL", &format!("{route}-{ti}"), &refs);
            ti += 1;
            // Route 0 also runs an express copy that overtakes the local.
            if r == 0 && ti % 3 == 0 {
                let rows2: Vec<HalfRow<'_>> = (0..len)
                    .map(|i| {
                        let tt = start + 120 + (i as i32) * 45;
                        (
                            names[seq[i]].as_str(),
                            Some(format_gtfs_time(tt as u32)),
                            Some(format_gtfs_time(tt as u32)),
                            0,
                            0,
                        )
                    })
                    .collect();
                let refs2: Vec<Row<'_>> = rows2
                    .iter()
                    .map(|(s, a, d, p, q)| (*s, a.as_deref(), d.as_deref(), *p, *q))
                    .collect();
                b.trip_rows(&route, rt, "ALL", &format!("{route}-x{ti}"), &refs2);
            }
            start += headway;
        }
    }
    // A frequency-based route between two far corners.
    b.trip(
        "F1",
        3,
        "ALL",
        "F1-T",
        &[("S0", "00:00:00"), ("S12", "00:04:00"), ("S39", "00:15:00")],
    );
    b.frequency("F1-T", "06:00:00", "20:00:00", 900, false);
    b.build()
}

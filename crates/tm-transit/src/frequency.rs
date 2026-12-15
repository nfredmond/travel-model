//! Frequency-based transit on this crate's timetable: the GTFS trips of the
//! service day, as [`Timetable`] holds them, turned into the public
//! transport tables AequilibraE's transit graph builder reads, so the
//! optimal-strategies assignment ported in [`tm_net::transit`] can run
//! beside the schedule-based RAPTOR loads.
//!
//! This adapter is new code, not a port, and has no AequilibraE reference.
//! AequilibraE builds its tables with its own GTFS importer (map matching,
//! pattern grouping), which is not ported. Here:
//!
//! * timetable patterns of one route with the same stop sequence (the
//!   timetable splits them so no trip overtakes another) form one
//!   AequilibraE pattern, numbered from 1 in order of first appearance, with
//!   the route's label as the short name, and their trips numbered in order
//!   of first departure;
//! * each trip instance (including `frequencies.txt` runs and trips of the
//!   days either side) is one trip, with times on the region's clock in
//!   seconds from the service day's midnight;
//! * stops keep their GTFS parent station, prefixed with the feed ID like
//!   the stop ID;
//! * zones are points (the zone centroids the skims use), not polygons.
//!
//! What the frequency-based graph does not carry: GTFS pickup and drop-off
//! rules (every segment's stops allow boarding and alighting), a rider
//! staying seated onto a trip of another route (boardings count against the
//! pattern's own route), and fares.

use std::collections::HashMap;

use tm_net::transit::builder::{
    PublicTransportTables, RouteLinkRow, RouteRow, ScheduleRow, StopRow, TransitGraphBuild,
    TripRow, ZoneInput,
};
use tm_net::transit::{LinkType, assignment::TransitGraph};

use crate::FeedInput;
use crate::timetable::Timetable;
use crate::walk::Zone;

/// The tables, and how to map results back to the timetable.
#[derive(Clone, Debug)]
pub struct FrequencyTables {
    pub tables: PublicTransportTables,
    /// Timetable route index of each pattern ID (pattern ID - 1 indexes it).
    pub pattern_route: Vec<u32>,
}

/// Stop ID as the tables carry it: `feed-id:stop_id`.
pub fn stop_key(feed_id: &str, stop_id: &str) -> String {
    format!("{feed_id}:{stop_id}")
}

/// Build the tables from a timetable. `feeds` gives parent stations; pass
/// the same feeds the timetable was built from.
pub fn tables_from_timetable(tt: &Timetable, feeds: &[FeedInput<'_>]) -> FrequencyTables {
    let feed_id = |f: u16| tt.feed_ids[f as usize].as_str();
    let stops: Vec<StopRow> = tt
        .stops
        .iter()
        .map(|s| {
            let parent = feeds
                .get(s.feed as usize)
                .and_then(|fi| fi.feed.stops.get(s.gtfs_stop as usize))
                .and_then(|g| g.parent_station.as_deref())
                .filter(|p| !p.is_empty())
                .map(|p| stop_key(feed_id(s.feed), p))
                .unwrap_or_default();
            StopRow {
                stop_id: stop_key(feed_id(s.feed), &s.stop_id),
                parent_station: parent,
                lon: s.lon,
                lat: s.lat,
            }
        })
        .collect();
    // One AequilibraE pattern per route and stop sequence: the timetable
    // splits patterns so no trip overtakes another, which AequilibraE's
    // importer does not do. Patterns in order of first appearance.
    let mut groups: Vec<(u32, &[u32], Vec<usize>)> = Vec::new();
    let mut group_of: HashMap<(u32, &[u32]), usize> = HashMap::new();
    for (p, pat) in tt.patterns.iter().enumerate() {
        let key = (pat.route, pat.stops.as_slice());
        let g = *group_of.entry(key).or_insert_with(|| {
            groups.push((pat.route, pat.stops.as_slice(), Vec::new()));
            groups.len() - 1
        });
        groups[g].2.push(p);
    }
    let mut routes = Vec::new();
    let mut route_links = Vec::new();
    let mut trips = Vec::new();
    let mut trips_schedule = Vec::new();
    let mut pattern_route = Vec::new();
    let (mut link_id, mut trip_id) = (1i64, 1i64);
    for (g, (route, stop_seq, members)) in groups.iter().enumerate() {
        let pattern_id = g as i64 + 1;
        pattern_route.push(*route);
        routes.push(RouteRow {
            pattern_id,
            shortname: Some(tt.routes[*route as usize].label.clone()),
        });
        for (seq, w) in stop_seq.windows(2).enumerate() {
            route_links.push(RouteLinkRow {
                pattern_id,
                transit_link: link_id,
                seq: seq as i64,
                from_stop: stops[w[0] as usize].stop_id.clone(),
                to_stop: stops[w[1] as usize].stop_id.clone(),
            });
            link_id += 1;
        }
        // Trips numbered in order of first departure, then last arrival,
        // because the builder takes headways between consecutive trip IDs.
        let mut instances: Vec<(i32, i32, usize, usize)> = members
            .iter()
            .flat_map(|&p| {
                let pat = &tt.patterns[p];
                let last = pat.n_stops() - 1;
                (0..pat.trips.len()).map(move |k| (pat.dep(k, 0), pat.arr(k, last), p, k))
            })
            .collect();
        instances.sort();
        for (_, _, p, k) in instances {
            let pat = &tt.patterns[p];
            trips.push(TripRow {
                trip_id,
                pattern_id,
            });
            for pos in 0..pat.n_stops() {
                trips_schedule.push(ScheduleRow {
                    trip_id,
                    seq: pos as i64,
                    arrival: i64::from(pat.arr(k, pos)),
                    departure: i64::from(pat.dep(k, pos)),
                });
            }
            trip_id += 1;
        }
    }
    FrequencyTables {
        tables: PublicTransportTables {
            stops,
            routes,
            route_links,
            trips,
            trips_schedule,
        },
        pattern_route,
    }
}

/// Zones as points: each zone's centroid stands for its polygon. The
/// builder then takes the point itself as the centroid.
pub fn zone_points(zones: &[Zone]) -> Vec<ZoneInput> {
    zones
        .iter()
        .map(|z| ZoneInput {
            zone_id: z.id,
            polygons: vec![vec![vec![(z.lon, z.lat); 4]]],
        })
        .collect()
}

/// Boardings of each timetable route: flow on boarding edges plus transfer
/// edges into the route's lines, from edge volumes by link ID.
pub fn boardings_by_route(
    build: &TransitGraphBuild,
    graph: &TransitGraph,
    volume: &[f64],
    pattern_route: &[u32],
    n_routes: usize,
) -> Vec<f64> {
    let by_link: HashMap<i64, f64> = graph
        .graph
        .edges
        .link_id
        .iter()
        .copied()
        .zip(volume.iter().copied())
        .collect();
    let line_route: HashMap<&str, u32> = build
        .line_segments
        .iter()
        .map(|s| {
            (
                s.line_id.as_str(),
                pattern_route[(s.pattern_id - 1) as usize],
            )
        })
        .collect();
    let mut out = vec![0.0; n_routes];
    for e in &build.edges {
        let line = match e.link_type {
            LinkType::Boarding => e.line_id.as_str(),
            LinkType::InnerTransfer | LinkType::OuterTransfer => e.d_line_id.as_str(),
            _ => continue,
        };
        if let (Some(&r), Some(&v)) = (line_route.get(line), by_link.get(&e.link_id)) {
            out[r as usize] += v;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_points_are_their_own_centroids() {
        use tm_net::transit::builder::{BuilderOptions, TransitGraphBuilder};
        let t = PublicTransportTables {
            stops: vec![
                StopRow {
                    stop_id: "a".into(),
                    parent_station: String::new(),
                    lon: -73.2,
                    lat: 44.48,
                },
                StopRow {
                    stop_id: "b".into(),
                    parent_station: String::new(),
                    lon: -73.21,
                    lat: 44.48,
                },
            ],
            routes: vec![RouteRow {
                pattern_id: 1,
                shortname: Some("x".into()),
            }],
            route_links: vec![RouteLinkRow {
                pattern_id: 1,
                transit_link: 1,
                seq: 0,
                from_stop: "a".into(),
                to_stop: "b".into(),
            }],
            trips: vec![TripRow {
                trip_id: 1,
                pattern_id: 1,
            }],
            trips_schedule: vec![
                ScheduleRow {
                    trip_id: 1,
                    seq: 0,
                    arrival: 100,
                    departure: 100,
                },
                ScheduleRow {
                    trip_id: 1,
                    seq: 1,
                    arrival: 400,
                    departure: 400,
                },
            ],
        };
        let zones = zone_points(&[Zone {
            id: 7,
            lon: -73.205,
            lat: 44.481,
        }]);
        let g = TransitGraphBuilder::new(&t, &zones, BuilderOptions::for_period(0, 3600, 0))
            .build()
            .unwrap();
        let v = &g.vertices[0];
        assert!((v.lon + 73.205).abs() < 1e-12 && (v.lat - 44.481).abs() < 1e-12);
    }

    #[test]
    fn timetable_tables_cover_every_trip_instance() {
        use crate::testfeed::FeedBuilder;
        use crate::timetable::TimetableOptions;
        use tm_data::gtfs::GtfsDate;
        let mut b = FeedBuilder::new();
        b.calendar(
            "WK",
            [true, true, true, true, true, false, false],
            20261101,
            20261130,
        );
        b.stop("S1", 44.48, -73.21);
        b.stop("S2", 44.49, -73.20);
        b.stop("S3", 44.50, -73.19);
        for (id, t0, t1, t2) in [
            ("T1", "07:00:00", "07:10:00", "07:25:00"),
            ("T2", "07:30:00", "07:40:00", "07:55:00"),
        ] {
            b.trip("R1", 3, "WK", id, &[("S1", t0), ("S2", t1), ("S3", t2)]);
        }
        b.trip(
            "R2",
            3,
            "WK",
            "U1",
            &[("S3", "08:00:00"), ("S1", "08:20:00")],
        );
        let feed = b.build();
        let inputs = [FeedInput {
            id: "t",
            feed: &feed,
        }];
        let tt = Timetable::build(
            &inputs,
            GtfsDate(20261104),
            &TimetableOptions::window(3 * 3600, 27 * 3600, 2 * 3600),
        );
        let ft = tables_from_timetable(&tt, &inputs);
        let instances: usize = tt.patterns.iter().map(|p| p.trips.len()).sum();
        assert_eq!(instances, 3);
        assert_eq!(ft.tables.trips.len(), instances);
        let stop_times: usize = tt
            .patterns
            .iter()
            .map(|p| p.trips.len() * p.n_stops())
            .sum();
        assert_eq!(ft.tables.trips_schedule.len(), stop_times);
        let links: usize = tt.patterns.iter().map(|p| p.n_stops() - 1).sum();
        assert_eq!(ft.tables.route_links.len(), links);
        assert_eq!(ft.pattern_route.len(), tt.patterns.len());
        // Trip IDs follow first departure within a pattern.
        let first: Vec<i64> = ft
            .tables
            .trips_schedule
            .iter()
            .filter(|r| r.seq == 0)
            .map(|r| r.departure)
            .collect();
        assert_eq!(first[0], 7 * 3600);
        assert_eq!(first[1], 7 * 3600 + 1800);
        assert!(ft.tables.stops.iter().all(|s| s.stop_id.starts_with("t:")));
    }
}

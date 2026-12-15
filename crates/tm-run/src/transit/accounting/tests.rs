use super::*;
use crate::transit::{read_trip_rows, summarize, transit_trips, write_tables};
use tm_transit::testfeed::FeedBuilder;
use tm_transit::{FareConversion, FeedInput, SkimOptions, TransitSkimmer, Zone};

fn row(
    (hh, home): (i64, i64),
    tour: i64,
    purpose: &str,
    mode: &str,
    hour: i32,
    outbound: bool,
    (o, d): (i64, i64),
) -> TripRow {
    TripRow {
        household_id: hh,
        home_zone_id: home,
        tour_id: tour,
        primary_purpose: purpose.into(),
        trip_mode: mode.into(),
        depart: hour,
        outbound,
        origin: o,
        destination: d,
    }
}

fn inputs() -> (Vec<TripRow>, BTreeMap<i64, f64>, BTreeMap<i64, f64>) {
    (
        vec![
            row((1, 2), 10, "work", "WALK_LOC", 7, true, (1, 3)), // 6
            row((1, 2), 10, "work", "DRIVE_EXP", 17, false, (3, 1)), // 6
            row((1, 2), 11, "atwork", "WALK_LOC", 12, true, (2, 3)), // 2
            row((1, 2), 12, "shopping", "WALK_LOC", 7, true, (1, 3)), // 4
            row((2, 1), 20, "work", "WALK_LOC", 7, true, (1, 3)), // 1
            row((2, 1), 21, "atwork", "WALK_LOC", 12, true, (2, 3)), // 1
            row((1, 2), 11, "atwork", "DRIVEALONEFREE", 12, true, (2, 3)), // not transit
        ],
        BTreeMap::from([(1, 0.5), (2, 1.0)]),
        BTreeMap::from([(10, 3.0), (11, 1.0), (12, 2.0)]),
    )
}

#[test]
fn fractional_work_and_atwork_use_home_zone_and_preserve_other_trips() {
    let (rows, rates, parts) = inputs();
    let periods = tm_transit::mtc_tm1_periods();
    let (trips, a) =
        accounted_transit_trips(&rows, &rates, &parts, &periods, &[0.0, 0.25, 1.0]).unwrap();
    assert_eq!(a.original_linked_trip_weight, 20.0);
    assert_eq!(a.removed_work_weight, 3.0);
    assert_eq!(a.removed_atwork_weight, 0.5);
    assert_eq!(a.retained_linked_trip_weight, 16.5);
    assert_eq!(
        trips
            .iter()
            .map(|t| (
                t.period.as_str(),
                t.path.as_str(),
                t.origin,
                t.destination,
                t.trips
            ))
            .collect::<Vec<_>>(),
        vec![
            ("AM", "WLK_LOC_WLK", 1, 3, 9.5),
            ("MD", "WLK_LOC_WLK", 2, 3, 2.5),
            ("PM", "WLK_EXP_DRV", 3, 1, 4.5)
        ]
    );
    assert_eq!(a.cells.len(), 6);
    for c in &a.cells {
        assert_eq!(c.original_weight, c.retained_weight + c.removed_weight);
        if c.key.primary_purpose == "shopping" || c.key.home_zone_id == 1 {
            assert_eq!(c.removed_weight, 0.0);
        }
    }
    assert_eq!(
        a.original_linked_trip_weight,
        a.retained_linked_trip_weight + a.removed_work_weight + a.removed_atwork_weight
    );
    let (again, again_a) =
        accounted_transit_trips(&rows, &rates, &parts, &periods, &[0.0, 0.25, 1.0]).unwrap();
    assert_eq!(trips, again);
    assert_eq!(a.csv("uncalibrated"), again_a.csv("uncalibrated"));
}

#[test]
fn zero_share_is_unchanged_and_full_share_removes_both_directions_and_subtours() {
    let (rows, rates, parts) = inputs();
    let periods = tm_transit::mtc_tm1_periods();
    let (zero, a) = accounted_transit_trips(&rows, &rates, &parts, &periods, &[0.0; 3]).unwrap();
    assert_eq!(
        zero,
        transit_trips(&rows, &rates, &parts, &periods).unwrap()
    );
    assert_eq!(a.original_linked_trip_weight, 20.0);
    assert_eq!(a.retained_linked_trip_weight, 20.0);
    assert_eq!(a.removed_work_weight + a.removed_atwork_weight, 0.0);
    let (full, a) = accounted_transit_trips(&rows, &rates, &parts, &periods, &[1.0; 3]).unwrap();
    assert_eq!(full.len(), 1);
    assert_eq!(full[0].path, "WLK_LOC_WLK");
    assert_eq!(full[0].trips, 4.0);
    assert_eq!(a.removed_work_weight, 13.0);
    assert_eq!(a.removed_atwork_weight, 3.0);
    // School, university, and discretionary trips retain their full weight.
    for purpose in ["school", "univ", "escort", "eatout", "othdiscr"] {
        let r = row((1, 2), 11, purpose, "WALK_LOC", 7, true, (1, 3));
        assert_eq!(
            accounted_transit_trips(&[r], &rates, &parts, &periods, &[1.0; 3])
                .unwrap()
                .0[0]
                .trips,
            2.0
        );
    }
    let only_work: Vec<_> = rows
        .into_iter()
        .filter(|r| r.primary_purpose != "shopping")
        .collect();
    assert!(
        accounted_transit_trips(&only_work, &rates, &parts, &periods, &[1.0; 3])
            .unwrap()
            .0
            .is_empty()
    );
}

#[test]
fn accounting_rejects_invalid_weights_and_keeps_uncovered_hours_visible() {
    let (mut rows, mut rates, parts) = inputs();
    let periods = tm_transit::mtc_tm1_periods();
    for share in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
        assert!(
            accounted_transit_trips(&rows, &rates, &parts, &periods, &[share])
                .unwrap_err()
                .contains("invalid out_share")
        );
    }
    for rate in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        rates.insert(1, rate);
        assert!(
            accounted_transit_trips(&rows, &rates, &parts, &periods, &[])
                .unwrap_err()
                .contains("sample rate")
        );
    }
    rates.insert(1, 0.5);
    assert!(
        accounted_transit_trips(&rows, &rates, &parts, &periods, &[0.0])
            .unwrap_err()
            .contains("no outbound share")
    );
    let mut invalid_parts = parts.clone();
    invalid_parts.insert(10, f64::NAN);
    assert!(accounted_transit_trips(&rows, &rates, &invalid_parts, &periods, &[]).is_err());
    invalid_parts.insert(10, f64::INFINITY);
    assert!(
        accounted_transit_trips(&rows, &rates, &invalid_parts, &periods, &[])
            .unwrap_err()
            .contains("non-finite expanded")
    );
    rows.truncate(1);
    rows[0].depart = 3;
    let (trips, a) =
        accounted_transit_trips(&rows, &rates, &parts, &periods, &[0.0, 0.25]).unwrap();
    assert_eq!(trips[0].period, "hour 3");
    assert_eq!(trips[0].trips, 4.5);
    assert_eq!(a.removed_work_weight, 1.5);
}

struct Scratch(std::path::PathBuf);
impl Scratch {
    fn new(label: &str) -> Self {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/agent-r5-fixtures");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = root.join(format!("{label}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, value: &str) {
        std::fs::write(self.0.join(name), value).unwrap();
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn final_csv_reads_household_home_and_primary_purpose_and_writes_accounting() {
    let dir = Scratch::new("csv");
    dir.write(
        "households.csv",
        "household_id,home_zone_id,sample_rate\n1,2,0.5\n",
    );
    dir.write("tours.csv", "tour_id,number_of_participants\n10,3\n");
    dir.write("trips.csv", "household_id,tour_id,trip_mode,origin,destination,depart,outbound,primary_purpose\n1,10,WALK_LOC,1,3,7,true,work\n1,10,DRIVE_EXP,3,1,17,false,atwork\n");
    let (rows, rates, parts) = read_trip_rows(&dir.0).unwrap();
    assert_eq!(rows[0].home_zone_id, 2);
    assert_eq!(rows[1].primary_purpose, "atwork");
    assert!(!rows[1].outbound);
    let (_, a) = accounted_transit_trips(
        &rows,
        &rates,
        &parts,
        &tm_transit::mtc_tm1_periods(),
        &[0.0, 0.25, 1.0],
    )
    .unwrap();
    assert_eq!(a.removed_work_weight, 1.5);
    assert_eq!(a.removed_atwork_weight, 1.5);
    let bytes = a.csv("uncalibrated");
    let mut csv = csv::Reader::from_reader(bytes.as_slice());
    let header = csv.headers().unwrap().clone();
    assert_eq!(header.get(7), Some("original_linked_trip_weight"));
    assert_eq!(header.get(9), Some("removed_linked_trip_weight"));
    let records: Vec<_> = csv.records().map(Result::unwrap).collect();
    assert_eq!(records.len(), 2);
    assert_eq!(&records[0][2], "2");
    assert_eq!(&records[0][6], "0.25");
    assert_eq!(&records[0][7], "6");
    assert_eq!(&records[0][8], "4.5");
    assert_eq!(&records[0][9], "1.5");
    assert!(records[0][10].contains("outside workplace"));
    assert_eq!(&records[0][11], "uncalibrated");
    dir.write("households.csv", "household_id,sample_rate\n1,0.5\n");
    assert!(read_trip_rows(&dir.0).unwrap_err().contains("home_zone_id"));
    dir.write(
        "households.csv",
        "household_id,home_zone_id,sample_rate\n2,2,0.5\n",
    );
    assert!(read_trip_rows(&dir.0).unwrap_err().contains("household 1"));
}

#[test]
fn retained_trips_route_with_transfers_and_summary_counts_boardings_separately() {
    let mut b = FeedBuilder::new();
    b.calendar(
        "WK",
        [true, true, true, true, true, false, false],
        20261101,
        20261130,
    );
    for (id, lon) in [("A", -73.0), ("B", -72.95), ("C", -72.90)] {
        b.stop(id, 44.0, lon);
    }
    b.trip(
        "R1",
        3,
        "WK",
        "one",
        &[("A", "07:00:00"), ("B", "07:10:00")],
    );
    b.trip(
        "R2",
        3,
        "WK",
        "two",
        &[("B", "07:15:00"), ("C", "07:25:00")],
    );
    let feed = b.build();
    let feeds = [FeedInput {
        id: "t",
        feed: &feed,
    }];
    let zones: Vec<_> = [-73.0, -72.95, -72.90]
        .into_iter()
        .enumerate()
        .map(|(k, lon)| Zone {
            id: k as i64 + 1,
            lat: 44.0,
            lon,
        })
        .collect();
    let mut opts = SkimOptions::new(FareConversion {
        to_2000_dollars: 1.0,
        source: "test".into(),
    });
    opts.periods = vec![Period {
        label: "AM".into(),
        start: 6 * 3600,
        end: 7 * 3600,
    }];
    opts.accessibility_periods.clear();
    // One departure at 06:00 catches both vehicles; no averaging noise.
    opts.departure_step = 3600;
    let rows = vec![row((1, 2), 10, "work", "WALK_LOC", 6, true, (1, 3))];
    let rates = BTreeMap::from([(1, 0.5)]);
    let parts = BTreeMap::from([(10, 3.0)]);
    let (original, _) =
        accounted_transit_trips(&rows, &rates, &parts, &opts.periods, &[0.0; 3]).unwrap();
    let (retained, a) =
        accounted_transit_trips(&rows, &rates, &parts, &opts.periods, &[0.0, 0.25, 0.0]).unwrap();
    let mut reference = None;
    for threads in [1, 2] {
        opts.threads = threads;
        let sk = TransitSkimmer::new(&feeds, &zones, opts.clone()).unwrap();
        let walk = sk.straight_line_walk(&zones);
        let before = sk.assign(&zones, &walk, None, &original);
        let after = sk.assign(&zones, &walk, None, &retained);
        assert_eq!(before.linked_trips, 6.0);
        assert_eq!(before.boardings, 12.0);
        assert_eq!(after.linked_trips, 4.5);
        assert_eq!(after.boardings, 9.0);
        assert_eq!(after.transfers[0].transfers, 4.5);
        assert!(after.unloaded.is_empty());
        for r in &after.routes {
            assert_eq!(r.boardings, 4.5);
        }
        let mut summary = summarize(&after, &retained);
        summary.trip_accounting = Some(a.clone());
        assert_eq!(summary.person_trips, 4.5);
        assert_eq!(summary.linked_trips, 4.5);
        assert_eq!(summary.boardings, 9.0);
        assert_eq!(summary.boardings_per_linked_trip, 2.0);
        assert_eq!(summary.not_loaded, 0.0);
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["trip_accounting"]["original_linked_trip_weight"], 6.0);
        assert_eq!(json["trip_accounting"]["retained_linked_trip_weight"], 4.5);
        assert!(json["trip_accounting"].get("cells").is_none());
        assert!(summary.files.contains(ACCOUNTING_FILE));
        let mut legacy = json.clone();
        legacy.as_object_mut().unwrap().remove("trip_accounting");
        assert!(
            serde_json::from_value::<crate::transit::TransitSummary>(legacy)
                .unwrap()
                .trip_accounting
                .is_none()
        );
        let dir = Scratch::new("loads");
        write_tables(&dir.0, &after, "uncalibrated").unwrap();
        let boardings = crate::check::read_transit_boardings(&dir.0)
            .unwrap()
            .unwrap();
        assert_eq!(
            boardings.agencies.iter().map(|a| a.boardings).sum::<f64>(),
            9.0
        );
        let path_bytes = std::fs::read(dir.0.join("transit_paths.csv")).unwrap();
        if let Some((previous, bytes)) = &reference {
            assert_eq!(&after, previous);
            assert_eq!(&path_bytes, bytes);
        }
        reference = Some((after, path_bytes));
        let (full, removed) =
            accounted_transit_trips(&rows, &rates, &parts, &opts.periods, &[1.0; 3]).unwrap();
        let empty_loads = sk.assign(&zones, &walk, None, &full);
        assert_eq!(removed.removed_work_weight, 6.0);
        assert_eq!(empty_loads.linked_trips, 0.0);
        assert_eq!(empty_loads.boardings, 0.0);
        assert!(empty_loads.unloaded.is_empty());
        let mut outside_period = retained.clone();
        outside_period[0].period = "hour 3".into();
        let unavailable = sk.assign(&zones, &walk, None, &outside_period);
        let not_loaded = summarize(&unavailable, &outside_period);
        assert_eq!(not_loaded.person_trips, 4.5);
        assert_eq!(not_loaded.not_loaded, 4.5);
        assert_eq!(not_loaded.boardings, 0.0);
    }
}

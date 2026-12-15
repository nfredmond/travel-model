use super::*;
use crate::external::tests::station;

fn sample() -> ExternalSetup {
    let mut a = station(2, 50.0, 2.0, 3.0);
    a.links = vec![1, 3];
    a.road = "Main, north".into();
    let mut b = station(3, 30.0, 1.0, 0.0);
    b.links = vec![2];
    ExternalSetup {
        zones: 1,
        stations: vec![a, b],
        gated_stations: vec![2],
        reachable_zones: vec![1, 1],
        ..Default::default()
    }
}

fn vehicles(trips: [f64; 9]) -> VehicleClass {
    VehicleClass {
        name: "test".into(),
        pce: 2.0,
        trips: trips.to_vec(),
    }
}

#[test]
fn uses_vehicle_trip_ends_at_both_gates_in_both_directions() {
    let cars = vehicles([5., 2., 3., 4., 0., 6., 7., 8., 0.]);
    let second = vehicles([0., 0., 0., 0., 0., 1., 2., 0., 0.]);
    let periods = vec![vec![cars, second.clone()], vec![second]];
    // A = 2+4+6+8 plus two trips to B. B = 3+7+6+8 plus
    // two more trips from A and four more going to the internal zone.
    assert_eq!(station_demand(&periods, 1, 3).unwrap(), [22., 30.]);
    assert!(station_demand(&periods, 1, 4).is_err());
    assert!(station_demand(&[], 3, 2).is_err());
    for (index, value) in [(4, 1.0), (7, f64::NAN), (1, -2.0)] {
        let mut broken = periods.clone();
        broken[1][0].trips[index] = value;
        assert!(station_demand(&broken, 1, 3).is_err());
    }
}

#[test]
fn compare_link_volumes_with_mean_demand_without_cancelling_station_errors() {
    let e = sample();
    let a = collect(
        &e,
        &[25., 25., 30.],
        &[&[45., 32.], &[55., 28.]],
        "uncalibrated",
    )
    .unwrap();
    assert_eq!(a.totals.assigned_crossings, 80.);
    assert_eq!(a.totals.final_trip_ends, 83.);
    assert_eq!(a.totals.mean_trip_ends, 80.);
    assert_eq!(a.totals.assigned_minus_demand, 0.);
    assert_eq!(a.totals.sum_absolute_differences, 10.);
    assert!(a.totals.gated_stations_below_demand.is_empty());
    let mut r = csv::Reader::from_reader(a.station_csv.as_slice());
    let header = r.headers().unwrap().clone();
    let rows: Vec<_> = r.records().map(Result::unwrap).collect();
    assert_eq!(rows.len(), 2);
    let get = |k: usize, name: &str| {
        rows[k]
            .get(header.iter().position(|h| h == name).unwrap())
            .unwrap()
            .to_owned()
    };
    assert_eq!(get(0, "road"), "Main, north");
    assert_eq!(get(0, "mean_trip_ends"), "50");
    assert_eq!(get(0, "directionally_connected"), "true");
    assert_eq!(get(0, "internal_zones_reachable_both_ways"), "1");
    assert_eq!(get(0, "total_internal_zones"), "1");
    assert_eq!(get(1, "assigned_minus_demand"), "-5");
    assert_eq!(get(1, "model_status"), "uncalibrated");
    assert_eq!(get(1, "hpms_raw_aadt"), "");
    let b = collect(&e, &[20., 25., 20.], &[&[50., 30.]], "").unwrap();
    assert_eq!(b.totals.gated_stations_below_demand, [2]);
}

#[test]
fn fails_on_unknown_or_repeated_crossings_and_missing_demand() {
    let mut e = sample();
    for a in [&[2., 5.][..], &[2., f64::NAN, 3.], &[2., 5., -1.]] {
        assert!(collect(&e, a, &[&[5., 5.]], "").is_err());
    }
    assert!(collect(&e, &[2., 5., 3.], &[], "").is_err());
    assert!(collect(&e, &[2., 5., 3.], &[&[2.]], "").is_err());
    for link in [1, 0, -1, i64::MAX] {
        e.stations[1].links = vec![link];
        assert!(collect(&e, &[2., 5., 3.], &[&[5., 5.]], "").is_err());
    }
}

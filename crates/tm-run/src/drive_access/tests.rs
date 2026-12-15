use super::*;

fn inputs() -> Vec<Table> {
    let mut hh = Table::new("households", "household_id", vec![30]);
    hh.set("sample_rate", Column::F64(vec![0.5])).unwrap();
    hh.set("home_zone_id", Column::I64(vec![2])).unwrap();
    let mut tour = Table::new("tours", "tour_id", vec![6]);
    tour.set("number_of_participants", Column::I64(vec![3]))
        .unwrap();
    let mut trips = Table::new("trips", "trip_id", vec![11, 12, 13, 14, 15]);
    let strings = |s: [&str; 5]| Column::Str(s.map(|v| Some(v.to_string())).to_vec());
    for (name, values) in [
        ("tour_id", Column::I64(vec![6; 5])),
        ("household_id", Column::I64(vec![30; 5])),
        ("origin", Column::I64(vec![1, 3, 1, 1, 1])),
        ("destination", Column::I64(vec![3, 1, 3, 3, 3])),
        (
            "trip_mode",
            strings([
                "DRIVE_LOC",
                "DRIVE_LOC",
                "WALK_LOC",
                "DRIVEALONEFREE",
                "DRIVE_EXP",
            ]),
        ),
        (
            "primary_purpose",
            strings(["work", "atwork", "work", "work", "shopping"]),
        ),
        ("depart", Column::F64(vec![7.0, 17.0, 7.0, 7.0, 7.0])),
        (
            "outbound",
            Column::Bool(vec![true, false, true, true, true]),
        ),
    ] {
        trips.set(name, values).unwrap();
    }
    vec![hh, tour, trips]
}

#[test]
fn one_vehicle_per_party_in_both_directions_after_boundary_removal() {
    let periods = tm_transit::mtc_tm1_periods();
    let data = inputs();
    let cells = parties(&data, &periods, &[0.0, 0.25, 1.0]).unwrap();
    let by_path: BTreeMap<_, _> = cells
        .iter()
        .map(|t| (t.path.as_str(), (t.period.as_str(), t.trips)))
        .collect();
    // Three participants on one joint trip share a car. At 50 percent
    // sample and 25 percent external jobs that is 1.5 cars, not 4.5.
    assert_eq!(by_path.len(), 3);
    assert_eq!(by_path["DRV_LOC_WLK"], ("AM", 1.5));
    assert_eq!(by_path["WLK_LOC_DRV"], ("PM", 1.5));
    assert_eq!(by_path["DRV_EXP_WLK"], ("AM", 2.0));
    let all_out = parties(&data, &periods, &[0.0, 1.0, 0.0]).unwrap();
    assert_eq!(all_out.len(), 1);
    assert_eq!(all_out[0].path, "DRV_EXP_WLK");
    let internal = parties(&data, &periods, &[0.0; 3]).unwrap();
    assert_eq!(internal.iter().map(|r| r.trips).sum::<f64>(), 6.0);
}

fn leg() -> DriveLegLoad {
    DriveLegLoad {
        origin: 1,
        destination: 2,
        transit_origin: 1,
        transit_destination: 3,
        lot_id: "station".into(),
        path: "DRV_LOC_WLK".into(),
        period: "AM".into(),
        depart: 25_200,
        drive_seconds: 600,
        drive_miles: 5.0,
        trips: 0.5,
    }
}

#[test]
fn minute_weights_load_the_lot_zone_only_and_keep_intrazonal_legs_separate() {
    let mut next = leg();
    next.depart += 60;
    let mut back = leg();
    back.period = "PM".into();
    back.path = "WLK_LOC_DRV".into();
    back.origin = 2;
    back.destination = 1;
    back.transit_origin = 3;
    back.transit_destination = 1;
    back.trips = 1.0;
    back.drive_miles = 6.0;
    let mut within = leg();
    within.origin = 2;
    within.transit_origin = 2;
    within.drive_miles = 0.2;
    let legs = Legs::collect(&[leg(), next, back, within], 3.5, 1.0).unwrap();
    let mut demand = vec![vec![]; PERIODS.len()];
    legs.append(&mut demand, 3, 4).unwrap();
    assert_eq!(legs.record.routed_vehicle_legs, 2.5);
    assert_eq!(legs.record.unrouted_vehicle_legs, 1.0);
    assert_eq!(legs.record.intrazonal_vehicle_legs, 0.5);
    assert!((legs.record.free_flow_skim_miles - 11.1).abs() < 1e-12);
    assert_eq!(demand[1][0].name, CLASS);
    assert_eq!(demand[1][0].pce, 1.0);
    assert_eq!(demand[1][0].trips[1], 1.0, "one car to parking");
    assert_eq!(demand[1][0].trips[2], 0.0, "no car on the transit leg");
    assert_eq!(demand[1][0].trips[5], 0.5, "same lot zone");
    assert_eq!(demand[3][0].trips[4], 1.0, "one car home");
    assert_eq!(demand[2][0].trips.iter().sum::<f64>(), 0.0);
    let csv = String::from_utf8(legs.csv("uncalibrated")).unwrap();
    assert_eq!(csv.lines().count(), 4);
    assert!(csv.contains("AM,1,2,station,DRV_LOC_WLK,1,3,1,false,5,uncalibrated"));
}

#[test]
fn accounting_rejects_lost_weight_and_bad_lot_records() {
    assert!(Legs::collect(&[leg()], 1.0, 0.0).is_err());
    let mut bad = leg();
    bad.destination = 4;
    let mut demand = vec![vec![]; PERIODS.len()];
    let legs = Legs::collect(&[bad.clone()], 0.5, 0.0).unwrap();
    assert!(legs.append(&mut demand, 3, 4).is_err());
    bad.trips = f64::NAN;
    assert!(Legs::collect(&[bad], 0.5, 0.0).is_err());
    let data = inputs();
    assert!(parties(&data, &tm_transit::mtc_tm1_periods(), &[0.0]).is_err());
    let mut data = inputs();
    data[2].set("trip_mode", Column::I64(vec![1; 5])).unwrap();
    assert!(parties(&data, &tm_transit::mtc_tm1_periods(), &[]).is_err());
}

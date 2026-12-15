//! The shared tour machinery on the `prototype_mtc` pack, for the parts the
//! mandatory steps do not exercise: tour creation for the non-mandatory,
//! at-work, and joint families with the pack's canonical tour IDs,
//! `extend_table` through the pipeline, and the timetable reaching spec
//! expressions (`tt.*` and the overlap helpers) through the production
//! expression host.
//!
//! `every_tour_and_trip_id_matches_reference` rebuilds every tour ID (all four
//! families) and every trip ID of ActivitySim's final tables with
//! `set_tour_index` and `set_trip_index` and records the result in the
//! parity ledger.

mod pipeline_support;

use std::rc::Rc;

use pipeline_support::{ASIM, CASES, ReferenceCheckpoints, case_config, data_dir, reference_table};
use tm_abm::pipeline::Pipeline;
use tm_abm::scheduling::expressions::{overlap_locals, tt_local};
use tm_abm::tours::canonical_ids::{
    TourIndexKind, canonical_tours, determine_max_trips_per_leg, set_tour_index_with,
    set_trip_index_with,
};
use tm_abm::tours::frequency::{
    AltLabel, FrequencyAlts, TourCounts, process_atwork_subtours, process_joint_tours,
    process_non_mandatory_tours,
};
use tm_abm::tours::table::extend_table;
use tm_core::table::{Column, Table};
use tm_expr::spec::AssignRow;
use tm_expr::value::{Frame, Index};
use tm_timetable::{TddAlts, TimeTable, create_timetable_windows, overlap};

fn pipeline() -> Pipeline {
    Pipeline::new(case_config("regress10"), &[data_dir()]).expect("pipeline")
}

fn pos(labels: &[String], l: &str) -> i64 {
    labels
        .iter()
        .position(|x| x == l)
        .unwrap_or_else(|| panic!("no label {l}")) as i64
}

#[test]
fn other_tour_families_get_canonical_ids() {
    let p = pipeline();
    let labels = canonical_tours(&p).unwrap();
    let n = labels.len() as i64;

    // non-mandatory: person 7 makes two escort tours and one shopping tour
    let mut persons = Table::new("persons", "person_id", vec![7, 8]);
    persons
        .set("household_id", Column::I64(vec![70, 70]))
        .unwrap();
    persons
        .set("home_zone_id", Column::I64(vec![3, 3]))
        .unwrap();
    let counts = TourCounts {
        parent_ids: vec![7],
        tour_types: vec!["escort".into(), "shopping".into()],
        counts: vec![2, 1],
    };
    let nm = process_non_mandatory_tours(&p, &persons, &counts).unwrap();
    assert_eq!(
        nm.index(),
        [
            7 * n + pos(&labels, "escort1"),
            7 * n + pos(&labels, "escort2"),
            7 * n + pos(&labels, "shopping1"),
        ]
    );
    assert_eq!(
        nm.column("household_id").unwrap(),
        &Column::I64(vec![70; 3])
    );
    assert_eq!(nm.column("origin").unwrap(), &Column::I64(vec![3; 3]));
    assert_eq!(nm.column_names().last().map(String::as_str), Some("origin"));

    // at-work: the second work tour of person 8 gets an eat and a business
    // subtour, numbered with the parent's tour number
    let alts =
        FrequencyAlts::read(&p, "atwork_subtour_frequency_alternatives.csv", Some("alt")).unwrap();
    let mut work = Table::new("tours", "tour_id", vec![8 * n + pos(&labels, "work2")]);
    work.set("person_id", Column::I64(vec![8])).unwrap();
    work.set("household_id", Column::I64(vec![70])).unwrap();
    work.set("tour_num", Column::I8(vec![2])).unwrap();
    work.set("destination", Column::I64(vec![12])).unwrap();
    work.set(
        "atwork_subtour_frequency",
        Column::Str(vec![Some("eat_business".into())]),
    )
    .unwrap();
    let sub = process_atwork_subtours(&p, &work, &alts).unwrap();
    assert_eq!(
        sub.index(),
        [
            8 * n + pos(&labels, "eat1_2"),
            8 * n + pos(&labels, "business1_2"),
        ]
    );
    assert_eq!(sub.column("origin").unwrap(), &Column::I64(vec![12, 12]));
    assert!(!sub.has("parent_tour_num"));
    assert_eq!(
        sub.column("parent_tour_id").unwrap(),
        &Column::I64(vec![work.index()[0]; 2])
    );

    // joint: household 70 makes one shopping tour; its point person is 7
    let jalts =
        FrequencyAlts::read(&p, "joint_tour_frequency_alternatives.csv", Some("alt")).unwrap();
    let mut point = Table::new("point_persons", "household_id", vec![70]);
    point.set("person_id", Column::I64(vec![7])).unwrap();
    point.set("home_zone_id", Column::I64(vec![3])).unwrap();
    let joint =
        process_joint_tours(&p, &[70], &[AltLabel::Str("1_Shop".into())], &jalts, &point).unwrap();
    assert_eq!(joint.index(), [7 * n + pos(&labels, "j_shopping1")]);
    assert_eq!(
        joint.column("household_id").unwrap(),
        &Column::I64(vec![70])
    );
}

fn cat(codes: Vec<i32>, cats: &[&str]) -> Column {
    Column::Cat {
        codes,
        categories: cats.iter().map(|s| s.to_string()).collect(),
        ordered: false,
    }
}

#[test]
fn extend_table_appends_with_pandas_dtypes() {
    let mut p = pipeline();
    let mut first = Table::new("tours", "tour_id", vec![10, 11]);
    first
        .set(
            "tour_type",
            cat(vec![0, 1], &["work", "school", "univ", "home", "escort"]),
        )
        .unwrap();
    first.set("start", Column::I8(vec![7, 8])).unwrap();
    first.set("person_id", Column::I64(vec![1, 1])).unwrap();
    let stored = extend_table(&mut p, "tours", first.clone()).unwrap();
    assert_eq!(stored.index(), first.index());
    assert_eq!(
        stored.column("start").unwrap(),
        first.column("start").unwrap()
    );

    let mut more = Table::new("tours", "tour_id", vec![20]);
    more.set("tour_type", cat(vec![0], &["eatout", "escort"]))
        .unwrap();
    more.set("person_id", Column::I64(vec![2])).unwrap();
    let out = extend_table(&mut p, "tours", more).unwrap();
    assert_eq!(out.index(), [10, 11, 20]);
    assert_eq!(out.column_names(), ["tour_type", "start", "person_id"]);
    // union_categoricals(sort_categories=True)
    assert_eq!(
        out.column("tour_type").unwrap(),
        &cat(
            vec![5, 3, 0],
            &["eatout", "escort", "home", "school", "univ", "work"]
        )
    );
    // int8 missing from the new rows becomes float64 (docs/dtype-census.md 6)
    match out.column("start").unwrap() {
        Column::F64(v) => assert!(v[0] == 7.0 && v[1] == 8.0 && v[2].is_nan()),
        other => panic!("start is {other:?}"),
    }
    let kept = p.table("tours").unwrap();
    assert_eq!(kept.index(), out.index());
    assert_eq!(
        kept.column("tour_type").unwrap(),
        out.column("tour_type").unwrap()
    );
    // overlapping IDs are refused
    let mut dup = Table::new("tours", "tour_id", vec![11]);
    dup.set("person_id", Column::I64(vec![3])).unwrap();
    assert!(extend_table(&mut p, "tours", dup).is_err());
}

fn alts() -> TddAlts {
    let mut s = Vec::new();
    let mut e = Vec::new();
    for start in 5..=23 {
        for end in start..=23 {
            s.push(start);
            e.push(end);
        }
    }
    TddAlts::new(&s, &e).unwrap()
}

#[test]
fn timetable_reaches_expressions_through_the_model_host() {
    let a = alts();
    let ids = [1, 2, 3];
    let mut tt = TimeTable::new(
        create_timetable_windows(&ids, &a),
        &a,
        Some("person_windows"),
    )
    .unwrap();
    // person 1 busy 7 to 17 (tdd 47), person 2 busy 8 to 18 (tdd 64)
    tt.assign(&[1, 2], &[47, 64]).unwrap();
    let expect_ends = tt.previous_tour_ends(&[1, 2, 3], &[17, 17, 17]).unwrap();
    let expect_before = tt.adjacent_window_before(&[1, 2, 3], &[18, 9, 9]).unwrap();
    let expect_max = overlap::person_max_window(&tt, &ids).unwrap();

    // The persons frame is df, as in the preprocessors that call the
    // overlap helpers, so their persons-indexed results line up.
    let mut df = Frame::new(Index::new(Some("person_id"), ids.to_vec()));
    df.set("person_id", Column::I64(ids.to_vec()));
    df.set("start", Column::I8(vec![17, 17, 17]));
    df.set("other", Column::I8(vec![18, 9, 9]));
    let df = Rc::new(df);
    let mut persons = Frame::new(Index::new(Some("person_id"), ids.to_vec()));
    persons.set("household_id", Column::I64(vec![5, 5, 6]));
    persons.set("adult", Column::Bool(vec![true, true, false]));
    let rows = |pairs: &[(&str, &str)]| -> Vec<AssignRow> {
        pairs
            .iter()
            .enumerate()
            .map(|(i, (t, e))| AssignRow {
                spec_row: i,
                target: t.to_string(),
                expression: e.to_string(),
            })
            .collect()
    };
    let spec = rows(&[
        ("ends", "tt.previous_tour_ends(df.person_id, df.start)"),
        (
            "before",
            "tt.adjacent_window_before(df.person_id, df.other)",
        ),
        ("mw", "person_max_window(persons)"),
    ]);

    let mut p = pipeline();
    assert!(p.set_timetable(Some(tt)).is_none());
    {
        let mut host = p.host();
        let (k, v) = tt_local();
        host.bind(&k, v);
        for (k, v) in overlap_locals(&["person_max_window"]) {
            host.bind(&k, v);
        }
        host.bind_frame("persons", Rc::new(persons.clone()));
        let (out, raw) =
            tm_expr::assign::assign_variables(&mut host, &spec, df.clone(), None).unwrap();
        assert_eq!(out.column("ends"), Some(&Column::Bool(expect_ends)));
        assert_eq!(out.column("before"), Some(&Column::I32(expect_before)));
        // person_max_window returns a Series on the persons index
        match &raw[2] {
            tm_expr::Value::Array(s) => {
                assert_eq!(s.data, Column::I64(expect_max.values.clone()));
                assert_eq!(s.index.as_ref().unwrap().values, ids.to_vec());
            }
            other => panic!("person_max_window gave {other:?}"),
        }
    }
    // without a timetable the calls fail rather than guess
    let held = p.set_timetable(None).expect("held");
    assert_eq!(held.row_ids(), ids);
    let mut host = p.host();
    let (k, v) = tt_local();
    host.bind(&k, v);
    let err = tm_expr::assign::assign_variables(&mut host, &spec[..1], df, None).unwrap_err();
    assert!(err.message.contains("no timetable"), "{}", err.message);
}

/// The tours of one category, with the columns `set_tour_index` reads and
/// a 0-based index, and the reference tour IDs.
fn tours_of(t: &Table, category: &str) -> (Table, Vec<i64>) {
    let cats = tm_abm::tours::table::labels(t.column("tour_category").unwrap(), "c").unwrap();
    let rows: Vec<usize> = (0..t.len())
        .filter(|&i| cats[i].as_deref() == Some(category))
        .collect();
    let sub = t.take(&rows);
    let ids = sub.index().to_vec();
    let mut out = Table::new("tours", "", (0..rows.len() as i64).collect());
    for c in ["person_id", "tour_type", "tour_type_num"] {
        out.set(c, sub.column(c).unwrap().clone()).unwrap();
    }
    if category == "atwork" {
        // the parent work tour's tour_num (tour_frequency.py:396-403)
        let by_id = t.positions_by_id().unwrap();
        let parent = sub.column("parent_tour_id").unwrap().to_f64().unwrap();
        let nums = t.column("tour_num").unwrap().to_i64().unwrap();
        let pn: Vec<i8> = parent
            .iter()
            .map(|&id| nums[by_id[&(id as i64)]] as i8)
            .collect();
        out.set("parent_tour_num", Column::I8(pn)).unwrap();
    }
    (out, ids)
}

#[test]
fn every_tour_and_trip_id_matches_reference() {
    let p = pipeline();
    let labels = canonical_tours(&p).unwrap();
    let max_trips = determine_max_trips_per_leg(&p).unwrap();
    assert_eq!(max_trips, 4);
    let mut tours_checked = 0;
    let mut trips_checked = 0;
    let mut by_category = std::collections::BTreeMap::new();
    for case in CASES {
        let reference = ReferenceCheckpoints::read(case);
        // Each family as it stood when its tour frequency step created it:
        // joint_tour_participation later replaces a joint tour's person_id
        // (the temporary point person its ID was built from).
        for (category, created_at) in [
            ("mandatory", "mandatory_tour_frequency"),
            ("joint", "joint_tour_frequency"),
            ("non_mandatory", "non_mandatory_tour_frequency"),
            ("atwork", "atwork_subtour_frequency"),
        ] {
            let tours = reference_table(reference.table(created_at, "tours"), "tours");
            let (mut t, expect) = tours_of(&tours, category);
            if t.is_empty() {
                continue;
            }
            let kind = TourIndexKind {
                parent_tour_num_col: (category == "atwork").then_some("parent_tour_num"),
                is_joint: category == "joint",
                is_school_escorting: false,
            };
            set_tour_index_with(&mut t, &labels, kind).unwrap();
            assert_eq!(t.index(), expect.as_slice(), "{case} {category}");
            tours_checked += expect.len();
            *by_category.entry(category).or_insert(0) += expect.len();
        }
        let trips = reference_table(reference.table("stop_frequency", "trips"), "trips");
        let expect = trips.index().to_vec();
        let mut t = Table::new("trips", "", (0..trips.len() as i64).collect());
        for c in ["tour_id", "outbound", "trip_num"] {
            t.set(c, trips.column(c).unwrap().clone()).unwrap();
        }
        set_trip_index_with(&mut t, "tour_id", max_trips).unwrap();
        assert_eq!(t.index(), expect.as_slice(), "{case} trips");
        trips_checked += expect.len();
    }
    let cmp = tm_parity::Comparison {
        criterion: "tour and trip IDs rebuilt by set_tour_index and set_trip_index, exact"
            .to_string(),
        count: tours_checked + trips_checked,
        failures: 0,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: None,
    };
    tm_parity::ledger::check(
        ASIM,
        "Canonical tour and trip IDs (canonical_ids.py)",
        "seed0_all, seed1_all, regress10, each family where it was created",
        &cmp,
        &format!(
            "{} canonical tour labels, {max_trips} trips per leg; {tours_checked} tour IDs ({by_category:?}) and {trips_checked} trip IDs",
            labels.len()
        ),
    );
}

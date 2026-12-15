//! Same-input ActivitySim 1.6.0 comparisons. All lot and mode specs in these
//! fixtures are synthetic test specifications, not a calibrated donor model.
//! Rebuild: reference/upstream/activitysim/.venv/Scripts/python.exe
//! reference/activitysim/build_lot_fixtures.py --out fixtures/lot_choice

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tm_abm::config::{Config, TourModeSettings};
use tm_abm::los::InMemorySkims;
use tm_abm::pipeline::{Pipeline, table_from_frame};
use tm_abm::steps::park_and_ride_lot_choice::{
    Capacity, iterate_with_mode_choice, read_settings, run_park_and_ride_lot_choice,
    setup_pnr_skims,
};
use tm_core::table::Table;
use tm_parity::{
    compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, parquet, tolerances,
};

const NORMAL: &[&str] = &[
    "base0",
    "base1",
    "landfilter",
    "skimfilter",
    "prefilter",
    "chunk",
    "chunk_fraction",
    "chunk_absolute",
    "chunk_ignored",
    "duplicates",
    "emptyfilter",
    "filterquery",
    "singlelot",
    "eet",
    "skipbad",
];
const ITERATIONS: &[&str] = &[
    "iter_latest",
    "iter_random",
    "random1",
    "iter_one",
    "iter_two",
    "iter_spare",
    "iter_scaling",
];
const FAILURES: &[&str] = &[
    "empty",
    "zeroalts",
    "badskim",
    "badquery",
    "unknown",
    "badstrategy",
    "nospaces",
    "nocoef",
    "badutil",
];

fn dir(case: &str) -> PathBuf {
    fixtures::path(&format!("lot_choice/{case}"))
}
fn expected(case: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir(case).join("expected.json")).unwrap())
        .unwrap()
}
fn ints(value: &Value) -> Vec<i64> {
    value
        .as_array()
        .expect("integer array")
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect()
}
fn floats(value: &Value) -> Vec<f64> {
    value
        .as_array()
        .expect("float array")
        .iter()
        .map(|v| {
            v.as_str()
                .map(|s| s.parse::<f64>().unwrap())
                .unwrap_or_else(|| v.as_f64().unwrap())
        })
        .collect()
}
fn bools(value: &Value) -> Vec<bool> {
    value
        .as_array()
        .expect("bool array")
        .iter()
        .map(|v| v.as_bool().unwrap())
        .collect()
}
fn check(case: &str, piece: &str, comparison: tm_parity::Comparison) {
    ledger::check(
        "ActivitySim 1.6.0",
        &format!("Park-and-ride: {piece}"),
        case,
        &comparison,
        "Pinned 8ca6741c, actual upstream lot chooser and tour mode loop. All specifications and data are synthetic tests. Single process; no regional calibration claim.",
    );
}
fn exact<T: PartialEq + Debug>(case: &str, piece: &str, actual: &[T], reference: &[T]) {
    check(
        case,
        &format!("{piece} shape"),
        compare_exact(&[actual.len()], &[reference.len()]),
    );
    if !actual.is_empty() {
        check(case, piece, compare_exact(actual, reference));
    }
}
fn float_check(case: &str, piece: &str, actual: &[f64], reference: &[f64], rng: bool) {
    exact(
        case,
        &format!("{piece} lengths"),
        &[actual.len()],
        &[reference.len()],
    );
    if !actual.is_empty() {
        check(
            case,
            piece,
            if rng {
                compare_f64_bitwise(actual, reference)
            } else {
                compare_f64(actual, reference, tolerances::ACTIVITYSIM_FLOAT)
            },
        );
    }
}
fn load(folder: &Path, name: &str, file: &str) -> Table {
    let index = match name {
        "tours" => "tour_id",
        "households" => "household_id",
        _ => "zone_id",
    };
    parquet::read_path(&folder.join(file)).into_table(name, index)
}
fn pipeline(case: &str) -> (Pipeline, Table, Table, Table) {
    let folder = dir(case);
    let config = Config::open(&[folder.join("configs")]).unwrap();
    let mut p = Pipeline::new(config, &[folder.join("data")]).unwrap();
    let land = load(&folder, "land_use", "input_land_use.parquet");
    let tours = load(&folder, "tours", "input_tours.parquet");
    let households = load(&folder, "households", "input_households.parquet");
    let mut seen = BTreeSet::new();
    let unique = tours.take(
        &tours
            .index()
            .iter()
            .enumerate()
            .filter_map(|(i, &id)| seen.insert(id).then_some(i))
            .collect::<Vec<_>>(),
    );
    p.add_channel("tours", &unique).unwrap();
    for table in [&land, &tours, &households] {
        p.add_table(table.clone()).unwrap();
    }
    let data: Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("skims.json")).unwrap()).unwrap();
    p.load_skims(&InMemorySkims {
        shape: (5, 5),
        zone_ids: Some(land.index().to_vec()),
        matrices: data
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, data)| (name.clone(), floats(data)))
            .collect(),
    })
    .unwrap();
    (p, tours, land, households)
}

#[test]
fn lot_choices_math_and_rng_match_pinned_activitysim() {
    for &case in NORMAL {
        let e = expected(case);
        assert_eq!(e["status"], "ok", "{case}: reference failed: {e}");
        let (mut p, tours, land, _) = pipeline(case);
        let settings = read_settings(&p, "park_and_ride_lot_choice.yaml").unwrap();
        p.rng_mut().begin_step("park_and_ride_lot_choice").unwrap();
        let result = run_park_and_ride_lot_choice(
            &mut p,
            &tours,
            &land,
            &settings,
            "home_zone_id",
            "destination",
            None,
        )
        .unwrap_or_else(|error| panic!("{case}: {error}"));
        exact(
            case,
            "chooser IDs",
            &result.chooser_ids,
            &ints(&e["chooser_ids"]),
        );
        exact(case, "lot IDs", &result.choices, &ints(&e["choices"]));
        exact(
            case,
            "active chooser IDs",
            &result.active_ids,
            &ints(&e["math"]["active_ids"]),
        );
        exact(
            case,
            "chunk sizes",
            &result
                .chunk_sizes
                .iter()
                .map(|&v| v as i64)
                .collect::<Vec<_>>(),
            &ints(&e["math"]["chunk_sizes"]),
        );
        float_check(
            case,
            "utilities",
            &result.utilities,
            &floats(&e["math"]["utilities"]),
            false,
        );
        float_check(
            case,
            "probabilities",
            &result.probabilities,
            &floats(&e["math"]["probabilities"]),
            false,
        );
        float_check(
            case,
            "uniforms",
            &result.uniforms,
            &floats(&e["math"]["uniforms"]),
            true,
        );
        let mut seen = BTreeSet::new();
        let unique = tours
            .index()
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect::<Vec<_>>();
        let probe = p.rng_mut().random_for_ids("tours", &unique, 2).unwrap();
        float_check(
            case,
            "post-call RNG probe",
            &probe,
            &floats(&e["probe"]),
            true,
        );
        exact(
            case,
            "temporary channel removed",
            &[p.rng().channel("pnr_lot_choice").is_none()],
            &[true],
        );
    }
}

#[test]
fn capacity_iterations_match_upstream_modes_lots_occupancy_and_rng() {
    for &case in ITERATIONS {
        let e = expected(case);
        assert_eq!(e["status"], "ok", "{case}: reference failed: {e}");
        let (mut p, _, land, households) = pipeline(case);
        let tours = load(&dir(case), "tours", "before_iteration.parquet");
        let settings = read_settings(&p, "park_and_ride_lot_choice.yaml").unwrap();
        let mode_settings = TourModeSettings::from_settings(
            &p.config().model_settings("tour_mode_choice.yaml").unwrap(),
        )
        .unwrap();
        let skims = setup_pnr_skims("home_zone_id", "destination");
        p.rng_mut().begin_step("tour_mode_choice_simulate").unwrap();
        let result = iterate_with_mode_choice(
            &mut p,
            &tours,
            &land,
            &households,
            &settings,
            |p, segment, iteration| {
                let modes = tm_abm::mode::run_tour_mode_choice_simulate(
                    p,
                    segment,
                    "work",
                    "tour_mode_choice.yaml",
                    &mode_settings,
                    &[],
                    &skims,
                    true,
                    &format!("tour_mode_choice.i{iteration}.work"),
                )?;
                table_from_frame(
                    "tours",
                    &modes.frame("tour_id", "tour_mode", Some("mode_logsum")),
                )
            },
        )
        .unwrap_or_else(|error| panic!("{case}: {error}"));
        let reference = load(&dir(case), "tours", "after_iteration.parquet");
        let positions = result.choices.positions_by_id().unwrap();
        let actual = result.choices.take(
            &reference
                .index()
                .iter()
                .map(|id| positions[id])
                .collect::<Vec<_>>(),
        );
        exact(
            case,
            "iteration final tour IDs",
            actual.index(),
            reference.index(),
        );
        exact(
            case,
            "iteration final lots",
            &actual.column("pnr_zone_id").unwrap().to_i64().unwrap(),
            &reference.column("pnr_zone_id").unwrap().to_i64().unwrap(),
        );
        exact(
            case,
            "iteration final modes",
            &tm_abm::tours::table::labels(actual.column("tour_mode").unwrap(), "mode").unwrap(),
            &tm_abm::tours::table::labels(reference.column("tour_mode").unwrap(), "mode").unwrap(),
        );
        float_check(
            case,
            "iteration mode logsums",
            &actual.column("mode_logsum").unwrap().to_f64().unwrap(),
            &reference.column("mode_logsum").unwrap().to_f64().unwrap(),
            false,
        );
        let iteration = &e["iteration"];
        let selections = iteration["resampled"].as_array().unwrap();
        let expected_selections = selections.iter().map(ints).collect::<Vec<_>>();
        exact(
            case,
            "resampled IDs by iteration",
            &result.resampled_ids,
            &expected_selections,
        );
        let snapshots = iteration["snapshots"].as_array().unwrap();
        let actual_snapshots = result
            .capacity
            .as_ref()
            .map(|c| c.snapshots.as_slice())
            .unwrap_or(&[]);
        exact(
            case,
            "capacity pass count",
            &[actual_snapshots.len()],
            &[snapshots.len()],
        );
        let expected_passes = if selections
            .last()
            .is_some_and(|s| s.as_array().unwrap().is_empty())
        {
            selections.len()
        } else {
            selections.len() + 1
        };
        exact(
            case,
            "mode pass count",
            &[result.passes],
            &[expected_passes],
        );
        for (i, (actual, reference)) in actual_snapshots.iter().zip(snapshots).enumerate() {
            exact(
                case,
                &format!("i{i} capacity zone IDs"),
                &actual.zone_ids,
                &ints(&reference["zone_ids"]),
            );
            exact(
                case,
                &format!("i{i} scaled capacities"),
                &actual.capacities,
                &ints(&reference["capacities"]),
            );
            exact(
                case,
                &format!("i{i} occupancy before removal"),
                &actual.occupancies,
                &ints(&reference["occupancies"]),
            );
            exact(
                case,
                &format!("i{i} full flags"),
                &actual.capacitated,
                &bools(&reference["capacitated"]),
            );
        }
        if let Some(capacity) = &result.capacity {
            float_check(
                case,
                "remaining occupancy",
                &capacity
                    .occupancies
                    .iter()
                    .map(|&v| v as f64)
                    .collect::<Vec<_>>(),
                &floats(&snapshots.last().unwrap()["after_removal"]),
                true,
            );
        }
        let probe = p
            .rng_mut()
            .random_for_ids("tours", tours.index(), 2)
            .unwrap();
        float_check(
            case,
            "iteration RNG probe",
            &probe,
            &floats(&iteration["probe"]),
            true,
        );
    }
}

#[test]
fn upstream_failures_are_rejected() {
    for &case in FAILURES {
        let e = expected(case);
        assert_eq!(
            e["status"], "error",
            "{case}: expected real upstream rejection"
        );
        let (mut p, tours, land, _) = pipeline(case);
        p.rng_mut().begin_step("park_and_ride_lot_choice").unwrap();
        let result = read_settings(&p, "park_and_ride_lot_choice.yaml").and_then(|settings| {
            run_park_and_ride_lot_choice(
                &mut p,
                &tours,
                &land,
                &settings,
                "home_zone_id",
                "destination",
                None,
            )
        });
        exact(case, "rejected invalid call", &[result.is_err()], &[true]);
    }
}

#[test]
fn capacity_thresholds_full_lots_and_zero_probability_draws_match() {
    for case in ["threshold_latest", "threshold_random0", "threshold_random1"] {
        let e = expected(case);
        let (mut p, tours, land, households) = pipeline(case);
        let settings = read_settings(&p, "park_and_ride_lot_choice.yaml").unwrap();
        let mut capacity = Capacity::new(&land, &households, &settings).unwrap();
        p.rng_mut().begin_step("tour_mode_choice_simulate").unwrap();
        capacity.set_choices(&tours).unwrap();
        exact(
            case,
            "threshold scaled capacity",
            &capacity.capacities,
            &ints(&e["capacities"]),
        );
        exact(
            case,
            "threshold initial occupancy",
            &capacity.occupancies,
            &ints(&e["before"]),
        );
        let selected = capacity.select_new_choosers(&mut p, &tours).unwrap();
        exact(
            case,
            "threshold selected tour IDs",
            selected.index(),
            &ints(&e["selected"]),
        );
        exact(
            case,
            "threshold final occupancy",
            &capacity.occupancies,
            &ints(&e["after"]),
        );
        exact(
            case,
            "threshold full flags",
            &capacity.snapshots[0].capacitated,
            &bools(&e["flags"]),
        );
        let lots = run_park_and_ride_lot_choice(
            &mut p,
            &tours,
            &land,
            &settings,
            "home_zone_id",
            "destination",
            Some(&capacity),
        )
        .unwrap();
        exact(
            case,
            "all-full sentinel",
            &lots.choices,
            &ints(&e["choices"]),
        );
        let probe = p
            .rng_mut()
            .random_for_ids("tours", tours.index(), 2)
            .unwrap();
        float_check(
            case,
            "threshold RNG probe",
            &probe,
            &floats(&e["probe"]),
            true,
        );
    }
}

#[test]
fn registered_step_writes_tours() {
    let case = "base1";
    let e = expected(case);
    let (mut p, tours, _, _) = pipeline(case);
    let mut merged = tours.clone();
    tm_abm::pipeline::rename_table(&mut merged, "tours_merged");
    p.add_table(merged).unwrap();
    p.run_step("park_and_ride_lot_choice", |p| {
        let step = tm_abm::steps::step_function("park_and_ride_lot_choice")
            .expect("registered lot-choice step");
        step(p)?;
        let probe = p
            .rng_mut()
            .random_for_ids("tours", tours.index(), 2)
            .unwrap();
        float_check(
            "registered step",
            "RNG probe",
            &probe,
            &floats(&e["probe"]),
            true,
        );
        Ok(())
    })
    .unwrap();
    let after = p.table("tours").unwrap();
    let reference = load(&dir(case), "tours", "after_registered.parquet");
    exact(
        "registered step",
        "actual upstream step lot output",
        &after.column("pnr_zone_id").unwrap().to_i64().unwrap(),
        &reference.column("pnr_zone_id").unwrap().to_i64().unwrap(),
    );
    exact(
        "registered step",
        "output IDs",
        after.index(),
        &ints(&e["chooser_ids"]),
    );
    exact(
        "registered step",
        "output lot IDs",
        &after.column("pnr_zone_id").unwrap().to_i64().unwrap(),
        &ints(&e["choices"]),
    );
    exact(
        "registered step",
        "output dtype",
        &[after.column("pnr_zone_id").unwrap().dtype().numpy_name()],
        &["int64"],
    );
}

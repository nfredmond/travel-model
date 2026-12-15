//! Actual pinned ActivitySim PNR callers, using isolated synthetic fixtures.
//! Rebuild with reference/activitysim/build_pnr_mode_fixtures.py.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::Value;
use tm_abm::config::{Config, TourLocationSettings, TourModeSettings};
use tm_abm::location::logsums::{LogsumModel, compute_location_choice_logsums, setup_skims};
use tm_abm::los::InMemorySkims;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::park_and_ride_lot_choice::setup_pnr_skims;
use tm_core::table::{Column, Table};
use tm_parity::{
    compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, parquet, tolerances,
};

fn dir(case: &str) -> PathBuf {
    fixtures::path(&format!("pnr_mode/{case}"))
}
fn expected(case: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir(case).join("expected.json")).unwrap())
        .unwrap()
}
fn ints(v: &Value) -> Vec<i64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_i64().unwrap())
        .collect()
}
fn floats(v: &Value) -> Vec<f64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| {
            x.as_str()
                .map(|s| s.parse().unwrap())
                .unwrap_or_else(|| x.as_f64().unwrap())
        })
        .collect()
}
fn check(case: &str, piece: &str, c: tm_parity::Comparison) {
    ledger::check(
        "ActivitySim 1.6.0",
        &format!("PNR mode integration: {piece}"),
        case,
        &c,
        "Pinned 8ca6741c actual tour/atwork mode and location-logsum callers, synthetic same inputs. No donor configuration change or regional calibration claim.",
    );
}
fn exact<T: PartialEq + Debug>(case: &str, piece: &str, a: &[T], b: &[T]) {
    check(
        case,
        &format!("{piece} shape"),
        compare_exact(&[a.len()], &[b.len()]),
    );
    if !a.is_empty() {
        check(case, piece, compare_exact(a, b));
    }
}
fn float_check(case: &str, piece: &str, a: &[f64], b: &[f64], rng: bool) {
    check(
        case,
        &format!("{piece} shape"),
        compare_exact(&[a.len()], &[b.len()]),
    );
    if !a.is_empty() {
        check(
            case,
            piece,
            if rng {
                compare_f64_bitwise(a, b)
            } else {
                compare_f64(a, b, tolerances::ACTIVITYSIM_FLOAT)
            },
        );
    }
}
fn load(case: &str, name: &str, file: &str) -> Table {
    let index = match name {
        "tours" => "tour_id",
        "persons" => "person_id",
        "households" => "household_id",
        _ => "zone_id",
    };
    parquet::read_path(&dir(case).join(file)).into_table(name, index)
}
fn pipeline(case: &str) -> (Pipeline, Table, Table) {
    let folder = dir(case);
    let mut p = Pipeline::new(
        Config::open(&[folder.join("configs")]).unwrap(),
        &[folder.join("data")],
    )
    .unwrap();
    for name in [
        "land_use",
        "tours",
        "households",
        "persons",
        "accessibility",
    ] {
        p.add_table(load(case, name, &format!("input_{name}.parquet")))
            .unwrap();
    }
    let tours = p.dataframe("tours").unwrap();
    let land = p.dataframe("land_use").unwrap();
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
    let skims: Value =
        serde_json::from_str(&std::fs::read_to_string(folder.join("skims.json")).unwrap()).unwrap();
    p.load_skims(&InMemorySkims {
        shape: (5, 5),
        zone_ids: Some(land.index().to_vec()),
        matrices: skims
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, data)| (key.clone(), floats(data)))
            .collect(),
    })
    .unwrap();
    (p, tours, unique)
}
fn call(p: &mut Pipeline, kind: &str, tours: &mut Table) -> tm_abm::Result<Option<Vec<f64>>> {
    match kind {
        "tour" => tm_abm::steps::tour_mode_choice::tour_mode_choice_simulate(p).map(|_| None),
        "atwork" => {
            tm_abm::steps::atwork_subtour_mode_choice::atwork_subtour_mode_choice(p).map(|_| None)
        }
        "logsums" => {
            let ms = TourModeSettings::from_settings(
                &p.config().model_settings("tour_mode_choice.yaml")?,
            )?;
            let ls =
                TourLocationSettings::from_settings(&p.config().model_settings("location.yaml")?)?;
            let model = LogsumModel::load(
                p,
                "tour_mode_choice.yaml",
                &ms,
                "work",
                &ls.logsum_preprocessor,
            )?;
            compute_location_choice_logsums(p, tours, "work", &model, &ls).map(Some)
        }
        other => panic!("unknown kind {other}"),
    }
}
fn compare_table(case: &str, a: &Table, b: &Table) {
    exact(case, "output tour IDs", a.index(), b.index());
    exact(
        case,
        "output column names",
        a.column_names(),
        b.column_names(),
    );
    for name in b.column_names() {
        let ac = a.column(name).unwrap();
        let bc = b.column(name).unwrap();
        exact(case, &format!("{name} dtype"), &[ac.dtype()], &[bc.dtype()]);
        match (ac, bc) {
            (
                Column::Cat {
                    codes: x,
                    categories: xc,
                    ordered: xo,
                },
                Column::Cat {
                    codes: y,
                    categories: yc,
                    ordered: yo,
                },
            ) => {
                exact(case, &format!("{name} category codes"), x, y);
                exact(case, &format!("{name} categories"), xc, yc);
                exact(case, &format!("{name} ordered"), &[*xo], &[*yo]);
            }
            (Column::F64(_), _) | (Column::F32(_), _) => float_check(
                case,
                name,
                &ac.to_f64().unwrap(),
                &bc.to_f64().unwrap(),
                false,
            ),
            _ => exact(
                case,
                name,
                std::slice::from_ref(ac),
                std::slice::from_ref(bc),
            ),
        }
    }
}
fn successful(case: &str) {
    let e = expected(case);
    assert_eq!(e["status"], "ok", "{case}: {e}");
    let (mut p, mut tours, unique) = pipeline(case);
    p.rng_mut().begin_step(e["step"].as_str().unwrap()).unwrap();
    let kind = e["kind"].as_str().unwrap();
    let logsums = call(&mut p, kind, &mut tours).unwrap_or_else(|error| panic!("{case}: {error}"));
    let actual = if kind == "logsums" {
        tours
    } else {
        p.dataframe("tours").unwrap()
    };
    let reference = load(case, "tours", "after.parquet");
    compare_table(case, &actual, &reference);
    if let Some(values) = logsums {
        float_check(
            case,
            "location logsums",
            &values,
            &floats(&e["logsums"]),
            false,
        );
    }
    let offsets: Vec<i64> = unique
        .index()
        .iter()
        .map(|id| p.rng().channel("tours").unwrap().offset(*id).unwrap() as i64)
        .collect();
    exact(
        case,
        "post-call RNG offsets",
        &offsets,
        &ints(&e["offsets"]),
    );
    let probe = p
        .rng_mut()
        .random_for_ids("tours", unique.index(), 3)
        .unwrap();
    float_check(
        case,
        "post-call RNG probe",
        &probe,
        &floats(&e["probe"]),
        true,
    );
    exact(
        case,
        "temporary lot channel removed",
        &[p.rng().channel("pnr_lot_choice").is_none()],
        &[true],
    );
    if e.get("occupancy").is_some() {
        let land = p.dataframe("land_use").unwrap();
        let modes =
            tm_abm::tours::table::labels(actual.column("tour_mode").unwrap(), "tour_mode").unwrap();
        let lots = actual.column("pnr_zone_id").unwrap().to_i64().unwrap();
        let occupancy: Vec<i64> = land
            .index()
            .iter()
            .map(|id| {
                modes
                    .iter()
                    .zip(&lots)
                    .filter(|(mode, lot)| mode.as_deref() == Some("PNR") && *lot == id)
                    .count() as i64
            })
            .collect();
        exact(case, "final occupancy", &occupancy, &ints(&e["occupancy"]));
    }
}

#[test]
fn tour_callers_match_upstream_choices_logsums_lots_and_rng() {
    for seed in [0, 1] {
        for variant in [
            "latest",
            "random",
            "one",
            "zero",
            "disabled",
            "nonpnr",
            "eet",
            "one_no_modes",
            "zero_bad_rates",
            "disabled_bad_rates",
        ] {
            successful(&format!("tour_{variant}{seed}"));
        }
    }
}
#[test]
fn atwork_callers_match_upstream_workplace_skims_and_rng() {
    for seed in [0, 1] {
        for variant in ["base", "nonpnr", "inherited", "filter", "eet", "mixed"] {
            successful(&format!("atwork_{variant}{seed}"));
        }
    }
}
#[test]
fn location_logsums_match_upstream_duplicates_and_rng() {
    for seed in [0, 1] {
        for variant in ["base", "duplicates", "filter", "nonpnr"] {
            successful(&format!("logsums_{variant}{seed}"));
        }
    }
}
#[test]
fn callers_reject_upstream_invalid_pnr_inputs() {
    for kind in ["tour", "atwork", "logsums"] {
        for variant in [
            "missing_lot_settings",
            "missing_coef",
            "bad_strategy",
            "missing_mode_coef",
        ] {
            let case = format!("{kind}_{variant}");
            let e = expected(&case);
            assert_eq!(e["status"], "error", "{case}: {e}");
            let (mut p, mut tours, _) = pipeline(&case);
            p.rng_mut().begin_step(e["step"].as_str().unwrap()).unwrap();
            exact(
                &case,
                "reject invalid upstream input",
                &[call(&mut p, kind, &mut tours).is_err()],
                &[true],
            );
        }
    }
    for variant in ["one_bad_rates", "missing_modes"] {
        let case = format!("tour_{variant}");
        let e = expected(&case);
        assert_eq!(e["status"], "error", "{case}: {e}");
        let (mut p, mut tours, _) = pipeline(&case);
        p.rng_mut().begin_step(e["step"].as_str().unwrap()).unwrap();
        exact(
            &case,
            "reject invalid capacity initialization or tally",
            &[call(&mut p, "tour", &mut tours).is_err()],
            &[true],
        );
    }
}

#[test]
fn multi_purpose_iteration_matches_upstream_capacity_snapshots() {
    use tm_abm::mode::{ModeChoices, run_tour_mode_choice_simulate};
    use tm_abm::steps::park_and_ride_lot_choice::{iterate_with_mode_choice, read_settings};
    for seed in [0, 1] {
        for variant in ["latest", "random", "eet"] {
            let case = format!("tour_{variant}{seed}");
            let e = expected(&case);
            let (mut p, tours, unique) = pipeline(&case);
            let pm = tm_abm::steps::tables::persons_merged(&mut p).unwrap();
            let mut merged =
                tm_abm::tours::table::merge_on_right_index(&tours, "person_id", &pm, ("", "_r"))
                    .unwrap();
            let Column::Cat {
                codes, categories, ..
            } = merged.column("tour_type").unwrap()
            else {
                panic!("tour_type")
            };
            let school = categories.iter().position(|c| c == "school").unwrap() as i32;
            let univ = categories.iter().position(|c| c == "univ").unwrap() as i32;
            let university = merged.column("is_university").unwrap().to_f64().unwrap();
            let purpose = Column::Cat {
                codes: codes
                    .iter()
                    .enumerate()
                    .map(|(i, &c)| {
                        if c == school && university[i] != 0.0 {
                            univ
                        } else {
                            c
                        }
                    })
                    .collect(),
                categories: categories.clone(),
                ordered: false,
            };
            let purposes = categories.clone();
            merged.set("tour_purpose", purpose).unwrap();
            let land = p.dataframe("land_use").unwrap();
            let households = p.dataframe("households").unwrap();
            let lot_settings = read_settings(&p, "park_and_ride_lot_choice.yaml").unwrap();
            let mode_settings = TourModeSettings::from_settings(
                &p.config().model_settings("tour_mode_choice.yaml").unwrap(),
            )
            .unwrap();
            let skims = setup_pnr_skims("home_zone_id", "destination");
            p.rng_mut().begin_step("tour_mode_choice_simulate").unwrap();
            let result = iterate_with_mode_choice(
                &mut p,
                &merged,
                &land,
                &households,
                &lot_settings,
                |p, selected, _| {
                    let labels = tm_abm::tours::table::labels(
                        selected.column("tour_purpose")?,
                        "tour_purpose",
                    )?;
                    let mut choices = ModeChoices::default();
                    for purpose in &purposes {
                        let rows = labels
                            .iter()
                            .enumerate()
                            .filter_map(|(i, v)| (v.as_deref() == Some(purpose)).then_some(i))
                            .collect::<Vec<_>>();
                        if rows.is_empty() {
                            continue;
                        }
                        let mut segment = selected.take(&rows);
                        choices.extend(run_tour_mode_choice_simulate(
                            p,
                            &mut segment,
                            purpose,
                            "tour_mode_choice.yaml",
                            &mode_settings,
                            &[],
                            &skims,
                            true,
                            "pnr_segments",
                        )?)?;
                    }
                    tm_abm::pipeline::table_from_frame(
                        "choices",
                        &choices.frame("tour_id", "tour_mode", Some("mode_logsum")),
                    )
                },
            )
            .unwrap();
            let snapshots = e["math"]["snapshots"].as_array().unwrap();
            exact(
                &case,
                "capacity snapshot count",
                &[result.resampled_ids.len()],
                &[snapshots.len()],
            );
            let capacity = result.capacity.unwrap();
            for (i, (actual, reference)) in capacity.snapshots.iter().zip(snapshots).enumerate() {
                exact(
                    &case,
                    &format!("pass {i} resampled IDs"),
                    &result.resampled_ids[i],
                    &ints(&reference["selected"]),
                );
                exact(
                    &case,
                    &format!("pass {i} capacities"),
                    &actual.capacities,
                    &ints(&reference["capacities"]),
                );
                exact(
                    &case,
                    &format!("pass {i} occupancy before removal"),
                    &actual.occupancies,
                    &ints(&reference["before_removal"]),
                );
                let flags = reference["flags"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_bool().unwrap())
                    .collect::<Vec<_>>();
                exact(
                    &case,
                    &format!("pass {i} full flags"),
                    &actual.capacitated,
                    &flags,
                );
            }
            if let Some(snapshot) = snapshots.last() {
                exact(
                    &case,
                    "occupancy after final removal",
                    &capacity.occupancies,
                    &ints(&snapshot["after_removal"]),
                );
            }
            let probe = p
                .rng_mut()
                .random_for_ids("tours", unique.index(), 3)
                .unwrap();
            float_check(
                &case,
                "segmented callback RNG",
                &probe,
                &floats(&e["probe"]),
                true,
            );
        }
    }
}

#[test]
fn every_real_upstream_mode_evaluation_matches_native_utilities() {
    for kind in ["tour", "atwork", "logsums"] {
        for seed in [0, 1] {
            let variants: &[&str] = match kind {
                "tour" => &[
                    "latest", "random", "one", "zero", "disabled", "nonpnr", "eet",
                ],
                "atwork" => &["base", "nonpnr", "inherited", "filter", "eet", "mixed"],
                _ => &["base", "duplicates", "filter", "nonpnr"],
            };
            for variant in variants {
                let case = format!("{kind}_{variant}{seed}");
                let e = expected(&case);
                let (mut p, _, _) = pipeline(&case);
                let settings = TourModeSettings::from_settings(
                    &p.config().model_settings("tour_mode_choice.yaml").unwrap(),
                )
                .unwrap();
                let skims = if *variant == "nonpnr" || *variant == "inherited" {
                    setup_skims(
                        if kind == "logsums" {
                            "candidate_origin"
                        } else if kind == "atwork" {
                            "workplace_zone_id"
                        } else {
                            "home_zone_id"
                        },
                        if kind == "logsums" {
                            "candidate_dest"
                        } else {
                            "destination"
                        },
                    )
                } else {
                    setup_pnr_skims(
                        if kind == "logsums" {
                            "candidate_origin"
                        } else if kind == "atwork" {
                            "workplace_zone_id"
                        } else {
                            "home_zone_id"
                        },
                        if kind == "logsums" {
                            "candidate_dest"
                        } else {
                            "destination"
                        },
                    )
                };
                let evaluations = e["math"]["evaluations"].as_array().unwrap();
                exact(
                    &case,
                    "upstream evaluation captured",
                    &[!evaluations.is_empty()],
                    &[true],
                );
                for (i, evaluation) in evaluations.iter().enumerate() {
                    let table = load(&case, "tours", evaluation["file"].as_str().unwrap());
                    let model = LogsumModel::load(
                        &p,
                        "tour_mode_choice.yaml",
                        &settings,
                        evaluation["purpose"].as_str().unwrap(),
                        "preprocessor",
                    )
                    .unwrap();
                    let mut locals = model.locals;
                    locals.extend(skims.clone());
                    let actual = tm_abm::steps::simulate::eval_utilities(
                        &mut p,
                        &model.spec,
                        Rc::new(tm_expr::Frame::from_table(&table)),
                        &locals,
                    )
                    .unwrap();
                    float_check(
                        &case,
                        &format!("evaluation {i} utilities"),
                        &actual,
                        &floats(&evaluation["utilities"]),
                        false,
                    );
                    exact(
                        &case,
                        &format!("evaluation {i} chooser IDs"),
                        table.index(),
                        &ints(&evaluation["ids"]),
                    );
                    let alternatives: Vec<_> = evaluation["alternatives"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_string())
                        .collect();
                    exact(
                        &case,
                        &format!("evaluation {i} alternatives"),
                        &model.spec.columns,
                        &alternatives,
                    );
                    if let Some(draw) = evaluation.get("choice_draw") {
                        // Replay the real upstream pre-choice offsets. The full
                        // caller tests separately prove how those offsets arise.
                        p.rng_mut().begin_step(e["step"].as_str().unwrap()).unwrap();
                        for (&id, offset) in table.index().iter().zip(ints(&evaluation["offsets"]))
                        {
                            if offset > 0 {
                                p.rng_mut()
                                    .random_for_ids("tours", &[id], offset as usize)
                                    .unwrap();
                            }
                        }
                        let result = tm_abm::mode::simple_simulate_nl(
                            &mut p,
                            Rc::new(tm_expr::Frame::from_table(&table)),
                            &model.spec,
                            model.nest.as_ref().unwrap(),
                            &locals,
                            true,
                            "pnr_replay",
                        )
                        .unwrap();
                        exact(
                            &case,
                            &format!("evaluation {i} mode choices"),
                            &result.choices.iter().map(|&v| v as i64).collect::<Vec<_>>(),
                            &ints(&draw["choices"]),
                        );
                        float_check(
                            &case,
                            &format!("evaluation {i} uniforms"),
                            &result.rands,
                            &floats(&draw["uniforms"]),
                            true,
                        );
                        p.rng_mut().end_step(e["step"].as_str().unwrap()).unwrap();
                    }
                }
            }
        }
    }
}

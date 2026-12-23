use std::collections::BTreeMap;
use std::path::PathBuf;

use tm_abm::config::{CoefficientTemplate, Coefficients};
use tm_check::report::{Cell, Comparison, Table, Unit};

use super::*;

fn configs() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1/configs")
}

fn share(key: &str, target: f64, model: f64) -> Share {
    Share {
        key: key.into(),
        target,
        model,
    }
}

fn nests() -> BTreeMap<String, f64> {
    nest_scales(&configs()).unwrap()
}

#[test]
fn empty_targets_never_mean_every_target_matched() {
    let pass = PassRecord {
        pass: 1,
        shifts: Shifts::default(),
        measures: Measures::default(),
        outside: vec![],
    };
    assert!(!describe_pass(&pass).contains("every target within"));
    let legacy = AdjustRecord {
        passes: vec![pass],
        finished: true,
        reached: true,
        after: Some(Measures::default()),
        ..AdjustRecord::default()
    };
    let summary = summary_json(&legacy);
    assert_eq!(summary["within_tolerance_after_last_pass"], false);
    assert_eq!(summary["fit"]["final_loop"]["unavailable"], 11);
    assert_eq!(summary["fit"]["final_loop"]["all_within"], false);
    assert!(check_summary(&legacy)[0].contains("11 unavailable"));
}

fn complete_measures() -> Measures {
    Measures {
        auto: tm_check::vehicles::CATEGORIES
            .iter()
            .map(|k| share(k, 20.0, 20.0))
            .collect(),
        mode: ["drove_alone", "carpool", "transit", "walk", "bicycle"]
            .iter()
            .map(|k| share(k, 20.0, 20.0))
            .collect(),
        distance: Some(Distance {
            target: 10.0,
            model: 10.0,
        }),
        ..Measures::default()
    }
}

#[test]
fn the_final_fit_rechecks_every_target_and_preserves_a_worse_result() {
    let first = complete_measures();
    let mut last = first.clone();
    last.auto[0].model = 20.5;
    last.auto[1].model = 19.5;
    let mut after = last.clone();
    after.mode[2].model = 0.0;
    after.mode[4].model = 40.0;
    after.distance.as_mut().unwrap().model = 10.21;
    let p = |pass, measures: Measures| PassRecord {
        pass,
        shifts: Shifts::default(),
        outside: outside(&measures),
        measures,
    };
    let rec = AdjustRecord {
        passes: vec![p(1, first), p(2, last)],
        after: Some(after),
        finished: true,
        reached: true,
        ..AdjustRecord::default()
    };
    let summary = summary_json(&rec);
    assert_eq!(summary["within_tolerance_after_last_pass"], true);
    assert_eq!(summary["within_tolerance_after_final_loop"], false);
    let f = &summary["fit"]["final_loop"];
    assert_eq!(f["within"], 8);
    assert_eq!(f["outside"], 3);
    assert_eq!(f["unavailable"], 0);
    assert_eq!(f["rows"][7]["zero_model"], true);
    assert_eq!(f["rows"][7]["difference"], -20.);
    assert!((f["rows"][10]["difference"].as_f64().unwrap() - 2.1).abs() < 1e-12);
    assert!(check_summary(&rec)[0].contains("3 outside"));
    let mut old = summary.clone();
    old.as_object_mut().unwrap().remove("fit");
    assert_eq!(
        serde_json::to_value(fit::from_saved_summary(&old).unwrap()).unwrap(),
        summary["fit"]
    );
    old["settings"]["share_tolerance_points"] = serde_json::json!(1.5);
    assert!(fit::from_saved_summary(&old).is_none());
}

#[test]
fn partial_targets_are_not_a_match_and_zero_distance_is_not_a_denominator() {
    let mut m = complete_measures();
    m.mode.pop();
    m.auto.push(m.auto[0].clone());
    m.distance = Some(Distance {
        target: 0.0,
        model: 0.0,
    });
    let fit = fit::assess(&m);
    assert!(!fit.all_within);
    assert_eq!((fit.within, fit.outside, fit.unavailable), (8, 0, 3));
    assert!(fit.rows[10].difference.is_none());
    assert!(fit.rows[10].reason.as_deref().unwrap().contains("positive"));
    let m = measures_of(&[
        ("vehicles_available", Err("missing ACS ownership".into())),
        ("commute_mode", Err("missing ACS workers".into())),
        ("commute_distance", Err("missing LODES".into())),
    ]);
    let fit = fit::assess(&m);
    assert_eq!(fit.unavailable, 11);
    assert_eq!(fit.rows[6].reason.as_deref(), Some("missing ACS workers"));
    assert_eq!(fit.rows[10].reason.as_deref(), Some("missing LODES"));
}

#[test]
fn later_observations_cannot_substitute_for_the_original_adjustment_target() {
    let mut after = complete_measures();
    let p = PassRecord {
        pass: 1,
        shifts: Shifts::default(),
        outside: vec![],
        measures: after.clone(),
    };
    after.distance = Some(Distance {
        target: 11.,
        model: 11.,
    });
    let report = fit::profile(&[p], Some(&after));
    assert!(report.fixed_skim.all_within);
    assert_eq!(report.final_loop.unavailable, 1);
    assert!(!report.final_loop.all_within);
    assert!(
        report.final_loop.rows[10]
            .reason
            .as_deref()
            .unwrap()
            .contains("changed")
    );
}

// ---------------------------------------------------------------------------
// The update rule
// ---------------------------------------------------------------------------

#[test]
fn the_update_is_the_log_ratio_relative_to_the_reference() {
    let m = Measures {
        auto: vec![
            share("0", 7.0, 5.0),
            share("1", 36.0, 33.0),
            share("2", 41.0, 43.0),
            share("3", 11.5, 14.5),
            share("4+", 4.5, 4.5),
        ],
        mode: vec![
            share("drove_alone", 78.0, 61.0),
            share("carpool", 10.0, 22.0),
            share("transit", 2.3, 4.7),
            share("taxi", 0.0, 2.0),
            share("walk", 7.8, 6.9),
            share("bicycle", 2.1, 3.0),
        ],
        distance: Some(Distance {
            target: 5.4,
            model: 4.7,
        }),
        ..Measures::default()
    };
    let n = nests();
    let u = update(&Shifts::default(), &m, &n, &[]);
    let ln = |x: f64| x.ln();
    let r0 = ln(7.0 / 5.0);
    for (cat, t, mo) in [
        ("1", 36.0, 33.0),
        ("2", 41.0, 43.0),
        ("3", 11.5, 14.5),
        ("4+", 4.5, 4.5),
    ] {
        let want = ln(t / mo) - r0;
        assert!(
            (u.auto[cat] - want).abs() < 1e-12,
            "{cat}: {} {want}",
            u.auto[cat]
        );
    }
    let rda = ln(78.0 / 61.0);
    // Carpool shares the auto nest with drove alone: times its coefficient.
    let theta = n["coef_nest_AUTO"];
    assert_eq!(theta, 0.72);
    let want = theta * (ln(10.0 / 22.0) - rda);
    assert!((u.mode["carpool"] - want).abs() < 1e-12);
    // Walk meets drove alone at the root (coefficient 1).
    let want = ln(7.8 / 6.9) - rda;
    assert!((u.mode["walk"] - want).abs() < 1e-12);
    // Taxi and ride hail are not a target: no shift, even when a share is
    // handed in.
    assert!(!u.mode.contains_key(MODE_LEFT_OUT), "{:?}", u.mode);
    assert_eq!(u.mode.len(), 4);
    // A zero target is aimed at as 0.1 percent, and the step is capped.
    let mut z = m.clone();
    z.mode[5] = share("bicycle", 0.0, 2.0);
    let uz = update(&Shifts::default(), &z, &n, &[]);
    let want = (ln(ZERO_TARGET_PERCENT / 2.0) - rda).max(-MAX_STEP);
    assert!(
        (uz.mode["bicycle"] - want).abs() < 1e-12,
        "{}",
        uz.mode["bicycle"]
    );
    assert_eq!(uz.mode["bicycle"], -MAX_STEP);
    // Model too short: the distance terms weaken by model over target.
    assert!((u.distance_factor - 4.7 / 5.4).abs() < 1e-15);
    // Shifts add up over updates, and a share the model lacks keeps its
    // shift.
    let mut m2 = m.clone();
    m2.mode[2].model = 0.0;
    let u2 = update(&u, &m2, &n, &[]);
    assert_eq!(u2.mode["transit"], u.mode["transit"]);
    assert!((u2.auto["1"] - 2.0 * u.auto["1"]).abs() < 1e-12);
    // The distance step is limited.
    let far = Measures {
        distance: Some(Distance {
            target: 2.0,
            model: 10.0,
        }),
        ..Measures::default()
    };
    assert_eq!(
        update(&Shifts::default(), &far, &n, &[]).distance_factor,
        DISTANCE_RATIO_LIMITS.1
    );
}

#[test]
fn the_distance_step_is_the_secant_after_the_ratio_step() {
    let ln = |x: f64| x.ln();
    let d = |model: f64| Distance {
        target: 5.393,
        model,
    };
    // The first update has no earlier pass: the ratio step.
    let f1 = distance_factor_step(1.0, d(4.7095), &[]);
    assert_eq!(f1, 4.7095 / 5.393);
    // The second: the secant through the two passes, on logs.
    let earlier = [(1.0, 4.7095)];
    let f2 = distance_factor_step(0.8733, d(4.929), &earlier);
    let e = (ln(4.929) - ln(4.7095)) / (ln(0.8733) - ln(1.0));
    assert!(e < -0.3 && e > -0.4, "{e}");
    let want = 0.8733 * ((ln(5.393) - ln(4.929)) / e).exp();
    assert!((f2 - want).abs() < 1e-12, "{f2} {want}");
    // It moves further than the ratio step would, as the measured response
    // is flatter than the ratio step assumes.
    assert!(f2 < 0.8733 * 4.929 / 5.393);
    // The latest earlier pass with a different factor is the one used.
    let f2b = distance_factor_step(0.8733, d(4.929), &[(1.0, 4.7095), (0.8733, 4.9)]);
    assert_eq!(f2b, f2);
    // A response with the wrong sign is noise: the ratio step.
    let f = distance_factor_step(0.8733, d(4.6), &earlier);
    assert_eq!(f, 0.8733 * (4.6 / 5.393));
    // A response flatter than the floor is taken as the floor.
    let f = distance_factor_step(0.9, d(4.71), &earlier);
    let want = 0.9 * ((ln(5.393) - ln(4.71)) / -MIN_DISTANCE_ELASTICITY).exp();
    let want = want.clamp(0.9 * DISTANCE_RATIO_LIMITS.0, 0.9 * DISTANCE_RATIO_LIMITS.1);
    assert!((f - want).abs() < 1e-12, "{f} {want}");
    assert_eq!(f, 0.9 * DISTANCE_RATIO_LIMITS.0);
    // Within the tolerance the factor holds.
    assert_eq!(distance_factor_step(0.62, d(5.32), &earlier), 0.62);
    // The history is each pass's factor and model mean, in order.
    let pass = |k: usize, f: f64, m: f64| PassRecord {
        pass: k,
        shifts: Shifts {
            distance_factor: f,
            ..Shifts::default()
        },
        measures: Measures {
            distance: Some(d(m)),
            ..Measures::default()
        },
        outside: Vec::new(),
    };
    assert_eq!(
        distance_history(&[pass(1, 1.0, 4.7), pass(2, 0.87, 4.9)]),
        [(1.0, 4.7), (0.87, 4.9)]
    );
}

/// A stand-in for the model's mean distance as the factor moves: a constant
/// elasticity, as round 6 measured it under shadow pricing (0.2 to 0.35),
/// with a small alternating error for simulation noise.
fn shadow_priced_mean(d1: f64, elasticity: f64, f: f64, pass: usize) -> f64 {
    let noise = if pass.is_multiple_of(2) { 1.002 } else { 0.998 };
    d1 * f.powf(-elasticity) * noise
}

/// Passes until the mean is within tolerance, at most `MAX_UPDATES + 1`;
/// `ratio_only` updates by the round 6 rule.
fn distance_passes(d1: f64, target: f64, elasticity: f64, ratio_only: bool) -> (usize, f64) {
    let mut f = 1.0;
    let mut earlier: Vec<(f64, f64)> = Vec::new();
    for pass in 1..=MAX_UPDATES + 1 {
        let m = shadow_priced_mean(d1, elasticity, f, pass);
        let dist = Distance { target, model: m };
        let off = (100.0 * (m / target - 1.0)).abs();
        if off <= DISTANCE_TOLERANCE_PERCENT || pass == MAX_UPDATES + 1 {
            return (pass, off);
        }
        let next = if ratio_only {
            distance_factor_step(f, dist, &[])
        } else {
            distance_factor_step(f, dist, &earlier)
        };
        earlier.push((f, m));
        f = next;
    }
    unreachable!()
}

#[test]
fn the_secant_step_reaches_the_distance_tolerance_within_the_cap() {
    // Chittenden-like (model short, response 0.25) and Nevada-like (model
    // long, response 0.3), each against its round 6 target.
    for (d1, target, e) in [(4.71, 5.393, 0.25), (8.48, 6.108, 0.3), (4.71, 5.393, 0.15)] {
        let (n_ratio, off_ratio) = distance_passes(d1, target, e, true);
        let (n_secant, off_secant) = distance_passes(d1, target, e, false);
        // The ratio step alone ends the cap still outside, as in round 6.
        assert_eq!(n_ratio, MAX_UPDATES + 1, "{d1} {e}");
        assert!(off_ratio > DISTANCE_TOLERANCE_PERCENT, "{off_ratio}");
        // The secant step is within the tolerance before the cap.
        assert!(
            off_secant <= DISTANCE_TOLERANCE_PERCENT,
            "{d1} {e}: {off_secant} percent off after {n_secant} passes"
        );
        assert!(n_secant <= 5, "{d1} {e}: {n_secant} passes");
    }
}

/// Shares of a two-level nested logit like the donor's: drove alone and
/// carpool in a nest with coefficient `theta`, transit at the root.
/// ActivitySim divides a leaf's utility by the product of the nest
/// coefficients above it.
fn nested_shares(v: [f64; 3], theta: f64) -> [f64; 3] {
    let (da, cp) = ((v[0] / theta).exp(), (v[1] / theta).exp());
    let auto = theta * (da + cp).ln();
    let (ea, et) = (auto.exp(), v[2].exp());
    let p_auto = ea / (ea + et);
    [
        100.0 * p_auto * da / (da + cp),
        100.0 * p_auto * cp / (da + cp),
        100.0 * et / (ea + et),
    ]
}

#[test]
fn the_update_reaches_targets_of_a_nested_logit_in_a_few_passes() {
    let theta = 0.72;
    let n: BTreeMap<String, f64> = [
        ("coef_nest_AUTO".to_string(), theta),
        ("coef_nest_root".to_string(), 1.0),
    ]
    .into_iter()
    .collect();
    let target = [77.0, 10.0, 13.0];
    // Borrowed constants: drove alone 0 (reference), carpool and transit.
    let base = [0.0, -0.4, -1.5];
    let mut s = Shifts::default();
    let mut passes = 0;
    loop {
        let v = [
            base[0],
            base[1] + s.mode.get("carpool").copied().unwrap_or(0.0),
            base[2] + s.mode.get("transit").copied().unwrap_or(0.0),
        ];
        let p = nested_shares(v, theta);
        let m = Measures {
            mode: vec![
                share("drove_alone", target[0], p[0]),
                share("carpool", target[1], p[1]),
                share("transit", target[2], p[2]),
            ],
            ..Measures::default()
        };
        passes += 1;
        if outside(&m).is_empty() {
            break;
        }
        assert!(
            passes < 8,
            "not within tolerance after {passes} passes: {p:?}"
        );
        s = update(&s, &m, &n, &[]);
    }
    assert!(passes <= 6, "{passes} passes");
    // Without the nest coefficient the first step overshoots the carpool
    // target.
    let p0 = nested_shares(base, theta);
    let m0 = Measures {
        mode: vec![
            share("drove_alone", target[0], p0[0]),
            share("carpool", target[1], p0[1]),
            share("transit", target[2], p0[2]),
        ],
        ..Measures::default()
    };
    let flat: BTreeMap<String, f64> = [
        ("coef_nest_AUTO".to_string(), 1.0),
        ("coef_nest_root".to_string(), 1.0),
    ]
    .into_iter()
    .collect();
    let undamped = update(&Shifts::default(), &m0, &flat, &[]).mode["carpool"];
    let damped = update(&Shifts::default(), &m0, &n, &[]).mode["carpool"];
    let p_undamped = nested_shares([0.0, base[1] + undamped, base[2]], theta)[1];
    let p_damped = nested_shares([0.0, base[1] + damped, base[2]], theta)[1];
    assert!(p0[1] > target[1]);
    assert!(p_undamped < target[1], "{p_undamped}");
    assert!((p_damped - target[1]).abs() < (p_undamped - target[1]).abs());
}

#[test]
fn the_tolerance_is_half_a_point_and_two_percent_of_distance() {
    let mut m = Measures {
        auto: vec![share("0", 7.0, 7.4)],
        mode: vec![share("drove_alone", 77.0, 76.6)],
        distance: Some(Distance {
            target: 5.0,
            model: 5.09,
        }),
        ..Measures::default()
    };
    assert!(outside(&m).is_empty());
    m.auto[0].model = 7.6;
    assert_eq!(outside(&m).len(), 1);
    m.distance = Some(Distance {
        target: 5.0,
        model: 5.11,
    });
    assert_eq!(outside(&m).len(), 2);
}

// ---------------------------------------------------------------------------
// The targets
// ---------------------------------------------------------------------------

fn region_table(rows: &[(&str, f64, f64)], cols: (&str, &str)) -> Table {
    let mut t = Table::new(
        "region",
        "r",
        &[
            (cols.0, "model", Unit::Percent),
            (cols.1, "observed", Unit::Percent),
        ],
    );
    for (k, m, o) in rows {
        t.push(k, k, vec![Cell::Number(*m), Cell::Number(*o)]);
    }
    t
}

#[test]
fn repeat_comparison_requires_the_original_vintage_and_observed_shares() {
    let key = "vehicles_available";
    let mut original = Comparison::new(key, "Vehicles available");
    original.sources.push(tm_check::report::SourceNote {
        dataset: "ACS B25044".into(),
        publisher: "Census Bureau".into(),
        vintage: "2020 to 2024".into(),
        detail: String::new(),
    });
    original.tables.push(region_table(
        &[
            ("0", 5., 7.),
            ("1", 33., 36.),
            ("2", 43., 41.),
            ("3", 14., 12.),
            ("4+", 5., 4.),
        ],
        ("model_share", "acs_share"),
    ));
    let (what, source) = target_text(key, &original);
    let rec = AdjustRecord {
        status: label(std::slice::from_ref(&source)),
        sources: vec![source],
        targets: vec![(key.into(), what)],
        passes: vec![PassRecord {
            pass: 1,
            shifts: Shifts::default(),
            measures: Measures {
                auto: auto_shares(&original).unwrap(),
                ..Measures::default()
            },
            outside: vec![],
        }],
        finished: true,
        ..AdjustRecord::default()
    };
    let root = std::env::temp_dir().join(format!("tm-refresh-adjustment-{}", std::process::id()));
    let inputs = root.join("inputs").join(DIR);
    std::fs::create_dir_all(&inputs).unwrap();
    let path = inputs.join(RECORD_FILE);
    let saved = serde_json::to_vec(&rec).unwrap();
    std::fs::write(&path, &saved).unwrap();
    // A modeled value can change with congestion. Only the observed side is a target.
    original.tables[0].rows[0].cells[0] = Cell::Number(6.);
    original.tables[0].rows[1].cells[0] = Cell::Number(32.);
    let mut rc = RealityCheck {
        model_label: tm_check::UNCALIBRATED_LABEL.into(),
        comparisons: vec![original, Comparison::new("traffic_volumes", "Traffic")],
        not_run: vec![],
        unobserved: vec![],
        traffic_detail: None,
        adjustment: None,
    };
    assert!(relabel_check(&mut rc, &root).unwrap());
    assert_eq!(rc.adjustment.as_ref().unwrap().targets, [key]);
    assert!(rc.comparisons[0].target.is_some());
    assert!(
        crate::check::digest(&rc).comparisons[0]
            .line
            .starts_with(crate::check::TARGET_PREFIX)
    );
    for change in [
        "vintage",
        "shares",
        "both",
        "different table",
        "missing year",
        "missing value",
    ] {
        let mut updated = rc.clone();
        let c = &mut updated.comparisons[0];
        if change == "different table" {
            c.sources[0].dataset = "ACS B25044X".into();
        }
        if matches!(change, "vintage" | "both") {
            c.sources[0].vintage = "2021 to 2025".into();
        }
        if matches!(change, "shares" | "both") {
            c.tables[0].rows[0].cells[1] = Cell::Number(7.01);
            c.tables[0].rows[1].cells[1] = Cell::Number(35.99);
        }
        if change == "missing year" {
            c.sources.clear();
        }
        if change == "missing value" {
            c.tables[0].rows.pop();
        }
        assert!(relabel_check(&mut updated, &root).unwrap());
        let c = &updated.comparisons[0];
        assert!(
            c.target.is_none(),
            "{change} was labeled as the original target"
        );
        assert!(!c.notes.iter().any(|s| s == tm_check::check::TARGET_CAVEAT));
        assert!(c.notes.iter().any(|s| s.contains("may overlap")));
        assert_eq!(updated.model_label, check_label(&rec.status));
        let note = updated.adjustment.as_ref().unwrap();
        assert!(note.targets.is_empty());
        assert!(!note.checks.iter().any(|k| k == key));
        assert!(note.checks.iter().any(|k| k == "traffic_volumes"));
        assert!(note.summary.iter().any(|s| s.contains("may overlap")));
        assert_eq!(
            serde_json::to_value(note).unwrap()["unconfirmed_targets"],
            serde_json::json!([key])
        );
        let digest = crate::check::digest(&updated);
        assert!(digest.comparisons[0].target.is_none());
        let text = crate::check::digest_text(&digest).join("\n");
        assert!(!text.contains(crate::check::TARGET_PREFIX));
        assert!(text.contains("may overlap"));
    }
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(inputs).unwrap();
    std::fs::remove_dir(root.join("inputs")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn targets_are_read_as_the_reality_check_reports_them() {
    let mut v = Comparison::new("vehicles_available", "v");
    v.tables.push(region_table(
        &[
            ("0", 5.3, 7.1),
            ("1", 32.8, 36.1),
            ("2", 42.8, 41.4),
            ("3", 14.5, 11.5),
            ("4+", 4.6, 3.9),
            ("mean", 1.80, 1.69),
        ],
        ("model_share", "acs_share"),
    ));
    let a = auto_shares(&v).unwrap();
    assert_eq!(a.len(), 5);
    assert_eq!(a[0], share("0", 7.1, 5.3));
    assert_eq!(a[4], share("4+", 3.9, 4.6));

    // Commute mode: motorcycle and other means have no model mode, taxi
    // and ride hail are not a target; the five groups are scaled to 100
    // percent on each side.
    let mut c = Comparison::new("commute_mode", "c");
    c.tables.push(region_table(
        &[
            ("drove_alone", 61.4, 77.3),
            ("carpool", 22.0, 9.7),
            ("transit", 4.7, 2.3),
            ("taxi", 2.0, 0.0),
            ("walk", 6.9, 7.8),
            ("bicycle", 3.0, 2.1),
            ("motorcycle", 0.0, 0.1),
            ("other", 0.0, 0.7),
        ],
        ("model_share", "acs_share"),
    ));
    let m = mode_shares(&c).unwrap();
    assert_eq!(m[0].key, MODE_REFERENCE);
    assert_eq!(
        m.iter().map(|s| s.key.as_str()).collect::<Vec<_>>(),
        ["drove_alone", "carpool", "transit", "walk", "bicycle"]
    );
    let acs_five = 77.3 + 9.7 + 2.3 + 7.8 + 2.1;
    assert!((m[0].target - 100.0 * 77.3 / acs_five).abs() < 1e-12);
    let total: f64 = m.iter().map(|s| s.target).sum();
    assert!((total - 100.0).abs() < 1e-9);
    let total: f64 = m.iter().map(|s| s.model).sum();
    assert!((total - 100.0).abs() < 1e-9);
    // The model's 2 percent by taxi or ride hail is left out too.
    let model_five = 61.4 + 22.0 + 4.7 + 6.9 + 3.0;
    assert!((m[1].model - 100.0 * 22.0 / model_five).abs() < 1e-12);

    let mut d = Comparison::new("commute_distance", "d");
    let mut t = Table::new(
        "measures",
        "m",
        &[
            ("model", "Model", Unit::Miles),
            ("lodes", "LODES", Unit::Miles),
        ],
    );
    t.push(
        "mean_straight",
        "x",
        vec![Cell::Number(4.71), Cell::Number(5.39)],
    );
    d.tables.push(t);
    assert_eq!(
        distance_means(&d).unwrap(),
        Distance {
            target: 5.39,
            model: 4.71
        }
    );
    // A missing number is an error, not a zero.
    let mut bad = c.clone();
    bad.tables[0] = region_table(&[("drove_alone", 61.4, 77.3)], ("model_share", "acs_share"));
    assert!(mode_shares(&bad).is_err());
}

// ---------------------------------------------------------------------------
// The adjusted files
// ---------------------------------------------------------------------------

fn some_shifts() -> Shifts {
    Shifts {
        auto: [("1", -0.25), ("2", 0.5), ("3", 0.75), ("4+", -1.0)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        mode: [
            ("carpool", -1.25),
            ("transit", -0.5),
            ("taxi", -2.0),
            ("walk", 0.125),
            ("bicycle", 0.25),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect(),
        distance_factor: 0.8,
    }
}

fn file<'a>(f: &'a AdjustedFiles, name: &str) -> &'a str {
    &f.files.iter().find(|(n, _)| n == name).unwrap().1
}

fn read(name: &str) -> String {
    std::fs::read_to_string(configs().join(name)).unwrap()
}

#[test]
fn the_override_files_change_only_the_adjusted_values() {
    let s = some_shifts();
    let f = adjusted_files(&configs(), &s).unwrap();
    assert_eq!(
        f.files.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        [AUTO_FILE, MODE_TEMPLATE, MODE_FILE, LOCATION_FILE]
    );
    // Auto ownership: four lines differ, each in its value only.
    let (b, a) = (read(AUTO_FILE), file(&f, AUTO_FILE).to_string());
    let diff: Vec<(&str, &str)> = b.lines().zip(a.lines()).filter(|(x, y)| x != y).collect();
    assert_eq!(b.lines().count(), a.lines().count());
    assert_eq!(diff.len(), 4, "{diff:?}");
    let line = format!("coef_cars2_asc,{},F", -1.0846f64 + 0.5);
    let line = line.as_str();
    assert!(
        diff.contains(&("coef_cars2_asc,-1.0846,F", line)),
        "{diff:?}"
    );
    // Workplace location: the seven distance terms times 0.8.
    let c = Coefficients::parse(LOCATION_FILE, file(&f, LOCATION_FILE)).unwrap();
    let cb = Coefficients::parse(LOCATION_FILE, &read(LOCATION_FILE)).unwrap();
    for t in DISTANCE_TERMS {
        let (a, b) = (c.get(t).unwrap(), cb.get(t).unwrap());
        assert!((a - b * 0.8).abs() <= 5e-7, "{t}: {a} {b}");
        // The table holds what the model reads.
        let row = f.changed.iter().find(|x| x.name == t).unwrap();
        assert_eq!(row.adjusted, a);
    }
    assert_eq!(c.get("coef_mode_logsum"), cb.get("coef_mode_logsum"));
    // Tour mode choice: the borrowed file is kept whole, with one row added
    // for each adjusted work constant, and the template's work column names
    // them.
    let mode = file(&f, MODE_FILE);
    assert!(mode.starts_with(&read(MODE_FILE)));
    let n_constants: usize = MODE_GROUPS.iter().map(|g| g.constants.len()).sum();
    assert_eq!(
        mode.lines().count(),
        read(MODE_FILE).lines().count() + n_constants
    );
    let coefs = Coefficients::parse(MODE_FILE, mode).unwrap();
    let v = coefs.get("sr2_ASC_auto_deficient_work_adjusted").unwrap();
    assert!((v - (-0.33803123 - 1.25)).abs() <= 5e-7, "{v}");
    // A constant other purposes share gets a name of its own.
    assert_eq!(coefs.get("sr2_ASC_no_auto_work_adjusted").unwrap(), -1.25);
    assert_eq!(coefs.get("sr2_ASC_no_auto_all").unwrap(), 0.0);
    let t = CoefficientTemplate::parse(MODE_TEMPLATE, file(&f, MODE_TEMPLATE)).unwrap();
    let tb = CoefficientTemplate::parse(MODE_TEMPLATE, &read(MODE_TEMPLATE)).unwrap();
    let w = t.segments.iter().position(|x| x == "work").unwrap();
    for (r, name) in t.names.iter().enumerate() {
        for (k, _) in t.segments.iter().enumerate() {
            let adjusted = k == w
                && MODE_GROUPS
                    .iter()
                    .any(|g| g.constants.contains(&name.as_str()));
            if adjusted {
                assert_eq!(t.cells[r][k], format!("{name}{ADJUSTED_SUFFIX}"));
            } else {
                assert_eq!(t.cells[r][k], tb.cells[r][k], "{name} in {}", t.segments[k]);
            }
        }
    }
    // The table of changes: one row per constant and distance term.
    assert_eq!(f.changed.len(), 4 + n_constants + DISTANCE_TERMS.len());
    // With no shifts, every value is the borrowed one.
    let none = adjusted_files(&configs(), &Shifts::default()).unwrap();
    assert!(none.changed.iter().all(|c| c.adjusted == c.borrowed));
    assert_eq!(file(&none, AUTO_FILE), read(AUTO_FILE));
    assert_eq!(file(&none, LOCATION_FILE), read(LOCATION_FILE));
    // A name that is not on exactly one line is an error.
    let mut v = BTreeMap::new();
    v.insert("coef_not_there".to_string(), 1.0);
    assert!(replace_values(&read(AUTO_FILE), AUTO_FILE, &v).is_err());
}

/// The time and cost coefficients, and every other coefficient but the
/// constants and distance terms the adjustment names, are the borrowed
/// values, for every segment and model the demand model reads them for.
#[test]
fn time_and_cost_coefficients_stay_as_borrowed() {
    let f = adjusted_files(&configs(), &some_shifts()).unwrap();
    let allowed_auto: Vec<&str> = AUTO_CONSTANTS.iter().map(|(_, n)| *n).collect();
    let allowed_mode: Vec<&str> = MODE_GROUPS
        .iter()
        .flat_map(|g| g.constants.iter().copied())
        .collect();
    // Nothing allowed to move is a time, cost, or scale coefficient.
    for n in allowed_auto
        .iter()
        .chain(&allowed_mode)
        .chain(DISTANCE_TERMS.iter())
    {
        let l = n.to_ascii_lowercase();
        for word in [
            "ivt",
            "cost",
            "time",
            "wait",
            "fare",
            "logsum",
            "nest",
            "walk_time",
            "xfer",
        ] {
            assert!(!l.contains(word), "{n} looks like a {word} coefficient");
        }
    }
    let check = |file_name: &str, allowed: &[&str]| {
        let b = Coefficients::parse(file_name, &read(file_name)).unwrap();
        let a = Coefficients::parse(file_name, file(&f, file_name)).unwrap();
        let mut moved = Vec::new();
        for (name, v) in b.names.iter().zip(&b.values) {
            let after = a
                .get(name)
                .unwrap_or_else(|| panic!("{name} is gone from {file_name}"));
            if after != *v {
                moved.push(name.clone());
            }
        }
        for m in &moved {
            assert!(allowed.contains(&m.as_str()), "{file_name}: {m} moved");
        }
        moved
    };
    assert_eq!(check(AUTO_FILE, &allowed_auto).len(), 4);
    assert_eq!(check(LOCATION_FILE, &DISTANCE_TERMS).len(), 7);
    assert!(
        check(MODE_FILE, &[]).is_empty(),
        "no borrowed mode coefficient changes value"
    );
    // Every segment of tour mode choice, as the model reads it.
    let tb = CoefficientTemplate::parse(MODE_TEMPLATE, &read(MODE_TEMPLATE)).unwrap();
    let ta = CoefficientTemplate::parse(MODE_TEMPLATE, file(&f, MODE_TEMPLATE)).unwrap();
    let cb = Coefficients::parse(MODE_FILE, &read(MODE_FILE)).unwrap();
    let ca = Coefficients::parse(MODE_FILE, file(&f, MODE_FILE)).unwrap();
    for seg in &tb.segments {
        let b = tb.segment_coefficients(&cb, seg).unwrap();
        let a = ta.segment_coefficients(&ca, seg).unwrap();
        assert_eq!(a.names, b.names);
        for (k, name) in b.names.iter().enumerate() {
            let moved = a.values[k] != b.values[k];
            let may = seg == WORK_SEGMENT && allowed_mode.contains(&name.as_str());
            assert!(!moved || may, "{seg}: {name} moved");
            if may {
                assert!(moved, "{seg}: {name} did not move");
            }
        }
    }
}

#[test]
fn the_engine_reads_the_adjusted_files_before_the_pack() {
    let dir = std::env::temp_dir().join(format!("tm-adjust-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = adjusted_files(&configs(), &some_shifts()).unwrap();
    for (n, t) in &f.files {
        std::fs::write(dir.join(n), t).unwrap();
    }
    let pack = tm_abm::pack::Pack::open(configs().parent().unwrap()).unwrap();
    let config = pack.config_with_overrides(&[&dir]).unwrap();
    let auto = config.coefficients(AUTO_FILE).unwrap();
    assert!((auto.get("coef_cars2_asc").unwrap() - (-1.0846 + 0.5)).abs() < 1e-12);
    let tm = config.tour_mode_choice().unwrap();
    let work = config
        .segment_coefficients(&tm.logit, WORK_SEGMENT)
        .unwrap();
    let walk = work.get("walk_ASC_no_auto").unwrap();
    assert!((walk - (5.7672157 + 0.125)).abs() < 1e-12, "{walk}");
    // The table records exactly what the model read.
    let row = f
        .changed
        .iter()
        .find(|c| c.name == "walk_ASC_no_auto_work_adjusted")
        .unwrap();
    assert_eq!(row.adjusted, walk);
    let school = config.segment_coefficients(&tm.logit, "school").unwrap();
    let borrowed = tm_abm::pack::Pack::open(configs().parent().unwrap())
        .unwrap()
        .config()
        .unwrap();
    let school_b = borrowed.segment_coefficients(&tm.logit, "school").unwrap();
    assert_eq!(school.values, school_b.values);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// The label
// ---------------------------------------------------------------------------

#[test]
fn the_label_names_the_sources_and_says_not_locally_estimated() {
    let s = label(&[
        "ACS 2020 to 2024 table B25044".to_string(),
        "ACS 2020 to 2024 table B08301".to_string(),
        "LODES 2024".to_string(),
    ]);
    assert_eq!(
        s,
        "uncalibrated model with borrowed coefficients. Constants and distance terms adjusted to ACS 2020 to 2024 tables B25044 and B08301 and LODES 2024. Coefficients are not locally estimated"
    );
    assert!(!s.contains('\u{2014}'));
    assert_eq!(label(&[]), crate::MODEL_STATUS);
    assert!(
        check_label(&s)
            .starts_with("Uncalibrated model with borrowed coefficients. Constants and distance terms adjusted to ACS")
    );
    assert!(PROVISIONAL_STATUS.contains("not locally estimated"));
    // The reality check carries the label everywhere and marks targets.
    let mut rc = tm_check::RealityCheck {
        model_label: tm_check::UNCALIBRATED_LABEL.into(),
        comparisons: vec![
            Comparison::new("vehicles_available", "v"),
            Comparison::new("traffic_volumes", "t"),
        ],
        not_run: Vec::new(),
        unobserved: Vec::new(),
        traffic_detail: None,
        adjustment: None,
    };
    let rec = AdjustRecord {
        status: s.clone(),
        targets: vec![("vehicles_available".into(), "matched".into())],
        finished: true,
        ..AdjustRecord::default()
    };
    tm_check::mark_targets(
        &mut rc,
        &check_label(&rec.status),
        &rec.targets,
        check_summary(&rec),
    );
    assert_eq!(rc.model_label, check_label(&s));
    assert!(
        rc.comparisons
            .iter()
            .all(|c| c.model_label == rc.model_label)
    );
    assert_eq!(rc.comparisons[0].target.as_deref(), Some("matched"));
    assert_eq!(rc.comparisons[1].target, None);
    let a = rc.adjustment.as_ref().unwrap();
    assert_eq!(a.targets, ["vehicles_available"]);
    assert!(a.checks.contains(&"traffic_volumes".to_string()));
    assert!(a.summary.iter().any(|l| l.contains("not evidence")));
}

#[test]
fn the_table_lists_every_change_with_before_and_after() {
    let f = adjusted_files(&configs(), &some_shifts()).unwrap();
    let before = Measures {
        auto: vec![share("2", 41.4, 42.8)],
        mode: vec![share("carpool", 9.9, 22.6)],
        distance: Some(Distance {
            target: 5.39,
            model: 4.71,
        }),
        ..Measures::default()
    };
    let mut after = before.clone();
    after.auto[0].model = 41.5;
    after.mode[0].model = 10.1;
    let rows = constant_rows(&f, &before, Some(&after));
    let r = rows
        .iter()
        .find(|r| r.changed.name == "coef_cars2_asc")
        .unwrap();
    assert_eq!(
        (r.target_value, r.model_before, r.model_after),
        (Some(41.4), Some(42.8), Some(41.5))
    );
    let r = rows
        .iter()
        .find(|r| r.changed.name == "sr3p_ASC_auto_sufficient_work_adjusted")
        .unwrap();
    assert_eq!(
        r.changed.replaces.as_deref(),
        Some("sr3p_ASC_auto_sufficient_work")
    );
    // -1.25 utility at -0.0134 per minute: 93.3 minutes of in-vehicle time.
    let minutes = r.change_in_minutes_of_in_vehicle_time.unwrap();
    assert!((minutes - (-1.25 / 0.0134)).abs() < 1e-6, "{minutes}");
    let r = rows
        .iter()
        .find(|r| r.changed.name == "coef_dist_2_5")
        .unwrap();
    assert_eq!(r.unit, "miles");
    let text = String::from_utf8(table_csv(&rows, "st")).unwrap();
    assert_eq!(text.lines().count(), rows.len() + 1);
    assert!(text.starts_with("coefficient,file,replaces,target,borrowed,adjusted,change,"));
}

#[test]
fn values_are_written_as_the_shortest_same_double() {
    assert_eq!(value_text(5.7672157), "5.7672157");
    assert_eq!(value_text(-1.0846 + 0.0), "-1.0846");
    assert_eq!(value_text(2.0), "2");
    assert_eq!(value_text(-0.0), "0");
    assert_eq!(value_text(-0.0000001), "-0.0000001");
}

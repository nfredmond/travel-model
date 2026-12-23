use super::*;
use serde_json::json;

fn study(seed: u64, adjusted: bool, value: Option<f64>) -> Study {
    Study {
        seed,
        adjustment: adjusted.then(|| json!({"max_updates":5})),
        inputs: format!("pair inputs {seed}"),
        frame: Frame {
            build: "build".into(),
            counties: vec!["12345".into()],
            pack: "pack".into(),
            settings: "settings".into(),
            sources: "source".into(),
            network: "network".into(),
            geography: "zones".into(),
            hpms_frame: "hpms".into(),
            hpms_n: 3,
        },
        run: Run {
            model_status: "uncalibrated".into(),
            results_sha256: format!("{seed}-{adjusted}"),
            manifest_sha256: "manifest".into(),
            converged: Some(true),
            assignment_converged: Some(true),
            feedback_stable: Some(true),
        },
        measures: BTreeMap::from([(
            "gap".into(),
            Measurement {
                unit: "percentage points",
                value,
                target: Some((5., "ACS 2024".into())),
            },
        )]),
    }
}

fn complete() -> Selection {
    let mut set = Selection::default();
    for (seed, adjusted, value) in [(5, true, 5.), (2, false, 8.), (2, true, 6.), (5, false, 1.)] {
        set.insert(study(seed, adjusted, Some(value))).unwrap();
    }
    set
}

#[test]
fn total_gap_and_section_error_can_disagree_on_either_side_of_zero() {
    let mut set = Selection::default();
    for (seed, start, end, rmse) in [
        (1, -10., Some(3.), 44.),
        (2, 3., Some(-7.), 33.),
        (3, 3., Some(-3.), 44.),
        (4, -1., None, 55.),
        (5, 5., Some(2.), 40.),
    ] {
        for adjusted in [false, true] {
            let mut s = study(seed, adjusted, None);
            for (key, value) in [
                (
                    "hpms_vmt_difference_pct",
                    if adjusted { end } else { Some(start) },
                ),
                ("hpms_percent_rmse", Some(if adjusted { rmse } else { 40. })),
            ] {
                s.measures.insert(
                    key.into(),
                    Measurement {
                        unit: "percentage points",
                        target: None,
                        value,
                    },
                );
            }
            set.insert(s).unwrap();
        }
    }
    let tradeoffs = set.finish().unwrap().traffic_tradeoffs;
    assert_eq!(tradeoffs.closer_vmt_higher_rmse, ["1"]);
    assert_eq!(tradeoffs.farther_vmt_lower_rmse, ["2"]);
}

#[test]
fn use_paired_changes_in_seed_order_and_the_sample_denominator() {
    let report = complete().finish().unwrap();
    assert!(report.all_converged);
    let m = &report.metrics[0];
    assert_eq!(m.paired, 2);
    assert_eq!(m.values[0].seed, "2");
    assert_eq!(m.values[0].change, Some(-2.));
    assert_eq!(m.values[1].change, Some(4.));
    let s = m.summary.as_ref().unwrap();
    assert_eq!(
        (s.mean_borrowed, s.mean_adjusted, s.mean_change),
        (4.5, 5.5, 1.)
    );
    assert_eq!(s.sd_change, 18_f64.sqrt());
    assert_eq!((s.min_change, s.max_change), (-2., 4.));
    assert_eq!((s.increases, s.decreases), (1, 1));
    let mut other = Selection::default();
    for (seed, adjusted, value) in [(2, true, 6.), (5, false, 1.), (5, true, 5.), (2, false, 8.)] {
        other.insert(study(seed, adjusted, Some(value))).unwrap();
    }
    assert_eq!(
        serde_json::to_vec(&report).unwrap(),
        serde_json::to_vec(&other.finish().unwrap()).unwrap()
    );
}

#[test]
fn reject_duplicate_missing_unpaired_or_changed_conditions() {
    let mut one = Selection::default();
    one.insert(study(1, false, Some(1.))).unwrap();
    one.insert(study(1, true, Some(0.))).unwrap();
    assert!(one.finish().is_err());
    let mut set = complete();
    assert!(set.insert(study(2, false, Some(3.))).is_err());
    set.insert(study(3, true, None)).unwrap();
    assert!(set.finish().unwrap_err().to_string().contains("Seed 3"));
    for reason in [
        "build",
        "counties",
        "pack",
        "settings",
        "source",
        "network",
        "zones",
        "hpms",
        "adjustment",
    ] {
        let mut x = study(3, true, Some(2.));
        match reason {
            "build" => x.frame.build.clear(),
            "counties" => x.frame.counties.clear(),
            "pack" => x.frame.pack.clear(),
            "settings" => x.frame.settings.clear(),
            "source" => x.frame.sources.clear(),
            "network" => x.frame.network.clear(),
            "zones" => x.frame.geography.clear(),
            "hpms" => x.frame.hpms_frame.clear(),
            _ => x.adjustment = Some(json!({})),
        }
        assert!(complete().insert(x).is_err(), "{reason}");
    }
    let mut changed = complete();
    changed.runs.get_mut(&5).unwrap()[0]
        .as_mut()
        .unwrap()
        .inputs
        .clear();
    assert!(
        changed
            .finish()
            .unwrap_err()
            .to_string()
            .contains("population")
    );
    let mut changed = complete();
    changed.runs.get_mut(&5).unwrap()[1]
        .as_mut()
        .unwrap()
        .measures
        .get_mut("gap")
        .unwrap()
        .target = Some((4., "ACS 2024".into()));
    assert!(
        changed
            .finish()
            .unwrap_err()
            .to_string()
            .contains("observed target")
    );
}

#[test]
fn missing_evidence_suppresses_a_pooled_result_and_keeps_failed_pairs() {
    let mut set = complete();
    let next = study(7, false, Some(6.));
    set.insert(next).unwrap();
    let mut next = study(7, true, None);
    next.run.feedback_stable = None;
    set.insert(next).unwrap();
    let report = set.finish().unwrap();
    assert!(!report.all_converged);
    assert_eq!(report.pairs.len(), 3);
    assert_eq!(report.metrics[0].paired, 2);
    assert!(report.metrics[0].summary.is_none());
    assert_eq!(report.metrics[0].values[2].borrowed, Some(6.));
    assert_eq!(report.metrics[0].values[2].change, None);
}

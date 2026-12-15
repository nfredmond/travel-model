use std::path::{Path, PathBuf};

use tm_check::report::Comparison;
use tm_data::region::LonLat;

use super::*;
use crate::assign::{CAPACITY_HOURS, PeriodVolumes};

fn pack() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1")
}

fn opts(telecommute: bool, mtc: bool) -> RunOptions {
    let mut o = RunOptions::new(
        vec!["50007".into()],
        PathBuf::from("out"),
        PathBuf::from("cache"),
        pack(),
    );
    o.telecommute = telecommute;
    o.mtc_volume_delay = mtc;
    o
}

// ---------------------------------------------------------------------------
// What run.json records
// ---------------------------------------------------------------------------

#[test]
fn only_options_that_are_on_are_recorded() {
    // Off: nothing, so a default run's run.json and run key are as before.
    assert_eq!(record_json(&opts(false, false)), None);
    let t = record_json(&opts(true, false)).unwrap();
    assert!(t.get(TELECOMMUTE_KEY).is_some());
    assert!(t.get(MTC_CURVES_KEY).is_none());
    assert_eq!(
        t[TELECOMMUTE_KEY]["pack_options_searched"],
        serde_json::json!(["telecommute_frequency", "work_from_home"])
    );
    let both = record_json(&opts(true, true)).unwrap();
    let mut record = serde_json::json!({ "seed": 1 });
    record[RECORD_KEY] = both;
    assert_eq!(
        used_in(&record),
        Used {
            telecommute: true,
            mtc_volume_delay: true,
            explicit_error_terms: false,
            vehicles: false,
            school_escorting: false,
        }
    );
    assert_eq!(used_in(&serde_json::json!({ "seed": 1 })), Used::default());
    // A missing run folder used none.
    assert_eq!(used(Path::new("no such folder")).unwrap(), Used::default());
}

#[test]
fn texts_are_plain_and_say_uncalibrated() {
    for t in [TELECOMMUTE_TEXT, TELECOMMUTE_CHECK_NOTE, MTC_CURVES_TEXT] {
        assert!(!t.contains('\u{2014}'), "an em dash in {t}");
        assert!(!t.contains("[VERIFY"), "{t}");
    }
    assert!(TELECOMMUTE_TEXT.contains("not calibrated to this region"));
    assert!(TELECOMMUTE_TEXT.contains("sensitivity test, not a forecast"));
    assert!(MTC_CURVES_TEXT.contains("short links"));
    assert!(MTC_CURVES_TEXT.contains("uncalibrated"));
    assert_eq!(change_texts(&opts(false, false)), Vec::<String>::new());
    assert_eq!(change_texts(&opts(true, true)).len(), 2);
    assert!(notices(&opts(false, false)).is_empty());
}

// ---------------------------------------------------------------------------
// Explicit error terms
// ---------------------------------------------------------------------------

#[test]
fn explicit_error_terms_are_recorded_and_said() {
    let mut o = opts(false, false);
    o.explicit_error_terms = true;
    let r = record_json(&o).unwrap();
    assert!(r.get(EXPLICIT_ERROR_TERMS_KEY).is_some());
    assert!(r.get(TELECOMMUTE_KEY).is_none() && r.get(MTC_CURVES_KEY).is_none());
    assert!(
        r[EXPLICIT_ERROR_TERMS_KEY]["logsums"]
            .as_str()
            .unwrap()
            .contains("ln(30)")
    );
    let mut record = serde_json::json!({ "seed": 1 });
    record[RECORD_KEY] = r;
    assert_eq!(
        used_in(&record),
        Used {
            telecommute: false,
            mtc_volume_delay: false,
            explicit_error_terms: true,
            vehicles: false,
            school_escorting: false,
        }
    );
    // The run key, and so the results hash, differ from a default run's.
    assert_ne!(record_json(&o), record_json(&opts(false, false)));
    let changes = change_texts(&o);
    assert_eq!(changes.len(), 1);
    assert!(changes[0].contains("--explicit-error-terms"));
    assert!(changes[0].contains(EXPLICIT_ERROR_TERMS_TEXT));
    assert_eq!(notices(&o)[0].0, "explicit-error-terms");
    for t in [EXPLICIT_ERROR_TERMS_TEXT, EXPLICIT_ERROR_TERMS_LOGSUM_NOTE] {
        assert!(!t.contains('\u{2014}'), "an em dash in {t}");
        assert!(!t.contains("[VERIFY"), "{t}");
    }
    assert!(EXPLICIT_ERROR_TERMS_TEXT.contains("uncalibrated status"));
    assert!(EXPLICIT_ERROR_TERMS_TEXT.contains("same setting and the same seed"));
}

#[test]
fn explicit_error_terms_reach_the_engine_settings() {
    let dir = std::env::temp_dir().join(format!("tm-run-eet-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let shadow = crate::demand::RUN_SHADOW_PRICING;
    let p = tm_abm::pack::Pack::open(pack()).unwrap();
    // Off: the setting is absent, and the engine reads it as off.
    let off = crate::demand::write_overrides(&dir, &pack(), 1, &shadow, Some(0.2), false).unwrap();
    let s = std::fs::read_to_string(dir.join("settings.yaml")).unwrap();
    assert!(!s.contains("use_explicit_error_terms"), "{s}");
    assert!(!off.iter().any(|c| c.contains("use_explicit_error_terms")));
    let c = p.config_with_overrides(&[&dir]).unwrap();
    assert!(c.settings().get("use_explicit_error_terms").is_none());
    // On: true, sample_method unset, and a line in the list of changes.
    let on = crate::demand::write_overrides(&dir, &pack(), 1, &shadow, Some(0.2), true).unwrap();
    let s = std::fs::read_to_string(dir.join("settings.yaml")).unwrap();
    assert!(s.contains("use_explicit_error_terms: true\n"), "{s}");
    assert!(!s.contains("sample_method"), "{s}");
    assert_eq!(on.len(), off.len() + 1);
    assert!(on.last().unwrap().contains("Poisson"));
    let c = p.config_with_overrides(&[&dir]).unwrap();
    assert_eq!(
        c.settings()
            .get("use_explicit_error_terms")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(c.settings().get("sample_method").is_none());
    assert_eq!(c.settings().rng_base_seed().unwrap(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Telecommute frequency reaches the demand model
// ---------------------------------------------------------------------------

#[test]
fn telecommute_adds_its_step_and_keeps_work_from_home() {
    let dir = std::env::temp_dir().join(format!("tm-run-options-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = tm_abm::pack::Pack::open(pack()).unwrap();
    let off = crate::demand::config_dirs(&pack(), &dir, None, &pack_options(&opts(false, false)))
        .unwrap();
    let on =
        crate::demand::config_dirs(&pack(), &dir, None, &pack_options(&opts(true, false))).unwrap();
    // Off: the run's folder, then work from home, as before the option.
    assert_eq!(off, [dir.clone(), p.option_dir("work_from_home").unwrap()]);
    // On: the combined folder first, then telecommute, then work from home.
    let tc = p.option_dir(TELECOMMUTE_OPTION).unwrap();
    assert_eq!(
        on,
        [
            dir.clone(),
            tc.join("with_work_from_home"),
            tc.clone(),
            p.option_dir("work_from_home").unwrap()
        ]
    );
    let models = |dirs: &[PathBuf]| {
        p.config_with_overrides(dirs)
            .unwrap()
            .settings()
            .models()
            .unwrap()
            .unwrap()
    };
    let m_off = models(&off);
    let m_on = models(&on);
    assert!(!m_off.iter().any(|m| m == "telecommute_frequency"));
    let at = |m: &[String], s: &str| m.iter().position(|x| x == s).unwrap();
    assert_eq!(m_on[at(&m_on, "free_parking") + 1], "telecommute_frequency");
    assert_eq!(
        m_on[at(&m_on, "workplace_location") + 1],
        "work_from_home",
        "work from home stays on"
    );
    // The same steps otherwise, in the same order.
    let without: Vec<&String> = m_on
        .iter()
        .filter(|m| *m != "telecommute_frequency")
        .collect();
    assert_eq!(without, m_off.iter().collect::<Vec<_>>());
    // CDAP reads the combined file, with both options' rows.
    let c = p.config_with_overrides(&on).unwrap();
    let cdap = c.file_path("cdap_indiv_and_hhsize1.csv").unwrap();
    assert!(cdap.starts_with(tc.join("with_work_from_home")), "{cdap:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// The reality check
// ---------------------------------------------------------------------------

fn check_with(notes: &[&str]) -> tm_check::RealityCheck {
    let mut commute = Comparison::new("commute_mode", "c");
    commute.notes = notes.iter().map(|s| s.to_string()).collect();
    tm_check::RealityCheck {
        model_label: tm_check::UNCALIBRATED_LABEL.into(),
        comparisons: vec![commute, Comparison::new("traffic_volumes", "t")],
        not_run: Vec::new(),
        unobserved: Vec::new(),
        traffic_detail: None,
        adjustment: None,
    }
}

#[test]
fn the_check_says_commuters_on_the_day_are_fewer_with_telecommute() {
    let hybrid = "Shares compare commuters: model workers with a work tour against ACS workers who did not work from home. The model's work-from-home step decides for the whole day; the ACS asks where a worker usually worked last week, so a hybrid worker counts as a commuter or at home by the usual pattern, and the model has no hybrid workers.";
    // Off: nothing changes.
    let mut rc = check_with(&[hybrid]);
    assert!(!note_check(&mut rc, Used::default()));
    assert_eq!(rc.comparisons[0].notes, [hybrid]);
    // Telecommute on: the note, and no claim that the model has no hybrid
    // workers.
    let mut rc = check_with(&[hybrid]);
    assert!(note_check(
        &mut rc,
        Used {
            telecommute: true,
            mtc_volume_delay: false,
            explicit_error_terms: false,
            vehicles: false,
            school_escorting: false,
        }
    ));
    let n = &rc.comparisons[0].notes;
    assert!(n.contains(&TELECOMMUTE_CHECK_NOTE.to_string()));
    assert!(!n[0].contains("no hybrid workers"), "{}", n[0]);
    assert!(n[0].contains("telecommute step"));
    assert!(rc.comparisons[1].notes.is_empty());
    // MTC's curves: a note on traffic volumes only.
    let mut rc = check_with(&[hybrid]);
    note_check(
        &mut rc,
        Used {
            telecommute: false,
            mtc_volume_delay: true,
            explicit_error_terms: false,
            vehicles: false,
            school_escorting: false,
        },
    );
    assert_eq!(rc.comparisons[0].notes, [hybrid]);
    assert!(rc.comparisons[1].notes[0].starts_with("This run used MTC's volume-delay curves."));
    assert!(rc.comparisons[1].notes[0].contains("short links"));
    assert!(
        rc.comparisons[1].notes[0].contains("curves. Over capacity,"),
        "{}",
        rc.comparisons[1].notes[0]
    );
}

#[test]
fn the_summary_counts_workers_by_frequency() {
    let by: std::collections::BTreeMap<String, usize> = [
        ("".to_string(), 10),
        ("No_Telecommute".to_string(), 60),
        ("1_day_week".to_string(), 20),
    ]
    .into_iter()
    .collect();
    let tours: std::collections::BTreeMap<String, usize> = [
        ("No_Telecommute".to_string(), 45),
        ("1_day_week".to_string(), 12),
    ]
    .into_iter()
    .collect();
    let s = summary_json(&by, &tours);
    let rows = s["workers_by_frequency"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let one = rows
        .iter()
        .find(|r| r["telecommute_frequency"] == "1_day_week")
        .unwrap();
    assert_eq!(one["workers"], 20);
    assert_eq!(one["with_a_work_tour_on_the_modeled_day"], 12);
    assert_eq!(one["share_with_a_work_tour"], 0.6);
    assert!(
        rows[0]["telecommute_frequency"]
            .as_str()
            .unwrap()
            .starts_with("(none")
    );
}

// ---------------------------------------------------------------------------
// MTC's volume-delay curves
// ---------------------------------------------------------------------------

/// A small network with a freeway, an arterial, a collector, and a local
/// street in a loop, two of them one-way.
fn small_network(curves: tm_roadnet::VolumeDelayCurves) -> tm_roadnet::RoadNetwork {
    use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader};
    let node = |id: i64, lon: f64, lat: f64| OsmNode {
        id,
        version: Some(1),
        lat_e7: (lat * 1e7).round() as i32,
        lon_e7: (lon * 1e7).round() as i32,
        in_region: true,
        tags: Default::default(),
    };
    let nodes = vec![
        node(1, -73.0, 44.5),
        node(2, -72.99, 44.5),
        node(3, -72.98, 44.5),
        node(4, -72.98, 44.51),
        node(5, -72.99, 44.51),
        node(6, -72.995, 44.51),
    ];
    let p = |lon: f64, lat: f64| LonLat { lon, lat };
    let square = tm_data::geo::RegionShape::new(
        &[vec![
            p(-74.0, 44.0),
            p(-72.0, 44.0),
            p(-72.0, 45.0),
            p(-74.0, 45.0),
        ]],
        0.0,
    )
    .unwrap();
    let way = |id: i64, ids: Vec<i64>, tags: &[(&str, &str)]| OsmWay {
        id,
        version: Some(1),
        node_ids: ids,
        tags: tags
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let ways = vec![
        way(
            10,
            vec![1, 2],
            &[("highway", "motorway"), ("oneway", "yes")],
        ),
        way(11, vec![2, 3], &[("highway", "primary")]),
        way(12, vec![3, 4], &[("highway", "tertiary")]),
        way(13, vec![4, 5], &[("highway", "residential")]),
        way(
            14,
            vec![5, 1],
            &[("highway", "secondary"), ("oneway", "yes")],
        ),
    ];
    let osm = OsmNetworkData {
        source: OsmSource {
            extract_id: "toy".into(),
            extract_name: "toy".into(),
            extract_method: String::new(),
            pbf_url: String::new(),
            file_url: String::new(),
            data_timestamp_utc: String::new(),
            timestamp_method: String::new(),
            header: PbfHeader::default(),
            pbf_size_bytes: 0,
            pbf_sha256: String::new(),
            md5_verified: false,
            retrieved_utc: String::new(),
        },
        region_name: "toy".into(),
        counties: Vec::new(),
        boundary_year: 2026,
        buffer_m: 0.0,
        nodes,
        ways,
        missing_node_refs: 0,
        undecodable_tag_elements: 0,
        pbf_passes: 1,
        coverage: tm_data::osm::compute_coverage(&[], &[], &square),
        attribution: String::new(),
        license: String::new(),
    };
    let o = tm_roadnet::BuildOptions {
        merge_chains: false,
        volume_delay: curves,
        ..tm_roadnet::BuildOptions::default()
    };
    tm_roadnet::build_network(&osm, None, &o)
}

/// Volumes of two classes (the second at 2 passenger car equivalents) from
/// a little below to well over capacity, different on every link.
fn volumes(net: &tm_roadnet::RoadNetwork, scale: f64) -> PeriodVolumes {
    let n = net.car.links.len();
    let cap: Vec<f64> = net.car.links.iter().map(|l| l.ab.capacity_vph).collect();
    PeriodVolumes {
        ab: vec![
            (0..n)
                .map(|l| scale * cap[l] * (0.7 + 0.37 * l as f64))
                .collect(),
            (0..n).map(|l| scale * 13.0 * (l as f64 + 1.0)).collect(),
        ],
        ba: vec![
            (0..n)
                .map(|l| scale * cap[l] * (1.9 - 0.21 * l as f64))
                .collect(),
            (0..n).map(|l| scale * 7.0 * (l as f64 + 1.0)).collect(),
        ],
        pce: vec![1.0, 2.0],
    }
}

/// `assign::link_times` as it was before MTC's curves were an option
/// (`target/agent-r7run/before/crates/tm-run/src/assign.rs`, lines 248 to
/// 283), kept here to prove the new body gives the same bits on a network
/// with the default curves.
fn link_times_before(
    net: &tm_roadnet::RoadNetwork,
    vols: &PeriodVolumes,
    period: usize,
) -> tm_roadnet::LinkTimes {
    let n = net.car.links.len();
    let cap = CAPACITY_HOURS[period];
    let mut out = tm_roadnet::LinkTimes {
        ab_min: vec![0.0; n],
        ba_min: vec![0.0; n],
    };
    for (dir, target) in [(0usize, &mut out.ab_min), (1, &mut out.ba_min)] {
        let mut t0 = Vec::with_capacity(n);
        let mut c = Vec::with_capacity(n);
        let mut a = Vec::with_capacity(n);
        let mut b = Vec::with_capacity(n);
        let mut v = Vec::with_capacity(n);
        for (l, link) in net.car.links.iter().enumerate() {
            let d = if dir == 0 {
                &link.ab
            } else {
                link.ba.as_ref().unwrap_or(&link.ab)
            };
            t0.push(d.time_min.max(tm_roadnet::zones::MIN_LINK_TIME_MIN));
            c.push(d.capacity_vph * cap);
            a.push(d.bpr_alpha);
            b.push(d.bpr_beta);
            v.push(if dir == 0 {
                vols.pce_ab(l)
            } else {
                vols.pce_ba(l)
            });
        }
        tm_net::vdf::bpr(target, &v, &c, &t0, &a, &b);
    }
    out
}

#[test]
fn link_times_match_the_bpr_expressions_bit_for_bit() {
    let net = small_network(tm_roadnet::VolumeDelayCurves::Bpr);
    assert!(
        net.car.links.len() >= 5,
        "{:?}",
        net.car
            .links
            .iter()
            .map(|l| (l.highway.clone(), l.ba.is_some()))
            .collect::<Vec<_>>()
    );
    assert!(!net.uses_akcelik());
    for scale in [0.0, 0.5, 1.0, 3.0, 4.0] {
        let v = volumes(&net, scale);
        for p in 0..CAPACITY_HOURS.len() {
            let new = crate::assign::link_times(&net, &v, p).unwrap();
            let old = link_times_before(&net, &v, p);
            let bits = |x: &[f64]| x.iter().map(|t| t.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&new.ab_min), bits(&old.ab_min), "AB, period {p}");
            assert_eq!(bits(&new.ba_min), bits(&old.ba_min), "BA, period {p}");
        }
    }
}

#[test]
fn mtc_curves_change_only_akcelik_links_and_follow_the_formula() {
    let bpr = small_network(tm_roadnet::VolumeDelayCurves::Bpr);
    let mtc = small_network(tm_roadnet::VolumeDelayCurves::Mtc);
    assert!(mtc.uses_akcelik());
    // Setting the curves on a saved network gives the built one.
    let mut saved = bpr.clone();
    saved.set_volume_delay_curves(tm_roadnet::VolumeDelayCurves::Mtc);
    assert_eq!(saved.car.links, mtc.car.links);
    let v = volumes(&bpr, 1.0);
    let p = 1;
    let tb = crate::assign::link_times(&bpr, &v, p).unwrap();
    let tm = crate::assign::link_times(&mtc, &v, p).unwrap();
    let mut akcelik = 0;
    for (l, link) in mtc.car.links.iter().enumerate() {
        match &link.ab.akcelik {
            None => assert_eq!(tm.ab_min[l], tb.ab_min[l], "link {l} keeps its BPR curve"),
            Some(k) => {
                akcelik += 1;
                let cap = link.ab.capacity_vph * CAPACITY_HOURS[p];
                let x = v.pce_ab(l) / cap;
                let z = x - 1.0;
                let t0 = link.ab.time_min.max(tm_roadnet::zones::MIN_LINK_TIME_MIN);
                let want = t0 + 15.0 * (z + (z * z + 16.0 * k.delay_h2 * x).sqrt());
                assert!(
                    (tm.ab_min[l] - want).abs() < 1e-9 * want.max(1.0),
                    "link {l}: {} {want}",
                    tm.ab_min[l]
                );
                // Over capacity, at least 30 x (V/C - 1) minutes, whatever
                // the length: the caution in MTC_CURVES_TEXT.
                if x > 1.0 {
                    assert!(tm.ab_min[l] - t0 >= 30.0 * z - 1e-9);
                }
            }
        }
    }
    assert!(akcelik >= 3, "{akcelik} Akcelik links");
}

#[test]
fn network_links_gain_curve_columns_only_with_mtc_curves() {
    let bpr = small_network(tm_roadnet::VolumeDelayCurves::Bpr);
    let text = tm_roadnet::report::car_link_table_csv(&bpr);
    assert_eq!(
        add_curve_columns(text.as_bytes(), &bpr).unwrap(),
        text.as_bytes(),
        "unchanged without MTC's curves"
    );
    let mtc = small_network(tm_roadnet::VolumeDelayCurves::Mtc);
    let text = tm_roadnet::report::car_link_table_csv(&mtc);
    let out = String::from_utf8(add_curve_columns(text.as_bytes(), &mtc).unwrap()).unwrap();
    let mut r = csv::Reader::from_reader(out.as_bytes());
    let h: Vec<String> = r.headers().unwrap().iter().map(str::to_string).collect();
    assert_eq!(&h[h.len() - CURVE_COLUMNS.len()..], CURVE_COLUMNS);
    let rows: Vec<csv::StringRecord> = r.records().map(|x| x.unwrap()).collect();
    assert_eq!(rows.len(), mtc.car.links.len());
    let col = |name: &str| h.iter().position(|x| x == name).unwrap();
    for (row, l) in rows.iter().zip(&mtc.car.links) {
        let curve = &row[col("volume_delay_curve")];
        match &l.ab.akcelik {
            Some(k) => {
                assert_eq!(curve, "akcelik");
                assert_eq!(row[col("ab_akcelik_capclass")], k.capclass.to_string());
                assert_eq!(
                    row[col("ab_akcelik_delay_h2")].parse::<f64>().unwrap(),
                    k.delay_h2
                );
            }
            None => {
                assert_eq!(curve, "bpr");
                assert_eq!(&row[col("ab_akcelik_capclass")], "");
            }
        }
        if l.ba.is_none() {
            assert_eq!(&row[col("ba_akcelik_delay_h2")], "");
        }
    }
    // A table that does not match the network is refused.
    let short = text.lines().take(2).collect::<Vec<_>>().join("\n");
    assert!(add_curve_columns(short.as_bytes(), &mtc).is_err());
}

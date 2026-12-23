//! `travel-model check` (`tm_run::check::recompute`) on a small finished run
//! folder built by hand: the saved zones, road network, and averaged volumes
//! a run leaves in `work/`, final tables of three households, and a data
//! cache that holds no observed data.
//!
//! The original study must stay intact, including when a comparison fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tm_data::geo::RegionShape;
use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader, compute_coverage};
use tm_data::region::LonLat;
use tm_roadnet::{BuildOptions, RoadNetwork, build_network};
use tm_run::assign::PeriodVolumes;
use tm_run::check::{CHECK_FILE, CheckOptions, read_saved_model, recompute, recompute_legacy};
use tm_run::demand::Batching;
use tm_run::feedback::{IterationRecord, PeriodAssignmentRecord};
use tm_run::skims::PERIODS;
use tm_zones::geom::{BBox, Polygon};
use tm_zones::zones::{CentroidMethod, Zone};
use tm_zones::{JobsByBlock, ZoneSystem};

const D: f64 = 0.005;

fn pos(r: f64, c: f64) -> LonLat {
    LonLat {
        lon: -73.20 + c * D,
        lat: 44.50 + r * D,
    }
}

/// A square of four two-way streets, a two-way road that leaves the county
/// to the west, and a one-way street that runs off the edge of the extract
/// to the east (kept as a stub outside the connected network).
fn toy_network() -> RoadNetwork {
    let node = |id: i64, p: LonLat, in_region: bool| OsmNode {
        id,
        version: Some(1),
        lat_e7: (p.lat * 1e7).round() as i32,
        lon_e7: (p.lon * 1e7).round() as i32,
        in_region,
        tags: Default::default(),
    };
    let way = |id: i64, nodes: &[i64], tags: &[(&str, &str)]| OsmWay {
        id,
        version: Some(1),
        node_ids: nodes.to_vec(),
        tags: tags
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let street = |name: &'static str| [("highway", "residential"), ("name", name)];
    let nodes = vec![
        node(1, pos(0.0, 0.0), true),
        node(2, pos(0.0, 1.0), true),
        node(3, pos(1.0, 1.0), true),
        node(4, pos(1.0, 0.0), true),
        node(5, pos(0.0, 2.0), true),
        node(6, pos(0.0, 6.0), false),
        node(7, pos(1.0, -0.5), true),
        node(8, pos(1.0, -4.0), false),
    ];
    let ways = vec![
        way(10, &[1, 2], &street("A Street")),
        way(11, &[2, 3], &street("B Street")),
        way(12, &[3, 4], &street("C Street")),
        way(13, &[4, 1], &street("D Street")),
        way(21, &[4, 7, 8], &street("West Road")),
        way(
            20,
            &[2, 5, 6],
            &[
                ("highway", "residential"),
                ("name", "Way Out"),
                ("oneway", "yes"),
            ],
        ),
    ];
    let ring = vec![
        pos(-1.0, -1.0),
        pos(-1.0, 3.0),
        pos(2.0, 3.0),
        pos(2.0, -1.0),
    ];
    let county = RegionShape::new(&[ring], 0.0).unwrap();
    let coverage = compute_coverage(&nodes, &ways, &county);
    let osm = OsmNetworkData {
        source: OsmSource {
            extract_id: "toy".into(),
            extract_name: "toy".into(),
            extract_method: "built by hand".into(),
            pbf_url: String::new(),
            file_url: String::new(),
            data_timestamp_utc: "2026-11-15T00:00:00Z".into(),
            timestamp_method: "fixed".into(),
            header: PbfHeader::default(),
            pbf_size_bytes: 0,
            pbf_sha256: String::new(),
            md5_verified: false,
            retrieved_utc: "2026-11-15T00:00:00Z".into(),
        },
        region_name: "Toy County".into(),
        counties: vec!["50007".into()],
        boundary_year: 2026,
        buffer_m: 5000.0,
        nodes,
        ways,
        missing_node_refs: 0,
        undecodable_tag_elements: 0,
        pbf_passes: 2,
        coverage,
        attribution: tm_data::osm::OSM_ATTRIBUTION.into(),
        license: tm_data::osm::OSM_LICENSE.into(),
    };
    build_network(&osm, Some(&county), &BuildOptions::default())
}

/// Two zones: the south half of the square (nodes 1 and 2) and the north
/// half (nodes 3 and 4).
fn toy_zones() -> ZoneSystem {
    let zone = |k: usize, geoid: &str, rows: (f64, f64)| {
        let centroid = pos((rows.0 + rows.1) / 2.0, 0.5);
        Zone {
            zone_id: k as u32 + 1,
            geoid: geoid.into(),
            land_area_m2: 1_000_000,
            water_area_m2: 0,
            polygons: vec![Polygon {
                exterior: vec![
                    pos(rows.0, -0.4),
                    pos(rows.0, 1.4),
                    pos(rows.1, 1.4),
                    pos(rows.1, -0.4),
                ],
                holes: Vec::new(),
            }],
            bbox: BBox {
                min_lon: pos(rows.0, -0.4).lon,
                min_lat: pos(rows.0, -0.4).lat,
                max_lon: pos(rows.1, 1.4).lon,
                max_lat: pos(rows.1, 1.4).lat,
            },
            internal_point: centroid,
            centroid,
            centroid_method: CentroidMethod::PeopleAndJobs,
            centroid_moved_inside: false,
            blocks: Vec::new(),
        }
    };
    ZoneSystem {
        region_name: "Toy County".into(),
        boundary_year: 2031,
        block_year: 2029,
        jobs_years: vec!["Vermont 2024".into()],
        zones: vec![
            zone(0, "500070001001", (-0.4, 0.5)),
            zone(1, "500070002001", (0.5, 1.4)),
        ],
        dropped: Vec::new(),
        moved_job_blocks: BTreeMap::new(),
        notices: Vec::new(),
        projection_lat: 44.5,
    }
}

fn write(path: &Path, text: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn pretty(v: &serde_json::Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap();
    s.push('\n');
    s
}

fn pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1")
}

/// A finished run folder as a run leaves it, without a reality check, and
/// the empty data cache it names. `finished` is what the feedback loop's
/// saved state says.
fn toy_run(name: &str, finished: bool) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!("tm-run-check-cmd-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&base).ok();
    let dir = base.join("run");
    let cache = base.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let net = toy_network();
    let links = net.car.links.len();
    assert!(net.car.links.iter().any(|l| !l.core), "the toy has a stub");

    write(
        &dir.join("run.json"),
        pretty(&serde_json::json!({
            "program": "travel-model",
            "model_status": tm_run::MODEL_STATUS,
            "counties": ["50007"],
            "seed": 1,
            "model_pack": {
                "name": "mtc-tm1",
                "sha256_of_files": tm_run::context::folder_digest(&pack_dir()).unwrap(),
            },
        })),
    );
    write(
        &dir.join("summary.json"),
        pretty(&serde_json::json!({
            "model_status": tm_run::MODEL_STATUS,
            "seed": 1,
            "totals": {"person_trips": 4.0, "average_trip_miles": 0.1 + 0.2},
        })),
    );
    write(&dir.join("README.txt"), "a run\n");
    for name in [
        "timings.json",
        "provenance.json",
        "inputs/zones.geojson",
        "results/link_volumes.csv",
        "results/link_volumes.geojson",
        "results/zone_summary.csv",
    ] {
        write(&dir.join(name), "{}\n");
    }
    write(
        &dir.join("notices.json"),
        pretty(&serde_json::json!({
            "model_status": tm_run::MODEL_STATUS,
            "count": 2,
            "warnings": 0,
            "needing_verification": 0,
            "notices": [
                {"stage": "build-zones", "topic": "zones", "severity": "info", "message": "2 zones."},
                {"stage": "write-outputs", "topic": "reality-check", "severity": "info", "message": "An earlier check."},
            ],
        })),
    );
    let results = dir.join("results");
    write(
        &results.join("households.csv"),
        "household_id,home_zone_id,auto_ownership,HHT,sample_rate,model_status\n1,1,0,1,1,x\n2,1,2,4,1,x\n3,2,1,0,1,x\n",
    );
    write(
        &results.join("persons.csv"),
        "person_id,household_id,home_zone_id,workplace_zone_id,model_status\n11,1,1,2,x\n21,2,1,1,x\n31,3,2,2,x\n",
    );
    write(
        &results.join("tours.csv"),
        "tour_id,person_id,household_id,primary_purpose,tour_category,tour_type_num,tour_mode,origin,destination,number_of_participants,model_status\n100,11,1,work,mandatory,1,WALK_LOC,1,2,1,x\n200,21,2,work,mandatory,1,DRIVEALONEFREE,1,1,1,x\n",
    );
    write(
        &results.join("trips.csv"),
        "trip_id,household_id,tour_id,trip_mode,model_status\n1,1,100,WALK_LOC,x\n2,1,100,WALK_LOC,x\n3,2,200,DRIVEALONEFREE,x\n4,2,200,DRIVEALONEFREE,x\n",
    );

    let work = dir.join("work");
    write(
        &work.join("resume.json"),
        pretty(&serde_json::json!({"cache_dir": cache.display().to_string()})),
    );
    let state = work.join("state");
    write(
        &state.join("fetch.json"),
        "{\"region_name\": \"Toy County, VT\"}\n",
    );
    write(
        &state.join("zones.json"),
        serde_json::to_string(&serde_json::json!({
            "zones": toy_zones(),
            "jobs": JobsByBlock {
                columns: Vec::new(),
                blocks: BTreeMap::new(),
                years: Vec::new(),
            },
        }))
        .unwrap(),
    );
    write(
        &state.join("network.json"),
        serde_json::to_string(&net).unwrap(),
    );
    // One full-population iteration: 10 vehicles each way on every link in
    // every period and class.
    let volumes: Vec<PeriodVolumes> = PERIODS
        .iter()
        .map(|_| PeriodVolumes {
            ab: vec![vec![10.0; links]; 3],
            ba: vec![vec![10.0; links]; 3],
            pce: Vec::new(),
        })
        .collect();
    let iteration = IterationRecord {
        iteration: 1,
        sample_share: 1.0,
        households_simulated: 3,
        persons_simulated: 3,
        assignment: PERIODS
            .iter()
            .map(|p| PeriodAssignmentRecord {
                period: (*p).to_string(),
                vehicle_trips: 1.0,
                intrazonal_vehicle_trips: None,
                iterations: 1,
                final_relative_gap: Some(0.0),
                converged: true,
            })
            .collect(),
        volume_change_percent: None,
        volume_change_from_zero: false,
        skim_change_percent: None,
        iterations_averaged: 1,
        shadow_pricing: Vec::new(),
        segments_without_destination: Vec::new(),
        households_skipped: 0,
        batching: Batching::default(),
        converged: false,
        external: None,
        work_from_home: None,
        phase: None,
    };
    write(
        &work.join("feedback").join("state.json"),
        serde_json::to_string(&serde_json::json!({
            "iterations": [iteration],
            "volumes": volumes,
            "averaged": 1,
            "average_is_full": true,
            "last_full_assigned": null,
            "finished": finished,
            "converged": false,
            "stats": null,
        }))
        .unwrap(),
    );
    (dir, cache)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn changed_or_untracked_evidence_cannot_be_resealed() {
    for (case, file) in [
        ("result", "results/trips.csv"),
        ("new-input", "inputs/new.csv"),
        ("observation", "provenance.json"),
        ("network", "work/state/network.json"),
        ("feedback", "work/feedback/state.json"),
        ("cache", "work/resume.json"),
    ] {
        let (dir, _) = toy_run(case, true);
        tm_run::outputs::write_manifest_for(&dir).unwrap();
        let path = dir.join(file);
        let mut bytes = std::fs::read(&path).unwrap_or_default();
        bytes.push(b'\n');
        write(&path, bytes);
        let before = tm_run::context::folder_digest(&dir).unwrap();
        let opts = CheckOptions {
            run_dir: dir.clone(),
            cache_dir: None,
            pack_dir: pack_dir(),
            offline: true,
        };
        let mut messages = Vec::new();
        let result = recompute(&opts, &mut |m| messages.push(m.to_owned()));
        assert!(result.is_err(), "accepted a change to {file}");
        assert!(
            messages.iter().all(|m| !m.contains("cache")),
            "{messages:?}"
        );
        assert_eq!(
            tm_run::context::folder_digest(&dir).unwrap(),
            before,
            "{file}"
        );
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }
}

#[test]
fn refresh_detects_a_change_during_comparison() {
    let (dir, _) = toy_run("during", true);
    tm_run::outputs::write_manifest_for(&dir).unwrap();
    let original = read(&dir.join("manifest.json"));
    let opts = CheckOptions {
        run_dir: dir.clone(),
        cache_dir: None,
        pack_dir: pack_dir(),
        offline: true,
    };
    let mut changed = false;
    let result = recompute(&opts, &mut |msg| {
        if msg.contains("comparing the model") {
            write(&dir.join("results/zone_summary.csv"), "different\n");
            changed = true;
        }
    });
    assert!(changed);
    assert!(result.is_err(), "accepted changed results");
    assert_eq!(read(&dir.join("manifest.json")), original);
    assert!(!dir.join(CHECK_FILE).exists());
    assert!(!dir.join("exports").exists());
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

fn json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&read(path)).unwrap()
}

#[test]
fn check_computes_the_check_for_a_finished_run_and_leaves_the_hash() {
    let (dir, cache) = toy_run("finished", true);
    write(&dir.join(CHECK_FILE), "{\"original\":true}\n");
    let summary_before = read(&dir.join("summary.json"));
    let hash_before = tm_run::outputs::write_manifest_for(&dir).unwrap();
    // A planner can save PNGs and keep notes before repeating the check.
    write(
        &dir.join("exports").join("map-daily-volume.png"),
        "map bytes",
    );
    write(&dir.join("notes.txt"), "field visit");
    let opts = CheckOptions {
        run_dir: dir.clone(),
        // Not named: the command reads the cache the run recorded.
        cache_dir: None,
        pack_dir: pack_dir(),
        offline: true,
    };
    let original = read(&dir.join("manifest.json"));
    let mut steps = Vec::new();
    let report = recompute(&opts, &mut |m| steps.push(m.to_string())).unwrap();
    assert!(
        steps.iter().any(|s| s.contains("congested AM road skim")),
        "{steps:?}"
    );
    assert_eq!(report.cache_dir, cache);
    let export = report.check_file.parent().unwrap();
    assert!(export.starts_with(dir.join("exports")));
    assert!(report.working_files_verified);
    assert_eq!(json(&dir.join(CHECK_FILE))["original"], true);
    assert_eq!(read(&dir.join("manifest.json")), original);

    // The check: the cache holds no observed data, so every comparison is
    // listed as not made, each with why. Nothing stopped.
    let rc = json(&report.check_file);
    assert_eq!(rc["comparisons"].as_array().unwrap().len(), 0);
    let not_run = rc["not_run"].as_array().unwrap();
    assert_eq!(not_run.len(), 7);
    for n in not_run {
        assert!(
            n["reason"]
                .as_str()
                .unwrap()
                .contains("could not be read from the data cache"),
            "{n}"
        );
    }
    assert!(
        rc["model_label"]
            .as_str()
            .unwrap()
            .starts_with("Uncalibrated model")
    );

    assert_eq!(read(&dir.join("summary.json")), summary_before);
    let digest = json(&export.join("digest.json"));
    assert_eq!(digest["file"], CHECK_FILE);
    assert_eq!(digest["not_run"].as_array().unwrap().len(), 7);
    assert_eq!(report.digest.not_run.len(), 7);
    assert_eq!(report.results_hash, hash_before);
    let receipt = json(&export.join("comparison.json"));
    assert_eq!(receipt["results_sha256"], hash_before);
    assert_eq!(
        receipt["original_manifest_sha256"],
        tm_data::sha256::sha256_hex(original.as_bytes())
    );
    assert_eq!(receipt["working_files_verified"], true);
    assert_eq!(receipt["files"].as_array().unwrap().len(), 4);
    for entry in receipt["files"].as_array().unwrap() {
        let path = export.join(entry["path"].as_str().unwrap());
        let (hash, bytes) = tm_data::sha256::sha256_file(&path).unwrap();
        assert_eq!(entry["sha256"], hash);
        assert_eq!(entry["bytes"], bytes);
    }
    assert!(!dir.join("work/ledger.json").exists());
    assert_eq!(read(&dir.join("provenance.json")), "{}\n");
    assert_eq!(
        tm_run::outputs::verify_saved_run(&dir)
            .unwrap()
            .results_sha256,
        hash_before
    );
    let manifest = json(&dir.join("manifest.json"));
    assert_eq!(manifest["results_sha256"], hash_before.as_str());
    assert!(manifest["files"].as_array().unwrap().iter().all(|e| {
        let name = e["path"].as_str().unwrap();
        !name.starts_with("exports/") && name != "notes.txt"
    }));
    assert_eq!(read(&dir.join("exports/map-daily-volume.png")), "map bytes");
    assert_eq!(read(&dir.join("notes.txt")), "field visit");
    let listed = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == CHECK_FILE)
        .expect("the check is listed in the manifest");
    assert_eq!(listed["repeats"], false);

    // The comparison has its own notices. The original keeps both of its notices.
    assert_eq!(json(&dir.join("notices.json"))["count"], 2);
    let notices = json(&export.join("notices.json"));
    let list = notices["notices"].as_array().unwrap();
    let messages: Vec<&str> = list
        .iter()
        .map(|n| n["message"].as_str().unwrap())
        .collect();
    assert!(!messages.contains(&"2 zones."), "{messages:?}");
    assert!(!messages.contains(&"An earlier check."), "{messages:?}");
    let about_check: Vec<&&str> = messages
        .iter()
        .filter(|m| m.starts_with("Reality check: \""))
        .collect();
    assert_eq!(about_check.len(), 7, "{messages:?}");
    assert!(
        messages
            .iter()
            .any(|m| m.contains("computed for this finished run by `travel-model check`")),
        "{messages:?}"
    );
    assert_eq!(notices["count"], list.len());
    assert_eq!(notices["warnings"], 7);

    let again = recompute(&opts, &mut |_| {}).unwrap();
    assert_ne!(report.check_file, again.check_file);
    for file in [
        CHECK_FILE,
        "digest.json",
        "notices.json",
        "observations.json",
    ] {
        assert_eq!(
            read(&export.join(file)),
            read(&again.check_file.parent().unwrap().join(file))
        );
    }
    assert_eq!(read(&dir.join("manifest.json")), original);
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn legacy_export_needs_an_explicit_cache_and_a_real_original_signature() {
    let (dir, cache) = toy_run("old-rule", true);
    let run_json = dir.join("run.json");
    let mut record = json(&run_json);
    record["build"] = serde_json::json!("1aac3f8a1072684f2831d70308a825ae");
    record["run_key"] = serde_json::json!("71b9");
    write(&run_json, pretty(&record));
    let hash = tm_run::outputs::write_manifest_for(&dir).unwrap();
    let manifest = dir.join("manifest.json");
    let mut m = json(&manifest);
    m.as_object_mut().unwrap().remove("observation_inputs");
    let mut h = tm_data::sha256::Sha256::new();
    for row in m["files"].as_array_mut().unwrap() {
        if row["repeats"] != true {
            continue;
        }
        row.as_object_mut().unwrap().remove("sha256_without_build");
        let digest = row
            .get("sha256_without_reality_check")
            .unwrap_or(&row["sha256"]);
        h.update(
            format!(
                "{}\0{}\n",
                row["path"].as_str().unwrap(),
                digest.as_str().unwrap()
            )
            .as_bytes(),
        );
    }
    let old = h.finalize_hex();
    assert_ne!(old, hash);
    m["results_sha256"] = serde_json::json!(old);
    let original = pretty(&m);
    write(&manifest, &original);
    let mut opts = CheckOptions {
        run_dir: dir.clone(),
        cache_dir: None,
        pack_dir: pack_dir(),
        offline: true,
    };
    assert!(recompute_legacy(&opts, &mut |_| {}).is_err());
    opts.cache_dir = Some(cache);
    assert!(recompute(&opts, &mut |_| {}).is_err());
    assert!(tm_run::outputs::verify_saved_run(&dir).is_err());
    let report = recompute_legacy(&opts, &mut |_| {}).unwrap();
    assert_eq!(report.results_hash, old);
    assert!(!report.working_files_verified);
    assert!(
        report
            .digest
            .model_label
            .contains("Unverified reconstruction")
    );
    assert_eq!(read(&manifest), original);

    m["results_sha256"] = serde_json::json!("an earlier rule's hash");
    write(&manifest, pretty(&m));
    assert!(recompute_legacy(&opts, &mut |_| {}).is_err());
    write(&manifest, original);
    write(&dir.join("results/trips.csv"), "changed input");
    assert!(recompute_legacy(&opts, &mut |_| {}).is_err());
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

#[test]
fn missing_manifest_or_unusable_export_path_never_replaces_evidence() {
    let (dir, cache) = toy_run("failed-export", true);
    let opts = CheckOptions {
        run_dir: dir.clone(),
        cache_dir: Some(cache),
        pack_dir: pack_dir(),
        offline: true,
    };
    let before = tm_run::context::folder_digest(&dir).unwrap();
    assert!(recompute_legacy(&opts, &mut |_| {}).is_err());
    assert_eq!(before, tm_run::context::folder_digest(&dir).unwrap());
    tm_run::outputs::write_manifest_for(&dir).unwrap();
    write(&dir.join("exports"), "user file");
    let before = tm_run::context::folder_digest(&dir).unwrap();
    assert!(recompute(&opts, &mut |_| {}).is_err());
    assert_eq!(before, tm_run::context::folder_digest(&dir).unwrap());
    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
}

/// The commute comparisons read the AM drive time at the congested link
/// times of the run's final averaged volumes: not free flow, and not
/// another period's.
#[test]
fn the_commute_matrix_is_the_congested_am_skim_of_the_averaged_volumes() {
    let (dir, _) = toy_run("am-skim", true);
    // Heavy AM volumes, light ones in the other periods, so each period's
    // skim is its own.
    let state_file = dir.join("work").join("feedback").join("state.json");
    let mut state = json(&state_file);
    let links = toy_network().car.links.len();
    let am = PERIODS.iter().position(|p| *p == "AM").unwrap();
    let volumes: Vec<PeriodVolumes> = (0..PERIODS.len())
        .map(|p| {
            let v = if p == am { 900.0 } else { 5.0 * (p + 1) as f64 };
            PeriodVolumes {
                ab: vec![vec![v; links]; 3],
                ba: vec![vec![v; links]; 3],
                pce: Vec::new(),
            }
        })
        .collect();
    state["volumes"] = serde_json::to_value(&volumes).unwrap();
    write(&state_file, serde_json::to_string(&state).unwrap());

    let (model, region) = read_saved_model(&dir, &pack_dir(), &mut |_| {}).unwrap();
    assert_eq!(region.name, "Toy County, VT");

    // Each period's skim at its own volumes, as the loop makes them.
    let net = toy_network();
    let zm = tm_roadnet::connect_zones(
        &net,
        &tm_run::regionbuild::zone_inputs(&toy_zones()),
        &tm_run::regionbuild::CONNECTORS,
    )
    .unwrap();
    let skim = |vols: &PeriodVolumes, p: usize| {
        tm_run::skims::clean_car(
            zm.car_skims(&tm_run::assign::link_times(&net, vols, p).unwrap())
                .unwrap(),
        )
    };
    let congested = skim(&volumes[am], am);
    let empty = PeriodVolumes {
        ab: vec![vec![0.0; links]; 3],
        ba: vec![vec![0.0; links]; 3],
        pce: Vec::new(),
    };
    let free_flow = skim(&empty, am);
    assert!(
        congested.time_min[1] > free_flow.time_min[1] + 0.1,
        "the test's AM volumes must slow the trip from zone 1 to zone 2: {} against {}",
        congested.time_min[1],
        free_flow.time_min[1]
    );
    assert_eq!(model.matrix.zone_ids, congested.zone_ids);
    assert_eq!(model.matrix.time_min, congested.time_min);
    assert_eq!(model.matrix.distance_mi, congested.distance_mi);
    for (p, label) in PERIODS.iter().enumerate().filter(|(p, _)| *p != am) {
        assert_ne!(
            model.matrix.time_min,
            skim(&volumes[p], p).time_min,
            "the matrix is the {label} skim"
        );
    }
    assert!(model.matrix.label.contains("congested") && model.matrix.label.contains("AM"));
    std::fs::remove_dir_all(dir.parent().unwrap()).ok();
}

#[test]
fn check_refuses_a_run_whose_loop_did_not_finish() {
    let (dir, _) = toy_run("unfinished", false);
    tm_run::outputs::write_manifest_for(&dir).unwrap();
    let opts = CheckOptions {
        run_dir: dir.clone(),
        cache_dir: None,
        pack_dir: pack_dir(),
        offline: true,
    };
    let e = recompute(&opts, &mut |_| {}).unwrap_err();
    assert!(e.to_string().contains("did not finish"), "{e}");
    assert!(!dir.join(CHECK_FILE).exists(), "nothing was written");
    std::fs::remove_dir_all(dir.parent().unwrap()).ok();
}

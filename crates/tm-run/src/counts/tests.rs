use super::*;
use crate::context::{folder_digest, write_file, write_json};
use crate::outputs::write_manifest_for;
use serde_json::json;
use std::path::PathBuf;

const A: &str = "W,City,2025-01-14,24,west,Creek,holdout,11,1,1,2,AB,100";
const B: &str = "W,City,2025-01-14,24,west,Creek,holdout,11,1,1,2,BA,200";
const C: &str = "E,City,2025-01-14,24,east,,calibration,22,2,2,3,total,50";

fn csv(lines: &[&str]) -> Vec<u8> {
    format!("{HEADER}\n{}\n", lines.join("\n")).into_bytes()
}

#[test]
fn plan_precedes_model_access_and_binds_the_original_bytes() {
    let input = csv(&[A, B, C]);
    let p = prepare(&input).unwrap();
    assert_eq!((p.calibration, p.holdout), (1, 2));
    let bom = [&[0xef, 0xbb, 0xbf][..], &input].concat();
    let changed = prepare(&bom).unwrap();
    assert_ne!(p.csv_sha256, changed.csv_sha256);
    let wrong = compare(Path::new("no-study"), &bom, &p.csv_sha256, None).unwrap_err();
    assert!(wrong.to_string().contains("roles changed"), "{wrong}");
    assert!(prepare(&csv(&[&A.replace("City", "\"City, department\"")])).is_ok());
    assert!(prepare(&csv(&[&A.replace("2025-01-14", "2024-02-29")])).is_ok());
}

#[test]
fn malformed_counts_fail_before_opening_a_model() {
    for (from, to) in [
        ("2025-01-14", "2025-02-29"),
        ("2025-01-14", "2025-01-11"),
        ("2025-01-14", "2025-01-12"),
        ("2025-01-14", "9999-01-01"),
        ("24,west", "12,west"),
        ("AB,100", "AB,-1"),
        ("AB,100", "AB,NaN"),
        ("AB,100", "AB,2.4"),
        ("AB,100", "N,100"),
        ("AB,100", "AB,"),
        ("City", " "),
        ("west", ""),
        ("holdout", ""),
        ("holdout", "unsure"),
        ("1,1,2", "1,1,1"),
        ("1,1,2", "0,1,2"),
        ("City", "\"City\nHall\""),
        ("W,", "W,X,"),
    ] {
        assert!(
            prepare(&csv(&[&A.replace(from, to)])).is_err(),
            "{from} -> {to}"
        );
    }
    assert!(prepare(&csv(&[])).is_err());
    assert!(prepare(&[0xff]).is_err());
    assert!(prepare(&vec![0; MAX_BYTES + 1]).is_err());
    let input = String::from_utf8(csv(&[A]))
        .unwrap()
        .replace("weekday_vehicles", "aadt");
    assert!(prepare(input.as_bytes()).is_err());
    let mut many = format!("{HEADER}\n");
    for id in 1..=MAX_ROWS + 1 {
        many.push_str(&format!(
            "S{id},city,2024-01-01,24,group,,calibration,{id},{id},1,2,AB,0\n"
        ));
    }
    assert!(
        prepare(many.as_bytes())
            .unwrap_err()
            .to_string()
            .contains("2000")
    );
}

#[test]
fn reject_role_leakage_duplicates_and_overlapping_totals() {
    for other in [
        A.to_owned(),
        B.replace("BA", "total"),
        B.replace("holdout", "calibration"),
        C.replace("calibration,22", "calibration,11"),
        B.replace("W,City", "different,City"),
        B.replace("City", "State"),
        B.replace("1,1,2", "1,2,1"),
        C.replace("east", " WEST "),
        C.replace("E,City", "w,City"),
        C.replace("east,,", "east,Creek,"),
        C.replace("2025-01-14", "2024-01-15"),
        B.replace("Creek", "creek"),
    ] {
        assert!(prepare(&csv(&[A, &other])).is_err(), "{other}");
    }
}

fn study(test: &str) -> (PathBuf, String) {
    let root = std::env::temp_dir().join(format!("tm-traffic-{}-{test}", std::process::id()));
    if root.exists() {
        std::fs::remove_dir_all(&root).unwrap();
    }
    let status = crate::MODEL_STATUS;
    write_json(
        &root.join("run.json"),
        &json!({"program":"travel-model","model_status":status,"seed":42,"build":"toy-v1"}),
    )
    .unwrap();
    write_json(
        &root.join("summary.json"),
        &json!({
            "model_status":status,"region":{"name":"Toy"},
            "convergence":{"converged":false,"assignment_converged":true,"feedback_stable":false},
            "external_and_trucks":{"stations":1}
        }),
    )
    .unwrap();
    for name in [
        "timings.json",
        "notices.json",
        "provenance.json",
        "README.txt",
        "inputs/zones.geojson",
        "results/link_volumes.geojson",
        "results/zone_summary.csv",
        "results/trips.csv",
    ] {
        write_file(&root.join(name), "{}\n").unwrap();
    }
    write_file(
        &root.join("inputs/network_links.csv"),
        concat!(
            "link_id,a_node,b_node,osm_way_ids\n",
            "1,1,2,61;11\n2,2,3,22\n3,3,4,33\n4,5,6,44\n5,7,8,55\n6,9,10,66\n"
        ),
    )
    .unwrap();
    write_file(&root.join("results/link_volumes.csv"),concat!(
        "link_id,a_node,b_node,two_way,name,ref,class,inside_region,assignable,daily_ab,daily_ba,daily_total\n",
        "1,1,2,true,Main,SR 1,arterial,true,true,110,190,300\n",
        "2,2,3,true,Oak,,collector,true,true,35,30,65\n",
        "3,3,4,false,Hill,,collector,true,true,80,,80\n",
        "4,5,6,true,East,,local,false,true,5,0,5\n",
        "5,7,8,true,West,,arterial,true,true,0,0,0\n",
        "6,9,10,true,Stub,,local,true,false,0,0,0\n"
    )).unwrap();
    write_file(
        &root.join("results/external_stations.csv"),
        "station_id,crossing_links,volume_source\n7,2 4,HPMS estimate\n",
    )
    .unwrap();
    let hash = write_manifest_for(&root).unwrap();
    (root, hash)
}

fn review(dir: &Path, lines: &[&str]) -> Report {
    let input = csv(lines);
    let plan = prepare(&input).unwrap();
    compare(dir, &input, &plan.csv_sha256, None).unwrap()
}

#[test]
fn cancellation_in_the_total_does_not_hide_directional_errors() {
    let (root, hash) = study("signed");
    let before = folder_digest(&root).unwrap();
    let r = review(&root, &[A, B, C]);
    assert_eq!(hash, r.results_sha256);
    assert_eq!(r.convergence.converged, Some(false));
    assert_eq!(r.seed, "42");
    assert_eq!((r.submitted, r.matched), (3, 3));
    assert_eq!(r.rows[0].difference, Some(10.));
    assert_eq!(r.rows[1].difference, Some(-10.));
    assert_eq!(r.rows[2].boundary_station, Some(7));
    let s = r
        .summaries
        .iter()
        .find(|s| s.role == Role::Holdout && s.road_class.is_none())
        .unwrap();
    assert_eq!(s.basis, Basis::Directional);
    assert_eq!(s.mean_bias, Some(0.));
    assert_eq!(s.mae, Some(10.));
    assert_eq!(s.rmse, Some(10.));
    assert!((s.percent_rmse.unwrap() - 1000.0 / 150.0).abs() < 1e-12);
    assert_eq!(r.screenlines.len(), 1);
    assert_eq!(r.screenlines[0].difference, Some(0.));
    assert_eq!(r.screenlines[0].observed, Some(300.));
    let all = serde_json::to_vec(&r).unwrap();
    assert_eq!(all, serde_json::to_vec(&review(&root, &[A, B, C])).unwrap());
    assert_eq!(folder_digest(&root).unwrap(), before);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_loaded_station_approach_cannot_be_excluded_as_disconnected() {
    let (root, _) = study("edge");
    let file = root.join("results/link_volumes.csv");
    let original = std::fs::read_to_string(&file).unwrap();
    let requested = BTreeSet::from([3]);
    let changed = original.replace("collector,true,true,80,,80", "collector,true,false,80,,80");
    assert_ne!(original, changed);
    write_file(&file, &changed).unwrap();
    let error = read_roads(&file, &requested).unwrap_err();
    assert!(
        error.to_string().contains("Link 3 carries traffic"),
        "{error}"
    );
    write_file(&file, &original).unwrap();
    let report = review(
        &root,
        &["Ramp,City,2025-01-14,24,west,,calibration,33,3,3,4,AB,100"],
    );
    assert_eq!(report.matched, 1);
    assert_eq!(report.rows[0].modeled, Some(80.));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn keep_mismatches_and_suppress_incomplete_screenlines() {
    let (root, _) = study("coverage");
    let other = "Z,State,2025-01-14,24,west,Creek,holdout,99,9,6,7,AB,900";
    for (line, reason) in [
        (other.to_string(), "absent"),
        (other.replace("99,9,6,7", "55,5,8,7"), "endpoints"),
        (other.replace("99,9,6,7", "44,4,5,6"), "buffer"),
        (other.replace("99,9,6,7,AB", "33,3,3,4,BA"), "one-way"),
        (other.replace("99,9,6,7,AB", "33,3,3,4,total"), "two-way"),
        (other.replace("99,9,6,7", "22,2,2,3"), "Boundary"),
        (other.replace("99,9,6,7", "99,2,2,3"), "OSM"),
        (other.replace("99,9,6,7", "66,6,9,10"), "connected"),
    ] {
        let r = review(&root, &[A, &line]);
        assert_eq!((r.submitted, r.matched), (2, 1));
        assert!(r.rows[1].excluded.unwrap().contains(reason), "{line}");
        assert!(r.rows[1].modeled.is_none());
        assert!(r.screenlines[0].observed.is_none());
        assert!(r.screenlines[0].modeled.is_none());
    }
    let r = review(&root, &[other]);
    assert!(r.summaries[0].rmse.is_none());
    assert_eq!(r.matched, 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn count_unassignable_roads_once_without_counting_location_errors() {
    let (root, _) = study("unassignable");
    let line = "Z,State,2025-01-14,24,west,,holdout,66,6,9,10,AB,310";
    let r = review(&root, &[A, line, &line.replace("AB,310", "BA,290")]);
    let total = r.summaries.iter().find(|s| s.road_class.is_none()).unwrap();
    let saved = serde_json::to_value(total).unwrap();
    assert_eq!((total.submitted, total.matched), (3, 1));
    assert_eq!(saved["unassignable_links"], 1);
    assert_eq!(saved["unassignable_observations"], 2);
    assert_eq!(total.rmse, Some(10.));
    assert!(r.rows[1].excluded.unwrap().contains("no trips"));
    let wrong = review(&root, &[&line.replace("66,6", "67,6")]);
    let saved = serde_json::to_value(&wrong.summaries[0]).unwrap();
    assert_eq!(saved["unassignable_links"], 0);
    assert_eq!(saved["unassignable_observations"], 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn zero_counts_stay_in_absolute_errors_and_different_units_stay_separate() {
    let (root, _) = study("zero");
    let r = review(
        &root,
        &[
            "Z,City,2025-01-14,24,north,Hill,holdout,33,3,3,4,AB,0",
            "N,City,2025-01-14,24,south,,holdout,55,5,7,8,total,15",
        ],
    );
    let totals: Vec<_> = r
        .summaries
        .iter()
        .filter(|s| s.road_class.is_none())
        .collect();
    assert_eq!(totals.len(), 2);
    assert_eq!(totals[0].rmse, Some(80.));
    assert!(totals[0].percent_rmse.is_none());
    assert!(totals[0].percent_bias.is_none());
    assert!(r.rows[0].percent_difference.is_none());
    assert!(r.screenlines[0].percent_difference.is_none());
    assert_eq!(totals[1].mean_bias, Some(-15.));
    assert_eq!(totals[1].percent_rmse, Some(100.));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_combined_network_link_cannot_bridge_observation_roles() {
    let (root, _) = study("shared-way");
    let path = root.join("inputs/network_links.csv");
    let network = std::fs::read_to_string(&path).unwrap();
    // The planner named way 11 on link 1 and way 22 on link 2.
    // Both modeled links also include portions of the same way, 61.
    write_file(&path, network.replace("2,2,3,22", "2,2,3,22;61")).unwrap();
    write_manifest_for(&root).unwrap();
    let input = csv(&[A, C]);
    let p = prepare(&input).unwrap();
    let err = compare(&root, &input, &p.csv_sha256, None).unwrap_err();
    assert!(err.to_string().contains("way 61"), "{err}");
    let same = review(&root, &[&A.replace("holdout", "calibration"), C]);
    assert_eq!(same.matched, 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn map_separates_roles_reverses_ba_and_refuses_stale_geometry() {
    let (root, _) = study("gis");
    let path = root.join("results/link_volumes.geojson");
    let feature = |id: i64| {
        json!({
            "type":"Feature", "properties":{"link_id":id, "a_node":id, "b_node":id+1},
            "geometry":{"type":"LineString","coordinates":[[-76.5,42.1],[-76.2,42.3]]}
        })
    };
    let mut map = json!({
        "type":"FeatureCollection", "features":[feature(2),feature(1)],
        "attribution":"Test roads", "license":"Example terms"
    });
    write_json(&path, &map).unwrap();
    write_manifest_for(&root).unwrap();
    let unseen = "Z,City,2025-01-14,24,extra,,holdout,99,9,6,7,AB,900";
    let report = review(&root, &[A, B, C, unseen]);
    let layer = geojson(&root, &report, Role::Holdout).unwrap();
    assert_eq!(layer["matched"], 2);
    assert_eq!(layer["submitted"], 3);
    let features = layer["features"].as_array().unwrap();
    assert_eq!(features.len(), 2);
    assert_eq!(features[0]["properties"]["difference"], 10.);
    assert_eq!(features[0]["properties"]["sampling_group"], "west");
    assert!(features[0]["properties"].get("group").is_none());
    assert_eq!(features[1]["properties"]["difference"], -10.);
    assert_eq!(
        features[0]["geometry"]["coordinates"][0],
        json!([-76.5, 42.1])
    );
    assert_eq!(
        features[1]["geometry"]["coordinates"][0],
        json!([-76.2, 42.3])
    );
    assert!(
        features
            .iter()
            .all(|f| f["properties"]["role"] == "holdout")
    );
    let other = geojson(&root, &report, Role::Calibration).unwrap();
    assert_eq!(other["features"].as_array().unwrap().len(), 1);
    assert_eq!(other["features"][0]["properties"]["site"], "E");
    assert_eq!(
        other["features"][0]["properties"]["shares_boundary_way"],
        true
    );
    map["features"][1]["geometry"]["coordinates"][1] = json!([-77., 42.4]);
    write_json(&path, &map).unwrap();
    assert!(
        geojson(&root, &report, Role::Holdout)
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    map["features"][1]["properties"]["a_node"] = json!(55);
    write_json(&path, &map).unwrap();
    write_manifest_for(&root).unwrap();
    let report = review(&root, &[A]);
    assert!(
        geojson(&root, &report, Role::Holdout)
            .unwrap_err()
            .to_string()
            .contains("inconsistent")
    );
    assert!(geojson(&root, &report, Role::Calibration).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn flag_a_link_sharing_a_station_way_without_calling_it_the_station() {
    let (root, _) = study("shared-station-way");
    let path = root.join("inputs/network_links.csv");
    let input = std::fs::read_to_string(&path).unwrap();
    write_file(&path, input.replace("2,2,3,22", "2,2,3,22;61")).unwrap();
    write_manifest_for(&root).unwrap();
    let r = review(&root, &[A]);
    assert!(r.rows[0].boundary_station.is_none());
    assert_eq!(r.rows[0].shared_boundary_ways, [61]);
    assert_eq!(r.matched, 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn refuse_changed_studies_and_inconsistent_volumes() {
    let (root, _) = study("changed");
    let input = csv(&[A]);
    let p = prepare(&input).unwrap();
    let r = compare(&root, &input, &p.csv_sha256, Some("another")).unwrap_err();
    assert!(r.to_string().contains("study changed"));
    let path = root.join("results/link_volumes.csv");
    let original = std::fs::read_to_string(&path).unwrap();
    write_file(&path, original.replace("110,190,300", "110,190,301")).unwrap();
    assert!(
        compare(&root, &input, &p.csv_sha256, None)
            .unwrap_err()
            .to_string()
            .contains("differs")
    );
    write_manifest_for(&root).unwrap();
    assert!(
        compare(&root, &input, &p.csv_sha256, None)
            .unwrap_err()
            .to_string()
            .contains("inconsistent")
    );
    std::fs::remove_dir_all(root).unwrap();
}

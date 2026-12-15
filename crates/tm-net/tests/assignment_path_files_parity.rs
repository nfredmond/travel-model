//! Assignment path files against the actual pinned compiled writer and reader.
//! Build: reference/.venvs/aequilibrae/Scripts/python reference/aequilibrae/build_path_files.py --out fixtures/path_files
//! Criteria declared before implementation in target/review-assignment-paths/criteria.txt:
//! IDs, offsets, order and retrieved paths exact; costs/loads/report use the
//! existing SKIMS, AON, MSA and LINE_SEARCH_LEVEL_A criteria, without Level B.

mod common;

use tm_net::{
    Algorithm, AssignmentPaths, AssignmentSpec, FixedCost, Graph, GraphOptions, MultiCoreClass,
    assign_cores, assign_cores_with_paths,
};
use tm_parity::fixtures::{Table, read_json};
use tm_parity::ledger::check;
use tm_parity::{compare_exact, compare_f64, compare_f64_bitwise, tolerances};

fn join(v: &[i64]) -> String {
    v.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn actual_assignment_path_files_and_portable_reuse() {
    let manifest = read_json("path_files/manifest.json");
    assert_eq!(manifest["source"], "AequilibraE 1.7.2");
    assert_eq!(
        manifest["commit"],
        "2fe3537715f9e5ae191112a98915cec620c707a5"
    );
    let centroids = Table::read("path_files/centroids.csv").i64("node_id");
    let net = common::network_from("path_files/links.csv");
    let demand: Vec<_> = ["car", "truck"]
        .iter()
        .map(|name| Table::read(&format!("path_files/demand_{name}.csv")))
        .collect();
    let mut saw_empty = 0;
    let mut saw_multilink = 0;
    let mut scenario_count = 0;
    for case in manifest["scenarios"].as_array().expect("scenarios") {
        scenario_count += 1;
        let tag = case["tag"].as_str().unwrap();
        let algorithm = Algorithm::from_name(case["algorithm"].as_str().unwrap()).unwrap();
        let tol = match algorithm {
            Algorithm::AllOrNothing => tolerances::AON,
            Algorithm::Msa => tolerances::MSA,
            _ => tolerances::LINE_SEARCH_LEVEL_A,
        };
        let cost_tol = if algorithm == Algorithm::AllOrNothing {
            tolerances::SKIMS
        } else {
            tol
        };
        let graph = Graph::build(
            &net,
            &centroids,
            GraphOptions {
                remove_dead_ends: false,
                block_centroid_flows: case["blocked"].as_bool().unwrap(),
                ..GraphOptions::default()
            },
        )
        .unwrap();
        let classes: Vec<_> = ["car", "truck"]
            .iter()
            .enumerate()
            .map(|(k, &name)| MultiCoreClass {
                name: name.into(),
                graph: &graph,
                cores: vec![
                    ("main".into(), demand[k].f64("main")),
                    ("other".into(), demand[k].f64("other")),
                ],
                pce: if k == 0 { 1.0 } else { 2.5 },
                fixed_cost: (k == 1).then(|| FixedCost {
                    field: "toll".into(),
                    multiplier: 2.25,
                    value_of_time: 3.0,
                }),
                skim_fields: if case["skim"].as_bool().unwrap() {
                    vec!["free_flow_time".into(), "toll".into()]
                } else {
                    Vec::new()
                },
            })
            .collect();
        let spec = AssignmentSpec::new(algorithm, 7, 1e-300);
        let plain = assign_cores(&spec, &classes).unwrap();
        let (result, archive) = assign_cores_with_paths(&spec, &classes).unwrap();
        archive.validate().unwrap();
        assert_eq!(
            result.iterations,
            case["iterations"].as_u64().unwrap() as usize,
            "{tag}: iterations"
        );
        // Control proves opting in does not alter assignment arithmetic.
        let values = |r: &tm_net::AssignmentResults| {
            let mut v = r.total_flow.clone();
            v.extend(&r.congested_time);
            v.push(r.rgap);
            for c in &r.classes {
                v.extend(&c.link_loads);
                v.extend(&c.last_compact_cost);
                if let Some(s) = &c.final_skims {
                    v.extend(&s.values);
                }
                if let Some(s) = &c.blended_skims {
                    v.extend(&s.values);
                }
            }
            for row in &r.report {
                v.extend([row.rgap, row.alpha]);
                if let Some(b) = row.betas {
                    v.extend(b);
                }
            }
            v
        };
        check(
            common::SOURCE,
            "Assignment paths unchanged control",
            tag,
            &compare_f64_bitwise(&values(&result), &values(&plain)),
            "Capture on/off: flows, costs, skims, gap, alpha and betas bit-exact",
        );
        let mut bytes = Vec::new();
        archive.write(&mut bytes).unwrap();
        let restored = AssignmentPaths::read(bytes.as_slice()).unwrap();
        let mut bytes2 = Vec::new();
        restored.write(&mut bytes2).unwrap();
        assert_eq!(bytes, bytes2, "{tag}: canonical native storage round trip");
        let report = Table::read(&format!("path_files/{tag}/report.csv"));
        let mut actual = Vec::<i64>::new();
        let mut expected = Vec::<i64>::new();
        let mut floats = Vec::new();
        let mut refs = Vec::new();
        let mut cost_actual = Vec::new();
        let mut cost_expected = Vec::new();
        let mut retrieved = Vec::<String>::new();
        let mut retrieved_expected = Vec::<String>::new();
        for class in &restored.classes {
            let name = &class.name;
            assert_eq!(class.core_names, ["main", "other"]);
            assert_eq!(class.pce, if name == "car" { 1.0 } else { 2.5 });
            if name == "truck" {
                assert_eq!(
                    class.fixed_cost.as_ref().unwrap(),
                    &FixedCost {
                        field: "toll".into(),
                        multiplier: 2.25,
                        value_of_time: 3.0
                    }
                );
            }
            let base = format!("path_files/{tag}");
            let correspondence = Table::read(&format!("{base}/{name}_correspondence.csv"));
            for (column, vals) in [
                (
                    "link_id",
                    class.edges.iter().map(|e| e.link_id).collect::<Vec<_>>(),
                ),
                ("a_node", class.edges.iter().map(|e| e.a_node).collect()),
                ("b_node", class.edges.iter().map(|e| e.b_node).collect()),
                (
                    "direction",
                    class.edges.iter().map(|e| e.direction).collect(),
                ),
                ("id", class.edges.iter().map(|e| e.id).collect()),
                (
                    "__supernet_id__",
                    class.edges.iter().map(|e| e.supernet_id).collect(),
                ),
                (
                    "__compressed_id__",
                    class.edges.iter().map(|e| e.compressed_id).collect(),
                ),
            ] {
                assert_eq!(vals.len(), correspondence.len());
                actual.extend(vals);
                expected.extend(correspondence.i64(column));
            }
            for (vals, file, column) in [
                (
                    &class.nodes_to_indices,
                    format!("{name}_nodes.csv"),
                    "node_index",
                ),
                (
                    &class.compact_nodes_to_indices,
                    format!("{name}_compact_nodes.csv"),
                    "node_index",
                ),
                (
                    &class.compact_all_nodes,
                    format!("{name}_compact_all_nodes.csv"),
                    "node_id",
                ),
            ] {
                let e = Table::read(&format!("{base}/{file}")).i64(column);
                assert_eq!(vals.len(), e.len());
                actual.extend(vals);
                expected.extend(e);
            }
            for it in &class.iterations {
                let root = format!("{base}/iter{}/{name}", it.iteration);
                let origins = Table::read(&format!("{root}/origins.csv")).i64("origin_index");
                assert_eq!(
                    it.origins.len(),
                    origins.len(),
                    "{tag} {name} iter{} origins",
                    it.iteration
                );
                actual.extend(it.origins.iter().map(|o| o.origin_index as i64));
                expected.extend(origins);
                let empty = Table::read(&format!("{root}/empty_origins.csv")).i64("origin_index");
                assert_eq!(
                    it.empty_origins.len(),
                    empty.len(),
                    "{tag} {name}: empty writer failures"
                );
                actual.extend(it.empty_origins.iter().map(|&o| o as i64));
                expected.extend(empty);
                let c = Table::read(&format!("{root}/costs.csv")).f64("cost");
                assert_eq!(c.len(), it.compact_cost.len());
                cost_actual.extend(&it.compact_cost);
                cost_expected.extend(c);
                for o in &it.origins {
                    let data = Table::read(&format!("{root}/o{}.csv", o.origin_index)).i64("data");
                    let index = Table::read(&format!("{root}/o{}_indexdata.csv", o.origin_index))
                        .i64("data");
                    assert_eq!(
                        data.len(),
                        o.data.len(),
                        "{tag} {name} iter{} o{} data length",
                        it.iteration,
                        o.origin_index
                    );
                    assert_eq!(index.len(), o.index.len());
                    actual.extend(&o.data);
                    expected.extend(data);
                    actual.extend(&o.index);
                    expected.extend(index);
                    let paths = Table::read(&format!("{root}/o{}_retrieved.csv", o.origin_index));
                    for d in 0..centroids.len() {
                        let p = class.path(it.iteration, o.origin_index, d).unwrap();
                        assert_eq!(
                            class.path_by_node_ids(
                                it.iteration,
                                centroids[o.origin_index],
                                centroids[d]
                            ),
                            Some(p.clone())
                        );
                        saw_empty += usize::from(p.is_empty());
                        saw_multilink += usize::from(p.len() > 1);
                        retrieved.push(join(&p));
                        retrieved_expected.push(paths.text("path")[d].clone());
                    }
                }
                if algorithm == Algorithm::AllOrNothing {
                    assert_eq!(it.alpha, 1.0);
                    assert_eq!(it.betas, None);
                } else {
                    floats.push(it.alpha);
                    refs.push(report.f64("alpha")[it.iteration - 1]);
                    if let Some(b) = it.betas {
                        for (k, v) in b.into_iter().enumerate() {
                            floats.push(v);
                            refs.push(report.f64(&format!("beta{k}"))[it.iteration - 1]);
                        }
                    }
                }
            }
            let loads = Table::read(&format!("{base}/{name}_loads.csv"));
            let got = &result
                .classes
                .iter()
                .find(|c| &c.name == name)
                .unwrap()
                .link_loads;
            let (main, other) = (loads.f64("main"), loads.f64("other"));
            assert_eq!(got.len(), main.len() * 2);
            floats.extend(got);
            refs.extend(main.into_iter().zip(other).flat_map(|(a, b)| [a, b]));
        }
        check(
            common::SOURCE,
            "Assignment path raw tables",
            tag,
            &compare_exact(&actual, &expected),
            "Exact compact connector IDs, reverse storage order, cumulative offsets, origin presence, correspondence and node maps after native archive reload",
        );
        check(
            common::SOURCE,
            "Assignment path retrieval",
            tag,
            &compare_exact(&retrieved, &retrieved_expected),
            "Matches upstream AssignmentPaths.get_path_for_destination_from_files; includes self, unreachable and unscanned empty paths",
        );
        check(
            common::SOURCE,
            "Assignment path costs",
            tag,
            &compare_f64(&cost_actual, &cost_expected, cost_tol),
            "Actual per-iteration compact costs, including fixed cost multiplier/value of time and removed-edge sentinel",
        );
        check(
            common::SOURCE,
            "Assignment path assignment report and loads",
            tag,
            &compare_f64(&floats, &refs, tol),
            "Two classes and two demand cores, PCE, alpha and reported conjugate betas; existing algorithm tolerance",
        );
    }
    assert_eq!(scenario_count, 24);
    assert!(
        saw_empty > 100 && saw_multilink > 10,
        "edge fixtures must exercise empty and ordered multi-edge paths"
    );
}

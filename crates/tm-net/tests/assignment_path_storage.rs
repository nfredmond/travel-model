//! Native archive, malformed input and engine API edge cases. These tests do
//! not claim Feather/Parquet file compatibility; upstream logical parity is
//! tested separately in assignment_path_files_parity.rs.

use tm_net::{
    Algorithm, AssignmentPaths, AssignmentSpec, FixedCost, Graph, GraphOptions, Network,
    TrafficClass, assign, assign_with_paths,
};

fn archive() -> AssignmentPaths {
    let net = Network::from_columns(
        vec![91, 12, 83, 24, 65],
        vec![10, 20, 10, 30, 20],
        vec![20, 40, 30, 40, 30],
        vec![1, 1, 1, 1, 0],
        vec!["c".into(); 5],
        vec![
            ("free_flow_time".into(), vec![1.0; 5]),
            ("capacity".into(), vec![50.0; 5]),
            ("toll".into(), vec![0.25; 5]),
        ],
    )
    .unwrap();
    let g = Graph::build(
        &net,
        &[40, 10, 30, 20],
        GraphOptions {
            remove_dead_ends: false,
            block_centroid_flows: false,
            ..GraphOptions::default()
        },
    )
    .unwrap();
    let mut demand = vec![0.0; 16];
    demand[4] = 10.0;
    let class = TrafficClass {
        name: "car/UTF-8-\u{8def}".into(),
        graph: &g,
        demand_name: "main".into(),
        demand,
        pce: 1.5,
        fixed_cost: Some(FixedCost {
            field: "toll".into(),
            multiplier: 2.0,
            value_of_time: 3.0,
        }),
        skim_fields: Vec::new(),
    };
    let spec = AssignmentSpec::new(Algorithm::Msa, 3, 1e-300);
    let plain = assign(&spec, std::slice::from_ref(&class)).unwrap();
    let (captured, paths) = assign_with_paths(&spec, &[class]).unwrap();
    assert_eq!(captured, plain);
    paths
}

#[test]
fn reuse_after_graph_drop_and_file_roundtrip() {
    let paths = archive(); // Graph and demand have already been dropped.
    let class = &paths.classes[0];
    assert_eq!(class.path_by_node_ids(1, 10, 40).unwrap().len(), 2);
    assert_eq!(class.path(1, 1, 1), Some(Vec::new()));
    assert_eq!(class.path(1, 0, 1), None, "origin 40 has no outgoing edges");
    assert_eq!(class.path(1, 3, 0), None, "zero-demand origin has no file");
    assert_eq!(class.path(0, 1, 0), None);
    assert_eq!(class.path(1, 1, 4), None);
    assert_eq!(class.path_by_node_ids(1, -1, 40), None);
    assert_eq!(paths.class("absent"), None);
    let file = std::env::temp_dir().join(format!(
        "tm-assignment-path-storage-{}.tmpaths",
        std::process::id()
    ));
    assert!(!file.exists(), "test file collision");
    paths.save(&file).unwrap();
    assert_eq!(
        paths.save(&file).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    let restored = AssignmentPaths::load(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(paths, restored);
    assert_eq!(
        restored.classes[0].path_by_node_ids(1, 10, 40),
        class.path_by_node_ids(1, 10, 40)
    );
}

#[test]
fn ieee_bits_and_large_ids_survive_storage() {
    let mut paths = archive();
    let class = &mut paths.classes[0];
    class.edges[0].link_id = 9_007_199_254_740_993;
    let patterns = [
        0x8000_0000_0000_0000,
        0x7ff0_0000_0000_0000,
        0xfff0_0000_0000_0000,
        0x7ff8_0000_0000_1234,
    ];
    for (v, bits) in class.iterations[0].compact_cost.iter_mut().zip(patterns) {
        *v = f64::from_bits(bits);
    }
    let mut bytes = Vec::new();
    paths.write(&mut bytes).unwrap();
    let read = AssignmentPaths::read(bytes.as_slice()).unwrap();
    assert_eq!(read.classes[0].edges[0].link_id, 9_007_199_254_740_993);
    let actual: Vec<_> = read.classes[0].iterations[0]
        .compact_cost
        .iter()
        .take(4)
        .map(|v| v.to_bits())
        .collect();
    assert_eq!(actual, patterns);
    let mut again = Vec::new();
    read.write(&mut again).unwrap();
    assert_eq!(bytes, again);
}

#[test]
fn rejects_truncation_trailing_data_bad_version_and_unbounded_counts() {
    let mut bytes = Vec::new();
    archive().write(&mut bytes).unwrap();
    for length in 0..bytes.len() {
        assert!(
            AssignmentPaths::read(&bytes[..length]).is_err(),
            "accepted truncated length {length}"
        );
    }
    let mut corrupt = bytes.clone();
    corrupt.push(0);
    assert!(AssignmentPaths::read(corrupt.as_slice()).is_err());
    let mut corrupt = bytes.clone();
    corrupt[7] = b'2';
    assert!(AssignmentPaths::read(corrupt.as_slice()).is_err());
    let mut corrupt = bytes.clone();
    corrupt[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(AssignmentPaths::read(corrupt.as_slice()).is_err());
    let mut corrupt = bytes;
    corrupt[16] = 255;
    assert!(AssignmentPaths::read(corrupt.as_slice()).is_err());
}

#[test]
fn refuses_invalid_offsets_connectors_duplicates_maps_and_dimensions() {
    let good = archive();
    for mutation in 0..16 {
        let mut p = good.clone();
        let c = &mut p.classes[0];
        match mutation {
            0 => c.iterations[0].origins[0].index[0] = -1,
            1 => c.iterations[0].origins[0].index[0] = i64::MAX,
            2 => c.iterations[0].origins[0].data[0] = c.compact_link_count as i64,
            3 => c.iterations[0].origins[0].data[0] = -1,
            4 => {
                let o = c.iterations[0].origins[0].clone();
                c.iterations[0].origins.push(o);
            }
            5 => c.compact_nodes_to_indices[10] = 99,
            6 => c.iterations[0].compact_cost.pop().map(|_| ()).unwrap(),
            7 => c.iterations[0].iteration = 0,
            8 => c.edges[0].compressed_id = i64::MAX,
            9 => c.centroids[0] = -1,
            10 => c.iterations[0].origins[0].index.pop().map(|_| ()).unwrap(),
            11 => {
                let duplicate = c.clone();
                p.classes.push(duplicate);
            }
            12 => c.edges[0].a_node = i64::MAX,
            13 => c.nodes_to_indices[11] = 3,
            14 => c.compact_nodes_to_indices[11] = 3,
            15 => c.iterations[0].empty_origins.push(1),
            _ => unreachable!(),
        }
        assert!(p.validate().is_err(), "mutation {mutation}");
        let mut bytes = Vec::new();
        assert!(p.write(&mut bytes).is_err(), "mutation {mutation}");
        assert!(bytes.is_empty());
    }
}

#[test]
fn empty_run_and_zero_iterations_roundtrip() {
    let empty = AssignmentPaths {
        algorithm: Algorithm::AllOrNothing,
        classes: Vec::new(),
    };
    let mut b = Vec::new();
    empty.write(&mut b).unwrap();
    assert_eq!(AssignmentPaths::read(b.as_slice()).unwrap(), empty);
    let mut p = archive();
    p.classes[0].iterations.clear();
    let mut b = Vec::new();
    p.write(&mut b).unwrap();
    assert_eq!(AssignmentPaths::read(b.as_slice()).unwrap(), p);
}

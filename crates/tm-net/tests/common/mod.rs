//! Shared loaders and comparisons for the Sioux Falls reference fixtures
//! written by `reference/aequilibrae/build_fixtures.py`.

#![allow(dead_code)]

use tm_net::{AssignmentResults, Graph, GraphOptions, Network};
use tm_parity::fixtures::{Table, read_json};
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, compare_f64, tolerances};

pub const SOURCE: &str = "AequilibraE 1.7.2";
pub const SF: &str = "sioux_falls";
/// The variant network: two-way and reversed links, dead-end spurs.
pub const VARIANT: &str = "sioux_falls/variant";

/// Text columns of a links table that are not numeric fields.
const TEXT_COLUMNS: [&str; 3] = ["modes", "link_type", "name"];

/// A links table in the order upstream reads it.
pub fn network_from(file: &str) -> Network {
    let t = Table::read(file);
    let direction = t.i64("direction").into_iter().map(|d| d as i8).collect();
    let columns = t
        .headers
        .iter()
        .filter(|h| {
            !["link_id", "a_node", "b_node", "direction"].contains(&h.as_str())
                && !TEXT_COLUMNS.contains(&h.as_str())
        })
        .map(|h| (h.clone(), t.f64(h)))
        .collect();
    Network::from_columns(
        t.i64("link_id"),
        t.i64("a_node"),
        t.i64("b_node"),
        direction,
        t.text("modes").to_vec(),
        columns,
    )
    .expect("links table makes a valid network")
}

pub fn network() -> Network {
    network_from(&format!("{SF}/inputs/links.csv"))
}

/// Centroid IDs, ordered by node ID (`network.py:323-324`).
pub fn centroids() -> Vec<i64> {
    let t = Table::read(&format!("{SF}/inputs/nodes.csv"));
    let ids = t.i64("node_id");
    let flags = t.i64("is_centroid");
    let mut c: Vec<i64> = ids
        .iter()
        .zip(&flags)
        .filter(|(_, f)| **f == 1)
        .map(|(i, _)| *i)
        .collect();
    c.sort_unstable();
    c
}

/// The graph for one mode, built the way the fixture builder builds it:
/// `build_graphs()` then `set_blocked_centroid_flows(False)`.
pub fn graph(mode: &str) -> Graph {
    let opts = GraphOptions {
        block_centroid_flows: false,
        ..GraphOptions::default()
    };
    Graph::build(&network().for_mode(mode), &centroids(), opts).expect("graph builds")
}

/// The variant graph, with centroid blocking on as the fixture builder sets it.
pub fn variant_graph(block_centroid_flows: bool) -> Graph {
    let opts = GraphOptions {
        block_centroid_flows,
        ..GraphOptions::default()
    };
    Graph::build(
        &network_from(&format!("{VARIANT}/inputs/links.csv")),
        &centroids(),
        opts,
    )
    .expect("variant graph builds")
}

/// A demand core as a row-major matrix in centroid order.
pub fn demand(file: &str, core: &str) -> Vec<f64> {
    let t = Table::read(&format!("{SF}/inputs/{file}"));
    let c = centroids();
    let n = c.len();
    let o = t.i64("origin");
    let d = t.i64("destination");
    assert_eq!(o.len(), n * n);
    for k in 0..n * n {
        assert_eq!(
            (o[k], d[k]),
            (c[k / n], c[k % n]),
            "demand rows must be in centroid order"
        );
    }
    t.f64(core)
}

pub type Part = (String, Vec<f64>, Vec<f64>);

/// Concatenate labelled arrays after checking each length, so that a length
/// difference in one array cannot shift values into another.
pub fn concat_i64(parts: &[(&str, Vec<i64>, Vec<i64>)]) -> (Vec<i64>, Vec<i64>) {
    let mut a = Vec::new();
    let mut e = Vec::new();
    for (name, actual, expected) in parts {
        assert_eq!(
            actual.len(),
            expected.len(),
            "{name}: length {} against reference {}",
            actual.len(),
            expected.len()
        );
        a.extend_from_slice(actual);
        e.extend_from_slice(expected);
    }
    (a, e)
}

pub fn concat_f64(parts: &[Part]) -> (Vec<f64>, Vec<f64>) {
    let mut a = Vec::new();
    let mut e = Vec::new();
    for (name, actual, expected) in parts {
        assert_eq!(
            actual.len(),
            expected.len(),
            "{name}: length {} against reference {}",
            actual.len(),
            expected.len()
        );
        a.extend_from_slice(actual);
        e.extend_from_slice(expected);
    }
    (a, e)
}

/// Print the first failing value of each part, to find a divergence quickly.
pub fn explain(parts: &[Part], tol: Tolerance) {
    for (name, actual, expected) in parts {
        if let Some(i) = (0..actual.len()).find(|&i| !tol.allows(actual[i], expected[i])) {
            eprintln!(
                "  {name}[{i}]: actual {:e}, reference {:e}",
                actual[i], expected[i]
            );
        }
    }
}

/// Compare float parts under a tolerance and record one ledger row.
pub fn check_parts(piece: &str, case: &str, parts: &[Part], tol: Tolerance, note: &str) {
    let (a, e) = concat_f64(parts);
    let cmp = compare_f64(&a, &e, tol);
    if !cmp.passed() {
        eprintln!("{piece} / {case}: first value outside the criterion in each part:");
        explain(parts, tol);
    }
    check(SOURCE, piece, case, &cmp, note);
}

/// Graph arrays against `<base>/graph/<tag>_*` files: two ledger rows.
pub fn check_graph(g: &Graph, base: &str, tag: &str, case: &str, fields: &[&str]) {
    let gt = Table::read(&format!("{base}/graph/{tag}_graph.csv"));
    let ct = Table::read(&format!("{base}/graph/{tag}_compact_graph.csv"));
    let j = read_json(&format!("{base}/graph/{tag}_arrays.json"));
    let arr = |key: &str| -> Vec<i64> {
        j[key]
            .as_array()
            .unwrap_or_else(|| panic!("{key} missing"))
            .iter()
            .map(|x| x.as_i64().expect("integer"))
            .collect()
    };
    let farr = |key: &str| -> Vec<f64> {
        j[key]
            .as_array()
            .unwrap_or_else(|| panic!("{key} missing"))
            .iter()
            .map(|x| x.as_f64().expect("number"))
            .collect()
    };
    let scalar = |key: &str| -> i64 { j[key].as_i64().unwrap_or_else(|| panic!("{key} missing")) };
    let i8s = |v: &[i8]| v.iter().map(|&d| i64::from(d)).collect::<Vec<i64>>();
    let us = |v: usize| vec![v as i64];

    let (actual, expected) = concat_i64(&[
        ("num_nodes", us(g.num_nodes), vec![scalar("num_nodes")]),
        ("num_links", us(g.num_links), vec![scalar("num_links")]),
        ("num_zones", us(g.num_zones), vec![scalar("num_zones")]),
        (
            "compact_num_nodes",
            us(g.compact.num_nodes),
            vec![scalar("compact_num_nodes")],
        ),
        (
            "compact_num_links",
            us(g.compact.num_links),
            vec![scalar("compact_num_links")],
        ),
        (
            "block_centroid_flows",
            vec![i64::from(g.block_centroid_flows)],
            vec![i64::from(j["block_centroid_flows"].as_bool().unwrap())],
        ),
        ("centroids", g.centroids.clone(), arr("centroids")),
        ("all_nodes", g.all_nodes.clone(), arr("all_nodes")),
        (
            "nodes_to_indices",
            g.nodes_to_indices.clone(),
            arr("nodes_to_indices"),
        ),
        ("fs", g.fs.clone(), arr("fs")),
        (
            "compact_all_nodes",
            g.compact.all_nodes.clone(),
            arr("compact_all_nodes"),
        ),
        (
            "compact_nodes_to_indices",
            g.compact.nodes_to_indices.clone(),
            arr("compact_nodes_to_indices"),
        ),
        ("compact_fs", g.compact.fs.clone(), arr("compact_fs")),
        ("graph.link_id", g.edges.link_id.clone(), gt.i64("link_id")),
        ("graph.a_node", g.edges.a_node.clone(), gt.i64("a_node")),
        ("graph.b_node", g.edges.b_node.clone(), gt.i64("b_node")),
        (
            "graph.direction",
            i8s(&g.edges.direction),
            gt.i64("direction"),
        ),
        ("graph.id", g.edges.id.clone(), gt.i64("id")),
        (
            "graph.__supernet_id__",
            g.edges.supernet_id.clone(),
            gt.i64("__supernet_id__"),
        ),
        (
            "graph.__compressed_id__",
            g.edges.compressed_id.clone(),
            gt.i64("__compressed_id__"),
        ),
        (
            "compact.link_id",
            g.compact.link_id.clone(),
            ct.i64("link_id"),
        ),
        ("compact.a_node", g.compact.a_node.clone(), ct.i64("a_node")),
        ("compact.b_node", g.compact.b_node.clone(), ct.i64("b_node")),
        (
            "compact.direction",
            i8s(&g.compact.direction),
            ct.i64("direction"),
        ),
        ("compact.id", g.compact.id.clone(), ct.i64("id")),
    ]);
    check(
        SOURCE,
        "Graph build",
        &format!("{case}, node and edge arrays"),
        &compare_exact(&actual, &expected),
        "Counts, centroids, node index, forward star, edge order, ids, __supernet_id__, __compressed_id__, compact graph",
    );

    let mut parts: Vec<Part> = fields
        .iter()
        .map(|f| {
            (
                format!("graph.{f}"),
                g.field(f).unwrap().to_vec(),
                gt.f64(f),
            )
        })
        .collect();
    parts.push((
        "cost".into(),
        g.field("free_flow_time").unwrap().to_vec(),
        farr("cost"),
    ));
    parts.push((
        "compact_cost".into(),
        g.compact_field("free_flow_time").unwrap(),
        farr("compact_cost"),
    ));
    check_parts(
        "Graph build",
        &format!("{case}, edge fields and costs"),
        &parts,
        Tolerance::EXACT,
        &format!(
            "{} numeric fields per edge, cost, and compact cost; NaN matches NaN",
            fields.len()
        ),
    );
}

/// Path trees from every centroid against `<base>/paths/trees_<cost>.csv`: two ledger rows.
pub fn check_trees(g: &Graph, base: &str, cost_field: &str, case: &str) {
    let t = Table::read(&format!("{base}/paths/trees_{cost_field}.csv"));
    let n = g.num_nodes;
    let expected_origin: Vec<i64> = g
        .centroids
        .iter()
        .flat_map(|&o| std::iter::repeat_n(o, n))
        .collect();
    assert_eq!(
        t.i64("origin"),
        expected_origin,
        "fixture rows are grouped by origin in centroid order"
    );
    assert_eq!(
        t.i64("node_index"),
        (0..g.centroids.len())
            .flat_map(|_| 0..n as i64)
            .collect::<Vec<_>>()
    );

    let (mut pred, mut conn, mut reached, mut ids, mut cost) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for &o in &g.centroids {
        let tree = g.shortest_path_tree(o, cost_field, &[cost_field]).unwrap();
        for i in 0..n {
            pred.push(tree.predecessors[i]);
            conn.push(tree.connectors[i]);
            reached.push(tree.reached_first[i]);
            ids.push(g.all_nodes[i]);
            cost.push(tree.skim(i, 0));
        }
    }
    let (a, e) = concat_i64(&[
        ("node_id", ids, t.i64("node_id")),
        ("predecessor", pred, t.i64("predecessor")),
        ("connector", conn, t.i64("connector")),
        ("reached_first", reached, t.i64("reached_first")),
    ]);
    check(
        SOURCE,
        "Shortest path trees",
        &format!("{case}, {cost_field}, from all 24 centroids"),
        &compare_exact(&a, &e),
        "Predecessors, connectors, and scan order (reached_first)",
    );
    check_parts(
        "Shortest path tree costs",
        &format!("{case}, {cost_field}, from all 24 centroids"),
        &[("cost".to_string(), cost, t.f64("cost"))],
        tolerances::SKIMS,
        "",
    );
}

/// Skim matrices against `<base>/skims/skims_by_<cost>.csv`: one ledger row.
pub fn check_skims(g: &Graph, base: &str, cost_field: &str, skim_fields: &[&str], case: &str) {
    let t = Table::read(&format!("{base}/skims/skims_by_{cost_field}.csv"));
    let s = g.skim(cost_field, skim_fields).unwrap();
    let parts: Vec<Part> = skim_fields
        .iter()
        .enumerate()
        .map(|(k, f)| (f.to_string(), s.field_matrix(k), t.f64(f)))
        .collect();
    check_parts(
        "Skims",
        &format!(
            "{case}, paths by {cost_field}, skims {}",
            skim_fields.join(" and ")
        ),
        &parts,
        tolerances::SKIMS,
        "24 x 24 matrices on the compact graph",
    );
}

/// Class flows (named by demand core) and the aggregate link columns of one results file.
pub fn result_parts(prefix: &str, cores: &[&str], res: &AssignmentResults, t: &Table) -> Vec<Part> {
    assert_eq!(t.i64("link_id"), res.links.link_id, "{prefix}: link order");
    let mut parts = Vec::new();
    for (core, c) in cores.iter().zip(&res.classes) {
        for (suffix, values) in [("ab", &c.flow_ab), ("ba", &c.flow_ba), ("tot", &c.flow_tot)] {
            let col = format!("{core}_{suffix}");
            parts.push((format!("{prefix} {col}"), values.clone(), t.f64(&col)));
        }
    }
    let l = &res.links;
    for (col, values) in [
        ("Congested_Time_AB", &l.congested_time_ab),
        ("Congested_Time_BA", &l.congested_time_ba),
        ("Congested_Time_Max", &l.congested_time_max),
        ("Delay_factor_AB", &l.delay_factor_ab),
        ("Delay_factor_BA", &l.delay_factor_ba),
        ("Delay_factor_Max", &l.delay_factor_max),
        ("VOC_AB", &l.voc_ab),
        ("VOC_BA", &l.voc_ba),
        ("VOC_max", &l.voc_max),
        ("PCE_AB", &l.pce_ab),
        ("PCE_BA", &l.pce_ba),
        ("PCE_tot", &l.pce_tot),
    ] {
        parts.push((format!("{prefix} {col}"), values.clone(), t.f64(col)));
    }
    parts
}

/// Report columns: rgap, alpha, and betas when present; plus iteration numbers
/// and warning flags (0/1) for an exact comparison.
pub fn report_parts(res: &AssignmentResults, t: &Table) -> (Vec<Part>, Vec<i64>, Vec<i64>) {
    let n = t.len();
    assert!(
        res.report.len() >= n,
        "report has {} rows; reference has {n}",
        res.report.len()
    );
    let rows = &res.report[..n];
    let mut parts = vec![
        (
            "rgap".to_string(),
            rows.iter().map(|r| r.rgap).collect(),
            t.f64("rgap"),
        ),
        (
            "alpha".to_string(),
            rows.iter().map(|r| r.alpha).collect(),
            t.f64("alpha"),
        ),
    ];
    if t.has("beta0") {
        for k in 0..3 {
            let col = format!("beta{k}");
            parts.push((
                col.clone(),
                rows.iter()
                    .map(|r| r.betas.expect("betas reported")[k])
                    .collect(),
                t.f64(&col),
            ));
        }
    } else {
        assert!(
            rows.iter().all(|r| r.betas.is_none()),
            "betas reported for an algorithm that has none"
        );
    }
    let mut it_a: Vec<i64> = rows.iter().map(|r| r.iteration as i64).collect();
    it_a.extend(rows.iter().map(|r| i64::from(!r.warnings.is_empty())));
    let mut it_e = t.i64("iteration");
    it_e.extend(t.text("warnings").iter().map(|w| i64::from(!w.is_empty())));
    (parts, it_a, it_e)
}

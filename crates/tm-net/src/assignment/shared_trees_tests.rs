use std::cell::Cell;

use super::*;
use crate::graph::{Contraction, GraphOptions, Network};

thread_local! { static TREES: Cell<usize> = const { Cell::new(0) }; }
pub(super) fn record_tree() {
    TREES.set(TREES.get() + 1);
}

// Check the complete connector walk for EVERY destination, including zero
// demand. Equal final loads alone would not detect extra zero additions.
pub(super) fn check_loading_tree(c: &ClassState<'_>, origin: usize, pred: &[i64], conn: &[i64]) {
    let g = c.graph;
    let zones = g.num_zones;
    let nodes = g.compact.num_nodes;
    let k = c.ncores;
    let row = &c.demand[origin * zones * k..(origin + 1) * zones * k];
    let mut destinations = vec![false; nodes];
    let mut nnz = 0;
    for j in 0..zones {
        if sum_cores(j, k, |p| row[p]) != 0.0 {
            destinations[j] = true;
            nnz += 1;
        }
    }
    let mut bnodes = g.compact.b_node.clone();
    if g.block_centroid_flows {
        blocking_centroid_flows(
            0,
            origin,
            zones,
            &g.compact.fs,
            &mut bnodes,
            &g.compact.b_node,
        );
    }
    let mut original_pred = vec![0; nodes];
    let mut original_conn = vec![0; nodes];
    let mut reached = vec![0; nodes];
    path_finding(
        origin,
        &mut destinations,
        if nnz == 0 { -1 } else { nnz },
        &c.compact_cost,
        &bnodes,
        &g.compact.fs,
        &mut original_pred,
        &g.compact.id,
        &mut original_conn,
        &mut reached,
    );
    for j in 0..zones {
        let walk = |pred: &[i64], conn: &[i64]| {
            let mut path = Vec::new();
            let mut node = j;
            while pred[node] >= 0 {
                path.push(conn[node]);
                node = pred[node] as usize;
            }
            path
        };
        assert_eq!(
            walk(pred, conn),
            walk(&original_pred, &original_conn),
            "loading walk differs for class {} origin {origin} destination {j}",
            c.name
        );
    }
}

const ALGORITHMS: [Algorithm; 5] = [
    Algorithm::AllOrNothing,
    Algorithm::Msa,
    Algorithm::FrankWolfe,
    Algorithm::ConjugateFrankWolfe,
    Algorithm::BiconjugateFrankWolfe,
];

// Encode every public field, including lengths, IDs, names, NaN payloads and
// signed zero. PartialEq alone misses signed zero and cannot compare NaNs.
fn exact_bytes(r: &AssignmentResults) -> Vec<u8> {
    fn usize_value(out: &mut Vec<u8>, n: usize) {
        out.extend((n as u64).to_le_bytes());
    }
    fn string(out: &mut Vec<u8>, s: &str) {
        usize_value(out, s.len());
        out.extend(s.as_bytes());
    }
    fn floats(out: &mut Vec<u8>, v: &[f64]) {
        usize_value(out, v.len());
        for x in v {
            out.extend(x.to_bits().to_le_bytes());
        }
    }
    fn skim(out: &mut Vec<u8>, s: &Option<SkimMatrix>) {
        out.push(u8::from(s.is_some()));
        if let Some(s) = s {
            usize_value(out, s.index.len());
            for n in &s.index {
                out.extend(n.to_le_bytes());
            }
            usize_value(out, s.fields.len());
            for f in &s.fields {
                string(out, f);
            }
            floats(out, &s.values);
        }
    }
    let mut out = Vec::new();
    out.push(r.algorithm as u8);
    usize_value(&mut out, r.iterations);
    floats(&mut out, &[r.rgap]);
    usize_value(&mut out, r.report.len());
    for row in &r.report {
        usize_value(&mut out, row.iteration);
        floats(&mut out, &[row.rgap, row.alpha]);
        string(&mut out, &row.warnings);
        out.push(u8::from(row.betas.is_some()));
        if let Some(b) = row.betas {
            floats(&mut out, &b);
        }
    }
    usize_value(&mut out, r.links.link_id.len());
    for id in &r.links.link_id {
        out.extend(id.to_le_bytes());
    }
    let l = &r.links;
    for v in [
        &l.congested_time_ab,
        &l.congested_time_ba,
        &l.congested_time_max,
        &l.delay_factor_ab,
        &l.delay_factor_ba,
        &l.delay_factor_max,
        &l.voc_ab,
        &l.voc_ba,
        &l.voc_max,
        &l.pce_ab,
        &l.pce_ba,
        &l.pce_tot,
        &l.preload_ab,
        &l.preload_ba,
        &l.preload_tot,
    ] {
        floats(&mut out, v);
    }
    usize_value(&mut out, r.classes.len());
    for c in &r.classes {
        string(&mut out, &c.name);
        string(&mut out, &c.demand_name);
        for v in [
            &c.flow_ab,
            &c.flow_ba,
            &c.flow_tot,
            &c.link_loads,
            &c.last_compact_cost,
        ] {
            floats(&mut out, v);
        }
        skim(&mut out, &c.final_skims);
        skim(&mut out, &c.blended_skims);
        usize_value(&mut out, c.cores.len());
        for core in &c.cores {
            string(&mut out, &core.name);
            for v in [&core.flow_ab, &core.flow_ba, &core.flow_tot] {
                floats(&mut out, v);
            }
        }
        usize_value(&mut out, c.select_links.len());
        for sl in &c.select_links {
            string(&mut out, &sl.name);
            for v in [
                &sl.od,
                &sl.compact_loading,
                &sl.flow_ab,
                &sl.flow_ba,
                &sl.flow_tot,
            ] {
                floats(&mut out, v);
            }
        }
    }
    floats(&mut out, &r.total_flow);
    floats(&mut out, &r.congested_time);
    out
}

fn compare(spec: &AssignmentSpec, classes: &[MultiCoreClass<'_>], capture: bool) -> usize {
    TREES.set(0);
    let (actual, paths) = assign_cores_with_tree_policy(spec, classes, capture, true).unwrap();
    let trees = TREES.get();
    let (original, original_paths) =
        assign_cores_with_tree_policy(spec, classes, capture, false).unwrap();
    let a = exact_bytes(&actual);
    let b = exact_bytes(&original);
    assert!(
        a == b,
        "first differing byte {:?}, {:?}, {} iterations",
        a.iter().zip(&b).position(|(a, b)| a != b),
        spec.algorithm,
        spec.max_iter
    );
    assert_eq!(paths.is_some(), original_paths.is_some());
    if let (Some(a), Some(b)) = (paths, original_paths) {
        let mut ab = Vec::new();
        let mut bb = Vec::new();
        a.write(&mut ab).unwrap();
        b.write(&mut bb).unwrap();
        assert_eq!(ab, bb, "captured path archives differ");
    }
    trees
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 32) as usize) % n
    }
}

fn graph(seed: usize) -> Graph {
    graph_with_exclusions(seed, &[])
}

fn graph_with_exclusions(seed: usize, exclude: &[i64]) -> Graph {
    let mut rng = Rng(seed as u64 + 142);
    let nodes = 4 + rng.next(25);
    let zones = 2 + rng.next(nodes - 1);
    let mut a = Vec::new();
    let mut b = Vec::new();
    let split = nodes / 2;
    // Rings, disconnected components, one-way links, parallel edges, self loops,
    // degree-two noncentroids and dead ends. Vary input and centroid ordering.
    for n in 0..nodes {
        a.push(n as i64 * 3 + 10);
        let next = if seed.is_multiple_of(5) {
            if n < split {
                (n + 1) % split
            } else {
                split + (n + 1 - split) % (nodes - split)
            }
        } else {
            (n + 1) % nodes
        };
        b.push(next as i64 * 3 + 10);
    }
    for _ in 0..nodes {
        let n = rng.next(nodes);
        let other = if seed.is_multiple_of(5) {
            if n < split {
                rng.next(split)
            } else {
                split + rng.next(nodes - split)
            }
        } else {
            rng.next(nodes)
        };
        a.push(n as i64 * 3 + 10);
        b.push(other as i64 * 3 + 10);
    }
    if seed.is_multiple_of(7) {
        a.push(10);
        b.push(1000);
    }
    let m = a.len();
    let net = Network::from_columns(
        (0..m).map(|i| ((m - i) * 7) as i64).collect(),
        a,
        b,
        (0..m).map(|_| [0, 0, 1, -1][rng.next(4)]).collect(),
        vec!["c".into(); m],
        vec![
            (
                "free_flow_time_ab".into(),
                (0..m)
                    .map(|_| [0.125, 0.25, 1.0, 1.0, 1.5, 3.0][rng.next(6)])
                    .collect(),
            ),
            (
                "free_flow_time_ba".into(),
                (0..m)
                    .map(|_| [0.125, 0.25, 1.0, 2.0][rng.next(4)])
                    .collect(),
            ),
            (
                "capacity".into(),
                (0..m).map(|_| [5.0, 50.0, 1000.0][rng.next(3)]).collect(),
            ),
            (
                "toll".into(),
                (0..m).map(|_| rng.next(3) as f64 / 7.0).collect(),
            ),
        ],
    )
    .unwrap();
    let (net, missing) = net.exclude_links(exclude);
    assert!(missing.is_empty());
    let mut centroids: Vec<i64> = (0..zones).map(|i| i as i64 * 3 + 10).collect();
    for i in (1..zones).rev() {
        let j = rng.next(i + 1);
        centroids.swap(i, j);
    }
    Graph::build(
        &net,
        &centroids,
        GraphOptions {
            remove_dead_ends: seed.is_multiple_of(3),
            block_centroid_flows: seed.is_multiple_of(2),
            contraction: Contraction::Skip,
        },
    )
    .unwrap()
}

fn classes(g: &Graph, seed: usize, count: usize) -> Vec<MultiCoreClass<'_>> {
    let mut rng = Rng(seed as u64 + 909);
    let z = g.num_zones;
    (0..count)
        .map(|c| {
            let cores = 1 + rng.next(9);
            MultiCoreClass {
                name: format!("class-{c}/\u{8def}"),
                graph: g,
                cores: (0..cores)
                    .map(|k| {
                        (
                            format!("core-{k}"),
                            (0..z * z)
                                .map(|p| {
                                    if (p / z + c).is_multiple_of(7)
                                        || (p + c) % (2 + seed % 5) == 0
                                    {
                                        0.0
                                    } else {
                                        [-0.0, 0.0, 1e-300, 1e-15, 0.1, 1.0 / 3.0, 1.0, 2.5, 100.0]
                                            [rng.next(9)]
                                    }
                                })
                                .collect(),
                        )
                    })
                    .collect(),
                pce: [1.0, 2.5, 0.2, 0.0, 1.0000000000000002][c % 5],
                skim_fields: vec![],
                fixed_cost: (seed.is_multiple_of(3)).then(|| FixedCost {
                    field: "toll".into(),
                    multiplier: 2.0,
                    value_of_time: 3.0,
                }),
            }
        })
        .collect()
}

#[test]
fn generated_exact_against_original_all_algorithms_and_iteration_stops() {
    let mut shared = 0;
    for seed in 0..384 {
        let g = graph(seed);
        let classes = classes(&g, seed, 2 + seed % 8);
        for algorithm in ALGORITHMS {
            for stop in [1, 2, 5, 9] {
                let spec = AssignmentSpec::new(algorithm, stop, 1e-300);
                shared += compare(&spec, &classes, false);
            }
        }
    }
    assert!(shared > 10_000, "shared path did not run: {shared}");
}

#[test]
fn generated_exact_all_vdfs_preloads_and_stopping_rules() {
    for seed in 0..48 {
        let g = graph(seed + 700);
        let classes = classes(&g, seed, 2 + seed % 8);
        for vdf in [
            VdfFunction::Bpr,
            VdfFunction::Bpr2,
            VdfFunction::Conical,
            VdfFunction::Inrets,
            VdfFunction::Akcelik,
        ] {
            for algorithm in ALGORITHMS {
                let mut spec =
                    AssignmentSpec::new(algorithm, 12, if seed % 2 == 0 { 0.1 } else { 1e-5 })
                        .with_vdf(vdf);
                if vdf == VdfFunction::Conical {
                    spec.alpha = VdfParameter::Value(4.0);
                    spec.beta = VdfParameter::Value(7.0 / 6.0);
                }
                if vdf == VdfFunction::Inrets {
                    spec.alpha = VdfParameter::Value(0.9);
                }
                if vdf == VdfFunction::Akcelik {
                    spec.tau = Some(VdfParameter::Value(800.0));
                    spec.length = Some(VdfParameter::Value(1.0));
                }
                spec.steps_below_needed_to_terminate = 1 + seed % 3;
                spec.preloads = vec![Preload {
                    name: "bus".into(),
                    loads: vec![(g.edges.link_id[0], g.edges.direction[0], 10.0)],
                }];
                compare(&spec, &classes, false);
            }
        }
    }
}

#[test]
fn separate_routing_graphs_share_costs_but_never_trees_between_groups() {
    let mut exercised = 0;
    for seed in 1..16 {
        let open = graph(seed);
        let restricted = graph_with_exclusions(seed, &[7, 14, 21]);
        let mut c = classes(&open, seed, 7);
        for class in &mut c[3..6] {
            class.graph = &restricted;
        }
        for algorithm in ALGORITHMS {
            let spec = AssignmentSpec::new(algorithm, 6, 1e-10);
            exercised += compare(&spec, &c, false);
        }
    }
    assert!(exercised > 0, "no shared groups exercised");
}

#[test]
fn unsupported_classes_and_path_capture_keep_original_fallback() {
    let g = graph(13);
    let other = g.clone();
    for algorithm in ALGORITHMS {
        let spec = AssignmentSpec::new(algorithm, 5, 1e-300);
        for variant in 0..9 {
            let mut c = classes(&g, 1, 3);
            match variant {
                0 => {
                    c.truncate(1);
                }
                1 => c[1].graph = &other,
                2 => c[1].skim_fields = vec!["free_flow_time".into()],
                3 => c[1].cores[0].1[1] = -0.1,
                4 => c[1].cores[0].1[1] = f64::NAN,
                5 => c[1].cores[0].1[1] = f64::INFINITY,
                6 => {
                    c[1].fixed_cost = Some(FixedCost {
                        field: "toll".into(),
                        multiplier: 1.0,
                        value_of_time: 2.0,
                    })
                }
                7 => {
                    c[1].fixed_cost = Some(FixedCost {
                        field: "toll".into(),
                        multiplier: -1.0,
                        value_of_time: 2.0,
                    })
                }
                8 => {}
                _ => unreachable!(),
            }
            assert_eq!(compare(&spec, &c, variant == 8), 0, "variant {variant}");
        }
        let mut c = classes(&g, 1, 3);
        c[0].cores.truncate(1);
        let mut sl_spec = spec.clone();
        sl_spec.select_links = vec![ClassSelectLinks {
            class: c[0].name.clone(),
            sets: vec![SelectLinkSet {
                name: "selected".into(),
                links: vec![(g.edges.link_id[0], g.edges.direction[0])],
            }],
        }];
        assert_eq!(compare(&sl_spec, &c, false), 0);
    }
}

#[test]
fn disjoint_destinations_zero_classes_and_tied_paths_keep_all_class_ids() {
    let net = Network::from_columns(
        vec![8, 2, 9, 4, 6, 1],
        vec![10, 20, 10, 30, 20, 40],
        vec![20, 40, 30, 40, 30, 50],
        vec![1, 1, 1, 1, 0, 1],
        vec!["c".into(); 6],
        vec![
            ("free_flow_time".into(), vec![1.0, 1.0, 1.0, 1.0, 0.25, 2.0]),
            ("capacity".into(), vec![10.0; 6]),
        ],
    )
    .unwrap();
    let g = Graph::build(
        &net,
        &[10, 20, 30, 40, 50],
        GraphOptions {
            remove_dead_ends: true,
            block_centroid_flows: false,
            contraction: Contraction::Skip,
        },
    )
    .unwrap();
    let mut c = classes(&g, 1, 9);
    for (i, c) in c.iter_mut().enumerate() {
        c.cores = vec![("main".into(), vec![-0.0; 25])];
        if i != 8 {
            c.cores[0].1[1 + i % 4] = 0.1 + i as f64;
        }
    }
    for algorithm in ALGORITHMS {
        assert!(compare(&AssignmentSpec::new(algorithm, 6, 1e-300), &c, false) > 0);
    }
}

#[test]
fn costs_outside_supported_domain_fall_back_before_loading() {
    for value in [-10.0, f64::INFINITY, f64::NEG_INFINITY] {
        let mut g = graph(19);
        let field = g.field_names.iter().position(|s| s == "toll").unwrap();
        g.edges.fields[field].fill(1.0);
        if value == f64::NEG_INFINITY {
            let field = g
                .field_names
                .iter()
                .position(|s| s == "free_flow_time")
                .unwrap();
            g.edges.fields[field].fill(f64::INFINITY);
        }
        let mut c = classes(&g, 1, 3);
        for c in &mut c {
            c.fixed_cost = Some(FixedCost {
                field: "toll".into(),
                multiplier: value,
                value_of_time: 1.0,
            });
        }
        assert_eq!(
            compare(&AssignmentSpec::new(Algorithm::Msa, 4, 1e-300), &c, false),
            0
        );
    }
}

#[test]
fn zero_cost_ties_and_overflowing_congestion_match_original() {
    let g = graph(21);
    let mut c = classes(&g, 1, 3);
    for c in &mut c {
        c.fixed_cost = Some(FixedCost {
            field: "free_flow_time".into(),
            multiplier: -1.0,
            value_of_time: 1.0,
        });
    }
    for algorithm in ALGORITHMS {
        assert!(compare(&AssignmentSpec::new(algorithm, 5, 1e-300), &c, false) > 0);
    }
    let mut c = classes(&g, 1, 3);
    for c in &mut c {
        for (_, d) in &mut c.cores {
            d.fill(1e100);
        }
    }
    let spec = AssignmentSpec::new(Algorithm::Msa, 4, 1e-300);
    let shared = compare(&spec, &c, false);
    assert!(
        shared > 0 && shared < 4 * g.num_zones,
        "dynamic fallback not exercised"
    );
}

#[test]
fn mixed_link_vdfs_empty_demand_and_zero_iterations_match_original() {
    for seed in 0..32 {
        let mut g = graph(seed + 900);
        for (name, values) in [
            ("curve", (0..g.num_links).map(|i| (i % 5) as f64).collect()),
            (
                "curve_alpha",
                (0..g.num_links)
                    .map(|i| [0.15, 0.15, 4.0, 0.9, 0.25][i % 5])
                    .collect(),
            ),
        ] {
            g.field_names.push(name.into());
            g.edges.fields.push(values);
        }
        let mut c = classes(&g, seed, 2 + seed % 8);
        for algorithm in ALGORITHMS {
            let mut spec = AssignmentSpec::new(algorithm, 8, 1e-300);
            spec.vdf_field = Some("curve".into());
            spec.alpha = VdfParameter::Field("curve_alpha".into());
            spec.beta = VdfParameter::Value(7.0 / 6.0);
            spec.tau = Some(VdfParameter::Value(800.0));
            spec.length = Some(VdfParameter::Value(1.0));
            compare(&spec, &c, false);
        }
        for c in &mut c {
            for (_, d) in &mut c.cores {
                d.fill(-0.0);
            }
        }
        assert_eq!(
            compare(&AssignmentSpec::new(Algorithm::Msa, 4, 1e-300), &c, false),
            0
        );
        assert_eq!(
            compare(&AssignmentSpec::new(Algorithm::Msa, 0, 1e-300), &c, false),
            0
        );
    }
}

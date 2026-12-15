//! Select-link analysis against AequilibraE 1.7.2 on Sioux Falls.
//!
//! Runs mirror `export_select_link` in `reference/aequilibrae/build_fixtures.py`:
//! BPR with alpha from field `b` and beta from field `power`, skims of
//! `free_flow_time` and `distance`, no centroid blocking, one core. The single
//! class has five sets, including one given with direction 0 and one that
//! names a link twice; the three classes have two, one, and two sets. Each
//! iteration stop is its own run with an unreachable gap target.
//!
//! Compared for every run: class flows and link columns (select-link analysis
//! changes how the all-or-nothing loads are summed), select-link flows by
//! link and direction, and the select-link OD matrices. The pattern of
//! selected OD pairs is also compared exactly.

mod common;

use std::collections::HashMap;

use common::{SF, SOURCE, check_parts, demand, graph, report_parts, result_parts, variant_graph};
use tm_net::{
    Algorithm, AssignmentResults, AssignmentSpec, ClassSelectLinks, Graph, SelectLinkSet,
    TrafficClass, VdfParameter, assign,
};
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{Tolerance, compare_exact, tolerances};

const UNREACHABLE_RGAP: f64 = 1e-300;

struct ClassSpec {
    name: &'static str,
    mode: &'static str,
    file: &'static str,
    core: &'static str,
    pce: f64,
}

const SINGLE: [ClassSpec; 1] = [ClassSpec {
    name: "car",
    mode: "c",
    file: "demand.csv",
    core: "matrix",
    pce: 1.0,
}];
const MULTI: [ClassSpec; 3] = [
    ClassSpec {
        name: "car",
        mode: "c",
        file: "demand_mc.csv",
        core: "car",
        pce: 1.0,
    },
    ClassSpec {
        name: "truck",
        mode: "T",
        file: "demand_mc.csv",
        core: "trucks",
        pce: 2.5,
    },
    ClassSpec {
        name: "motorcycle",
        mode: "M",
        file: "demand_mc.csv",
        core: "motorcycle",
        pce: 0.2,
    },
];

type Sets = &'static [(&'static str, &'static [(i64, i8)])];

/// `SELECT_LINKS_SINGLE` in the fixture builder.
const SETS_SINGLE: [(&str, Sets); 1] = [(
    "car",
    &[
        ("sl_9_or_6", &[(9, 1), (6, 1)]),
        ("just_3", &[(3, 1)]),
        ("sl_39_66_or_73", &[(39, 1), (66, 1), (73, 1)]),
        ("dir0_25", &[(25, 0)]),
        ("dup_9", &[(9, 1), (9, 1), (10, 1)]),
    ],
)];

/// `SELECT_LINKS_MULTI` in the fixture builder.
const SETS_MULTI: [(&str, Sets); 3] = [
    (
        "car",
        &[("sl_9_or_6", &[(9, 1), (6, 1)]), ("just_3", &[(3, 1)])],
    ),
    ("truck", &[("sl_39_66_or_73", &[(39, 1), (66, 1), (73, 1)])]),
    (
        "motorcycle",
        &[("just_3", &[(3, 1)]), ("sl_20", &[(20, 1)])],
    ),
];

/// `SELECT_LINKS_VARIANT` in the fixture builder: both edges of two-way link
/// 1, the BA edge of link 4, and link 35, which is stored backwards.
const SETS_VARIANT: [(&str, Sets); 1] = [(
    "car",
    &[
        ("both_1", &[(1, 0)]),
        ("ba_4", &[(4, -1)]),
        ("rev_35_or_ab_9", &[(35, -1), (9, 1)]),
    ],
)];

struct Case {
    label: &'static str,
    title: &'static str,
    specs: &'static [ClassSpec],
    sets: &'static [(&'static str, Sets)],
    graphs: HashMap<&'static str, Graph>,
    demands: Vec<Vec<f64>>,
}

impl Case {
    fn new(
        label: &'static str,
        title: &'static str,
        specs: &'static [ClassSpec],
        sets: &'static [(&'static str, Sets)],
    ) -> Case {
        Case {
            label,
            title,
            specs,
            sets,
            graphs: specs.iter().map(|s| (s.mode, graph(s.mode))).collect(),
            demands: specs.iter().map(|s| demand(s.file, s.core)).collect(),
        }
    }

    /// The single class on the variant network, centroid blocking off.
    fn variant() -> Case {
        let mut c = Case::new(
            "variant",
            "variant (two-way links, spurs), single class",
            &SINGLE,
            &SETS_VARIANT,
        );
        c.graphs.insert("c", variant_graph(false));
        c
    }

    fn select_links(&self) -> Vec<ClassSelectLinks> {
        self.sets
            .iter()
            .map(|(class, sets)| ClassSelectLinks {
                class: class.to_string(),
                sets: sets
                    .iter()
                    .map(|(name, links)| SelectLinkSet {
                        name: name.to_string(),
                        links: links.to_vec(),
                    })
                    .collect(),
            })
            .collect()
    }

    fn run(&self, algorithm: Algorithm, max_iter: usize) -> AssignmentResults {
        let classes: Vec<TrafficClass> = self
            .specs
            .iter()
            .zip(&self.demands)
            .map(|(s, d)| TrafficClass {
                name: s.name.into(),
                graph: &self.graphs[s.mode],
                demand: d.clone(),
                demand_name: s.core.into(),
                pce: s.pce,
                skim_fields: vec!["free_flow_time".into(), "distance".into()],
                fixed_cost: None,
            })
            .collect();
        let mut spec = AssignmentSpec::new(algorithm, max_iter, UNREACHABLE_RGAP);
        spec.alpha = VdfParameter::Field("b".into());
        spec.beta = VdfParameter::Field("power".into());
        spec.select_links = self.select_links();
        assign(&spec, &classes).expect("assignment runs")
    }

    fn cores(&self) -> Vec<&'static str> {
        self.specs.iter().map(|s| s.core).collect()
    }
}

/// Select-link flow and OD parts of one run, plus the 0/1 pattern of selected OD pairs.
fn sl_parts(
    prefix: &str,
    case: &Case,
    res: &AssignmentResults,
    flows: &Table,
    od: &Table,
) -> (Vec<common::Part>, Vec<i64>, Vec<i64>) {
    assert_eq!(
        flows.i64("link_id"),
        res.links.link_id,
        "{prefix}: link order"
    );
    // Links whose edges are all outside the compact graph (removed dead
    // ends). Upstream's select-link flow for them is read past the end of an
    // array (see `select_link_results` in assignment.rs), so they are left
    // out of the comparison and checked to be zero here.
    let g = &case.graphs[case.specs[0].mode];
    let removed: Vec<i64> = res
        .links
        .link_id
        .iter()
        .copied()
        .filter(|&l| {
            (0..g.num_links)
                .filter(|&i| g.edges.link_id[i] == l)
                .all(|i| g.edges.compressed_id[i] as usize >= g.compact.num_links)
        })
        .collect();
    let keep: Vec<usize> = (0..res.links.link_id.len())
        .filter(|&i| !removed.contains(&res.links.link_id[i]))
        .collect();
    let pick = |v: &[f64]| keep.iter().map(|&i| v[i]).collect::<Vec<f64>>();
    let zones = g.centroids.clone();
    let n = zones.len();
    let o = od.i64("origin");
    let d = od.i64("destination");
    for k in 0..n * n {
        assert_eq!(
            (o[k], d[k]),
            (zones[k / n], zones[k % n]),
            "OD rows in centroid order"
        );
    }
    let mut parts = Vec::new();
    let (mut pat_a, mut pat_e) = (Vec::new(), Vec::new());
    let mut seen = 0;
    for (spec, c) in case.specs.iter().zip(&res.classes) {
        let sets = case
            .sets
            .iter()
            .find(|(cls, _)| *cls == spec.name)
            .map(|(_, s)| s.len())
            .unwrap_or(0);
        assert_eq!(c.select_links.len(), sets, "{}: number of sets", spec.name);
        for r in &c.select_links {
            seen += 1;
            for (suffix, values) in [("ab", &r.flow_ab), ("ba", &r.flow_ba), ("tot", &r.flow_tot)] {
                let col = format!("{}_{}_{}_{suffix}", spec.name, r.name, spec.core);
                for (i, l) in res.links.link_id.iter().enumerate() {
                    if removed.contains(l) {
                        assert!(
                            values[i] == 0.0 || values[i].is_nan(),
                            "{col}: removed link {l} must carry no select-link flow"
                        );
                    }
                }
                parts.push((
                    format!("{prefix} {col}"),
                    pick(values),
                    pick(&flows.f64(&col)),
                ));
            }
            let col = format!("{}_{}", spec.name, r.name);
            let expected = od.f64(&col);
            pat_a.extend(r.od.iter().map(|&v| i64::from(v != 0.0)));
            pat_e.extend(expected.iter().map(|&v| i64::from(v != 0.0)));
            parts.push((format!("{prefix} od {col}"), r.od.clone(), expected));
        }
    }
    assert!(seen > 0);
    (parts, pat_a, pat_e)
}

fn algorithm_dir(a: Algorithm) -> &'static str {
    match a {
        Algorithm::AllOrNothing => "aon",
        Algorithm::Msa => "msa",
        Algorithm::BiconjugateFrankWolfe => "bfw",
        _ => unreachable!(),
    }
}

fn piece(a: Algorithm) -> &'static str {
    match a {
        Algorithm::AllOrNothing => "Select-link analysis, all-or-nothing",
        Algorithm::Msa => "Select-link analysis, MSA",
        Algorithm::BiconjugateFrankWolfe => "Select-link analysis, biconjugate Frank-Wolfe",
        _ => unreachable!(),
    }
}

fn run_case(case: &Case, algorithm: Algorithm, stops: &[usize], tol: Tolerance, sl_tol: Tolerance) {
    let dir = algorithm_dir(algorithm);
    let base = format!("{SF}/select_link/{}/{dir}", case.label);
    let level = if tol == tolerances::LINE_SEARCH_LEVEL_A {
        "Level A. "
    } else {
        ""
    };
    let (mut flow_parts, mut sl, mut pat_a, mut pat_e) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut last = None;
    for &k in stops {
        let res = case.run(algorithm, k);
        assert_eq!(res.iterations, k);
        let prefix = format!("iter {k}");
        let t = Table::read(&format!("{base}/iter_{k:04}_results.csv"));
        flow_parts.extend(result_parts(&prefix, &case.cores(), &res, &t));
        let flows = Table::read(&format!("{base}/iter_{k:04}_sl_flows.csv"));
        let od = Table::read(&format!("{base}/iter_{k:04}_sl_od.csv"));
        let (p, a, e) = sl_parts(&prefix, case, &res, &flows, &od);
        sl.extend(p);
        pat_a.extend(a);
        pat_e.extend(e);
        last = Some(res);
    }
    let stops_text = stops
        .iter()
        .map(|k| k.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let stops_text = if stops == [1] {
        "1 iteration".to_string()
    } else {
        format!("{stops_text} iterations")
    };
    let piece = piece(algorithm);
    check_parts(
        piece,
        &format!(
            "Sioux Falls {}, select-link flows and OD matrices after {stops_text}{}",
            case.title,
            if case.label == "variant" {
                ", spurs left out"
            } else {
                ""
            }
        ),
        &sl,
        sl_tol,
        &format!(
            "{level}Select-link flows (AB, BA, total; BA is NaN on one-way links) and select-link OD matrices of every set{}",
            if case.label == "variant" {
                ". Flows of dead-end links 1001 and 1002 are left out: their edges are outside the compact graph, upstream reads their select-link flow one row past the end of its array (assignment_results.py:181-184, 283), and this port gives them 0"
            } else {
                ""
            }
        ),
    );
    check(
        SOURCE,
        piece,
        &format!(
            "Sioux Falls {}, selected OD pairs after {stops_text}",
            case.title
        ),
        &compare_exact(&pat_a, &pat_e),
        "Whether each OD pair of each set is selected (nonzero), exact",
    );
    check_parts(
        piece,
        &format!(
            "Sioux Falls {}, class flows with select links on, after {stops_text}",
            case.title
        ),
        &flow_parts,
        tol,
        &format!(
            "{level}Class flows and link columns, loaded by path walk (sl_network_loading) instead of network_loading"
        ),
    );
    if algorithm != Algorithm::AllOrNothing {
        let res = last.expect("ran");
        let t = Table::read(&format!("{base}/report.csv"));
        let (rparts, it_a, it_e) = report_parts(&res, &t);
        let mut it_parts = rparts;
        it_parts.push((
            "iterations and warnings".into(),
            it_a.iter().map(|&v| v as f64).collect(),
            it_e.iter().map(|&v| v as f64).collect(),
        ));
        check_parts(
            piece,
            &format!(
                "Sioux Falls {}, report of the {}-iteration run",
                case.title,
                stops.last().unwrap()
            ),
            &it_parts,
            tol,
            &format!(
                "{level}rgap, step size, betas where reported; iteration numbers and warning flags (exact as integers)"
            ),
        );
    }
}

fn single() -> Case {
    Case::new("single_class", "single class", &SINGLE, &SETS_SINGLE)
}

fn multi() -> Case {
    Case::new("multi_class", "three classes", &MULTI, &SETS_MULTI)
}

#[test]
fn select_link_aon_single_class() {
    run_case(
        &single(),
        Algorithm::AllOrNothing,
        &[1],
        tolerances::AON,
        tolerances::SELECT_LINK_AON,
    );
}

#[test]
fn select_link_aon_multi_class() {
    run_case(
        &multi(),
        Algorithm::AllOrNothing,
        &[1],
        tolerances::AON,
        tolerances::SELECT_LINK_AON,
    );
}

#[test]
fn select_link_msa_single_class() {
    run_case(
        &single(),
        Algorithm::Msa,
        &[1, 2, 5, 10],
        tolerances::MSA,
        tolerances::SELECT_LINK_MSA,
    );
}

#[test]
fn select_link_bfw_single_class() {
    run_case(
        &single(),
        Algorithm::BiconjugateFrankWolfe,
        &[1, 2, 3, 4, 5, 6, 10, 20, 30],
        tolerances::LINE_SEARCH_LEVEL_A,
        tolerances::SELECT_LINK_LEVEL_A,
    );
}

#[test]
fn select_link_bfw_multi_class() {
    run_case(
        &multi(),
        Algorithm::BiconjugateFrankWolfe,
        &[1, 2, 3, 4, 5, 10, 20],
        tolerances::LINE_SEARCH_LEVEL_A,
        tolerances::SELECT_LINK_LEVEL_A,
    );
}

#[test]
fn select_link_variant() {
    let case = Case::variant();
    run_case(
        &case,
        Algorithm::AllOrNothing,
        &[1],
        tolerances::AON,
        tolerances::SELECT_LINK_AON,
    );
    // The BA columns must carry flows here, unlike on Sioux Falls.
    let res = case.run(Algorithm::AllOrNothing, 1);
    let both = &res.classes[0].select_links[0];
    assert!(both.flow_ba.iter().any(|v| *v > 0.0));
    run_case(
        &case,
        Algorithm::BiconjugateFrankWolfe,
        &[1, 2, 3, 5, 10],
        tolerances::LINE_SEARCH_LEVEL_A,
        tolerances::SELECT_LINK_LEVEL_A,
    );
}

/// Upstream's checks in `set_select_links` (`traffic_class.py:154-189`).
#[test]
fn select_link_set_checks() {
    let case = single();
    let g = &case.graphs["c"];
    let classes = vec![TrafficClass {
        name: "car".into(),
        graph: g,
        demand: case.demands[0].clone(),
        demand_name: "matrix".into(),
        pce: 1.0,
        skim_fields: vec![],
        fixed_cost: None,
    }];
    let mut spec = AssignmentSpec::new(Algorithm::AllOrNothing, 1, 1e-4);
    spec.select_links = vec![ClassSelectLinks {
        class: "car".into(),
        sets: vec![SelectLinkSet {
            name: "bad".into(),
            links: vec![(9, -1)],
        }],
    }];
    assert_eq!(
        assign(&spec, &classes).unwrap_err().to_string(),
        "link_id or direction (9, -1) is not present within graph."
    );
    // A name with a space is kept with an underscore.
    spec.select_links[0].sets[0] = SelectLinkSet {
        name: "two words".into(),
        links: vec![(9, 1)],
    };
    let res = assign(&spec, &classes).unwrap();
    assert_eq!(res.classes[0].select_links[0].name, "two_words");
    // An empty set list turns select-link analysis off.
    spec.select_links[0].sets.clear();
    let res = assign(&spec, &classes).unwrap();
    assert!(res.classes[0].select_links.is_empty());
}

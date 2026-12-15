//! `TrafficAssignment.skim_congested(["distance"])` against AequilibraE 1.7.2,
//! from the fixtures `export_skim_congested` in
//! `reference/aequilibrae/build_fixtures.py` writes: after 10 MSA iterations
//! and 20 biconjugate Frank-Wolfe iterations on Sioux Falls, 10 biconjugate
//! iterations with three classes, and 5 MSA iterations on the variant
//! network, where `__supernet_id__` order differs from graph order.
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `SKIM_CONGESTED_MSA` (1e-9 relative) after MSA runs and
//! `SKIM_CONGESTED_LEVEL_A` (1e-6 relative) after biconjugate runs.

mod common;

use std::collections::HashMap;

use common::{SF, check_parts, demand, graph, variant_graph};
use tm_net::{Algorithm, AssignmentSpec, Graph, TrafficClass, VdfParameter, assign};
use tm_parity::fixtures::Table;
use tm_parity::{Tolerance, tolerances};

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

fn parity(
    tag: &str,
    specs: &[ClassSpec],
    variant: bool,
    algorithm: Algorithm,
    k: usize,
    tol: Tolerance,
    words: &str,
) {
    let graphs: HashMap<&str, Graph> = specs
        .iter()
        .map(|s| {
            (
                s.mode,
                if variant {
                    variant_graph(false)
                } else {
                    graph(s.mode)
                },
            )
        })
        .collect();
    let classes: Vec<TrafficClass> = specs
        .iter()
        .map(|s| TrafficClass {
            name: s.name.into(),
            graph: &graphs[s.mode],
            demand: demand(s.file, s.core),
            demand_name: s.core.into(),
            pce: s.pce,
            skim_fields: vec!["free_flow_time".into(), "distance".into()],
            fixed_cost: None,
        })
        .collect();
    let mut spec = AssignmentSpec::new(algorithm, k, 1e-300);
    spec.alpha = VdfParameter::Field("b".into());
    spec.beta = VdfParameter::Field("power".into());
    let res = assign(&spec, &classes).expect("assignment runs");
    let t = Table::read(&format!("{SF}/skim_congested/{tag}/skims.csv"));
    let mut parts = Vec::new();
    for (i, s) in specs.iter().enumerate() {
        let sk = res
            .skim_congested(i, &graphs[s.mode], "free_flow_time", &["distance"])
            .expect("skims");
        assert_eq!(
            sk.fields,
            vec!["distance", "__assignment_cost__", "__congested_time__"]
        );
        for (f, name) in sk.fields.iter().enumerate() {
            let col = format!("{}_{name}", s.name);
            parts.push((col.clone(), sk.field_matrix(f), t.f64(&col)));
        }
    }
    check_parts(
        "Congested skims (skim_congested)",
        words,
        &parts,
        tol,
        "Distance, __assignment_cost__, and __congested_time__ between all centroids, per class",
    );
}

#[test]
fn after_msa() {
    parity(
        "single_msa",
        &SINGLE,
        false,
        Algorithm::Msa,
        10,
        tolerances::SKIM_CONGESTED_MSA,
        "Sioux Falls single class, after 10 MSA iterations",
    );
}

#[test]
fn after_bfw() {
    parity(
        "single_bfw",
        &SINGLE,
        false,
        Algorithm::BiconjugateFrankWolfe,
        20,
        tolerances::SKIM_CONGESTED_LEVEL_A,
        "Sioux Falls single class, after 20 biconjugate Frank-Wolfe iterations",
    );
}

#[test]
fn after_bfw_three_classes() {
    parity(
        "multi_bfw",
        &MULTI,
        false,
        Algorithm::BiconjugateFrankWolfe,
        10,
        tolerances::SKIM_CONGESTED_LEVEL_A,
        "Sioux Falls three classes, after 10 biconjugate Frank-Wolfe iterations",
    );
}

#[test]
fn after_msa_variant() {
    parity(
        "variant_msa",
        &SINGLE,
        true,
        Algorithm::Msa,
        5,
        tolerances::SKIM_CONGESTED_MSA,
        "Sioux Falls variant (two-way links, spurs), after 5 MSA iterations",
    );
}

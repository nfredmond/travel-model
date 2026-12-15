//! The actual pinned combined step, on independently generated same inputs.
//! Missing setup fixtures fail. Synthetic utility cases exercise step semantics;
//! they do not establish donor-model or regional calibration parity.

mod pipeline_support;

use std::path::Path;

use pipeline_support::Totals;
use tm_abm::config::Config;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::joint_tour_frequency_composition::simulate_joint_tour_frequency_composition;
use tm_abm::steps::step_function;
use tm_core::table::Table;
use tm_parity::{
    Comparison, compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, parquet,
    tolerances,
};

const SOURCE: &str = "ActivitySim 1.6.0";
const STEP: &str = "joint_tour_frequency_composition";
const VARIANTS: [&str; 12] = [
    "base",
    "source-alts",
    "fresh",
    "no-pnum",
    "wide",
    "signed",
    "i8",
    "none",
    "underflow",
    "unmapped",
    "annotate",
    "eet",
];

fn manifest() -> serde_json::Value {
    let m = fixtures::read_json("joint_combined/manifest.json");
    assert_eq!(m["source"], SOURCE);
    assert_eq!(m["commit"], "8ca6741c83e44e70fbfe718cb91066dece989805");
    assert_eq!(m["cases"].as_object().unwrap().len(), VARIANTS.len() * 2);
    m
}

fn index(name: &str) -> &str {
    match name {
        "households" | "choosers" => "household_id",
        "persons" | "person_windows" => "person_id",
        "tours" => "tour_id",
        "alternatives" => "alt",
        "joint_tour_participants" => "participant_id",
        _ => "zone_id",
    }
}

fn load(dir: &Path, name: &str, prefix: &str) -> Table {
    let filename = if prefix.is_empty() {
        format!("{name}.parquet")
    } else {
        format!("{prefix}_{name}.parquet")
    };
    let frame = parquet::read_path(&dir.join(filename));
    if frame.is_empty() && !frame.has(index(name)) {
        let mut table = Table::new(name, index(name), Vec::new());
        for (name, column) in frame.names.iter().zip(&frame.columns) {
            table.set(name, column.clone()).unwrap();
        }
        table
    } else {
        frame.into_table(name, index(name))
    }
}

fn pipeline(dir: &Path, meta: &serde_json::Value) -> Pipeline {
    let config = Config::open(&[dir.join("configs")]).expect("combined config");
    let mut p = Pipeline::new(config, &[dir.join("data")]).expect("combined pipeline");
    let tables = meta["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| load(dir, n.as_str().unwrap(), "input"))
        .collect();
    p.restore_checkpoint("combined-input", tables).unwrap();
    p
}

fn check(case: &str, piece: &str, comparison: Comparison) {
    ledger::check(
        SOURCE,
        &format!("Combined joint step: {piece}"),
        case,
        &comparison,
        "Actual ActivitySim 1.6.0 combined step; synthetic coverage population and utility configs; exact IDs/discrete outcomes/dtypes/categories/RNG, existing ActivitySim float tolerance.",
    );
}

fn tables(case: &str, piece: &str, pairs: &[(&Table, &Table)]) {
    let mut totals = Totals::default();
    for (a, b) in pairs {
        totals.same_table(a, b, b.name());
    }
    for problem in &totals.problems {
        eprintln!("{case}: {problem}");
    }
    check(case, piece, totals.comparison());
}

#[test]
fn combined_outputs_and_participation_bridge_match_upstream() {
    let manifest = manifest();
    for variant in VARIANTS {
        for seed in 0..=1 {
            let case = format!("{variant}{seed}");
            let meta = &manifest["cases"][&case];
            let dir = fixtures::path(&format!("joint_combined/{case}"));
            let mut p = pipeline(&dir, meta);
            let f = step_function(STEP).expect("combined step is registered");
            let mut probes = Vec::new();
            p.run_step(STEP, |p| {
                f(p)?;
                for name in ["households", "tours"] {
                    let ids = p.table(name)?.index().to_vec();
                    probes.push(p.rng_mut().random_for_ids(name, &ids, 2).unwrap());
                }
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{case}: {e}"));
            for name in ["households", "tours", "persons", "person_windows"] {
                let expected = load(&dir, name, "after");
                tables(
                    &case,
                    &format!("output {name}"),
                    &[(p.table(name).unwrap(), &expected)],
                );
            }
            for (name, probe) in ["households", "tours"].iter().zip(&probes) {
                let expected =
                    parquet::read_path(&dir.join(format!("probe_{name}.parquet"))).f64("value");
                check(
                    &case,
                    &format!("{name} RNG offsets and registered IDs"),
                    compare_f64_bitwise(probe, &expected),
                );
            }
            let expected_written = if variant == "annotate" {
                vec!["households", "persons", "tours"]
            } else {
                vec!["households", "tours"]
            };
            let mut written = p.last_checkpoint().unwrap().tables.clone();
            written.sort();
            check(
                &case,
                "written table set",
                compare_exact(
                    &written,
                    &expected_written
                        .iter()
                        .map(|s| s.to_string())
                        .collect::<Vec<_>>(),
                ),
            );
            if meta["bridge"].as_bool().unwrap() {
                p.run_model("joint_tour_participation")
                    .unwrap_or_else(|e| panic!("{case} participation bridge: {e}"));
                for name in ["tours", "joint_tour_participants"] {
                    let expected = load(&dir, name, "bridge");
                    tables(
                        &case,
                        &format!("participation bridge {name}"),
                        &[(p.table(name).unwrap(), &expected)],
                    );
                }
            }
        }
    }
}

#[test]
fn combined_interaction_math_and_preprocessors_match_upstream() {
    let manifest = manifest();
    for variant in VARIANTS {
        for seed in 0..=1 {
            let case = format!("{variant}{seed}");
            let dir = fixtures::path(&format!("joint_combined/{case}"));
            let mut p = pipeline(&dir, &manifest["cases"][&case]);
            p.run_step(STEP, |p| {
                let sim = simulate_joint_tour_frequency_composition(p)?;
                let expected_choosers = load(&dir, "choosers", "");
                let expected_alternatives = load(&dir, "alternatives", "");
                tables(
                    &case,
                    "preprocessed choosers and alternatives",
                    &[
                        (&sim.choosers, &expected_choosers),
                        (&sim.alternatives, &expected_alternatives),
                    ],
                );
                let reference = parquet::read_path(&dir.join("utilities.parquet")).f64("value");
                check(
                    &case,
                    "interaction utilities",
                    compare_f64(
                        &sim.choices.utilities,
                        &reference,
                        tolerances::ACTIVITYSIM_FLOAT,
                    ),
                );
                check(
                    &case,
                    "interaction utilities bit exact",
                    compare_f64_bitwise(&sim.choices.utilities, &reference),
                );
                // EET uses Gumbel utilities instead of normalized probabilities.
                if variant != "eet" {
                    let reference =
                        parquet::read_path(&dir.join("probabilities.parquet")).f64("value");
                    check(
                        &case,
                        "interaction probabilities",
                        compare_f64(
                            &sim.choices.probs,
                            &reference,
                            tolerances::ACTIVITYSIM_FLOAT,
                        ),
                    );
                    let reference = parquet::read_path(&dir.join("uniforms.parquet")).f64("value");
                    check(
                        &case,
                        "chooser uniforms",
                        compare_f64_bitwise(&sim.choices.rands, &reference),
                    );
                }
                let expected = load(&dir, "households", "after");
                let ids = expected.positions_by_id().unwrap();
                let choices = expected.column(STEP).unwrap().to_i64().unwrap();
                let chosen: Vec<_> = sim
                    .choosers
                    .index()
                    .iter()
                    .map(|id| choices[ids[id]])
                    .collect();
                check(
                    &case,
                    "chosen alternative labels",
                    compare_exact(&sim.choices.choices, &chosen),
                );
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{case}: {e}"));
        }
    }
}

#[test]
fn combined_rejects_upstream_error_cases() {
    let manifest = manifest();
    let cases = manifest["negative_cases"].as_array().unwrap();
    assert_eq!(cases.len(), 9);
    for meta in cases {
        let name = meta["name"].as_str().unwrap();
        assert!(
            meta["exception"].is_string(),
            "must be a recorded upstream exception"
        );
        let dir = fixtures::path(&format!("joint_combined/negative/{name}"));
        let mut p = pipeline(&dir, meta);
        let error = p
            .run_model(STEP)
            .expect_err(&format!("upstream rejected {name}"));
        eprintln!(
            "{name}: upstream {} {:?}; native {error}",
            meta["exception"], meta["message"]
        );
        check(
            name,
            "upstream error rejection",
            compare_exact(&[true], &[error.to_string().contains(STEP)]),
        );
        let reason = match name {
            "unknown" => "unknown setting 'MISSPELLED'",
            "missing-spec" => "absent.csv",
            "missing-coefficients" => "file '' not in",
            "missing-purpose" => "no column 'missing'",
            "bad-logit" => "LOGIT_TYPE 'BAD'",
            "duplicate-alts" => "alternatives index is not unique",
            "empty" => "no choosers",
            "no-point" => "reindex(temp_point_persons.person_id",
            "source-spec" => "a leading '@'",
            other => panic!("unrecognized upstream error case {other}"),
        };
        check(
            name,
            "error identifies failed operation",
            compare_exact(&[true], &[error.to_string().contains(reason)]),
        );
        check(
            name,
            "error does not checkpoint",
            compare_exact(&[p.checkpoints().len()], &[1]),
        );
    }
}

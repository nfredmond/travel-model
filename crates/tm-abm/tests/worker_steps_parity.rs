//! Same-input comparisons with the actual ActivitySim 1.6.0 worker steps.
//! Build with reference/activitysim/build_worker_fixtures.py, independently of
//! prototype_mtc. Missing fixtures fail. All observations enter the parity ledger.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use tm_abm::config::{Config, LogitSettings, LogitType};
use tm_abm::host::mapping_names;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::{
    simulate::{nest_spec, simple_simulate_mnl},
    step_function,
};
use tm_core::table::Table;
use tm_expr::value::Frame;
use tm_parity::{
    compare_exact, compare_f64, compare_f64_bitwise, fixtures, ledger, parquet, tolerances,
};

const SOURCE: &str = "ActivitySim 1.6.0";
const STEPS: [&str; 3] = [
    "transit_pass_subsidy",
    "transit_pass_ownership",
    "telecommute_status",
];
const CASES: [&str; 9] = [
    "seed0",
    "seed1",
    "filtered0",
    "filtered1",
    "nested0",
    "nested1",
    "extreme0",
    "eet0",
    "eet1",
];

fn case_dir(case: &str) -> PathBuf {
    fixtures::path(&format!("worker_steps/{case}"))
}

fn load_table(dir: &Path, name: &str, file: &str) -> Table {
    let index = match name {
        "persons" => "person_id",
        "households" => "household_id",
        _ => "zone_id",
    };
    parquet::read_path(&dir.join(file)).into_table(name, index)
}

fn pipeline(dir: &Path, persons_file: &str) -> Pipeline {
    let config = Config::open(&[dir.join("configs")]).expect("worker config");
    let mut p = Pipeline::new(config, &[dir.join("data")]).expect("worker pipeline");
    for name in ["persons", "households", "land_use", "accessibility"] {
        let file = if name == "persons" {
            persons_file.into()
        } else {
            format!("input_{name}.parquet")
        };
        let t = load_table(dir, name, &file);
        if name == "persons" || name == "households" {
            p.add_channel(name, &t).unwrap();
        }
        p.add_table(t).unwrap();
    }
    p
}

fn check(case: &str, piece: &str, cmp: tm_parity::Comparison) {
    ledger::check(
        SOURCE,
        piece,
        case,
        &cmp,
        "Pinned upstream functions; synthetic coverage inputs; MWCOG transit specs unchanged in base, filtered and EET cases. Telecommute and edge specs are test-only.",
    );
}

fn compare_persons(case: &str, step: &str, mode: &str, ours: &Table, expected: &Table) {
    let case = format!("{case}, {step}, {mode}");
    check(
        &case,
        "Worker steps: person IDs",
        compare_exact(ours.index(), expected.index()),
    );
    check(
        &case,
        "Worker steps: person columns",
        compare_exact(ours.column_names(), expected.column_names()),
    );
    for name in expected.column_names() {
        let a = ours.column(name).unwrap();
        let b = expected.column(name).unwrap();
        check(
            &format!("{case}, {name}"),
            "Worker steps: dtypes",
            compare_exact(&[a.dtype()], &[b.dtype()]),
        );
        let cmp = if a.dtype().is_float() {
            compare_f64(
                &a.to_f64().unwrap(),
                &b.to_f64().unwrap(),
                tolerances::ACTIVITYSIM_FLOAT,
            )
        } else {
            compare_exact(
                &a.to_i64().expect("integer or boolean"),
                &b.to_i64().expect("integer or boolean"),
            )
        };
        check(
            &format!("{case}, {name}"),
            "Worker steps: person values",
            cmp,
        );
    }
}

fn run_and_compare(p: &mut Pipeline, dir: &Path, case: &str, step: &str, mode: &str) {
    let f = step_function(step).expect("registered worker step");
    let ids = p.table("persons").unwrap().index().to_vec();
    let mut probe = Vec::new();
    p.run_step(step, |p| {
        f(p)?;
        probe = p
            .rng_mut()
            .random_for_ids("persons", &ids, 2)
            .expect("probe person streams");
        Ok(())
    })
    .unwrap_or_else(|e| panic!("{case} {step} {mode}: {e}"));
    let expected = load_table(dir, "persons", &format!("after_{step}.parquet"));
    compare_persons(case, step, mode, p.table("persons").unwrap(), &expected);
    let reference = fixtures::Table::read_path(&dir.join(format!("{step}_probe.csv"))).f64("value");
    check(
        &format!("{case}, {step}, {mode}"),
        "Worker steps: RNG offsets",
        compare_f64_bitwise(&probe, &reference),
    );
}

#[test]
fn worker_steps_chained_match_upstream() {
    let manifest = fixtures::read_json("worker_steps/manifest.json");
    assert_eq!(manifest["source"], SOURCE);
    assert_eq!(
        manifest["commit"],
        "8ca6741c83e44e70fbfe718cb91066dece989805"
    );
    assert_eq!(manifest["cases"].as_object().unwrap().len(), CASES.len());
    for case in CASES {
        let dir = case_dir(case);
        let mut chained = pipeline(&dir, "input_persons.parquet");
        for step in STEPS {
            run_and_compare(&mut chained, &dir, case, step, "chained");
        }
    }
}

fn alone(step: &str) {
    for case in CASES {
        let dir = case_dir(case);
        let mut p = pipeline(&dir, &format!("before_{step}.parquet"));
        run_and_compare(&mut p, &dir, case, step, "alone");
    }
}

#[test]
fn worker_step_telecommute_alone_matches_upstream() {
    alone("telecommute_status");
}

#[test]
fn worker_step_subsidy_alone_matches_upstream() {
    alone("transit_pass_subsidy");
}

#[test]
fn worker_step_ownership_alone_matches_upstream() {
    alone("transit_pass_ownership");
}

#[test]
fn worker_step_utilities_probabilities_and_uniforms_match_upstream() {
    for case in CASES {
        let dir = case_dir(case);
        for step in STEPS {
            let mut p = pipeline(&dir, &format!("before_{step}.parquet"));
            // Replay the exact preprocessed choosers observed at eval_utilities.
            let choosers = load_table(&dir, "persons", &format!("{step}_choosers.parquet"));
            let mut raw = p.config().model_settings(&format!("{step}.yaml")).unwrap();
            raw.values.remove("preprocessor");
            let settings = LogitSettings::from_settings(&raw).unwrap();
            let spec = p.config().spec(&settings.spec).unwrap();
            let coefficients = p
                .config()
                .coefficients(settings.coefficients.as_ref().unwrap())
                .unwrap();
            let matrix = p.config().coefficient_matrix(&spec, &coefficients).unwrap();
            let constants = mapping_names(&settings.constants)
                .into_iter()
                .collect::<Vec<_>>();
            let mut utilities = Vec::new();
            let mut probs = Vec::new();
            let mut uniforms = Vec::new();
            p.run_step(step, |p| {
                let frame = Rc::new(Frame::from_table(&choosers));
                if settings.logit_type == LogitType::Mnl {
                    let result = simple_simulate_mnl(p, frame, &matrix, &constants, step)?;
                    utilities = result.utilities;
                    probs = result.probs;
                    uniforms = result.rands;
                } else {
                    let nest = p.config().nests(&settings, &coefficients)?.unwrap();
                    let result = tm_abm::mode::simple_simulate_nl(
                        p,
                        frame,
                        &matrix,
                        &nest_spec(&nest)?,
                        &constants,
                        false,
                        step,
                    )?;
                    utilities = result.utilities;
                    probs = result.base_probabilities;
                    uniforms = result.rands;
                }
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{case} {step}: {e}"));
            let expected = parquet::read_path(&dir.join(format!("{step}_utilities.parquet")));
            let row_major = |f: &parquet::Frame| {
                let columns: Vec<_> = f
                    .names
                    .iter()
                    .filter(|name| name.as_str() != "person_id")
                    .map(|name| f.f64(name))
                    .collect();
                (0..f.len())
                    .flat_map(|row| columns.iter().map(move |col| col[row]))
                    .collect::<Vec<_>>()
            };
            check(
                &format!("{case}, {step}"),
                "Worker steps: utilities",
                compare_f64(
                    &utilities,
                    &row_major(&expected),
                    tolerances::ACTIVITYSIM_FLOAT,
                ),
            );
            // EET chooses on perturbed utilities, not probability draws.
            if !case.starts_with("eet") {
                let expected =
                    parquet::read_path(&dir.join(format!("{step}_probabilities.parquet")));
                check(
                    &format!("{case}, {step}"),
                    "Worker steps: probabilities",
                    compare_f64(&probs, &row_major(&expected), tolerances::ACTIVITYSIM_FLOAT),
                );
                let expected = parquet::read_path(&dir.join(format!("{step}_uniforms.parquet")));
                check(
                    &format!("{case}, {step}"),
                    "Worker steps: uniforms",
                    compare_f64_bitwise(&uniforms, &expected.f64("uniform")),
                );
            }
        }
    }
}

/// Disposable config copies keep malformed cases out of the checked fixtures.
fn disposable(name: &str) -> PathBuf {
    let root = fixtures::workspace_root().join("target/review-worker-steps/test-copies");
    let dest = root.join(format!("{}-{name}", std::process::id()));
    std::fs::create_dir_all(dest.join("configs")).unwrap();
    std::fs::create_dir_all(dest.join("data")).unwrap();
    let source = case_dir("seed0");
    for item in std::fs::read_dir(&source).unwrap() {
        let item = item.unwrap();
        if item.path().is_file() {
            std::fs::copy(item.path(), dest.join(item.file_name())).unwrap();
        }
    }
    for item in std::fs::read_dir(source.join("configs")).unwrap() {
        let item = item.unwrap();
        std::fs::copy(item.path(), dest.join("configs").join(item.file_name())).unwrap();
    }
    dest
}

#[test]
fn worker_steps_reject_invalid_settings_filters_and_empty_choosers() {
    let manifest = fixtures::read_json("worker_steps/manifest.json");
    let negative = manifest["negative_cases"]
        .as_array()
        .expect("upstream rejection observations");
    assert_eq!(negative.len(), 22);
    for case in negative {
        let name = case["name"].as_str().unwrap();
        let step = case["step"].as_str().unwrap();
        let dir = fixtures::path(&format!("worker_steps/negative/{name}"));
        let mut p = pipeline(&dir, "input_persons.parquet");
        let result = p.run_model(step);
        check(
            name,
            "Worker steps: upstream rejection",
            compare_exact(&[result.is_err()], &[true]),
        );
        assert!(
            p.checkpoints().is_empty(),
            "rejection cannot checkpoint: {name}"
        );
    }
    for step in STEPS {
        for (label, addition, expected) in [
            ("unknown", "MISSPELLED_SETTING: true\n", "unknown setting"),
            (
                "missing-coefficients",
                "COEFFICIENTS: null\n",
                "COEFFICIENTS is required",
            ),
            ("missing-spec", "SPEC: absent.csv\n", "absent.csv"),
            (
                "mnl-nests",
                "NESTS: {name: root, coefficient: 1, alternatives: [a, b]}\n",
                "NESTS cannot be provided",
            ),
            ("bad-logit", "LOGIT_TYPE: BAD\n", "neither MNL nor NL"),
        ] {
            let dir = disposable(&format!("{step}-{label}"));
            let path = dir.join("configs").join(format!("{step}.yaml"));
            // Config inheritance lets the existing reader resolve the override.
            let original = path.with_file_name(format!("{step}_base.yaml"));
            std::fs::rename(&path, &original).unwrap();
            let text = format!("inherit_settings: {step}_base.yaml\n{addition}");
            std::fs::write(&path, text).unwrap();
            let mut p = pipeline(&dir, "input_persons.parquet");
            let error = p.run_model(step).unwrap_err().to_string();
            assert!(error.contains(expected), "{step}/{label}: {error}");
            assert!(
                p.checkpoints().is_empty(),
                "a rejected step must not checkpoint"
            );
        }
        let dir = disposable(&format!("{step}-empty"));
        let mut p = pipeline(&dir, "input_persons.parquet");
        let persons = p.table("persons").unwrap().take(&[]);
        p.add_table(persons).unwrap();
        let error = p.run_model(step).unwrap_err().to_string();
        assert!(error.contains("at least one chooser"), "{step}: {error}");
    }
    for filter in ["missing_column", "age"] {
        let dir = disposable(filter);
        let file = dir.join("configs/telecommute_status.yaml");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(
            file,
            format!("{text}\nCHOOSER_FILTER_COLUMN_NAME: {filter}\n"),
        )
        .unwrap();
        let error = pipeline(&dir, "input_persons.parquet")
            .run_model("telecommute_status")
            .unwrap_err();
        assert!(error.to_string().contains(filter), "{error}");
    }
}

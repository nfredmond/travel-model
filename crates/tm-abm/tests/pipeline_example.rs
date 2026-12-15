//! The intended calling pattern, end to end: open the model pack under an
//! override layer, load inputs and skims, and run the model steps in the
//! order the settings list them through the final summary reports.
//!
//! This example uses the `seed0_all` fixture case (all 5,000 households,
//! base seed 0). The skims come from the fixture's Parquet copy of
//! `skims.omx`; any `tm_abm::los::SkimSource` works the same way.

mod pipeline_support;

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_parity::fixtures;

#[test]
fn run_the_full_model_end_to_end() {
    let t0 = Instant::now();

    // 1. The pack's configs, with the case's override folder searched first
    //    (`activitysim run -c configs_override -c configs`).
    let pack = Pack::open(pipeline_support::pack_root()).expect("pack opens");
    let override_dir = fixtures::path("prototype_mtc/seed0_all/configs_override");
    let config = pack
        .config_with_overrides(&[override_dir])
        .expect("config opens");
    let models = config
        .settings()
        .models()
        .expect("models list")
        .expect("settings list the models");

    // 2. Give each run a new output folder for the five reporting steps.
    let mut pipeline = Pipeline::new(config, &[pipeline_support::data_dir()]).expect("pipeline");

    let output = std::env::temp_dir().join(format!(
        "tm-pipeline-example-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&output).expect("create a fresh output directory");
    pipeline.set_output_dir(Some(output.clone()));

    // 3. Skims, held as float32 for the configured time periods.
    let skims = pipeline_support::skim_source();
    pipeline.load_skims(&skims).expect("skims load");
    let loaded = t0.elapsed();

    // 4. Every configured step must run, including all outputs.
    let t1 = Instant::now();
    assert_eq!(models.len(), 34);
    for step in &models {
        pipeline
            .run_model(step)
            .unwrap_or_else(|e| panic!("{step}: {e}"));
    }
    let steps = t1.elapsed();

    // Each step left a checkpoint naming the tables it wrote.
    let names: Vec<&str> = pipeline
        .checkpoints()
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(
        names, models,
        "one checkpoint per step, in the order the steps ran"
    );
    assert_eq!(names.last(), Some(&"summarize"));
    assert!(output.join("data_dict.csv").is_file());
    assert!(output.join("final_trips.csv").is_file());
    let reports = std::fs::read_dir(output.join("summarize"))
        .expect("summary reports")
        .filter(|p| {
            p.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "csv")
        })
        .count();
    assert_eq!(reports, 24);
    assert_eq!(pipeline.table("trips").expect("trips").len(), 23_583);
    assert_eq!(
        names[..6],
        [
            "initialize_landuse",
            "initialize_households",
            "compute_accessibility",
            "school_location",
            "workplace_location",
            "auto_ownership_simulate"
        ]
    );
    let households = pipeline.table("households").expect("households");
    assert_eq!(households.len(), 5000);
    assert_eq!(pipeline.table("persons").expect("persons").len(), 8212);
    let accessibility = pipeline.table("accessibility").expect("accessibility");
    assert_eq!(accessibility.column_names().len(), 10);
    for c in pipeline.checkpoints() {
        eprintln!("checkpoint {}: wrote {:?}", c.name, c.tables);
    }
    eprintln!(
        "{}: configs, inputs folder, and skims in {loaded:.2?}; {} steps in {steps:.2?}",
        pack.results_label(),
        names.len()
    );
    std::fs::remove_dir_all(output).expect("clean up example output");
}

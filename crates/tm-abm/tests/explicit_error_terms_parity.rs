//! Explicit error terms (`use_explicit_error_terms: True`, ActivitySim 1.6)
//! against ActivitySim 1.6.0 running `prototype_mtc` with the setting on
//! (`eet_seed0`, `eet_seed1`: all 5,000 households, shadow pricing off;
//! `sample_method` unset, so location and destination sampling use
//! `poisson`).
//!
//! The engine's EET path is ported for multinomial `simple_simulate`,
//! `interaction_simulate`, `interaction_sample_simulate` with draws keyed
//! to alternative IDs and its logsums, nested logit `simple_simulate` with
//! exact leaf error terms and its logsums, Poisson sampling of destinations
//! with draws keyed to a stable zone universe, CDAP's household choice, and
//! joint tour participation's chooser (see `tm_abm::eet` and
//! `tm_abm::location::sample`). That covers every model step of
//! `prototype_mtc`, listed in [`STEPS`]. Each is run from ActivitySim's
//! tables before it, and every table ActivitySim wrote at the step is
//! compared (index, columns, dtypes, values; floats within
//! `ACTIVITYSIM_FLOAT`). Every choice must match.
//!
//! Shadow pricing with the setting on is compared in
//! `shadow_pricing_parity.rs` (the `sp_eet_*` cases).

mod pipeline_support;

use pipeline_support::{
    ReferenceCheckpoints, checkpoint_before, compare_checkpoint, new_pipeline, record, skim_source,
};
use tm_abm::steps::step_function;

const MODE: &str = "explicit error terms, step test";

/// Every model step, with the kernel that makes its choice.
const STEPS: [(&str, &str); 29] = [
    ("initialize_landuse", "no choice"),
    ("initialize_households", "no logit choice"),
    ("compute_accessibility", "no choice"),
    (
        "school_location",
        "Poisson sample keyed to all size-term zones; interaction_sample_simulate keyed to zone IDs",
    ),
    (
        "workplace_location",
        "Poisson sample keyed to all size-term zones; interaction_sample_simulate keyed to zone IDs",
    ),
    ("auto_ownership_simulate", "simple_simulate MNL"),
    ("free_parking", "simple_simulate MNL"),
    (
        "cdap_simulate",
        "household pattern by Gumbel argmax; extra members by probability draw",
    ),
    ("mandatory_tour_frequency", "simple_simulate MNL"),
    (
        "mandatory_tour_scheduling",
        "interaction_sample_simulate keyed to tdd IDs",
    ),
    ("joint_tour_frequency", "simple_simulate MNL"),
    ("joint_tour_composition", "simple_simulate MNL"),
    (
        "joint_tour_participation",
        "participants chooser by Gumbel argmax",
    ),
    (
        "joint_tour_destination",
        "Poisson sample keyed to the segment's size-term zones; choice keyed to land use zones",
    ),
    (
        "joint_tour_scheduling",
        "interaction_sample_simulate keyed to tdd IDs",
    ),
    ("non_mandatory_tour_frequency", "interaction_simulate MNL"),
    (
        "non_mandatory_tour_destination",
        "Poisson sample keyed to the segment's size-term zones; choice keyed to land use zones",
    ),
    (
        "non_mandatory_tour_scheduling",
        "interaction_sample_simulate keyed to tdd IDs",
    ),
    (
        "tour_mode_choice_simulate",
        "simple_simulate nested logit, exact leaf error terms",
    ),
    ("atwork_subtour_frequency", "simple_simulate MNL"),
    (
        "atwork_subtour_destination",
        "Poisson sample keyed to the segment's size-term zones; choice keyed to land use zones",
    ),
    (
        "atwork_subtour_scheduling",
        "interaction_sample_simulate keyed to tdd IDs",
    ),
    (
        "atwork_subtour_mode_choice",
        "simple_simulate nested logit, exact leaf error terms",
    ),
    ("stop_frequency", "simple_simulate MNL"),
    ("trip_purpose", "probability draw, unchanged by EET"),
    (
        "trip_destination",
        "Poisson sample of all zones; choice keyed to zone IDs",
    ),
    (
        "trip_purpose_and_destination",
        "re-runs only trips that failed trip_destination",
    ),
    ("trip_scheduling", "probability draw, unchanged by EET"),
    (
        "trip_mode_choice",
        "simple_simulate nested logit, exact leaf error terms",
    ),
];

fn step_test(case: &str, step: &str) {
    let reference = ReferenceCheckpoints::read(case);
    let skims = skim_source();
    let mut p = new_pipeline(case, &skims);
    assert!(
        tm_abm::eet::enabled(&p).unwrap(),
        "{case}: the case's settings turn explicit error terms on"
    );
    if step != "initialize_landuse" {
        let before = checkpoint_before(&reference, step);
        p.restore_checkpoint(&before, reference.tables_at(&before))
            .expect("restore");
    }
    p.run_model(step)
        .unwrap_or_else(|e| panic!("{case}: {step} failed: {e}"));
    let totals = compare_checkpoint(&p, &reference, step);
    record(step, case, MODE, &totals);
}

#[test]
fn the_list_covers_every_step() {
    let config = pipeline_support::case_config("eet_seed0");
    let mut steps: Vec<String> = config
        .settings()
        .models()
        .unwrap()
        .unwrap()
        .into_iter()
        .take_while(|s| s != "write_data_dictionary")
        .collect();
    steps.sort();
    let mut listed: Vec<String> = STEPS.iter().map(|(s, _)| s.to_string()).collect();
    listed.sort();
    assert_eq!(steps, listed);
    for (s, _) in STEPS {
        assert!(step_function(s).is_some(), "{s} is not implemented");
    }
}

macro_rules! eet_tests {
    ($($name:ident: $step:literal;)*) => {
        $(
            #[test]
            fn $name() {
                step_test("eet_seed0", $step);
                step_test("eet_seed1", $step);
            }
        )*
    };
}

eet_tests! {
    initialize_landuse: "initialize_landuse";
    initialize_households: "initialize_households";
    compute_accessibility: "compute_accessibility";
    school_location: "school_location";
    workplace_location: "workplace_location";
    auto_ownership_simulate: "auto_ownership_simulate";
    free_parking: "free_parking";
    cdap_simulate: "cdap_simulate";
    mandatory_tour_frequency: "mandatory_tour_frequency";
    mandatory_tour_scheduling: "mandatory_tour_scheduling";
    joint_tour_frequency: "joint_tour_frequency";
    joint_tour_composition: "joint_tour_composition";
    joint_tour_participation: "joint_tour_participation";
    joint_tour_destination: "joint_tour_destination";
    joint_tour_scheduling: "joint_tour_scheduling";
    non_mandatory_tour_frequency: "non_mandatory_tour_frequency";
    non_mandatory_tour_destination: "non_mandatory_tour_destination";
    non_mandatory_tour_scheduling: "non_mandatory_tour_scheduling";
    tour_mode_choice_simulate: "tour_mode_choice_simulate";
    atwork_subtour_frequency: "atwork_subtour_frequency";
    atwork_subtour_destination: "atwork_subtour_destination";
    atwork_subtour_scheduling: "atwork_subtour_scheduling";
    atwork_subtour_mode_choice: "atwork_subtour_mode_choice";
    stop_frequency: "stop_frequency";
    trip_purpose: "trip_purpose";
    trip_destination: "trip_destination";
    trip_purpose_and_destination: "trip_purpose_and_destination";
    trip_scheduling: "trip_scheduling";
    trip_mode_choice: "trip_mode_choice";
}

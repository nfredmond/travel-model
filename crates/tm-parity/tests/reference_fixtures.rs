//! The reference fixtures exist and come from the pinned source versions.
//! These fail, with rebuild instructions, when fixtures are missing or stale.

use tm_parity::fixtures::{Table, read_json};

#[test]
fn sioux_falls_fixtures_come_from_pinned_aequilibrae() {
    let manifest = read_json("sioux_falls/manifest.json");
    assert_eq!(manifest["versions"]["aequilibrae"], "1.7.2");
    assert_eq!(manifest["cores"], 1, "reference runs must use one core");

    let links = Table::read("sioux_falls/inputs/links.csv");
    assert_eq!(links.len(), 76);
    let nodes = Table::read("sioux_falls/inputs/nodes.csv");
    assert_eq!(nodes.len(), 24);
    let demand = Table::read("sioux_falls/inputs/demand.csv");
    assert_eq!(demand.len(), 24 * 24);
    let total: f64 = demand.f64("matrix").iter().sum();
    assert_eq!(total, 360_600.0);
}

#[test]
fn prototype_mtc_fixtures_come_from_pinned_activitysim() {
    let manifest = read_json("prototype_mtc/manifest.json");
    assert_eq!(manifest["versions"]["activitysim"], "1.6.0");
    assert_eq!(
        manifest["upstream_regression_check"]["matches"], true,
        "the reference environment must reproduce ActivitySim's own regression file"
    );
    assert_eq!(manifest["upstream_regression_check"]["trips"], 79);
    for case in ["seed0_all", "seed1_all"] {
        assert_eq!(
            manifest["cases"][case]["rows"]["households"], 5000,
            "{case}"
        );
        assert_eq!(manifest["cases"][case]["rows"]["persons"], 8212, "{case}");
    }
    assert_eq!(manifest["skims"]["matrices"], 826);
}

#[test]
fn parquet_reader_keeps_checkpoint_types() {
    use tm_core::table::DType;
    use tm_parity::parquet;

    let persons = parquet::read(
        "prototype_mtc/seed0_all/output/pipeline.parquetpipeline/persons/workplace_location.parquet",
    );
    assert_eq!(persons.len(), 8212);
    // docs/dtype-census.md, section 6: these persons columns are float32.
    assert_eq!(persons.column("distance_to_work").dtype(), DType::F32);
    assert_eq!(
        persons.column("work_auto_savings_ratio").dtype(),
        DType::F32
    );
    assert!(persons.column("ptype").dtype().is_integer());
    assert!(
        persons.i64("workplace_zone_id").iter().any(|&z| z > 0),
        "some person has a workplace"
    );

    let skims = parquet::read("prototype_mtc/inputs/skims.parquet");
    assert_eq!(skims.len(), 25 * 25);
    assert_eq!(
        skims.names.len(),
        826 + 2,
        "826 matrices plus origin and destination index"
    );
    assert_eq!(
        skims.column("DIST").dtype(),
        DType::F64,
        "the skim file itself is float64"
    );
}

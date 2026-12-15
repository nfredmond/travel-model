pub fn check_matrices(
    root: &str,
    case: &str,
    output: &std::path::Path,
    p: &tm_abm::pipeline::Pipeline,
    files: &[serde_json::Value],
) {
    use tm_abm::trips::matrices::read_matrix_file;
    use tm_parity::{compare_exact, compare_f64, ledger, parquet, tolerances};
    assert_eq!(files.len(), 5);
    let ours = p.trip_matrices().expect("matrix results");
    assert_eq!(ours.files.len(), files.len());
    for (reference, period) in files.iter().zip(["am", "ea", "ev", "md", "pm"]) {
        let name = reference["source_file"].as_str().unwrap();
        assert_eq!(name, format!("trips_{period}.omx"));
        let data = ours.file(name).unwrap();
        let stem = data.stem();
        let label = format!("{case} {name}");
        let zones = reference["zones"]
            .as_array()
            .unwrap()
            .iter()
            .map(|z| z.as_i64().unwrap())
            .collect::<Vec<_>>();
        let n = zones.len();
        assert_eq!(reference["shape"], serde_json::json!([n, n]));
        assert_eq!(reference["mapping_name"], data.mapping_name);
        ledger::check(
            crate::output_support::SOURCE,
            "End-of-run matrix zone order",
            &label,
            &compare_exact(&data.zones, &zones),
            "Same zone labels and order in each axis",
        );
        let mut names = data
            .matrices
            .iter()
            .map(|pair| pair.0.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        let mut expected = reference["matrices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect::<Vec<_>>();
        expected.sort_unstable();
        ledger::check(
            crate::output_support::SOURCE,
            "End-of-run matrix names",
            &label,
            &compare_exact(&names, &expected),
            "OMX matrix names for this time period",
        );
        let frame = parquet::read(&format!("{root}/{case}/trip_matrices/{stem}.parquet"));
        assert_eq!(frame.len(), n * n);
        for (i, (o, d)) in frame
            .i64("origin")
            .into_iter()
            .zip(frame.i64("destination"))
            .enumerate()
        {
            assert_eq!((o, d), (zones[i / n], zones[i % n]));
        }
        let roundtrip = read_matrix_file(&output.join(format!("{stem}.json"))).unwrap();
        assert_eq!(&roundtrip, data);
        for k in names {
            let actual = data.matrix(k).unwrap();
            let reference = frame.f64(k);
            let id = format!("{label} {k}");
            ledger::check(
                crate::output_support::SOURCE,
                "End-of-run trip matrices",
                &id,
                &compare_f64(actual, &reference, tolerances::ACTIVITYSIM_FLOAT),
                "All row-major cells from reference OMX, by OD",
            );
            // A round trip is a native integrity check, not a second
            // independent upstream comparison.
            let bits = tm_parity::compare_f64_bitwise(roundtrip.matrix(k).unwrap(), actual);
            assert_eq!(bits.failures, 0, "{id} native matrix file changed bits");
        }
    }
}

/// The pinned report has no line separating used keys from unused ones.
/// Get each boundary from its own implementation, before sorting either set.
/// Sorting the entire file would hide misclassified plain keys.
pub fn check_usage(
    case: &str,
    pipeline: &tm_abm::pipeline::Pipeline,
    output: &std::path::Path,
    reference: &std::path::Path,
    observed: &serde_json::Value,
) {
    let read = |dir: &std::path::Path| super::output_support::read(&dir.join("skim_usage.txt"));
    let split = |s: String, n: usize| {
        let mut names = s
            .strip_prefix("\n### skim_dict usage\n")
            .expect("usage header")
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut unused = names.split_off(n);
        names.sort();
        unused.sort();
        (names, unused)
    };
    let used = observed
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let (actual_used, actual_unused) = pipeline.skims().unwrap().usage().unwrap();
    let (c, d) = split(read(reference), used.len());
    tm_parity::ledger::check(
        super::output_support::SOURCE,
        "Skim usage counts",
        case,
        &tm_parity::compare_exact(
            &[actual_used.len(), actual_unused.len()],
            &[c.len(), d.len()],
        ),
        "Number of used lookup keys and unused base names in the source report",
    );
    let (a, b) = split(read(output), actual_used.len());
    assert_eq!(c, used, "upstream keys and usage file differ");
    assert_eq!(b.len(), actual_unused.len());
    assert!(!c.is_empty() && !d.is_empty());
    for (name, ours, theirs) in [("used", a, c), ("unused", b, d)] {
        tm_parity::ledger::check(
            super::output_support::SOURCE,
            "Skim usage by group",
            &format!("{case} {name}"),
            &tm_parity::compare_exact(&ours, &theirs),
            "Used and unused groups split at the observed boundary. Unordered within each group, including (matrix, period) keys",
        );
    }
}

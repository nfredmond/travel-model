//! Every config YAML file in the pack, parsed by the Rust loader, equals
//! PyYAML's parse (yaml.SafeLoader, as ActivitySim reads settings), node by
//! node and type by type.

mod common;

use common::{PYYAML, compare_lines, decode, flatten, pack_configs};
use tm_parity::{fixtures, ledger};

#[test]
fn every_config_yaml_matches_pyyaml() {
    let index = fixtures::read_json("prototype_mtc/configs/yaml_index.json");
    let files: Vec<String> = index["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|f| f["file"].as_str().expect("file").to_string())
        .collect();
    assert_eq!(
        files.len(),
        37,
        "the fixture lists {} YAML files",
        files.len()
    );

    // The pack must hold exactly the YAML files PyYAML read.
    let mut in_pack: Vec<String> = std::fs::read_dir(pack_configs())
        .expect("pack configs")
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.ends_with(".yaml"))
        .collect();
    in_pack.sort();
    assert_eq!(
        in_pack, files,
        "pack YAML files differ from the fixture's list"
    );

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for file in &files {
        let stem = file.trim_end_matches(".yaml");
        let fx = fixtures::read_json(&format!("prototype_mtc/configs/yaml/{stem}.json"));
        let want = decode(&fx["value"]);
        let got = tm_abm::yaml::load_file(&pack_configs().join(file))
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        flatten(&got, file, &mut actual);
        flatten(&want, file, &mut expected);
    }
    let cmp = compare_lines(&actual, &expected);
    let diffs = index["yaml12_differences"]
        .as_array()
        .expect("differences")
        .len();
    ledger::check(
        PYYAML,
        "Config YAML loader",
        "prototype_mtc configs, 37 YAML files, every node",
        &cmp,
        &format!(
            "types and values exact, floats by bit pattern, mapping order kept; plain scalars that YAML 1.2 would read differently: {diffs}"
        ),
    );
}

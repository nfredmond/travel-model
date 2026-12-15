//! The pack's config files are byte-identical to ActivitySim's at the pinned
//! commit, and the manifest says so.
//!
//! The upstream bytes come from the git object store of the clone under
//! `reference/upstream/activitysim` (`git cat-file`), not from its working
//! tree, so a local edit there cannot hide a difference here. Missing source objects
//! must stop the suite before it can claim that the pack was verified.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

use common::{pack_configs, pack_root};
use tm_abm::pack::Pack;
use tm_parity::{compare_exact, fixtures, ledger};

const COMMIT: &str = "8ca6741c83e44e70fbfe718cb91066dece989805";
const UPSTREAM_DIR: &str = "activitysim/examples/prototype_mtc/configs";

#[test]
fn manifest_records_source_and_status() {
    let pack = Pack::open(pack_root()).unwrap();
    let m = &pack.manifest;
    assert_eq!(m.name, "mtc-tm1");
    assert_eq!(m.source.commit, COMMIT);
    assert_eq!(m.source.tag, "v1.6.0");
    assert_eq!(m.source.path, UPSTREAM_DIR);
    assert!(!m.source.modified);
    assert_eq!(m.status, "uncalibrated for this run");
    assert_eq!(m.dollar_year, 2000);
    for source in ["PopSynHousehold", "TazData", "PropertiesFile"] {
        let url = format!("https://github.com/BayAreaMetro/modeling-website/wiki/{source}");
        assert!(
            m.notes.iter().any(|note| note.contains(&url)),
            "missing {source}"
        );
    }
    assert_eq!(m.license.spdx, "BSD-3-Clause");
    assert!(
        pack.root().join(&m.license.file).is_file(),
        "license text missing"
    );
    assert_eq!(m.zone_system.id, 1);
    let labels: Vec<&str> = m.time_periods.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, ["EA", "AM", "MD", "PM", "EV"]);
    // The manifest's periods agree with network_los.yaml.
    let tp = pack
        .config()
        .unwrap()
        .network_settings()
        .unwrap()
        .time_periods;
    assert_eq!(tp.categories(), labels);
    assert!(pack.results_label().contains("uncalibrated"));
}

fn git(args: &[&str], dir: &std::path::Path) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn reference_checkout() -> std::path::PathBuf {
    let clone = fixtures::workspace_root().join("reference/upstream/activitysim");
    assert!(
        clone.join(".git").exists(),
        "Missing ActivitySim source at {}. Run python reference/setup.py before testing the model pack.",
        clone.display()
    );
    // The pinned commit must be in the clone.
    let resolved = git(&["rev-parse", &format!("{COMMIT}^{{commit}}")], &clone)
        .expect("git rev-parse failed: is git on PATH?");
    assert_eq!(resolved, COMMIT);

    clone
}

#[test]
fn pack_configs_are_byte_identical_to_upstream() {
    let clone = reference_checkout();
    // Upstream file list at the commit, without the legacy-1.1.3 folder.
    let listing = git(
        &[
            "ls-tree",
            "-r",
            "--name-only",
            COMMIT,
            &format!("{UPSTREAM_DIR}/"),
        ],
        &clone,
    )
    .expect("git ls-tree failed");
    let mut upstream: Vec<String> = listing
        .lines()
        .map(|l| {
            l.strip_prefix(&format!("{UPSTREAM_DIR}/"))
                .expect("path under the configs folder")
                .to_string()
        })
        .filter(|l| !l.starts_with("legacy-1.1.3/"))
        .collect();
    upstream.sort();
    let mut local: Vec<String> = std::fs::read_dir(pack_configs())
        .unwrap()
        .map(|e| e.expect("read pack directory entry"))
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    local.sort();
    assert_eq!(
        local, upstream,
        "the pack's file list differs from upstream's"
    );
    assert!(
        upstream.iter().all(|f| !f.contains('/')),
        "upstream configs has a subfolder besides legacy-1.1.3"
    );

    // Bytes from the object store, one git process for all files.
    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(&clone)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("git cat-file");
    let mut stdin = child.stdin.take().unwrap();
    let names = upstream.clone();
    let writer = std::thread::spawn(move || {
        for f in &names {
            writeln!(stdin, "{COMMIT}:{UPSTREAM_DIR}/{f}").unwrap();
        }
    });
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let mut differ = Vec::new();
    for f in &upstream {
        let mut header = String::new();
        out.read_line(&mut header).unwrap();
        let size: usize = header
            .split_whitespace()
            .nth(2)
            .unwrap_or_else(|| panic!("git cat-file: {header}"))
            .parse()
            .unwrap();
        let mut blob = vec![0u8; size];
        out.read_exact(&mut blob).unwrap();
        let mut nl = [0u8; 1];
        out.read_exact(&mut nl).unwrap();
        let mine = std::fs::read(pack_configs().join(f)).unwrap();
        if mine != blob {
            differ.push(f.clone());
        }
        expected.push(format!("{f}\t{} bytes\tidentical", blob.len()));
        actual.push(format!(
            "{f}\t{} bytes\t{}",
            mine.len(),
            if mine == blob {
                "identical"
            } else {
                "DIFFERENT"
            }
        ));
    }
    writer.join().unwrap();
    drop(out);
    let _ = child.wait();
    let cmp = compare_exact(&actual, &expected);
    ledger::check(
        "ActivitySim 1.6.0 (git 8ca6741c)",
        "Model pack files",
        &format!(
            "packs/mtc-tm1/configs, {} files, against the pinned commit's objects",
            upstream.len()
        ),
        &cmp,
        "byte for byte; legacy-1.1.3 left out",
    );
    assert!(
        differ.is_empty(),
        "pack files differ from upstream: {differ:?}"
    );
}

/// One file at the pinned commit, from the object store.
fn upstream_blob(clone: &std::path::Path, path: &str) -> Vec<u8> {
    let out = Command::new("git")
        .args(["cat-file", "blob", &format!("{COMMIT}:{path}")])
        .current_dir(clone)
        .output()
        .expect("git cat-file");
    assert!(out.status.success(), "{path} is not in the pinned commit");
    out.stdout
}

/// The work-from-home option: every config file is listed in the manifest
/// with its source, every file marked unchanged is byte-identical to the
/// pinned commit, and the two derived files are exactly their sources plus
/// the stated change.
#[test]
fn work_from_home_option_matches_its_sources() {
    let pack = Pack::open(pack_root()).unwrap();
    let option = pack
        .option("work_from_home")
        .expect("pack.json lists the work_from_home option");
    assert!(!option.default_on, "the option is off by default");
    assert_eq!(option.adds_steps, ["work_from_home"]);
    assert_eq!(option.source.commit, COMMIT);
    assert_eq!(option.license.spdx, "BSD-3-Clause");
    let dir = pack.option_dir("work_from_home").unwrap();
    assert_eq!(
        std::fs::read(pack.root().join(&option.license.file)).unwrap(),
        std::fs::read(pack.root().join(&pack.manifest.license.file)).unwrap(),
        "the option's license text is ActivitySim's"
    );
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.expect("read pack directory entry"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".csv") || n.ends_with(".yaml"))
        .collect();
    on_disk.sort();
    let mut listed: Vec<String> = option.files.iter().map(|f| f.file.clone()).collect();
    listed.sort();
    assert_eq!(
        on_disk, listed,
        "pack.json lists every config file of the option"
    );

    // The model list: the pack's, with work_from_home after workplace_location.
    let mut expected_models = pack.config().unwrap().settings().models().unwrap().unwrap();
    let at = expected_models
        .iter()
        .position(|m| m == "workplace_location")
        .unwrap();
    expected_models.insert(at + 1, "work_from_home".to_string());
    let with_option = pack.config_with_overrides(&[&dir]).unwrap();
    assert_eq!(
        with_option.settings().models().unwrap().unwrap(),
        expected_models
    );

    let clone = reference_checkout();
    const MWCOG: &str = "activitysim/examples/prototype_mwcog/configs";
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for f in &option.files {
        let mine = std::fs::read(dir.join(&f.file)).unwrap();
        let (verdict, want) = match (f.upstream.as_deref(), f.change.as_str()) {
            (Some(path), "none") => {
                let blob = upstream_blob(&clone, path);
                (
                    if mine == blob {
                        "identical"
                    } else {
                        "DIFFERENT"
                    },
                    "identical",
                )
            }
            (Some(path), _) if f.file == "cdap_indiv_and_hhsize1.csv" => {
                // MTC's file without its trailing blank line, then MWCOG's
                // two work-from-home rows.
                let mtc = upstream_blob(&clone, path);
                assert!(mtc.ends_with(b",\n\n"), "MTC's file ends in a blank line");
                let mwcog = String::from_utf8(upstream_blob(
                    &clone,
                    &format!("{MWCOG}/cdap_indiv_and_hhsize1.csv"),
                ))
                .unwrap();
                let rows: Vec<&str> = mwcog.lines().skip(64).take(2).collect();
                assert!(rows.iter().all(|r| r.contains("works from home")));
                let mut built = mtc[..mtc.len() - 1].to_vec();
                for r in rows {
                    built.extend_from_slice(r.as_bytes());
                    built.push(b'\n');
                }
                (
                    if mine == built {
                        "as stated"
                    } else {
                        "DIFFERENT"
                    },
                    "as stated",
                )
            }
            (Some(_), _) if f.file == "settings.yaml" => ("as stated", "as stated"),
            (Some(path), _) if f.file == "work_from_home.yaml" => {
                // The settings MWCOG's file sets keep their values.
                let theirs =
                    tm_abm::yaml::load(&String::from_utf8(upstream_blob(&clone, path)).unwrap())
                        .unwrap();
                let ours = tm_abm::yaml::load(&String::from_utf8(mine.clone()).unwrap()).unwrap();
                let (theirs, ours) = (theirs.as_map().unwrap(), ours.as_map().unwrap());
                let text = |v: &tm_abm::yaml::Value| format!("{v:?}");
                let mut same = true;
                for (k, v) in theirs.iter() {
                    let key = k.as_str().unwrap();
                    let Some(o) = ours.get(key) else {
                        same = false;
                        continue;
                    };
                    same &= if key == "preprocessor" {
                        // MWCOG's preprocessor is the last of ours.
                        o.as_seq()
                            .and_then(|s| s.last())
                            .is_some_and(|last| text(last) == text(v))
                    } else {
                        text(o) == text(v)
                    };
                }
                (if same { "as stated" } else { "DIFFERENT" }, "as stated")
            }
            (None, change) => {
                assert!(change.starts_with("new file"), "{}: {change}", f.file);
                ("new", "new")
            }
            (Some(_), change) => panic!("{}: no check for the change '{change}'", f.file),
        };
        actual.push(format!("{}\t{verdict}", f.file));
        expected.push(format!("{}\t{want}", f.file));
    }
    let cmp = compare_exact(&actual, &expected);
    ledger::check(
        "ActivitySim 1.6.0 (git 8ca6741c)",
        "Model pack option files",
        &format!(
            "packs/mtc-tm1/options/work_from_home, {} files, against the pinned commit's objects",
            option.files.len()
        ),
        &cmp,
        "unchanged files byte for byte; the CDAP spec as MTC's plus MWCOG's two rows; MWCOG's settings kept in work_from_home.yaml; the model list as the pack's plus work_from_home",
    );
}

/// Lines `first..=last` (1-based) of a file, each with its newline.
fn upstream_lines(clone: &std::path::Path, path: &str, first: usize, last: usize) -> Vec<u8> {
    let text = upstream_blob(clone, path);
    let lines: Vec<&[u8]> = text.split(|&b| b == b'\n').collect();
    let mut out = Vec::new();
    for l in &lines[first - 1..last] {
        out.extend_from_slice(l);
        out.push(b'\n');
    }
    out
}

/// `base`, with a newline added if it lacks one, then `rows`.
fn appended(mut base: Vec<u8>, rows: &[u8]) -> Vec<u8> {
    if !base.ends_with(b"\n") {
        base.push(b'\n');
    }
    base.extend_from_slice(rows);
    base
}

/// (spec row, first coefficient row) of MWCOG's telecommute rows in each
/// stop frequency purpose's files.
fn mwcog_stop_rows(purpose: &str) -> (usize, usize) {
    match purpose {
        "eatout" => (54, 49),
        "escort" => (48, 44),
        "othdiscr" => (50, 46),
        "othmaint" => (51, 54),
        "shopping" => (51, 49),
        "social" => (54, 49),
        other => panic!("no stop frequency purpose {other}"),
    }
}

/// What each derived file of the telecommute-frequency option must be,
/// built from the pinned commit's objects as `pack.json` states.
fn telecommute_expected(clone: &std::path::Path, file: &str, combined: bool) -> Option<Vec<u8>> {
    const MWCOG: &str = "activitysim/examples/prototype_mwcog/configs";
    let mtc = |f: &str| upstream_blob(clone, &format!("{UPSTREAM_DIR}/{f}"));
    let mwcog = |f: &str, a: usize, b: usize| upstream_lines(clone, &format!("{MWCOG}/{f}"), a, b);
    let count = |rows: &[u8], what: &str| String::from_utf8_lossy(rows).matches(what).count();
    Some(match file {
        "annotate_households.csv" => {
            let row = mwcog(file, 26, 26);
            assert!(row.starts_with(b"num_children_6_to_12,"));
            appended(mtc(file), &row)
        }
        "cdap_indiv_and_hhsize1.csv" => {
            let base = mtc(file);
            assert!(base.ends_with(b",\n\n"), "MTC's file ends in a blank line");
            let mut rows = mwcog(file, 61, 63);
            assert_eq!(count(&rows, "Telecommutes"), 3);
            if combined {
                let wfh = mwcog(file, 65, 66);
                assert_eq!(count(&wfh, "works from home"), 2);
                rows.extend_from_slice(&wfh);
            }
            appended(base[..base.len() - 1].to_vec(), &rows)
        }
        "non_mandatory_tour_frequency.csv" => {
            let rows = mwcog(file, 218, 223);
            assert_eq!(count(&rows, "util_tc_"), 6);
            appended(mtc(file), &rows)
        }
        f if f.starts_with("non_mandatory_tour_frequency_coefficients_PTYPE_") => {
            let seg = f
                .strip_prefix("non_mandatory_tour_frequency_coefficients_")
                .unwrap();
            let rows = mwcog(
                &format!("non_mandatory_tour_frequency_coeffs_{seg}"),
                218,
                223,
            );
            assert_eq!(count(&rows, "coef_tc_"), 6);
            appended(mtc(f), &rows)
        }
        f if f.starts_with("stop_frequency_coefficients_") => {
            let purpose = f
                .strip_prefix("stop_frequency_coefficients_")
                .and_then(|s| s.strip_suffix(".csv"))
                .unwrap();
            let (_, at) = mwcog_stop_rows(purpose);
            let rows = mwcog(f, at, at + 44);
            assert_eq!(count(&rows, ",coef_telecommute"), 45);
            appended(mtc(f), &rows)
        }
        f if f.starts_with("stop_frequency_") => {
            let purpose = f
                .strip_prefix("stop_frequency_")
                .and_then(|s| s.strip_suffix(".csv"))
                .unwrap();
            let (at, _) = mwcog_stop_rows(purpose);
            // Each row with an empty Description field inserted after the
            // label: 18 fields become the header's 19.
            let mut rows = Vec::new();
            for line in String::from_utf8(mwcog(f, at, at + 2)).unwrap().lines() {
                assert!(line.starts_with("util_telecommute"), "{line}");
                assert_eq!(line.split(',').count(), 18);
                let (label, rest) = line.split_once(',').unwrap();
                rows.extend_from_slice(format!("{label},,{rest}\n").as_bytes());
            }
            appended(mtc(f), &rows)
        }
        _ => return None,
    })
}

fn config_listing(d: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.expect("read pack directory entry"))
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".csv") || n.ends_with(".yaml"))
        .collect();
    v.sort();
    v
}

fn listed(files: &[tm_abm::pack::PackOptionFile]) -> Vec<String> {
    let mut v: Vec<String> = files.iter().map(|f| f.file.clone()).collect();
    v.sort();
    v
}

/// The telecommute-frequency option: every config file is listed in the
/// manifest with its source; unchanged files are byte-identical to the
/// pinned commit; derived files are exactly their sources plus the stated
/// change; the model lists alone and with work from home are the pack's
/// plus the options' steps.
#[test]
fn telecommute_option_matches_its_sources() {
    let pack = Pack::open(pack_root()).unwrap();
    let option = pack
        .option("telecommute_frequency")
        .expect("pack.json lists the telecommute_frequency option");
    assert!(!option.default_on, "the option is off by default");
    assert_eq!(option.adds_steps, ["telecommute_frequency"]);
    assert_eq!(option.source.commit, COMMIT);
    assert_eq!(option.license.spdx, "BSD-3-Clause");
    assert_eq!(
        std::fs::read(pack.root().join(&option.license.file)).unwrap(),
        std::fs::read(pack.root().join(&pack.manifest.license.file)).unwrap(),
        "the option's license text is ActivitySim's"
    );
    assert_eq!(option.combined.len(), 1);
    assert_eq!(option.combined[0].with, ["work_from_home"]);
    let dir = pack.option_dir("telecommute_frequency").unwrap();
    let both = pack.root().join(&option.combined[0].path);
    assert_eq!(config_listing(&dir), listed(&option.files));
    assert_eq!(config_listing(&both), listed(&option.combined[0].files));

    // The model lists.
    let base = pack.config().unwrap().settings().models().unwrap().unwrap();
    let insert_after = |list: &mut Vec<String>, after: &str, step: &str| {
        let at = list.iter().position(|m| m == after).unwrap();
        list.insert(at + 1, step.to_string());
    };
    let mut alone = base.clone();
    insert_after(&mut alone, "free_parking", "telecommute_frequency");
    let dirs = pack.option_dirs(&["telecommute_frequency"]).unwrap();
    assert_eq!(dirs, std::slice::from_ref(&dir));
    let c = pack.config_with_overrides(&dirs).unwrap();
    assert_eq!(c.settings().models().unwrap().unwrap(), alone);
    let mut with_wfh = alone.clone();
    insert_after(&mut with_wfh, "workplace_location", "work_from_home");
    for names in [
        ["telecommute_frequency", "work_from_home"],
        ["work_from_home", "telecommute_frequency"],
    ] {
        let dirs = pack.option_dirs(&names).unwrap();
        assert_eq!(dirs[0], both, "the combined folder is searched first");
        let c = pack.config_with_overrides(&dirs).unwrap();
        assert_eq!(c.settings().models().unwrap().unwrap(), with_wfh);
    }
    let cdap = std::fs::read_to_string(both.join("cdap_indiv_and_hhsize1.csv")).unwrap();
    assert!(cdap.contains("telecommute_frequency==") && cdap.contains("(work_from_home)"));
    // Outside the combined folder, the two options change no file in
    // common, so their folders' order does not matter.
    let wfh = pack.option("work_from_home").unwrap();
    for f in &option.files {
        let shared = wfh.files.iter().any(|g| g.file == f.file);
        let merged = option.combined[0].files.iter().any(|g| g.file == f.file);
        assert!(!shared || merged, "{} is in both options", f.file);
    }

    let clone = reference_checkout();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let sets = [
        (&dir, &option.files, false),
        (&both, &option.combined[0].files, true),
    ];
    for (folder, files, combined) in sets {
        for f in files {
            let mine = std::fs::read(folder.join(&f.file)).unwrap();
            let (verdict, want) = match (f.upstream.as_deref(), f.change.as_str()) {
                (Some(path), "none") => (
                    if mine == upstream_blob(&clone, path) {
                        "identical"
                    } else {
                        "DIFFERENT"
                    },
                    "identical",
                ),
                (Some(_), _) if f.file == "settings.yaml" => ("as stated", "as stated"),
                (Some(path), _) if f.file == "telecommute_frequency.yaml" => {
                    // MWCOG's settings keep their values; the preprocessor
                    // is the one setting added.
                    let theirs = tm_abm::yaml::load(
                        &String::from_utf8(upstream_blob(&clone, path)).unwrap(),
                    )
                    .unwrap();
                    let ours =
                        tm_abm::yaml::load(&String::from_utf8(mine.clone()).unwrap()).unwrap();
                    let (theirs, ours) = (theirs.as_map().unwrap(), ours.as_map().unwrap());
                    let text = |v: &tm_abm::yaml::Value| format!("{v:?}");
                    let mut same = ours.len() == theirs.len() + 1;
                    for (k, v) in theirs.iter() {
                        let key = k.as_str().unwrap();
                        same &= ours.get(key).is_some_and(|o| text(o) == text(v));
                    }
                    same &= ours.get("preprocessor").is_some();
                    (if same { "as stated" } else { "DIFFERENT" }, "as stated")
                }
                (Some(_), change) => {
                    let built =
                        telecommute_expected(&clone, &f.file, combined).unwrap_or_else(|| {
                            panic!("{}: no check for the change '{change}'", f.file)
                        });
                    (
                        if mine == built {
                            "as stated"
                        } else {
                            "DIFFERENT"
                        },
                        "as stated",
                    )
                }
                (None, change) => {
                    assert!(change.starts_with("new file"), "{}: {change}", f.file);
                    ("new", "new")
                }
            };
            let name = if combined {
                format!("with_work_from_home/{}", f.file)
            } else {
                f.file.clone()
            };
            actual.push(format!("{name}\t{verdict}"));
            expected.push(format!("{name}\t{want}"));
        }
    }
    let cmp = compare_exact(&actual, &expected);
    for (a, e) in actual.iter().zip(&expected) {
        if a != e {
            eprintln!("  {a}");
        }
    }
    ledger::check(
        "ActivitySim 1.6.0 (git 8ca6741c)",
        "Model pack option files",
        &format!(
            "packs/mtc-tm1/options/telecommute_frequency, {} files and {} in with_work_from_home, against the pinned commit's objects",
            option.files.len(),
            option.combined[0].files.len()
        ),
        &cmp,
        "unchanged files byte for byte; derived files as MTC's plus MWCOG's rows, the stop rows with their Description field restored; MWCOG's settings kept in telecommute_frequency.yaml; the model lists as the pack's plus the options' steps",
    );
}

/// Two options that both change a file, with no combined folder, are
/// refused: the first folder's copy would hide the other's change.
#[test]
fn options_that_change_one_file_need_a_combined_folder() {
    let mut pack = Pack::open(pack_root()).unwrap();
    assert!(
        pack.option_dirs(&["work_from_home", "telecommute_frequency"])
            .is_ok()
    );
    for o in &mut pack.manifest.options {
        o.combined.clear();
    }
    let e = pack
        .option_dirs(&["work_from_home", "telecommute_frequency"])
        .unwrap_err()
        .to_string();
    assert!(e.contains("both change"), "{e}");
    assert!(
        pack.option_dirs(&["work_from_home", "work_from_home"])
            .is_err()
    );
    assert!(pack.option_dirs(&["no_such_option"]).is_err());
}

/// The labels of the rows the vehicles option takes from
/// `prototype_mtc_extended`'s mode choice spec in place of `prototype_mtc`'s.
fn vehicle_cost_labels(file: &str) -> Vec<String> {
    let modes = ["LOC", "LRF", "EXP", "HVY", "COM"];
    let mut out: Vec<String> = [
        "DRIVEALONEFREE",
        "DRIVEALONEPAY",
        "SHARED2FREE",
        "SHARED2PAY",
        "SHARED3FREE",
        "SHARED3PAY",
    ]
    .iter()
    .map(|m| format!("util_{m}_Operating_cost"))
    .collect();
    match file {
        "tour_mode_choice.csv" => {
            out.extend(
                modes
                    .iter()
                    .map(|m| format!("util_DRIVE_{m}_Fare_and_operating_cost")),
            );
        }
        "trip_mode_choice.csv" => {
            for m in modes {
                for dir in ["outbound", "inbound"] {
                    out.push(format!("util_DRIVE_{m}_{dir}_Fare_and_operating_cost"));
                }
            }
        }
        other => panic!("{other} has no vehicle cost rows"),
    }
    out
}

/// What each derived file of the vehicles option must be, built from the
/// pinned commit's objects as `pack.json` states.
fn vehicles_expected(clone: &std::path::Path, file: &str) -> Option<Vec<u8>> {
    const EXT: &str = "activitysim/examples/prototype_mtc_extended/configs";
    let split =
        |b: &[u8]| -> Vec<Vec<u8>> { b.split(|&c| c == b'\n').map(<[u8]>::to_vec).collect() };
    let join = |lines: Vec<Vec<u8>>| -> Vec<u8> { lines.join(&b'\n') };
    let label = |l: &[u8]| -> String {
        String::from_utf8_lossy(l)
            .split(',')
            .next()
            .unwrap_or("")
            .to_string()
    };
    let derived = [
        "tour_mode_choice.csv",
        "trip_mode_choice.csv",
        "tour_mode_choice_annotate_choosers_preprocessor.csv",
        "trip_mode_choice_annotate_trips_preprocessor.csv",
    ];
    if !derived.contains(&file) {
        return None;
    }
    let m = split(&upstream_blob(clone, &format!("{UPSTREAM_DIR}/{file}")));
    let e = split(&upstream_blob(clone, &format!("{EXT}/{file}")));
    Some(match file {
        "tour_mode_choice.csv" | "trip_mode_choice.csv" => {
            let labels = vehicle_cost_labels(file);
            let mut replaced = 0;
            let out: Vec<Vec<u8>> = m
                .iter()
                .map(|l| {
                    let lab = label(l);
                    if !labels.contains(&lab) {
                        return l.clone();
                    }
                    let with = e
                        .iter()
                        .find(|x| label(x) == lab)
                        .unwrap_or_else(|| panic!("{lab} is not in {EXT}/{file}"));
                    assert!(String::from_utf8_lossy(l).contains("costPerMile"), "{lab}");
                    let w = String::from_utf8_lossy(with);
                    assert!(
                        !w.contains("costPerMile") && w.contains("auto_op_cost"),
                        "{lab}"
                    );
                    replaced += 1;
                    with.clone()
                })
                .collect();
            assert_eq!(replaced, labels.len(), "{file}: rows replaced");
            join(out)
        }
        "tour_mode_choice_annotate_choosers_preprocessor.csv" => {
            // Lines 18 to 28 of the extended file after line 17.
            let rows = &e[17..28];
            assert!(rows.iter().all(|r| {
                let s = String::from_utf8_lossy(r);
                s.contains("veh") || s.contains("op_cost") || s.starts_with('#')
            }));
            let mut out = m[..17].to_vec();
            out.extend_from_slice(rows);
            out.extend_from_slice(&m[17..]);
            join(out)
        }
        _ => {
            // Lines 22 to 24 of the extended file after line 23.
            let rows = &e[21..24];
            assert!(rows.iter().all(|r| {
                let s = String::from_utf8_lossy(r);
                s.contains("selected_tour_vehicle") || s.contains("auto_op_cost")
            }));
            let mut out = m[..23].to_vec();
            out.extend_from_slice(rows);
            out.extend_from_slice(&m[23..]);
            join(out)
        }
    })
}

/// The vehicles option: every config file is listed in the manifest with
/// its source; unchanged files are byte-identical to the pinned commit;
/// derived files are exactly their sources plus the stated change; the
/// model lists alone and with work from home are the pack's plus the
/// options' steps; with telecommute frequency the pair is refused.
#[test]
fn vehicles_option_matches_its_sources() {
    let pack = Pack::open(pack_root()).unwrap();
    let option = pack
        .option("vehicles")
        .expect("pack.json lists the vehicles option");
    assert!(!option.default_on, "the option is off by default");
    assert_eq!(
        option.adds_steps,
        ["vehicle_type_choice", "vehicle_allocation"]
    );
    assert_eq!(option.source.commit, COMMIT);
    assert_eq!(option.license.spdx, "BSD-3-Clause");
    assert_eq!(
        std::fs::read(pack.root().join(&option.license.file)).unwrap(),
        std::fs::read(pack.root().join(&pack.manifest.license.file)).unwrap(),
        "the option's license text is ActivitySim's"
    );
    assert_eq!(option.combined.len(), 1);
    assert_eq!(option.combined[0].with, ["work_from_home"]);
    let dir = pack.option_dir("vehicles").unwrap();
    let both = pack.root().join(&option.combined[0].path);
    assert_eq!(config_listing(&dir), listed(&option.files));
    assert_eq!(config_listing(&both), listed(&option.combined[0].files));

    // The model lists.
    let base = pack.config().unwrap().settings().models().unwrap().unwrap();
    let insert_after = |list: &mut Vec<String>, after: &str, step: &str| {
        let at = list.iter().position(|m| m == after).unwrap();
        list.insert(at + 1, step.to_string());
    };
    let mut alone = base.clone();
    insert_after(&mut alone, "auto_ownership_simulate", "vehicle_type_choice");
    insert_after(
        &mut alone,
        "non_mandatory_tour_scheduling",
        "vehicle_allocation",
    );
    let dirs = pack.option_dirs(&["vehicles"]).unwrap();
    assert_eq!(dirs, std::slice::from_ref(&dir));
    let c = pack.config_with_overrides(&dirs).unwrap();
    assert_eq!(c.settings().models().unwrap().unwrap(), alone);
    let mut with_wfh = alone.clone();
    insert_after(&mut with_wfh, "workplace_location", "work_from_home");
    for names in [
        ["vehicles", "work_from_home"],
        ["work_from_home", "vehicles"],
    ] {
        let dirs = pack.option_dirs(&names).unwrap();
        assert_eq!(dirs[0], both, "the combined folder is searched first");
        let c = pack.config_with_overrides(&dirs).unwrap();
        assert_eq!(c.settings().models().unwrap().unwrap(), with_wfh);
    }
    // No combined folder with telecommute frequency: both change
    // settings.yaml, so the pair is refused rather than run with one list.
    let e = pack
        .option_dirs(&["vehicles", "telecommute_frequency"])
        .unwrap_err()
        .to_string();
    assert!(e.contains("both change settings.yaml"), "{e}");
    // Outside the combined folder, the vehicles and work-from-home options
    // change no file in common.
    let wfh = pack.option("work_from_home").unwrap();
    for f in &option.files {
        let shared = wfh.files.iter().any(|g| g.file == f.file);
        let merged = option.combined[0].files.iter().any(|g| g.file == f.file);
        assert!(!shared || merged, "{} is in both options", f.file);
    }

    let clone = reference_checkout();
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    let sets = [
        (&dir, &option.files, false),
        (&both, &option.combined[0].files, true),
    ];
    for (folder, files, combined) in sets {
        for f in files {
            let mine = std::fs::read(folder.join(&f.file)).unwrap();
            let (verdict, want) = match (f.upstream.as_deref(), f.change.as_str()) {
                (Some(path), "none") => (
                    if mine == upstream_blob(&clone, path) {
                        "identical"
                    } else {
                        "DIFFERENT"
                    },
                    "identical",
                ),
                (Some(_), _) if f.file == "settings.yaml" => ("as stated", "as stated"),
                (Some(_), change) => {
                    let built = vehicles_expected(&clone, &f.file).unwrap_or_else(|| {
                        panic!("{}: no check for the change '{change}'", f.file)
                    });
                    (
                        if mine == built {
                            "as stated"
                        } else {
                            "DIFFERENT"
                        },
                        "as stated",
                    )
                }
                (None, change) => {
                    assert!(change.starts_with("new file"), "{}: {change}", f.file);
                    ("new", "new")
                }
            };
            let name = if combined {
                format!("with_work_from_home/{}", f.file)
            } else {
                f.file.clone()
            };
            actual.push(format!("{name}\t{verdict}"));
            expected.push(format!("{name}\t{want}"));
        }
    }
    let cmp = compare_exact(&actual, &expected);
    for (a, e) in actual.iter().zip(&expected) {
        if a != e {
            eprintln!("  {a}");
        }
    }
    ledger::check(
        "ActivitySim 1.6.0 (git 8ca6741c)",
        "Model pack option files",
        &format!(
            "packs/mtc-tm1/options/vehicles, {} files and {} in with_work_from_home, against the pinned commit's objects",
            option.files.len(),
            option.combined[0].files.len()
        ),
        &cmp,
        "unchanged files byte for byte; the mode choice specs as MTC's with prototype_mtc_extended's operating cost rows; the preprocessors as MTC's with prototype_mtc_extended's vehicle rows; the model lists as the pack's plus the options' steps",
    );
}

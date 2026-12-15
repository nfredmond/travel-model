//! The command line's answers and exit codes for requests it can settle
//! without data: help, the stage list, and bad requests.

use std::process::Command;

fn travel_model(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_travel-model"))
        .args(args)
        .output()
        .expect("the program runs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn help_and_stages() {
    let (code, out, _) = travel_model(&["help"]);
    assert_eq!(code, 0);
    assert!(out.contains("travel-model run --county FIPS"));
    assert!(out.contains("all five assignment gap targets"));
    let (code, out, _) = travel_model(&["stages"]);
    assert_eq!(code, 0);
    let ids: Vec<&str> = out
        .lines()
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(ids.len(), 9);
    assert_eq!(ids[0], "fetch-data");
    assert_eq!(ids[8], "write-outputs");
}

#[test]
fn bad_requests_exit_with_code_2() {
    let (code, _, err) = travel_model(&[]);
    assert_eq!(code, 2);
    assert!(err.contains("USAGE"));
    let (code, _, err) = travel_model(&["fly"]);
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = travel_model(&["run", "--county", "50007"]);
    assert_eq!(code, 2);
    assert!(err.contains("--out"), "{err}");
    let dir = std::env::temp_dir().join(format!("tm-run-cli-{}", std::process::id()));
    let pack = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1");
    let (code, _, err) = travel_model(&[
        "run",
        "--county",
        "99999",
        "--out",
        dir.to_str().unwrap(),
        "--pack",
        pack.to_str().unwrap(),
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("99999 is not a county FIPS code"), "{err}");
    let (code, _, err) = travel_model(&[
        "run",
        "--county",
        "50007",
        "--out",
        dir.to_str().unwrap(),
        "--pack",
        pack.to_str().unwrap(),
        "--sample-shares",
        "0.5,1.5",
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("sample shares"), "{err}");
    for limit in ["inf", "NaN", "0"] {
        let (code, _, err) = travel_model(&[
            "run",
            "--county",
            "50007",
            "--out",
            dir.to_str().unwrap(),
            "--pack",
            pack.to_str().unwrap(),
            "--offline",
            "--cache",
            dir.to_str().unwrap(),
            "--converge-percent",
            limit,
        ]);
        assert_eq!(code, 2, "{limit}: {err}");
        assert!(err.contains("convergence percent"), "{limit}: {err}");
        assert!(
            !dir.exists(),
            "invalid limit must fail before any files are written"
        );
    }
    let (code, _, err) = travel_model(&["run", "--county", "50007", "--out", "x", "--seed", "abc"]);
    assert_eq!(code, 2);
    assert!(err.contains("--seed abc"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A scratch folder for one test, removed first so reruns start clean.
fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("tm-run-cli-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn pack() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/mtc-tm1")
        .to_str()
        .unwrap()
        .to_string()
}

/// Connecticut regions were refused at the start until the data readers
/// learned to join its two sets of county codes (`tm_data::county_change`).
/// A Connecticut planning region now starts like any other region: offline
/// with an empty cache it reaches the fetch stage and lists what the cache
/// lacks (exit code 3), alone or with a county of another state.
#[test]
fn connecticut_regions_start_like_any_other() {
    let dir = scratch("ct");
    for counties in [&["09150"][..], &["25013", "09110"][..]] {
        let out = dir.join(format!("run-{}", counties.len()));
        let mut args = vec!["run"];
        for c in counties {
            args.extend(["--county", c]);
        }
        let (out_text, cache) = (
            out.to_str().unwrap().to_string(),
            dir.join("cache").to_str().unwrap().to_string(),
        );
        let pack = pack();
        args.extend([
            "--out",
            &out_text,
            "--pack",
            &pack,
            "--offline",
            "--cache",
            &cache,
        ]);
        let (code, _, err) = travel_model(&args);
        assert_eq!(code, 3, "{err}");
        assert!(!err.contains("cannot be built yet"), "{err}");
        assert!(err.contains("missing: "), "{err}");
        assert!(err.contains("LODES wac listing for Connecticut"), "{err}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_option_is_never_taken_as_the_value_of_another() {
    // `--out --resume` once made a run folder named "--resume".
    let dir = scratch("out");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_travel-model"))
        .current_dir(&dir)
        .args([
            "run",
            "--county",
            "50007",
            "--out",
            "--resume",
            "--pack",
            &pack(),
            "--offline",
            "--cache",
            dir.join("cache").to_str().unwrap(),
        ])
        .output()
        .expect("the program runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("--out needs a value"), "{err}");
    assert!(!dir.join("--resume").exists(), "no folder named --resume");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn overwrite_deletes_only_a_run_of_this_program() {
    let dir = scratch("overwrite");
    let out = dir.join("my project");
    std::fs::create_dir_all(out.join("inputs")).unwrap();
    std::fs::write(out.join("inputs").join("keep.txt"), "a planner's own file").unwrap();
    let args = |extra: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = [
            "run",
            "--county",
            "50007",
            "--out",
            out.to_str().unwrap(),
            "--pack",
            &pack(),
            "--offline",
            "--cache",
            dir.join("cache").to_str().unwrap(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        v.extend(extra.iter().map(|s| s.to_string()));
        v
    };
    let run = |extra: &[&str]| {
        let a = args(extra);
        let refs: Vec<&str> = a.iter().map(String::as_str).collect();
        travel_model(&refs)
    };
    // Not a run folder: nothing is deleted, and the request is refused.
    let (code, _, err) = run(&["--overwrite"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("not a run of this program"), "{err}");
    assert_eq!(
        std::fs::read_to_string(out.join("inputs").join("keep.txt")).unwrap(),
        "a planner's own file"
    );
    // A run.json from another program does not make it one either.
    std::fs::write(out.join("run.json"), "{\"program\": \"something else\"}").unwrap();
    let (code, _, err) = run(&["--overwrite"]);
    assert_eq!(code, 2, "{err}");
    assert!(out.join("inputs").join("keep.txt").is_file());
    // A folder this program wrote is started over. Offline with an empty
    // cache, the run then stops at the fetch stage with exit code 3.
    std::fs::write(
        out.join("run.json"),
        "{\"program\": \"travel-model\", \"run_key\": \"x\"}",
    )
    .unwrap();
    let (code, _, err) = run(&["--overwrite"]);
    assert_eq!(code, 3, "{err}");
    assert!(
        !out.join("inputs").join("keep.txt").exists(),
        "an earlier run's inputs are deleted"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn private_schools_are_asked_for_after_the_agreement_is_shown() {
    use std::io::Write;
    let dir = scratch("private");
    let answer = |text: &str, flag: &str, accepted: bool| -> (i32, String) {
        let out = dir.join(format!("run-{}", text.trim()));
        let mut child = Command::new(env!("CARGO_BIN_EXE_travel-model"))
            .args([
                "run",
                "--county",
                "50007",
                "--out",
                out.to_str().unwrap(),
                "--pack",
                &pack(),
                "--offline",
                "--cache",
                dir.join("cache").to_str().unwrap(),
                flag,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("the program runs");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let o = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("run.json")).unwrap()).unwrap();
        assert_eq!(record["include_private_schools"], accepted);
        assert_eq!(
            err.contains(
                "Checked the cache for Private schools and enrollment (NCES Private School Survey)."
            ),
            accepted,
            "{err}"
        );
        // Check an actual requested input as well as the heading. A changed
        // heading alone must never mask use of the survey without agreement.
        assert_eq!(
            err.contains("missing: Private School Survey data page"),
            accepted,
            "{err}"
        );
        (o.status.code().unwrap_or(-1), err.into_owned())
    };
    // Offline with an empty cache, every run here stops at the fetch stage
    // (exit code 3) and lists what the cache lacks.
    let (code, err) = answer("yes\n", "--private-schools", true);
    assert_eq!(code, 3, "{err}");
    let shown = err
        .find("NCES Data Usage Agreement")
        .expect("the agreement is printed");
    let asked = err
        .find("Do you accept this agreement?")
        .expect("then the question");
    assert!(shown < asked, "the text comes before the question: {err}");
    assert!(
        err.contains("Accepted; private schools are included."),
        "{err}"
    );
    // Anything but yes leaves private schools out, and the survey is not
    // asked of the cache.
    let (code, err) = answer("no\n", "--private-schools", false);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("the run counts public schools only"), "{err}");
    // The flag for scripts prints the agreement and does not ask.
    let (code, err) = answer("", "--accept-nces-private-school-agreement", true);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("NCES Data Usage Agreement"), "{err}");
    assert!(!err.contains("Do you accept"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn check_needs_a_finished_run_folder() {
    let (code, out, _) = travel_model(&["help"]);
    assert_eq!(code, 0);
    assert!(out.contains("travel-model check --run FOLDER"), "{out}");
    let pack = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1");
    let pack = pack.to_str().unwrap();
    let (code, _, err) = travel_model(&["check", "--pack", pack]);
    assert_eq!(code, 2);
    assert!(err.contains("--run FOLDER"), "{err}");
    // A folder that is not a run of this program is refused, and nothing is
    // written into it.
    let dir = std::env::temp_dir().join(format!("tm-run-cli-check-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let (code, _, err) = travel_model(&["check", "--run", dir.to_str().unwrap(), "--pack", pack]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("not a finished run folder"), "{err}");
    // A run that began and did not finish has run.json and no summary.
    std::fs::write(dir.join("run.json"), "{\"program\": \"travel-model\"}\n").unwrap();
    let (code, _, err) = travel_model(&["check", "--run", dir.to_str().unwrap(), "--pack", pack]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("the run did not finish"), "{err}");
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, vec!["run.json"]);
    std::fs::remove_dir_all(&dir).ok();
}

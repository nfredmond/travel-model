use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use tm_parity::ledger::{self, Entry};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| tm_parity::fixtures::workspace_root().join("target"));
        let path = root.join("ledger-tests").join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn entry() -> Entry {
    Entry {
        run_id: Some("current".into()),
        source: "Reference 1".into(),
        piece: "kernel".into(),
        case: "case".into(),
        criterion: "exact".into(),
        compared: 3,
        failures: 0,
        max_abs_err: "0".into(),
        max_rel_err: "0".into(),
        passed: true,
        note: String::new(),
    }
}

fn report(dir: &Path, out: &Path, run_id: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_parity-report"));
    cmd.env_remove("TM_PARITY_RUN_ID")
        .args(["--ledger-dir"])
        .arg(dir)
        .arg("--out")
        .arg(out);
    if let Some(run_id) = run_id {
        cmd.args(["--run-id", run_id]);
    }
    cmd.output().unwrap()
}

#[test]
fn report_accepts_current_evidence_and_rejects_deliberate_defects() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("ledger");
    std::fs::create_dir(&dir).unwrap();
    let out = scratch.0.join("report.md");
    let row = dir.join("row.json");
    std::fs::write(&row, serde_json::to_vec(&entry()).unwrap()).unwrap();
    let good = report(&dir, &out, Some("current"));
    assert!(
        good.status.success(),
        "{}",
        String::from_utf8_lossy(&good.stderr)
    );
    assert!(
        std::fs::read_to_string(&out)
            .unwrap()
            .contains("1 comparisons recorded, 1 passed, 0 failed")
    );

    for defect in [
        "stale",
        "legacy",
        "empty-id",
        "zero",
        "failed",
        "inconsistent",
        "bad-error",
        "empty-piece",
        "malformed",
        "empty-file",
        "unreadable",
    ] {
        let mut e = entry();
        match defect {
            "stale" => e.run_id = Some("previous".into()),
            "legacy" => e.run_id = None,
            "empty-id" => e.run_id = Some(String::new()),
            "zero" => e.compared = 0,
            "failed" => e.passed = false,
            "inconsistent" => e.failures = 1,
            "bad-error" => e.max_abs_err = "NaN".into(),
            "empty-piece" => e.piece.clear(),
            _ => (),
        }
        std::fs::write(&row, serde_json::to_vec(&e).unwrap()).unwrap();
        match defect {
            "malformed" => std::fs::write(&row, "{oops").unwrap(),
            "empty-file" => std::fs::write(&row, "").unwrap(),
            "unreadable" => {
                std::fs::remove_file(&row).unwrap();
                std::fs::create_dir(&row).unwrap();
            }
            _ => (),
        }
        std::fs::write(&out, "unchanged").unwrap();
        let bad = report(&dir, &out, Some("current"));
        assert!(!bad.status.success(), "accepted {defect}");
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "unchanged",
            "overwrote report for {defect}"
        );
        if defect == "unreadable" {
            std::fs::remove_dir(&row).unwrap();
        } else {
            std::fs::remove_file(&row).unwrap();
        }
    }
    assert!(
        !report(&dir, &out, Some("current")).status.success(),
        "accepted empty ledger/no-op"
    );
    assert!(
        !report(&scratch.0.join("missing"), &out, Some("current"))
            .status
            .success()
    );
    assert!(
        !report(&out, &out, Some("current")).status.success(),
        "accepted non-directory ledger"
    );
    std::fs::write(&row, serde_json::to_vec(&entry()).unwrap()).unwrap();
    std::fs::write(dir.join("stale.JSON"), "{bad row}").unwrap();
    assert!(!report(&dir, &out, Some("current")).status.success());
    std::fs::remove_file(dir.join("stale.JSON")).unwrap();
    assert!(
        !report(&dir, &out, None).status.success(),
        "accepted unspecified run"
    );
    assert!(
        !report(&dir, &out, Some("")).status.success(),
        "accepted empty run"
    );
    std::fs::write(
        dir.join("duplicate.json"),
        serde_json::to_vec(&entry()).unwrap(),
    )
    .unwrap();
    assert!(
        !report(&dir, &out, Some("current")).status.success(),
        "accepted duplicate evidence"
    );
}

#[test]
fn recording_uses_the_isolated_directory_and_run_id() {
    let scratch = Scratch::new();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "record_probe", "--ignored"])
        .env("TM_PARITY_DIR", &scratch.0)
        .env("TM_PARITY_RUN_ID", "current")
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let entries = ledger::load_from(&scratch.0).unwrap();
    assert_eq!(entries.len(), 3);
    assert!(
        entries
            .iter()
            .all(|e| e.run_id.as_deref() == Some("current"))
    );
    assert_eq!(entries.iter().filter(|e| e.passed).count(), 1);
    assert!(ledger::verify(&entries, "current").is_err());
}

#[test]
#[ignore = "subprocess probe, invoked with an isolated ledger by the test above"]
fn record_probe() {
    assert_eq!(std::env::var("TM_PARITY_RUN_ID").unwrap(), "current");
    assert!(ledger::record(
        "Reference 1",
        "kernel",
        "good",
        &tm_parity::compare_exact(&[1], &[1]),
        ""
    ));
    assert!(!ledger::record(
        "Reference 1",
        "kernel",
        "defect",
        &tm_parity::compare_exact(&[2], &[1]),
        ""
    ));
    assert!(!ledger::record(
        "Reference 1",
        "kernel",
        "no-op",
        &tm_parity::compare_exact::<i32>(&[], &[]),
        ""
    ));
}

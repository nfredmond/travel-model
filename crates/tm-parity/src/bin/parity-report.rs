//! Verify a named ledger run and write its Markdown report.
//! Use `scripts/verify-parity.ps1` to run the full suite in a fresh ledger.

use std::io::Write;
use std::path::{Path, PathBuf};

use tm_parity::{fixtures::workspace_root, ledger};

// Timings depend on the host. Keep them in test diagnostics so that every
// field of a published comparison can be checked again on another machine.
fn has_step_timing(note: &str) -> bool {
    note.contains("; step ran in ") || note.contains("; six steps ran in ")
}

/// Keep an existing report usable if a write fails or the machine shuts down.
fn publish(out: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let stage = out.with_file_name(format!(".parity-{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&stage)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| std::fs::rename(&stage, out));
    if result.is_err() {
        let _ = std::fs::remove_file(stage);
    }
    result
}

fn run() -> Result<(), String> {
    let mut dir = ledger::ledger_dir();
    let mut out = workspace_root().join("docs/parity-ledger.md");
    let mut run_id = std::env::var("TM_PARITY_RUN_ID").ok();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ledger-dir" => dir = PathBuf::from(args.next().ok_or("--ledger-dir needs a path")?),
            "--out" => out = PathBuf::from(args.next().ok_or("--out needs a path")?),
            "--run-id" => run_id = Some(args.next().ok_or("--run-id needs a value")?),
            _ => {
                return Err(format!(
                    "unknown argument {arg}; use --ledger-dir, --out, --run-id"
                ));
            }
        }
    }
    let run_id = run_id.ok_or("set TM_PARITY_RUN_ID or --run-id; use scripts/verify-parity.ps1")?;
    let entries = ledger::load_from(&dir)?;
    ledger::verify(&entries, &run_id)?;
    if let Some(row) = entries.iter().find(|row| has_step_timing(&row.note)) {
        return Err(format!(
            "{} / {}: move elapsed time from the comparison note to test diagnostics",
            row.piece, row.case
        ));
    }
    // Do not replace a report with invalid or stale evidence.
    publish(&out, ledger::render_markdown(&entries).as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    println!(
        "{} comparisons verified for run {run_id}. Wrote {}",
        entries.len(),
        out.display()
    );
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("parity verification failed: {error}");
        std::process::exit(1);
    }
}

#[test]
fn report_rejects_step_timings_but_preserves_modeled_durations() {
    assert!(has_step_timing("2 tours; step ran in 3.88ms"));
    assert!(has_step_timing("20 checks; six steps ran in 1.42s"));
    assert!(!has_step_timing("2 tours with start, end, and duration"));
}

#[test]
fn a_failed_stage_preserves_both_the_old_report_and_the_other_writers_bytes() {
    let pid = std::process::id();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("tm-publish-{pid}-{nonce}"));
    std::fs::create_dir(&dir).unwrap();
    let report = dir.join("report.md");
    let other = dir.join(format!(".parity-{pid}.tmp"));
    publish(&report, b"verified earlier").unwrap();
    std::fs::write(&other, b"busy").unwrap();
    assert!(publish(&report, b"lost").is_err());
    assert_eq!(std::fs::read(&report).unwrap(), b"verified earlier");
    assert_eq!(std::fs::read(&other).unwrap(), b"busy");
    std::fs::remove_file(&other).unwrap();
    publish(&report, b"verified again").unwrap();
    assert_eq!(std::fs::read(&report).unwrap(), b"verified again");
    assert!(!other.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

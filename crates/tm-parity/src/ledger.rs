//! The parity ledger: one record per comparison against a source tool.
//!
//! Each parity test writes JSON under `TM_PARITY_DIR` (default `<root>/parity/`).
//! `scripts/verify-parity.ps1` verifies a fresh run before publishing its report.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Comparison;
use crate::fixtures::workspace_root;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// Identifies the test invocation. Older rows deserialize but cannot verify.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Source tool and version, for example "AequilibraE 1.7.2".
    pub source: String,
    /// The ported piece, for example "Shortest path trees".
    pub piece: String,
    /// The test case, for example "Sioux Falls, free-flow time".
    pub case: String,
    /// The criterion applied, in words.
    pub criterion: String,
    /// Number of values compared.
    pub compared: usize,
    /// Number of values outside the criterion.
    pub failures: usize,
    /// Largest absolute and relative differences found, as text (may be "0").
    pub max_abs_err: String,
    pub max_rel_err: String,
    pub passed: bool,
    /// Free text: which tolerance level applied, or why a value needed attention.
    pub note: String,
}

pub fn ledger_dir() -> PathBuf {
    std::env::var_os("TM_PARITY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join("parity"))
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// Record a comparison in the ledger and return whether it passed.
pub fn record(source: &str, piece: &str, case: &str, cmp: &Comparison, note: &str) -> bool {
    let entry = Entry {
        run_id: std::env::var("TM_PARITY_RUN_ID").ok(),
        source: source.to_string(),
        piece: piece.to_string(),
        case: case.to_string(),
        criterion: cmp.criterion.clone(),
        compared: cmp.count,
        failures: cmp.failures,
        max_abs_err: format!("{:.3e}", cmp.max_abs_err),
        max_rel_err: format!("{:.3e}", cmp.max_rel_err),
        passed: cmp.passed(),
        note: note.to_string(),
    };
    let dir = ledger_dir();
    std::fs::create_dir_all(&dir).expect("cannot create the parity ledger folder");
    write_entry(&dir, &entry).unwrap_or_else(|e| panic!("cannot record {piece} / {case}: {e}"));
    entry.passed
}

fn write_entry(dir: &Path, entry: &Entry) -> std::io::Result<()> {
    // Slugs alone conflate distinct cases such as -1 and +1. This digest
    // shortens the path. The original identity stays in the JSON and is
    // what verify() checks. A scoped run may never overwrite an earlier
    // result, even when a later invocation of the same test passes.
    let key = serde_json::to_vec(&(&entry.source, &entry.piece, &entry.case))?;
    let mut label = slug(&format!("{}-{}-{}", entry.source, entry.piece, entry.case));
    label.truncate(64);
    let name = format!("{label}__{}", tm_core::hash::md5_hex(&key));
    let path = dir.join(format!("{name}.json"));
    let bytes = serde_json::to_vec_pretty(entry)?;
    if entry.run_id.is_none() {
        // Developer runs without a run ID cannot produce a verified report.
        return std::fs::write(path, bytes);
    }
    let mut file = match std::fs::File::create_new(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Preserve all rows for diagnosis. Verification rejects a true
            // duplicate even when the two values happen to agree.
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let seq = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = dir.join(format!("{name}__{}-{seq}.json", std::process::id()));
                match std::fs::File::create_new(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    result => break result?,
                }
            }
        }
        Err(e) => return Err(e),
    };
    file.write_all(&bytes)
}

/// Record a comparison and panic if it failed. This is what parity tests call.
pub fn check(source: &str, piece: &str, case: &str, cmp: &Comparison, note: &str) {
    let passed = record(source, piece, case, cmp, note);
    assert!(
        passed,
        "PARITY FAILURE: {piece} / {case} against {source}\n  criterion: {}\n  compared: {}, outside criterion: {}\n  \
         max abs err {:e}, max rel err {:e}\n  first failure (index, actual, reference): {:?}",
        cmp.criterion, cmp.count, cmp.failures, cmp.max_abs_err, cmp.max_rel_err, cmp.first_failure
    );
}

/// Load every ledger entry, sorted by source, piece, and case.
pub fn load_all() -> Vec<Entry> {
    load_from(&ledger_dir()).unwrap_or_else(|e| panic!("{e}"))
}

/// Load a ledger without ignoring directory, read, or JSON errors.
pub fn load_from(dir: &Path) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    let listing =
        std::fs::read_dir(dir).map_err(|e| format!("cannot list ledger {}: {e}", dir.display()))?;
    for item in listing {
        let item = item.map_err(|e| format!("cannot list ledger {}: {e}", dir.display()))?;
        let p = item.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            let text = std::fs::read_to_string(&p)
                .map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            let entry: Entry = serde_json::from_str(&text)
                .map_err(|e| format!("bad ledger entry {}: {e}", p.display()))?;
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        return Err(format!("no comparisons in ledger {}", dir.display()));
    }
    entries.sort_by(|a, b| (&a.source, &a.piece, &a.case).cmp(&(&b.source, &b.piece, &b.case)));
    Ok(entries)
}

impl Entry {
    fn is_pass(&self) -> bool {
        self.passed && self.compared > 0 && self.failures == 0
    }
}

/// Verify evidence from one named test run. A report cannot establish that
/// the full test suite ran; `scripts/verify-parity.ps1` also checks Cargo's exit.
pub fn verify(entries: &[Entry], run_id: &str) -> Result<(), String> {
    if run_id.trim().is_empty() {
        return Err("a nonempty run ID is required; use scripts/verify-parity.ps1".into());
    }
    if entries.is_empty() {
        return Err("no comparisons recorded".into());
    }
    let mut seen = HashSet::new();
    for e in entries {
        let key = (&e.source, &e.piece, &e.case);
        let problem = if e.run_id.as_deref() != Some(run_id) {
            Some("stale or unscoped row")
        } else if [&e.source, &e.piece, &e.case, &e.criterion]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            Some("empty identity or criterion")
        } else if !seen.insert(key) {
            Some("duplicate comparison")
        } else if !e.is_pass() {
            Some("failed or zero-value comparison")
        } else if [&e.max_abs_err, &e.max_rel_err]
            .iter()
            .any(|s| s.parse::<f64>().map_or(true, |v| !v.is_finite() || v < 0.0))
        {
            Some("invalid error measurement")
        } else {
            None
        };
        if let Some(problem) = problem {
            return Err(format!(
                "{} / {} / {}: {problem}",
                e.source, e.piece, e.case
            ));
        }
    }
    Ok(())
}

// A case may include an expression or a header containing a pipe. Keep
// each comparison on one row with exactly nine cells.
fn cell(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
        .replace('&', "&amp;")
        .replace('|', "&#124;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Render the ledger as Markdown.
pub fn render_markdown(entries: &[Entry]) -> String {
    let mut out = String::new();
    out.push_str("# Parity ledger\n\n");
    if let Some(run_id) = entries.first().and_then(|e| e.run_id.as_deref()) {
        out.push_str(&format!("Run ID: `{run_id}`.\n\n"));
    }
    out.push_str(
        "Each row is one comparison of the Rust engine against its source tool on the same inputs. \
         This file is generated: use `scripts/verify-parity.ps1` to run the tests and verify a fresh ledger. \
         A piece that does not appear here has not been proven.\n\n",
    );
    let passed = entries.iter().filter(|e| e.is_pass()).count();
    out.push_str(&format!(
        "{} comparisons recorded, {} passed, {} failed.\n\n",
        entries.len(),
        passed,
        entries.len() - passed
    ));
    let mut current = "";
    for e in entries {
        if e.source != current {
            current = &e.source;
            out.push_str(&format!("## {current}\n\n"));
            out.push_str("| Piece | Case | Criterion | Values | Outside | Max abs diff | Max rel diff | Result | Note |\n");
            out.push_str("|---|---|---|---:|---:|---:|---:|---|---|\n");
        }
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            cell(&e.piece),
            cell(&e.case),
            cell(&e.criterion),
            e.compared,
            e.failures,
            e.max_abs_err,
            e.max_rel_err,
            if e.is_pass() { "pass" } else { "FAIL" },
            cell(&e.note)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_cases_survive_slug_collisions_and_a_later_pass_cannot_erase_a_failure() {
        let dir = std::env::temp_dir().join(format!(
            "tm-ledger-case-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let mut e = Entry {
            run_id: Some("unit".into()),
            source: "Reference".into(),
            piece: "same | prefix".repeat(40),
            case: "level -1".into(),
            criterion: "x < 1 & y > 2".into(),
            compared: 1,
            failures: 0,
            max_abs_err: "0".into(),
            max_rel_err: "0".into(),
            passed: true,
            note: "line\nnext".into(),
        };
        assert_eq!(slug("level -1"), slug("level +1"));
        write_entry(&dir, &e).unwrap();
        e.case = "level +1".into();
        write_entry(&dir, &e).unwrap();
        let rows = load_from(&dir).unwrap();
        assert_eq!(rows.len(), 2);
        verify(&rows, "unit").unwrap();
        let report = render_markdown(&rows);
        assert_eq!(
            report.lines().filter(|l| l.starts_with("| same")).count(),
            2
        );
        assert!(
            report
                .lines()
                .filter(|l| l.starts_with("| same"))
                .all(|l| l.matches('|').count() == 10)
        );
        assert!(report.contains("line next"));
        e.case = "repeated".into();
        e.failures = 1;
        e.passed = false;
        write_entry(&dir, &e).unwrap();
        e.failures = 0;
        e.passed = true;
        write_entry(&dir, &e).unwrap();
        let rows = load_from(&dir).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().filter(|r| !r.passed).count(), 1);
        assert!(verify(&rows, "unit").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn slug_is_filename_safe() {
        assert_eq!(slug("AequilibraE 1.7.2"), "aequilibrae-1-7-2");
        assert_eq!(slug("  Skims / by time  "), "skims-by-time");
    }

    #[test]
    fn markdown_marks_failures() {
        let entry = |passed: bool| Entry {
            run_id: Some("test".into()),
            source: "Tool 1.0".into(),
            piece: "Piece".into(),
            case: if passed { "a".into() } else { "b".into() },
            criterion: "exact".into(),
            compared: 3,
            failures: usize::from(!passed),
            max_abs_err: "0".into(),
            max_rel_err: "0".into(),
            passed,
            note: String::new(),
        };
        let text = render_markdown(&[entry(true), entry(false)]);
        assert!(text.contains("2 comparisons recorded, 1 passed, 1 failed."));
        assert!(text.contains("| FAIL |"));
        assert!(text.contains("| pass |"));
    }
}

//! File-level checks independent of the production CSV parser. Retain
//! quotes so a blank, an empty string and a numeric code cannot alias.
use std::path::Path;
use tm_parity::{compare_exact, compare_f64, ledger, tolerances};

pub const SOURCE: &str = "ActivitySim 1.6.0";

pub fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .replace("\r\n", "\n")
}

fn fields(s: &str) -> Vec<Vec<&str>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        if b == b'"' {
            quoted = !quoted;
        }
        if !quoted && (b == b',' || b == b'\n') {
            row.push(&s[start..i]);
            start = i + 1;
            if b == b'\n' {
                rows.push(std::mem::take(&mut row));
            }
        }
    }
    assert!(
        !quoted && start == s.len() && row.is_empty(),
        "incomplete CSV record"
    );
    assert!(!rows.is_empty());
    let width = rows[0].len();
    assert!(rows.iter().all(|r| r.len() == width), "ragged file");
    rows
}

fn timestamp(s: &str) -> bool {
    let Some((date, sub)) = s.split_once('.') else {
        return false;
    };
    let digits = date
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect::<String>();
    digits == "0000-00-00 00:00:00"
        && [6, 9].contains(&sub.len())
        && sub.chars().all(|c| c.is_ascii_digit())
}

pub fn csv(case: &str, name: &str, output: &Path, reference: &Path) {
    let left = read(&output.join(name));
    let right = read(&reference.join(name));
    let actual = fields(&left);
    let expected = fields(&right);
    let label = format!("{case} {name}");
    ledger::check(
        SOURCE,
        "Exported CSV dimensions",
        &label,
        &compare_exact(
            &[actual.len(), actual[0].len()],
            &[expected.len(), expected[0].len()],
        ),
        "Record count including header, field count",
    );
    let mut exact_a = Vec::new();
    let mut exact_b = Vec::new();
    let mut floats_a = Vec::new();
    let mut floats_b = Vec::new();
    for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
        for (j, (&x, &y)) in a.iter().zip(b).enumerate() {
            if i > 0 && expected[0][j] == "\"timestamp\"" && expected[0][0] == "\"checkpoint_name\""
            {
                assert!(
                    timestamp(x) && timestamp(y),
                    "invalid checkpoint time {x:?} {y:?}"
                );
                continue;
            }
            // Treat only visibly floating reference numbers as approximate.
            // This keeps IDs above 2^53 and all integer fields exact.
            if y.contains(['.', 'e', 'E'])
                && let Ok(val) = y.parse::<f64>()
            {
                floats_b.push(val);
                floats_a.push(
                    x.parse::<f64>()
                        .unwrap_or_else(|_| panic!("{label} row {i} column {j}: {x:?}")),
                );
            } else {
                exact_a.push(x);
                exact_b.push(y);
            }
        }
    }
    ledger::check(
        SOURCE,
        "Exported CSV fields",
        &label,
        &compare_exact(&exact_a, &exact_b),
        "Headers, sorted record order, integers, quoted strings, nulls, booleans. Checkpoint clock format tested separately",
    );
    if !floats_a.is_empty() {
        ledger::check(
            SOURCE,
            "Exported CSV numbers",
            &label,
            &compare_f64(&floats_a, &floats_b, tolerances::ACTIVITYSIM_FLOAT),
            "Every decimal or exponent field in Arrow CSV order",
        );
    }
}

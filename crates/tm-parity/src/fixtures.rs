//! Locating and reading reference fixtures.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Repository root, two levels above this crate.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("tm-parity lives at <root>/crates/tm-parity")
        .to_path_buf()
}

/// Fixture root: `TM_FIXTURES` if set, otherwise `<root>/fixtures`.
pub fn root() -> PathBuf {
    match std::env::var_os("TM_FIXTURES") {
        Some(p) => PathBuf::from(p),
        None => workspace_root().join("fixtures"),
    }
}

/// Path to a fixture file or folder. Panics with rebuild instructions when it
/// is missing: a parity test must fail, not skip, when it has nothing to
/// compare against.
pub fn path(relative: &str) -> PathBuf {
    let p = root().join(relative);
    assert!(
        p.exists(),
        "missing fixture {}\nBuild the reference fixtures first:\n  \
         python reference/setup.py\n  \
         reference/.venvs/aequilibrae/Scripts/python reference/aequilibrae/build_fixtures.py --out fixtures/sioux_falls\n  \
         reference/upstream/activitysim/.venv/Scripts/python reference/activitysim/build_fixtures.py --out fixtures/prototype_mtc",
        p.display()
    );
    p
}

/// A CSV file held as text columns, with typed accessors.
#[derive(Debug, Clone)]
pub struct Table {
    pub headers: Vec<String>,
    columns: Vec<Vec<String>>,
    index: HashMap<String, usize>,
    source: String,
}

impl Table {
    /// Read a fixture CSV given a path relative to the fixture root.
    pub fn read(relative: &str) -> Table {
        Self::read_path(&path(relative))
    }

    pub fn read_path(file: &Path) -> Table {
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(true)
            .from_path(file)
            .unwrap_or_else(|e| panic!("cannot open {}: {e}", file.display()));
        let headers: Vec<String> = reader
            .headers()
            .unwrap_or_else(|e| panic!("cannot read header of {}: {e}", file.display()))
            .iter()
            .map(str::to_string)
            .collect();
        let mut columns = vec![Vec::new(); headers.len()];
        for record in reader.records() {
            let record = record.unwrap_or_else(|e| panic!("bad row in {}: {e}", file.display()));
            for (col, value) in columns.iter_mut().zip(record.iter()) {
                col.push(value.to_string());
            }
        }
        let index = headers
            .iter()
            .enumerate()
            .map(|(i, h)| (h.clone(), i))
            .collect();
        Table {
            headers,
            columns,
            index,
            source: file.display().to_string(),
        }
    }

    pub fn len(&self) -> usize {
        self.columns.first().map_or(0, Vec::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn has(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    /// Raw text of a column.
    pub fn text(&self, name: &str) -> &[String] {
        let i = *self.index.get(name).unwrap_or_else(|| {
            panic!(
                "no column '{name}' in {} (have {:?})",
                self.source, self.headers
            )
        });
        &self.columns[i]
    }

    /// Column as f64. Empty cells read as NaN, the way pandas writes missing values.
    pub fn f64(&self, name: &str) -> Vec<f64> {
        self.text(name)
            .iter()
            .enumerate()
            .map(|(row, s)| {
                if s.is_empty() {
                    f64::NAN
                } else {
                    s.parse::<f64>().unwrap_or_else(|_| {
                        panic!(
                            "column '{name}' row {row} of {} is not a number: '{s}'",
                            self.source
                        )
                    })
                }
            })
            .collect()
    }

    /// Column as i64. Accepts integer text and integral floats such as "6.0".
    pub fn i64(&self, name: &str) -> Vec<i64> {
        self.text(name)
            .iter()
            .enumerate()
            .map(|(row, s)| {
                if let Ok(v) = s.parse::<i64>() {
                    return v;
                }
                match s.parse::<f64>() {
                    Ok(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => f as i64,
                    _ => panic!(
                        "column '{name}' row {row} of {} is not an integer: '{s}'",
                        self.source
                    ),
                }
            })
            .collect()
    }
}

impl Table {
    /// Column of 64-bit floats written as IEEE 754 bit patterns in hex (for
    /// example `3ff0000000000000` for 1.0). Reading the bits avoids any
    /// question of whether decimal text round-trips. Empty cells read as NaN.
    pub fn f64_bits(&self, name: &str) -> Vec<f64> {
        self.text(name)
            .iter()
            .enumerate()
            .map(|(row, s)| {
                if s.is_empty() {
                    return f64::NAN;
                }
                let raw = s.trim_start_matches("0x");
                u64::from_str_radix(raw, 16)
                    .map(f64::from_bits)
                    .unwrap_or_else(|_| {
                        panic!(
                            "column '{name}' row {row} of {} is not a hex bit pattern: '{s}'",
                            self.source
                        )
                    })
            })
            .collect()
    }

    /// Column as u64 (for example raw generator words or seeds).
    pub fn u64(&self, name: &str) -> Vec<u64> {
        self.text(name)
            .iter()
            .enumerate()
            .map(|(row, s)| {
                s.parse::<u64>().unwrap_or_else(|_| {
                    panic!(
                        "column '{name}' row {row} of {} is not an unsigned integer: '{s}'",
                        self.source
                    )
                })
            })
            .collect()
    }
}

/// Read a JSON fixture (for example a manifest) relative to the fixture root.
pub fn read_json(relative: &str) -> serde_json::Value {
    let p = path(relative);
    let text =
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("bad JSON in {}: {e}", p.display()))
}

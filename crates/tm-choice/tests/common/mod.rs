//! Reading the instrumented ActivitySim trace (`fixtures/prototype_mtc/trace`),
//! written by `reference/activitysim/build_trace_fixtures.py` with the hooks
//! in `reference/activitysim/trace_hooks.py`.
//!
//! Layout, per step folder `NN_step_name`: `index.json` lists the hooked calls
//! in call-start order (`id`, `kind`, `parent`, call metadata, and `files`);
//! `tables` in the index holds each Parquet file's metadata (data columns and
//! their dtypes, original column names when they were not strings, and index
//! names). `rng_values.parquet` holds every uniform and normal draw in long
//! format.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use serde_json::Value;
use tm_core::table::Column;
use tm_parity::parquet::{self, Frame};

pub const SOURCE: &str = "ActivitySim 1.6.0";
pub const TRACE: &str = "prototype_mtc/trace";
pub const CASE: &str = "prototype_mtc trace, 100 households, seed 0, all 29 steps";

pub struct Step {
    /// Folder name, for example `04_school_location`.
    pub dir: String,
    pub index: Value,
    by_id: HashMap<i64, usize>,
    children: HashMap<i64, Vec<usize>>,
    rng: OnceLock<RngValues>,
}

/// `rng_values.parquet`, grouped by call.
pub struct RngValues {
    pub row_id: Vec<i64>,
    pub row_seed: Vec<i64>,
    pub offset_before: Vec<i64>,
    pub row_pos: Vec<i64>,
    pub k: Vec<i64>,
    pub value: Vec<f64>,
    /// Row positions of each call's values, in file order.
    pub by_call: BTreeMap<i64, Vec<usize>>,
}

impl Step {
    pub fn name(&self) -> &str {
        self.index["step"].as_str().expect("step name")
    }

    pub fn number(&self) -> i64 {
        self.index["step_number"].as_i64().expect("step number")
    }

    pub fn calls(&self) -> &[Value] {
        self.index["calls"].as_array().expect("calls array")
    }

    pub fn calls_of(&self, kind: &str) -> Vec<&Value> {
        self.calls().iter().filter(|c| c["kind"] == kind).collect()
    }

    pub fn call(&self, id: i64) -> &Value {
        &self.calls()[self.by_id[&id]]
    }

    /// Direct children of a call, of one kind, in call order.
    pub fn children(&self, id: i64, kind: &str) -> Vec<&Value> {
        self.children
            .get(&id)
            .map(|v| {
                v.iter()
                    .map(|&i| &self.calls()[i])
                    .filter(|c| c["kind"] == kind)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Calls that share a parent with `call`, of one kind.
    pub fn siblings(&self, call: &Value, kind: &str) -> Vec<&Value> {
        let parent = call["parent"].as_i64().expect("call has a parent");
        self.children(parent, kind)
    }

    pub fn path(&self, rel: &str) -> String {
        format!("{TRACE}/{}/{rel}", self.dir)
    }

    /// A Parquet file of this step with its index metadata.
    pub fn frame(&self, rel: &str) -> TraceFrame {
        let meta = &self.index["tables"][rel];
        assert!(
            meta.is_object(),
            "no metadata for {rel} in {}/index.json",
            self.dir
        );
        let frame = parquet::read(&self.path(rel));
        // serde_json's map sorts keys, so `dtypes` gives the set of data
        // columns but not their order; the order is the file's.
        let dtypes = meta["dtypes"].as_object().expect("dtypes");
        let data_cols: Vec<String> = frame
            .names
            .iter()
            .filter(|n| dtypes.contains_key(n.as_str()))
            .cloned()
            .collect();
        assert_eq!(data_cols.len(), dtypes.len(), "{rel}: data columns");
        let names: Vec<String> = match meta.get("original_columns") {
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect(),
            _ => data_cols.clone(),
        };
        let index_cols: Vec<String> = frame
            .names
            .iter()
            .filter(|n| !data_cols.contains(n))
            .cloned()
            .collect();
        TraceFrame {
            frame,
            data_cols,
            names,
            index_cols,
            rel: rel.to_string(),
        }
    }

    /// A call's own Parquet file by part name.
    pub fn call_frame(&self, call: &Value, part: &str) -> TraceFrame {
        let rel = call["files"][part]
            .as_str()
            .unwrap_or_else(|| panic!("call {} has no file '{part}'", call["id"]));
        self.frame(rel)
    }

    pub fn rng(&self) -> &RngValues {
        self.rng.get_or_init(|| {
            let rel = "rng_values.parquet";
            if self.index["files"]["rng_values"].is_null() {
                return RngValues {
                    row_id: vec![],
                    row_seed: vec![],
                    offset_before: vec![],
                    row_pos: vec![],
                    k: vec![],
                    value: vec![],
                    by_call: BTreeMap::new(),
                };
            }
            let f = parquet::read(&self.path(rel));
            let call_id = f.i64("call_id");
            let mut by_call: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
            for (i, &c) in call_id.iter().enumerate() {
                by_call.entry(c).or_default().push(i);
            }
            RngValues {
                row_id: f.i64("row_id"),
                row_seed: f.i64("row_seed"),
                offset_before: f.i64("offset_before"),
                row_pos: f.i64("row_pos"),
                k: f.i64("k"),
                value: f.f64("value"),
                by_call,
            }
        })
    }

    /// The values of one rng call, row-major (row position, then k).
    pub fn rng_call_values(&self, rng_call: &Value) -> (Vec<i64>, Vec<f64>) {
        let id = rng_call["id"].as_i64().unwrap();
        let r = self.rng();
        let rows = &r.by_call[&id];
        let mut ids = Vec::new();
        let mut values = Vec::with_capacity(rows.len());
        let mut expect = (0i64, 0i64);
        for &i in rows {
            assert!((r.row_pos[i], r.k[i]) >= expect, "rng values out of order");
            expect = (r.row_pos[i], r.k[i]);
            if r.k[i] == 0 {
                ids.push(r.row_id[i]);
            }
            values.push(r.value[i]);
        }
        (ids, values)
    }
}

pub struct TraceFrame {
    pub frame: Frame,
    /// Parquet names of the data columns, in order.
    pub data_cols: Vec<String>,
    /// Original column names (as text) of the data columns.
    pub names: Vec<String>,
    /// Parquet names of index columns (empty for a RangeIndex).
    pub index_cols: Vec<String>,
    pub rel: String,
}

impl TraceFrame {
    pub fn rows(&self) -> usize {
        match self.data_cols.first() {
            Some(c) => self.frame.column(c).len(),
            None => self.frame.len(),
        }
    }

    /// The data columns as a row-major float64 matrix.
    pub fn matrix(&self) -> (Vec<f64>, usize, usize) {
        let rows = self.rows();
        let cols = self.data_cols.len();
        let columns: Vec<Vec<f64>> = self.data_cols.iter().map(|c| self.frame.f64(c)).collect();
        let mut out = Vec::with_capacity(rows * cols);
        for r in 0..rows {
            for col in &columns {
                out.push(col[r]);
            }
        }
        (out, rows, cols)
    }

    /// The (single) index as int64; a RangeIndex reads as 0..n.
    pub fn index(&self) -> Vec<i64> {
        match self.index_cols.as_slice() {
            [] => (0..self.rows() as i64).collect(),
            [one] => self.frame.i64(one),
            many => panic!("{}: multi-level index {many:?}", self.rel),
        }
    }

    fn parquet_name(&self, name: &str) -> &str {
        let i = self
            .names
            .iter()
            .position(|n| n == name)
            .unwrap_or_else(|| panic!("{}: no column {name} (have {:?})", self.rel, self.names));
        &self.data_cols[i]
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    pub fn f64(&self, name: &str) -> Vec<f64> {
        self.frame.f64(self.parquet_name(name))
    }

    pub fn i64(&self, name: &str) -> Vec<i64> {
        self.frame.i64(self.parquet_name(name))
    }

    pub fn f32(&self, name: &str) -> Vec<f32> {
        match self.frame.column(self.parquet_name(name)) {
            Column::F32(v) => v.clone(),
            other => panic!(
                "{}: column {name} is {:?}, not float32",
                self.rel,
                other.dtype()
            ),
        }
    }

    pub fn dtype(&self, name: &str) -> tm_core::table::DType {
        self.frame.column(self.parquet_name(name)).dtype()
    }
}

static STEPS: OnceLock<Vec<Step>> = OnceLock::new();

/// Every step folder (`00_outside_steps` and the 29 model steps), in order.
pub fn steps() -> &'static [Step] {
    STEPS.get_or_init(|| {
        let root = tm_parity::fixtures::path(TRACE);
        let mut dirs: Vec<String> = std::fs::read_dir(&root)
            .unwrap_or_else(|e| panic!("cannot list {}: {e}", root.display()))
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.len() > 3 && n.as_bytes()[..2].iter().all(u8::is_ascii_digit))
            .collect();
        dirs.sort();
        assert_eq!(
            dirs.len(),
            30,
            "expected 00_outside_steps and 29 step folders, found {dirs:?}"
        );
        dirs.into_iter()
            .map(|dir| {
                let index = tm_parity::fixtures::read_json(&format!("{TRACE}/{dir}/index.json"));
                let calls = index["calls"].as_array().expect("calls");
                let mut by_id = HashMap::new();
                let mut children: HashMap<i64, Vec<usize>> = HashMap::new();
                for (i, c) in calls.iter().enumerate() {
                    let id = c["id"].as_i64().expect("call id");
                    by_id.insert(id, i);
                    if let Some(p) = c["parent"].as_i64() {
                        children.entry(p).or_default().push(i);
                    }
                }
                Step {
                    dir,
                    index,
                    by_id,
                    children,
                    rng: OnceLock::new(),
                }
            })
            .collect()
    })
}

/// Total calls of a kind over all steps, from the step indexes.
pub fn count_calls(kind: &str) -> usize {
    steps().iter().map(|s| s.calls_of(kind).len()).sum()
}

/// The trace's own call count for a kind (top-level `index.json`).
pub fn index_count(kind: &str) -> usize {
    let top = tm_parity::fixtures::read_json(&format!("{TRACE}/index.json"));
    top["calls_by_kind"][kind].as_u64().unwrap_or(0) as usize
}

/// A boolean argument as the hook recorded it: `null` when the caller did
/// not pass it, which means the upstream default.
pub fn arg(call: &Value, name: &str, default: bool) -> bool {
    match &call["args"][name] {
        Value::Null => default,
        Value::Bool(b) => *b,
        other => panic!("argument {name} is {other}"),
    }
}

pub fn bit_identical(a: &[f64], b: &[f64]) -> usize {
    a.iter()
        .zip(b)
        .filter(|(x, y)| x.to_bits() == y.to_bits())
        .count()
}

pub fn bit_identical_f32(a: &[f32], b: &[f32]) -> usize {
    a.iter()
        .zip(b)
        .filter(|(x, y)| x.to_bits() == y.to_bits())
        .count()
}

/// Steps (by number) where a kind occurs, for ledger notes.
pub fn steps_with(kind: &str) -> usize {
    steps()
        .iter()
        .filter(|s| !s.calls_of(kind).is_empty())
        .count()
}

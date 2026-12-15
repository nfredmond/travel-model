//! Test support: reading the ActivitySim trace fixtures, a host that
//! supplies what each recorded call saw, a skim source built from the
//! fixture skims, and value comparison.
//!
//! Layout of the trace (written by `reference/activitysim/trace_hooks.py`):
//! one folder per step, `index.json` listing every hooked call with its
//! rows, locals, and files; content-addressed input tables under `tables/`;
//! per-call results under `calls/`; random draws and skim lookups in long
//! Parquet files.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::Value as Json;
use tm_core::rng::Random;
use tm_core::table::{Column, DType};
use tm_expr::error::{EvalError, Result};
use tm_expr::value::{Builtin, Dict, Frame, Index, Series, SkimWrapper, Value};
use tm_expr::{Host, SkimKey, SkimSource};
use tm_parity::parquet;

pub mod harness;
pub mod tt;

pub const TRACE: &str = "prototype_mtc/trace";

// ---------------------------------------------------------------------------
// steps and tables
// ---------------------------------------------------------------------------

/// Step folders `NN_name` in order (1 to 29).
pub fn step_folders() -> Vec<(usize, String, PathBuf)> {
    let root = tm_parity::fixtures::path(TRACE);
    let mut out = Vec::new();
    for e in std::fs::read_dir(&root).expect("trace folder") {
        let p = e.expect("entry").path();
        let name = p.file_name().expect("name").to_string_lossy().to_string();
        if let Some((num, step)) = name.split_once('_')
            && let Ok(n) = num.parse::<usize>()
            && n >= 1
            && p.join("index.json").exists()
        {
            out.push((n, step.to_string(), p));
        }
    }
    out.sort_by_key(|x| x.0);
    out
}

pub struct Step {
    pub number: usize,
    pub name: String,
    pub dir: PathBuf,
    pub index: Json,
    frames: RefCell<HashMap<String, Rc<Frame>>>,
    skim_values: RefCell<Option<HashMap<i64, Vec<f32>>>>,
    rng_values: RefCell<Option<HashMap<i64, Vec<RngRow>>>>,
}

#[derive(Clone, Debug)]
pub struct RngRow {
    pub row_id: i64,
    pub offset_before: i64,
    pub k: i64,
    pub value: f64,
}

impl Step {
    pub fn load(number: usize, name: &str, dir: &Path) -> Step {
        let text = std::fs::read_to_string(dir.join("index.json")).expect("index.json");
        let index: Json = serde_json::from_str(&text).expect("index.json parses");
        Step {
            number,
            name: name.to_string(),
            dir: dir.to_path_buf(),
            index,
            frames: RefCell::new(HashMap::new()),
            skim_values: RefCell::new(None),
            rng_values: RefCell::new(None),
        }
    }

    pub fn calls(&self) -> &Vec<Json> {
        self.index["calls"].as_array().expect("calls")
    }

    pub fn label(&self) -> String {
        format!("step {:02} {}", self.number, self.name)
    }

    /// A table written by the hooks, with its pandas index restored.
    pub fn frame(&self, rel: &str) -> Rc<Frame> {
        if let Some(f) = self.frames.borrow().get(rel) {
            return f.clone();
        }
        let meta = &self.index["tables"][rel];
        assert!(
            meta.is_object(),
            "no metadata for table {rel} in {}",
            self.dir.display()
        );
        let raw = parquet::read_path(&self.dir.join(rel));
        let f = Rc::new(frame_from_parquet(&raw, meta, rel));
        self.frames.borrow_mut().insert(rel.to_string(), f.clone());
        f
    }

    /// Skim lookup results by call id.
    pub fn skim_values(&self, call_id: i64) -> Vec<f32> {
        if self.skim_values.borrow().is_none() {
            let mut map: HashMap<i64, Vec<f32>> = HashMap::new();
            if let Some(files) = self.index["files"]["skim_values_float32"].as_array() {
                for f in files {
                    let fr = parquet::read_path(&self.dir.join(f.as_str().expect("file")));
                    let ids = fr.i64("call_id");
                    let Column::F32(v) = fr.column("value").clone() else {
                        panic!("skim values are not float32");
                    };
                    for (id, x) in ids.into_iter().zip(v) {
                        map.entry(id).or_default().push(x);
                    }
                }
            }
            *self.skim_values.borrow_mut() = Some(map);
        }
        self.skim_values
            .borrow()
            .as_ref()
            .expect("loaded")
            .get(&call_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Recorded uniform and normal draws by call id.
    pub fn rng_values(&self, call_id: i64) -> Vec<RngRow> {
        if self.rng_values.borrow().is_none() {
            let mut map: HashMap<i64, Vec<RngRow>> = HashMap::new();
            if self.dir.join("rng_values.parquet").exists() {
                let fr = parquet::read_path(&self.dir.join("rng_values.parquet"));
                let (ids, rid, off, k, val) = (
                    fr.i64("call_id"),
                    fr.i64("row_id"),
                    fr.i64("offset_before"),
                    fr.i64("k"),
                    fr.f64("value"),
                );
                for i in 0..ids.len() {
                    map.entry(ids[i]).or_default().push(RngRow {
                        row_id: rid[i],
                        offset_before: off[i],
                        k: k[i],
                        value: val[i],
                    });
                }
            }
            *self.rng_values.borrow_mut() = Some(map);
        }
        self.rng_values
            .borrow()
            .as_ref()
            .expect("loaded")
            .get(&call_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Child calls of `parent` of one kind, in call order.
    pub fn children(&self, parent: i64, kind: &str) -> Vec<&Json> {
        self.calls()
            .iter()
            .filter(|c| c["parent"].as_i64() == Some(parent) && c["kind"] == kind)
            .collect()
    }
}

/// Rebuild a pandas frame from a hook Parquet file: the index columns named
/// in the metadata (or `__index_level_k__`), the rest as data columns with
/// their original names.
pub fn frame_from_parquet(raw: &parquet::Frame, meta: &Json, what: &str) -> Frame {
    let index_meta = meta["index"].as_array().expect("index metadata");
    assert_eq!(
        index_meta.len(),
        1,
        "{what}: multi-level indexes are not supported by this harness"
    );
    let renamed = meta["original_index_names"].is_array();
    let index_col = match (&index_meta[0]["name"], renamed) {
        (_, true) => "__index_0__".to_string(),
        (Json::String(s), false) => s.clone(),
        _ => "__index_level_0__".to_string(),
    };
    let index_name = index_meta[0]["name"].as_str();
    let idx_values = if raw.has(&index_col) {
        raw.column(&index_col)
            .to_i64()
            .unwrap_or_else(|| panic!("{what}: index {index_col} is not integer"))
    } else {
        panic!(
            "{what}: index column {index_col} not found in {:?}",
            raw.names
        )
    };
    let original: Option<Vec<String>> = meta["original_columns"].as_array().map(|v| {
        v.iter()
            .map(|c| match c {
                Json::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect()
    });
    let mut f = Frame::new(Index::new(index_name, idx_values));
    let mut k = 0;
    for (name, col) in raw.names.iter().zip(&raw.columns) {
        if *name == index_col {
            continue;
        }
        let n = match &original {
            Some(o) => o[k].clone(),
            None => name.clone(),
        };
        k += 1;
        f.set(&n, col.clone());
    }
    f
}

// ---------------------------------------------------------------------------
// recorded values
// ---------------------------------------------------------------------------

pub fn json_scalar(v: &Json, ty: &str) -> Value {
    match (ty, v) {
        (_, Json::Null) => Value::None,
        ("bool", Json::Bool(b)) => Value::Bool(*b),
        ("int", Json::Number(n)) => Value::Int(n.as_i64().expect("int")),
        ("float", Json::Number(n)) => Value::Float(n.as_f64().expect("float")),
        ("float", Json::String(s)) => Value::Float(parse_special(s)),
        ("str", Json::String(s)) => Value::str(s),
        (t, v) if t.starts_with("numpy.") => {
            let dt = numpy_dtype(&t["numpy.".len()..]).unwrap_or(DType::F64);
            let x = match v {
                Json::Number(n) => n.as_f64().expect("num"),
                Json::Bool(b) => f64::from(u8::from(*b)),
                Json::String(s) => parse_special(s),
                _ => f64::NAN,
            };
            Value::Scalar(tm_expr::array::cast(&Column::F64(vec![x]), dt).expect("cast"))
        }
        (_, other) => json_value(other),
    }
}

fn parse_special(s: &str) -> f64 {
    match s {
        "nan" => f64::NAN,
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        other => other.parse().unwrap_or(f64::NAN),
    }
}

/// A JSON value from `jsonable` back to a Python value. Dict keys were
/// written with `str(k)`; keys that read as integers are taken to have been
/// integers (the YAML mappings in prototype_mtc use integer keys).
pub fn json_value(v: &Json) -> Value {
    match v {
        Json::Null => Value::None,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().expect("number")),
        },
        Json::String(s) => Value::str(s),
        Json::Array(items) => Value::list(items.iter().map(json_value).collect()),
        Json::Object(m) => {
            let mut d = Dict::default();
            for (k, v) in m {
                let key = match k.parse::<i64>() {
                    Ok(i) => Value::Int(i),
                    Err(_) => Value::str(k),
                };
                d.insert(key, json_value(v));
            }
            Value::Dict(Rc::new(d))
        }
    }
}

pub fn numpy_dtype(name: &str) -> Option<DType> {
    Some(match name {
        "bool" => DType::Bool,
        "int8" => DType::I8,
        "int16" => DType::I16,
        "int32" => DType::I32,
        "int64" => DType::I64,
        "uint8" => DType::U8,
        "uint16" => DType::U16,
        "uint32" => DType::U32,
        "uint64" => DType::U64,
        "float16" => DType::F16,
        "float32" => DType::F32,
        "float64" => DType::F64,
        "object" => DType::Str,
        "category" => DType::Cat,
        _ => return None,
    })
}

/// A local as the call saw it, from `describe_locals` metadata.
pub fn local_value(step: &Step, name: &str, meta: &Json) -> Option<Value> {
    let ty = meta["type"].as_str().unwrap_or("");
    Some(match ty {
        "int" | "float" | "bool" | "str" | "NoneType" => json_scalar(&meta["value"], ty),
        t if t.starts_with("numpy.") && t != "numpy.ufunc" => json_scalar(&meta["value"], t),
        "list" | "tuple" | "dict" => json_value(&meta["value"]),
        "DataFrame" => Value::Frame(step.frame(meta["table"].as_str()?)),
        "Series" => {
            let f = step.frame(meta["table"].as_str()?);
            Value::Array(Series::new(f.columns[0].clone(), Some(f.index.clone())))
        }
        "ndarray" => {
            let f = step.frame(meta["table"].as_str()?);
            if f.columns.len() != 1 {
                return None;
            }
            Value::array(f.columns[0].clone())
        }
        "numpy.ufunc" | "function" | "builtin_function_or_method" => {
            let callable = meta["callable"].as_str().unwrap_or("");
            match (name, callable) {
                (_, "reindex") => Value::builtin(Builtin::Reindex),
                (_, "reindex_i") => Value::builtin(Builtin::ReindexI),
                (_, "other_than") => Value::builtin(Builtin::OtherThan),
                ("setting", _) => Value::builtin(Builtin::Setting),
                (_, f @ ("exp" | "log" | "log1p" | "sqrt")) => {
                    Value::builtin(Builtin::Np(match f {
                        "exp" => "exp",
                        "log" => "log",
                        "log1p" => "log1p",
                        _ => "sqrt",
                    }))
                }
                _ => Value::host_fn(name),
            }
        }
        "module" => return None,
        "activitysim.core.skim_dictionary.SkimWrapper" => Value::Skim(Rc::new(SkimWrapper {
            orig_key: meta["orig_key"].as_str()?.to_string(),
            dest_key: meta["dest_key"].as_str()?.to_string(),
            dim3_key: None,
            frame: None,
        })),
        "activitysim.core.skim_dictionary.Skim3dWrapper" => Value::Skim(Rc::new(SkimWrapper {
            orig_key: meta["orig_key"].as_str()?.to_string(),
            dest_key: meta["dest_key"].as_str()?.to_string(),
            dim3_key: Some(meta["dim3_key"].as_str()?.to_string()),
            frame: None,
        })),
        "activitysim.core.skim_dictionary.SkimDict" => Value::SkimDict,
        // ActivitySim's Random: only reached through the lognormal rewrite.
        "activitysim.core.random.Random" => return None,
        _ => Value::Host(Rc::from(name)),
    })
}

// ---------------------------------------------------------------------------
// skims
// ---------------------------------------------------------------------------

/// Skims from `inputs/skims.parquet` (long format, zone index 0-based, one
/// column per matrix, `NAME__PERIOD` for time-period matrices), held as
/// float32 as ActivitySim holds them (`core/los.py:72`). Zone IDs are
/// 1-based: the OMX file has no zone mapping, so ActivitySim offsets by -1.
pub struct FixtureSkims {
    n: usize,
    matrices: HashMap<String, Vec<f32>>,
}

impl FixtureSkims {
    pub fn load() -> FixtureSkims {
        let meta = tm_parity::fixtures::read_json("prototype_mtc/inputs/skims.json");
        let shape = meta["shape"].as_array().expect("shape");
        let n = shape[0].as_u64().expect("rows") as usize;
        assert_eq!(
            meta["mappings"].as_object().map_or(0, |m| m.len()),
            0,
            "zone mappings are not handled"
        );
        let fr = parquet::read("prototype_mtc/inputs/skims.parquet");
        let oi = fr.i64("origin_index");
        let di = fr.i64("destination_index");
        let mut matrices = HashMap::new();
        for (name, col) in fr.names.iter().zip(&fr.columns) {
            if name == "origin_index" || name == "destination_index" {
                continue;
            }
            let v = col.to_f64().expect("numeric skim");
            let mut m = vec![f32::NAN; n * n];
            for i in 0..v.len() {
                m[oi[i] as usize * n + di[i] as usize] = v[i] as f32;
            }
            matrices.insert(name.clone(), m);
        }
        FixtureSkims { n, matrices }
    }

    fn get(
        &self,
        name: &str,
        orig: &[i64],
        dest: &[i64],
        periods: Option<&[String]>,
    ) -> Result<Vec<f32>> {
        let mut out = Vec::with_capacity(orig.len());
        for i in 0..orig.len() {
            let key = match periods {
                Some(p) => format!("{name}__{}", p[i]),
                None => name.to_string(),
            };
            let m = self
                .matrices
                .get(&key)
                .ok_or_else(|| EvalError::host(format!("skim '{key}' is not in the skims")))?;
            let (o, d) = (orig[i], dest[i]);
            if o == -1 || d == -1 {
                out.push(f32::NAN);
                continue;
            }
            if o < 1 || d < 1 || o as usize > self.n || d as usize > self.n {
                return Err(EvalError::host(format!(
                    "od pair {o} -> {d} is not in the skims"
                )));
            }
            out.push(m[(o as usize - 1) * self.n + (d as usize - 1)]);
        }
        Ok(out)
    }
}

/// One skim lookup the evaluator made, for checking against the trace.
#[derive(Clone, Debug)]
pub struct Lookup {
    pub row: usize,
    pub key: String,
    pub orig: Vec<i64>,
    pub dest: Vec<i64>,
    pub periods: Option<Vec<String>>,
    pub values: Vec<f32>,
}

pub struct RecordingSkims {
    pub skims: Rc<FixtureSkims>,
    pub state: Rc<RefCell<HostState>>,
}

impl SkimSource for RecordingSkims {
    fn lookup(&self, key: &SkimKey, orig: &[i64], dest: &[i64]) -> Result<Vec<f32>> {
        let name = match &key.period {
            Some(p) => format!("{}__{}", key.name, p),
            None => key.name.clone(),
        };
        let v = self.skims.get(&name, orig, dest, None)?;
        let mut s = self.state.borrow_mut();
        let row = s.row;
        s.lookups.push(Lookup {
            row,
            key: key.to_string(),
            orig: orig.to_vec(),
            dest: dest.to_vec(),
            periods: None,
            values: v.clone(),
        });
        Ok(v)
    }

    fn lookup_3d(
        &self,
        name: &str,
        orig: &[i64],
        dest: &[i64],
        periods: &[String],
    ) -> Result<Vec<f32>> {
        let v = self.skims.get(name, orig, dest, Some(periods))?;
        let mut s = self.state.borrow_mut();
        let row = s.row;
        s.lookups.push(Lookup {
            row,
            key: name.to_string(),
            orig: orig.to_vec(),
            dest: dest.to_vec(),
            periods: Some(periods.to_vec()),
            values: v.clone(),
        });
        Ok(v)
    }
}

// ---------------------------------------------------------------------------
// settings
// ---------------------------------------------------------------------------

/// Top-level scalars and one-level mappings from a YAML file: enough for the
/// `setting(...)` calls in prototype_mtc's specs. Anything nested deeper or
/// written as a flow collection is skipped.
pub fn read_settings(path: &Path) -> HashMap<String, Value> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut out = HashMap::new();
    let mut current: Option<(String, Dict)> = None;
    let scalar = |s: &str| -> Value {
        let s = s.trim();
        if let Ok(i) = s.parse::<i64>() {
            return Value::Int(i);
        }
        if let Ok(f) = s.parse::<f64>() {
            return Value::Float(f);
        }
        match s {
            "True" | "true" => Value::Bool(true),
            "False" | "false" => Value::Bool(false),
            "null" | "~" | "" => Value::None,
            other => Value::str(other.trim_matches('\'').trim_matches('"')),
        }
    };
    for line in text.lines() {
        let line = match line.find(" #") {
            Some(i) => &line[..i],
            None => line,
        };
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indented = line.starts_with(' ');
        let Some((k, v)) = line.trim().split_once(':') else {
            continue;
        };
        if !indented {
            if let Some((name, d)) = current.take() {
                out.insert(name, Value::Dict(Rc::new(d)));
            }
            if v.trim().is_empty() {
                current = Some((k.trim().to_string(), Dict::default()));
            } else if !v.trim().starts_with('[') && !v.trim().starts_with('{') {
                out.insert(k.trim().to_string(), scalar(v));
            }
        } else if let Some((_, d)) = current.as_mut()
            && !v.trim().is_empty()
        {
            d.insert(scalar(k), scalar(v));
        }
    }
    if let Some((name, d)) = current.take() {
        out.insert(name, Value::Dict(Rc::new(d)));
    }
    out
}

/// Skim time periods from `network_los.yaml` (`skim_time_periods`): the
/// period breaks in hours and one label per interval.
#[derive(Clone, Debug)]
pub struct TimePeriods {
    pub breaks: Vec<f64>,
    pub labels: Vec<String>,
}

pub fn time_periods() -> TimePeriods {
    let path = tm_parity::fixtures::workspace_root()
        .join("reference/upstream/activitysim/activitysim/examples/prototype_mtc/configs/network_los.yaml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let list = |key: &str| -> Vec<String> {
        let line = text
            .lines()
            .find(|l| l.trim_start().starts_with(key))
            .unwrap_or_else(|| panic!("{key} not in network_los.yaml"));
        let inside = &line[line.find('[').expect("[") + 1..line.find(']').expect("]")];
        inside
            .split(',')
            .map(|s| s.trim().trim_matches('\'').trim_matches('"').to_string())
            .collect()
    };
    TimePeriods {
        breaks: list("periods:")
            .iter()
            .map(|s| s.parse().expect("number"))
            .collect(),
        labels: list("labels:"),
    }
}

impl TimePeriods {
    /// `Network_LOS.skim_time_period_label` for a Series
    /// (`core/los.py:663-675`): `pd.cut(time, periods, labels,
    /// ordered=False).astype(str)`, so a time outside the breaks is `'nan'`.
    pub fn label_series(&self, s: &Series) -> Result<Value> {
        let x = s
            .data
            .to_f64()
            .ok_or_else(|| EvalError::type_error("time periods must be numbers"))?;
        Ok(Value::Array(Series::new(
            Column::Str(self.labels_of(&x)),
            s.index.clone(),
        )))
    }

    /// The same for an ndarray. `pd.cut` then returns a Categorical, and
    /// `astype(str)` a NumPy fixed-width unicode array (`'<U2'` for these
    /// labels). It is returned as an ndarray of strings (`Column::Str`); the
    /// row comparison treats NumPy's `<U` dtypes as string arrays.
    pub fn label_array(&self, s: &Series) -> Result<Value> {
        let x = s
            .data
            .to_f64()
            .ok_or_else(|| EvalError::type_error("time periods must be numbers"))?;
        Ok(Value::array(Column::Str(self.labels_of(&x))))
    }

    /// `pd.cut(x, breaks, labels)` with right-closed intervals, as strings.
    pub fn labels_of(&self, x: &[f64]) -> Vec<Option<String>> {
        x.iter()
            .map(|&v| {
                for i in 0..self.labels.len() {
                    if self.breaks[i] < v && v <= self.breaks[i + 1] {
                        return Some(self.labels[i].clone());
                    }
                }
                Some("nan".to_string())
            })
            .collect()
    }
}

pub fn settings() -> HashMap<String, Value> {
    read_settings(&tm_parity::fixtures::workspace_root().join(
        "reference/upstream/activitysim/activitysim/examples/prototype_mtc/configs/settings.yaml",
    ))
}

// ---------------------------------------------------------------------------
// trip destination size terms
// ---------------------------------------------------------------------------

/// The size-term matrix trip destination binds as `size_terms`
/// (`DataFrameMatrix(tour_destination_size_terms(land_use, size_terms,
/// "trip"))`, `abm/models/trip_destination.py:1426-1431`), rebuilt here from
/// the trace run's land use and `destination_choice_size_terms.csv`, because
/// neither recording holds the matrix. tm-abm has the production
/// `DataFrameMatrix`; tm-expr cannot depend on it, so these few lookups are
/// reproduced (`core/skim_dictionary.py:889-971`).
pub struct SizeTermMatrix {
    /// Zone IDs (the land use index, sorted).
    pub row_ids: Vec<i64>,
    /// The `trip` segments, in file order.
    pub columns: Vec<String>,
    /// `data[column][row]`.
    pub data: Vec<Vec<f64>>,
}

/// The trace run's trip size terms, built once.
pub fn trip_size_terms() -> &'static SizeTermMatrix {
    static M: std::sync::OnceLock<SizeTermMatrix> = std::sync::OnceLock::new();
    M.get_or_init(|| {
        let lu = parquet::read(
            "prototype_mtc/trace/_runs/instrumented/output/pipeline.parquetpipeline/land_use/initialize_landuse.parquet",
        );
        let csv = std::fs::read_to_string(tm_parity::fixtures::workspace_root().join(
            "reference/upstream/activitysim/activitysim/examples/prototype_mtc/configs/destination_choice_size_terms.csv",
        ))
        .expect("destination_choice_size_terms.csv");
        let mut lines = csv
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'));
        let header: Vec<&str> = lines.next().expect("header").split(',').collect();
        let land_cols: Vec<&str> = header[2..].to_vec();
        let mut ids = lu.i64("zone_id");
        let mut order: Vec<usize> = (0..ids.len()).collect();
        order.sort_by_key(|&i| ids[i]);
        ids = order.iter().map(|&i| ids[i]).collect();
        let land: Vec<Vec<f64>> = land_cols
            .iter()
            .map(|c| {
                let v = lu.column(c).to_f64().expect("numeric land use column");
                order.iter().map(|&i| v[i]).collect()
            })
            .collect();
        let mut columns = Vec::new();
        let mut data = Vec::new();
        for line in lines {
            let cells: Vec<&str> = line.split(',').collect();
            if cells[0] != "trip" {
                continue;
            }
            let coef: Vec<f64> = cells[2..]
                .iter()
                .map(|s| s.parse::<f64>().expect("coefficient"))
                .collect();
            // land_use[coefficients.index].dot(coefficients)
            // (abm/tables/size_terms.py:51), summed in column order.
            let col: Vec<f64> = (0..ids.len())
                .map(|r| {
                    let mut s = 0.0;
                    for (k, c) in coef.iter().enumerate() {
                        s += land[k][r] * c;
                    }
                    s
                })
                .collect();
            columns.push(cells[1].to_string());
            data.push(col);
        }
        SizeTermMatrix {
            row_ids: ids,
            columns,
            data,
        }
    })
}

impl SizeTermMatrix {
    fn col_positions(&self, v: &Value) -> Result<Vec<usize>> {
        let labels = match v {
            Value::Array(s) => tm_expr::array::labels(&s.data)?,
            other => {
                return Err(EvalError::type_error(format!(
                    "size_terms column names must be an array, got {}",
                    other.type_name()
                )));
            }
        };
        labels
            .iter()
            .map(|l| {
                l.as_ref()
                    .and_then(|n| self.columns.iter().position(|c| c == n))
                    .ok_or_else(|| EvalError::host(format!("size_terms has no column {l:?}")))
            })
            .collect()
    }

    fn row_positions(&self, v: &Value) -> Result<(Vec<usize>, Option<Rc<Index>>)> {
        let Value::Array(s) = v else {
            return Err(EvalError::type_error("size_terms row IDs must be an array"));
        };
        let ids = s
            .data
            .to_i64()
            .ok_or_else(|| EvalError::type_error("size_terms row IDs must be integers"))?;
        let rows = ids
            .iter()
            .map(|id| {
                self.row_ids
                    .binary_search(id)
                    .map_err(|_| EvalError::host(format!("size_terms has no row {id}")))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((rows, if s.is_series() { s.index.clone() } else { None }))
    }

    /// `get(row_ids, col_ids)`: float64, a Series with `row_ids`' index when
    /// `row_ids` is a Series; `get_cols(col_ids)`: int64 positions.
    pub fn call_method(&self, method: &str, args: &[Value]) -> Result<Value> {
        match (method, args) {
            ("get", [rows, cols]) => {
                let (r, index) = self.row_positions(rows)?;
                let c = self.col_positions(cols)?;
                if r.len() != c.len() {
                    return Err(EvalError::type_error("size_terms.get: lengths differ"));
                }
                let v: Vec<f64> = r.iter().zip(&c).map(|(&r, &c)| self.data[c][r]).collect();
                Ok(match index {
                    Some(ix) => Value::series(Column::F64(v), ix),
                    None => Value::array(Column::F64(v)),
                })
            }
            ("get_cols", [cols]) => Ok(Value::array(Column::I64(
                self.col_positions(cols)?
                    .into_iter()
                    .map(|p| p as i64)
                    .collect(),
            ))),
            _ => Err(EvalError::unsupported(format!(
                "method size_terms.{method}"
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// the host
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct HostState {
    /// The spec row being evaluated (for attributing skim lookups).
    pub row: usize,
    pub lookups: Vec<Lookup>,
    /// Draws handed out, with the recorded draws they were checked against.
    pub draw_check: Option<(usize, usize, f64)>,
}

/// The random stream position a recorded draw call started from.
#[derive(Clone, Debug)]
pub struct RngSetup {
    pub channel: String,
    pub step: String,
    pub size: usize,
    pub rows: Vec<RngRow>,
}

pub struct TraceHost {
    /// Step number and id of the recorded call this host serves, to find
    /// timetable state in `trace_tt` (see [`tt`]).
    pub step_number: usize,
    pub call_id: i64,
    pub names: HashMap<String, Value>,
    pub settings: Rc<HashMap<String, Value>>,
    pub skims: RecordingSkims,
    pub state: Rc<RefCell<HostState>>,
    pub rng: Option<RngSetup>,
}

impl TraceHost {
    /// Names for a call: the step's global constants overlaid with the
    /// call's recorded locals.
    pub fn for_call(
        step: &Step,
        call: &Json,
        settings: Rc<HashMap<String, Value>>,
        skims: Rc<FixtureSkims>,
    ) -> TraceHost {
        let mut names = HashMap::new();
        if let Some(g) = step.index["global_constants"].as_object() {
            for (k, meta) in g {
                if let Some(v) = local_value(step, k, meta) {
                    names.insert(k.clone(), v);
                }
            }
        }
        if let Some(l) = call["locals"].as_object() {
            for (k, meta) in l {
                if let Some(v) = local_value(step, k, meta) {
                    names.insert(k.clone(), v);
                }
            }
        }
        // The rewritten lognormal draws: the recorded normal_for_df call made
        // inside this call.
        let id = call["id"].as_i64().expect("id");
        let rng = step
            .children(id, "rng")
            .into_iter()
            .find(|c| c["method"] == "normal_for_df")
            .map(|c| RngSetup {
                channel: c["channel"].as_str().expect("channel").to_string(),
                step: c["step"].as_str().expect("step").to_string(),
                size: c["size"].as_u64().unwrap_or(1) as usize,
                rows: step.rng_values(c["id"].as_i64().expect("id")),
            });
        let state = Rc::new(RefCell::new(HostState::default()));
        TraceHost {
            step_number: step.number,
            call_id: id,
            names,
            settings,
            skims: RecordingSkims {
                skims,
                state: state.clone(),
            },
            state,
            rng,
        }
    }
}

impl TraceHost {
    /// Bind skim wrappers to the frame they read.
    ///
    /// ActivitySim binds the wrappers with `set_skim_wrapper_targets` to the
    /// full chooser frame, but `eval_utilities` receives a copy filtered to
    /// the spec's chooser columns (`abm/models/util/logsums.py:341-364`). When
    /// a wrapper's key column is missing from `df`, take it from the input of
    /// the most recent earlier `assign_variables` call over the same rows:
    /// that is the same chooser frame before filtering.
    pub fn bind_wrapper_frames(&mut self, step: &Step, call: &Json, df: &Rc<Frame>) {
        let id = call["id"].as_i64().expect("id");
        let mut missing: Vec<String> = Vec::new();
        for v in self.names.values() {
            if let Value::Skim(w) = v {
                for k in [Some(&w.orig_key), Some(&w.dest_key), w.dim3_key.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    if !df.has(k) && !missing.contains(k) {
                        missing.push(k.clone());
                    }
                }
            }
        }
        if missing.is_empty() {
            return;
        }
        missing.sort();
        let source = step
            .calls()
            .iter()
            .rev()
            .filter(|c| {
                c["id"].as_i64().unwrap_or(i64::MAX) < id && c["kind"] == "assign_variables"
            })
            .map(|c| step.frame(c["input"].as_str().expect("input")))
            .find(|f| f.index.values == df.index.values && missing.iter().all(|m| f.has(m)));
        let Some(source) = source else { return };
        let mut full = (**df).clone();
        for m in &missing {
            full.set(m, source.column(m).expect("checked").clone());
        }
        let full = Rc::new(full);
        for v in self.names.values_mut() {
            if let Value::Skim(w) = v {
                let mut w2 = (**w).clone();
                w2.frame = Some(full.clone());
                *v = Value::Skim(Rc::new(w2));
            }
        }
    }
}

impl Host for TraceHost {
    fn resolve(&self, name: &str) -> Option<Value> {
        self.names.get(name).cloned()
    }

    fn setting(&self, name: &str) -> Option<Value> {
        self.settings.get(name).cloned()
    }

    fn skims(&self) -> Option<&dyn SkimSource> {
        Some(&self.skims)
    }

    fn call_method(
        &mut self,
        object: &str,
        method: &str,
        args: Vec<Value>,
        kwargs: Vec<(String, Value)>,
    ) -> Result<Value> {
        match (object, method, args.as_slice(), kwargs.is_empty()) {
            ("network_los", "skim_time_period_label", [Value::Array(s)], true) if s.is_series() => {
                time_periods().label_series(s)
            }
            // For an ndarray, pd.cut returns a Categorical and astype(str)
            // a NumPy fixed-width unicode array ('<U2'), held here as an
            // ndarray of strings.
            ("network_los", "skim_time_period_label", [Value::Array(s)], true) => {
                time_periods().label_array(s)
            }
            ("tt", m, _, true) => {
                let row = self.state.borrow().row;
                tt::call_tt_method(self.step_number, self.call_id, row, m, &args)
            }
            ("size_terms", m, _, true) => trip_size_terms().call_method(m, &args),
            _ => Err(EvalError::unsupported(format!("method {object}.{method}"))),
        }
    }

    fn call(
        &mut self,
        name: &str,
        args: Vec<Value>,
        kwargs: Vec<(String, Value)>,
    ) -> Result<Value> {
        if tt::OVERLAP_FUNCTIONS.contains(&name) && kwargs.is_empty() {
            let row = self.state.borrow().row;
            return tt::call_overlap(self.step_number, self.call_id, row, name, &args);
        }
        Err(EvalError::unsupported(format!("host function {name}")))
    }

    fn normal_draws(&mut self, index: &Index, n: usize) -> Result<Vec<f64>> {
        let setup = self.rng.clone().ok_or_else(|| {
            EvalError::host("the trace records no normal_for_df call for this call")
        })?;
        if setup.size != n {
            return Err(EvalError::host(format!(
                "trace drew {} columns, the spec needs {n}",
                setup.size
            )));
        }
        // Rebuild the stream positions: base seed 0, the recorded step and
        // channel, and each row advanced to its recorded offset.
        let mut offsets: BTreeMap<i64, i64> = BTreeMap::new();
        for r in &setup.rows {
            offsets.insert(r.row_id, r.offset_before);
        }
        let ids: Vec<i64> = offsets.keys().copied().collect();
        let mut rng = Random::new();
        rng.set_base_seed(0)
            .map_err(|e| EvalError::host(e.to_string()))?;
        rng.begin_step(&setup.step)
            .map_err(|e| EvalError::host(e.to_string()))?;
        rng.add_channel(&setup.channel, &ids)
            .map_err(|e| EvalError::host(e.to_string()))?;
        let mut by_offset: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        for (&id, &off) in &offsets {
            by_offset.entry(off).or_default().push(id);
        }
        for (off, group) in by_offset {
            if off > 0 {
                rng.random_for_ids(&setup.channel, &group, off as usize)
                    .map_err(|e| EvalError::host(e.to_string()))?;
            }
        }
        let z = rng
            .standard_normal_block(&setup.channel, &index.values, n)
            .map_err(|e| EvalError::host(e.to_string()))?;
        // Check against the recorded draws (one row per distinct ID).
        let mut recorded: HashMap<(i64, i64), f64> = HashMap::new();
        for r in &setup.rows {
            recorded.insert((r.row_id, r.k), r.value);
        }
        let (mut checked, mut bad, mut worst) = (0usize, 0usize, 0.0f64);
        for (i, &id) in index.values.iter().enumerate() {
            for k in 0..n {
                if let Some(&want) = recorded.get(&(id, k as i64)) {
                    let got = z[i * n + k];
                    checked += 1;
                    let d = (got - want).abs();
                    worst = worst.max(d);
                    if !tm_parity::tolerances::NORMAL_DRAWS.allows(got, want) {
                        bad += 1;
                    }
                }
            }
        }
        self.state.borrow_mut().draw_check = Some((checked, bad, worst));
        if bad > 0 || checked == 0 {
            return Err(EvalError::host(format!(
                "rebuilt normal draws do not match the trace ({bad} of {checked} outside 1e-14 relative)"
            )));
        }
        Ok(z)
    }
}

// ---------------------------------------------------------------------------
// comparison
// ---------------------------------------------------------------------------

/// Outcome of comparing one row's result with the recorded one.
#[derive(Clone, Debug, Default)]
pub struct RowCheck {
    pub values: usize,
    pub failures: usize,
    pub max_abs: f64,
    pub max_rel: f64,
    /// Why the row did not match, if it did not.
    pub problem: Option<String>,
    /// The row was only checked by type (functions, dicts).
    pub type_only: bool,
}

impl RowCheck {
    pub fn ok(&self) -> bool {
        self.problem.is_none() && self.failures == 0
    }

    pub fn fail(&mut self, why: String) {
        if self.problem.is_none() {
            self.problem = Some(why);
        }
    }

    pub fn absorb(&mut self, other: &RowCheck) {
        self.values += other.values;
        self.failures += other.failures;
        self.max_abs = self.max_abs.max(other.max_abs);
        self.max_rel = self.max_rel.max(other.max_rel);
        if self.problem.is_none() {
            self.problem = other.problem.clone();
        }
    }
}

/// Python type name and dtype string of a value, in the trace's terms.
pub fn describe(v: &Value) -> (String, Option<String>) {
    match v {
        Value::Bool(_) => ("bool".into(), Some("bool(python)".into())),
        Value::Int(_) => ("int".into(), Some("int(python)".into())),
        Value::Float(_) => ("float".into(), Some("float(python)".into())),
        Value::Str(_) => ("str".into(), None),
        Value::None => ("NoneType".into(), None),
        Value::Scalar(c) => (
            format!("numpy.{}", c.dtype().numpy_name()),
            Some(c.dtype().numpy_name().into()),
        ),
        Value::Array(s) => (
            if s.is_series() { "Series" } else { "ndarray" }.into(),
            Some(s.dtype().numpy_name().into()),
        ),
        Value::Frame(_) => ("DataFrame".into(), None),
        Value::Func(_) => ("function".into(), None),
        Value::Dict(_) => ("dict".into(), None),
        Value::List(_) => ("list".into(), None),
        Value::Tuple(_) => ("tuple".into(), None),
        other => (other.type_name(), None),
    }
}

/// Compare two columns: dtype first, then values (floats under the
/// ActivitySim tolerance, everything else exactly).
pub fn compare_columns(mine: &Column, rec: &Column, check: &mut RowCheck) {
    if mine.len() != rec.len() {
        check.fail(format!("{} values, trace has {}", mine.len(), rec.len()));
        return;
    }
    let tol = tm_parity::tolerances::ACTIVITYSIM_FLOAT;
    match (mine, rec) {
        (Column::Str(_) | Column::Cat { .. }, Column::Str(_) | Column::Cat { .. }) => {
            let a = tm_expr::array::labels(mine).expect("labels");
            let b = tm_expr::array::labels(rec).expect("labels");
            check.values += a.len();
            let bad = a.iter().zip(&b).filter(|(x, y)| x != y).count();
            check.failures += bad;
            if bad > 0 {
                let i = a
                    .iter()
                    .zip(&b)
                    .position(|(x, y)| x != y)
                    .expect("one differs");
                check.fail(format!("string at {i}: {:?} vs {:?}", a[i], b[i]));
            }
        }
        _ if mine.dtype().is_float() || rec.dtype().is_float() => {
            let (Some(a), Some(b)) = (mine.to_f64(), rec.to_f64()) else {
                check.fail(format!(
                    "cannot compare {} with {}",
                    mine.dtype(),
                    rec.dtype()
                ));
                return;
            };
            let c = tm_parity::compare_f64(&a, &b, tol);
            check.values += c.count;
            check.failures += c.failures;
            check.max_abs = check.max_abs.max(c.max_abs_err);
            check.max_rel = check.max_rel.max(c.max_rel_err);
            if let Some((i, x, y)) = c.first_failure {
                check.fail(format!("value at {i}: {x} vs {y}"));
            }
        }
        _ => {
            let (Some(a), Some(b)) = (mine.to_i64(), rec.to_i64()) else {
                check.fail(format!(
                    "cannot compare {} with {}",
                    mine.dtype(),
                    rec.dtype()
                ));
                return;
            };
            let c = tm_parity::compare_exact(&a, &b);
            check.values += c.count;
            check.failures += c.failures;
            if let Some((i, x, y)) = c.first_failure {
                check.fail(format!("value at {i}: {x} vs {y}"));
            }
        }
    }
}

/// Compare a scalar result with the recorded one.
pub fn compare_scalar(mine: &Value, rec: &Json, check: &mut RowCheck) {
    check.values += 1;
    let tol = tm_parity::tolerances::ACTIVITYSIM_FLOAT;
    let rec_f = match rec {
        Json::Number(n) => n.as_f64(),
        Json::Bool(b) => Some(f64::from(u8::from(*b))),
        Json::String(s) if matches!(s.as_str(), "nan" | "inf" | "-inf") => Some(parse_special(s)),
        _ => None,
    };
    let mine_f = match mine {
        Value::Scalar(c) => c.to_f64().map(|v| v[0]),
        v => v.as_py_number(),
    };
    let ok = match (mine_f, rec_f, mine, rec) {
        (Some(a), Some(b), _, _) => tol.allows(a, b),
        (_, _, Value::Str(a), Json::String(b)) => a.as_ref() == b,
        (_, _, Value::None, Json::Null) => true,
        _ => false,
    };
    if let (Some(a), Some(b)) = (mine_f, rec_f)
        && a.is_finite()
        && b.is_finite()
    {
        check.max_abs = check.max_abs.max((a - b).abs());
        if b != 0.0 {
            check.max_rel = check.max_rel.max((a - b).abs() / b.abs());
        }
    }
    if !ok {
        check.failures += 1;
        check.fail(format!("scalar {mine} vs recorded {rec}"));
    }
}

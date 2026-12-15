//! Reading the timetable recordings in `fixtures/prototype_mtc/trace_tt`
//! (written by `reference/activitysim/build_timetable_fixtures.py`) and the
//! person-window checkpoints of the main trace.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::Value as Json;
use tm_core::table::Column;
use tm_parity::parquet;
use tm_timetable::{Grid, TddAlts, TimeTable, Windows};

pub const TRACE_TT: &str = "prototype_mtc/trace_tt";
pub const TRACE: &str = "prototype_mtc/trace";
pub const SOURCE: &str = "ActivitySim 1.6.0";
pub const CASE: &str = "prototype_mtc, 100 households, seed 0";

/// A Parquet table with its index column separated out.
pub struct Table {
    pub index: Option<Vec<i64>>,
    pub names: Vec<String>,
    pub columns: Vec<Column>,
}

impl Table {
    pub fn column(&self, name: &str) -> &Column {
        let i = self
            .names
            .iter()
            .position(|n| n == name)
            .unwrap_or_else(|| panic!("no column {name} in {:?}", self.names));
        &self.columns[i]
    }

    pub fn len(&self) -> usize {
        self.index
            .as_ref()
            .map(Vec::len)
            .or_else(|| self.columns.first().map(Column::len))
            .unwrap_or(0)
    }
}

/// Integer values of a column. Float columns (ids and tdds turn float64
/// after `joint_tour_frequency`) must hold whole numbers; upstream casts
/// them with `astype(int)` / `astype(np.int64)`, which truncates.
pub fn ints(c: &Column) -> Vec<i64> {
    if let Some(v) = c.to_i64() {
        return v;
    }
    let f = c.to_f64().expect("numeric column");
    f.iter()
        .map(|&x| {
            assert!(x.fract() == 0.0 && x.is_finite(), "non-integral id {x}");
            x as i64
        })
        .collect()
}

pub struct Step {
    pub number: usize,
    pub name: String,
    pub dir: PathBuf,
    pub index: Json,
    cache: RefCell<HashMap<String, Rc<Table>>>,
}

impl Step {
    pub fn calls(&self) -> &Vec<Json> {
        self.index["calls"].as_array().expect("calls")
    }

    pub fn label(&self) -> String {
        format!("step {:02} {}", self.number, self.name)
    }

    /// A recorded table (under `tables/` or `calls/`), index column split off.
    pub fn table(&self, rel: &str) -> Rc<Table> {
        if let Some(t) = self.cache.borrow().get(rel) {
            return t.clone();
        }
        let meta = &self.index["tables"][rel];
        assert!(
            meta.is_object(),
            "no metadata for {rel} in {}",
            self.dir.display()
        );
        let index_name = match &meta["index"][0]["name"] {
            Json::String(s) => s.clone(),
            _ => "__index_level_0__".to_string(),
        };
        let t = Rc::new(split_index(
            parquet::read_path(&self.dir.join(rel)),
            &index_name,
        ));
        self.cache.borrow_mut().insert(rel.to_string(), t.clone());
        t
    }

    /// A window table: the TimeTable's row ids and its period columns.
    pub fn windows(&self, rel: &str) -> Windows {
        windows_from(&self.table(rel))
    }

    pub fn file(&self, call: &Json, part: &str) -> Rc<Table> {
        self.table(
            call["files"][part]
                .as_str()
                .unwrap_or_else(|| panic!("call {} has no {part} file", call["id"])),
        )
    }
}

pub fn split_index(raw: parquet::Frame, index_name: &str) -> Table {
    let mut index = None;
    let mut names = Vec::new();
    let mut columns = Vec::new();
    for (n, c) in raw.names.into_iter().zip(raw.columns) {
        if n == index_name {
            index = Some(c.to_i64().expect("integer index"));
        } else {
            names.push(n);
            columns.push(c);
        }
    }
    Table {
        index,
        names,
        columns,
    }
}

/// Window table from a frame whose columns are periods as strings.
pub fn windows_from(t: &Table) -> Windows {
    let periods: Vec<i64> = t
        .names
        .iter()
        .map(|n| n.parse().unwrap_or_else(|_| panic!("period column {n}")))
        .collect();
    let row_ids = t.index.clone().expect("window table index");
    let n = row_ids.len();
    let cols: Vec<Vec<i8>> = t
        .columns
        .iter()
        .map(|c| match c {
            Column::I8(v) => v.clone(),
            other => panic!("window column is {}, not int8", other.dtype()),
        })
        .collect();
    let mut values = Vec::with_capacity(n * periods.len());
    for r in 0..n {
        for c in &cols {
            values.push(c[r]);
        }
    }
    Windows::new(row_ids, periods, values).expect("window shape")
}

/// A 2-D result written as columns c0..cN, row-major as i64.
pub fn grid_i64(t: &Table) -> Grid<i64> {
    let cols: Vec<Vec<i64>> = t.columns.iter().map(ints).collect();
    let rows = cols.first().map_or(0, Vec::len);
    let mut data = Vec::with_capacity(rows * cols.len());
    for r in 0..rows {
        for c in &cols {
            data.push(c[r]);
        }
    }
    Grid::new(rows, cols.len(), data).expect("grid")
}

pub fn tdd_alts(t: &Table) -> TddAlts {
    let col = |n: &str| match t.column(n) {
        Column::I8(v) => v.clone(),
        other => panic!("tdd column {n} is {}", other.dtype()),
    };
    TddAlts::from_columns(col("start"), col("end"), col("duration")).expect("tdd alts")
}

/// Every step folder of trace_tt, in order.
pub fn steps() -> Vec<Step> {
    let root = tm_parity::fixtures::path(TRACE_TT);
    let mut out = Vec::new();
    for e in std::fs::read_dir(&root).expect("trace_tt folder") {
        let p = e.expect("entry").path();
        let name = p.file_name().expect("name").to_string_lossy().to_string();
        if let Some((num, step)) = name.split_once('_')
            && let Ok(n) = num.parse::<usize>()
            && p.join("index.json").exists()
        {
            let text = std::fs::read_to_string(p.join("index.json")).expect("index.json");
            out.push(Step {
                number: n,
                name: step.to_string(),
                dir: p,
                index: serde_json::from_str(&text).expect("index.json parses"),
                cache: RefCell::new(HashMap::new()),
            });
        }
    }
    out.sort_by_key(|s| s.number);
    assert!(out.len() >= 29, "trace_tt has {} step folders", out.len());
    out
}

/// What a TimeTable was created with: tt number -> (table name, tdd alts).
pub struct Inits {
    pub by_tt: HashMap<i64, (Option<String>, TddAlts, Windows)>,
}

pub fn inits(steps: &[Step]) -> Inits {
    let mut by_tt = HashMap::new();
    for s in steps {
        for c in s.calls() {
            if c["kind"] == "tt_init" {
                let alts = tdd_alts(&s.table(c["tdd_alts"].as_str().expect("tdd_alts")));
                let w = s.windows(c["windows"].as_str().expect("windows"));
                by_tt.insert(
                    c["tt"].as_i64().expect("tt"),
                    (c["table_name"].as_str().map(str::to_string), alts, w),
                );
            }
        }
    }
    Inits { by_tt }
}

impl Inits {
    /// A TimeTable for tt number `tt` holding `windows`.
    pub fn timetable(&self, tt: i64, windows: Windows) -> TimeTable {
        let (name, alts, _) = self
            .by_tt
            .get(&tt)
            .unwrap_or_else(|| panic!("no tt_init for tt {tt}"));
        TimeTable::new(windows, alts, name.as_deref()).expect("timetable")
    }
}

/// The person_windows checkpoint before and after a step, from the main
/// trace's checkpoint references.
pub fn person_window_checkpoints(step_dir_name: &str) -> (Windows, Windows) {
    let root = tm_parity::fixtures::path(TRACE);
    let index: Json = serde_json::from_str(
        &std::fs::read_to_string(root.join(step_dir_name).join("index.json")).expect("index.json"),
    )
    .expect("parses");
    let read = |key: &str| {
        let rel = index[key]["person_windows"]
            .as_str()
            .unwrap_or_else(|| panic!("{step_dir_name}: no {key} person_windows"));
        windows_from(&split_index(
            parquet::read_path(&root.join(rel)),
            "person_id",
        ))
    };
    (read("checkpoint_in"), read("checkpoint_out"))
}

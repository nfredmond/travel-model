//! Shared helpers for the model step parity tests: opening a fixture case,
//! loading skims, reading ActivitySim's checkpoint tables, and comparing
//! tables value by value.

#![allow(dead_code)]

use std::path::PathBuf;

use tm_abm::config::Config;
use tm_abm::los::InMemorySkims;
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_core::table::{Column, DType, Table};
use tm_parity::{Comparison, fixtures, parquet, tolerances};

pub const ASIM: &str = "ActivitySim 1.6.0";

/// The fixture cases: all 5,000 households at seeds 0 and 1, and the
/// 10-household sample.
pub const CASES: [&str; 3] = ["seed0_all", "seed1_all", "regress10"];

pub fn pack_root() -> PathBuf {
    fixtures::workspace_root().join("packs").join("mtc-tm1")
}

/// The pack's configs under the case's override layer, as the reference
/// run was configured (`activitysim run -c configs_override -c configs`).
pub fn case_config(case: &str) -> Config {
    let pack = Pack::open(pack_root()).expect("pack opens");
    let override_dir = fixtures::path(&format!("prototype_mtc/{case}/configs_override"));
    pack.config_with_overrides(&[override_dir])
        .expect("config opens")
}

pub fn data_dir() -> PathBuf {
    fixtures::path("prototype_mtc/inputs")
}

/// The matrices of `skims.omx` through the fixture's Parquet copy.
pub fn skim_source() -> InMemorySkims {
    let meta = fixtures::read_json("prototype_mtc/inputs/skims.json");
    let shape = (
        meta["shape"][0].as_u64().unwrap() as usize,
        meta["shape"][1].as_u64().unwrap() as usize,
    );
    assert!(
        meta["mappings"].as_object().unwrap().is_empty(),
        "skims.omx has zone mappings; these tests assume one-based zones"
    );
    let frame = parquet::read("prototype_mtc/inputs/skims.parquet");
    let o = frame.i64("origin_index");
    let d = frame.i64("destination_index");
    for (r, (&oi, &di)) in o.iter().zip(&d).enumerate() {
        assert_eq!((oi as usize, di as usize), (r / shape.1, r % shape.1));
    }
    let matrices = frame
        .names
        .iter()
        .filter(|n| *n != "origin_index" && *n != "destination_index")
        .map(|n| match frame.column(n) {
            Column::F64(v) => (n.clone(), v.clone()),
            other => panic!("skim {n} is {}", other.dtype()),
        })
        .collect();
    InMemorySkims {
        shape,
        zone_ids: None,
        matrices,
    }
}

/// The data folders of a case, in the order the reference run searched
/// them: the case's own input files (`<case>/data`: a land use or
/// households file with a column added, or fewer households), if it has
/// any; the example inputs; then the saved shadow prices of a warm-start
/// case (`<case>/data_saved`), if it has them. The first folder that has a
/// file wins.
pub fn data_dirs(case: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let own = fixtures::root().join(format!("prototype_mtc/{case}/data"));
    if own.is_dir() {
        dirs.push(own);
    }
    dirs.push(data_dir());
    let saved = fixtures::root().join(format!("prototype_mtc/{case}/data_saved"));
    if saved.is_dir() {
        dirs.push(saved);
    }
    dirs
}

/// A fresh run state for a case, with skims loaded.
pub fn new_pipeline(case: &str, skims: &InMemorySkims) -> Pipeline {
    let mut p = Pipeline::new(case_config(case), &data_dirs(case)).expect("pipeline");
    p.load_skims(skims).expect("skims load");
    p
}

fn pipeline_dir(case: &str) -> String {
    format!("prototype_mtc/{case}/output/pipeline.parquetpipeline")
}

/// The index column ActivitySim writes for each checkpointed table.
pub fn index_name(table: &str) -> &'static str {
    match table {
        "households" | "households_skipped" => "household_id",
        "persons" | "person_windows" => "person_id",
        "land_use"
        | "accessibility"
        | "school_destination_size"
        | "workplace_destination_size"
        | "school_modeled_size"
        | "workplace_modeled_size"
        | "school_shadow_prices"
        | "workplace_shadow_prices" => "zone_id",
        "tours" => "tour_id",
        "trips" => "trip_id",
        "joint_tour_participants" => "participant_id",
        "vehicles" => "vehicle_id",
        other => panic!("no index name known for table {other}"),
    }
}

/// `checkpoints.parquet`: for each checkpoint, in order, each table and the
/// checkpoint whose saved version is current (empty when the table does not
/// exist yet).
pub struct ReferenceCheckpoints {
    case: String,
    pub names: Vec<String>,
    pub tables: Vec<String>,
    /// `cells[checkpoint][table]`
    pub cells: Vec<Vec<String>>,
}

impl ReferenceCheckpoints {
    pub fn read(case: &str) -> ReferenceCheckpoints {
        let f = parquet::read(&format!("{}/checkpoints.parquet", pipeline_dir(case)));
        let text = |name: &str| -> Vec<String> {
            match f.column(name) {
                Column::Str(v) => v.iter().map(|s| s.clone().unwrap_or_default()).collect(),
                other => panic!("checkpoints.{name} is {}", other.dtype()),
            }
        };
        let names = text("checkpoint_name");
        let tables: Vec<String> = f
            .names
            .iter()
            .filter(|n| !matches!(n.as_str(), "checkpoint_name" | "timestamp"))
            .filter(|n| !n.starts_with("__index"))
            .cloned()
            .collect();
        let cols: Vec<Vec<String>> = tables.iter().map(|t| text(t)).collect();
        let cells = (0..names.len())
            .map(|r| cols.iter().map(|c| c[r].clone()).collect())
            .collect();
        ReferenceCheckpoints {
            case: case.to_string(),
            names,
            tables,
            cells,
        }
    }

    fn row(&self, checkpoint: &str) -> usize {
        self.names
            .iter()
            .position(|n| n == checkpoint)
            .unwrap_or_else(|| panic!("no checkpoint {checkpoint} in {}", self.case))
    }

    /// Tables written at the checkpoint, sorted.
    pub fn written(&self, checkpoint: &str) -> Vec<String> {
        let r = self.row(checkpoint);
        let mut out: Vec<String> = self
            .tables
            .iter()
            .zip(&self.cells[r])
            .filter(|(_, c)| *c == checkpoint)
            .map(|(t, _)| t.clone())
            .collect();
        out.sort();
        out
    }

    /// One table as it stood at a checkpoint, from the saved version then current.
    pub fn table(&self, checkpoint: &str, table: &str) -> parquet::Frame {
        let r = self.row(checkpoint);
        let t = self
            .tables
            .iter()
            .position(|n| n == table)
            .unwrap_or_else(|| panic!("no table {table} in checkpoints"));
        let saved = &self.cells[r][t];
        assert!(!saved.is_empty(), "{table} does not exist at {checkpoint}");
        parquet::read(&format!(
            "{}/{table}/{saved}.parquet",
            pipeline_dir(&self.case)
        ))
    }

    /// Every table current at a checkpoint, as model tables.
    pub fn tables_at(&self, checkpoint: &str) -> Vec<Table> {
        let r = self.row(checkpoint);
        self.tables
            .iter()
            .zip(&self.cells[r])
            .filter(|(_, c)| !c.is_empty())
            .map(|(t, _)| reference_table(self.table(checkpoint, t), t))
            .collect()
    }
}

/// A checkpoint frame as a model table, with its index column as the index.
pub fn reference_table(f: parquet::Frame, table: &str) -> Table {
    let ix = index_name(table);
    if !f.has(ix) && f.is_empty() {
        // An empty table whose index pandas kept only in its metadata (an
        // empty RangeIndex, as joint_tour_participation's add_null_results
        // writes it).
        let mut t = Table::new(table, ix, Vec::new());
        for (n, c) in f.names.iter().zip(&f.columns) {
            t.set(n, c.clone()).expect("empty column");
        }
        return t;
    }
    assert_eq!(
        f.names.last().map(String::as_str),
        Some(ix),
        "{table}: expected the index column {ix} last"
    );
    f.into_table(table, ix)
}

/// Comparison totals across tables. Structure (table set, index name,
/// index values, column names and order, dtypes) and discrete values must
/// match exactly; floats must be within `ACTIVITYSIM_FLOAT`.
#[derive(Default)]
pub struct Totals {
    pub tables: usize,
    /// Every check: structural items plus values.
    pub checks: usize,
    /// Table cells compared (index values included).
    pub values: usize,
    pub float_values: usize,
    pub failures: usize,
    pub max_abs: f64,
    pub max_rel: f64,
    pub first_failure: Option<(usize, String, String)>,
    pub problems: Vec<String>,
    /// Compare values only in [`Totals::same_table`]: not whether a number
    /// column is integer or float or how wide, nor the order of a
    /// categorical's categories, which pandas sets from the data of the
    /// whole run (for example whether it has any joint tour or subtour).
    pub values_only: bool,
}

impl Totals {
    fn fail(&mut self, what: String, actual: String, expected: String) {
        self.failures += 1;
        if self.problems.len() < 20 {
            self.problems
                .push(format!("{what}: ours {actual}, reference {expected}"));
        }
        if self.first_failure.is_none() {
            self.first_failure = Some((self.checks, format!("{what}: {actual}"), expected));
        }
    }

    fn check<T: PartialEq + std::fmt::Debug>(&mut self, what: impl Fn() -> String, a: T, e: T) {
        self.checks += 1;
        if a != e {
            self.fail(what(), format!("{a:?}"), format!("{e:?}"));
        }
    }

    /// Compare the set of tables written at a checkpoint.
    pub fn table_set(&mut self, ours: &[String], reference: &[String]) {
        let mut a = ours.to_vec();
        a.sort();
        self.check(
            || "tables written at the checkpoint".into(),
            a,
            reference.to_vec(),
        );
    }

    /// Compare one table with the reference frame.
    pub fn table(&mut self, ours: Option<&Table>, reference: &parquet::Frame, name: &str) {
        self.tables += 1;
        let Some(t) = ours else {
            self.checks += 1;
            self.fail(format!("table {name}"), "missing".into(), "present".into());
            return;
        };
        let ix = index_name(name);
        self.check(|| format!("{name} index name"), t.index_name(), ix);
        let ref_index = if !reference.has(ix) && reference.is_empty() {
            // See reference_table: an empty RangeIndex has no column.
            Vec::new()
        } else {
            reference.i64(ix)
        };
        self.check(|| format!("{name} row count"), t.len(), ref_index.len());
        if t.len() == ref_index.len() {
            for (r, (a, e)) in t.index().iter().zip(&ref_index).enumerate() {
                self.values += 1;
                self.checks += 1;
                if a != e {
                    self.fail(
                        format!("{name} index at row {r}"),
                        a.to_string(),
                        e.to_string(),
                    );
                }
            }
        } else {
            return;
        }
        let ref_cols: Vec<String> = reference
            .names
            .iter()
            .filter(|n| n.as_str() != ix && !n.starts_with("__index"))
            .cloned()
            .collect();
        self.check(
            || format!("{name} columns"),
            t.column_names().to_vec(),
            ref_cols.clone(),
        );
        for c in &ref_cols {
            let Ok(mine) = t.column(c) else {
                self.checks += 1;
                self.fail(format!("{name}.{c}"), "missing".into(), "present".into());
                continue;
            };
            let theirs = reference.column(c);
            self.check(|| format!("{name}.{c} dtype"), mine.dtype(), theirs.dtype());
            self.column(name, c, t.index(), mine, theirs);
        }
    }

    /// Compare one table with a reference table that is already a model
    /// table (for example some rows of a checkpoint table): index name and
    /// values, column names and order, dtypes, and every value.
    pub fn same_table(&mut self, ours: &Table, theirs: &Table, name: &str) {
        self.tables += 1;
        self.check(
            || format!("{name} index name"),
            ours.index_name(),
            theirs.index_name(),
        );
        self.check(|| format!("{name} row count"), ours.len(), theirs.len());
        if ours.len() != theirs.len() {
            return;
        }
        for (r, (a, e)) in ours.index().iter().zip(theirs.index()).enumerate() {
            self.values += 1;
            self.checks += 1;
            if a != e {
                self.fail(
                    format!("{name} index at row {r}"),
                    a.to_string(),
                    e.to_string(),
                );
            }
        }
        if ours.index() != theirs.index() {
            return;
        }
        self.check(
            || format!("{name} columns"),
            ours.column_names().to_vec(),
            theirs.column_names().to_vec(),
        );
        for c in theirs.column_names() {
            let Ok(mine) = ours.column(c) else {
                self.checks += 1;
                self.fail(format!("{name}.{c}"), "missing".into(), "present".into());
                continue;
            };
            let reference = theirs.column(c).expect("listed");
            if !self.values_only {
                self.check(
                    || format!("{name}.{c} dtype"),
                    mine.dtype(),
                    reference.dtype(),
                );
            }
            self.column(name, c, ours.index(), mine, reference);
        }
    }

    fn column(&mut self, table: &str, col: &str, ids: &[i64], a: &Column, e: &Column) {
        let n = a.len();
        // With `values_only`, a whole-number column that is int64 on one side
        // and float64 on the other is compared as numbers.
        let mixed = self.values_only
            && (a.dtype().is_float() || e.dtype().is_float())
            && a.to_f64().is_some()
            && e.to_f64().is_some();
        if (a.dtype().is_float() && e.dtype().is_float()) || mixed {
            let (x, y) = (a.to_f64().unwrap(), e.to_f64().unwrap());
            let cmp = tm_parity::compare_f64(&x, &y, tolerances::ACTIVITYSIM_FLOAT);
            self.values += n;
            self.float_values += n;
            self.checks += n;
            self.max_abs = self.max_abs.max(cmp.max_abs_err);
            self.max_rel = self.max_rel.max(cmp.max_rel_err);
            if cmp.failures > 0 {
                let (i, av, ev) = cmp.first_failure.unwrap();
                self.failures += cmp.failures - 1;
                self.fail(
                    format!(
                        "{table}.{col} at id {} ({} values outside)",
                        ids[i], cmp.failures
                    ),
                    av,
                    ev,
                );
            }
            return;
        }
        match (a, e) {
            (Column::Str(_), _)
            | (Column::Cat { .. }, _)
            | (_, Column::Str(_))
            | (_, Column::Cat { .. }) => {
                if let (Column::Cat { categories: ca, .. }, Column::Cat { categories: ce, .. }) =
                    (a, e)
                    && !self.values_only
                {
                    self.check(|| format!("{table}.{col} categories"), ca, ce);
                }
                let la = labels(a);
                let le = labels(e);
                for i in 0..n {
                    self.values += 1;
                    self.checks += 1;
                    if la[i] != le[i] {
                        self.fail(
                            format!("{table}.{col} at id {}", ids[i]),
                            format!("{:?}", la[i]),
                            format!("{:?}", le[i]),
                        );
                    }
                }
            }
            _ => {
                let (Some(x), Some(y)) = (a.to_i64(), e.to_i64()) else {
                    self.checks += 1;
                    self.fail(
                        format!("{table}.{col} values"),
                        a.dtype().to_string(),
                        e.dtype().to_string(),
                    );
                    return;
                };
                for i in 0..n {
                    self.values += 1;
                    self.checks += 1;
                    if x[i] != y[i] {
                        self.fail(
                            format!("{table}.{col} at id {}", ids[i]),
                            x[i].to_string(),
                            y[i].to_string(),
                        );
                    }
                }
            }
        }
    }

    pub fn comparison(&self) -> Comparison {
        Comparison {
            criterion: "exact for tables, index, columns, dtypes, integers, booleans, strings, and categories; floats within 1e-8 + 1e-6 x reference".to_string(),
            count: self.checks,
            failures: self.failures,
            max_abs_err: self.max_abs,
            max_rel_err: self.max_rel,
            first_failure: self.first_failure.clone(),
        }
    }

    pub fn note(&self) -> String {
        format!(
            "{} tables, {} values ({} float), {} checks in all",
            self.tables, self.values, self.float_values, self.checks
        )
    }
}

fn labels(c: &Column) -> Vec<Option<String>> {
    match c {
        Column::Str(v) => v.clone(),
        Column::Cat {
            codes, categories, ..
        } => codes
            .iter()
            .map(|&k| (k >= 0).then(|| categories[k as usize].clone()))
            .collect(),
        other => (0..other.len())
            .map(|_| Some(format!("<{}>", other.dtype())))
            .collect(),
    }
}

/// Compare what the pipeline wrote at its last checkpoint with the
/// reference checkpoint of the same name.
pub fn compare_checkpoint(p: &Pipeline, reference: &ReferenceCheckpoints, step: &str) -> Totals {
    let mut totals = Totals::default();
    let last = p.last_checkpoint().expect("a checkpoint");
    assert_eq!(last.name, step);
    let written = reference.written(step);
    totals.table_set(&last.tables, &written);
    for t in &written {
        let theirs = reference.table(step, t);
        totals.table(p.table(t).ok(), &theirs, t);
    }
    totals
}

/// Record a step comparison in the ledger (and fail the test if it failed).
pub fn record(step: &str, case: &str, mode: &str, totals: &Totals) {
    if totals.failures > 0 {
        eprintln!("{step} / {case} / {mode}: first problems:");
        for pr in &totals.problems {
            eprintln!("  {pr}");
        }
    }
    eprintln!(
        "{step} / {case} / {mode}: {} failures; {}; worst float abs {:e} rel {:e}",
        totals.failures,
        totals.note(),
        totals.max_abs,
        totals.max_rel
    );
    tm_parity::ledger::check(
        ASIM,
        &format!("Model step: {step}"),
        &format!("{case}, {mode}"),
        &totals.comparison(),
        &totals.note(),
    );
}

/// The checkpoint the reference ran before `step`.
pub fn checkpoint_before(reference: &ReferenceCheckpoints, step: &str) -> String {
    let i = reference
        .names
        .iter()
        .position(|n| n == step)
        .unwrap_or_else(|| panic!("no checkpoint {step}"));
    assert!(i > 0, "{step} is the first checkpoint");
    reference.names[i - 1].clone()
}

/// Whether a dtype is one the comparison treats as float.
pub fn is_float(t: DType) -> bool {
    t.is_float()
}

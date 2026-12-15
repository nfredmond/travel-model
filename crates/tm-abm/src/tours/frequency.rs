//! Tours from tour frequency choices (`abm/models/util/tour_frequency.py`).
//!
//! Every tour frequency model chooses, per person (household for joint
//! tours, parent work tour for at-work subtours), an alternative that says
//! how many tours of each type to make. These functions turn the choices
//! into tour rows the way upstream does, because the row order, the
//! numbering, and the dtypes all reach the checkpoint tables and the tour
//! IDs that seed random streams:
//!
//! - [`create_tours`]: one row per tour from a table of counts, numbered
//!   within type and within parent (`tour_frequency.py:19-122`).
//! - [`process_tours`]: counts looked up from the chosen alternatives
//!   (`:125-185`).
//! - [`process_mandatory_tours`], [`process_non_mandatory_tours`],
//!   [`process_atwork_subtours`], [`process_joint_tours`]: the per-family
//!   columns and stable tour IDs (`:188-489`).
//! - [`create_joint_tours`] and [`process_joint_tours_frequency_composition`]:
//!   the joint tour frequency and composition variant (`:492-795`).

use std::collections::HashMap;

use tm_core::table::{Column, Table};

use crate::error::{Error, Result, bail};
use crate::pandas_csv::CsvColumn;
use crate::pipeline::Pipeline;
use crate::tours::canonical_ids::{TourIndexKind, set_tour_index};
use crate::tours::table::{
    infer_categorical, labels, merge_on_right_index, reindex_column, to_categorical,
};
use crate::yaml::Value;

/// The categories of `tour_category` (`tour_frequency.py:104-106`).
pub const TOUR_CATEGORIES: [&str; 4] = ["mandatory", "joint", "non_mandatory", "atwork"];

/// An alternative's label: the `alt` column's value, or the row number when
/// the alternatives file has no index column.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AltLabel {
    Str(String),
    Int(i64),
}

/// A tour frequency alternatives file (`simulate.read_model_alts`,
/// `core/simulate.py:111-131`): one label per alternative and integer
/// columns (tour counts, or purpose and composition codes).
#[derive(Clone, Debug, PartialEq)]
pub struct FrequencyAlts {
    pub labels: Vec<AltLabel>,
    pub columns: Vec<String>,
    /// `values[alt][column]`
    pub values: Vec<Vec<i64>>,
}

impl FrequencyAlts {
    /// `read_model_alts(state, file_name, set_index)`. A column named `Alt`
    /// is renamed `alt` when an index is set (`core/simulate.py:115-127`).
    /// Every other column must be integer, because `create_tours` repeats
    /// rows by these counts.
    pub fn read(p: &Pipeline, file_name: &str, set_index: Option<&str>) -> Result<FrequencyAlts> {
        let mut f = p.config().csv(file_name)?;
        if set_index.is_some() {
            for n in f.names.iter_mut() {
                if n == "Alt" {
                    *n = "alt".to_string();
                }
            }
        }
        let n = f.len();
        let labels: Vec<AltLabel> = match set_index {
            Some(ix) => {
                let Some(pos) = f.position(ix) else {
                    bail!("{file_name} has no '{ix}' column to index by");
                };
                let col = f.columns.remove(pos);
                f.names.remove(pos);
                match col {
                    CsvColumn::Str(v) => v
                        .into_iter()
                        .map(|s| match s {
                            Some(s) => Ok(AltLabel::Str(s)),
                            None => bail!("{file_name}: an alternative has no label"),
                        })
                        .collect::<Result<_>>()?,
                    CsvColumn::Int(v) => v.into_iter().map(AltLabel::Int).collect(),
                    other => bail!(
                        "{file_name}: index column '{ix}' is {}, not text or integer",
                        other.dtype_name()
                    ),
                }
            }
            None => (0..n as i64).map(AltLabel::Int).collect(),
        };
        let mut values = vec![Vec::with_capacity(f.names.len()); n];
        for (name, col) in f.names.iter().zip(&f.columns) {
            let CsvColumn::Int(v) = col else {
                bail!(
                    "{file_name}: column '{name}' is {}, not integer",
                    col.dtype_name()
                );
            };
            for (r, x) in v.iter().enumerate() {
                values[r].push(*x);
            }
        }
        Ok(FrequencyAlts {
            labels,
            columns: f.names,
            values,
        })
    }

    /// The row of an alternative (`alts.loc[label]`).
    pub fn row(&self, label: &AltLabel) -> Option<usize> {
        self.labels.iter().position(|l| l == label)
    }

    /// The alternatives chosen for each parent as a counts table
    /// (`tour_frequency_alts.loc[tour_frequency]` with the parents as index,
    /// `tour_frequency.py:171-174`).
    pub fn counts_for(&self, parent_ids: &[i64], choices: &[AltLabel]) -> Result<TourCounts> {
        if parent_ids.len() != choices.len() {
            bail!("one choice per parent is needed");
        }
        let mut counts = Vec::with_capacity(parent_ids.len() * self.columns.len());
        for c in choices {
            let Some(r) = self.row(c) else {
                bail!("alternative {c:?} is not in the alternatives (upstream raises KeyError)");
            };
            counts.extend_from_slice(&self.values[r]);
        }
        Ok(TourCounts {
            parent_ids: parent_ids.to_vec(),
            tour_types: self.columns.clone(),
            counts,
        })
    }
}

/// How many tours of each type each parent makes: one row per parent, one
/// column per tour type, in the alternatives file's column order.
#[derive(Clone, Debug, PartialEq)]
pub struct TourCounts {
    pub parent_ids: Vec<i64>,
    pub tour_types: Vec<String>,
    /// Row-major `parents x tour_types`.
    pub counts: Vec<i64>,
}

/// `cumcount() + 1` and the group size for each row, grouping rows by `key`
/// in row order (`groupby(...).cumcount()`, ascending and descending).
fn number_within<K: std::hash::Hash + Eq + Clone>(keys: &[K]) -> (Vec<i64>, Vec<i64>) {
    let mut seen: HashMap<K, i64> = HashMap::new();
    let mut num = Vec::with_capacity(keys.len());
    for k in keys {
        let c = seen.entry(k.clone()).or_insert(0);
        *c += 1;
        num.push(*c);
    }
    let count = keys.iter().map(|k| seen[k]).collect();
    (num, count)
}

/// `tours["tour_category"] = category` then the categorical cast
/// (`tour_frequency.py:103-107`).
fn tour_category_column(tour_category: &str, n: usize) -> Column {
    let cats: Vec<String> = TOUR_CATEGORIES.iter().map(|s| s.to_string()).collect();
    let code = cats
        .iter()
        .position(|c| c == tour_category)
        .map_or(-1, |p| p as i32);
    Column::Cat {
        codes: vec![code; n],
        categories: cats,
        ordered: false,
    }
}

/// `astype("int8")` of int64 counts (NumPy wraps out-of-range values).
fn int8(v: &[i64]) -> Column {
    Column::I8(v.iter().map(|&x| x as i8).collect())
}

/// `create_tours(tour_counts, tour_category, parent_col)`
/// (`tour_frequency.py:19-122`).
///
/// The counts are stacked row by row in column order (`:60`), each row is
/// repeated by its count (`np.repeat`, `:79`), and the tours are numbered
/// in that order: `tour_type_num` within parent and type, `tour_num` within
/// parent (`cumcount`, `:81-89`). The result has a fresh 0-based index
/// (`:113`) and the columns `<parent_col>`, `tour_type` (strings),
/// `tour_type_count`, `tour_type_num`, `tour_num`, `tour_count`,
/// `tour_category` (categorical), and `number_of_participants` (1), the
/// counts narrowed to int8 (`:116-120`).
pub fn create_tours(counts: &TourCounts, tour_category: &str, parent_col: &str) -> Result<Table> {
    let k = counts.tour_types.len();
    if counts.counts.len() != counts.parent_ids.len() * k {
        bail!("tour counts do not fill the parents x tour types table");
    }
    let mut parent = Vec::new();
    let mut tour_type = Vec::new();
    for (i, &pid) in counts.parent_ids.iter().enumerate() {
        for j in 0..k {
            let c = counts.counts[i * k + j];
            if c < 0 {
                bail!("negative tour count {c} (np.repeat raises)");
            }
            for _ in 0..c {
                parent.push(pid);
                tour_type.push(j);
            }
        }
    }
    let n = parent.len();
    // tour_frequency.py:81-85
    let pairs: Vec<(i64, usize)> = parent
        .iter()
        .copied()
        .zip(tour_type.iter().copied())
        .collect();
    let (tour_type_num, tour_type_count) = number_within(&pairs);
    // tour_frequency.py:87-89
    let (tour_num, tour_count) = number_within(&parent);
    let mut t = Table::new("tours", "", (0..n as i64).collect());
    t.set(parent_col, Column::I64(parent))?;
    t.set(
        "tour_type",
        Column::Str(
            tour_type
                .iter()
                .map(|&j| Some(counts.tour_types[j].clone()))
                .collect(),
        ),
    )?;
    t.set("tour_type_count", int8(&tour_type_count))?;
    t.set("tour_type_num", int8(&tour_type_num))?;
    t.set("tour_num", int8(&tour_num))?;
    t.set("tour_count", int8(&tour_count))?;
    t.set("tour_category", tour_category_column(tour_category, n))?;
    t.set("number_of_participants", Column::I8(vec![1; n]))?;
    Ok(t)
}

/// `process_tours(tour_frequency, tour_frequency_alts, tour_category,
/// parent_col)` (`tour_frequency.py:125-185`): the counts of each parent's
/// chosen alternative, then [`create_tours`].
pub fn process_tours(
    parent_ids: &[i64],
    choices: &[AltLabel],
    alts: &FrequencyAlts,
    tour_category: &str,
    parent_col: &str,
) -> Result<Table> {
    let counts = alts.counts_for(parent_ids, choices)?;
    create_tours(&counts, tour_category, parent_col)
}

/// A frequency column's non-missing choices as alternative labels
/// (`series.dropna()`), with the parent IDs they belong to.
pub fn frequency_choices(t: &Table, column: &str) -> Result<(Vec<i64>, Vec<AltLabel>)> {
    let col = t.column(column)?;
    let mut ids = Vec::new();
    let mut out = Vec::new();
    match col {
        Column::Str(_) | Column::Cat { .. } => {
            for (i, l) in labels(col, column)?.into_iter().enumerate() {
                if let Some(l) = l {
                    ids.push(t.index()[i]);
                    out.push(AltLabel::Str(l));
                }
            }
        }
        c => match c.to_i64() {
            Some(v) => {
                ids = t.index().to_vec();
                out = v.into_iter().map(AltLabel::Int).collect();
            }
            None => {
                let v = c
                    .to_f64()
                    .ok_or_else(|| Error::new(format!("{column} is not a choice column")))?;
                for (i, x) in v.into_iter().enumerate() {
                    if !x.is_nan() {
                        ids.push(t.index()[i]);
                        out.push(AltLabel::Int(x as i64));
                    }
                }
            }
        },
    }
    Ok((ids, out))
}

/// `col_a.where(cond, col_b)` with the common dtype of the two columns.
fn where_columns(cond: &[bool], a: &Column, b: &Column) -> Result<Column> {
    let t = if a.dtype() == b.dtype() {
        a.dtype()
    } else {
        tm_expr::dtype::promote(a.dtype(), b.dtype()).map_err(|e| Error::new(e.message))?
    };
    tm_expr::array::select(cond, a, b, t).map_err(|e| Error::new(e.message))
}

/// `process_mandatory_tours(state, persons, mandatory_tour_frequency_alts)`
/// (`tour_frequency.py:188-277`).
///
/// `persons` holds the choosers with their `mandatory_tour_frequency` and
/// `is_worker`, `school_zone_id`, `workplace_zone_id`, `home_zone_id`, and
/// `household_id` (`:218-225`). For a non-worker who makes a work and a
/// school tour, the school tour is made first (`:243-249`). Work tours go to
/// the workplace and school tours to the school (`:252-254`); every tour
/// starts at home (`:256`).
pub fn process_mandatory_tours(
    p: &Pipeline,
    persons: &Table,
    alts: &FrequencyAlts,
) -> Result<Table> {
    let mut tours = mandatory_tours_without_index(persons, alts)?;
    // tour_frequency.py:261
    set_tour_index(p, &mut tours, TourIndexKind::default())?;
    Ok(tours)
}

/// [`process_mandatory_tours`] up to the stable tour IDs
/// (`tour_frequency.py:218-258`): the tours still have the 0-based index
/// `create_tours` gives them.
pub fn mandatory_tours_without_index(persons: &Table, alts: &FrequencyAlts) -> Result<Table> {
    for c in [
        "mandatory_tour_frequency",
        "is_worker",
        "school_zone_id",
        "workplace_zone_id",
        "home_zone_id",
        "household_id",
    ] {
        if !persons.has(c) {
            bail!("persons need a '{c}' column for mandatory tours");
        }
    }
    let mtf = labels(
        persons.column("mandatory_tour_frequency")?,
        "mandatory_tour_frequency",
    )?;
    // tour_frequency.py:226
    if mtf.iter().any(Option::is_none) {
        bail!("mandatory_tour_frequency has missing values");
    }
    let (ids, choices) = frequency_choices(persons, "mandatory_tour_frequency")?;
    let mut tours = process_tours(&ids, &choices, alts, "mandatory", "person_id")?;

    // tour_frequency.py:234-239: an inner merge with the chosen persons.
    let mut person_cols = Table::new("persons", persons.index_name(), persons.index().to_vec());
    for c in [
        "mandatory_tour_frequency",
        "is_worker",
        "school_zone_id",
        "workplace_zone_id",
        "home_zone_id",
        "household_id",
    ] {
        person_cols.set(c, persons.column(c)?.clone())?;
    }
    let mut left = Table::new("tours", "", tours.index().to_vec());
    left.set("person_id", tours.column("person_id")?.clone())?;
    left.set("tour_type", tours.column("tour_type")?.clone())?;
    let merged = merge_on_right_index(&left, "person_id", &person_cols, ("_x", "_y"))?;
    if merged.len() != tours.len() {
        bail!("some mandatory tours have no person among the choosers");
    }
    let m_mtf = labels(merged.column("mandatory_tour_frequency")?, "mtf")?;
    let is_worker = match merged.column("is_worker")? {
        Column::Bool(v) => v.clone(),
        other => bail!("persons.is_worker is {}, not bool", other.dtype()),
    };
    let tour_type = labels(merged.column("tour_type")?, "tour_type")?;
    // tour_frequency.py:243-249
    let Some(tour_num) = tours.column("tour_num")?.to_i64() else {
        bail!("tour_num is not integer");
    };
    let swapped: Vec<i8> = (0..tours.len())
        .map(|i| {
            let student = m_mtf[i].as_deref() == Some("work_and_school") && !is_worker[i];
            // 3 - int8 stays int8 (NEP 50)
            if student {
                (3 - tour_num[i]) as i8
            } else {
                tour_num[i] as i8
            }
        })
        .collect();
    tours.set("tour_num", Column::I8(swapped))?;
    // tour_frequency.py:252-254
    let is_work: Vec<bool> = tour_type
        .iter()
        .map(|t| t.as_deref() == Some("work"))
        .collect();
    let destination = where_columns(
        &is_work,
        merged.column("workplace_zone_id")?,
        merged.column("school_zone_id")?,
    )?;
    tours.set("destination", destination)?;
    // tour_frequency.py:256-258
    tours.set("origin", merged.column("home_zone_id")?.clone())?;
    tours.set("household_id", merged.column("household_id")?.clone())?;
    Ok(tours)
}

/// `process_non_mandatory_tours(state, persons, tour_counts)`
/// (`tour_frequency.py:280-330`): tours from counts per person, with the
/// household and home zone of the person (`:310-311`).
pub fn process_non_mandatory_tours(
    p: &Pipeline,
    persons: &Table,
    tour_counts: &TourCounts,
) -> Result<Table> {
    let mut tours = create_tours(tour_counts, "non_mandatory", "person_id")?;
    let Some(pid) = tours.column("person_id")?.to_i64() else {
        bail!("person_id is not integer");
    };
    tours.set(
        "household_id",
        reindex_column(persons, "household_id", &pid)?,
    )?;
    tours.set("origin", reindex_column(persons, "home_zone_id", &pid)?)?;
    set_tour_index(p, &mut tours, TourIndexKind::default())?;
    Ok(tours)
}

/// `process_atwork_subtours(state, work_tours, atwork_subtour_frequency_alts)`
/// (`tour_frequency.py:333-421`).
///
/// `work_tours` is indexed by tour ID and has `person_id`, `household_id`,
/// `tour_num`, `destination`, and `atwork_subtour_frequency` (missing
/// choices are dropped, `:375`). Subtours get the parent's person and
/// household, start at the parent's destination (`:396-400`), and are
/// numbered with the parent's `tour_num` (`:403`).
pub fn process_atwork_subtours(
    p: &Pipeline,
    work_tours: &Table,
    alts: &FrequencyAlts,
) -> Result<Table> {
    let parent_col = "parent_tour_id";
    let (ids, choices) = frequency_choices(work_tours, "atwork_subtour_frequency")?;
    let tours = process_tours(&ids, &choices, alts, "atwork", parent_col)?;
    // tour_frequency.py:396-399
    let mut parents = Table::new(
        "work_tours",
        work_tours.index_name(),
        work_tours.index().to_vec(),
    );
    parents.set("person_id", work_tours.column("person_id")?.clone())?;
    parents.set("household_id", work_tours.column("household_id")?.clone())?;
    parents.set("parent_tour_num", work_tours.column("tour_num")?.clone())?;
    parents.set("origin", work_tours.column("destination")?.clone())?;
    // tour_frequency.py:400
    let mut tours = merge_on_right_index(&tours, parent_col, &parents, ("_x", "_y"))?;
    set_tour_index(
        p,
        &mut tours,
        TourIndexKind {
            parent_tour_num_col: Some("parent_tour_num"),
            ..Default::default()
        },
    )?;
    // tour_frequency.py:419
    tours.drop("parent_tour_num")?;
    Ok(tours)
}

/// `process_joint_tours(state, joint_tour_frequency, joint_tour_frequency_alts,
/// point_persons)` (`tour_frequency.py:424-489`): tours per household, each
/// given the household's point person and home zone so it can get a stable
/// joint tour ID (`:468-473`). `point_persons` is indexed by household and
/// has `person_id` and `home_zone_id`.
pub fn process_joint_tours(
    p: &Pipeline,
    household_ids: &[i64],
    choices: &[AltLabel],
    alts: &FrequencyAlts,
    point_persons: &Table,
) -> Result<Table> {
    let mut tours = process_tours(household_ids, choices, alts, "joint", "household_id")?;
    add_point_person(&mut tours, point_persons)?;
    set_tour_index(
        p,
        &mut tours,
        TourIndexKind {
            is_joint: true,
            ..Default::default()
        },
    )?;
    Ok(tours)
}

/// `tours["person_id"]` and `tours["origin"]` from the point persons
/// (`tour_frequency.py:469-470`, `:538-539`).
fn add_point_person(tours: &mut Table, point_persons: &Table) -> Result<()> {
    // tour_frequency.py:466
    if point_persons.index_name() != "household_id" {
        bail!("point_persons must be indexed by household_id");
    }
    let Some(hh) = tours.column("household_id")?.to_i64() else {
        bail!("household_id is not integer");
    };
    tours.set(
        "person_id",
        reindex_column(point_persons, "person_id", &hh)?,
    )?;
    tours.set(
        "origin",
        reindex_column(point_persons, "home_zone_id", &hh)?,
    )?;
    Ok(())
}

/// Codes and the names they stand for, in settings order.
pub type CodeMap = Vec<(i64, String)>;

/// `ALTS_TABLE_STRUCTURE` of `joint_tour_frequency_composition.yaml`
/// (`tour_frequency.py:630-645`): which alternative columns hold purpose
/// codes and composition codes, and what each code means.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JointTourAltsStructure {
    pub purpose_map: Vec<(i64, String)>,
    pub purpose_columns: Vec<String>,
    pub composition_map: Vec<(i64, String)>,
    pub composition_columns: Vec<String>,
}

impl JointTourAltsStructure {
    /// Read `ALTS_TABLE_STRUCTURE` from model settings (empty when absent,
    /// as the pydantic defaults).
    pub fn from_settings(s: &crate::config::ModelSettings) -> Result<JointTourAltsStructure> {
        let Some(v) = s.get("ALTS_TABLE_STRUCTURE").filter(|v| !v.is_null()) else {
            return Ok(JointTourAltsStructure::default());
        };
        let Some(m) = v.as_map() else {
            bail!("ALTS_TABLE_STRUCTURE must be a mapping");
        };
        let part = |key: &str| -> Result<(CodeMap, Vec<String>)> {
            let Some(p) = m.get(key).filter(|v| !v.is_null()) else {
                return Ok((Vec::new(), Vec::new()));
            };
            let Some(pm) = p.as_map() else {
                bail!("ALTS_TABLE_STRUCTURE.{key} must be a mapping");
            };
            let mut map = Vec::new();
            if let Some(vm) = pm.get("VALUE_MAP").and_then(Value::as_map) {
                for (k, v) in vm.iter() {
                    match (k, v) {
                        (Value::Int(k), Value::Str(v)) => map.push((*k, v.clone())),
                        _ => {
                            bail!("ALTS_TABLE_STRUCTURE.{key}.VALUE_MAP must map integers to names")
                        }
                    }
                }
            }
            let mut cols = Vec::new();
            if let Some(Value::Seq(items)) = pm.get("COLUMNS") {
                for i in items {
                    match i.as_str() {
                        Some(s) => cols.push(s.to_string()),
                        None => bail!("ALTS_TABLE_STRUCTURE.{key}.COLUMNS must be names"),
                    }
                }
            }
            Ok((map, cols))
        };
        let (purpose_map, purpose_columns) = part("PURPOSE")?;
        let (composition_map, composition_columns) = part("COMPOSITION")?;
        Ok(JointTourAltsStructure {
            purpose_map,
            purpose_columns,
            composition_map,
            composition_columns,
        })
    }
}

/// `tour_counts[columns].stack()`: (row, column) values in row-major order.
fn stack(counts: &TourCounts, columns: &[String]) -> Result<Vec<(usize, i64)>> {
    let k = counts.tour_types.len();
    let pos: Vec<usize> = columns
        .iter()
        .map(|c| {
            counts
                .tour_types
                .iter()
                .position(|t| t == c)
                .ok_or_else(|| Error::new(format!("alternatives have no column '{c}'")))
        })
        .collect::<Result<_>>()?;
    let mut out = Vec::with_capacity(counts.parent_ids.len() * pos.len());
    for i in 0..counts.parent_ids.len() {
        for &j in &pos {
            out.push((i, counts.counts[i * k + j]));
        }
    }
    Ok(out)
}

/// `create_joint_tours(state, tour_counts, tour_category, parent_col)`
/// (`tour_frequency.py:649-795`) with the alternatives structure given.
///
/// Purpose codes and composition codes are stacked separately and numbered
/// 1, 2, ... (`tour_id_temp`, `:709-730`), paired by parent and number
/// (`:749-751`), and rows whose purpose code has no name are dropped
/// (`:753`). The result has the columns `<parent_col>`, `tour_id_temp`,
/// `tour_type` (categorical over the names that occur, sorted, `:793`),
/// `composition` (categorical: adults, children, mixed), the numbering
/// columns, `tour_category`, and `number_of_participants`.
pub fn create_joint_tours(
    counts: &TourCounts,
    structure: &JointTourAltsStructure,
    tour_category: &str,
    parent_col: &str,
) -> Result<Table> {
    // tour_frequency.py:774
    if !TOUR_CATEGORIES.contains(&tour_category) {
        bail!("tour category '{tour_category}' is not one of {TOUR_CATEGORIES:?}");
    }
    let name = |map: &[(i64, String)], v: i64| -> Option<String> {
        map.iter().find(|(k, _)| *k == v).map(|(_, s)| s.clone())
    };
    let purp = stack(counts, &structure.purpose_columns)?;
    let comp = stack(counts, &structure.composition_columns)?;
    let comp_cats: Vec<String> = ["adults", "children", "mixed"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut parent = Vec::new();
    let mut temp = Vec::new();
    let mut tour_type: Vec<Option<String>> = Vec::new();
    let mut composition: Vec<Option<String>> = Vec::new();
    for (k, &(row, code)) in purp.iter().enumerate() {
        // tour_frequency.py:712, :753: unmapped purposes are dropped
        let Some(tt) = name(&structure.purpose_map, code) else {
            continue;
        };
        // tour_frequency.py:749-751: left merge on (parent, tour_id_temp)
        let c = comp
            .get(k)
            .filter(|(r, _)| counts.parent_ids[*r] == counts.parent_ids[row])
            .and_then(|&(_, v)| name(&structure.composition_map, v))
            .filter(|s| comp_cats.contains(s));
        parent.push(counts.parent_ids[row]);
        temp.push(k as i64 + 1);
        tour_type.push(Some(tt));
        composition.push(c);
    }
    let n = parent.len();
    let pairs: Vec<(i64, String)> = parent
        .iter()
        .copied()
        .zip(tour_type.iter().map(|t| t.clone().unwrap_or_default()))
        .collect();
    let (tour_type_num, tour_type_count) = number_within(&pairs);
    let (tour_num, tour_count) = number_within(&parent);
    let mut t = Table::new("tours", "", (0..n as i64).collect());
    t.set(parent_col, Column::I64(parent))?;
    t.set("tour_id_temp", Column::I64(temp))?;
    // tour_frequency.py:793 converts at the end; the column keeps its place.
    t.set("tour_type", infer_categorical(&tour_type))?;
    t.set(
        "composition",
        to_categorical(&Column::Str(composition), &comp_cats, "composition")?,
    )?;
    t.set("tour_type_num", int8(&tour_type_num))?;
    t.set("tour_type_count", int8(&tour_type_count))?;
    t.set("tour_num", int8(&tour_num))?;
    t.set("tour_count", int8(&tour_count))?;
    t.set("tour_category", tour_category_column(tour_category, n))?;
    t.set("number_of_participants", Column::I8(vec![1; n]))?;
    Ok(t)
}

/// `process_joint_tours_frequency_composition(...)`
/// (`tour_frequency.py:492-558`, with `process_tours_frequency_composition`
/// at `:561-627`).
pub fn process_joint_tours_frequency_composition(
    p: &Pipeline,
    household_ids: &[i64],
    choices: &[AltLabel],
    alts: &FrequencyAlts,
    structure: &JointTourAltsStructure,
    point_persons: &Table,
) -> Result<Table> {
    let counts = alts.counts_for(household_ids, choices)?;
    let mut tours = create_joint_tours(&counts, structure, "joint", "household_id")?;
    add_point_person(&mut tours, point_persons)?;
    set_tour_index(
        p,
        &mut tours,
        TourIndexKind {
            is_joint: true,
            ..Default::default()
        },
    )?;
    Ok(tours)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(parents: Vec<i64>, types: &[&str], c: Vec<i64>) -> TourCounts {
        TourCounts {
            parent_ids: parents,
            tour_types: types.iter().map(|s| s.to_string()).collect(),
            counts: c,
        }
    }

    /// The example in upstream's docstring (`tour_frequency.py:91-97`):
    /// parent 2588676 makes two alt1 tours, one alt2, one alt3.
    #[test]
    fn create_tours_numbers_like_upstream() {
        let c = counts(
            vec![2588676, 2588677],
            &["alt1", "alt2", "alt3"],
            vec![2, 1, 1, 1, 1, 0],
        );
        let t = create_tours(&c, "non_mandatory", "person_id").unwrap();
        assert_eq!(
            t.column_names(),
            [
                "person_id",
                "tour_type",
                "tour_type_count",
                "tour_type_num",
                "tour_num",
                "tour_count",
                "tour_category",
                "number_of_participants"
            ]
        );
        assert_eq!(t.index(), [0, 1, 2, 3, 4, 5]);
        assert_eq!(
            t.column("tour_type_num").unwrap(),
            &Column::I8(vec![1, 2, 1, 1, 1, 1])
        );
        assert_eq!(
            t.column("tour_type_count").unwrap(),
            &Column::I8(vec![2, 2, 1, 1, 1, 1])
        );
        assert_eq!(
            t.column("tour_num").unwrap(),
            &Column::I8(vec![1, 2, 3, 4, 1, 2])
        );
        assert_eq!(
            t.column("tour_count").unwrap(),
            &Column::I8(vec![4, 4, 4, 4, 2, 2])
        );
        match t.column("tour_category").unwrap() {
            Column::Cat {
                codes, categories, ..
            } => {
                assert_eq!(codes, &vec![2; 6]);
                assert_eq!(categories[2], "non_mandatory");
            }
            other => panic!("{other:?}"),
        }
        assert!(create_tours(&counts(vec![1], &["a"], vec![-1]), "x", "p").is_err());
    }

    /// A non-worker who makes a work tour and a school tour makes the
    /// school tour first; a worker makes the work tour first
    /// (`tour_frequency.py:243-249`). No person in the reference fixtures is
    /// a non-worker with `work_and_school`, so only this test covers it.
    #[test]
    fn work_and_school_order_depends_on_worker_status() {
        let alts = FrequencyAlts {
            labels: ["work1", "school1", "work_and_school"]
                .iter()
                .map(|s| AltLabel::Str(s.to_string()))
                .collect(),
            columns: vec!["work".into(), "school".into()],
            values: vec![vec![1, 0], vec![0, 1], vec![1, 1]],
        };
        let mut persons = Table::new("persons", "person_id", vec![5, 6, 7]);
        persons
            .set(
                "mandatory_tour_frequency",
                Column::Str(vec![
                    Some("work_and_school".into()),
                    Some("work_and_school".into()),
                    Some("school1".into()),
                ]),
            )
            .unwrap();
        persons
            .set("is_worker", Column::Bool(vec![false, true, false]))
            .unwrap();
        persons
            .set("school_zone_id", Column::I64(vec![11, 12, 13]))
            .unwrap();
        persons
            .set("workplace_zone_id", Column::I64(vec![21, 22, -1]))
            .unwrap();
        persons
            .set("home_zone_id", Column::I64(vec![1, 2, 3]))
            .unwrap();
        persons
            .set("household_id", Column::I64(vec![9, 9, 9]))
            .unwrap();
        let t = mandatory_tours_without_index(&persons, &alts).unwrap();
        assert_eq!(
            t.column("person_id").unwrap(),
            &Column::I64(vec![5, 5, 6, 6, 7])
        );
        assert_eq!(
            labels(t.column("tour_type").unwrap(), "t").unwrap(),
            ["work", "school", "work", "school", "school"]
                .iter()
                .map(|s| Some(s.to_string()))
                .collect::<Vec<_>>()
        );
        // person 5 (not a worker): school first; person 6 (worker): work first
        assert_eq!(
            t.column("tour_num").unwrap(),
            &Column::I8(vec![2, 1, 1, 2, 1])
        );
        assert_eq!(
            t.column("destination").unwrap(),
            &Column::I64(vec![21, 11, 22, 12, 13])
        );
        assert_eq!(
            t.column("origin").unwrap(),
            &Column::I64(vec![1, 1, 2, 2, 3])
        );
    }

    #[test]
    fn atwork_subtours_take_parent_columns() {
        let alts = FrequencyAlts {
            labels: vec![
                AltLabel::Str("no_subtours".into()),
                AltLabel::Str("eat_business".into()),
            ],
            columns: vec!["eat".into(), "business".into(), "maint".into()],
            values: vec![vec![0, 0, 0], vec![1, 1, 0]],
        };
        let mut wt = Table::new("work_tours", "tour_id", vec![500, 600]);
        wt.set("person_id", Column::I64(vec![12, 13])).unwrap();
        wt.set("household_id", Column::I64(vec![3, 3])).unwrap();
        wt.set("tour_num", Column::I8(vec![2, 1])).unwrap();
        wt.set("destination", Column::I64(vec![7, 8])).unwrap();
        wt.set(
            "atwork_subtour_frequency",
            Column::Str(vec![Some("eat_business".into()), None]),
        )
        .unwrap();
        let (ids, ch) = frequency_choices(&wt, "atwork_subtour_frequency").unwrap();
        assert_eq!(ids, [500]);
        let tours = process_tours(&ids, &ch, &alts, "atwork", "parent_tour_id").unwrap();
        assert_eq!(tours.len(), 2);
        let labels_: Vec<String> = ["business1_1", "business1_2", "eat1_1", "eat1_2"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut t = merge_on_right_index(
            &tours,
            "parent_tour_id",
            &{
                let mut p = Table::new("w", "tour_id", vec![500, 600]);
                p.set("person_id", Column::I64(vec![12, 13])).unwrap();
                p.set("parent_tour_num", Column::I8(vec![2, 1])).unwrap();
                p.set("origin", Column::I64(vec![7, 8])).unwrap();
                p
            },
            ("_x", "_y"),
        )
        .unwrap();
        crate::tours::canonical_ids::set_tour_index_with(
            &mut t,
            &labels_,
            TourIndexKind {
                parent_tour_num_col: Some("parent_tour_num"),
                ..Default::default()
            },
        )
        .unwrap();
        // eat1_2 is label 3, business1_2 label 1
        assert_eq!(t.index(), [12 * 4 + 3, 12 * 4 + 1]);
        assert_eq!(t.column("origin").unwrap(), &Column::I64(vec![7, 7]));
    }

    #[test]
    fn joint_tours_pair_purpose_and_composition() {
        let s = JointTourAltsStructure {
            purpose_map: vec![(5, "shopping".into()), (6, "eatout".into())],
            purpose_columns: vec!["purpose1".into(), "purpose2".into()],
            composition_map: vec![(1, "adults".into()), (2, "children".into())],
            composition_columns: vec!["party1".into(), "party2".into()],
        };
        let c = counts(
            vec![10, 11],
            &["purpose1", "purpose2", "party1", "party2"],
            vec![5, 0, 1, 0, 6, 5, 2, 1],
        );
        let t = create_joint_tours(&c, &s, "joint", "household_id").unwrap();
        assert_eq!(
            t.column("household_id").unwrap(),
            &Column::I64(vec![10, 11, 11])
        );
        assert_eq!(
            t.column("tour_id_temp").unwrap(),
            &Column::I64(vec![1, 3, 4])
        );
        assert_eq!(
            labels(t.column("tour_type").unwrap(), "t").unwrap(),
            vec![
                Some("shopping".into()),
                Some("eatout".into()),
                Some("shopping".into())
            ]
        );
        match t.column("tour_type").unwrap() {
            Column::Cat { categories, .. } => assert_eq!(categories, &["eatout", "shopping"]),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            labels(t.column("composition").unwrap(), "c").unwrap(),
            vec![
                Some("adults".into()),
                Some("children".into()),
                Some("adults".into())
            ]
        );
        assert_eq!(t.column("tour_num").unwrap(), &Column::I8(vec![1, 1, 2]));
        assert_eq!(t.column("tour_count").unwrap(), &Column::I8(vec![1, 2, 2]));
        let pp = {
            let mut p = Table::new("pp", "household_id", vec![10, 11]);
            p.set("person_id", Column::I64(vec![100, 110])).unwrap();
            p.set("home_zone_id", Column::I64(vec![1, 2])).unwrap();
            p
        };
        let mut t2 = t.clone();
        add_point_person(&mut t2, &pp).unwrap();
        assert_eq!(
            t2.column("person_id").unwrap(),
            &Column::I64(vec![100, 110, 110])
        );
    }

    #[test]
    fn non_mandatory_columns() {
        let persons = {
            let mut p = Table::new("persons", "person_id", vec![1, 2]);
            p.set("household_id", Column::I64(vec![9, 9])).unwrap();
            p.set("home_zone_id", Column::I64(vec![4, 4])).unwrap();
            p
        };
        let c = counts(vec![2], &["escort", "shopping"], vec![1, 1]);
        let mut t = create_tours(&c, "non_mandatory", "person_id").unwrap();
        let pid = t.column("person_id").unwrap().to_i64().unwrap();
        t.set(
            "household_id",
            reindex_column(&persons, "household_id", &pid).unwrap(),
        )
        .unwrap();
        assert_eq!(t.column("household_id").unwrap(), &Column::I64(vec![9, 9]));
        assert!(reindex_column(&persons, "household_id", &[3]).is_err());
    }
}

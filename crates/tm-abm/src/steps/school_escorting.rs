//! `school_escorting` (`abm/models/school_escorting.py:450-740`, with the
//! bundle, tour, and trip builders of
//! `abm/models/util/school_escort_tours_trips.py:16-948`): who takes each
//! school child to school and back, which children ride together, and
//! whether the driver makes a trip only for them (pure escort) or drops
//! them on the way to work or school (ride share).
//!
//! Not in `prototype_mtc`; the pack's `options/school_escorting` adds it,
//! with `prototype_mtc_extended`'s files.
//!
//! The step:
//!
//! 1. Picks the households' chauffeurs and escortees
//!    ([`determine_escorting_participants`], `school_escorting.py:34-122`):
//!    escortees are students under `ESCORTEE_AGE_CUTOFF` with a mandatory
//!    day, youngest first; chauffeurs are persons over
//!    `CHAPERONE_AGE_CUTOFF`, by weight. Only households with an escortee
//!    choose.
//! 2. Runs three `interaction_simulate` choices over the alternatives file
//!    (`:514-644`): outbound, inbound, and outbound again conditional on
//!    the inbound choice, each after its preprocessor, with the previous
//!    stage's choice and its alternative's columns joined to the choosers.
//!    Households get `school_escorting_<stage>` (1, no escorting, for
//!    households without escortees).
//! 3. Turns the inbound and conditional outbound choices into bundles: one
//!    row per chauffeur trip with its children in drop-off or pick-up order
//!    (`create_school_escorting_bundles_table`, `:164-324`, and
//!    `create_bundle_attributes`, `school_escort_tours_trips.py:16-210`).
//! 4. Numbers the bundles (`assign_school_escort_bundle_ids`, `:327-372`),
//!    makes a non-mandatory escort tour for each pure escort bundle
//!    (`create_pure_school_escort_tours`, `:882-948`), adds them to the
//!    tours, marks escorted tours, and moves the tours' start and end to
//!    the school times (`process_tours_after_escorting_model`, `:646-701`).
//! 5. Builds the escort trips of chauffeurs and children
//!    (`create_school_escort_trips`, `:581-594`), which later steps keep.
//! 6. Assigns every tour to the person timetable so later tours avoid the
//!    escort times (`school_escorting.py:717-732`).
//!
//! Upstream keeps lists and mixed Python types in the three tables it adds
//! (`escort_bundles`, `school_escort_tours`, `school_escort_trips`). Here
//! the child orders are text (`"1_2_3"`), and zones in the trips table are
//! numbers. The engine never reads those columns back; the fixture builder
//! writes the reference tables the same way
//! (`reference/activitysim/build_fixtures.py`, `normalize_side_tables`).

use std::collections::{HashMap, HashSet};

use tm_core::table::{Column, DType, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::interaction_simulate::{InteractionSimulateCall, interaction_simulate};
use crate::pandas_csv::CsvColumn;
use crate::pipeline::Pipeline;
use crate::steps::expressions::annotate_preprocessor;
use crate::tours::canonical_ids::{TourIndexKind, set_tour_index};
use crate::tours::table::labels;

/// The step's settings file.
pub const SETTINGS_FILE: &str = "school_escorting.yaml";

/// The stages, in the order they run (`school_escorting.py:514`).
pub const STAGES: [&str; 3] = ["outbound", "inbound", "outbound_cond"];

/// Categories of `school_escort_direction` (`:202-204`).
pub const DIRECTIONS: [&str; 2] = ["outbound", "inbound"];

/// Categories of `escort_type` (`:274-276`).
pub const ESCORT_TYPES: [&str; 2] = ["pure_escort", "ride_share"];

/// `SchoolEscortSettings` (`school_escorting.py:375-447`).
#[derive(Clone, Debug)]
pub struct SchoolEscortSettings {
    pub alts: String,
    pub num_escortees: usize,
    pub num_chaperones: usize,
    pub persontype_column: String,
    pub gender_column: String,
    pub age_column: String,
    pub escortee_age_cutoff: i64,
    pub chaperone_age_cutoff: i64,
    pub person_weight: f64,
    pub gender_weight: f64,
    pub age_weight: f64,
    /// (spec, coefficients) by stage, in [`STAGES`] order.
    pub specs: [(String, String); 3],
    /// `preprocessor_<stage>` by stage.
    pub preprocessors: [Option<crate::config::Preprocessor>; 3],
    pub alts_preprocessor: Option<crate::config::Preprocessor>,
    pub no_escorting_alternative: i64,
    pub constants: crate::yaml::Mapping,
}

impl SchoolEscortSettings {
    pub fn read(p: &Pipeline) -> Result<SchoolEscortSettings> {
        let raw = p.config().model_settings(SETTINGS_FILE)?;
        // school_escorting.py:375: extra="forbid", and LOGIT_TYPE is MNL only.
        const KNOWN: [&str; 26] = [
            "ALTS",
            "NUM_ESCORTEES",
            "NUM_CHAPERONES",
            "PERSONTYPE_COLUMN",
            "GENDER_COLUMN",
            "AGE_COLUMN",
            "ESCORTEE_AGE_CUTOFF",
            "CHAPERONE_AGE_CUTOFF",
            "PERSON_WEIGHT",
            "GENDER_WEIGHT",
            "AGE_WEIGHT",
            "SIMULATE_CHOOSER_COLUMNS",
            "OUTBOUND_SPEC",
            "OUTBOUND_COEFFICIENTS",
            "INBOUND_SPEC",
            "INBOUND_COEFFICIENTS",
            "OUTBOUND_COND_SPEC",
            "OUTBOUND_COND_COEFFICIENTS",
            "preprocessor_outbound",
            "preprocessor_inbound",
            "preprocessor_outbound_cond",
            "alts_preprocessor",
            "no_escorting_alterative",
            "explicit_chunk",
            "LOGIT_TYPE",
            "CONSTANTS",
        ];
        const ALSO: [&str; 4] = [
            "compute_settings",
            "source_file_paths",
            "SPEC",
            "COEFFICIENTS",
        ];
        for (k, _) in raw.values.iter() {
            let crate::yaml::Value::Str(k) = k else {
                bail!("{SETTINGS_FILE}: a setting name is not text");
            };
            if !KNOWN.contains(&k.as_str()) && !ALSO.contains(&k.as_str()) {
                bail!("{SETTINGS_FILE}: setting '{k}' is not a school escorting setting");
            }
        }
        if let Some(t) = raw.opt_str("LOGIT_TYPE")?
            && t != "MNL"
        {
            bail!("{SETTINGS_FILE}: LOGIT_TYPE must be MNL, not {t}");
        }
        if raw.opt_str("SPEC")?.is_some() {
            bail!(
                "{SETTINGS_FILE}: SPEC is not used by school escorting (school_escorting.py:417)"
            );
        }
        let s = |k: &str, d: &str| -> Result<String> {
            Ok(raw.opt_str(k)?.unwrap_or_else(|| d.to_string()))
        };
        let i = |k: &str, d: i64| -> Result<i64> { Ok(raw.opt_i64(k)?.unwrap_or(d)) };
        let f = |k: &str, d: f64| -> Result<f64> { Ok(raw.opt_f64(k)?.unwrap_or(d)) };
        let num_escortees = i("NUM_ESCORTEES", 3)?;
        let num_chaperones = i("NUM_CHAPERONES", 2)?;
        if num_escortees != 3 {
            // school_escort_tours_trips.py:46-48 and :94-96 handle exactly
            // three children.
            bail!(
                "{SETTINGS_FILE}: NUM_ESCORTEES must be 3; upstream's bundle code handles three children only"
            );
        }
        if num_chaperones < 1 {
            bail!("{SETTINGS_FILE}: NUM_CHAPERONES must be at least 1");
        }
        let Some(alts) = raw.opt_str("ALTS")? else {
            bail!("{SETTINGS_FILE}: ALTS is required");
        };
        Ok(SchoolEscortSettings {
            alts,
            num_escortees: num_escortees as usize,
            num_chaperones: num_chaperones as usize,
            persontype_column: s("PERSONTYPE_COLUMN", "ptype")?,
            gender_column: s("GENDER_COLUMN", "sex")?,
            age_column: s("AGE_COLUMN", "age")?,
            escortee_age_cutoff: i("ESCORTEE_AGE_CUTOFF", 16)?,
            chaperone_age_cutoff: i("CHAPERONE_AGE_CUTOFF", 18)?,
            person_weight: f("PERSON_WEIGHT", 100.0)?,
            gender_weight: f("GENDER_WEIGHT", 10.0)?,
            age_weight: f("AGE_WEIGHT", 1.0)?,
            specs: [
                (
                    s("OUTBOUND_SPEC", "school_escorting_outbound.csv")?,
                    s(
                        "OUTBOUND_COEFFICIENTS",
                        "school_escorting_coefficients_outbound.csv",
                    )?,
                ),
                (
                    s("INBOUND_SPEC", "school_escorting_inbound.csv")?,
                    s(
                        "INBOUND_COEFFICIENTS",
                        "school_escorting_coefficients_inbound.csv",
                    )?,
                ),
                (
                    s("OUTBOUND_COND_SPEC", "school_escorting_outbound_cond.csv")?,
                    s(
                        "OUTBOUND_COND_COEFFICIENTS",
                        "school_escorting_coefficients_outbound_cond.csv",
                    )?,
                ),
            ],
            preprocessors: [
                raw.preprocessor("preprocessor_outbound")?,
                raw.preprocessor("preprocessor_inbound")?,
                raw.preprocessor("preprocessor_outbound_cond")?,
            ],
            alts_preprocessor: raw.preprocessor("alts_preprocessor")?,
            no_escorting_alternative: i("no_escorting_alterative", 1)?,
            constants: raw.constants()?,
        })
    }
}

// ----------------------------------------------------------------------
// pandas-like column helpers
// ----------------------------------------------------------------------

/// A column of optional integers as pandas holds it after `reindex` or
/// `np.where` with NaN: int64 when nothing is missing, float64 otherwise.
pub(crate) fn opt_int_column(v: &[Option<i64>]) -> Column {
    if v.iter().all(Option::is_some) {
        Column::I64(v.iter().map(|x| x.expect("checked")).collect())
    } else {
        Column::F64(v.iter().map(|x| x.map_or(f64::NAN, |x| x as f64)).collect())
    }
}

/// An integer-valued column as optional integers (NaN is missing).
fn opt_ints(c: &Column, what: &str) -> Result<Vec<Option<i64>>> {
    if let Some(v) = c.to_i64() {
        return Ok(v.into_iter().map(Some).collect());
    }
    match c.to_f64() {
        Some(v) => Ok(v
            .into_iter()
            .map(|x| (!x.is_nan()).then_some(x as i64))
            .collect()),
        None => bail!("{what} is {}, not a number", c.dtype()),
    }
}

fn ints(c: &Column, what: &str) -> Result<Vec<i64>> {
    c.to_i64()
        .ok_or_else(|| Error::new(format!("{what} is {}, not an integer column", c.dtype())))
}

fn cat(categories: &[&str], codes: Vec<i32>) -> Column {
    Column::Cat {
        codes,
        categories: categories.iter().map(|s| s.to_string()).collect(),
        ordered: false,
    }
}

fn cat_owned(categories: &[String], labels: &[Option<String>]) -> Column {
    Column::Cat {
        codes: labels
            .iter()
            .map(|l| {
                l.as_ref()
                    .and_then(|s| categories.iter().position(|c| c == s))
                    .map_or(-1, |p| p as i32)
            })
            .collect(),
        categories: categories.to_vec(),
        ordered: false,
    }
}

fn strs(v: &[String]) -> Column {
    Column::Str(v.iter().map(|s| Some(s.clone())).collect())
}

/// `out.str.replace(r"^_+", "").str.replace(r"_+$", "")`.
fn strip_underscores(s: &str) -> String {
    s.trim_start_matches('_').trim_end_matches('_').to_string()
}

/// `join_attributes` (`school_escort_tours_trips.py:54-90`): each value
/// as `fillna(-1).astype("int64").astype(str)` with `"-1"` blanked, joined
/// with `_` after a leading empty string, then underscores stripped from
/// both ends.
fn join_attributes(values: &[Option<f64>]) -> String {
    let mut out = String::new();
    for v in values {
        out.push('_');
        let x = v.map_or(-1, |x| x as i64);
        if x != -1 {
            out.push_str(&x.to_string());
        }
    }
    strip_underscores(&out)
}

/// `np.argsort(values, kind="stable")` of one row: NaN sorts last.
fn stable_argsort(values: &[f32]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..values.len()).collect();
    idx.sort_by(|&a, &b| {
        let (x, y) = (values[a], values[b]);
        match (x.is_nan(), y.is_nan()) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            (false, false) => x.partial_cmp(&y).expect("not NaN"),
        }
    });
    idx
}

/// `groupby(keys).cumcount()` in row order, starting at 0.
fn cumcount<K: std::hash::Hash + Eq + Clone>(keys: &[K]) -> Vec<i64> {
    let mut seen: HashMap<K, i64> = HashMap::new();
    keys.iter()
        .map(|k| {
            let c = seen.entry(k.clone()).or_insert(0);
            let v = *c;
            *c += 1;
            v
        })
        .collect()
}

/// `groupby(keys).cumcount(ascending=False)`: the number of later rows in
/// the same group.
fn cumcount_desc<K: std::hash::Hash + Eq + Clone>(keys: &[K]) -> Vec<i64> {
    let mut total: HashMap<K, i64> = HashMap::new();
    for k in keys {
        *total.entry(k.clone()).or_insert(0) += 1;
    }
    let asc = cumcount(keys);
    keys.iter()
        .zip(asc)
        .map(|(k, a)| total[k] - 1 - a)
        .collect()
}

// ----------------------------------------------------------------------
// participants
// ----------------------------------------------------------------------

/// The person columns the step reads, by person row.
struct PersonFacts {
    ids: Vec<i64>,
    household: Vec<i64>,
    age: Vec<i64>,
    ptype: Vec<i64>,
    sex: Vec<i64>,
    is_student: Vec<bool>,
    cdap: Vec<Option<String>>,
}

impl PersonFacts {
    fn read(persons: &Table, s: &SchoolEscortSettings) -> Result<PersonFacts> {
        let is_student = match persons.column("is_student")? {
            Column::Bool(v) => v.clone(),
            other => bail!("persons.is_student is {}, not bool", other.dtype()),
        };
        Ok(PersonFacts {
            ids: persons.index().to_vec(),
            household: ints(persons.column("household_id")?, "persons.household_id")?,
            age: ints(persons.column(&s.age_column)?, "persons age")?,
            ptype: ints(persons.column(&s.persontype_column)?, "persons person type")?,
            sex: ints(persons.column(&s.gender_column)?, "persons gender")?,
            is_student,
            cdap: labels(persons.column("cdap_activity")?, "persons.cdap_activity")?,
        })
    }
}

/// `determine_escorting_participants` (`school_escorting.py:34-122`):
/// the choosers (households with an escortee, in `households_merged`
/// order) with `chauf_id1..n` and `child_id1..n` added, each int64 when no
/// chooser lacks that person and float64 with NaN otherwise.
pub fn determine_escorting_participants(
    households_merged: &Table,
    persons: &Table,
    s: &SchoolEscortSettings,
) -> Result<Table> {
    let pf = PersonFacts::read(persons, s)?;
    let n = pf.ids.len();
    // school_escorting.py:57-61
    let escortees: Vec<usize> = (0..n)
        .filter(|&i| {
            pf.is_student[i]
                && pf.age[i] < s.escortee_age_cutoff
                && pf.cdap[i].as_deref() == Some("M")
        })
        .collect();
    let with_escortees: HashSet<i64> = escortees.iter().map(|&i| pf.household[i]).collect();
    // :63-70: with no escortee anywhere, every household stays a chooser.
    let mut choosers = if escortees.is_empty() {
        households_merged.clone()
    } else {
        let rows: Vec<usize> = households_merged
            .index()
            .iter()
            .enumerate()
            .filter(|(_, id)| with_escortees.contains(id))
            .map(|(i, _)| i)
            .collect();
        households_merged.take(&rows)
    };
    // :78-87
    let chaperones: Vec<usize> = (0..n)
        .filter(|&i| {
            pf.age[i] > s.chaperone_age_cutoff && with_escortees.contains(&pf.household[i])
        })
        .collect();
    let weight = |i: usize| -> f64 {
        s.person_weight * pf.ptype[i] as f64
            + s.gender_weight * if pf.sex[i] == 1 { 1.0 } else { 2.0 }
            + s.age_weight * if pf.age[i] > 25 { 1.0 } else { 0.0 }
    };
    // :89-96: sort by weight descending, then person_id; number within household.
    let mut by_weight = chaperones.clone();
    by_weight.sort_by(|&a, &b| {
        weight(b)
            .partial_cmp(&weight(a))
            .expect("finite weights")
            .then(pf.ids[a].cmp(&pf.ids[b]))
    });
    let chaperone_num = cumcount(
        &by_weight
            .iter()
            .map(|&i| pf.household[i])
            .collect::<Vec<_>>(),
    );
    // :97-102: escortees youngest first, then person_id.
    let mut by_age = escortees.clone();
    by_age.sort_by(|&a, &b| pf.age[a].cmp(&pf.age[b]).then(pf.ids[a].cmp(&pf.ids[b])));
    let escortee_num = cumcount(&by_age.iter().map(|&i| pf.household[i]).collect::<Vec<_>>());

    let ids = choosers.index().to_vec();
    // :104-121
    let mut add = |name: &str, order: &[usize], nums: &[i64], k: i64| -> Result<()> {
        let mut by_hh: HashMap<i64, i64> = HashMap::new();
        for (&i, &num) in order.iter().zip(nums) {
            if num + 1 == k {
                by_hh.insert(pf.household[i], pf.ids[i]);
            }
        }
        let v: Vec<Option<i64>> = ids.iter().map(|h| by_hh.get(h).copied()).collect();
        choosers.set(name, opt_int_column(&v))?;
        Ok(())
    };
    for k in 1..=s.num_chaperones {
        add(
            &format!("chauf_id{k}"),
            &by_weight,
            &chaperone_num,
            k as i64,
        )?;
    }
    for k in 1..=s.num_escortees {
        add(&format!("child_id{k}"), &by_age, &escortee_num, k as i64)?;
    }
    Ok(choosers)
}

// ----------------------------------------------------------------------
// alternatives
// ----------------------------------------------------------------------

/// The alternatives file (`read_model_alts(..., set_index="alt")`,
/// `core/simulate.py:111-131`): an `Alt` column is renamed `alt`.
pub struct EscortAlts {
    pub frame: Frame,
    /// Integer columns by name, by alternative row.
    ints: HashMap<String, Vec<i64>>,
    row_of: HashMap<i64, usize>,
}

impl EscortAlts {
    pub fn read(
        p: &Pipeline,
        file: &str,
        num_escortees: usize,
        num_chaperones: usize,
    ) -> Result<EscortAlts> {
        let f = p.config().csv(file)?;
        let mut names = f.names.clone();
        for n in names.iter_mut() {
            if n == "Alt" {
                *n = "alt".to_string();
            }
        }
        let Some(pos) = names.iter().position(|n| n == "alt") else {
            bail!("{file} has no 'alt' column to index by");
        };
        let CsvColumn::Int(ids) = &f.columns[pos] else {
            bail!("{file}: 'alt' is not an integer column");
        };
        let mut frame = Frame::new(Index::new(Some("alt"), ids.clone()));
        let mut ints = HashMap::new();
        for (i, (name, col)) in names.iter().zip(&f.columns).enumerate() {
            if i == pos {
                continue;
            }
            let c = match col {
                CsvColumn::Int(v) => {
                    ints.insert(name.clone(), v.clone());
                    Column::I64(v.clone())
                }
                CsvColumn::Float(v) => Column::F64(v.clone()),
                CsvColumn::Bool(v) => Column::Bool(v.clone()),
                CsvColumn::Str(v) => Column::Str(v.clone()),
            };
            frame.set(name, c);
        }
        let row_of = ids.iter().enumerate().map(|(r, &a)| (a, r)).collect();
        let alts = EscortAlts {
            frame,
            ints,
            row_of,
        };
        // check_alts_consistency (school_escorting.py:125-137)
        for i in 1..=num_escortees {
            let col = format!("chauf{i}");
            let Some(v) = alts.ints.get(&col) else {
                bail!("Missing {col} in alternatives file");
            };
            if v.iter().copied().max() != Some(2 * num_chaperones as i64) {
                bail!("{file}: the largest {col} must be {}", 2 * num_chaperones);
            }
        }
        for c in ["nbundles", "bundle1", "bundle2", "bundle3"] {
            if !alts.ints.contains_key(c) {
                bail!("{file} has no integer column '{c}'");
            }
        }
        Ok(alts)
    }

    fn int(&self, col: &str, alt: i64) -> Result<i64> {
        let Some(&r) = self.row_of.get(&alt) else {
            bail!("alternative {alt} is not in the school escorting alternatives");
        };
        Ok(self.ints[col][r])
    }

    fn description(&self, alt: i64) -> Option<String> {
        let r = *self.row_of.get(&alt)?;
        match self.frame.column("Description") {
            Some(Column::Str(v)) => v[r].clone(),
            _ => None,
        }
    }
}

/// `add_prev_choices_to_choosers` (`school_escorting.py:140-161`): the
/// previous stage's choice as `school_escorting_<stage>`, then every
/// alternative column with `_<stage>` appended, by a left merge on the
/// choice.
fn add_prev_choices(
    choosers: &mut Table,
    choices: &[i64],
    alts: &EscortAlts,
    stage: &str,
) -> Result<()> {
    choosers.set(
        &format!("school_escorting_{stage}"),
        Column::I64(choices.to_vec()),
    )?;
    let rows: Vec<usize> = choices
        .iter()
        .map(|a| {
            alts.row_of
                .get(a)
                .copied()
                .ok_or_else(|| Error::new(format!("choice {a} is not an alternative")))
        })
        .collect::<Result<_>>()?;
    for (name, col) in alts.frame.names.iter().zip(&alts.frame.columns) {
        choosers.set(&format!("{name}_{stage}"), col.take(&rows))?;
    }
    Ok(())
}

// ----------------------------------------------------------------------
// bundles
// ----------------------------------------------------------------------

/// One child slot of a bundle (`bundle_child<i>` and the columns after it).
#[derive(Clone, Debug, Default)]
struct ChildSlot {
    /// `bundle_child<i>`: the child's person ID, or -1.
    child: i64,
    time_home_to_school: f32,
    destination: Option<i64>,
    origin: Option<i64>,
    start: Option<i64>,
    end: Option<i64>,
    tour_id: Option<i64>,
}

/// One school escorting bundle: a chauffeur's half tour with its children.
#[derive(Clone, Debug)]
struct Bundle {
    household_id: i64,
    home_zone_id: i64,
    outbound: bool,
    bundle_num: i64,
    chauf_type_num: i64,
    children: Vec<ChildSlot>,
    chauf_num: i64,
    chauf_id: i64,
    ride_share: bool,
    outbound_order: Vec<usize>,
    inbound_order: Vec<usize>,
    child_order: Vec<usize>,
    escortees: String,
    escortee_nums: String,
    num_escortees: i64,
    school_destinations: String,
    school_starts: String,
    school_ends: String,
    school_tour_ids: String,
    first_mand_tour_id: Option<i64>,
    first_mand_tour_dest: Option<i64>,
    first_mand_tour_purpose: Option<String>,
    alt: i64,
    description: Option<String>,
    bundle_id: i64,
    chauf_tour_id: Option<i64>,
}

impl Bundle {
    /// The escortees in order, as text (`escortees.str.split("_")`).
    fn escortee_list(&self) -> Vec<&str> {
        self.escortees.split('_').collect()
    }

    fn destinations(&self) -> Vec<&str> {
        self.school_destinations.split('_').collect()
    }
}

/// Facts about one person's first school tour and first mandatory tour.
#[derive(Clone, Copy, Debug)]
struct TourFacts {
    start: i64,
    end: i64,
    destination: i64,
    origin: i64,
    tour_id: i64,
}

/// The tours the bundle builder reads: each person's first school tour
/// (`tour_type == "school" & tour_num == 1`) and first mandatory tour,
/// with the mandatory tour's type.
struct TourLookups {
    school: HashMap<i64, TourFacts>,
    mandatory: HashMap<i64, (TourFacts, Option<String>)>,
    /// `tour_type` categories, for `first_mand_tour_purpose`.
    tour_type_categories: Vec<String>,
}

impl TourLookups {
    fn read(tours: &Table) -> Result<TourLookups> {
        let tour_type = labels(tours.column("tour_type")?, "tours.tour_type")?;
        let category = labels(tours.column("tour_category")?, "tours.tour_category")?;
        let tour_num = ints(tours.column("tour_num")?, "tours.tour_num")?;
        let person = ints(tours.column("person_id")?, "tours.person_id")?;
        let start = ints(tours.column("start")?, "tours.start")?;
        let end = ints(tours.column("end")?, "tours.end")?;
        let destination = ints(tours.column("destination")?, "tours.destination")?;
        let origin = ints(tours.column("origin")?, "tours.origin")?;
        let mut school = HashMap::new();
        let mut mandatory = HashMap::new();
        for i in 0..tours.len() {
            let f = TourFacts {
                start: start[i],
                end: end[i],
                destination: destination[i],
                origin: origin[i],
                tour_id: tours.index()[i],
            };
            if tour_num[i] != 1 {
                continue;
            }
            // reindex needs a unique index (set_index("person_id")).
            if tour_type[i].as_deref() == Some("school") && school.insert(person[i], f).is_some() {
                bail!("person {} has two first school tours", person[i]);
            }
            if category[i].as_deref() == Some("mandatory")
                && mandatory
                    .insert(person[i], (f, tour_type[i].clone()))
                    .is_some()
            {
                bail!("person {} has two first mandatory tours", person[i]);
            }
        }
        let tour_type_categories = match tours.column("tour_type")? {
            Column::Cat { categories, .. } => categories.clone(),
            other => bail!("tours.tour_type is {}, not categorical", other.dtype()),
        };
        Ok(TourLookups {
            school,
            mandatory,
            tour_type_categories,
        })
    }
}

/// Chooser columns the bundle builder reads, by chooser row.
struct BundleChoosers {
    household_id: Vec<i64>,
    home_zone_id: Vec<i64>,
    child_id: Vec<Vec<Option<i64>>>,
    chauf_id: Vec<Vec<Option<i64>>>,
    time_home_to_school: Vec<Vec<f32>>,
}

impl BundleChoosers {
    fn read(choosers: &Table, s: &SchoolEscortSettings) -> Result<BundleChoosers> {
        let child_id = (1..=s.num_escortees)
            .map(|i| opt_ints(choosers.column(&format!("child_id{i}"))?, "child_id"))
            .collect::<Result<_>>()?;
        let chauf_id = (1..=s.num_chaperones)
            .map(|i| opt_ints(choosers.column(&format!("chauf_id{i}"))?, "chauf_id"))
            .collect::<Result<_>>()?;
        let time_home_to_school = (1..=s.num_escortees)
            .map(|i| {
                let name = format!("time_home_to_school{i}");
                match choosers.column(&name)? {
                    Column::F32(v) => Ok(v.clone()),
                    other => {
                        let v = other.to_f64().ok_or_else(|| {
                            Error::new(format!("{name} is {}, not a number", other.dtype()))
                        })?;
                        Ok(v.into_iter().map(|x| x as f32).collect())
                    }
                }
            })
            .collect::<Result<_>>()?;
        Ok(BundleChoosers {
            household_id: choosers.index().to_vec(),
            home_zone_id: ints(choosers.column("home_zone_id")?, "home_zone_id")?,
            child_id,
            chauf_id,
            time_home_to_school,
        })
    }
}

/// `create_school_escorting_bundles_table` (`school_escorting.py:164-324`)
/// for one stage's choices, keeping households that chose an alternative
/// other than 1 (`:641-643`), in chooser order.
fn bundles_for_stage(
    bc: &BundleChoosers,
    choices: &[i64],
    alts: &EscortAlts,
    tl: &TourLookups,
    outbound: bool,
) -> Result<Vec<Bundle>> {
    let mut out = Vec::new();
    let n_children = bc.child_id.len();
    for (r, &alt) in choices.iter().enumerate() {
        if alt <= 1 {
            continue;
        }
        let nbundles = alts.int("nbundles", alt)?;
        for bundle_num in 1..=nbundles {
            // :210-253
            let mut chauf_type_num = 0;
            let mut children = Vec::with_capacity(n_children);
            for i in 0..n_children {
                let k = i + 1;
                let in_bundle = alts.int(&format!("bundle{k}"), alt)? == bundle_num;
                if in_bundle {
                    chauf_type_num = alts.int(&format!("chauf{k}"), alt)?;
                }
                let child = if in_bundle {
                    bc.child_id[i][r].ok_or_else(|| {
                        Error::new(format!(
                            "household {}: alternative {alt} escorts child {k}, who does not exist",
                            bc.household_id[r]
                        ))
                    })?
                } else {
                    -1
                };
                let school = tl.school.get(&child).copied();
                children.push(ChildSlot {
                    child,
                    time_home_to_school: if in_bundle {
                        bc.time_home_to_school[i][r]
                    } else {
                        f32::NAN
                    },
                    destination: school.map(|f| f.destination),
                    origin: school.map(|f| f.origin),
                    start: school.map(|f| f.start),
                    end: school.map(|f| f.end),
                    tour_id: school.map(|f| f.tour_id),
                });
            }
            // :256
            let chauf_num = (chauf_type_num + 1).div_euclid(2);
            // :259-269
            let mut chauf_id = -1;
            for (i, ids) in bc.chauf_id.iter().enumerate() {
                if chauf_num == (i + 1) as i64 {
                    chauf_id = ids[r].unwrap_or(-1);
                }
            }
            if chauf_id <= 0 {
                bail!(
                    "Invalid chauf_id's for school escort bundles! (household {})",
                    bc.household_id[r]
                );
            }
            // :284-299
            let times: Vec<f32> = children.iter().map(|c| c.time_home_to_school).collect();
            let outbound_order: Vec<usize> = stable_argsort(&times).iter().map(|i| i + 1).collect();
            let neg: Vec<f32> = times.iter().map(|t| -t).collect();
            let inbound_order: Vec<usize> = stable_argsort(&neg).iter().map(|i| i + 1).collect();
            let child_order = if outbound {
                outbound_order.clone()
            } else {
                inbound_order.clone()
            };
            // school_escort_tours_trips.py:94-206
            let ordered: Vec<&ChildSlot> = child_order.iter().map(|&k| &children[k - 1]).collect();
            let child_val = |c: &ChildSlot| Some(c.child as f64);
            let opt = |x: Option<i64>| x.map(|v| v as f64);
            let escortees =
                join_attributes(&ordered.iter().map(|c| child_val(c)).collect::<Vec<_>>());
            let escortee_nums = strip_underscores(
                &child_order
                    .iter()
                    .zip(&ordered)
                    .map(|(k, c)| {
                        if c.child > 0 {
                            k.to_string()
                        } else {
                            String::new()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("_"),
            );
            let num_escortees = ordered.iter().filter(|c| c.child > 0).count() as i64;
            let school_destinations = join_attributes(
                &ordered
                    .iter()
                    .map(|c| opt(c.destination))
                    .collect::<Vec<_>>(),
            );
            let school_starts =
                join_attributes(&ordered.iter().map(|c| opt(c.start)).collect::<Vec<_>>());
            let school_ends =
                join_attributes(&ordered.iter().map(|c| opt(c.end)).collect::<Vec<_>>());
            let school_tour_ids =
                join_attributes(&ordered.iter().map(|c| opt(c.tour_id)).collect::<Vec<_>>());
            // school_escorting.py:305-319
            let mand = tl.mandatory.get(&chauf_id);
            out.push(Bundle {
                household_id: bc.household_id[r],
                home_zone_id: bc.home_zone_id[r],
                outbound,
                bundle_num,
                chauf_type_num,
                children,
                chauf_num,
                chauf_id,
                // :277-279: odd chauf_type_num is ride share.
                ride_share: chauf_type_num.rem_euclid(2) == 1,
                outbound_order,
                inbound_order,
                child_order,
                escortees,
                escortee_nums,
                num_escortees,
                school_destinations,
                school_starts,
                school_ends,
                school_tour_ids,
                first_mand_tour_id: mand.map(|(f, _)| f.tour_id),
                first_mand_tour_dest: mand.map(|(f, _)| f.destination),
                first_mand_tour_purpose: mand.and_then(|(_, t)| t.clone()),
                alt,
                description: alts.description(alt),
                bundle_id: 0,
                chauf_tour_id: None,
            });
        }
    }
    Ok(out)
}

/// Whether a column of the stage's bundles table is int64 (true) or
/// float64 in pandas: the int-or-NaN columns of one stage, by name.
#[derive(Clone, Debug, Default)]
struct StageDtypes {
    /// `bundle_child<i>`: int64 when the chooser column `child_id<i>` is.
    bundle_child_int: Vec<bool>,
}

/// `assign_school_escort_bundle_ids` (`school_escorting.py:327-372`):
/// sort by household, inbound before outbound, and bundle number (a stable
/// sort), then number the bundles within each household:
/// `household_id * 10 + cumcount + 1`.
fn assign_bundle_ids(bundles: &mut [(Bundle, i64)]) -> Result<()> {
    let mut keys = HashSet::new();
    for (b, _) in bundles.iter() {
        if !keys.insert((b.household_id, b.outbound, b.bundle_num)) {
            bail!(
                "Duplicate school escort bundle keys: household {}",
                b.household_id
            );
        }
    }
    bundles.sort_by_key(|(b, _)| (b.household_id, b.outbound, b.bundle_num));
    let nums = cumcount(
        &bundles
            .iter()
            .map(|(b, _)| b.household_id)
            .collect::<Vec<_>>(),
    );
    for ((b, _), k) in bundles.iter_mut().zip(nums) {
        b.bundle_id = b.household_id * 10 + k + 1;
    }
    Ok(())
}

// ----------------------------------------------------------------------
// tables
// ----------------------------------------------------------------------

/// The bundles as upstream's DataFrame, columns in upstream's order
/// (through `bundle_id`, and `chauf_tour_id` when `with_chauf_tour_id`).
fn bundles_table(
    name: &str,
    index_name: &str,
    index: Vec<i64>,
    bundles: &[&Bundle],
    dtypes: &StageDtypes,
    tour_type_categories: &[String],
    with_chauf_tour_id: bool,
) -> Result<Table> {
    let mut t = Table::new(name, index_name, index);
    let col_i = |f: &dyn Fn(&Bundle) -> i64| Column::I64(bundles.iter().map(|b| f(b)).collect());
    let col_o = |f: &dyn Fn(&Bundle) -> Option<i64>| {
        opt_int_column(&bundles.iter().map(|b| f(b)).collect::<Vec<_>>())
    };
    let col_s =
        |f: &dyn Fn(&Bundle) -> String| strs(&bundles.iter().map(|b| f(b)).collect::<Vec<_>>());
    t.set("household_id", col_i(&|b| b.household_id))?;
    t.set("home_zone_id", col_i(&|b| b.home_zone_id))?;
    t.set(
        "school_escort_direction",
        cat(
            &DIRECTIONS,
            bundles
                .iter()
                .map(|b| if b.outbound { 0 } else { 1 })
                .collect(),
        ),
    )?;
    t.set("bundle_num", col_i(&|b| b.bundle_num))?;
    t.set("chauf_type_num", col_i(&|b| b.chauf_type_num))?;
    let n_children = bundles.first().map_or(3, |b| b.children.len());
    for i in 0..n_children {
        let k = i + 1;
        let child: Vec<i64> = bundles.iter().map(|b| b.children[i].child).collect();
        let int = dtypes.bundle_child_int.get(i).copied().unwrap_or(true);
        t.set(
            &format!("bundle_child{k}"),
            if int {
                Column::I64(child)
            } else {
                Column::F64(child.iter().map(|&x| x as f64).collect())
            },
        )?;
        t.set(
            &format!("time_home_to_school{k}"),
            Column::F32(
                bundles
                    .iter()
                    .map(|b| b.children[i].time_home_to_school)
                    .collect(),
            ),
        )?;
        t.set(
            &format!("school_destination_child{k}"),
            col_o(&|b| b.children[i].destination),
        )?;
        t.set(
            &format!("school_origin_child{k}"),
            col_o(&|b| b.children[i].origin),
        )?;
        t.set(
            &format!("school_start_child{k}"),
            col_o(&|b| b.children[i].start),
        )?;
        t.set(
            &format!("school_end_child{k}"),
            col_o(&|b| b.children[i].end),
        )?;
        t.set(
            &format!("school_tour_id_child{k}"),
            col_o(&|b| b.children[i].tour_id),
        )?;
    }
    t.set("chauf_num", col_i(&|b| b.chauf_num))?;
    t.set("chauf_id", col_i(&|b| b.chauf_id))?;
    t.set(
        "escort_type",
        cat(
            &ESCORT_TYPES,
            bundles.iter().map(|b| i32::from(b.ride_share)).collect(),
        ),
    )?;
    let order = |v: &[usize]| v.iter().map(usize::to_string).collect::<Vec<_>>().join("_");
    t.set("outbound_order", col_s(&|b| order(&b.outbound_order)))?;
    t.set("inbound_order", col_s(&|b| order(&b.inbound_order)))?;
    t.set("child_order", col_s(&|b| order(&b.child_order)))?;
    t.set("escortees", col_s(&|b| b.escortees.clone()))?;
    t.set("escortee_nums", col_s(&|b| b.escortee_nums.clone()))?;
    t.set("num_escortees", col_i(&|b| b.num_escortees))?;
    t.set(
        "school_destinations",
        col_s(&|b| b.school_destinations.clone()),
    )?;
    t.set("school_starts", col_s(&|b| b.school_starts.clone()))?;
    t.set("school_ends", col_s(&|b| b.school_ends.clone()))?;
    t.set("school_tour_ids", col_s(&|b| b.school_tour_ids.clone()))?;
    t.set("first_mand_tour_id", col_o(&|b| b.first_mand_tour_id))?;
    t.set("first_mand_tour_dest", col_o(&|b| b.first_mand_tour_dest))?;
    t.set(
        "first_mand_tour_purpose",
        cat_owned(
            tour_type_categories,
            &bundles
                .iter()
                .map(|b| b.first_mand_tour_purpose.clone())
                .collect::<Vec<_>>(),
        ),
    )?;
    t.set("alt", col_i(&|b| b.alt))?;
    t.set(
        "Description",
        Column::Str(bundles.iter().map(|b| b.description.clone()).collect()),
    )?;
    t.set("bundle_id", col_i(&|b| b.bundle_id))?;
    if with_chauf_tour_id {
        // school_escorting.py:658-662: np.where of a float column.
        t.set(
            "chauf_tour_id",
            Column::F64(
                bundles
                    .iter()
                    .map(|b| b.chauf_tour_id.map_or(f64::NAN, |x| x as f64))
                    .collect(),
            ),
        )?;
    }
    Ok(t)
}

// ----------------------------------------------------------------------
// pure escort tours
// ----------------------------------------------------------------------

/// One pure escort tour (`create_pure_school_escort_tours`,
/// `school_escort_tours_trips.py:882-948`).
struct PureEscortTour {
    bundle: usize,
    tour_id: i64,
    person_id: i64,
    origin: i64,
    destination: i64,
    start: i64,
    next_pure_escort_start: f64,
    tour_type_num: i64,
    tour_type_count: i64,
    tour_num: i64,
    tour_count: i64,
}

fn split_int(s: &str, what: &str) -> Result<i64> {
    s.parse::<i64>()
        .map_err(|_| Error::new(format!("{what}: '{s}' is not an integer")))
}

/// The pure escort tours of the bundles (sorted as upstream sorts them,
/// by household, person, start, and bundle ID) with their tour IDs.
fn pure_escort_tours(p: &Pipeline, bundles: &[Bundle]) -> Result<(Vec<PureEscortTour>, Table)> {
    let mut tours = Vec::new();
    for (i, b) in bundles.iter().enumerate() {
        if b.ride_share {
            continue;
        }
        // school_escort_tours_trips.py:889-897
        let destination = split_int(b.destinations().last().expect("one"), "school_destinations")?;
        let start = if b.outbound {
            split_int(
                b.school_starts.split('_').next().expect("one"),
                "school_starts",
            )?
        } else {
            split_int(
                b.school_ends.split('_').next_back().expect("one"),
                "school_ends",
            )?
        };
        tours.push(PureEscortTour {
            bundle: i,
            tour_id: 0,
            person_id: b.chauf_id,
            origin: b.home_zone_id,
            destination,
            start,
            next_pure_escort_start: 0.0,
            tour_type_num: 0,
            tour_type_count: 0,
            tour_num: 0,
            tour_count: 0,
        });
    }
    // :924-929
    let mut seen = HashSet::new();
    for t in &tours {
        if !seen.insert(bundles[t.bundle].bundle_id) {
            bail!("Pure school escort bundle IDs are not unique");
        }
    }
    tours.sort_by_key(|t| {
        let b = &bundles[t.bundle];
        (b.household_id, t.person_id, t.start, b.bundle_id)
    });
    // :932-934: the person's next tour start, 0 for the last.
    for i in 0..tours.len() {
        tours[i].next_pure_escort_start = match tours.get(i + 1) {
            Some(n) if n.person_id == tours[i].person_id => n.start as f64,
            _ => 0.0,
        };
    }
    // :936-944: every tour is an escort tour, so both groupings are by person.
    let persons: Vec<i64> = tours.iter().map(|t| t.person_id).collect();
    let num = cumcount(&persons);
    let rest = cumcount_desc(&persons);
    for (t, (a, d)) in tours.iter_mut().zip(num.into_iter().zip(rest)) {
        t.tour_type_num = a + 1;
        t.tour_type_count = a + 1 + d;
        t.tour_num = a + 1;
        t.tour_count = a + 1 + d;
    }
    // :946: set_tour_index(is_school_escorting=True), from tour_type and
    // tour_type_num.
    let mut ids = Table::new("tours", "tour_id", (0..tours.len() as i64).collect());
    ids.set("tour_type", strs(&vec!["escort".to_string(); tours.len()]))?;
    ids.set(
        "tour_type_num",
        Column::I64(tours.iter().map(|t| t.tour_type_num).collect()),
    )?;
    ids.set("person_id", Column::I64(persons.clone()))?;
    set_tour_index(
        p,
        &mut ids,
        TourIndexKind {
            is_school_escorting: true,
            ..Default::default()
        },
    )?;
    for (t, &id) in tours.iter_mut().zip(ids.index()) {
        t.tour_id = id;
    }
    Ok((tours, ids))
}

// ----------------------------------------------------------------------
// escort trips
// ----------------------------------------------------------------------

/// One school escort trip, before the later steps number it.
#[derive(Clone, Debug)]
struct EscortTrip {
    /// Row of the bundle in the sorted bundles.
    bundle: usize,
    /// Upstream's row label (the position after `explode`, before sorting).
    label: i64,
    person_id: i64,
    destination: f64,
    escort_participants: String,
    school_escort_trip_num: i64,
    outbound: bool,
    purpose: String,
    tour_id: i64,
    depart: f64,
    trip_num: i64,
    origin: f64,
    primary_purpose: String,
    trip_count: Option<i64>,
    school_escort_trip_id: i64,
}

/// `str.split("_", expand=True).astype(float)` then `min(axis=1)` or
/// `max(axis=1)`.
fn depart_of(b: &Bundle) -> Result<f64> {
    let field = if b.outbound {
        &b.school_starts
    } else {
        &b.school_ends
    };
    let v: Vec<f64> = field
        .split('_')
        .map(|s| {
            s.parse::<f64>()
                .map_err(|_| Error::new(format!("school times {field:?} are not numbers")))
        })
        .collect::<Result<_>>()?;
    Ok(if b.outbound {
        v.into_iter().fold(f64::INFINITY, f64::min)
    } else {
        v.into_iter().fold(f64::NEG_INFINITY, f64::max)
    })
}

fn zone(s: &str) -> Result<f64> {
    s.parse::<f64>()
        .map_err(|_| Error::new(format!("school destination {s:?} is not a number")))
}

/// Number trips within each (tour, direction) group in row order:
/// outbound trips `-n..-1`, inbound trips `100, 101, ...`
/// (`school_escort_tours_trips.py:359-367`, `:546-554`).
fn number_trips(trips: &mut [EscortTrip]) {
    let keys: Vec<(i64, bool)> = trips.iter().map(|t| (t.tour_id, t.outbound)).collect();
    let asc = cumcount(&keys);
    let desc = cumcount_desc(&keys);
    for (t, (a, d)) in trips.iter_mut().zip(asc.into_iter().zip(desc)) {
        t.trip_num = if t.outbound { -(d + 1) } else { 100 + a };
    }
}

/// The stable sort `sort_values(by=["household_id", "tour_id", "outbound",
/// "trip_num"], ascending=[True, True, False, True])`.
fn sort_trips(trips: &mut [EscortTrip], bundles: &[Bundle]) {
    trips.sort_by_key(|t| {
        (
            bundles[t.bundle].household_id,
            t.tour_id,
            !t.outbound,
            t.trip_num,
        )
    });
}

/// `create_chauf_trip_table` and `create_chauf_escort_trips`
/// (`school_escort_tours_trips.py:222-411`): the chauffeurs' trips, sorted.
fn chauffeur_trips(bundles: &[Bundle]) -> Result<Vec<EscortTrip>> {
    let mut trips = Vec::new();
    for (bi, b) in bundles.iter().enumerate() {
        let k = b.num_escortees as usize;
        let esc = b.escortee_list();
        let dests = b.destinations();
        let tour_id = b
            .chauf_tour_id
            .ok_or_else(|| Error::new(format!("bundle {} has no chauffeur tour", b.bundle_id)))?;
        let depart = depart_of(b)?;
        // :235-312: the lists of one bundle row, in the order of upstream's
        // lists of Series.
        let mut participants: Vec<String> = Vec::new();
        let mut rows: Vec<(f64, i64, bool, String)> = Vec::new();
        if !b.outbound {
            // :301: the empty car first.
            participants.push(String::new());
        }
        for i in 0..k {
            if b.outbound {
                participants.push(esc[i..].join("_"));
            } else {
                participants.push(esc[..=i].join("_"));
            }
            // :255-276
            let outbound = b.outbound || (i == 0 && !b.ride_share);
            rows.push((
                zone(dests[i])?,
                (i + 1) as i64,
                outbound,
                "escort".to_string(),
            ));
        }
        if !b.outbound {
            // :294-299
            rows.push((
                b.home_zone_id as f64,
                (k + 1) as i64,
                false,
                "home".to_string(),
            ));
        }
        if b.outbound && b.ride_share {
            // :303-312
            let (Some(dest), Some(purpose)) =
                (b.first_mand_tour_dest, b.first_mand_tour_purpose.clone())
            else {
                bail!(
                    "ride share bundle {} has no mandatory tour to go on to",
                    b.bundle_id
                );
            };
            rows.push((dest as f64, (k + 1) as i64, true, purpose));
            participants.push(String::new());
        }
        if participants.len() != rows.len() {
            bail!(
                "bundle {}: chauffeur trip lists differ in length",
                b.bundle_id
            );
        }
        // :393-397
        let primary = if b.ride_share {
            b.first_mand_tour_purpose.clone().ok_or_else(|| {
                Error::new(format!("Missing tour purpose for bundle {}", b.bundle_id))
            })?
        } else {
            "escort".to_string()
        };
        for (part, (dest, num, outbound, purpose)) in participants.into_iter().zip(rows) {
            trips.push(EscortTrip {
                bundle: bi,
                label: trips.len() as i64,
                person_id: b.chauf_id,
                destination: dest,
                escort_participants: part,
                school_escort_trip_num: num,
                outbound,
                purpose,
                tour_id,
                depart,
                trip_num: 0,
                origin: f64::NAN,
                primary_purpose: primary.clone(),
                trip_count: None,
                school_escort_trip_id: 0,
            });
        }
    }
    number_trips(&mut trips);
    // :370-391: origin is the previous destination on the tour; the first
    // outbound trip starts at home; the first inbound ride share trip
    // starts at the mandatory tour's destination.
    let mut last: HashMap<i64, f64> = HashMap::new();
    for t in trips.iter_mut() {
        let b = &bundles[t.bundle];
        let prev = last.insert(t.tour_id, t.destination);
        t.origin = prev.unwrap_or(f64::NAN);
        if t.outbound && t.school_escort_trip_num == 1 {
            t.origin = b.home_zone_id as f64;
        }
        if !t.outbound && t.school_escort_trip_num == 1 && b.ride_share {
            t.origin = b.first_mand_tour_dest.map_or(f64::NAN, |x| x as f64);
        }
        if t.origin.is_nan() {
            bail!("Missing trip origins for bundle {}", b.bundle_id);
        }
        // :402-404
        if t.purpose == "home" {
            t.trip_num = 999;
        }
    }
    sort_trips(&mut trips, bundles);
    Ok(trips)
}

/// `create_child_escorting_stops` and `create_escortee_trips`
/// (`school_escort_tours_trips.py:414-578`): the children's trips, sorted.
fn escortee_trips(bundles: &[Bundle]) -> Result<Vec<EscortTrip>> {
    let mut trips: Vec<EscortTrip> = Vec::new();
    let max_k = bundles.iter().map(|b| b.num_escortees).max().unwrap_or(0) as usize;
    for j in 0..max_k {
        for (bi, b) in bundles.iter().enumerate() {
            let k = b.num_escortees as usize;
            if j >= k {
                continue;
            }
            let esc = b.escortee_list();
            let dests = b.destinations();
            let person_id = split_int(esc[j], "escortees")?;
            let tour_id = split_int(
                b.school_tour_ids.split('_').nth(j).unwrap_or(""),
                "school_tour_ids",
            )?;
            // :526-536
            let depart = depart_of(b)?.trunc();
            let mut push = |part: String, dest: f64, purpose: &str, num: usize| {
                trips.push(EscortTrip {
                    bundle: bi,
                    label: 0,
                    person_id,
                    destination: dest,
                    escort_participants: part,
                    school_escort_trip_num: num as i64,
                    outbound: b.outbound,
                    purpose: purpose.to_string(),
                    tour_id,
                    depart,
                    trip_num: 0,
                    origin: f64::NAN,
                    primary_purpose: "school".to_string(),
                    trip_count: None,
                    school_escort_trip_id: 0,
                });
            };
            if b.outbound {
                // :434-458
                for i in 0..=j {
                    let purpose = if i == j { "school" } else { "escort" };
                    push(esc[i..].join("_"), zone(dests[i])?, purpose, i + 1);
                }
            } else {
                // :461-498
                let m = k - j;
                for i in 0..m {
                    let last = i == m - 1;
                    let dest = if last {
                        b.home_zone_id as f64
                    } else {
                        zone(dests[j + i + 1])?
                    };
                    push(
                        esc[..j + i + 1].join("_"),
                        dest,
                        if last { "home" } else { "escort" },
                        i + 1,
                    );
                }
            }
        }
    }
    for (i, t) in trips.iter_mut().enumerate() {
        t.label = i as i64;
    }
    number_trips(&mut trips);
    // :555-557: trip_count = trip_num + the group's size.
    let mut size: HashMap<(i64, bool), i64> = HashMap::new();
    for t in &trips {
        *size.entry((t.tour_id, t.outbound)).or_insert(0) += 1;
    }
    for t in trips.iter_mut() {
        t.trip_count = Some(t.trip_num + size[&(t.tour_id, t.outbound)]);
        // :562-564
        if t.purpose == "home" {
            t.trip_num = 999;
        }
    }
    sort_trips(&mut trips, bundles);
    // :570-576: origin is the previous destination on the tour, else home.
    let mut last: HashMap<i64, f64> = HashMap::new();
    for t in trips.iter_mut() {
        t.origin = last
            .insert(t.tour_id, t.destination)
            .unwrap_or(bundles[t.bundle].home_zone_id as f64);
    }
    Ok(trips)
}

/// `create_school_escort_trips` (`school_escort_tours_trips.py:581-594`):
/// chauffeur trips, then children's trips, with
/// `school_escort_trip_id = tour_id * 10 + cumcount within the tour`.
fn school_escort_trips(bundles: &[Bundle]) -> Result<Vec<EscortTrip>> {
    let mut trips = chauffeur_trips(bundles)?;
    trips.extend(escortee_trips(bundles)?);
    let keys: Vec<i64> = trips.iter().map(|t| t.tour_id).collect();
    for (t, c) in trips.iter_mut().zip(cumcount(&keys)) {
        t.school_escort_trip_id = t.tour_id * 10 + c;
    }
    Ok(trips)
}

/// The escort trips as upstream's table: the bundle's columns, then the
/// trip columns.
fn trips_table(
    trips: &[EscortTrip],
    bundles_t: &Table,
    tour_type_categories: &[String],
) -> Result<Table> {
    let rows: Vec<usize> = trips.iter().map(|t| t.bundle).collect();
    let mut t = Table::new(
        "school_escort_trips",
        "",
        trips.iter().map(|t| t.label).collect(),
    );
    for c in bundles_t.column_names() {
        t.set(c, bundles_t.column(c)?.take(&rows))?;
    }
    let purpose = |f: &dyn Fn(&EscortTrip) -> String| {
        cat_owned(
            tour_type_categories,
            &trips.iter().map(|x| Some(f(x))).collect::<Vec<_>>(),
        )
    };
    t.set(
        "person_id",
        Column::I64(trips.iter().map(|x| x.person_id).collect()),
    )?;
    t.set(
        "destination",
        Column::F64(trips.iter().map(|x| x.destination).collect()),
    )?;
    t.set(
        "escort_participants",
        strs(
            &trips
                .iter()
                .map(|x| x.escort_participants.clone())
                .collect::<Vec<_>>(),
        ),
    )?;
    t.set(
        "school_escort_trip_num",
        Column::I64(trips.iter().map(|x| x.school_escort_trip_num).collect()),
    )?;
    t.set(
        "outbound",
        Column::Bool(trips.iter().map(|x| x.outbound).collect()),
    )?;
    t.set("purpose", purpose(&|x| x.purpose.clone()))?;
    t.set(
        "tour_id",
        Column::I64(trips.iter().map(|x| x.tour_id).collect()),
    )?;
    t.set(
        "depart",
        Column::F64(trips.iter().map(|x| x.depart).collect()),
    )?;
    t.set(
        "trip_num",
        Column::I64(trips.iter().map(|x| x.trip_num).collect()),
    )?;
    t.set(
        "origin",
        Column::F64(trips.iter().map(|x| x.origin).collect()),
    )?;
    t.set("primary_purpose", purpose(&|x| x.primary_purpose.clone()))?;
    t.set(
        "trip_count",
        Column::F64(
            trips
                .iter()
                .map(|x| x.trip_count.map_or(f64::NAN, |c| c as f64))
                .collect(),
        ),
    )?;
    t.set(
        "school_escort_trip_id",
        Column::I64(trips.iter().map(|x| x.school_escort_trip_id).collect()),
    )?;
    Ok(t)
}

// ----------------------------------------------------------------------
// tours
// ----------------------------------------------------------------------

fn positions(t: &Table) -> Result<HashMap<i64, usize>> {
    t.positions_by_id().map_err(|e| Error::new(e.to_string()))
}

/// The pure escort tours as upstream's `school_escort_tours` table: the
/// bundle's columns, then the tour columns
/// (`school_escort_tours_trips.py:887-946`).
fn school_escort_tours_table(
    pe: &[PureEscortTour],
    bundles: &[Bundle],
    dtypes: &StageDtypes,
    tours: &Table,
    tour_type_categories: &[String],
) -> Result<Table> {
    let refs: Vec<&Bundle> = pe.iter().map(|t| &bundles[t.bundle]).collect();
    let mut t = bundles_table(
        "school_escort_tours",
        "tour_id",
        pe.iter().map(|t| t.tour_id).collect(),
        &refs,
        dtypes,
        tour_type_categories,
        false,
    )?;
    let col = |f: &dyn Fn(&PureEscortTour) -> i64| Column::I64(pe.iter().map(f).collect());
    let n = pe.len();
    t.set("origin", col(&|x| x.origin))?;
    t.set("destination", col(&|x| x.destination))?;
    t.set("start", col(&|x| x.start))?;
    t.set("end", col(&|x| x.start))?;
    t.set("duration", Column::I64(vec![0; n]))?;
    // pd.NA: an object column with no value.
    t.set("tdd", Column::F64(vec![f64::NAN; n]))?;
    t.set("person_id", col(&|x| x.person_id))?;
    let categories = match tours.column("tour_category")? {
        Column::Cat { categories, .. } => categories.clone(),
        other => bail!("tours.tour_category is {}, not categorical", other.dtype()),
    };
    t.set(
        "tour_category",
        cat_owned(&categories, &vec![Some("non_mandatory".to_string()); n]),
    )?;
    t.set("number_of_participants", Column::I64(vec![1; n]))?;
    t.set(
        "tour_type",
        cat_owned(tour_type_categories, &vec![Some("escort".to_string()); n]),
    )?;
    let pe_col = |outbound: bool| {
        Column::Str(
            refs.iter()
                .map(|b| (b.outbound == outbound).then(|| "pure_escort".to_string()))
                .collect(),
        )
    };
    t.set("school_esc_outbound", pe_col(true))?;
    t.set("school_esc_inbound", pe_col(false))?;
    t.set(
        "next_pure_escort_start",
        Column::F64(pe.iter().map(|x| x.next_pure_escort_start).collect()),
    )?;
    t.set("tour_type_num", col(&|x| x.tour_type_num))?;
    t.set("tour_type_count", col(&|x| x.tour_type_count))?;
    t.set("tour_num", col(&|x| x.tour_num))?;
    t.set("tour_count", col(&|x| x.tour_count))?;
    Ok(t)
}

/// `add_pure_escort_tours` and `process_tours_after_escorting_model`
/// (`school_escort_tours_trips.py:597-701`).
fn tours_after_escorting(
    p: &Pipeline,
    tours: &Table,
    se_tours: &Table,
    bundles: &[Bundle],
) -> Result<Table> {
    // :597-611: every tours column must be in the escort tours.
    let missing: Vec<&String> = tours
        .column_names()
        .iter()
        .filter(|c| !se_tours.has(c))
        .collect();
    if !missing.is_empty() {
        bail!("missing columns {missing:?} in school_escort_tours");
    }
    let mut add = Table::new("tours", "tour_id", se_tours.index().to_vec());
    for c in tours.column_names() {
        add.set(c, se_tours.column(c)?.clone())?;
    }
    // tdd is pd.NA in the escort tours and is rebuilt below (:688-692).
    if add.has("tdd") {
        add.set("tdd", Column::I64(vec![0; add.len()]))?;
    }
    let mut out = crate::tours::table::concat_rows(tours, &add)?;
    let pos = positions(&out)?;

    // :614-643
    let n = out.len();
    let tour_type = labels(out.column("tour_type")?, "tours.tour_type")?;
    let tour_num = ints(out.column("tour_num")?, "tours.tour_num")?;
    let person = ints(out.column("person_id")?, "tours.person_id")?;
    let mut esc_out = vec![-1i32; n];
    let mut esc_in = vec![-1i32; n];
    for outbound in [true, false] {
        for (code, ride_share) in [(1i32, true), (0i32, false)] {
            let sel: Vec<&Bundle> = bundles
                .iter()
                .filter(|b| b.outbound == outbound && b.ride_share == ride_share)
                .collect();
            let children: HashSet<i64> = sel
                .iter()
                .flat_map(|b| b.children.iter().map(|c| c.child))
                .collect();
            let target = if outbound { &mut esc_out } else { &mut esc_in };
            for i in 0..n {
                if tour_type[i].as_deref() == Some("school")
                    && tour_num[i] == 1
                    && children.contains(&person[i])
                {
                    target[i] = code;
                }
            }
            for b in &sel {
                let id = b.chauf_tour_id.expect("set before");
                let Some(&r) = pos.get(&id) else {
                    bail!("chauffeur tour {id} is not a tour");
                };
                target[r] = code;
            }
        }
    }
    out.set("school_esc_outbound", cat(&ESCORT_TYPES, esc_out))?;
    out.set("school_esc_inbound", cat(&ESCORT_TYPES, esc_in))?;

    // :651-656: the first bundle's count for each chauffeur tour.
    let mut num = vec![f64::NAN; n];
    let mut seen = HashSet::new();
    for b in bundles {
        let id = b.chauf_tour_id.expect("set before");
        if seen.insert(id) {
            num[pos[&id]] = b.num_escortees as f64;
        }
    }
    out.set("num_escortees", Column::F64(num))?;

    // :659-680: escorted tours start at the first school start (outbound)
    // and end at the last school end (inbound).
    let mut start = ints(out.column("start")?, "tours.start")?;
    let mut end = ints(out.column("end")?, "tours.end")?;
    let n_children = bundles.first().map_or(0, |b| b.children.len());
    for slot in 0..=n_children {
        let id_of = |b: &Bundle| -> Option<i64> {
            if slot < n_children {
                b.children[slot].tour_id
            } else {
                b.chauf_tour_id
            }
        };
        for outbound in [true, false] {
            let mut done = HashSet::new();
            for b in bundles.iter().filter(|b| b.outbound == outbound) {
                let Some(id) = id_of(b).filter(|&x| x > 1) else {
                    continue;
                };
                if !done.insert(id) {
                    bail!("tour {id} is in two bundles of one direction");
                }
                let Some(&r) = pos.get(&id) else {
                    bail!("escorted tour {id} is not a tour");
                };
                if outbound {
                    start[r] = split_int(
                        b.school_starts.split('_').next().expect("one"),
                        "school_starts",
                    )?;
                } else {
                    end[r] = split_int(
                        b.school_ends.split('_').next_back().expect("one"),
                        "school_ends",
                    )?;
                }
            }
        }
    }
    // :682-683
    for i in 0..n {
        if start[i] > end[i] {
            end[i] = start[i];
        }
    }
    let start_dtype = out.column("start")?.dtype();
    let cast = |v: &[i64]| -> Column {
        match start_dtype {
            DType::I8 => Column::I8(v.iter().map(|&x| x as i8).collect()),
            _ => Column::I64(v.to_vec()),
        }
    };
    out.set("start", cast(&start))?;
    out.set("end", cast(&end))?;

    // :686-699: tdd from start and end.
    let (a_start, a_end) = crate::steps::tables::tdd_alts(p)?;
    let tdd_of: HashMap<(i64, i64), i64> = a_start
        .iter()
        .zip(&a_end)
        .enumerate()
        .map(|(i, (&s, &e))| ((s, e), i as i64))
        .collect();
    let tdd: Vec<i64> = start
        .iter()
        .zip(&end)
        .map(|(s, e)| {
            tdd_of.get(&(*s, *e)).copied().ok_or_else(|| {
                Error::new(format!("Tours have missing tdd values: start {s} end {e}"))
            })
        })
        .collect::<Result<_>>()?;
    if out.has("tdd") {
        out.drop("tdd").map_err(|e| Error::new(e.to_string()))?;
    }
    out.set("tdd", Column::I64(tdd))?;
    Ok(out)
}

fn bools(c: &Column, what: &str) -> Result<Vec<bool>> {
    match c {
        Column::Bool(v) => Ok(v.clone()),
        other => bail!("{what} is {}, not bool", other.dtype()),
    }
}

/// Labels of `column` for the rows whose `label_col` is one of `values`.
fn tours_where(tours: &Table, column: &str, values: &[&str]) -> Result<Vec<bool>> {
    let l = labels(tours.column(column)?, column)?;
    Ok(l.iter()
        .map(|x| x.as_deref().is_some_and(|s| values.contains(&s)))
        .collect())
}

/// `merge_school_escort_trips_into_pipeline`
/// (`school_escort_tours_trips.py:704-857`), run at the end of
/// `stop_frequency`:
///
/// 1. Trips stop frequency made on an escorted half tour are dropped
///    (`:722-736`), and so are the escort trips of the other half of a pure
///    escort tour, which stop frequency already made (`:738-758`).
/// 2. The escort trips (`failed` false) join the trips with their
///    `escort_participants`, `school_escort_direction`, and
///    `school_escort_trip_id`; `primary_purpose` takes the sorted union of
///    both sides' categories first (`:760-790`).
/// 3. Trips are sorted by household, tour, outbound first, and trip number,
///    renumbered within each tour and direction, and given trip IDs
///    (`:792-814`); the escort trips get the same IDs (`:815-834`).
/// 4. Each tour's `stop_frequency` is recounted from its trips
///    (`:842-855`).
pub fn merge_school_escort_trips_into_pipeline(p: &mut Pipeline) -> Result<()> {
    let se = p.dataframe("school_escort_trips")?;
    let mut tours = p.dataframe("tours")?;
    let trips = p.dataframe("trips")?;
    if se.is_empty() {
        // school_escort_tours_trips.py:709-720: no renumbering or tour
        // changes in this branch. pd.NA creates object columns.
        let mut trips = trips;
        for c in [
            "escort_participants",
            "school_escort_direction",
            "school_escort_trip_id",
        ] {
            trips.set(c, Column::Str(vec![None; trips.len()]))?;
        }
        return p.add_table(trips);
    }
    let tour_ids = tours.index().to_vec();
    let set_of = |mask: &[bool]| -> HashSet<i64> {
        tour_ids
            .iter()
            .zip(mask)
            .filter(|(_, m)| **m)
            .map(|(t, _)| *t)
            .collect()
    };
    // :723-736
    let out_se = set_of(&tours_where(&tours, "school_esc_outbound", &ESCORT_TYPES)?);
    let inb_se = set_of(&tours_where(&tours, "school_esc_inbound", &ESCORT_TYPES)?);
    let t_tour = ints(trips.column("tour_id")?, "trips.tour_id")?;
    let t_out = bools(trips.column("outbound")?, "trips.outbound")?;
    let keep: Vec<usize> = (0..trips.len())
        .filter(|&i| {
            !(out_se.contains(&t_tour[i]) && t_out[i])
                && !(inb_se.contains(&t_tour[i]) && !t_out[i])
        })
        .collect();
    let trips = trips.take(&keep);
    // :739-758
    let escort = tours_where(&tours, "primary_purpose", &["escort"])?;
    let pe_in = tours_where(&tours, "school_esc_inbound", &["pure_escort"])?;
    let pe_out = tours_where(&tours, "school_esc_outbound", &["pure_escort"])?;
    let inb_chauf_pe = set_of(
        &pe_in
            .iter()
            .zip(&escort)
            .map(|(a, b)| *a && *b)
            .collect::<Vec<_>>(),
    );
    let out_chauf_pe = set_of(
        &pe_out
            .iter()
            .zip(&escort)
            .map(|(a, b)| *a && *b)
            .collect::<Vec<_>>(),
    );
    let s_tour = ints(se.column("tour_id")?, "school_escort_trips.tour_id")?;
    let s_out = bools(se.column("outbound")?, "school_escort_trips.outbound")?;
    let keep: Vec<usize> = (0..se.len())
        .filter(|&i| {
            !(inb_chauf_pe.contains(&s_tour[i]) && s_out[i])
                && !(out_chauf_pe.contains(&s_tour[i]) && !s_out[i])
        })
        .collect();
    let mut se = se.take(&keep);
    // :761
    se.set("failed", Column::Bool(vec![false; se.len()]))?;
    // :764-776: shared categorical columns get the sorted union of categories.
    for c in trips.column_names().to_vec() {
        if !se.has(&c) {
            continue;
        }
        if let (Column::Cat { categories: a, .. }, Column::Cat { categories: b, .. }) =
            (trips.column(&c)?.clone(), se.column(&c)?.clone())
        {
            let mut u: Vec<String> = a.iter().chain(&b).cloned().collect();
            u.sort();
            u.dedup();
            let x = cat_owned(&u, &labels(se.column(&c)?, &c)?);
            se.set(&c, x)?;
        }
    }
    let mut trips = trips;
    for c in trips.column_names().to_vec() {
        if let (Column::Cat { .. }, Ok(Column::Cat { categories, .. })) =
            (trips.column(&c)?.clone(), se.column(&c).cloned())
        {
            let x = cat_owned(&categories, &labels(trips.column(&c)?, &c)?);
            trips.set(&c, x)?;
        }
    }

    // :778-799: concatenate, sort, and renumber.
    let n_t = trips.len();
    let n = n_t + se.len();
    let hh: Vec<i64> = ints(trips.column("household_id")?, "trips.household_id")?
        .into_iter()
        .chain(ints(
            se.column("household_id")?,
            "school_escort_trips.household_id",
        )?)
        .collect();
    let tour: Vec<i64> = ints(trips.column("tour_id")?, "trips.tour_id")?
        .into_iter()
        .chain(ints(se.column("tour_id")?, "school_escort_trips.tour_id")?)
        .collect();
    let outbound: Vec<bool> = bools(trips.column("outbound")?, "trips.outbound")?
        .into_iter()
        .chain(bools(
            se.column("outbound")?,
            "school_escort_trips.outbound",
        )?)
        .collect();
    let trip_num: Vec<i64> = ints(trips.column("trip_num")?, "trips.trip_num")?
        .into_iter()
        .chain(ints(
            se.column("trip_num")?,
            "school_escort_trips.trip_num",
        )?)
        .collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (hh[i], tour[i], !outbound[i], trip_num[i]));
    let part = |i: usize| -> (bool, usize) { if i < n_t { (true, i) } else { (false, i - n_t) } };
    let mut out = Table::new("trips", "trip_id", vec![0; n]);
    for c in trips.column_names() {
        let a = trips.column(c)?;
        let b = se.column(c)?;
        let col = match c.as_str() {
            // :802-804: outbound as bool, origin and destination as int.
            "destination" | "origin" => {
                let fa = a
                    .to_f64()
                    .ok_or_else(|| Error::new(format!("trips.{c} is not numeric")))?;
                let fb = b
                    .to_f64()
                    .ok_or_else(|| Error::new(format!("school_escort_trips.{c} is not numeric")))?;
                Column::I64(
                    order
                        .iter()
                        .map(|&i| match part(i) {
                            (true, r) => fa[r],
                            (false, r) => fb[r],
                        } as i64)
                        .collect(),
                )
            }
            _ => {
                let joined =
                    crate::tours::table::concat_rows(&single(&trips, c)?, &single(&se, c)?)?;
                joined.column(c)?.take(&order)
            }
        };
        out.set(c, col)?;
    }
    // :797-799
    let sorted_keys: Vec<(i64, bool)> = order.iter().map(|&i| (tour[i], outbound[i])).collect();
    let asc = cumcount(&sorted_keys);
    let desc = cumcount_desc(&sorted_keys);
    out.set("trip_num", Column::I64(asc.iter().map(|a| a + 1).collect()))?;
    out.set(
        "trip_count",
        Column::I64(asc.iter().zip(&desc).map(|(a, d)| a + 1 + d).collect()),
    )?;
    let ep = labels(se.column("escort_participants")?, "escort_participants")?;
    let dir = labels(
        se.column("school_escort_direction")?,
        "school_escort_direction",
    )?;
    out.set(
        "escort_participants",
        Column::Str(
            order
                .iter()
                .map(|&i| match part(i) {
                    (true, _) => None,
                    (false, r) => ep[r].clone(),
                })
                .collect(),
        ),
    )?;
    out.set(
        "school_escort_direction",
        cat_owned(
            &DIRECTIONS.map(String::from),
            &order
                .iter()
                .map(|&i| match part(i) {
                    (true, _) => None,
                    (false, r) => dir[r].clone(),
                })
                .collect::<Vec<_>>(),
        ),
    )?;
    // :814
    let max_trips_per_leg = crate::tours::canonical_ids::determine_max_trips_per_leg(p)?;
    crate::tours::canonical_ids::set_trip_index_with(&mut out, "tour_id", max_trips_per_leg)?;
    // :815-831: the escort trips take the IDs their rows got.
    let mut se_ids = vec![0i64; se.len()];
    for (k, &i) in order.iter().enumerate() {
        if let (false, r) = part(i) {
            se_ids[r] = out.index()[k];
        }
    }
    let mut se_out = Table::new("school_escort_trips", "trip_id", se_ids);
    for c in se.column_names() {
        se_out.set(c, se.column(c)?.clone())?;
    }
    // :837-840
    p.add_table(out.clone())?;
    p.drop_channel("trips");
    p.add_channel("trips", &out)?;
    p.add_table(se_out)?;

    // :843-855: each tour's stop frequency from its trips.
    let o_tour = ints(out.column("tour_id")?, "trips.tour_id")?;
    let o_out = bools(out.column("outbound")?, "trips.outbound")?;
    let mut counts: HashMap<i64, (Option<i64>, Option<i64>)> = HashMap::new();
    for (t, o) in o_tour.iter().zip(&o_out) {
        let e = counts.entry(*t).or_default();
        let slot = if *o { &mut e.0 } else { &mut e.1 };
        *slot = Some(slot.unwrap_or(0) + 1);
    }
    let Column::Cat {
        codes,
        categories,
        ordered,
    } = tours.column("stop_frequency")?.clone()
    else {
        bail!("tours.stop_frequency is not categorical");
    };
    let mut codes = codes;
    let pos = positions(&tours)?;
    for (t, (o, i)) in &counts {
        let Some(&r) = pos.get(t) else {
            bail!("trips of tour {t}, which is not a tour");
        };
        codes[r] = match (o, i) {
            (Some(o), Some(i)) => {
                let label = format!("{}out_{}in", o - 1, i - 1);
                let Some(k) = categories.iter().position(|c| *c == label) else {
                    bail!(
                        "Cannot setitem on a Categorical with a new category ({label}), set the categories first (tour {t})"
                    );
                };
                k as i32
            }
            // A Series sum with a tour missing on one side is NaN.
            _ => -1,
        };
    }
    tours.set(
        "stop_frequency",
        Column::Cat {
            codes,
            categories,
            ordered,
        },
    )?;
    p.add_table(tours)
}

/// `split_out_school_escorting_trips` (`school_escort_tours_trips.py:951-958`):
/// the trips that are not escort trips and those that are (their IDs are
/// in `school_escort_trips`), each in trips order.
pub fn split_out_school_escorting_trips(p: &Pipeline, trips: &Table) -> Result<(Table, Table)> {
    let se: HashSet<i64> = p
        .table("school_escort_trips")?
        .index()
        .iter()
        .copied()
        .collect();
    let (mut rest, mut esc) = (Vec::new(), Vec::new());
    for (i, id) in trips.index().iter().enumerate() {
        if se.contains(id) {
            esc.push(i);
        } else {
            rest.push(i);
        }
    }
    Ok((trips.take(&rest), trips.take(&esc)))
}

/// `pd.concat([trips_df, se_trips_df]).reindex(full_trips_index)`: the two
/// parts together again in the original trips order, with pandas' concat
/// dtype rules (`trip_purpose.py:349-351`, `trip_scheduling.py:675-677`,
/// `trip_destination.py:1730-1732`).
pub fn rejoin_school_escorting_trips(
    full_index: &[i64],
    rest: &Table,
    esc: &Table,
) -> Result<Table> {
    let joined = crate::tours::table::concat_rows(rest, esc)?;
    let pos = positions(&joined)?;
    let rows: Vec<usize> = full_index
        .iter()
        .map(|id| {
            pos.get(id)
                .copied()
                .ok_or_else(|| Error::new(format!("trip {id} went missing")))
        })
        .collect::<Result<_>>()?;
    Ok(joined.take(&rows))
}

/// A column of `school_escort_trips` for the given trip IDs
/// (`reindex(school_escort_trips.<column>, se_trips_df.index)`).
pub fn school_escort_trip_column(p: &Pipeline, column: &str, ids: &[i64]) -> Result<Column> {
    let se = p.table("school_escort_trips")?;
    let pos = positions(se)?;
    let rows: Vec<usize> = ids
        .iter()
        .map(|id| {
            pos.get(id)
                .copied()
                .ok_or_else(|| Error::new(format!("trip {id} is not a school escort trip")))
        })
        .collect::<Result<_>>()?;
    Ok(se.column(column)?.take(&rows))
}

/// `force_escortee_trip_modes_to_match_chauffeur`
/// (`school_escort_tours_trips.py:996-1089`), as upstream writes it.
///
/// The escort trips are merged with themselves (`:1007-1038`): a trip on
/// the left matches every escort trip on the right with the same origin,
/// destination, departure, and riders whose `chauf_tour_id` is the left
/// trip's `tour_id`. Only a chauffeur's trip has a tour that is some trip's
/// `chauf_tour_id`, so only chauffeurs' trips match, and they match their
/// own trip and the children's trips on the same leg. Each match writes the
/// matched trip's mode onto the left trip, in merge order, so the last
/// match stays (`:1041-1045`): a chauffeur's trip takes the mode of the
/// last child riding with them in trips order, and the children keep their
/// own modes. This is the reverse of the function's name and comments; it
/// is ported as written.
pub fn force_escortee_trip_modes_to_match_chauffeur(p: &Pipeline, trips: &mut Table) -> Result<()> {
    let se = p.table("school_escort_trips")?;
    let se_ids: HashSet<i64> = se.index().iter().copied().collect();
    let se_pos = positions(se)?;
    let chauf = opt_ints(
        se.column("chauf_tour_id")?,
        "school_escort_trips.chauf_tour_id",
    )?;
    let origin = ints(trips.column("origin")?, "trips.origin")?;
    let dest = ints(trips.column("destination")?, "trips.destination")?;
    let depart = ints(trips.column("depart")?, "trips.depart")?;
    let tour = ints(trips.column("tour_id")?, "trips.tour_id")?;
    let ep = labels(
        trips.column("escort_participants")?,
        "trips.escort_participants",
    )?;
    let Column::Cat {
        codes,
        categories,
        ordered,
    } = trips.column("trip_mode")?.clone()
    else {
        bail!("trips.trip_mode is not categorical");
    };
    // :1000: the escort trips, in trips order.
    let rows: Vec<usize> = (0..trips.len())
        .filter(|&i| se_ids.contains(&trips.index()[i]))
        .collect();
    type Key = (i64, i64, i64, Option<String>, i64);
    // The right side, by merge key: rows in order.
    let mut right: HashMap<Key, Vec<usize>> = HashMap::new();
    for &i in &rows {
        let Some(c) = chauf[se_pos[&trips.index()[i]]] else {
            continue;
        };
        right
            .entry((origin[i], dest[i], depart[i], ep[i].clone(), c))
            .or_default()
            .push(i);
    }
    let before = codes.clone();
    let mut codes = codes;
    for &i in &rows {
        let key = (origin[i], dest[i], depart[i], ep[i].clone(), tour[i]);
        if let Some(matches) = right.get(&key) {
            for &r in matches {
                // :1041: trip_mode_chauf that is NaN is left out.
                if before[r] >= 0 {
                    codes[i] = before[r];
                }
            }
        }
    }
    let missing = codes.iter().filter(|&&c| c < 0).count();
    if missing > 0 && !p.skip_failed_choices()? {
        bail!("Missing trip mode for {missing} trips");
    }
    trips.set(
        "trip_mode",
        Column::Cat {
            codes,
            categories,
            ordered,
        },
    )?;
    Ok(())
}

/// One column of a table as a table of its own.
fn single(t: &Table, c: &str) -> Result<Table> {
    let mut out = Table::new(t.name(), t.index_name(), t.index().to_vec());
    out.set(c, t.column(c)?.clone())?;
    Ok(out)
}

/// `force_escortee_tour_modes_to_match_chauffeur`
/// (`school_escort_tours_trips.py:961-993`): each escorted child's school
/// tour takes the tour mode of its bundle's chauffeur tour. A school tour in
/// two bundles (outbound and inbound) takes the mode of the later bundle in
/// `escort_bundles` order, because the assignment goes by position with
/// repeated labels and the last write stays (upstream's FIXME at `:962`).
pub fn force_escortee_tour_modes_to_match_chauffeur(p: &Pipeline, tours: &mut Table) -> Result<()> {
    let bundles = p.table("escort_bundles")?;
    if bundles.is_empty() {
        return Ok(());
    }
    let school_tour_ids = labels(
        bundles.column("school_tour_ids")?,
        "escort_bundles.school_tour_ids",
    )?;
    let chauf = opt_ints(
        bundles.column("chauf_tour_id")?,
        "escort_bundles.chauf_tour_id",
    )?;
    let pos = positions(tours)?;
    let Column::Cat {
        codes,
        categories,
        ordered,
    } = tours.column("tour_mode")?.clone()
    else {
        bail!("tours.tour_mode is not categorical");
    };
    // :974: the chauffeurs' modes are read before any is overwritten.
    let before = codes.clone();
    let mut codes = codes;
    for (ids, c) in school_tour_ids.iter().zip(&chauf) {
        // reindex(tours.tour_mode, chauf_tour_id): NaN for a missing tour.
        let mode = c.and_then(|c| pos.get(&c)).map_or(-1, |&r| before[r]);
        for id in ids.as_deref().unwrap_or("").split('_') {
            let id = split_int(id, "school_tour_ids")?;
            let Some(&r) = pos.get(&id) else {
                bail!("school tour {id} of an escort bundle is not a tour");
            };
            codes[r] = mode;
        }
    }
    if codes.iter().any(|&c| c < 0) {
        bail!("Missing tour mode for some tours after matching escortees to chauffeurs");
    }
    tours.set(
        "tour_mode",
        Column::Cat {
            codes,
            categories,
            ordered,
        },
    )?;
    Ok(())
}

/// `recompute_tour_count_statistics` (`school_escort_tours_trips.py:860-879`):
/// renumber every tour in tours order, by person and tour type
/// (`tour_type_num`, `tour_type_count`) and by person (`tour_num`,
/// `tour_count`), as int8.
pub fn recompute_tour_count_statistics(p: &mut Pipeline) -> Result<()> {
    let mut tours = p.dataframe("tours")?;
    let person = ints(tours.column("person_id")?, "tours.person_id")?;
    let tour_type = labels(tours.column("tour_type")?, "tours.tour_type")?;
    let by_type: Vec<(i64, Option<String>)> = person
        .iter()
        .copied()
        .zip(tour_type.iter().cloned())
        .collect();
    let int8 = |v: Vec<i64>| Column::I8(v.into_iter().map(|x| x as i8).collect());
    let (num, rest) = (cumcount(&by_type), cumcount_desc(&by_type));
    tours.set("tour_type_num", int8(num.iter().map(|a| a + 1).collect()))?;
    tours.set(
        "tour_type_count",
        int8(num.iter().zip(&rest).map(|(a, d)| a + 1 + d).collect()),
    )?;
    let (num, rest) = (cumcount(&person), cumcount_desc(&person));
    tours.set("tour_num", int8(num.iter().map(|a| a + 1).collect()))?;
    tours.set(
        "tour_count",
        int8(num.iter().zip(&rest).map(|(a, d)| a + 1 + d).collect()),
    )?;
    p.add_table(tours)
}

// ----------------------------------------------------------------------
// the step
// ----------------------------------------------------------------------

/// `school_escorting` (`abm/models/school_escorting.py:450-740`).
pub fn school_escorting(p: &mut Pipeline) -> Result<()> {
    let trace_label = "school_escorting_simulate";
    let s = SchoolEscortSettings::read(p)?;
    if s.alts_preprocessor.is_some() {
        bail!("{SETTINGS_FILE}: alts_preprocessor is not supported");
    }
    let mut households = p.dataframe("households")?;
    let merged = crate::steps::tables::households_merged(p)?;
    let persons = p.dataframe("persons")?;
    let tours = p.dataframe("tours")?;

    // school_escorting.py:492
    let alts = EscortAlts::read(p, &s.alts, s.num_escortees, s.num_chaperones)?;
    // :494-498
    let mut choosers = determine_escorting_participants(&merged, &persons, &s)?;
    let dtypes = StageDtypes {
        bundle_child_int: (1..=s.num_escortees)
            .map(|i| {
                choosers
                    .column(&format!("child_id{i}"))
                    .map(|c| c.dtype() == DType::I64)
                    .map_err(|e| Error::new(e.to_string()))
            })
            .collect::<Result<_>>()?,
    };
    // :500-502
    let constants: Vec<(String, Value)> = mapping_names(&s.constants).into_iter().collect();
    let tl = TourLookups::read(&tours)?;

    let mut stage_bundles: Vec<(Bundle, i64)> = Vec::new();
    let mut choices: Vec<i64> = Vec::new();
    for (stage_num, stage) in STAGES.iter().enumerate() {
        let stage_trace_label = format!("{trace_label}_{stage}");
        // :525-533
        let (spec_file, coef_file) = &s.specs[stage_num];
        let spec = p.config().spec(spec_file)?;
        let coefficients = p.config().coefficients(coef_file)?;
        let spec = p.config().coefficient_matrix(&spec, &coefficients)?;
        // :546-549
        if stage_num >= 1 {
            add_prev_choices(&mut choosers, &choices, &alts, STAGES[stage_num - 1])?;
        }
        // :551: locals_dict.update(coefficients_df) binds the coefficient
        // frame's column names ("value", "constrain"); no spec reads them.
        // :555-564
        annotate_preprocessor(
            p,
            &mut choosers,
            s.preprocessors[stage_num].as_ref(),
            &constants,
        )?;
        // :594-606
        let frame = Frame::from_table(&choosers);
        let result = interaction_simulate(
            p,
            &InteractionSimulateCall {
                choosers: &frame,
                alternatives: &alts.frame,
                spec: &spec,
                uses_skims: false,
                locals: &constants,
                sample_size: None,
                trace_label: &stage_trace_label,
            },
        )?;
        if result.chooser_ids != choosers.index() {
            bail!("{stage_trace_label}: choices are not in chooser order");
        }
        choices = result.choices;
        // :618-622: reindexing integer choices introduces float64 only
        // when a household is absent. fillna retains that float dtype.
        let by_hh: HashMap<i64, i64> = choosers
            .index()
            .iter()
            .copied()
            .zip(choices.iter().copied())
            .collect();
        let col: Vec<f64> = households
            .index()
            .iter()
            .map(|h| by_hh.get(h).copied().unwrap_or(s.no_escorting_alternative) as f64)
            .collect();
        let col = if households.index().iter().all(|h| by_hh.contains_key(h)) {
            Column::I64(col.into_iter().map(|v| v as i64).collect())
        } else {
            Column::F64(col)
        };
        households.set(&format!("school_escorting_{stage}"), col)?;
        // :634-644
        if stage_num >= 1 {
            let bc = BundleChoosers::read(&choosers, &s)?;
            let outbound = stage.contains("outbound");
            let made = bundles_for_stage(&bc, &choices, &alts, &tl, outbound)?;
            // The stage's row labels: positions among the escorting
            // choosers, repeated per bundle (:186-190).
            let mut label = -1i64;
            let mut last_hh = None;
            for b in made {
                if last_hh != Some(b.household_id) {
                    label += 1;
                    last_hh = Some(b.household_id);
                }
                stage_bundles.push((b, label));
            }
        }
    }

    let (new_tours, bundles_t, se_tours, trips_t) = if stage_bundles.is_empty() {
        // school_escorting.py:678-705: the normal no-escorting outcome.
        // Keep object columns for pd.NA, and the upstream empty schemas.
        let mut new_tours = tours.clone();
        for c in [
            "school_esc_outbound",
            "school_esc_inbound",
            "school_escort_direction",
            "next_pure_escort_start",
        ] {
            new_tours.set(c, Column::Str(vec![None; tours.len()]))?;
        }
        let mut se_tours = Table::new("school_escort_tours", "", vec![]);
        for c in new_tours.column_names() {
            // pandas reindex of this empty object-valued destination
            // supplies numeric NaN to np.where in the downstream
            // destination annotation. Hold its empty numeric form here;
            // side-table dtypes are not part of the parity contract.
            let col = if c == "destination" {
                Column::F64(vec![])
            } else {
                Column::Str(vec![])
            };
            se_tours.set(c, col)?;
        }
        let mut bundles_t = bundles_table(
            "escort_bundles",
            "",
            vec![],
            &[],
            &dtypes,
            &tl.tour_type_categories,
            false,
        )?;
        // Empty bundles never reach assign_school_escort_bundle_ids.
        bundles_t
            .drop("bundle_id")
            .map_err(|e| Error::new(e.to_string()))?;
        let mut trips_t = Table::new("school_escort_trips", "", vec![]);
        for c in [
            "household_id",
            "person_id",
            "tour_id",
            "trip_id",
            "outbound",
            "depart",
            "purpose",
            "destination",
            "escort_participants",
            "chauf_tour_id",
            "primary_purpose",
        ] {
            let col = if c == "purpose" || c == "primary_purpose" {
                cat_owned(&tl.tour_type_categories, &[])
            } else {
                Column::Str(vec![])
            };
            trips_t.set(c, col)?;
        }
        (new_tours, bundles_t, se_tours, trips_t)
    } else {
        // :650
        assign_bundle_ids(&mut stage_bundles)?;
        let mut bundles: Vec<Bundle> = stage_bundles.into_iter().map(|(b, _)| b).collect();
        // :652-666
        let (pe, _) = pure_escort_tours(p, &bundles)?;
        let pe_tour_of: HashMap<usize, i64> = pe.iter().map(|t| (t.bundle, t.tour_id)).collect();
        for (i, b) in bundles.iter_mut().enumerate() {
            b.chauf_tour_id = if b.ride_share {
                b.first_mand_tour_id
            } else {
                pe_tour_of.get(&i).copied()
            };
            if b.chauf_tour_id.is_none() {
                bail!(
                    "chauf_tour_id is null for bundle {}. Check availability conditions.",
                    b.bundle_id
                );
            }
        }
        let se_tours =
            school_escort_tours_table(&pe, &bundles, &dtypes, &tours, &tl.tour_type_categories)?;
        // :668-673
        let new_tours = tours_after_escorting(p, &tours, &se_tours, &bundles)?;
        let trips = school_escort_trips(&bundles)?;
        let refs: Vec<&Bundle> = bundles.iter().collect();
        let bundles_t = bundles_table(
            "escort_bundles",
            "",
            (0..bundles.len() as i64).collect(),
            &refs,
            &dtypes,
            &tl.tour_type_categories,
            true,
        )?;
        let trips_t = trips_table(&trips, &bundles_t, &tl.tour_type_categories)?;
        (new_tours, bundles_t, se_tours, trips_t)
    };

    // :708-715
    p.add_table(households)?;
    p.add_table(new_tours.clone())?;
    p.drop_channel("tours");
    p.add_channel("tours", &new_tours)?;
    p.add_table(bundles_t)?;
    p.add_table(se_tours)?;
    p.add_table(trips_t)?;

    // :717-732: every tour onto the person timetable, one tour number of one
    // category at a time.
    let alts_tdd = crate::scheduling::timetable::tdd_alts(p)?;
    let (mut tt, index_name) = crate::scheduling::timetable::person_timetable(p, &alts_tdd)?;
    let category = labels(new_tours.column("tour_category")?, "tours.tour_category")?;
    let tour_num = ints(new_tours.column("tour_num")?, "tours.tour_num")?;
    let person = ints(new_tours.column("person_id")?, "tours.person_id")?;
    let tdd = ints(new_tours.column("tdd")?, "tours.tdd")?;
    let mut categories: Vec<Option<String>> = Vec::new();
    for c in &category {
        if !categories.contains(c) {
            categories.push(c.clone());
        }
    }
    for c in &categories {
        let mut nums: Vec<i64> = (0..new_tours.len())
            .filter(|&i| category[i] == *c)
            .map(|i| tour_num[i])
            .collect();
        nums.sort_unstable();
        nums.dedup();
        for k in nums {
            let rows: Vec<usize> = (0..new_tours.len())
                .filter(|&i| category[i] == *c && tour_num[i] == k)
                .collect();
            let ids: Vec<i64> = rows.iter().map(|&i| person[i]).collect();
            let tdds: Vec<i64> = rows.iter().map(|&i| tdd[i]).collect();
            tt.assign(&ids, &tdds)
                .map_err(|e| Error::new(format!("timetable: {e}")))?;
        }
    }
    crate::scheduling::timetable::replace_table(p, &tt, &index_name)?;
    // :734-740: annotate_tables with the step's settings, which name none.
    Ok(())
}

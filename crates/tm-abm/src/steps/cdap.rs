//! `cdap_simulate`, the coordinated daily activity pattern model
//! (`abm/models/cdap.py` and `abm/models/util/cdap.py`).
//!
//! Each person gets a pattern: `M` (mandatory), `N` (non-mandatory), or `H`
//! (home). Household members choose jointly:
//!
//! 1. [`rank`]: rank members (two workers, three children, random
//!    backfill), one uniform per person from the persons channel.
//! 2. Individual utilities from `cdap_indiv_and_hhsize1.csv` for members
//!    ranked 1 to 5 (simple simulate, float32 coefficients).
//! 3. For each household size 1 to 5 (5 includes larger households): one
//!    chooser row per household with each member's utilities and person
//!    types, the interaction spec for that size ([`spec`], float64
//!    coefficients), MNL probabilities, and one pattern per household drawn
//!    from the households channel.
//! 4. Members ranked above 5 draw a pattern from fixed proportions by person
//!    type, a second uniform from the persons channel.
//! 5. `persons.cdap_activity` (categorical `["", "M", "N", "H"]`), then the
//!    persons and households annotations.
//!
//! Not ported: the joint-tour alternatives (`ADD_JOINT_TOUR_UTILITY`,
//! `build_cdap_joint_spec`), explicit error terms
//! (`use_explicit_error_terms`), estimation mode, and tracing. Each is
//! refused with an error when switched on. `prototype_mtc` uses none of
//! them.

pub mod rank;
pub mod spec;

use std::collections::HashMap;
use std::rc::Rc;

use tm_choice::logit::{ProbsOptions, draw_and_make_choices, utils_to_probs};
use tm_choice::{FailedRows, MatrixRef};
use tm_core::table::{Column, Table};
use tm_expr::value::{Frame, Index};
use tm_expr::{Value, simulate as expr_simulate};

use crate::config::{CoefficientMatrix, ModelSettings, Preprocessor, Spec};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::pandas_csv::Cell;
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::simulate::eval_utilities;
use crate::steps::tables::persons_merged;
use crate::yaml;

use rank::{RankInputs, assign_cdap_rank};
use spec::{CdapSpec, InteractionCoefficients, MAX_HHSIZE, MAX_INTERACTION_CARDINALITY};

/// `cdap_activity` categories, in this order (`cdap.py:256`).
pub const CDAP_CATEGORIES: [&str; 4] = ["", "M", "N", "H"];

/// `CdapSettings` (`abm/models/cdap.py:30-48`).
#[derive(Clone, Debug)]
pub struct CdapSettings {
    /// `PERSON_TYPE_MAP["WORKER"]` and `["CHILD"]`.
    pub worker_ptypes: Vec<i64>,
    pub child_ptypes: Vec<i64>,
    pub indiv_and_hhsize1_spec: String,
    pub interaction_coefficients: String,
    pub fixed_relative_proportions_spec: String,
    pub coefficients: String,
    pub constants: yaml::Mapping,
    pub preprocessor: Option<Preprocessor>,
    pub annotate_persons: Option<Preprocessor>,
    pub annotate_households: Option<Preprocessor>,
}

fn int_list(v: &yaml::Value, what: &str) -> Result<Vec<i64>> {
    let Some(items) = v.as_seq() else {
        bail!("cdap.yaml: {what} must be a list of person types");
    };
    items
        .iter()
        .map(|i| {
            i.as_i64().ok_or_else(|| {
                Error::new(format!("cdap.yaml: {what} item {i:?} is not an integer"))
            })
        })
        .collect()
}

impl CdapSettings {
    pub fn from_settings(s: &ModelSettings) -> Result<CdapSettings> {
        // Joint-tour alternatives are not ported (cdap.py:123-131, 165-177).
        if s.opt_bool("ADD_JOINT_TOUR_UTILITY")?.unwrap_or(false) {
            bail!(
                "cdap.yaml: ADD_JOINT_TOUR_UTILITY (joint-tour alternatives in CDAP) is not implemented"
            );
        }
        if s.get("JOINT_TOUR_USEFUL_COLUMNS")
            .is_some_and(|v| !v.is_null())
        {
            bail!("cdap.yaml: JOINT_TOUR_USEFUL_COLUMNS is not supported");
        }
        let Some(map) = s.get("PERSON_TYPE_MAP").and_then(|v| v.as_map()) else {
            bail!("cdap.yaml: PERSON_TYPE_MAP is required and must be a mapping");
        };
        let group = |key: &str| -> Result<Vec<i64>> {
            match map.get(key) {
                Some(v) => int_list(v, &format!("PERSON_TYPE_MAP.{key}")),
                None => bail!("cdap.yaml: PERSON_TYPE_MAP has no '{key}' entry"),
            }
        };
        Ok(CdapSettings {
            worker_ptypes: group("WORKER")?,
            child_ptypes: group("CHILD")?,
            indiv_and_hhsize1_spec: s.req_str("INDIV_AND_HHSIZE1_SPEC")?,
            interaction_coefficients: s
                .opt_str("INTERACTION_COEFFICIENTS")?
                .unwrap_or_else(|| "cdap_interaction_coefficients.csv".to_string()),
            fixed_relative_proportions_spec: s
                .opt_str("FIXED_RELATIVE_PROPORTIONS_SPEC")?
                .unwrap_or_else(|| "cdap_fixed_relative_proportions.csv".to_string()),
            coefficients: s.req_str("COEFFICIENTS")?,
            constants: s.constants()?,
            preprocessor: s.preprocessor("preprocessor")?,
            annotate_persons: s.preprocessor("annotate_persons")?,
            annotate_households: s.preprocessor("annotate_households")?,
        })
    }
}

/// Everything `cdap_simulate` reads from the config folders, prepared as
/// upstream prepares it before any chooser is touched (`cdap.py:78-177`).
pub struct CdapModel {
    pub settings: CdapSettings,
    /// The individual spec with float32 coefficients, zero rows dropped
    /// (`simulate.eval_coefficients`).
    pub indiv_spec: CoefficientMatrix,
    pub interaction_coefficients: InteractionCoefficients,
    /// The interaction specs for household sizes 2 to 5, in that order.
    pub specs: Vec<CdapSpec>,
    /// `cdap_fixed_relative_proportions.csv`: expressions, the activity
    /// columns, and float64 proportions.
    pub fixed_expressions: Vec<String>,
    pub fixed_columns: Vec<String>,
    pub fixed_values: Vec<Vec<f64>>,
}

/// A spec cell read as a float64 proportion (`read_model_spec` keeps the
/// file's numbers; `fillna(0)` already applied).
fn proportion(c: &Cell, file: &str) -> Result<f64> {
    Ok(match c {
        Cell::Float(f) => *f,
        Cell::Int(i) => *i as f64,
        Cell::Bool(b) => f64::from(u8::from(*b)),
        Cell::Str(s) => bail!("{file}: proportion '{s}' is not a number"),
    })
}

impl CdapModel {
    /// Read the settings, specs, and coefficients, and build the interaction
    /// specs for household sizes 2 to 5 (`cdap.py:153-160`).
    pub fn load(p: &Pipeline) -> Result<CdapModel> {
        let config = p.config();
        let settings = CdapSettings::from_settings(&config.model_settings("cdap.yaml")?)?;
        let coefficients = config.coefficients(&settings.coefficients)?;
        let indiv = config.spec(&settings.indiv_and_hhsize1_spec)?;
        let indiv_spec = config.coefficient_matrix(&indiv, &coefficients)?;
        let interaction_coefficients = InteractionCoefficients::read(
            config,
            &settings.interaction_coefficients,
            &coefficients,
        )?;
        let specs = (2..=MAX_HHSIZE)
            .map(|k| spec::build_cdap_spec(&interaction_coefficients, k))
            .collect::<Result<Vec<_>>>()?;
        let fixed: Spec = config.spec(&settings.fixed_relative_proportions_spec)?;
        let fixed_values = fixed
            .cells
            .iter()
            .map(|row| {
                row.iter()
                    .map(|c| proportion(c, &fixed.file))
                    .collect::<Result<Vec<f64>>>()
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(CdapModel {
            settings,
            indiv_spec,
            interaction_coefficients,
            specs,
            fixed_expressions: fixed.rows.iter().map(|r| r.expression.clone()).collect(),
            fixed_columns: fixed.columns.clone(),
            fixed_values,
        })
    }

    /// The interaction spec for a household size of 2 or more.
    pub fn spec_for(&self, hhsize: usize) -> &CdapSpec {
        &self.specs[hhsize.min(MAX_HHSIZE) - 2]
    }
}

/// Record the households of failed rows as skipped
/// (`report_bad_choices` with `skip_failed_choices`).
fn record_failed(p: &mut Pipeline, label: &str, failed: &[FailedRows], households: &[i64]) {
    for f in failed {
        let ids: Vec<i64> = f.rows.iter().map(|&r| households[r]).collect();
        p.record_skipped_households(label, &ids);
    }
}

/// `alternatives[idx]` with Python's indexing: a failed row's -99 counts
/// from the end, and an index past either end is an `IndexError`
/// (`cdap.py:1016`, `:1163`).
fn alternative_at(alternatives: &[String], idx: i32) -> Result<String> {
    let n = alternatives.len() as i64;
    let i = i64::from(idx);
    let j = if i < 0 { n + i } else { i };
    if !(0..n).contains(&j) {
        bail!("index {idx} is out of bounds for {n} alternatives");
    }
    Ok(alternatives[j as usize].clone())
}

/// Utilities, `utils_to_probs`, and `make_choices` for one set of
/// household choosers (`household_activity_choices`, `cdap.py:1009-1016`).
/// Returns the chosen pattern of each household.
fn choose_patterns(
    p: &mut Pipeline,
    trace_label: &str,
    household_ids: &[i64],
    alternatives: &[String],
    utilities: &[f64],
) -> Result<Vec<String>> {
    let n = household_ids.len();
    let k = alternatives.len();
    let skip = p.skip_failed_choices()?;
    // cdap.py:1002-1007: with explicit error terms, validate_utils and
    // make_choices_utility_based on the households channel.
    if crate::eet::enabled(p)? {
        let mut u = utilities.to_vec();
        let zero = crate::eet::validate_utils(&mut u, k, false);
        let channel = p.channel_for_index("household_id")?.to_string();
        let made = crate::eet::make_choices_utility_based_mnl(
            p,
            &channel,
            household_ids,
            &u,
            k,
            None,
            false,
            vec![zero],
            trace_label,
        )?;
        for f in &made.failed {
            let ids: Vec<i64> = f.rows.iter().map(|&r| household_ids[r]).collect();
            p.record_skipped_households(&format!("{trace_label}.{}", f.label), &ids);
        }
        // cdap.py:1016: utils.columns[idx_choices]
        return made
            .positions
            .iter()
            .map(|&c| alternative_at(alternatives, c as i32))
            .collect();
    }
    let um = MatrixRef::new(utilities, n, k).map_err(|e| Error::new(e.to_string()))?;
    let probs = utils_to_probs(um, ProbsOptions::default(), skip)
        .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
    record_failed(
        p,
        &format!("{trace_label}.utils_to_probs"),
        &probs.failed,
        household_ids,
    );
    // The probabilities are indexed by household_id, so the draw comes from
    // the households channel.
    let channel = p.channel_for_index("household_id")?.to_string();
    let pm = MatrixRef::new(&probs.probs, n, k).map_err(|e| Error::new(e.to_string()))?;
    let (choices, _) = draw_and_make_choices(p.rng_mut(), &channel, household_ids, pm, false, skip)
        .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
    record_failed(
        p,
        &format!("{trace_label}.make_choices.bad_probs"),
        &choices.failed,
        household_ids,
    );
    choices
        .choices
        .iter()
        .map(|&c| alternative_at(alternatives, c))
        .collect()
}

/// The interaction value of a set of members (`add_interaction_column`,
/// `cdap.py:792-811`): their person types as text, concatenated, the
/// characters sorted, read back as an integer (types 1 and 3 give 13).
pub fn interaction_code(ptypes: &[i64]) -> Result<i64> {
    let mut chars: Vec<char> = ptypes
        .iter()
        .flat_map(|t| t.to_string().chars().collect::<Vec<_>>())
        .collect();
    chars.sort_unstable();
    let s: String = chars.into_iter().collect();
    s.parse::<i64>().map_err(|_| {
        Error::new(format!(
            "person types {ptypes:?} give interaction code '{s}', not an integer"
        ))
    })
}

/// The individual utilities of the persons CDAP considers, by person row.
struct IndivUtils {
    /// Rows of the persons frame (cdap_rank <= 5), in persons order.
    rows: Vec<usize>,
    /// M, N, H utilities per row of `rows`.
    m: Vec<f64>,
    n: Vec<f64>,
    h: Vec<f64>,
}

/// `hh_choosers` (`cdap.py:814-904`) for a household size of 2 to 5: one row
/// per household, in the order of its first-ranked member, keeping only
/// households that have a member at every rank up to `hhsize` (the inner
/// merges at `:886`). Columns: each member's person type and M, N, H
/// utilities, every 2- and 3-member interaction code, and `hhsize`.
fn household_choosers(
    hhsize: usize,
    indiv: &IndivUtils,
    household_id: &[i64],
    ptype: &[i64],
    hh_size: &[i64],
    cdap_rank: &[i64],
) -> Result<Frame> {
    let k = hhsize as i64;
    // cdap.py:863-867
    let include = |i: usize| {
        if hhsize < MAX_HHSIZE {
            hh_size[i] == k
        } else {
            hh_size[i] >= k
        }
    };
    // For each household with a member of each rank, the position in
    // `indiv` of that member. pd.merge(on=household_id) is an inner join
    // that keeps the left's order; ranks are unique within a household.
    let mut first: Vec<(i64, usize)> = Vec::new();
    let mut by_rank: Vec<HashMap<i64, usize>> = vec![HashMap::new(); hhsize + 1];
    for (j, &i) in indiv.rows.iter().enumerate() {
        if !include(i) {
            continue;
        }
        let r = cdap_rank[i];
        if r == 1 {
            first.push((household_id[i], j));
        } else if (2..=k).contains(&r) {
            by_rank[r as usize].insert(household_id[i], j);
        }
    }
    let mut ids = Vec::new();
    let mut members: Vec<Vec<usize>> = Vec::new();
    for (hh, j1) in first {
        let mut m = vec![j1];
        for map in by_rank.iter().take(hhsize + 1).skip(2) {
            match map.get(&hh) {
                Some(&j) => m.push(j),
                None => break,
            }
        }
        if m.len() == hhsize {
            ids.push(hh);
            members.push(m);
        }
    }
    let mut f = Frame::new(Index::new(Some("household_id"), ids));
    let nh = members.len();
    let mut ptypes: Vec<Vec<i64>> = Vec::with_capacity(hhsize);
    for pnum in 1..=hhsize {
        let pick = |v: &[f64]| -> Vec<f64> { members.iter().map(|m| v[m[pnum - 1]]).collect() };
        let pt: Vec<i64> = members
            .iter()
            .map(|m| ptype[indiv.rows[m[pnum - 1]]])
            .collect();
        f.set(&format!("ptype_p{pnum}"), Column::I64(pt.clone()));
        f.set(&format!("M_p{pnum}"), Column::F64(pick(&indiv.m)));
        f.set(&format!("N_p{pnum}"), Column::F64(pick(&indiv.n)));
        f.set(&format!("H_p{pnum}"), Column::F64(pick(&indiv.h)));
        ptypes.push(pt);
    }
    // cdap.py:897-899: interaction columns for 2 and 3 members, int64.
    for card in 2..=hhsize.min(MAX_INTERACTION_CARDINALITY) {
        for tup in spec::combinations(hhsize, card) {
            let name = tup
                .iter()
                .map(|p| format!("p{p}"))
                .collect::<Vec<_>>()
                .join("_");
            let codes = (0..nh)
                .map(|h| {
                    let t: Vec<i64> = tup.iter().map(|&p| ptypes[p - 1][h]).collect();
                    interaction_code(&t)
                })
                .collect::<Result<Vec<i64>>>()?;
            f.set(&name, Column::I64(codes));
        }
    }
    // cdap.py:902
    f.set("hhsize", Column::I64(vec![k; nh]));
    Ok(f)
}

/// `eval_utilities` for an interaction spec, whose coefficients stay
/// float64 because they never pass through `eval_coefficients`. No model
/// constants are bound (`cdap.py:965-973` passes no `locals_d`). Sums rows
/// in spec order; ActivitySim's `np.dot` order differs by less than 2e-12
/// (`docs/dtype-census.md` section 4).
fn interaction_utilities(
    p: &mut Pipeline,
    spec: &CdapSpec,
    choosers: Rc<Frame>,
) -> Result<Vec<f64>> {
    let n = choosers.len();
    let k = spec.alternatives.len();
    let matrix = {
        let mut host = p.host();
        let (_, matrix) =
            expr_simulate::eval_utilities_rows(&mut host, &spec.expressions, choosers).map_err(
                |e| {
                    Error::new(e.to_string()).context(format!(
                        "CDAP interaction spec for household size {}",
                        spec.hhsize
                    ))
                },
            )?;
        matrix
    };
    let mut u = vec![0.0f64; n * k];
    for (row, coefs) in matrix.iter().zip(&spec.values) {
        for (c, &v) in row.iter().enumerate() {
            let out = &mut u[c * k..(c + 1) * k];
            for (ua, &b) in out.iter_mut().zip(coefs) {
                *ua += v * b;
            }
        }
    }
    Ok(u)
}

/// The pattern of every person of `persons` (a `persons_merged` table, in
/// persons order): `run_cdap` (`cdap.py:1199-1318`) with one chunk.
/// Returns each person's activity (`None` when upstream would leave it
/// missing) and their `cdap_rank`.
pub fn run_cdap(
    p: &mut Pipeline,
    model: &CdapModel,
    persons: &Table,
    constants: &[(String, Value)],
) -> Result<(Vec<Option<char>>, Vec<i64>)> {
    let trace_label = "cdap.cdap";
    let n = persons.len();
    let ints = |name: &str| -> Result<Vec<i64>> {
        persons
            .column(name)?
            .to_i64()
            .ok_or_else(|| Error::new(format!("persons_merged.{name} is not an integer column")))
    };
    let household_id = ints("household_id")?;
    let ptype = ints("ptype")?;
    let age = ints("age")?;
    let hh_size = ints("hhsize")?;
    let person_ids = persons.index().to_vec();
    let person_channel = p.channel_for_index(persons.index_name())?.to_string();

    // cdap.py:1229, 145: one uniform per person for the random backfill.
    let random_order = p
        .rng_mut()
        .random_for_ids(&person_channel, &person_ids, 1)
        .map_err(|e| Error::new(e.to_string()).context("cdap rank"))?;
    let cdap_rank = assign_cdap_rank(&RankInputs {
        household_id: &household_id,
        ptype: &ptype,
        age: &age,
        worker_ptypes: &model.settings.worker_ptypes,
        child_ptypes: &model.settings.child_ptypes,
        random_order: &random_order,
    });

    // cdap.py:1235-1244: individual utilities for persons ranked 1 to 5.
    let max = MAX_HHSIZE as i64;
    let rows: Vec<usize> = (0..n).filter(|&i| cdap_rank[i] <= max).collect();
    let spec = &model.indiv_spec;
    let col = |name: &str| -> Result<usize> {
        spec.columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(|| Error::new(format!("{}: no '{name}' alternative", spec.file)))
    };
    let (cm, cn, ch) = (col("M")?, col("N")?, col("H")?);
    let kk = spec.columns.len();
    let frame = Rc::new(Frame::from_table(&persons.take(&rows)));
    let u = if rows.is_empty() {
        Vec::new()
    } else {
        eval_utilities(p, spec, frame, constants)?
    };
    let indiv = IndivUtils {
        m: (0..rows.len()).map(|j| u[j * kk + cm]).collect(),
        n: (0..rows.len()).map(|j| u[j * kk + cn]).collect(),
        h: (0..rows.len()).map(|j| u[j * kk + ch]).collect(),
        rows,
    };

    // cdap.py:1250-1269: household choices for sizes 1 to 5, in that order.
    let mut hh_choice: HashMap<i64, String> = HashMap::new();
    // Size 1 (cdap.py:945-952): the individual utilities, columns M, N, H.
    {
        let pos: Vec<usize> = (0..indiv.rows.len())
            .filter(|&j| hh_size[indiv.rows[j]] == 1)
            .collect();
        if !pos.is_empty() {
            let ids: Vec<i64> = pos.iter().map(|&j| household_id[indiv.rows[j]]).collect();
            let mut utils = Vec::with_capacity(pos.len() * 3);
            for &j in &pos {
                utils.extend([indiv.m[j], indiv.n[j], indiv.h[j]]);
            }
            let alts: Vec<String> = ["M", "N", "H"].iter().map(|s| s.to_string()).collect();
            let chosen = choose_patterns(p, trace_label, &ids, &alts, &utils)?;
            for (id, c) in ids.into_iter().zip(chosen) {
                hh_choice.insert(id, c);
            }
        }
    }
    for hhsize in 2..=MAX_HHSIZE {
        let choosers =
            household_choosers(hhsize, &indiv, &household_id, &ptype, &hh_size, &cdap_rank)?;
        // cdap.py:975-976: no choosers, no draws.
        if choosers.is_empty() {
            continue;
        }
        let spec = model.spec_for(hhsize);
        let ids = choosers.index.values.clone();
        let utils = interaction_utilities(p, spec, Rc::new(choosers))?;
        let chosen = choose_patterns(p, trace_label, &ids, &spec.alternatives, &utils)?;
        for (id, c) in ids.into_iter().zip(chosen) {
            hh_choice.insert(id, c);
        }
    }

    // cdap.py:1052-1098: each ranked member takes the character of the
    // household pattern at their rank; a household without a pattern (or a
    // pattern too short) leaves the member missing.
    let mut activity: Vec<Option<char>> = vec![None; n];
    for &i in &indiv.rows {
        if let Some(c) = hh_choice.get(&household_id[i]) {
            activity[i] = c.chars().nth((cdap_rank[i] - 1) as usize);
        }
    }

    // cdap.py:1101-1196: members ranked above 5 draw from fixed proportions.
    let extra: Vec<usize> = (0..n).filter(|&i| cdap_rank[i] > max).collect();
    if !extra.is_empty() {
        let label = format!("{trace_label}.extra_hh_member_choices");
        let frame = Rc::new(Frame::from_table(&persons.take(&extra)));
        // simulate.eval_variables: local utilities, the model constants, df.
        let values = {
            let mut host = p.host();
            for (k, v) in constants {
                host.bind(k, v.clone());
            }
            let (_, m) =
                expr_simulate::eval_utilities_rows(&mut host, &model.fixed_expressions, frame)
                    .map_err(|e| {
                        Error::new(e.to_string())
                            .context(&model.settings.fixed_relative_proportions_spec)
                    })?;
            m
        };
        let ne = extra.len();
        let k = model.fixed_columns.len();
        // values.dot(proportions), then divide by the row sum (cdap.py:1152-1155).
        let mut probs = vec![0.0f64; ne * k];
        for (row, props) in values.iter().zip(&model.fixed_values) {
            for (c, &v) in row.iter().enumerate() {
                for (a, &w) in props.iter().enumerate() {
                    probs[c * k + a] += v * w;
                }
            }
        }
        for c in 0..ne {
            let r = &mut probs[c * k..(c + 1) * k];
            let s = r.iter().fold(0.0, |acc, &x| acc + x);
            r.iter_mut().for_each(|x| *x /= s);
        }
        let ids: Vec<i64> = extra.iter().map(|&i| person_ids[i]).collect();
        let households: Vec<i64> = extra.iter().map(|&i| household_id[i]).collect();
        let skip = p.skip_failed_choices()?;
        let pm = MatrixRef::new(&probs, ne, k).map_err(|e| Error::new(e.to_string()))?;
        let (choices, _) =
            draw_and_make_choices(p.rng_mut(), &person_channel, &ids, pm, false, skip)
                .map_err(|e| Error::new(e.to_string()).context(&label))?;
        record_failed(
            p,
            &format!("{label}.make_choices.bad_probs"),
            &choices.failed,
            &households,
        );
        for (&i, &c) in extra.iter().zip(&choices.choices) {
            let a = alternative_at(&model.fixed_columns, c)?;
            activity[i] = a.chars().next();
        }
    }
    Ok((activity, cdap_rank))
}

/// `cdap_activity` as the categorical upstream writes (`cdap.py:255-258`):
/// codes into `["", "M", "N", "H"]`, -1 for a missing pattern.
pub fn activity_column(activity: &[Option<char>]) -> Result<Column> {
    let codes = activity
        .iter()
        .map(|a| match a {
            None => Ok(-1),
            Some(c) => CDAP_CATEGORIES
                .iter()
                .position(|cat| cat.starts_with(*c))
                .map(|k| k as i32)
                .ok_or_else(|| Error::new(format!("pattern '{c}' is not M, N, or H"))),
        })
        .collect::<Result<Vec<i32>>>()?;
    Ok(Column::Cat {
        codes,
        categories: CDAP_CATEGORIES.iter().map(|s| s.to_string()).collect(),
        ordered: false,
    })
}

/// `cdap_simulate` (`abm/models/cdap.py:51-280`).
pub fn cdap_simulate(p: &mut Pipeline) -> Result<()> {
    let model = CdapModel::load(p)?;
    let constants: Vec<(String, Value)> = mapping_names(&model.settings.constants)
        .into_iter()
        .collect();

    let mut persons = p.dataframe("persons")?;
    let households = p.dataframe("households")?;
    let mut choosers = persons_merged(p)?;

    // cdap.py:180-187
    annotate_preprocessor(
        p,
        &mut choosers,
        model.settings.preprocessor.as_ref(),
        &constants,
    )?;

    let (activity, _) = run_cdap(p, &model, &choosers, &constants)?;

    // cdap.py:255-259: align by person ID.
    let by_id = choosers.positions_by_id()?;
    let aligned: Vec<Option<char>> = persons
        .index()
        .iter()
        .map(|id| by_id.get(id).and_then(|&i| activity[i]))
        .collect();
    persons.set("cdap_activity", activity_column(&aligned)?)?;
    p.add_table(persons)?;
    // cdap.py:266: households is written even though only the annotation
    // below changes it.
    p.add_table(households)?;

    // cdap.py:274-280
    annotate_tables(
        p,
        &[
            ("persons", model.settings.annotate_persons.as_ref()),
            ("households", model.settings.annotate_households.as_ref()),
        ],
        &constants,
    )
}

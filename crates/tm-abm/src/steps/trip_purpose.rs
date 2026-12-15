//! `trip_purpose` (`abm/models/trip_purpose.py:296-373`) and the part
//! `trip_purpose_and_destination` reruns, `run_trip_purpose`
//! (`:183-293`).
//!
//! The last trip of each outbound leg takes the tour's primary purpose; the
//! last trip of each inbound leg goes home (or back to work for an at-work
//! subtour). Every other (intermediate) trip draws a purpose from
//! `PROBS_SPEC`, a table of probabilities by the join columns (tour purpose,
//! direction, person type) and, with `use_depart_time`, the tour's start
//! period. One uniform per intermediate trip comes from the trips channel.
//!
//! Not ported: estimation and school escorting (both refused).

use tm_core::table::{Column, Table};
use tm_expr::Value;

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::pandas_csv::{CsvColumn, CsvFrame};
use crate::pipeline::Pipeline;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::tours::table::labels;

/// `TripPurposeSettings` (`abm/models/trip_purpose.py:175-180`).
#[derive(Clone, Debug)]
pub struct TripPurposeSettings {
    pub probs_join_cols: Vec<String>,
    pub probs_spec: String,
    pub preprocessor: Option<Preprocessor>,
    pub use_depart_time: bool,
    /// `CONSTANTS`, the locals of the preprocessor.
    pub constants: Vec<(String, Value)>,
    pub raw: ModelSettings,
}

impl TripPurposeSettings {
    /// Read `file` with upstream's defaults (`probs_join_cols`
    /// `[primary_purpose, outbound, person_type]`, `PROBS_SPEC`
    /// `trip_purpose_probs.csv`, `use_depart_time` true).
    pub fn read(p: &Pipeline, file: &str) -> Result<TripPurposeSettings> {
        let raw = p.config().model_settings(file)?;
        let probs_join_cols = if raw.get("probs_join_cols").is_some() {
            raw.str_list("probs_join_cols")?
        } else {
            vec![
                "primary_purpose".to_string(),
                "outbound".to_string(),
                "person_type".to_string(),
            ]
        };
        let probs_spec = raw
            .opt_str("PROBS_SPEC")?
            .unwrap_or_else(|| "trip_purpose_probs.csv".to_string());
        let preprocessor = raw.preprocessor("preprocessor")?;
        let use_depart_time = raw.opt_bool("use_depart_time")?.unwrap_or(true);
        let constants = mapping_names(&raw.constants()?).into_iter().collect();
        Ok(TripPurposeSettings {
            probs_join_cols,
            probs_spec,
            preprocessor,
            use_depart_time,
            constants,
            raw,
        })
    }

    /// The `annotate_<table>` preprocessors, for `annotate_tables`.
    pub fn annotate(&self) -> Result<Vec<(&'static str, Option<Preprocessor>)>> {
        ["trips", "tours", "vehicles", "persons", "households"]
            .into_iter()
            .map(|t| Ok((t, self.raw.preprocessor(&format!("annotate_{t}"))?)))
            .collect()
    }
}

/// A join key value as `pd.merge` compares it: numbers by value (int64 and
/// float64 keys match numerically), booleans, and strings (categorical
/// labels compare as their strings).
#[derive(Clone, Debug, PartialEq)]
enum Key {
    Num(f64),
    Bool(bool),
    Str(String),
    Missing,
}

fn table_keys(c: &Column, what: &str) -> Result<Vec<Key>> {
    Ok(match c {
        Column::Bool(v) => v.iter().map(|&b| Key::Bool(b)).collect(),
        Column::Str(_) | Column::Cat { .. } => labels(c, what)?
            .into_iter()
            .map(|l| l.map_or(Key::Missing, Key::Str))
            .collect(),
        other => match other.to_f64() {
            Some(v) => v
                .into_iter()
                .map(|x| {
                    if x.is_nan() {
                        Key::Missing
                    } else {
                        Key::Num(x)
                    }
                })
                .collect(),
            None => bail!(
                "{what}: join column of type {} is not supported",
                other.dtype()
            ),
        },
    })
}

fn csv_keys(c: &CsvColumn) -> Vec<Key> {
    match c {
        CsvColumn::Int(v) => v.iter().map(|&x| Key::Num(x as f64)).collect(),
        CsvColumn::Float(v) => v
            .iter()
            .map(|&x| {
                if x.is_nan() {
                    Key::Missing
                } else {
                    Key::Num(x)
                }
            })
            .collect(),
        CsvColumn::Bool(v) => v.iter().map(|&b| Key::Bool(b)).collect(),
        CsvColumn::Str(v) => v
            .iter()
            .map(|s| s.clone().map_or(Key::Missing, Key::Str))
            .collect(),
    }
}

fn csv_f64(c: &CsvColumn, what: &str) -> Result<Vec<f64>> {
    Ok(match c {
        CsvColumn::Int(v) => v.iter().map(|&x| x as f64).collect(),
        CsvColumn::Float(v) => v.clone(),
        CsvColumn::Bool(v) => v.iter().map(|&b| f64::from(u8::from(b))).collect(),
        CsvColumn::Str(_) => bail!("{what} is not numeric"),
    })
}

/// The probability table after `read_csv` and the row normalization of
/// `choose_intermediate_trip_purpose` (`trip_purpose.py:83-85`).
struct ProbsSpec {
    /// The purpose columns, in file order (`purpose_cols`, `:80`).
    purpose_cols: Vec<String>,
    /// `probs[row][purpose]`, each row divided by its sum.
    probs: Vec<Vec<f64>>,
    /// Join keys per join column, per row.
    join: Vec<Vec<Key>>,
    /// `depart_range_start` and `depart_range_end`, with `use_depart_time`.
    ranges: Option<(Vec<f64>, Vec<f64>)>,
}

impl ProbsSpec {
    fn new(f: &CsvFrame, settings: &TripPurposeSettings, file: &str) -> Result<ProbsSpec> {
        // trip_purpose.py:77-80
        let mut non_purpose_cols = settings.probs_join_cols.clone();
        if settings.use_depart_time {
            non_purpose_cols.push("depart_range_start".to_string());
            non_purpose_cols.push("depart_range_end".to_string());
        }
        let purpose_cols: Vec<String> = f
            .names
            .iter()
            .filter(|c| !non_purpose_cols.contains(c))
            .cloned()
            .collect();
        let col = |name: &str| -> Result<&CsvColumn> {
            f.column(name)
                .ok_or_else(|| Error::new(format!("{file} has no column '{name}' (KeyError)")))
        };
        let values: Vec<Vec<f64>> = purpose_cols
            .iter()
            .map(|c| csv_f64(col(c)?, &format!("{file} column {c}")))
            .collect::<Result<_>>()?;
        let n = f.len();
        // trip_purpose.py:84-85: probs_spec[purpose_cols].sum(axis=1), then
        // div. With columns of more than one dtype (school is int64) pandas
        // sums the transposed float64 values along a strided axis, which
        // NumPy accumulates left to right, not pairwise.
        let mut probs = Vec::with_capacity(n);
        for r in 0..n {
            let mut sum = 0.0;
            for (k, v) in values.iter().enumerate() {
                sum = if k == 0 { v[r] } else { sum + v[r] };
            }
            probs.push(values.iter().map(|v| v[r] / sum).collect());
        }
        let join = settings
            .probs_join_cols
            .iter()
            .map(|c| Ok(csv_keys(col(c)?)))
            .collect::<Result<_>>()?;
        let ranges = if settings.use_depart_time {
            Some((
                csv_f64(col("depart_range_start")?, "depart_range_start")?,
                csv_f64(col("depart_range_end")?, "depart_range_end")?,
            ))
        } else {
            None
        };
        Ok(ProbsSpec {
            purpose_cols,
            probs,
            join,
            ranges,
        })
    }
}

/// `pandas.Series.cat.add_categories` of the labels not yet categories,
/// appended in the order given (a categorical only).
fn add_categories(c: &Column, new: &[&str]) -> Result<Column> {
    let Column::Cat {
        codes,
        categories,
        ordered,
    } = c
    else {
        bail!("add_categories on a {} column", c.dtype());
    };
    let mut cats = categories.clone();
    for n in new {
        if !cats.iter().any(|k| k == n) {
            cats.push((*n).to_string());
        }
    }
    Ok(Column::Cat {
        codes: codes.clone(),
        categories: cats,
        ordered: *ordered,
    })
}

fn categories_of(c: &Column) -> &[String] {
    match c {
        Column::Cat { categories, .. } => categories,
        _ => &[],
    }
}

fn bools(t: &Table, name: &str) -> Result<Vec<bool>> {
    match t.column(name)? {
        Column::Bool(v) => Ok(v.clone()),
        other => bail!("{}.{name} is {}, expected bool", t.name(), other.dtype()),
    }
}

pub(crate) fn ints(t: &Table, name: &str) -> Result<Vec<i64>> {
    t.column(name)?
        .to_i64()
        .ok_or_else(|| Error::new(format!("{}.{name} is not an integer column", t.name())))
}

/// `choose_intermediate_trip_purpose` (`trip_purpose.py:51-172`) for one
/// chunk: the choosers joined to the probability rows on the join columns
/// (and the depart range), one uniform per trip, the purpose column's label.
/// Returns one label per row of `trips`.
fn choose_intermediate_trip_purpose(
    p: &mut Pipeline,
    trips: &Table,
    probs: &ProbsSpec,
    settings: &TripPurposeSettings,
    trace_label: &str,
) -> Result<Vec<String>> {
    let n = trips.len();
    let keys: Vec<Vec<Key>> = settings
        .probs_join_cols
        .iter()
        .map(|c| {
            table_keys(
                trips
                    .column(c)
                    .map_err(|e| Error::new(e.to_string()).context(trace_label))?,
                c,
            )
        })
        .collect::<Result<_>>()?;
    let start = if settings.use_depart_time {
        Some(
            trips
                .column("start")?
                .to_f64()
                .ok_or_else(|| Error::new("trips.start is not numeric"))?,
        )
    } else {
        None
    };
    // trip_purpose.py:88-90: a left merge keeps the trips' order and, for
    // each trip, the matching probability rows in file order; :92-142 keep
    // the rows whose depart range holds the tour's start; :145 asserts that
    // exactly one row is left per trip.
    let n_probs = probs.probs.len();
    let mut rows = Vec::with_capacity(n);
    let mut unmatched = 0usize;
    for i in 0..n {
        let mut found: Vec<usize> = Vec::new();
        for r in 0..n_probs {
            if !keys
                .iter()
                .zip(&probs.join)
                .all(|(k, pk)| k[i] != Key::Missing && k[i] == pk[r])
            {
                continue;
            }
            if let (Some(start), Some((lo, hi))) = (&start, &probs.ranges)
                && !(start[i] >= lo[r] && start[i] <= hi[r])
            {
                continue;
            }
            found.push(r);
        }
        match found.as_slice() {
            [r] => rows.push(*r),
            [] => unmatched += 1,
            _ => bail!(
                "{trace_label}: trip {} matches {} rows of {} (choosers no longer match trips row for row)",
                trips.index()[i],
                found.len(),
                settings.probs_spec
            ),
        }
    }
    if unmatched > 0 {
        // trip_purpose.py:96-142
        bail!(
            "{trace_label}: {unmatched} of {n} intermediate trips could not be matched to probs based on join columns {:?} (InvalidTravelError)",
            settings.probs_join_cols
        );
    }
    let k = probs.purpose_cols.len();
    let mut pm = Vec::with_capacity(n * k);
    for &r in &rows {
        pm.extend_from_slice(&probs.probs[r]);
    }
    // trip_purpose.py:152-154: make_choices with one uniform per trip from
    // the trips channel.
    let channel = p.channel_for_index(trips.index_name())?.to_string();
    let skip = p.skip_failed_choices()?;
    let matrix = tm_choice::MatrixRef::new(&pm, n, k).map_err(|e| Error::new(e.to_string()))?;
    let (choices, _rands) = tm_choice::logit::draw_and_make_choices(
        p.rng_mut(),
        &channel,
        trips.index(),
        matrix,
        false,
        skip,
    )
    .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
    if !choices.failed.is_empty() {
        let households = ints(trips, "household_id")?;
        for f in &choices.failed {
            let ids: Vec<i64> = f.rows.iter().map(|&r| households[r]).collect();
            p.record_skipped_households(&format!("{trace_label}.make_choices.bad_probs"), &ids);
        }
    }
    // trip_purpose.py:162: choices.map(pd.Series(purpose_cols)); a failed
    // choice (-99) maps to NaN, which the step's assert refuses.
    choices
        .choices
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            usize::try_from(c)
                .ok()
                .and_then(|c| probs.purpose_cols.get(c).cloned())
                .ok_or_else(|| {
                    Error::new(format!(
                        "{trace_label}: trip {} has no purpose (failed choice {c})",
                        trips.index()[i]
                    ))
                })
        })
        .collect()
}

/// `run_trip_purpose` (`trip_purpose.py:183-293`) with one chunk and no
/// estimation. Adds `home` to the categories of `trips.primary_purpose`
/// when it is missing (`:244-245`, in place, as upstream changes the
/// caller's frame) and returns the purpose of every trip, in the trips'
/// row order (the concatenation upstream makes is assigned back by trip ID).
///
/// The result is categorical with `primary_purpose`'s categories when the
/// probability table names no purpose outside them; otherwise the three
/// parts have different categories and `pd.concat` gives an object column
/// of strings.
pub fn run_trip_purpose(
    p: &mut Pipeline,
    trips: &mut Table,
    settings: &TripPurposeSettings,
    trace_label: &str,
) -> Result<Column> {
    let probs_frame = p.config().csv(&settings.probs_spec)?;
    let probs = ProbsSpec::new(&probs_frame, settings, &settings.probs_spec)?;

    // trip_purpose.py:244-245
    let primary = trips.column("primary_purpose")?.clone();
    if !matches!(primary, Column::Cat { .. }) {
        bail!(
            "trips.primary_purpose is {}, expected a categorical (.cat accessor)",
            primary.dtype()
        );
    }
    let primary = add_categories(&primary, &["home"])?;
    trips.set("primary_purpose", primary.clone())?;
    let categories = categories_of(&primary).to_vec();
    let primary_labels = labels(&primary, "primary_purpose")?;

    let trip_num = ints(trips, "trip_num")?;
    let trip_count = ints(trips, "trip_count")?;
    let outbound = bools(trips, "outbound")?;
    let n = trips.len();
    let last: Vec<bool> = (0..n).map(|i| trip_num[i] == trip_count[i]).collect();

    let mut out: Vec<Option<String>> = vec![None; n];
    // trip_purpose.py:248-252: last outbound trips take the primary purpose.
    // :255-263: last inbound trips go home, or to work from an at-work
    // subtour; astype(primary_purpose dtype) gives NaN for a label that is
    // not a category.
    for i in 0..n {
        if !last[i] {
            continue;
        }
        out[i] = if outbound[i] {
            primary_labels[i].clone()
        } else {
            let l = if primary_labels[i].as_deref() == Some("atwork") {
                "work"
            } else {
                "home"
            };
            categories.iter().any(|c| c == l).then(|| l.to_string())
        };
    }

    // trip_purpose.py:266-292
    let rows: Vec<usize> = (0..n).filter(|&i| !last[i]).collect();
    let mut intermediate_categories = categories.clone();
    if !rows.is_empty() {
        let mut intermediate = trips.take(&rows);
        annotate_preprocessor(
            p,
            &mut intermediate,
            settings.preprocessor.as_ref(),
            &settings.constants,
        )
        .map_err(|e| e.context(trace_label))?;
        let chosen =
            choose_intermediate_trip_purpose(p, &intermediate, &probs, settings, trace_label)?;
        // trip_purpose.py:163-167: the chunk's primary_purpose gains the
        // purposes it lacks, and the choices take that dtype.
        for c in &probs.purpose_cols {
            if !intermediate_categories.contains(c) {
                intermediate_categories.push(c.clone());
            }
        }
        for (&r, l) in rows.iter().zip(chosen) {
            out[r] = Some(l);
        }
    }
    // trip_purpose.py:371 (trip_purpose step), :52 of the caller in
    // trip_purpose_and_destination: every trip must have a purpose.
    if let Some(i) = out.iter().position(Option::is_none) {
        bail!(
            "{trace_label}: trip {} has no purpose (assert not trips_df.purpose.isnull().any())",
            trips.index()[i]
        );
    }
    if intermediate_categories == categories {
        Ok(crate::tours::table::to_categorical(
            &Column::Str(out),
            &categories,
            "purpose",
        )?)
    } else {
        Ok(Column::Str(out))
    }
}

/// The `trip_purpose` step (`trip_purpose.py:296-373`) without estimation:
/// `purpose` is added to trips, the trips table is written, and the model's
/// `annotate_*` specs run. With school escorting, escort trips keep the
/// purpose the escort model gave them (`:311-351`).
pub fn trip_purpose(p: &mut Pipeline) -> Result<()> {
    let trace_label = "trip_purpose";
    let settings = TripPurposeSettings::read(p, "trip_purpose.yaml")?;
    let mut trips = p.dataframe("trips")?;
    if p.has_table("school_escort_trips") {
        // trip_purpose.py:311-316
        let full_index = trips.index().to_vec();
        let (mut rest, mut esc) =
            crate::steps::school_escorting::split_out_school_escorting_trips(p, &trips)?;
        let purpose = run_trip_purpose(p, &mut rest, &settings, trace_label)?;
        rest.set("purpose", purpose)?;
        // trip_purpose.py:346-351
        let se_purpose =
            crate::steps::school_escorting::school_escort_trip_column(p, "purpose", esc.index())?;
        esc.set("purpose", se_purpose)?;
        trips = crate::steps::school_escorting::rejoin_school_escorting_trips(
            &full_index,
            &rest,
            &esc,
        )?;
    } else {
        let purpose = run_trip_purpose(p, &mut trips, &settings, trace_label)?;
        trips.set("purpose", purpose)?;
    }
    // trip_purpose.py:354
    if crate::tours::table::labels(trips.column("purpose")?, "purpose")?
        .iter()
        .any(Option::is_none)
    {
        bail!("{trace_label}: a trip has no purpose");
    }
    p.add_table(trips)?;
    let annotate = settings.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &[])
}

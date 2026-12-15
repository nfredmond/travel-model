//! `trip_destination` (`abm/models/trip_destination.py:1604-1780`) and the
//! part `trip_purpose_and_destination` reruns, `run_trip_destination`
//! (`:1292-1601`), for a one-zone system.
//!
//! Every intermediate trip (a stop, `trip_num < trip_count`) chooses a
//! destination zone. Stops are processed one trip number at a time, in
//! ascending order (`:1437-1444`), so the origin of stop `k` is the zone stop
//! `k - 1` chose; the last trip of each leg keeps the leg's destination.
//! Within a trip number the stops are split by tour primary purpose, in the
//! order of `primary_purpose`'s categories (`groupby(observed=True)`,
//! `:1493-1495`), and each segment goes through `choose_trip_destination`
//! (`:1098-1206`):
//!
//! 1. **Sample**: every zone is an alternative (zones with no size term are
//!    excluded by the spec's `size_terms.get(...) == 0` row, not
//!    beforehand); `interaction_sample` with `allow_zero_probs` draws
//!    `SAMPLE_SIZE` zones per trip (clamped to the number of zones) from the
//!    trips channel. A trip whose probabilities are all zero gets no sample
//!    rows and no draws, and is dropped (`:1136-1143`).
//! 2. **Logsums** (`compute_logsums`, `:856-972`): each sampled (trip, zone)
//!    is joined with its trip and tour (`tours_merged`), then the trip mode
//!    choice preprocessor and nested logit logsum run twice: trip origin to
//!    the candidate zone (`od_logsum`), then the candidate zone to the leg's
//!    primary destination (`dp_logsum`). Each preprocessor pass makes three
//!    lognormal draws per distinct trip from the trips channel.
//! 3. **Choice** (`trip_destination_simulate`, `:975-1095`):
//!    `interaction_sample_simulate` with `allow_zero_probs` and
//!    `zero_prob_choice_val = -1`, one draw per trip; trips that get -1 are
//!    dropped.
//!
//! Trips without a destination fail: `failed` is set, `destination` becomes
//! -1, and the next trip's origin becomes the failed trip's origin
//! (`:1544-1555`). With `CLEANUP`, failed trips and their leg mates are then
//! dropped and repaired with [`crate::trips::cleanup_failed_trips`]
//! (`:1713-1724`).
//!
//! Not ported (refused): two- and three-zone systems (presampling and MAZ
//! choice), estimation, saved sample tables, school escorting, the
//! alternatives preprocessors, and `disable_destination_sampling`.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::config::{CoefficientMatrix, ModelSettings, Preprocessor, TourModeSettings};
use crate::error::{Error, Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::location::frames::frame_with;
use crate::location::logsums::LogsumModel;
use crate::location::sample::{SampleCall, interaction_sample};
use crate::location::sample_simulate::{SampleSimulateCall, interaction_sample_simulate};
use crate::pipeline::Pipeline;
use crate::size_terms::{DataFrameMatrix, SizeTermCalculator};
use crate::steps::expressions::{annotate_preprocessor, annotate_tables, assign_in_place};
use crate::steps::simulate::simple_simulate_logsums;
use crate::steps::trip_purpose::ints;
use crate::tours::table::{labels, merge_on_right_index};

/// `NO_DESTINATION` (`trip_destination.py:48`).
pub const NO_DESTINATION: i64 = -1;

/// The step whose random-stream name makes `run_trip_destination` rebuild
/// `destination`, `origin`, and `failed` (`trip_destination.py:1369-1372`).
const PURPOSE_AND_DESTINATION: &str = "trip_purpose_and_destination";

/// `TripDestinationSettings` (`trip_destination.py:56-135`) with the
/// `LocationComponentSettings` fields trip destination reads.
#[derive(Clone, Debug)]
pub struct TripDestinationSettings {
    pub file: String,
    pub raw: ModelSettings,
    pub sample_spec: String,
    pub spec: String,
    pub coefficients: String,
    pub sample_size: usize,
    pub logsum_settings: Option<String>,
    pub dest_choice_logsum_column_name: Option<String>,
    pub dest_choice_sample_table_name: Option<String>,
    /// `TRIP_ORIGIN` (default `origin`).
    pub trip_origin: String,
    /// `ALT_DEST_COL_NAME` (default `dest_taz`).
    pub alt_dest_col_name: String,
    /// `PRIMARY_ORIGIN` (default `origin`).
    pub primary_origin: String,
    /// `PRIMARY_DEST` (default `tour_leg_dest`, made by the preprocessor).
    pub primary_dest: String,
    pub redundant_tours_merged_chooser_columns: Vec<String>,
    /// `CLEANUP` (required).
    pub cleanup: bool,
    pub fail_some_trips_for_testing: bool,
    /// `CONSTANTS`.
    pub constants: Vec<(String, Value)>,
    pub preprocessor: Option<Preprocessor>,
}

impl TripDestinationSettings {
    pub fn read(p: &Pipeline, file: &str) -> Result<TripDestinationSettings> {
        let raw = p.config().model_settings(file)?;
        // trip_destination.py:73-109: the deprecated DESTINATION_SAMPLE_SPEC
        // and DESTINATION_SPEC must equal SAMPLE_SPEC and SPEC when both are
        // given, and stand in for them otherwise.
        let spec_key = |good: &str, bad: &str| -> Result<String> {
            match (raw.opt_str(good)?, raw.opt_str(bad)?) {
                (Some(g), Some(b)) if g != b => bail!(
                    "{file}: deprecated `{bad}` field must have the same value as `{good}` if both are provided"
                ),
                (Some(g), _) => Ok(g),
                (None, Some(b)) => Ok(b),
                (None, None) => bail!("{file}: {good} is required"),
            }
        };
        let sample_spec = spec_key("SAMPLE_SPEC", "DESTINATION_SAMPLE_SPEC")?;
        let spec = spec_key("SPEC", "DESTINATION_SPEC")?;
        let Some(coefficients) = raw.opt_str("COEFFICIENTS")? else {
            bail!(
                "{file}: COEFFICIENTS is required (specs without a coefficients file are not supported)"
            );
        };
        let Some(sample_size) = raw.opt_i64("SAMPLE_SIZE")? else {
            bail!("{file}: SAMPLE_SIZE is required");
        };
        let Ok(sample_size) = usize::try_from(sample_size) else {
            bail!("{file}: SAMPLE_SIZE {sample_size} is negative");
        };
        let Some(cleanup) = raw.opt_bool("CLEANUP")? else {
            bail!("{file}: CLEANUP is required");
        };
        let s = TripDestinationSettings {
            file: file.to_string(),
            sample_spec,
            spec,
            coefficients,
            sample_size,
            logsum_settings: raw.opt_str("LOGSUM_SETTINGS")?,
            dest_choice_logsum_column_name: raw.opt_str("DEST_CHOICE_LOGSUM_COLUMN_NAME")?,
            dest_choice_sample_table_name: raw.opt_str("DEST_CHOICE_SAMPLE_TABLE_NAME")?,
            trip_origin: raw
                .opt_str("TRIP_ORIGIN")?
                .unwrap_or_else(|| "origin".to_string()),
            alt_dest_col_name: raw
                .opt_str("ALT_DEST_COL_NAME")?
                .unwrap_or_else(|| "dest_taz".to_string()),
            primary_origin: raw
                .opt_str("PRIMARY_ORIGIN")?
                .unwrap_or_else(|| "origin".to_string()),
            primary_dest: raw
                .opt_str("PRIMARY_DEST")?
                .unwrap_or_else(|| "tour_leg_dest".to_string()),
            redundant_tours_merged_chooser_columns: raw
                .str_list("REDUNDANT_TOURS_MERGED_CHOOSER_COLUMNS")?,
            cleanup,
            fail_some_trips_for_testing: raw
                .opt_bool("fail_some_trips_for_testing")?
                .unwrap_or(false),
            constants: mapping_names(&raw.constants()?).into_iter().collect(),
            preprocessor: raw.preprocessor("preprocessor")?,
            raw,
        };
        s.refuse_unsupported(p)?;
        Ok(s)
    }

    /// Settings this port does not carry out, refused up front.
    fn refuse_unsupported(&self, p: &Pipeline) -> Result<()> {
        let f = &self.file;
        // trip_destination.py:212-221, :1043-1052
        for key in ["alts_preprocessor_sample", "alts_preprocessor_simulate"] {
            if self.raw.get(key).is_some_and(|v| !v.is_null()) {
                bail!("{f}: '{key}' in trip destination settings is not supported");
            }
        }
        let s = p.config().settings();
        let flag = |k: &str| s.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
        // trip_destination.py:186-190
        if flag("disable_destination_sampling") {
            bail!("disable_destination_sampling is not supported");
        }
        // trip_destination.py:1347-1350
        if flag("want_dest_choice_sample_tables") && self.dest_choice_sample_table_name.is_some() {
            bail!(
                "want_dest_choice_sample_tables (saving the trip destination sample) is not supported"
            );
        }
        // trip_destination.py:763-790: presampling and MAZ choice.
        if p.config().network_settings()?.zone_system != 1 {
            bail!("trip destination choice is ported for one-zone systems only");
        }
        if self.sample_size == 0 {
            bail!("{f}: SAMPLE_SIZE 0 (unsampled destination choice) is not supported");
        }
        Ok(())
    }

    /// The `annotate_<table>` preprocessors, for `annotate_tables`.
    pub fn annotate(&self) -> Result<Vec<(&'static str, Option<Preprocessor>)>> {
        ["trips", "tours", "vehicles", "persons", "households"]
            .into_iter()
            .map(|t| Ok((t, self.raw.preprocessor(&format!("annotate_{t}"))?)))
            .collect()
    }

    /// `SkimHotel.sample_skims(presample=False)` (`trip_destination.py:1221-1264`).
    fn sample_skims(&self) -> Vec<(String, Value)> {
        let o = self.trip_origin.as_str();
        let d = self.alt_dest_col_name.as_str();
        let n = self.primary_origin.as_str();
        let pd = self.primary_dest.as_str();
        let w = |a: &str, b: &str| skim_wrapper(a, b, None, None);
        let w3 = |a: &str, b: &str| skim_wrapper(a, b, Some("trip_period"), None);
        vec![
            ("od_skims".into(), w(o, d)),
            ("dp_skims".into(), w(d, pd)),
            ("op_skims".into(), w(o, pd)),
            ("nd_skims".into(), w(n, d)),
            ("odt_skims".into(), w3(o, d)),
            ("dot_skims".into(), w3(d, o)),
            ("dpt_skims".into(), w3(d, pd)),
            ("pdt_skims".into(), w3(pd, d)),
            ("opt_skims".into(), w3(o, pd)),
            ("pot_skims".into(), w3(pd, o)),
            ("ndt_skims".into(), w3(n, d)),
            ("dnt_skims".into(), w3(d, n)),
        ]
    }
}

/// The trip mode choice model trip destination's logsums use, read once.
struct LogsumSetup {
    file: String,
    settings: TourModeSettings,
    /// `TOURS_MERGED_CHOOSER_COLUMNS`.
    tours_merged_columns: Vec<String>,
}

/// `tours_merged` (`abm/tables/tours.py:16-23`): tours joined with
/// `persons_merged` on `person_id`.
pub fn tours_merged(p: &mut Pipeline) -> Result<Table> {
    let tours = p.dataframe("tours")?;
    let persons_merged = crate::steps::tables::persons_merged(p)?;
    let mut t = crate::steps::tables::simple_table_join(&tours, &persons_merged, "person_id")?;
    crate::pipeline::rename_table(&mut t, "tours_merged");
    Ok(t)
}

/// `simulate.spec_for_segment` (`core/simulate.py:250-315`) with a
/// coefficients file.
fn spec_for_segment(
    p: &Pipeline,
    spec_file: &str,
    coef_file: &str,
    segment: &str,
) -> Result<CoefficientMatrix> {
    let spec = p.config().spec(spec_file)?.for_segment(segment)?;
    let coefficients = p.config().coefficients(coef_file)?;
    p.config().coefficient_matrix(&spec, &coefficients)
}

/// One segment's (or one trip number's) destinations: trips that kept a
/// destination, in order, the zone, and the destination choice logsum.
#[derive(Clone, Debug, Default)]
struct Destinations {
    trip_ids: Vec<i64>,
    choices: Vec<i64>,
    logsums: Option<Vec<f64>>,
}

/// What every spec of the segment sees besides the global constants: the
/// model's `CONSTANTS`, then `timeframe` and `land_use`, then the sample
/// skims (`trip_destination.py:192-208`, `:1032-1041`). `size_terms` is
/// bound by the pipeline while the step runs ([`Pipeline::set_size_terms`]);
/// `size_terms_array` serves only sharrow specs and is not bound.
fn spec_locals(s: &TripDestinationSettings, land_use: &Rc<Frame>) -> Vec<(String, Value)> {
    let mut locals = s.constants.clone();
    locals.push(("timeframe".into(), Value::str("trip")));
    locals.push(("land_use".into(), Value::Frame(land_use.clone())));
    locals.extend(s.sample_skims());
    locals
}

/// The rows of `ids` (sorted, unique) that are in `keep`.
fn rows_in(ids: &[i64], keep: &[i64]) -> Vec<usize> {
    let mut k = keep.to_vec();
    k.sort_unstable();
    k.dedup();
    (0..ids.len())
        .filter(|&i| k.binary_search(&ids[i]).is_ok())
        .collect()
}

/// `compute_logsums` (`trip_destination.py:856-972`): `od_logsum` and
/// `dp_logsum` for every sample row.
#[allow(clippy::too_many_arguments)]
fn compute_logsums(
    p: &mut Pipeline,
    primary_purpose: &str,
    trips: &Table,
    sample: &tm_choice::sample::Sample,
    tours_merged: &Table,
    s: &TripDestinationSettings,
    setup: &LogsumSetup,
    trace_label: &str,
) -> Result<(Vec<f64>, Vec<f64>)> {
    let trace_label = format!("{trace_label}.compute_logsums");
    // trip_destination.py:885-888: a left merge on tour_id keeps every trip.
    let trips_merged = merge_on_right_index(trips, "tour_id", tours_merged, ("_x", "_y"))?;
    if trips_merged.len() != trips.len() {
        bail!(
            "{trace_label}: {} trips have no tour in tours_merged (pandas would fill NaN)",
            trips.len() - trips_merged.len()
        );
    }
    // trip_destination.py:892-900: the sample rows, then their trip's
    // columns (suffix "_r" on a clash), indexed by trip.
    let by_trip: HashMap<i64, usize> = trips_merged
        .index()
        .iter()
        .enumerate()
        .map(|(i, &t)| (t, i))
        .collect();
    let rows: Vec<usize> = sample
        .chooser_ids
        .iter()
        .map(|t| {
            by_trip.get(t).copied().ok_or_else(|| {
                Error::new(format!("{trace_label}: sampled trip {t} is not a chooser"))
            })
        })
        .collect::<Result<_>>()?;
    let alt = s.alt_dest_col_name.as_str();
    let mut choosers = Table::new("choosers", trips.index_name(), sample.chooser_ids.clone());
    choosers.set(alt, Column::I32(sample.alternatives.clone()))?;
    choosers.set("prob", Column::F32(sample.probs.clone()))?;
    choosers.set("pick_count", Column::U32(sample.pick_counts.clone()))?;
    for c in trips_merged.column_names() {
        let name = if choosers.has(c) {
            format!("{c}_r")
        } else {
            c.clone()
        };
        choosers.set(&name, trips_merged.column(c)?.take(&rows))?;
    }

    // trip_destination.py:902-921
    let model = LogsumModel::load(
        p,
        &setup.file,
        &setup.settings,
        primary_purpose,
        "preprocessor",
    )?;

    // trip_destination.py:923-956: logsum_skims, the od set, then the dp
    // set. compute_ood_logsums updates one locals dict with each set
    // (`locals_dict.update(od_skims)`, :829), so `timeframe` from the od set
    // stays for the dp pass; later bindings here override earlier ones.
    let o = s.trip_origin.as_str();
    let pdst = s.primary_dest.as_str();
    let w = |a: &str, b: &str| skim_wrapper(a, b, None, None);
    let w3 = |a: &str, b: &str| skim_wrapper(a, b, Some("trip_period"), None);
    let mut od_locals = model.locals.clone();
    od_locals.extend([
        ("ORIGIN".to_string(), Value::str(o)),
        ("DESTINATION".to_string(), Value::str(alt)),
        ("odt_skims".to_string(), w3(o, alt)),
        ("dot_skims".to_string(), w3(alt, o)),
        ("od_skims".to_string(), w(o, alt)),
        ("timeframe".to_string(), Value::str("trip")),
    ]);
    let mut dp_locals = od_locals.clone();
    dp_locals.extend([
        ("ORIGIN".to_string(), Value::str(alt)),
        ("DESTINATION".to_string(), Value::str(pdst)),
        ("odt_skims".to_string(), w3(alt, pdst)),
        ("dot_skims".to_string(), w3(pdst, alt)),
        ("od_skims".to_string(), w(alt, pdst)),
    ]);
    let mut out = Vec::with_capacity(2);
    for (locals, which) in [(&od_locals, "od"), (&dp_locals, "dp")] {
        // compute_ood_logsums (trip_destination.py:810-853): the trip mode
        // choice preprocessor annotates the choosers in place, then the
        // nested logit logsum.
        annotate_preprocessor(p, &mut choosers, model.preprocessor.as_ref(), locals)
            .map_err(|e| e.context(format!("{trace_label}.{which}")))?;
        let frame = Rc::new(Frame::from_table(&choosers));
        let logsums = simple_simulate_logsums(p, frame, &model.spec, model.nest.as_ref(), locals)
            .map_err(|e| e.context(format!("{trace_label}.{which}")))?;
        if logsums.len() != choosers.len() {
            bail!("{trace_label}.{which}: logsums do not line up with the choosers");
        }
        out.push(logsums);
    }
    let dp = out.pop().expect("two passes");
    let od = out.pop().expect("two passes");
    Ok((od, dp))
}

/// `choose_trip_destination` (`trip_destination.py:1098-1206`) for one
/// primary purpose, without estimation or sample tables.
#[allow(clippy::too_many_arguments)]
fn choose_trip_destination(
    p: &mut Pipeline,
    primary_purpose: &str,
    trips: &Table,
    alternatives: &Frame,
    tours_merged: &Table,
    s: &TripDestinationSettings,
    want_logsums: bool,
    logsum_setup: Option<&LogsumSetup>,
    land_use: &Rc<Frame>,
    trace_label: &str,
) -> Result<Destinations> {
    let locals = spec_locals(s, land_use);
    // trip_destination_sample -> destination_sample -> _destination_sample
    // (trip_destination.py:730-806, :249-280, :139-245)
    let sample_label = format!("{trace_label}.sample");
    let sample_spec = spec_for_segment(p, &s.sample_spec, &s.coefficients, primary_purpose)?;
    let sample = interaction_sample(
        p,
        &SampleCall {
            choosers: &Frame::from_table(trips),
            alternatives,
            spec: &sample_spec,
            sample_size: s.sample_size,
            alt_col_name: &s.alt_dest_col_name,
            allow_zero_probs: true,
            uses_skims: true,
            locals: &locals,
            trace_label: &sample_label,
            // trip_destination.py:223: the alternatives are the whole
            // universe, so no stable positions.
            stable_alts: None,
        },
    )?;

    // trip_destination.py:1136-1143: trips without a sample row are dropped.
    let kept = rows_in(trips.index(), &sample.chooser_ids);
    let trips = if kept.len() == trips.len() {
        trips.clone()
    } else {
        trips.take(&kept)
    };
    // trip_destination.py:1147-1148
    if trips.is_empty() {
        return Ok(Destinations {
            logsums: want_logsums.then(Vec::new),
            ..Default::default()
        });
    }

    // trip_destination.py:1150-1165
    let (od_logsum, dp_logsum) = match logsum_setup {
        Some(setup) => compute_logsums(
            p,
            primary_purpose,
            &trips,
            &sample,
            tours_merged,
            s,
            setup,
            trace_label,
        )?,
        None => (vec![0.0; sample.len()], vec![0.0; sample.len()]),
    };

    // trip_destination_simulate (trip_destination.py:975-1095)
    let sim_label = format!("{trace_label}.trip_dest_simulate");
    let spec = spec_for_segment(p, &s.spec, &s.coefficients, primary_purpose)?;
    let destination_sample = frame_with(
        Index::new(Some(trips.index_name()), sample.chooser_ids.clone()),
        vec![
            (
                s.alt_dest_col_name.as_str(),
                Column::I32(sample.alternatives.clone()),
            ),
            ("prob", Column::F32(sample.probs.clone())),
            ("pick_count", Column::U32(sample.pick_counts.clone())),
            ("od_logsum", Column::F64(od_logsum)),
            ("dp_logsum", Column::F64(dp_logsum)),
        ],
    );
    let r = interaction_sample_simulate(
        p,
        &SampleSimulateCall {
            choosers: &Frame::from_table(&trips),
            alternatives: &destination_sample,
            spec: &spec,
            choice_column: &s.alt_dest_col_name,
            allow_zero_probs: true,
            zero_prob_choice_val: Some(NO_DESTINATION),
            want_logsums,
            locals: &locals,
            trace_label: &sim_label,
            // trip_destination.py:1118-1120: keyed to every alternative zone,
            // zero-size zones included.
            alts_context: crate::eet::AltsContext::from_ids(&alternatives.index.values),
        },
    )?;
    // trip_destination.py:1090-1093: failed zero-probability destinations
    // are dropped. maybe_bias_logsums (:1183-1184) changes nothing unless
    // bias_location_choice_logsums_for_poisson_sampling is on, which
    // sampling refuses.
    let keep: Vec<usize> = (0..r.choices.len())
        .filter(|&i| r.choices[i] != NO_DESTINATION)
        .collect();
    Ok(Destinations {
        trip_ids: keep.iter().map(|&i| r.chooser_ids[i]).collect(),
        choices: keep.iter().map(|&i| r.choices[i]).collect(),
        logsums: if want_logsums {
            let l = r
                .logsums
                .ok_or_else(|| Error::new(format!("{sim_label}: no logsums")))?;
            Some(keep.iter().map(|&i| l[i]).collect())
        } else {
            None
        },
    })
}

/// The segments of `groupby(column, observed=True)`: for a categorical, the
/// categories that occur, in category order; for strings, the distinct
/// values, sorted. Missing values form no group. Rows keep their order.
fn group_rows(t: &Table, column: &str) -> Result<Vec<(String, Vec<usize>)>> {
    let c = t.column(column)?;
    let l = labels(c, column)?;
    let order: Vec<String> = match c {
        Column::Cat { categories, .. } => categories.clone(),
        _ => {
            let mut v: Vec<String> = l.iter().flatten().cloned().collect();
            v.sort();
            v.dedup();
            v
        }
    };
    let mut out = Vec::new();
    for key in order {
        let rows: Vec<usize> = (0..l.len())
            .filter(|&i| l[i].as_deref() == Some(key.as_str()))
            .collect();
        if !rows.is_empty() {
            out.push((key, rows));
        }
    }
    Ok(out)
}

fn bool_column(t: &Table, name: &str) -> Result<Vec<bool>> {
    match t.column(name)? {
        Column::Bool(v) => Ok(v.clone()),
        other => bail!("{}.{name} is {}, expected bool", t.name(), other.dtype()),
    }
}

/// `trips.loc[ids, column] = values` for an existing integer or bool
/// column, keeping its dtype.
fn set_by_id(
    trips: &mut Table,
    column: &str,
    at: &HashMap<i64, usize>,
    ids: &[i64],
    values: Column,
) -> Result<()> {
    let index = Index::new(Some(trips.index_name()), ids.to_vec());
    for id in ids {
        if !at.contains_key(id) {
            bail!("trips.loc: trip {id} is not in trips");
        }
    }
    assign_in_place(trips, &frame_with(index, vec![(column, values)]))
}

/// `run_trip_destination` (`trip_destination.py:1292-1601`) with one chunk
/// and without estimation or saved sample tables. Returns the trips sorted
/// by trip ID with `destination`, `origin`, `failed`, and the logsum column
/// updated.
pub fn run_trip_destination(
    p: &mut Pipeline,
    trips: &Table,
    tours_merged: &Table,
    s: &TripDestinationSettings,
    trace_label: &str,
) -> Result<Table> {
    // trip_destination.py:1336-1342
    let logsum_setup = match &s.logsum_settings {
        Some(file) => {
            let raw = p.config().model_settings(file)?;
            Some(LogsumSetup {
                file: file.clone(),
                settings: TourModeSettings::from_settings(&raw)?,
                tours_merged_columns: raw.str_list("TOURS_MERGED_CHOOSER_COLUMNS")?,
            })
        }
        None => None,
    };
    // trip_destination.py:1344-1345
    let logsum_column_name = s.dest_choice_logsum_column_name.clone();
    let want_logsums = logsum_column_name.is_some();

    let land_use = p.frame("land_use")?;

    // trip_destination.py:1355: trips.sort_index() (trip IDs are unique, so
    // any sort gives the same order).
    let mut trips = if crate::location::frames::is_monotonic_increasing(trips.index()) {
        trips.clone()
    } else {
        let mut order: Vec<usize> = (0..trips.len()).collect();
        order.sort_by_key(|&i| trips.index()[i]);
        trips.take(&order)
    };
    let n = trips.len();
    let trip_num = ints(&trips, "trip_num")?;
    let trip_count = ints(&trips, "trip_count")?;
    // trip_destination.py:1356-1357: the next row's trip ID, or 0 for the
    // last trip of a leg.
    let next_trip_id: Vec<i64> = (0..n)
        .map(|i| {
            if trip_num[i] < trip_count[i] {
                trips.index()[(i + 1) % n]
            } else {
                0
            }
        })
        .collect();

    // trip_destination.py:1362-1372
    if p.rng().step_name() == Some(PURPOSE_AND_DESTINATION) {
        let tour_ids = ints(&trips, "tour_id")?;
        let at: HashMap<i64, usize> = tours_merged
            .index()
            .iter()
            .enumerate()
            .map(|(i, &t)| (t, i))
            .collect();
        let as_int = |c: &str| -> Result<Vec<i64>> {
            let v = tours_merged
                .column(c)?
                .to_f64()
                .ok_or_else(|| Error::new(format!("tours_merged.{c} is not numeric")))?;
            tour_ids
                .iter()
                .map(|t| {
                    let x = at
                        .get(t)
                        .map(|&i| v[i])
                        .ok_or_else(|| Error::new(format!("tour {t} is not in tours_merged")))?;
                    if !x.is_finite() {
                        bail!("tour {t} has no {c} (astype(np.int64) of NaN)");
                    }
                    Ok(x as i64)
                })
                .collect()
        };
        let tour_destination = as_int("destination")?;
        let tour_origin = as_int("origin")?;
        let outbound = bool_column(&trips, "outbound")?;
        let pick = |a: &[i64], b: &[i64]| -> Vec<i64> {
            (0..n)
                .map(|i| if outbound[i] { a[i] } else { b[i] })
                .collect()
        };
        trips.set(
            "destination",
            Column::I64(pick(&tour_destination, &tour_origin)),
        )?;
        trips.set("origin", Column::I64(pick(&tour_origin, &tour_destination)))?;
        trips.set("failed", Column::Bool(vec![false; n]))?;
    }

    // trip_destination.py:1412-1420
    let mut tm_cols: Vec<String> = match &logsum_setup {
        Some(l) => l.tours_merged_columns.clone(),
        None => Vec::new(),
    };
    tm_cols.retain(|c| !s.redundant_tours_merged_chooser_columns.contains(c));
    if tm_cols.contains(&s.primary_dest) {
        bail!(
            "{}: PRIMARY_DEST {} is among TOURS_MERGED_CHOOSER_COLUMNS",
            s.file,
            s.primary_dest
        );
    }
    let mut tours_merged_cols = Table::new(
        "tours_merged",
        tours_merged.index_name(),
        tours_merged.index().to_vec(),
    );
    for c in &tm_cols {
        let col = tours_merged.column(c).map_err(|e| {
            Error::new(e.to_string()).context("tours_merged[TOURS_MERGED_CHOOSER_COLUMNS]")
        })?;
        tours_merged_cols.set(c, col.clone())?;
    }

    // trip_destination.py:1426-1433: the trip size terms, as a matrix the
    // specs read and as the alternatives (every zone, indexed by
    // ALT_DEST_COL_NAME).
    let size_terms = SizeTermCalculator::new(p, "trip")?.destination_size_terms;
    let matrix = Rc::new(DataFrameMatrix::new(&size_terms)?);
    let mut alternatives = Frame::new(Index::new(
        Some(&s.alt_dest_col_name),
        size_terms.index().to_vec(),
    ));
    for c in size_terms.column_names() {
        alternatives.set(c, size_terms.column(c)?.clone());
    }

    // trip_destination.py:1438-1444: intermediate trips, by ascending
    // trip_num. The mask is fixed before the loop.
    let intermediate: Vec<bool> = (0..n).map(|i| trip_num[i] < trip_count[i]).collect();
    let nums: Vec<i64> = (0..n)
        .filter(|&i| intermediate[i])
        .map(|i| trip_num[i])
        .collect();
    let held = p.set_size_terms(vec![("size_terms".to_string(), matrix)]);
    let result = (|| -> Result<()> {
        let (Some(&first), Some(&last)) = (nums.iter().min(), nums.iter().max()) else {
            return Ok(());
        };
        let at: HashMap<i64, usize> = trips
            .index()
            .iter()
            .enumerate()
            .map(|(i, &t)| (t, i))
            .collect();
        for k in first..=last {
            let nth_label = format!("{trace_label}.trip_num_{k}");
            let rows: Vec<usize> = (0..n)
                .filter(|&i| intermediate[i] && trip_num[i] == k)
                .collect();
            let mut nth = trips.take(&rows);
            // trip_destination.py:1450-1464: the trips preprocessor, with
            // network_los and size_terms (bound by the pipeline) and the
            // model's CONSTANTS.
            let mut pre_locals: Vec<(String, Value)> = vec![(
                "network_los".to_string(),
                Value::Host(Rc::from("network_los")),
            )];
            pre_locals.extend(s.constants.iter().cloned());
            annotate_preprocessor(p, &mut nth, s.preprocessor.as_ref(), &pre_locals)
                .map_err(|e| e.context(&nth_label))?;
            // trip_destination.py:1466-1485: without sharrow the skim dict
            // has no map_time_periods_from_series, so trip_period stays as
            // the preprocessor wrote it.

            // trip_destination.py:1491-1538
            let mut dest = Destinations {
                logsums: want_logsums.then(Vec::new),
                ..Default::default()
            };
            for (purpose, seg_rows) in group_rows(&nth, "primary_purpose")? {
                let segment = nth.take(&seg_rows);
                let d = choose_trip_destination(
                    p,
                    &purpose,
                    &segment,
                    &alternatives,
                    &tours_merged_cols,
                    s,
                    want_logsums,
                    logsum_setup.as_ref(),
                    &land_use,
                    &format!("{nth_label}.{purpose}"),
                )?;
                dest.trip_ids.extend(d.trip_ids);
                dest.choices.extend(d.choices);
                if let (Some(a), Some(b)) = (dest.logsums.as_mut(), d.logsums) {
                    a.extend(b);
                }
            }
            // trip_destination.py:1540-1542
            if s.fail_some_trips_for_testing && !dest.trip_ids.is_empty() {
                dest.trip_ids.remove(0);
                dest.choices.remove(0);
                if let Some(l) = dest.logsums.as_mut() {
                    l.remove(0);
                }
            }
            // trip_destination.py:1544-1555: nth trips without a destination
            // (Index.difference, sorted) fail; the next trip starts where the
            // failed one did.
            let nth_ids = nth.index().to_vec();
            let mut chosen = dest.trip_ids.clone();
            chosen.sort_unstable();
            let failed_ids: Vec<i64> = nth_ids
                .iter()
                .copied()
                .filter(|t| chosen.binary_search(t).is_err())
                .collect();
            let nth_next: HashMap<i64, i64> = rows
                .iter()
                .map(|&i| (trips.index()[i], next_trip_id[i]))
                .collect();
            if !failed_ids.is_empty() {
                let next_ids: Vec<i64> = failed_ids.iter().map(|t| nth_next[t]).collect();
                let origin = ints(&trips, "origin")?;
                let failed_origins: Vec<i64> = failed_ids.iter().map(|t| origin[at[t]]).collect();
                set_by_id(
                    &mut trips,
                    "failed",
                    &at,
                    &failed_ids,
                    Column::Bool(vec![true; failed_ids.len()]),
                )?;
                set_by_id(
                    &mut trips,
                    "destination",
                    &at,
                    &failed_ids,
                    Column::I64(vec![NO_DESTINATION; failed_ids.len()]),
                )?;
                set_by_id(
                    &mut trips,
                    "origin",
                    &at,
                    &next_ids,
                    Column::I64(failed_origins),
                )?;
            }
            if dest.trip_ids.is_empty() {
                continue;
            }
            // trip_destination.py:1563-1591. The choices are the int32
            // dest_taz values of the sample.
            let choice_col = Column::I32(
                dest.choices
                    .iter()
                    .map(|&c| {
                        i32::try_from(c)
                            .map_err(|_| Error::new(format!("zone {c} does not fit int32")))
                    })
                    .collect::<Result<_>>()?,
            );
            let index = Index::new(Some(trips.index_name()), dest.trip_ids.clone());
            assign_in_place(
                &mut trips,
                &frame_with(index.clone(), vec![("destination", choice_col.clone())]),
            )?;
            if let Some(name) = &logsum_column_name {
                let Some(l) = &dest.logsums else {
                    bail!("{nth_label}: no logsums for {name}");
                };
                if trips.has(name) {
                    assign_in_place(
                        &mut trips,
                        &frame_with(index, vec![(name, Column::F64(l.clone()))]),
                    )?;
                } else {
                    // core/util.py:397-399: a new column the frame covers only
                    // in part is NaN elsewhere.
                    let mut full = vec![f64::NAN; n];
                    for (t, &v) in dest.trip_ids.iter().zip(l) {
                        full[at[t]] = v;
                    }
                    trips.set(name, Column::F64(full))?;
                }
            }
            let next_ids: Vec<i64> = dest.trip_ids.iter().map(|t| nth_next[t]).collect();
            let index = Index::new(Some(trips.index_name()), next_ids);
            assign_in_place(&mut trips, &frame_with(index, vec![("origin", choice_col)]))?;
        }
        Ok(())
    })();
    p.set_size_terms(held);
    result?;
    // trip_destination.py:1593: next_trip_id is never a column here.
    Ok(trips)
}

/// The `trip_destination` step (`trip_destination.py:1604-1780`) without
/// estimation or saved sample tables. With school escorting, escort trips
/// keep the destinations the escort model gave them, and every trip's
/// origin is then the previous trip's destination (`:1654-1660`,
/// `:1726-1740`).
pub fn trip_destination(p: &mut Pipeline) -> Result<()> {
    let trace_label = "trip_destination";
    let s = TripDestinationSettings::read(p, "trip_destination.yaml")?;
    let trips = p.dataframe("trips")?;
    let tm = tours_merged(p)?;
    // trip_destination.py:1654-1660
    let full_index = trips.index().to_vec();
    let (trips, escort) = if p.has_table("school_escort_trips") {
        let (rest, esc) =
            crate::steps::school_escorting::split_out_school_escorting_trips(p, &trips)?;
        (rest, Some(esc))
    } else {
        (trips, None)
    };
    let mut trips = run_trip_destination(p, &trips, &tm, &s, trace_label)?;

    // trip_destination.py:1686-1695
    let testing_fail = p
        .config()
        .settings()
        .get("testing_fail_trip_destination")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let failed = bool_column(&trips, "failed")?;
    if testing_fail && !failed.iter().any(|&f| f) {
        let num = ints(&trips, "trip_num")?;
        let count = ints(&trips, "trip_count")?;
        let origin = ints(&trips, "origin")?;
        let inter: Vec<usize> = (0..trips.len()).filter(|&i| num[i] < count[i]).collect();
        let Some(fail_o) = inter.iter().map(|&i| origin[i]).max() else {
            bail!(
                "can't honor 'testing_fail_trip_destination' setting because no intermediate trips"
            );
        };
        let f: Vec<bool> = (0..trips.len())
            .map(|i| origin[i] == fail_o && num[i] < count[i])
            .collect();
        trips.set("failed", Column::Bool(f))?;
    }

    // trip_destination.py:1713-1724
    if s.cleanup {
        let failed = bool_column(&trips, "failed")?;
        if failed.iter().any(|&f| f) {
            crate::trips::flag_failed_trip_leg_mates(&mut trips, "failed")?;
            trips = crate::trips::cleanup_failed_trips(trips)?;
        }
        if trips.has("failed") {
            trips.drop("failed")?;
        }
    }
    // trip_destination.py:1726-1740
    if let Some(mut esc) = escort {
        let ids = esc.index().to_vec();
        let dest =
            crate::steps::school_escorting::school_escort_trip_column(p, "destination", &ids)?;
        esc.set("destination", dest)?;
        trips = crate::steps::school_escorting::rejoin_school_escorting_trips(
            &full_index,
            &trips,
            &esc,
        )?;
        // astype(int)
        let dest: Vec<i64> = trips
            .column("destination")?
            .to_f64()
            .ok_or_else(|| Error::new("trips.destination is not numeric"))?
            .iter()
            .map(|&x| {
                if x.is_finite() {
                    Ok(x as i64)
                } else {
                    bail!("a trip destination is NaN; astype(int) cannot convert it")
                }
            })
            .collect::<Result<_>>()?;
        // The origin of every trip but each tour's first outbound trip is
        // the destination of the trip before it on the tour.
        let num = ints(&trips, "trip_num")?;
        let outbound = bool_column(&trips, "outbound")?;
        let tour = ints(&trips, "tour_id")?;
        let origin = trips
            .column("origin")?
            .to_f64()
            .ok_or_else(|| Error::new("trips.origin is not numeric"))?;
        let mut last: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
        let mut new_origin = Vec::with_capacity(trips.len());
        for i in 0..trips.len() {
            let prev = last.insert(tour[i], dest[i]);
            let o = if num[i] == 1 && outbound[i] {
                origin[i]
            } else {
                match prev {
                    Some(d) => d as f64,
                    None => f64::NAN,
                }
            };
            if !o.is_finite() {
                bail!(
                    "trip {} has no origin; astype(int) cannot convert NaN",
                    trips.index()[i]
                );
            }
            new_origin.push(o as i64);
        }
        trips.set("destination", Column::I64(dest))?;
        trips.set("origin", Column::I64(new_origin))?;
    }
    p.add_table(trips)?;
    let annotate = s.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &[])
}

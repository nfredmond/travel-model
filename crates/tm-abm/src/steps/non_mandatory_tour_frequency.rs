//! `non_mandatory_tour_frequency` (`abm/models/non_mandatory_tour_frequency.py`).

use std::collections::HashMap;

use tm_choice::MatrixRef;
use tm_choice::logit::draw_and_make_choices;
use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::config::{ModelSettings, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::interaction_simulate::{InteractionSimulateCall, interaction_simulate};
use crate::location::sample::record_failed_rows;
use crate::pandas_csv::CsvColumn;
use crate::pipeline::Pipeline;
use crate::scheduling::expressions::overlap_locals;
use crate::scheduling::timetable::{person_timetable, tdd_alts, with_timetable};
use crate::steps::expressions::{annotate_preprocessor, annotate_tables};
use crate::steps::tables::persons_merged;
use crate::tours::frequency::{AltLabel, FrequencyAlts, TourCounts, process_non_mandatory_tours};
use crate::tours::table::{extend_table, labels, to_categorical};
use crate::yaml::Value as Yaml;

/// The alternatives file (`non_mandatory_tour_frequency.py:206-208`).
pub const ALTERNATIVES_FILE: &str = "non_mandatory_tour_frequency_alternatives.csv";
/// The extension probabilities (`non_mandatory_tour_frequency.py:38-40`).
pub const EXTENSION_PROBS_FILE: &str = "non_mandatory_tour_frequency_extension_probs.csv";
/// The column with each alternative's total tours, used by the spec and
/// dropped before tours are made (`:209-223`, `:352`).
pub const TOT_TOURS: &str = "tot_tours";

/// `extend_tour_counts` columns (`non_mandatory_tour_frequency.py:91-93`).
const PROBABILITY_COLUMNS: [&str; 3] = ["0_tours", "1_tours", "2_tours"];
const JOIN_COLUMNS: [&str; 3] = ["ptype", "has_mandatory_tour", "has_joint_tour"];
const TOUR_TYPE_COL: &str = "nonmandatory_tour_type";

/// One `SPEC_SEGMENTS` entry (`NonMandatoryTourSpecSegment`, `:157-160`).
#[derive(Clone, Debug)]
pub struct SpecSegment {
    pub name: String,
    pub ptype: i64,
    pub coefficients: String,
}

/// `NonMandatoryTourFrequencySettings` (`:163-181`).
#[derive(Clone, Debug)]
pub struct NonMandatoryTourFrequencySettings {
    pub raw: ModelSettings,
    pub spec: String,
    pub spec_segments: Vec<SpecSegment>,
    pub constants: crate::yaml::Mapping,
    pub preprocessor: Option<Preprocessor>,
}

impl NonMandatoryTourFrequencySettings {
    pub fn read(p: &Pipeline, file: &str) -> Result<NonMandatoryTourFrequencySettings> {
        let raw = p.config().model_settings(file)?;
        let mut spec_segments = Vec::new();
        match raw.get("SPEC_SEGMENTS") {
            None | Some(Yaml::Null) => {}
            Some(Yaml::Seq(items)) => {
                for item in items {
                    let Some(m) = item.as_map() else {
                        bail!("{file}: SPEC_SEGMENTS entries must be mappings");
                    };
                    let name = m.get("NAME").and_then(Yaml::as_str);
                    let ptype = m.get("PTYPE").and_then(Yaml::as_i64);
                    let coef = m.get("COEFFICIENTS").and_then(Yaml::as_str);
                    let (Some(name), Some(ptype), Some(coef)) = (name, ptype, coef) else {
                        bail!(
                            "{file}: each SPEC_SEGMENTS entry needs NAME, PTYPE, and COEFFICIENTS"
                        );
                    };
                    spec_segments.push(SpecSegment {
                        name: name.to_string(),
                        ptype,
                        coefficients: coef.to_string(),
                    });
                }
            }
            Some(other) => bail!(
                "{file}: SPEC_SEGMENTS must be a list, found {}",
                other.type_name()
            ),
        }
        // :180: an alternatives preprocessor would add columns to the
        // alternatives, which then also become tour types (:386); no
        // shipped model sets it.
        if raw.get("alts_preprocessor").is_some_and(|v| !v.is_null()) {
            bail!("{file}: 'alts_preprocessor' is not supported");
        }
        Ok(NonMandatoryTourFrequencySettings {
            spec: raw.req_str("SPEC")?,
            spec_segments,
            constants: raw.constants()?,
            preprocessor: raw.preprocessor("preprocessor")?,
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

/// The alternatives with `tot_tours` (`:206-223`): added as the row sum
/// when the file lacks it. A `tot_tours` that differs from the row sum is
/// only a warning upstream and is kept.
pub fn read_alternatives(p: &Pipeline) -> Result<FrequencyAlts> {
    // :206-208: read_model_alts(..., set_index=None), so the labels are the
    // row numbers.
    let mut alts = FrequencyAlts::read(p, ALTERNATIVES_FILE, None)?;
    if !alts.columns.iter().any(|c| c == TOT_TOURS) {
        // :211
        for row in alts.values.iter_mut() {
            let s: i64 = row.iter().sum();
            row.push(s);
        }
        alts.columns.push(TOT_TOURS.to_string());
    }
    Ok(alts)
}

/// The alternatives as the interaction table: one row per alternative,
/// indexed by its row number (an unnamed `RangeIndex`), one int64 column
/// per alternatives column.
pub fn alternatives_frame(alts: &FrequencyAlts) -> Result<Frame> {
    let ids = alts
        .labels
        .iter()
        .map(|l| match l {
            AltLabel::Int(i) => Ok(*i),
            AltLabel::Str(s) => Err(Error::new(format!(
                "alternative label {s} is not a row number"
            ))),
        })
        .collect::<Result<Vec<_>>>()?;
    let mut f = Frame::new(Index::new(None, ids));
    for (j, c) in alts.columns.iter().enumerate() {
        f.set(c, Column::I64(alts.values.iter().map(|r| r[j]).collect()));
    }
    Ok(f)
}

/// The alternatives without `tot_tours` (`del alternatives["tot_tours"]`,
/// `:352`): the tour types and their counts.
fn without_tot_tours(alts: &FrequencyAlts) -> FrequencyAlts {
    let keep: Vec<usize> = (0..alts.columns.len())
        .filter(|&j| alts.columns[j] != TOT_TOURS)
        .collect();
    FrequencyAlts {
        labels: alts.labels.clone(),
        columns: keep.iter().map(|&j| alts.columns[j].clone()).collect(),
        values: alts
            .values
            .iter()
            .map(|r| keep.iter().map(|&j| r[j]).collect())
            .collect(),
    }
}

/// `extension_probs(state)` (`:37-47`): one row per (ptype,
/// has_mandatory_tour, has_joint_tour, tour type), with the cumulative
/// probabilities turned into individual ones. `2_tours` is computed first,
/// from the cumulative `1_tours` (`:44-45`).
#[derive(Clone, Debug)]
pub struct ExtensionProbs {
    /// `JOIN_COLUMNS` then `nonmandatory_tour_type`, per row.
    pub keys: Vec<[i64; 4]>,
    /// `0_tours`, `1_tours`, `2_tours`, per row.
    pub probs: Vec<[f64; 3]>,
}

impl ExtensionProbs {
    pub fn read(p: &Pipeline) -> Result<ExtensionProbs> {
        let f = p.config().csv(EXTENSION_PROBS_FILE)?;
        let ints = |name: &str| -> Result<Vec<i64>> {
            match f.column(name) {
                Some(CsvColumn::Int(v)) => Ok(v.clone()),
                Some(other) => bail!(
                    "{EXTENSION_PROBS_FILE}: '{name}' is {}, expected integers",
                    other.dtype_name()
                ),
                None => bail!("{EXTENSION_PROBS_FILE} has no '{name}' column"),
            }
        };
        let floats = |name: &str| -> Result<Vec<f64>> {
            match f.column(name) {
                Some(CsvColumn::Int(v)) => Ok(v.iter().map(|&x| x as f64).collect()),
                Some(CsvColumn::Float(v)) => Ok(v.clone()),
                Some(other) => bail!(
                    "{EXTENSION_PROBS_FILE}: '{name}' is {}, expected numbers",
                    other.dtype_name()
                ),
                None => bail!("{EXTENSION_PROBS_FILE} has no '{name}' column"),
            }
        };
        let k: Vec<Vec<i64>> = JOIN_COLUMNS
            .iter()
            .chain(std::iter::once(&TOUR_TYPE_COL))
            .map(|c| ints(c))
            .collect::<Result<_>>()?;
        let c0 = floats(PROBABILITY_COLUMNS[0])?;
        let c1 = floats(PROBABILITY_COLUMNS[1])?;
        let c2 = floats(PROBABILITY_COLUMNS[2])?;
        let n = f.len();
        Ok(ExtensionProbs {
            keys: (0..n)
                .map(|r| [k[0][r], k[1][r], k[2][r], k[3][r]])
                .collect(),
            // :44-45
            probs: (0..n)
                .map(|r| [c0[r], c1[r] - c0[r], c2[r] - c1[r]])
                .collect(),
        })
    }
}

/// `extend_tour_counts(state, persons, tour_counts, alternatives,
/// trace_label)` (`:50-154`).
///
/// Only persons with 1 to 4 tours in all can get more (`:99`, inclusive).
/// For each tour type in column order, persons whose count of that type is
/// the most any alternative has (`:113-116`) draw the number of extra tours
/// (0, 1, or 2) from the extension probabilities of their person type,
/// mandatory and joint tour flags, and tour type (`:122-127`, a left merge:
/// a person with no matching row gets NaN probabilities and so a failed
/// choice of -99, which is added like any other). Each tour type's draw is
/// one `make_choices` call: one uniform per person from the persons
/// channel (`:131-136`). The counts are updated in place, so a later tour
/// type sees the extended counts but the 1-to-4 test is not redone.
pub fn extend_tour_counts(
    p: &mut Pipeline,
    persons: &Table,
    counts: &mut TourCounts,
    alternatives: &FrequencyAlts,
    trace_label: &str,
) -> Result<()> {
    let probs_spec = ExtensionProbs::read(p)?;
    // :96 persons[JOIN_COLUMNS], read by person ID (persons.loc[...]).
    let by_id = persons.positions_by_id()?;
    let join: Vec<Vec<i64>> = JOIN_COLUMNS
        .iter()
        .map(|c| {
            persons
                .column(c)?
                .to_i64()
                .ok_or_else(|| Error::new(format!("persons.{c} is not an integer column")))
        })
        .collect::<Result<_>>()?;
    let k = counts.tour_types.len();
    let n = counts.parent_ids.len();
    // :99
    let extend: Vec<bool> = (0..n)
        .map(|r| {
            let s: i64 = counts.counts[r * k..(r + 1) * k].iter().sum();
            (1..=4).contains(&s)
        })
        .collect();
    if !extend.iter().any(|&b| b) {
        return Ok(());
    }
    let channel = p.channel_for_index(persons.index_name())?.to_string();
    let skip = p.skip_failed_choices()?;
    for (i, tour_type) in alternatives.columns.iter().enumerate() {
        // :109
        let i_tour_type = i as i64 + 1;
        let tour_type_trace_label = format!("{trace_label}.{tour_type}");
        let Some(j) = counts.tour_types.iter().position(|t| t == tour_type) else {
            bail!("tour counts have no column {tour_type}");
        };
        // :113-116
        let max = alternatives
            .values
            .iter()
            .map(|r| r[i])
            .max()
            .ok_or_else(|| Error::new("no alternatives"))?;
        let rows: Vec<usize> = (0..n)
            .filter(|&r| extend[r] && counts.counts[r * k + j] == max)
            .collect();
        // :118-119
        if rows.is_empty() {
            continue;
        }
        // :122-127
        let ids: Vec<i64> = rows.iter().map(|&r| counts.parent_ids[r]).collect();
        let mut probs = Vec::with_capacity(ids.len() * 3);
        for id in &ids {
            let Some(&pr) = by_id.get(id) else {
                bail!("person {id} with tour counts is not among the choosers");
            };
            let key = [join[0][pr], join[1][pr], join[2][pr], i_tour_type];
            let matches: Vec<usize> = (0..probs_spec.keys.len())
                .filter(|&s| probs_spec.keys[s] == key)
                .collect();
            match matches.as_slice() {
                [] => probs.extend([f64::NAN; 3]),
                [s] => probs.extend(probs_spec.probs[*s]),
                _ => bail!(
                    "{EXTENSION_PROBS_FILE}: {} rows match {key:?}, so set_index fails upstream",
                    matches.len()
                ),
            }
        }
        // :131-136
        let pm = MatrixRef::new(&probs, ids.len(), 3).map_err(|e| Error::new(e.to_string()))?;
        let (choices, _rands) = draw_and_make_choices(p.rng_mut(), &channel, &ids, pm, false, skip)
            .map_err(|e| Error::new(e.to_string()).context(&tour_type_trace_label))?;
        let sub = Frame::from_table(
            &persons.take(&ids.iter().map(|id| by_id[id]).collect::<Vec<usize>>()),
        );
        record_failed_rows(
            p,
            &format!("{tour_type_trace_label}.make_choices.bad_probs"),
            &choices.failed,
            &sub,
        )?;
        // :139-140
        if choices.choices.iter().any(|&c| c != 0) {
            for (&r, &c) in rows.iter().zip(&choices.choices) {
                counts.counts[r * k + j] += i64::from(c);
            }
        }
    }
    Ok(())
}

/// `non_mandatory_tour_frequency` (`non_mandatory_tour_frequency.py:184-525`),
/// without estimation.
///
/// 1. Persons whose CDAP activity is `M` or `N` are the choosers (`:226-227`).
///    The preprocessor annotates them with the person time windows
///    (`person_max_window`, `person_available_periods`) and the constants
///    (`:231-247`).
/// 2. For each `SPEC_SEGMENTS` entry, the persons of its person type
///    (`choosers.ptype == PTYPE`, `:272`; `SEGMENT_COL` is not read) choose
///    an alternative with [`interaction_simulate`] over the 96 alternatives,
///    using the spec column named for the segment and the segment's
///    coefficients file (`:265-347`). Empty segments are skipped.
/// 3. Every person gets `non_mandatory_tour_frequency`, the chosen
///    alternative's row number, or for non-choosers the first row number
///    (`(alternatives.sum(axis=1) == 0).index[0]` is the first index label
///    whatever the sums are, `:360`), as int16 (`:362-364`).
/// 4. The chosen alternatives' counts are extended
///    ([`extend_tour_counts`], `:386-396`) and the tours created with
///    stable IDs ([`process_non_mandatory_tours`], `:430-433`); `tour_type`
///    becomes a categorical over the alternatives' columns (`:436-441`).
/// 5. The tours are appended to the tours table and given random streams
///    (`:485-488`); with school escorting, every tour is renumbered
///    (`:490-492`); persons are added (`:494`), and the settings'
///    `annotate_*` specs run with the constants (`:519-525`).
pub fn non_mandatory_tour_frequency(p: &mut Pipeline) -> Result<()> {
    let trace_label = "non_mandatory_tour_frequency";
    let settings = NonMandatoryTourFrequencySettings::read(p, "non_mandatory_tour_frequency.yaml")?;
    let constants: Vec<(String, Value)> = mapping_names(&settings.constants).into_iter().collect();

    // :206-223
    let alternatives = read_alternatives(p)?;
    let alternatives_frame = alternatives_frame(&alternatives)?;

    // The step's injected tables, as they stood when it began.
    let mut persons = p.dataframe("persons")?;
    let persons_merged = persons_merged(p)?;

    // :226-227
    let activity = labels(persons_merged.column("cdap_activity")?, "cdap_activity")?;
    let rows: Vec<usize> = (0..persons_merged.len())
        .filter(|&i| matches!(activity[i].as_deref(), Some("M") | Some("N")))
        .collect();
    let mut choosers = persons_merged.take(&rows);

    // :231-247: the overlap helpers read the persons timetable.
    let mut locals = overlap_locals(&["person_max_window", "person_available_periods"]);
    locals.extend(constants.iter().cloned());
    let alts = tdd_alts(p)?;
    let (timetable, _) = person_timetable(p, &alts)?;
    with_timetable(p, timetable, |p| {
        annotate_preprocessor(p, &mut choosers, settings.preprocessor.as_ref(), &locals)
    })?;

    // :260-347
    let model_spec = p.config().spec(&settings.spec)?;
    let Some(ptype) = choosers.column("ptype")?.to_i64() else {
        bail!("persons.ptype is not an integer column");
    };
    let mut chosen: Vec<(i64, i64)> = Vec::with_capacity(choosers.len());
    for segment in &settings.spec_segments {
        // :270
        let segment_spec = model_spec.select_columns(&[segment.name.as_str()])?;
        // :272
        let rows: Vec<usize> = (0..choosers.len())
            .filter(|&i| ptype[i] == segment.ptype)
            .collect();
        // :278-280
        if rows.is_empty() {
            continue;
        }
        let chooser_segment = Frame::from_table(&choosers.take(&rows));
        // :286-289
        let coefficients = p.config().coefficients(&segment.coefficients)?;
        let spec = p
            .config()
            .coefficient_matrix(&segment_spec, &coefficients)?;
        // :325-337
        let r = interaction_simulate(
            p,
            &InteractionSimulateCall {
                choosers: &chooser_segment,
                alternatives: &alternatives_frame,
                spec: &spec,
                uses_skims: false,
                locals: &constants,
                sample_size: None,
                trace_label: &format!("{trace_label}.{}", segment.name),
            },
        )?;
        chosen.extend(r.chooser_ids.into_iter().zip(r.choices));
    }

    // :352
    let alternatives = without_tot_tours(&alternatives);
    // :356: pd.concat(choices_list).sort_index(); person IDs are unique.
    chosen.sort_by_key(|&(id, _)| id);

    // :360-364
    let no_tours_alt = match alternatives.labels.first() {
        Some(AltLabel::Int(i)) => *i,
        _ => bail!("{ALTERNATIVES_FILE} has no alternatives"),
    };
    let by_person: HashMap<i64, i64> = chosen.iter().copied().collect();
    let nmtf: Vec<i16> = persons
        .index()
        .iter()
        .map(|id| by_person.get(id).copied().unwrap_or(no_tours_alt) as i16)
        .collect();
    persons.set("non_mandatory_tour_frequency", Column::I16(nmtf))?;

    // :386-387
    let parent_ids: Vec<i64> = chosen.iter().map(|&(id, _)| id).collect();
    let choice_labels: Vec<AltLabel> = chosen.iter().map(|&(_, c)| AltLabel::Int(c)).collect();
    let mut tour_counts = alternatives.counts_for(&parent_ids, &choice_labels)?;

    // :390-396
    extend_tour_counts(
        p,
        &choosers,
        &mut tour_counts,
        &alternatives,
        &format!("{trace_label}.extend_tour_counts"),
    )?;

    // :430-433
    let mut non_mandatory_tours = process_non_mandatory_tours(p, &persons, &tour_counts)?;
    let total: i64 = tour_counts.counts.iter().sum();
    if non_mandatory_tours.len() as i64 != total {
        bail!(
            "{trace_label}: created {} tours for {total} counted",
            non_mandatory_tours.len()
        );
    }

    // :436-441
    let tour_type = to_categorical(
        non_mandatory_tours.column("tour_type")?,
        &alternatives.columns,
        "tour_type",
    )?;
    non_mandatory_tours.set("tour_type", tour_type)?;

    // :485-488
    extend_table(p, "tours", non_mandatory_tours.clone())?;
    p.add_channel("tours", &non_mandatory_tours)?;

    // :490-492: with school escorting, tours are renumbered with the pure
    // escort tours counted.
    if p.has_table("school_escort_tours") {
        crate::steps::school_escorting::recompute_tour_count_statistics(p)?;
    }

    // :494
    p.add_table(persons)?;

    // :519-525
    let annotate = settings.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &constants)
}

//! The scheduling loop (`abm/models/util/vectorize_tour_scheduling.py`).
//!
//! Tours are scheduled one tour number at a time, so a person's second tour
//! sees the time window the first one left (`:1063-1083`). Within a tour
//! number, tours are scheduled by segment in settings order
//! (`TOUR_SPEC_SEGMENTS`, `:1089-1142`), each batch sorted by tour ID
//! (`:938-940`). For each batch ([`schedule_tours`]):
//!
//! 1. the tours are merged with their persons (`:791-797`);
//! 2. every tour meets every departure and duration alternative its window
//!    row can still hold ([`tdd_interaction_dataset`], `:570-653`);
//! 3. each alternative gets a mode choice logsum for its skim periods
//!    ([`crate::scheduling::logsums`], `:822-834`);
//! 4. the start and end of the owner's previous tour are added
//!    (`get_previous_tour_by_tourid`, `:529-567`);
//! 5. one alternative is chosen per tour with `interaction_sample_simulate`,
//!    the spec reading the timetable as `tt` (`:847-896`);
//! 6. the chosen footprints are written into the timetable (`:899-905`).
//!
//! The joint tour and at-work subtour variants differ only in whose time
//! windows a tour must fit and who owns the "previous tour"
//! ([`vectorize_joint_tour_scheduling`], [`vectorize_subtour_scheduling`]).

use std::collections::BTreeMap;

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;
use tm_timetable::{TddAlts, TimeTable};

use crate::config::{CoefficientMatrix, Preprocessor};
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::location::frames::is_monotonic_increasing;
use crate::location::sample_simulate::{SampleSimulateCall, interaction_sample_simulate};
use crate::pipeline::{Pipeline, table_from_frame};
use crate::scheduling::expressions::tt_local;
use crate::scheduling::logsums::{check_destination_setting, compute_tour_scheduling_logsums};
use crate::scheduling::settings::{AltsPreprocessor, TourSchedulingSettings};
use crate::scheduling::timetable::{nonce_timetable, with_timetable};
use crate::steps::expressions::assign_columns;
use crate::tours::table::{labels, merge_on_right_index};

/// `TDD_CHOICE_COLUMN` (`vectorize_tour_scheduling.py:29`).
pub const TDD_CHOICE_COLUMN: &str = "tdd";

/// Chosen alternatives: tour IDs and the tdd alternative chosen for each.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TddChoices {
    pub tour_ids: Vec<i64>,
    pub tdds: Vec<i64>,
}

impl TddChoices {
    fn extend(&mut self, other: TddChoices) {
        self.tour_ids.extend(other.tour_ids);
        self.tdds.extend(other.tdds);
    }

    pub fn len(&self) -> usize {
        self.tour_ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tour_ids.is_empty()
    }
}

/// One tour segment of a segmented scheduling model: tours whose segment
/// column equals `name` use the spec of `spec_segment_name`.
#[derive(Clone, Debug)]
pub struct TourSegment {
    pub name: String,
    pub spec_segment_name: String,
    pub spec: CoefficientMatrix,
}

/// The specs of a scheduling model (`tour_segments` in
/// `abm/models/util/tour_scheduling.py:153-228`).
#[derive(Clone, Debug)]
pub enum TourSegments {
    /// Segmented by `TOUR_SPEC_SEGMENTS`, in settings order.
    Segmented(Vec<TourSegment>),
    /// One spec for every tour.
    Unsegmented(CoefficientMatrix),
}

/// Who a batch of tours belongs to.
#[derive(Clone, Copy, Debug)]
pub struct TourOwners<'a> {
    /// Column whose value is the tour's timetable row (`person_id`,
    /// `parent_tour_id`), or `None` for the tour index (joint tours).
    pub window_id_col: Option<&'a str>,
    /// Column whose value owns the "previous tour" (`person_id`,
    /// `parent_tour_id`, `household_id`).
    pub tour_owner_id_col: &'a str,
}

/// What [`schedule_tours`] needs besides the run state.
pub struct ScheduleCall<'a> {
    pub persons_merged: &'a Table,
    /// The departure and duration alternatives, indexed by tdd ID.
    pub alts: &'a Frame,
    pub spec: &'a CoefficientMatrix,
    pub logsum_tour_purpose: Option<&'a str>,
    pub model: &'a TourSchedulingSettings,
    pub owners: TourOwners<'a>,
    pub trace_label: &'a str,
}

/// An ID column's values as integers. A float column whose values are all
/// whole numbers is accepted: subtours carry `parent_tour_id` as float64
/// (the tours table gains it from the subtours, NaN elsewhere), and pandas
/// matches such floats against integer timetable rows and owner labels
/// (`vectorize_tour_scheduling.py:1236-1241`, `:899-905`).
fn int_column(t: &Table, name: &str) -> Result<Vec<i64>> {
    let col = t.column(name)?;
    if let Some(v) = col.to_i64() {
        return Ok(v);
    }
    if col.dtype().is_float()
        && let Some(v) = col.to_f64()
        && v.iter()
            .all(|x| x.is_finite() && x.fract() == 0.0 && x.abs() < 9.0e15)
    {
        return Ok(v.into_iter().map(|x| x as i64).collect());
    }
    bail!("{}.{name} is not an integer column", t.name())
}

fn is_unique(v: &[i64]) -> bool {
    let mut s = v.to_vec();
    s.sort_unstable();
    s.windows(2).all(|w| w[0] != w[1])
}

/// `tdd_interaction_dataset` (`vectorize_tour_scheduling.py:570-653`): each
/// tour repeated over every alternative (`np.repeat`, `np.tile`,
/// `:607-616`), with the alternative's ID in `tdd` (`:623-625`), keeping the
/// rows whose footprint fits the tour's window row in the timetable
/// (`tour_available`, `:632`; `isel`, `:646`). Indexed by tour ID.
pub fn tdd_interaction_dataset(
    tt: &TimeTable,
    tours: &Table,
    alts: &Frame,
    window_id_col: &str,
) -> Result<Frame> {
    let n_alts = alts.len();
    let tour_ids = tours.index();
    let windows = int_column(tours, window_id_col)?;
    let alt_ids = &alts.index.values;
    let mut window_rep = Vec::with_capacity(tour_ids.len() * n_alts);
    let mut alt_tile = Vec::with_capacity(tour_ids.len() * n_alts);
    for &w in &windows {
        window_rep.extend(std::iter::repeat_n(w, n_alts));
        alt_tile.extend_from_slice(alt_ids);
    }
    let available = tt
        .tour_available(&window_rep, &alt_tile)
        .map_err(|e| Error::new(format!("timetable: {e}")))?;
    // vectorize_tour_scheduling.py:640
    if !available.iter().any(|&a| a) {
        bail!("no tour has an available departure and duration alternative");
    }
    let mut ids = Vec::new();
    let mut alt_pos = Vec::new();
    for (k, &a) in available.iter().enumerate() {
        if a {
            ids.push(tour_ids[k / n_alts]);
            alt_pos.push(k % n_alts);
        }
    }
    let index_name = (!tours.index_name().is_empty()).then(|| tours.index_name());
    let mut f = alts.take(&alt_pos);
    f.index = tm_expr::Index::new(index_name, ids);
    let tdd: Vec<i64> = alt_pos.iter().map(|&k| alt_ids[k]).collect();
    f.set(TDD_CHOICE_COLUMN, Column::I64(tdd));
    Ok(f)
}

/// `get_previous_tour_by_tourid` (`vectorize_tour_scheduling.py:529-567`):
/// the `start` and `end` of each owner's previous tour, as `start_previous`
/// and `end_previous`, with the alternatives' dtypes.
fn previous_tour_columns(
    owners: &[i64],
    previous: &BTreeMap<i64, i64>,
    alts: &Frame,
) -> Result<Vec<(String, Column)>> {
    let mut rows = Vec::with_capacity(owners.len());
    for o in owners {
        let Some(&tdd) = previous.get(o) else {
            bail!("owner {o} has no previous tour entry (upstream raises KeyError)");
        };
        let Some(pos) = alts.index.values.iter().position(|&a| a == tdd) else {
            bail!("previous tdd {tdd} is not an alternative");
        };
        rows.push(pos);
    }
    let mut out = Vec::new();
    for c in ["start", "end"] {
        let col = alts
            .column(c)
            .ok_or_else(|| Error::new(format!("alternatives have no '{c}' column")))?;
        out.push((format!("{c}_previous"), col.take(&rows)));
    }
    Ok(out)
}

/// `tours.sort_index()` when the index is not increasing
/// (`vectorize_tour_scheduling.py:938-940`); the sort is stable.
fn sorted_by_index(t: &Table) -> Table {
    if is_monotonic_increasing(t.index()) {
        return t.clone();
    }
    let mut order: Vec<usize> = (0..t.len()).collect();
    order.sort_by_key(|&i| t.index()[i]);
    t.take(&order)
}

/// `schedule_tours` and `_schedule_tours` (`vectorize_tour_scheduling.py:723-1002`)
/// with one chunk, without estimation or explicit error terms, for tours
/// with at most one tour per timetable row. The timetable the pipeline holds
/// ([`Pipeline::set_timetable`]) is the one the tours must fit and the one
/// the spec sees as `tt`; the chosen footprints are written into it.
/// `previous` maps each owner to the tdd of its last scheduled tour and is
/// updated. Returns the choices in tour ID order.
pub fn schedule_tours(
    p: &mut Pipeline,
    call: &ScheduleCall<'_>,
    tours: &Table,
    previous: &mut BTreeMap<i64, i64>,
) -> Result<TddChoices> {
    let tours = sorted_by_index(tours);
    // vectorize_tour_scheduling.py:946-950
    match call.owners.window_id_col {
        None => {
            if !is_unique(tours.index()) {
                bail!("{}: tour IDs repeat", call.trace_label);
            }
        }
        Some(c) => {
            if !is_unique(&int_column(&tours, c)?) {
                bail!("{}: more than one tour per timetable row", call.trace_label);
            }
        }
    }
    // vectorize_tour_scheduling.py:952-955
    if call.model.logsum_settings.is_some() {
        check_destination_setting(call.model, call.logsum_tour_purpose.unwrap_or(""))?;
    }

    // vectorize_tour_scheduling.py:791-797
    let mut merged = merge_on_right_index(&tours, "person_id", call.persons_merged, ("", "_y"))?;
    if merged.len() != tours.len() {
        bail!("{}: some tours have no person", call.trace_label);
    }
    // vectorize_tour_scheduling.py:803-805
    let window_id_col = match call.owners.window_id_col {
        Some(c) => c.to_string(),
        None => {
            let name = if merged.index_name().is_empty() {
                "index".to_string()
            } else {
                merged.index_name().to_string()
            };
            let ids = merged.index().to_vec();
            merged.set(&name, Column::I64(ids))?;
            name
        }
    };
    let window_ids = int_column(&merged, &window_id_col)?;
    // vectorize_tour_scheduling.py:808
    if !is_unique(&window_ids) {
        bail!("{}: timetable rows repeat", call.trace_label);
    }

    // vectorize_tour_scheduling.py:813-816
    let mut alt_tdd = {
        let tt = p
            .timetable()
            .ok_or_else(|| Error::new("schedule_tours needs a timetable"))?;
        tdd_interaction_dataset(tt, &merged, call.alts, &window_id_col)?
    };

    // vectorize_tour_scheduling.py:822-834
    let logsum_column = match call.logsum_tour_purpose {
        Some(purpose) => {
            let tours_frame = Frame::from_table(&merged);
            let l = compute_tour_scheduling_logsums(
                p,
                &mut alt_tdd,
                &tours_frame,
                purpose,
                call.model,
            )?;
            Column::F64(l)
        }
        // logsums = 0
        None => Column::I64(vec![0; alt_tdd.len()]),
    };
    alt_tdd.set("mode_choice_logsum", logsum_column);

    // vectorize_tour_scheduling.py:841-843
    let owners = int_column(&merged, call.owners.tour_owner_id_col)?;
    for (name, col) in previous_tour_columns(&owners, previous, call.alts)? {
        if merged.has(&name) {
            bail!("columns overlap but no suffix specified: ['{name}']");
        }
        merged.set(&name, col)?;
    }

    // vectorize_tour_scheduling.py:847-850
    let mut locals: Vec<(String, Value)> = vec![tt_local()];
    locals.extend(mapping_names(&call.model.constants));

    // vectorize_tour_scheduling.py:876-880: with explicit error terms, the
    // draws are keyed to the full tdd_alts index.
    let alts_context = if crate::eet::enabled(p)? {
        let (start, _) = crate::steps::tables::tdd_alts(p)?;
        let ids: Vec<i64> = (0..start.len() as i64).collect();
        crate::eet::AltsContext::from_ids(&ids)
    } else {
        None
    };

    // vectorize_tour_scheduling.py:883-896
    let choosers = Frame::from_table(&merged);
    let r = interaction_sample_simulate(
        p,
        &SampleSimulateCall {
            choosers: &choosers,
            alternatives: &alt_tdd,
            spec: call.spec,
            choice_column: TDD_CHOICE_COLUMN,
            allow_zero_probs: false,
            zero_prob_choice_val: None,
            want_logsums: false,
            locals: &locals,
            trace_label: call.trace_label,
            alts_context,
        },
    )?;
    if r.chooser_ids != merged.index() {
        bail!(
            "{}: choices do not line up with the tours",
            call.trace_label
        );
    }

    // vectorize_tour_scheduling.py:902
    for (o, &c) in owners.iter().zip(&r.choices) {
        previous.insert(*o, c);
    }
    // vectorize_tour_scheduling.py:905
    p.timetable_mut()
        .ok_or_else(|| Error::new("schedule_tours needs a timetable"))?
        .assign(&window_ids, &r.choices)
        .map_err(|e| Error::new(format!("timetable: {e}")))?;
    Ok(TddChoices {
        tour_ids: r.chooser_ids,
        tdds: r.choices,
    })
}

/// `run_alts_preprocessor` (`vectorize_tour_scheduling.py:656-720`): the
/// segment's `ALTS_PREPROCESSOR` (or the unsegmented one) run over the
/// alternatives, or the alternatives unchanged.
pub fn run_alts_preprocessor(
    p: &mut Pipeline,
    model: &TourSchedulingSettings,
    alts: &Frame,
    segment: &str,
    locals: &[(String, Value)],
) -> Result<Frame> {
    let pre: Option<&Preprocessor> = match &model.alts_preprocessor {
        AltsPreprocessor::BySegment(m) => m.iter().find(|(k, _)| k == segment).map(|(_, v)| v),
        AltsPreprocessor::One(pre) => Some(pre),
        AltsPreprocessor::None => None,
    };
    let Some(pre) = pre else {
        return Ok(alts.clone());
    };
    let mut t = table_from_frame("alts", alts)?;
    assign_columns(p, &mut t, pre, locals)?;
    Ok(Frame::from_table(&t))
}

/// Rows of each tour number, in ascending tour number, keeping table order
/// within a number (`groupby("tour_num", sort=True)`).
fn by_tour_num(tours: &Table) -> Result<Vec<(i64, Vec<usize>)>> {
    let nums = int_column(tours, "tour_num")?;
    let mut groups: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, &n) in nums.iter().enumerate() {
        groups.entry(n).or_default().push(i);
    }
    Ok(groups.into_iter().collect())
}

fn require_columns(t: &Table, what: &str) -> Result<()> {
    if t.is_empty() {
        bail!("{what}: no tours to schedule");
    }
    for c in ["tour_num", "tour_type"] {
        if !t.has(c) {
            bail!("{what}: tours have no '{c}' column");
        }
    }
    Ok(())
}

/// `vectorize_tour_scheduling` (`vectorize_tour_scheduling.py:1005-1175`)
/// for mandatory and non-mandatory tours: the persons timetable is the one
/// the pipeline holds, each person owns their previous tour, and the
/// timetable row is `person_id`. `alts` may be replaced by the alternatives
/// preprocessor, as upstream reassigns it (`:1112-1121`). Returns the
/// choices in scheduling order.
#[allow(clippy::too_many_arguments)]
pub fn vectorize_tour_scheduling(
    p: &mut Pipeline,
    tours: &Table,
    persons_merged: &Table,
    alts: &mut Frame,
    tour_segments: &TourSegments,
    tour_segment_col: Option<&str>,
    model: &TourSchedulingSettings,
    trace_label: &str,
) -> Result<TddChoices> {
    let trace_label = format!("{trace_label}.vectorize_tour_scheduling");
    require_columns(tours, &trace_label)?;
    // vectorize_tour_scheduling.py:1070
    let first_alt = *alts
        .index
        .values
        .first()
        .ok_or_else(|| Error::new("no departure and duration alternatives"))?;
    let mut previous: BTreeMap<i64, i64> = int_column(tours, "person_id")?
        .into_iter()
        .map(|pid| (pid, first_alt))
        .collect();
    let owners = TourOwners {
        window_id_col: Some("person_id"),
        tour_owner_id_col: "person_id",
    };
    let should_compute_logsums = model.logsum_settings.is_some();
    let mut out = TddChoices::default();
    for (tour_num, rows) in by_tour_num(tours)? {
        let nth_tours = tours.take(&rows);
        let tour_trace_label = format!("{trace_label}.tour_{tour_num}");
        match (tour_segments, tour_segment_col) {
            (TourSegments::Segmented(segments), Some(col)) => {
                let seg_labels = labels(nth_tours.column(col)?, col)?;
                for seg in segments {
                    let keep: Vec<usize> = (0..nth_tours.len())
                        .filter(|&i| seg_labels[i].as_deref() == Some(seg.name.as_str()))
                        .collect();
                    // vectorize_tour_scheduling.py:1108-1110
                    if keep.is_empty() {
                        continue;
                    }
                    let in_segment = nth_tours.take(&keep);
                    // vectorize_tour_scheduling.py:1112-1121
                    *alts = run_alts_preprocessor(p, model, alts, &seg.spec_segment_name, &[])?;
                    let label = format!("{tour_trace_label}.{}", seg.name);
                    let choices = schedule_tours(
                        p,
                        &ScheduleCall {
                            persons_merged,
                            alts,
                            spec: &seg.spec,
                            logsum_tour_purpose: should_compute_logsums
                                .then_some(seg.name.as_str()),
                            model,
                            owners,
                            trace_label: &label,
                        },
                        &in_segment,
                        &mut previous,
                    )?;
                    out.extend(choices);
                }
            }
            (TourSegments::Unsegmented(spec), None) => {
                // vectorize_tour_scheduling.py:1148-1151
                if should_compute_logsums {
                    bail!(
                        "logsums for unsegmented spec not implemented because not currently needed"
                    );
                }
                let choices = schedule_tours(
                    p,
                    &ScheduleCall {
                        persons_merged,
                        alts,
                        spec,
                        logsum_tour_purpose: None,
                        model,
                        owners,
                        trace_label: &tour_trace_label,
                    },
                    &nth_tours,
                    &mut previous,
                )?;
                out.extend(choices);
            }
            _ => bail!(
                "{trace_label}: a segmented spec needs a segment column, and an unsegmented one none"
            ),
        }
    }
    Ok(out)
}

/// `vectorize_subtour_scheduling` (`vectorize_tour_scheduling.py:1178-1305`):
/// at-work subtours must fit inside their parent work tour. A nonce
/// timetable has one row per parent tour, masked to the parent's footprint
/// (`assign_subtour_mask`, `:1236-1241`); each parent tour owns its
/// subtours' previous tour; no logsums. The persons timetable is not
/// touched (`:1302-1303`).
#[allow(clippy::too_many_arguments)]
pub fn vectorize_subtour_scheduling(
    p: &mut Pipeline,
    parent_tour_ids: &[i64],
    parent_tdds: &[i64],
    subtours: &Table,
    persons_merged: &Table,
    alts: &Frame,
    tdd_alts: &TddAlts,
    spec: &CoefficientMatrix,
    model: &TourSchedulingSettings,
    trace_label: &str,
) -> Result<TddChoices> {
    let trace_label = if trace_label.is_empty() {
        "vectorize_non_mandatory_tour_scheduling".to_string()
    } else {
        trace_label.to_string()
    };
    require_columns(subtours, &trace_label)?;
    let mut tt = nonce_timetable(parent_tour_ids, tdd_alts)?;
    tt.assign_subtour_mask(parent_tour_ids, parent_tdds)
        .map_err(|e| Error::new(format!("timetable: {e}")))?;
    let first_alt = alts.index.values[0];
    let mut previous: BTreeMap<i64, i64> = int_column(subtours, "parent_tour_id")?
        .into_iter()
        .map(|id| (id, first_alt))
        .collect();
    let owners = TourOwners {
        window_id_col: Some("parent_tour_id"),
        tour_owner_id_col: "parent_tour_id",
    };
    let (out, _) = with_timetable(p, tt, |p| {
        let mut out = TddChoices::default();
        for (tour_num, rows) in by_tour_num(subtours)? {
            let nth_tours = subtours.take(&rows);
            // vectorize_tour_scheduling.py:1270
            if !is_unique(&int_column(&nth_tours, "parent_tour_id")?) {
                bail!("{trace_label}: two subtours of one parent share tour number {tour_num}");
            }
            let label = format!("{trace_label}.tour_{tour_num}");
            out.extend(schedule_tours(
                p,
                &ScheduleCall {
                    persons_merged,
                    alts,
                    spec,
                    logsum_tour_purpose: None,
                    model,
                    owners,
                    trace_label: &label,
                },
                &nth_tours,
                &mut previous,
            )?);
        }
        Ok(out)
    })?;
    Ok(out)
}

/// `build_joint_tour_timetables` (`vectorize_tour_scheduling.py:1308-1328`):
/// a timetable with one row per joint tour holding the union of its
/// participants' windows, added participant number by participant number.
/// `participants` has `tour_id`, `person_id`, and `participant_num`.
pub fn build_joint_tour_timetables(
    joint_tour_ids: &[i64],
    participants: &Table,
    persons_timetable: &TimeTable,
    tdd_alts: &TddAlts,
) -> Result<TimeTable> {
    let mut tt = nonce_timetable(joint_tour_ids, tdd_alts)?;
    let nums = int_column(participants, "participant_num")?;
    let tour_ids = int_column(participants, "tour_id")?;
    let person_ids = int_column(participants, "person_id")?;
    let mut groups: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, &n) in nums.iter().enumerate() {
        groups.entry(n).or_default().push(i);
    }
    for rows in groups.values() {
        let persons: Vec<i64> = rows.iter().map(|&i| person_ids[i]).collect();
        let tours: Vec<i64> = rows.iter().map(|&i| tour_ids[i]).collect();
        // vectorize_tour_scheduling.py:1319-1326
        let windows = persons_timetable
            .slice_windows_by_row_id(&persons)
            .map_err(|e| Error::new(format!("timetable: {e}")))?;
        tt.assign_footprints(&tours, &windows)
            .map_err(|e| Error::new(format!("timetable: {e}")))?;
    }
    Ok(tt)
}

/// `vectorize_joint_tour_scheduling` (`vectorize_tour_scheduling.py:1331-1448`):
/// a joint tour must fit every participant's window. For each tour number,
/// a nonce timetable of the joint tours is built from the participants'
/// windows, the tours are scheduled into it (owned by the household, no
/// logsums), and every participant's row of `persons_timetable` gets the
/// chosen footprint (`:1440-1442`).
#[allow(clippy::too_many_arguments)]
pub fn vectorize_joint_tour_scheduling(
    p: &mut Pipeline,
    joint_tours: &Table,
    joint_tour_participants: &Table,
    persons_merged: &Table,
    alts: &Frame,
    tdd_alts: &TddAlts,
    persons_timetable: &mut TimeTable,
    spec: &CoefficientMatrix,
    model: &TourSchedulingSettings,
    trace_label: &str,
) -> Result<TddChoices> {
    let trace_label = format!("{trace_label}.vectorize_joint_tour_scheduling");
    require_columns(joint_tours, &trace_label)?;
    let first_alt = alts.index.values[0];
    let mut previous: BTreeMap<i64, i64> = int_column(joint_tours, "household_id")?
        .into_iter()
        .map(|id| (id, first_alt))
        .collect();
    let owners = TourOwners {
        window_id_col: None,
        tour_owner_id_col: "household_id",
    };
    let part_tours = int_column(joint_tour_participants, "tour_id")?;
    let part_persons = int_column(joint_tour_participants, "person_id")?;
    let mut out = TddChoices::default();
    for (tour_num, rows) in by_tour_num(joint_tours)? {
        let nth_tours = joint_tours.take(&rows);
        // vectorize_tour_scheduling.py:1410
        if !is_unique(&int_column(&nth_tours, "household_id")?) {
            bail!("{trace_label}: two joint tours of one household share tour number {tour_num}");
        }
        // vectorize_tour_scheduling.py:1412-1414
        let ids: std::collections::HashSet<i64> = nth_tours.index().iter().copied().collect();
        let prow: Vec<usize> = (0..part_tours.len())
            .filter(|&i| ids.contains(&part_tours[i]))
            .collect();
        let nth_participants = joint_tour_participants.take(&prow);
        let tt = build_joint_tour_timetables(
            nth_tours.index(),
            &nth_participants,
            persons_timetable,
            tdd_alts,
        )?;
        let label = format!("{trace_label}.tour_{tour_num}");
        let (choices, _) = with_timetable(p, tt, |p| {
            schedule_tours(
                p,
                &ScheduleCall {
                    persons_merged,
                    alts,
                    spec,
                    logsum_tour_purpose: None,
                    model,
                    owners,
                    trace_label: &label,
                },
                &nth_tours,
                &mut previous,
            )
        })?;
        // vectorize_tour_scheduling.py:1440-1442
        let chosen: BTreeMap<i64, i64> = choices
            .tour_ids
            .iter()
            .copied()
            .zip(choices.tdds.iter().copied())
            .collect();
        let persons: Vec<i64> = prow.iter().map(|&i| part_persons[i]).collect();
        let tdds: Vec<i64> = prow
            .iter()
            .map(|&i| {
                chosen.get(&part_tours[i]).copied().ok_or_else(|| {
                    Error::new(format!("joint tour {} has no choice", part_tours[i]))
                })
            })
            .collect::<Result<_>>()?;
        persons_timetable
            .assign(&persons, &tdds)
            .map_err(|e| Error::new(format!("timetable: {e}")))?;
        out.extend(choices);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_timetable::create_timetable_windows;

    fn alts() -> TddAlts {
        let mut s = Vec::new();
        let mut e = Vec::new();
        for start in 5..=8 {
            for end in start..=8 {
                s.push(start);
                e.push(end);
            }
        }
        TddAlts::new(&s, &e).unwrap()
    }

    #[test]
    fn interaction_dataset_keeps_available_alternatives() {
        let a = alts();
        let mut tt = TimeTable::new(create_timetable_windows(&[1, 2], &a), &a, None).unwrap();
        // person 1 busy 5..=7 (tdd 2 is start 5 end 7)
        tt.assign(&[1], &[2]).unwrap();
        let mut tours = Table::new("tours", "tour_id", vec![10, 20]);
        tours.set("person_id", Column::I64(vec![1, 2])).unwrap();
        let f = tdd_interaction_dataset(
            &tt,
            &tours,
            &crate::scheduling::timetable::tdd_alts_frame(&a),
            "person_id",
        )
        .unwrap();
        assert_eq!(f.names, ["start", "end", "duration", "tdd"]);
        assert_eq!(f.index.name.as_deref(), Some("tour_id"));
        // person 2 can take all 10 alternatives
        assert_eq!(f.index.values.iter().filter(|&&t| t == 20).count(), 10);
        // person 1 keeps the alternatives whose footprint fits: those
        // starting at 7 or later, and 5..5 (START_END over START is not a
        // collision, core/timetable.py:30-40)
        let p1: Vec<i64> = (0..f.len())
            .filter(|&i| f.index.values[i] == 10)
            .map(|i| match f.column("tdd").unwrap() {
                Column::I64(v) => v[i],
                _ => unreachable!(),
            })
            .collect();
        let expect: Vec<i64> = (0..a.len())
            .filter(|&k| tt.tour_available(&[1], &[k as i64]).unwrap()[0])
            .map(|k| k as i64)
            .collect();
        assert_eq!(p1, expect);
        let starts: Vec<(i8, i8)> = p1
            .iter()
            .map(|&k| (a.start[k as usize], a.end[k as usize]))
            .collect();
        assert_eq!(starts, [(5, 5), (7, 7), (7, 8), (8, 8)]);
    }

    /// Subtours reach scheduling with `parent_tour_id` as float64 (the tours
    /// table gains the column when the subtours are appended). Before this
    /// was handled, `tdd_interaction_dataset` and `schedule_tours` refused
    /// the column as "not an integer column".
    #[test]
    fn float_parent_tour_ids_are_timetable_rows() {
        let a = alts();
        let mut tt = TimeTable::new(create_timetable_windows(&[70, 80], &a), &a, None).unwrap();
        tt.assign(&[70], &[2]).unwrap();
        let mut subtours = Table::new("tours", "tour_id", vec![71, 81]);
        subtours
            .set("parent_tour_id", Column::F64(vec![70.0, 80.0]))
            .unwrap();
        let f = tdd_interaction_dataset(
            &tt,
            &subtours,
            &crate::scheduling::timetable::tdd_alts_frame(&a),
            "parent_tour_id",
        )
        .unwrap();
        assert_eq!(f.index.values.iter().filter(|&&t| t == 81).count(), 10);
        assert_eq!(f.index.values.iter().filter(|&&t| t == 71).count(), 4);
        assert_eq!(int_column(&subtours, "parent_tour_id").unwrap(), [70, 80]);
        let mut bad = subtours.clone();
        bad.set("parent_tour_id", Column::F64(vec![70.0, f64::NAN]))
            .unwrap();
        assert!(int_column(&bad, "parent_tour_id").is_err());
        bad.set("parent_tour_id", Column::F64(vec![70.5, 80.0]))
            .unwrap();
        assert!(int_column(&bad, "parent_tour_id").is_err());
    }

    #[test]
    fn previous_tours_come_from_alternatives() {
        let a = crate::scheduling::timetable::tdd_alts_frame(&alts());
        let mut prev = BTreeMap::new();
        prev.insert(1, 0);
        prev.insert(2, 5);
        let cols = previous_tour_columns(&[2, 1], &prev, &a).unwrap();
        assert_eq!(cols[0].0, "start_previous");
        assert_eq!(cols[0].1, Column::I8(vec![6, 5]));
        assert_eq!(cols[1].1, Column::I8(vec![7, 5]));
        assert!(previous_tour_columns(&[3], &prev, &a).is_err());
    }

    #[test]
    fn joint_timetables_union_participant_windows() {
        let a = alts();
        let mut persons = TimeTable::new(create_timetable_windows(&[1, 2], &a), &a, None).unwrap();
        persons.assign(&[1, 2], &[0, 9]).unwrap();
        let mut part = Table::new("p", "participant_id", vec![1, 2]);
        part.set("tour_id", Column::I64(vec![50, 50])).unwrap();
        part.set("person_id", Column::I64(vec![1, 2])).unwrap();
        part.set("participant_num", Column::I64(vec![1, 2]))
            .unwrap();
        let tt = build_joint_tour_timetables(&[50], &part, &persons, &a).unwrap();
        let w1 = persons.slice_windows_by_row_id(&[1]).unwrap();
        let w2 = persons.slice_windows_by_row_id(&[2]).unwrap();
        let union: Vec<i8> = w1.data.iter().zip(&w2.data).map(|(x, y)| x | y).collect();
        assert_eq!(tt.windows(), union.as_slice());
    }
}

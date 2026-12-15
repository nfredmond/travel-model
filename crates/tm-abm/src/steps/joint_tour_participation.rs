//! `joint_tour_participation` (`abm/models/joint_tour_participation.py`).

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use tm_choice::MatrixRef;
use tm_choice::logit::{ProbsOptions, draw_and_make_choices, utils_to_probs};
use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::{Frame, Index};

use crate::config::LogitSettings;
use crate::error::{Error, Result, bail};
use crate::host::mapping_names;
use crate::pipeline::Pipeline;
use crate::scheduling::expressions::overlap_locals;
use crate::steps::expressions::{annotate_preprocessor, annotate_tables, assign_in_place};
use crate::steps::joint_tour_frequency::{
    bool_values, int_values, joint_tour_rows, logit_spec, with_person_timetable,
};
use crate::steps::simulate::{chooser_household_ids, eval_utilities};
use crate::steps::tables::persons_merged;
use crate::tours::canonical_ids::{MAX_PARTICIPANT_PNUM, participant_id};
use crate::tours::table::labels;

/// The participants table and its random channel.
pub const PARTICIPANTS: &str = "joint_tour_participants";

/// The columns of the participants table
/// (`joint_tour_participation.py:325`, `:490`, `:505`).
pub const PARTICIPANT_COLS: [&str; 4] = ["tour_id", "household_id", "person_id", "participant_num"];

/// `JointTourParticipationSettings` beyond the logit settings
/// (`joint_tour_participation.py:341-350`).
#[derive(Clone, Debug)]
pub struct ParticipationSettings {
    pub logit: LogitSettings,
    /// `participation_choice`, default `participate`.
    pub participation_choice: String,
    /// `max_participation_choice_iterations`, default 5000.
    pub max_iterations: i64,
    /// `FORCE_PARTICIPATION`, default false.
    pub force_participation: bool,
}

impl ParticipationSettings {
    pub fn read(p: &Pipeline, file: &str) -> Result<ParticipationSettings> {
        let raw = p.config().model_settings(file)?;
        Ok(ParticipationSettings {
            logit: LogitSettings::from_settings(&raw)?,
            participation_choice: raw
                .opt_str("participation_choice")?
                .unwrap_or_else(|| "participate".to_string()),
            max_iterations: raw
                .opt_i64("max_participation_choice_iterations")?
                .unwrap_or(5000),
            force_participation: raw.opt_bool("FORCE_PARTICIPATION")?.unwrap_or(false),
        })
    }

    fn annotate(&self) -> [(&'static str, Option<&crate::config::Preprocessor>); 4] {
        [
            ("trips", self.logit.annotate_trips.as_ref()),
            ("tours", self.logit.annotate_tours.as_ref()),
            ("persons", self.logit.annotate_persons.as_ref()),
            ("households", self.logit.annotate_households.as_ref()),
        ]
    }
}

/// The order `pd.merge(left, right, on=key)` gives an inner join with
/// `sort=False` in pandas 2.3: left rows in order, each followed by its
/// matching right rows in right order.
fn inner_join_rows(left_keys: &[i64], right_keys: &[i64]) -> Vec<(usize, usize)> {
    let mut by_key: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (j, &k) in right_keys.iter().enumerate() {
        by_key.entry(k).or_default().push(j);
    }
    let mut out = Vec::new();
    for (i, k) in left_keys.iter().enumerate() {
        if let Some(rs) = by_key.get(k) {
            out.extend(rs.iter().map(|&j| (i, j)));
        }
    }
    out
}

/// `joint_tour_participation_candidates(joint_tours, persons_merged)`
/// (`joint_tour_participation.py:29-78`): every member of a household with
/// joint tours, for each of the household's joint tours, less adults on
/// children-only tours and children on adults-only tours, indexed by the
/// stable `participant_id = tour_id * MAX_PARTICIPANT_PNUM + PNUM`.
pub fn participation_candidates(joint_tours: &Table, persons_merged: &Table) -> Result<Table> {
    // joint_tour_participation.py:31
    let n_joint = int_values(persons_merged, "num_hh_joint_tours")?;
    let prow: Vec<usize> = (0..persons_merged.len())
        .filter(|&i| n_joint[i] > 0)
        .collect();
    let persons = persons_merged.take(&prow);

    // joint_tour_participation.py:41-48: reset_index on both sides, the
    // tours' person_id renamed point_person_id, then an inner merge on
    // household_id with suffixes _x and _y for other shared names.
    let tour_index_name = joint_tours.index_name().to_string();
    let person_index_name = persons.index_name().to_string();
    let mut left: Vec<(String, Column)> = vec![(
        tour_index_name.clone(),
        Column::I64(joint_tours.index().to_vec()),
    )];
    for c in joint_tours.column_names() {
        let name = if c == "person_id" {
            "point_person_id".to_string()
        } else {
            c.clone()
        };
        left.push((name, joint_tours.column(c)?.clone()));
    }
    let mut right: Vec<(String, Column)> = vec![(
        "person_id".to_string(),
        Column::I64(persons.index().to_vec()),
    )];
    for c in persons.column_names() {
        if *c == person_index_name {
            bail!("persons_merged has a column named like its index, '{c}'");
        }
        right.push((c.clone(), persons.column(c)?.clone()));
    }
    let key = "household_id";
    let find = |cols: &[(String, Column)]| -> Result<Vec<i64>> {
        let Some((_, c)) = cols.iter().find(|(n, _)| n == key) else {
            bail!("participation candidates: a side of the merge has no '{key}'");
        };
        c.to_i64()
            .ok_or_else(|| Error::new("household_id is not an integer column"))
    };
    let pairs = inner_join_rows(&find(&left)?, &find(&right)?);
    let lrows: Vec<usize> = pairs.iter().map(|&(i, _)| i).collect();
    let rrows: Vec<usize> = pairs.iter().map(|&(_, j)| j).collect();
    let shared =
        |n: &str| n != key && left.iter().any(|(a, _)| a == n) && right.iter().any(|(b, _)| b == n);
    let mut merged: Vec<(String, Column)> = Vec::new();
    for (n, c) in &left {
        let name = if shared(n) {
            format!("{n}_x")
        } else {
            n.clone()
        };
        merged.push((name, c.take(&lrows)));
    }
    for (n, c) in &right {
        if n == key {
            continue;
        }
        let name = if shared(n) {
            format!("{n}_y")
        } else {
            n.clone()
        };
        merged.push((name, c.take(&rrows)));
    }
    let get = |name: &str| -> Result<&Column> {
        merged
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, c)| c)
            .ok_or_else(|| Error::new(format!("participation candidates have no '{name}'")))
    };

    // joint_tour_participation.py:51
    let mut unique_tours: Vec<i64> = get(&tour_index_name)?.to_i64().expect("ints");
    unique_tours.sort_unstable();
    unique_tours.dedup();
    if unique_tours.len() != joint_tours.len() {
        bail!(
            "participation candidates cover {} of {} joint tours",
            unique_tours.len(),
            joint_tours.len()
        );
    }

    // joint_tour_participation.py:54-58
    let composition = labels(get("composition")?, "composition")?;
    let adult = match get("adult")? {
        Column::Bool(v) => v.clone(),
        other => bail!("persons.adult is {}, not bool", other.dtype()),
    };
    let keep: Vec<usize> = (0..composition.len())
        .filter(|&i| {
            let c = composition[i].as_deref();
            !((c == Some("adults") && !adult[i]) || (c == Some("children") && adult[i]))
        })
        .collect();

    // joint_tour_participation.py:64-73
    let Ok(pnum_col) = get("PNUM") else {
        bail!("persons have no PNUM column; numbering candidates by household is not reproduced");
    };
    let pnum = pnum_col
        .to_i64()
        .ok_or_else(|| Error::new("PNUM is not an integer column"))?;
    let tours = get(&tour_index_name)?.to_i64().expect("ints");
    let mut ids = Vec::with_capacity(keep.len());
    for &i in &keep {
        // joint_tour_participation.py:67-69
        if pnum[i] >= MAX_PARTICIPANT_PNUM {
            bail!(
                "max persons.PNUM ({}) > MAX_PARTICIPANT_PNUM ({MAX_PARTICIPANT_PNUM})",
                pnum[i]
            );
        }
        ids.push(participant_id(tours[i], pnum[i]));
    }
    // joint_tour_participation.py:74-76: verify_integrity
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    if let Some(w) = sorted.windows(2).find(|w| w[0] == w[1]) {
        bail!("participant_id {} repeats", w[0]);
    }
    let mut out = Table::new("candidates", "participant_id", ids);
    for (n, c) in merged {
        out.set(&n, c.take(&keep))?;
    }
    Ok(out)
}

/// Per-candidate facts `get_tour_satisfaction` reads.
struct SatisfactionInputs {
    tour_id: Vec<i64>,
    composition: Vec<Option<String>>,
    adult: Vec<bool>,
}

/// `get_tour_satisfaction(candidates, participate)`
/// (`joint_tour_participation.py:81-125`) over the candidate rows `rows`:
/// for each tour among them, whether the participating candidates make a
/// valid party. Adults-only and children-only tours need more than one
/// participant; mixed tours need an adult and a child (`:113-115`). A tour
/// with no participant is not satisfied.
fn tour_satisfaction(
    inputs: &SatisfactionInputs,
    rows: &[usize],
    participate: &[bool],
) -> HashMap<i64, bool> {
    let mut counts: HashMap<i64, (i64, i64)> = HashMap::new();
    let mut out: HashMap<i64, bool> = HashMap::new();
    for (k, &r) in rows.iter().enumerate() {
        out.entry(inputs.tour_id[r]).or_insert(false);
        if participate[k] {
            let e = counts.entry(inputs.tour_id[r]).or_insert((0, 0));
            e.0 += 1;
            e.1 += i64::from(inputs.adult[r]);
        }
    }
    for &r in rows {
        let t = inputs.tour_id[r];
        let Some(&(participants, adults)) = counts.get(&t) else {
            continue;
        };
        // groupby(["tour_id", "composition"], observed=True) drops a
        // missing composition.
        let Some(comp) = inputs.composition[r].as_deref() else {
            continue;
        };
        let satisfied = (comp != "mixed" && participants > 1)
            || (comp == "mixed" && adults > 0 && participants > adults);
        out.insert(t, satisfied);
    }
    out
}

fn record_failed(
    p: &mut Pipeline,
    label: &str,
    failed: &[tm_choice::FailedRows],
    households: &[i64],
) {
    for f in failed {
        let ids: Vec<i64> = f.rows.iter().map(|&r| households[r]).collect();
        p.record_skipped_households(label, &ids);
    }
}

/// `participants_chooser` (`joint_tour_participation.py:128-314`):
/// `make_choices` on the candidates whose tours are not yet satisfied, one
/// uniform per candidate per pass from the `joint_tour_participants`
/// channel (`:263-268`), until every tour's party is valid. With explicit
/// error terms (`eet`), `probs` holds validated utilities and each pass
/// draws Gumbel terms instead (`make_choices_utility_based`, `:254-261`).
/// Candidates of a tour satisfied in a pass keep that pass's choices and
/// leave the loop (`:282-292`). Returns one choice per candidate.
#[allow(clippy::too_many_arguments)]
fn participants_chooser(
    p: &mut Pipeline,
    mut probs: Vec<f64>,
    eet: bool,
    n_alts: usize,
    ids: &[i64],
    inputs: &SatisfactionInputs,
    households: &[i64],
    participate_choice: usize,
    settings: &ParticipationSettings,
    trace_label: &str,
) -> Result<Vec<i32>> {
    let label = format!("{trace_label}.participants_chooser");
    let skip = p.skip_failed_choices()?;
    let channel = p.channel_for_index("participant_id")?.to_string();
    let n = ids.len();
    let mut choices: Vec<Option<i32>> = vec![None; n];
    let mut remaining: Vec<usize> = (0..n).collect();
    let mut num_tours_remaining = {
        let mut t = inputs.tour_id.clone();
        t.sort_unstable();
        t.dedup();
        t.len() as i64
    };
    let max_iterations = settings.max_iterations;
    let mut iter: i64 = 0;
    while !remaining.is_empty() {
        iter += 1;
        // joint_tour_participation.py:202-252
        if iter > max_iterations {
            if !settings.force_participation {
                bail!(
                    "{label}: {num_tours_remaining} tours could not be satisfied after {iter} iterations"
                );
            }
            // joint_tour_participation.py:236-243: anyone with a positive
            // probability joins; the first other column takes the rest.
            let other = (0..n_alts)
                .find(|&j| j != participate_choice)
                .ok_or_else(|| Error::new("participation spec has one alternative"))?;
            for &r in &remaining {
                let row = &mut probs[r * n_alts..(r + 1) * n_alts];
                if eet {
                    // joint_tour_participation.py:220-235: the choice
                    // column becomes UTIL_LARGE_ENOUGH where it was above
                    // UTIL_MIN, else UTIL_UNAVAILABLE; the other column
                    // the reverse, tested on the updated choice column.
                    use crate::eet::{UTIL_LARGE_ENOUGH, util_min, util_unavailable};
                    row[participate_choice] = if row[participate_choice] > util_min() {
                        UTIL_LARGE_ENOUGH
                    } else {
                        util_unavailable()
                    };
                    row[other] = if row[participate_choice] <= util_min() {
                        UTIL_LARGE_ENOUGH
                    } else {
                        util_unavailable()
                    };
                    continue;
                }
                let v = if row[participate_choice] > 0.0 {
                    1.0
                } else {
                    0.0
                };
                row[participate_choice] = v;
                row[other] = 1.0 - v;
            }
            // joint_tour_participation.py:245-248
            if iter > max_iterations + 1 {
                bail!(
                    "{label}: {num_tours_remaining} tours could not be satisfied even with forcing participation"
                );
            }
        }

        // joint_tour_participation.py:263-269
        let sub: Vec<f64> = remaining
            .iter()
            .flat_map(|&r| probs[r * n_alts..(r + 1) * n_alts].iter().copied())
            .collect();
        let sub_ids: Vec<i64> = remaining.iter().map(|&r| ids[r]).collect();
        let sub_households: Vec<i64> = remaining.iter().map(|&r| households[r]).collect();
        let made = if eet {
            // joint_tour_participation.py:254-261
            let made = crate::eet::make_choices_utility_based_mnl(
                p,
                &channel,
                &sub_ids,
                &sub,
                n_alts,
                None,
                false,
                Vec::new(),
                &label,
            )?;
            for f in &made.failed {
                let h: Vec<i64> = f.rows.iter().map(|&r| sub_households[r]).collect();
                p.record_skipped_households(&format!("{label}.{}", f.label), &h);
            }
            tm_choice::logit::Choices {
                choices: made.positions.iter().map(|&c| c as i32).collect(),
                failed: Vec::new(),
            }
        } else {
            let pm = MatrixRef::new(&sub, remaining.len(), n_alts)
                .map_err(|e| Error::new(e.to_string()))?;
            let (made, _rands) =
                draw_and_make_choices(p.rng_mut(), &channel, &sub_ids, pm, false, skip)
                    .map_err(|e| Error::new(e.to_string()).context(&label))?;
            record_failed(
                p,
                &format!("{label}.make_choices.bad_probs"),
                &made.failed,
                &sub_households,
            );
            made
        };
        let participate: Vec<bool> = made
            .choices
            .iter()
            .map(|&c| c >= 0 && c as usize == participate_choice)
            .collect();

        // joint_tour_participation.py:272-292
        let satisfaction = tour_satisfaction(inputs, &remaining, &participate);
        let satisfied_count = satisfaction.values().filter(|&&s| s).count() as i64;
        if satisfied_count > 0 {
            num_tours_remaining -= satisfied_count;
            let mut still = Vec::with_capacity(remaining.len());
            for (k, &r) in remaining.iter().enumerate() {
                if satisfaction[&inputs.tour_id[r]] {
                    choices[r] = Some(made.choices[k]);
                } else {
                    still.push(r);
                }
            }
            remaining = still;
        }
    }
    // joint_tour_participation.py:299-306
    choices
        .into_iter()
        .map(|c| c.ok_or_else(|| Error::new(format!("{label}: a candidate has no choice"))))
        .collect()
}

/// `add_null_results` (`joint_tour_participation.py:317-338`): an empty
/// participants table (its columns typed object, as pandas types an empty
/// `DataFrame(columns=...)`), then the annotations with no locals.
fn add_null_results(p: &mut Pipeline, settings: &ParticipationSettings) -> Result<()> {
    let mut participants = Table::new(PARTICIPANTS, "participant_id", Vec::new());
    for c in PARTICIPANT_COLS {
        participants.set(c, Column::Str(Vec::new()))?;
    }
    p.add_table(participants)?;
    annotate_tables(p, &settings.annotate(), &[])
}

/// `joint_tour_participation` (`joint_tour_participation.py:353-548`),
/// without estimation.
///
/// Every eligible household member is a candidate for each of the
/// household's joint tours ([`participation_candidates`]), with its own
/// random stream in the `joint_tour_participants` channel (`:381-383`).
/// The preprocessor adds person time window overlaps (`:402-415`), each
/// candidate's participation probabilities come from an MNL model, and
/// [`participants_chooser`] draws until every tour's party is valid
/// (`:440-453`). Participants are numbered within their tour by person ID
/// (`:503-510`), the channel is dropped (`:515`), and each joint tour takes
/// participant 1 as its person and its party size as
/// `number_of_participants` (`:518-531`).
pub fn joint_tour_participation(p: &mut Pipeline) -> Result<()> {
    let trace_label = "joint_tour_participation";
    let file = "joint_tour_participation.yaml";
    let settings = ParticipationSettings::read(p, file)?;

    let mut tours = p.dataframe("tours")?;
    let joint_rows = joint_tour_rows(&tours)?;
    // joint_tour_participation.py:376-378
    if joint_rows.is_empty() {
        return add_null_results(p, &settings);
    }
    let joint_tours = tours.take(&joint_rows);
    let persons_merged = persons_merged(p)?;

    // joint_tour_participation.py:381-383
    let mut candidates = participation_candidates(&joint_tours, &persons_merged)?;
    p.add_channel(PARTICIPANTS, &candidates)?;

    // joint_tour_participation.py:393-400
    let spec = logit_spec(p, &settings.logit, file)?;
    let constants: Vec<(String, Value)> = mapping_names(&settings.logit.constants)
        .into_iter()
        .collect();

    // joint_tour_participation.py:403-415
    let mut locals_dict: Vec<(String, Value)> = vec![(
        "persons".to_string(),
        Value::Frame(Rc::new(Frame::from_table(&persons_merged))),
    )];
    locals_dict.extend(overlap_locals(&["person_time_window_overlap"]));
    locals_dict.extend(constants.iter().cloned());
    with_person_timetable(p, |p| {
        annotate_preprocessor(
            p,
            &mut candidates,
            settings.logit.preprocessor.as_ref(),
            &locals_dict,
        )
    })?;

    // joint_tour_participation.py:424-429: households numbered in order of
    // first appearance.
    if candidates.has("chunk_id") {
        bail!("candidates already have a chunk_id column");
    }
    let households = int_values(&candidates, "household_id")?;
    let mut chunk_of: HashMap<i64, i64> = HashMap::new();
    let chunk_id: Vec<i64> = households
        .iter()
        .map(|h| {
            let next = chunk_of.len() as i64;
            *chunk_of.entry(*h).or_insert(next)
        })
        .collect();
    candidates.set("chunk_id", Column::I64(chunk_id))?;

    // joint_tour_participation.py:442-453: simple_simulate with one chunk
    // (chunking is off), eval_mnl's utilities and probabilities, then the
    // custom chooser.
    let n = candidates.len();
    let k = spec.columns.len();
    let Some(participate_choice) = spec
        .columns
        .iter()
        .position(|c| *c == settings.participation_choice)
    else {
        bail!(
            "couldn't find participation choice column '{}' in spec",
            settings.participation_choice
        );
    };
    let frame = Rc::new(Frame::from_table(&candidates));
    let utilities = eval_utilities(p, &spec, frame.clone(), &constants)?;
    let skip = p.skip_failed_choices()?;
    let chooser_households = chooser_household_ids(&frame)?;
    // core/simulate.py:1395-1404: with explicit error terms the custom
    // chooser gets utilities through validate_utils, not probabilities.
    let eet = crate::eet::enabled(p)?;
    let values = if eet {
        let mut u = utilities;
        let zero = crate::eet::validate_utils(&mut u, k, false);
        if !zero.rows.is_empty() {
            if !skip {
                bail!(
                    "{trace_label}.eval_mnl.{}: all probabilities are zero for {} of {n} rows",
                    zero.label,
                    zero.rows.len()
                );
            }
            let ids: Vec<i64> = zero.rows.iter().map(|&r| chooser_households[r]).collect();
            p.record_skipped_households(&format!("{trace_label}.eval_mnl.{}", zero.label), &ids);
        }
        u
    } else {
        let um = MatrixRef::new(&utilities, n, k).map_err(|e| Error::new(e.to_string()))?;
        let probs = utils_to_probs(um, ProbsOptions::default(), skip)
            .map_err(|e| Error::new(e.to_string()).context(trace_label))?;
        record_failed(
            p,
            &format!("{trace_label}.eval_mnl.utils_to_probs"),
            &probs.failed,
            &chooser_households,
        );
        probs.probs
    };
    let inputs = SatisfactionInputs {
        tour_id: int_values(&candidates, "tour_id")?,
        composition: labels(candidates.column("composition")?, "composition")?,
        adult: bool_values(&candidates, "adult")?,
    };
    let choices = participants_chooser(
        p,
        values,
        eet,
        k,
        candidates.index(),
        &inputs,
        &chooser_households,
        participate_choice,
        &settings,
        &format!("{trace_label}.eval_mnl"),
    )?;

    // joint_tour_participation.py:462
    let participate: Vec<bool> = choices
        .iter()
        .map(|&c| c >= 0 && c as usize == participate_choice)
        .collect();

    // joint_tour_participation.py:484-486
    let all_rows: Vec<usize> = (0..n).collect();
    let satisfaction = tour_satisfaction(&inputs, &all_rows, &participate);
    if satisfaction.values().any(|&s| !s) {
        bail!("{trace_label}: some joint tours are not satisfied after choosing participants");
    }

    // joint_tour_participation.py:490-491
    let prow: Vec<usize> = (0..n).filter(|&i| participate[i]).collect();
    let mut participants = Table::new(
        PARTICIPANTS,
        "participant_id",
        prow.iter().map(|&i| candidates.index()[i]).collect(),
    );
    for c in ["tour_id", "household_id", "person_id"] {
        participants.set(c, candidates.column(c)?.take(&prow))?;
    }

    // joint_tour_participation.py:505-510: numbered within tour in order of
    // person ID (a stable lexsort), then aligned back by index.
    let ptour = int_values(&participants, "tour_id")?;
    let pperson = int_values(&participants, "person_id")?;
    let mut order: Vec<usize> = (0..participants.len()).collect();
    order.sort_by_key(|&i| (ptour[i], pperson[i]));
    let mut participant_num = vec![0i64; participants.len()];
    let mut seen: HashMap<i64, i64> = HashMap::new();
    for &i in &order {
        let c = seen.entry(ptour[i]).or_insert(0);
        *c += 1;
        participant_num[i] = *c;
    }
    participants.set("participant_num", Column::I64(participant_num.clone()))?;
    p.add_table(participants)?;

    // joint_tour_participation.py:515
    p.drop_channel(PARTICIPANTS);

    // joint_tour_participation.py:518-522
    let mut point_person: HashMap<i64, i64> = HashMap::new();
    let mut party_size: HashMap<i64, i64> = HashMap::new();
    for i in 0..ptour.len() {
        if participant_num[i] == 1 {
            point_person.insert(ptour[i], pperson[i]);
        }
        *party_size.entry(ptour[i]).or_insert(0) += 1;
    }
    let mut update = Frame::new(Index::new(Some("tour_id"), joint_tours.index().to_vec()));
    let mut person_id = Vec::with_capacity(joint_tours.len());
    let mut size = Vec::with_capacity(joint_tours.len());
    for id in joint_tours.index() {
        let (Some(&pp), Some(&s)) = (point_person.get(id), party_size.get(id)) else {
            bail!("joint tour {id} has no participants (pandas would align NaN)");
        };
        person_id.push(pp);
        size.push(s);
    }
    update.set("person_id", Column::I64(person_id));
    update.set("number_of_participants", Column::I64(size));

    // joint_tour_participation.py:524-531
    assign_in_place(&mut tours, &update)?;
    p.add_table(tours)?;

    // joint_tour_participation.py:542-548
    with_person_timetable(p, |p| {
        annotate_tables(p, &settings.annotate(), &locals_dict)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inner_join_keeps_left_order() {
        // pandas 2.3.2: pd.merge(l, r, on="k") with l.k = [2, 1, 2, 3] and
        // r.k = [1, 2, 2, 9] gives (l, r) rows (0,1) (0,2) (1,0) (2,1) (2,2).
        let rows = inner_join_rows(&[2, 1, 2, 3], &[1, 2, 2, 9]);
        assert_eq!(rows, [(0, 1), (0, 2), (1, 0), (2, 1), (2, 2)]);
    }

    #[test]
    fn satisfaction_rules() {
        let inputs = SatisfactionInputs {
            tour_id: vec![1, 1, 2, 2, 3, 3, 4],
            composition: [
                "adults", "adults", "mixed", "mixed", "mixed", "mixed", "children",
            ]
            .iter()
            .map(|s| Some(s.to_string()))
            .collect(),
            adult: vec![true, true, true, false, true, true, false],
        };
        let rows: Vec<usize> = (0..7).collect();
        // tour 1: two adults; tour 2: adult and child; tour 3: two adults on
        // a mixed tour; tour 4: one child.
        let s = tour_satisfaction(&inputs, &rows, &[true, true, true, true, true, true, true]);
        assert_eq!((s[&1], s[&2], s[&3], s[&4]), (true, true, false, false));
        let s = tour_satisfaction(
            &inputs,
            &rows,
            &[true, false, false, false, false, false, false],
        );
        assert_eq!((s[&1], s[&2], s[&3], s[&4]), (false, false, false, false));
    }
}

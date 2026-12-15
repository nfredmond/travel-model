//! `atwork_subtour_scheduling` (`abm/models/atwork_subtour_scheduling.py`).

use tm_core::table::{Column, Table};
use tm_expr::Value;
use tm_expr::value::Frame;

use crate::config::Preprocessor;
use crate::error::{Result, bail};
use crate::host::{mapping_names, skim_wrapper};
use crate::pipeline::Pipeline;
use crate::scheduling::settings::TourSchedulingSettings;
use crate::scheduling::timetable::{tdd_alts, tdd_alts_frame};
use crate::scheduling::tour_scheduling::load_tour_segments;
use crate::scheduling::vectorize::{TDD_CHOICE_COLUMN, TourSegments, vectorize_subtour_scheduling};
use crate::steps::expressions::{annotate_preprocessor, annotate_tables, assign_in_place};
use crate::steps::tables::persons_merged;
use crate::tours::table::labels;

/// Whole-number values of a numeric column as integers
/// (`astype(np.int64)`); a missing or fractional value is an error.
fn whole_numbers(c: &Column, what: &str) -> Result<Vec<i64>> {
    if let Some(v) = c.to_i64() {
        return Ok(v);
    }
    let Some(v) = c.to_f64() else {
        bail!("{what} is not numeric");
    };
    v.into_iter()
        .map(|x| {
            if x.is_finite() && x.fract() == 0.0 {
                Ok(x as i64)
            } else {
                bail!("{what} has the value {x}, not a whole number")
            }
        })
        .collect()
}

/// `atwork_subtour_scheduling` (`atwork_subtour_scheduling.py:27-151`),
/// without estimation.
///
/// At-work subtours (`tour_category == "atwork"`, `:43`) are annotated by
/// the preprocessor with the constants and an `od_skims` wrapper on
/// `origin` and `destination` (`:66-74`; the annotations stay on the
/// subtour frame and never reach the tours table). Each parent work tour,
/// in order of first appearance among the subtours, with its chosen `tdd`
/// (`:77-79`), owns a row of a nonce timetable masked to its footprint, and
/// the subtours are scheduled into it one tour number at a time with the
/// unsegmented spec and no logsums ([`vectorize_subtour_scheduling`],
/// `:87-99`). The chosen `tdd` and the alternative's `start`, `end`, and
/// `duration` (`pd.merge(..., tdd_alts, how="left")`, `:109-111`) are
/// written into the tours table with `assign_in_place` (`:113-116`), and the
/// settings' `annotate_*` specs run with the constants and skims
/// (`:145-151`). No subtours means no change (`:45-48`).
pub fn atwork_subtour_scheduling(p: &mut Pipeline) -> Result<()> {
    let trace_label = "atwork_subtour_scheduling";
    let file = "tour_scheduling_atwork.yaml";
    let mut tours = p.dataframe("tours")?;

    // atwork_subtour_scheduling.py:43-48
    let category = labels(tours.column("tour_category")?, "tour_category")?;
    let rows: Vec<usize> = (0..tours.len())
        .filter(|&i| category[i].as_deref() == Some("atwork"))
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let mut subtours = tours.take(&rows);

    let model = TourSchedulingSettings::read(p, file)?;
    // atwork_subtour_scheduling.py:58-62: one spec for every subtour.
    let TourSegments::Unsegmented(spec) = load_tour_segments(p, &model)? else {
        bail!("{file}: at-work subtour scheduling takes one unsegmented spec");
    };
    if model.logsum_settings.is_some() {
        bail!(
            "{file}: logsums are not supported for at-work subtour scheduling (upstream ignores them)"
        );
    }

    // atwork_subtour_scheduling.py:67-74
    let constants: Vec<(String, Value)> = mapping_names(&model.constants).into_iter().collect();
    let skims: Vec<(String, Value)> = vec![(
        "od_skims".to_string(),
        skim_wrapper("origin", "destination", None, None),
    )];
    let mut locals = constants.clone();
    locals.extend(skims.iter().cloned());
    annotate_preprocessor(p, &mut subtours, model.preprocessor.as_ref(), &locals)?;

    // atwork_subtour_scheduling.py:77-79: unique() keeps first appearance;
    // the merge with tours[["tdd"]] is inner on the tour index.
    let parents_all = whole_numbers(
        subtours.column("parent_tour_id")?,
        "subtours.parent_tour_id",
    )?;
    let mut parent_ids: Vec<i64> = Vec::new();
    {
        let mut seen = std::collections::HashSet::new();
        for &id in &parents_all {
            if seen.insert(id) {
                parent_ids.push(id);
            }
        }
    }
    let by_id = tours.positions_by_id()?;
    let tdd_all = tours
        .column(TDD_CHOICE_COLUMN)?
        .to_f64()
        .ok_or_else(|| crate::Error::new("tours.tdd is not numeric"))?;
    let mut kept_ids = Vec::with_capacity(parent_ids.len());
    let mut parent_tdds = Vec::with_capacity(parent_ids.len());
    for id in parent_ids {
        if let Some(&r) = by_id.get(&id) {
            let t = tdd_all[r];
            if !(t.is_finite() && t.fract() == 0.0) {
                bail!("{trace_label}: parent tour {id} has no chosen tdd ({t})");
            }
            kept_ids.push(id);
            parent_tdds.push(t as i64);
        }
    }

    // atwork_subtour_scheduling.py:87-99
    let alts = tdd_alts(p)?;
    let alts_frame = tdd_alts_frame(&alts);
    let pm = persons_merged(p)?;
    let choices = vectorize_subtour_scheduling(
        p,
        &kept_ids,
        &parent_tdds,
        &subtours,
        &pm,
        &alts_frame,
        &alts,
        &spec,
        &model,
        trace_label,
    )?;

    // atwork_subtour_scheduling.py:109-111
    let n_alts = alts.len() as i64;
    let mut alt_rows = Vec::with_capacity(choices.len());
    for &t in &choices.tdds {
        if !(0..n_alts).contains(&t) {
            bail!("{trace_label}: chosen tdd {t} is not an alternative");
        }
        alt_rows.push(t as usize);
    }
    let mut tdd_choices = Table::new("tdd_choices", tours.index_name(), choices.tour_ids.clone());
    tdd_choices.set(TDD_CHOICE_COLUMN, Column::I64(choices.tdds.clone()))?;
    tdd_choices.set(
        "start",
        Column::I8(alt_rows.iter().map(|&r| alts.start[r]).collect()),
    )?;
    tdd_choices.set(
        "end",
        Column::I8(alt_rows.iter().map(|&r| alts.end[r]).collect()),
    )?;
    tdd_choices.set(
        "duration",
        Column::I8(alt_rows.iter().map(|&r| alts.duration[r]).collect()),
    )?;

    // atwork_subtour_scheduling.py:113-116
    assign_in_place(&mut tours, &Frame::from_table(&tdd_choices))?;
    p.add_table(tours)?;

    // atwork_subtour_scheduling.py:145-151
    let annotate = model.annotate()?;
    let refs: Vec<(&str, Option<&Preprocessor>)> =
        annotate.iter().map(|(t, pre)| (*t, pre.as_ref())).collect();
    annotate_tables(p, &refs, &locals)
}

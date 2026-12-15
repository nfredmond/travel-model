//! The complete online input list has three independent groups of files.
//! Each group makes one request at a time. The school files come from NCES.
//! The road and transit feeds share one immutable Census county snapshot.
//! All other steps stay together because they can share indexes, crosswalks
//! or partial downloads. New sources stay in the serial group by default.

use std::sync::mpsc;
use std::thread;

use super::*;

type Completion = (StepReport, Ledger);
type Update = (usize, Option<Completion>);

pub(super) fn one(
    s: &mut DataSession,
    step: &GatherStep,
    region: &Region,
    started: impl FnOnce(),
) -> Completion {
    let mut report = StepReport {
        id: step.id.clone(),
        title: step.title.clone(),
        state: StepState::Cancelled,
        missing: Vec::new(),
        error: None,
        note: None,
        not_sized: None,
    };
    let cancel = s.cancel_flag();
    if cancel.is_cancelled() {
        return (report, Ledger::default());
    }
    started();
    let _ = s.take_ledger();
    match (step.run)(s, region) {
        Ok(()) if !cancel.is_cancelled() => report.state = StepState::Ready,
        Ok(()) | Err(DataError::Cancelled) => {}
        Err(DataError::MissingFromCache { items }) => {
            report.state = StepState::ToDownload;
            report.missing = items.into_iter().map(|it| planned(&step.id, it)).collect();
        }
        Err(e) => {
            report.state = StepState::Failed;
            report.error = Some(e.to_string());
        }
    }
    if report.state != StepState::Ready {
        s.fetcher.end_source(&step.title);
    }
    (report, s.take_ledger())
}

/// Fetch all model sources. Callbacks use the indices in
/// [`model_input_steps_with`], even when steps finish out of order. The
/// report and source ledger always retain the original order.
pub fn fetch_model(
    session: &mut DataSession,
    options: &GatherOptions,
    region: &Region,
    on_step: &mut dyn FnMut(usize, Option<&StepReport>),
) -> GatherReport {
    if session.mode() == NetworkMode::Offline {
        return fetch(session, &model_input_steps_with(options), region, on_step);
    }
    let counties = Arc::new(OnceLock::new());
    let steps = inputs(options, Some(counties.clone()), None);
    fetch_configured(session, &steps, region, &counties, on_step)
}

fn fetch_configured(
    session: &mut DataSession,
    steps: &[GatherStep],
    region: &Region,
    counties: &OnceLock<Boundaries>,
    on_step: &mut dyn FnMut(usize, Option<&StepReport>),
) -> GatherReport {
    debug_assert_eq!(steps[0].id, "tiger-county");
    // Obtain the only dependency first. With no snapshot the road and feed
    // readers may retry the county file, so leave both on the main session.
    let first = one(session, &steps[0], region, || on_step(0, None));
    on_step(0, Some(&first.0));
    let mut results = vec![(0, first)];
    let mut groups = [vec![], vec![], vec![]];
    for (i, step) in steps.iter().enumerate().skip(1) {
        let slot = match step.id.as_str() {
            "schools-public" | "schools-private" | "colleges" => 1,
            "osm" | "gtfs" if counties.get().is_some() => 2,
            _ => 0,
        };
        groups[slot].push((i, step));
    }
    results.extend(run_groups(session, groups, region, on_step));
    results.sort_unstable_by_key(|(i, _)| *i);
    let mut ledger = Ledger::default();
    let reports = results
        .into_iter()
        .map(|(_, (report, used))| {
            ledger.merge(used);
            report
        })
        .collect();
    fetched(region, NetworkMode::Online, reports, ledger)
}

fn run_groups(
    session: &mut DataSession,
    groups: [Vec<(usize, &GatherStep)>; 3],
    region: &Region,
    on_step: &mut dyn FnMut(usize, Option<&StepReport>),
) -> Vec<(usize, Completion)> {
    let mut schools = session.public_source(1);
    let mut networks = session.public_source(2);
    let mut results = Vec::new();
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<Update>();
        for (steps, worker) in groups
            .into_iter()
            .zip([&mut *session, &mut schools, &mut networks])
        {
            if steps.is_empty() {
                continue;
            }
            let tx = tx.clone();
            scope.spawn(move || {
                for (i, step) in steps {
                    let result = one(worker, step, region, || {
                        let _ = tx.send((i, None));
                    });
                    if tx.send((i, Some(result))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, item) in rx {
            on_step(i, item.as_ref().map(|(report, _)| report));
            if let Some(result) = item {
                results.push((i, result));
            }
        }
    });
    session.fetcher.add_stats(schools.stats());
    session.fetcher.add_stats(networks.stats());
    results
}

#[cfg(test)]
mod tests;

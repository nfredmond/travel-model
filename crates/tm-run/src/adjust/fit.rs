//! Numerical fit of the adjustment targets. These are stopping tolerances,
//! not statistical tests or evidence of independent validation.

use super::{
    DISTANCE_TOLERANCE_PERCENT, Distance, MODE_GROUPS, MODE_REFERENCE, Measures, PassRecord,
    SHARE_TOLERANCE_POINTS, Share,
};
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Within,
    Outside,
    Unavailable,
}

#[derive(Debug, Serialize)]
pub struct Row {
    pub group: &'static str,
    pub key: &'static str,
    pub target: Option<f64>,
    pub model: Option<f64>,
    /// Signed percentage points for shares, relative percent for miles.
    pub difference: Option<f64>,
    pub state: State,
    pub reason: Option<String>,
    /// An observed positive value with no modeled observations deserves
    /// investigation even when a small share falls inside the tolerance.
    pub zero_model: bool,
}

#[derive(Debug, Serialize)]
pub struct StageFit {
    pub rows: Vec<Row>,
    pub within: usize,
    pub outside: usize,
    pub unavailable: usize,
    pub all_within: bool,
}

impl StageFit {
    pub fn describe(&self) -> String {
        format!(
            "{} within tolerance, {} outside, {} unavailable",
            self.within, self.outside, self.unavailable
        )
    }
}

pub(super) fn distance_error(d: Distance) -> Option<f64> {
    if d.target <= 0.0 || d.model < 0.0 || !d.target.is_finite() {
        return None;
    }
    let error = 100.0 * (d.model / d.target - 1.0);
    error.is_finite().then_some(error)
}

fn shares(values: &[Share], key: &str) -> Option<(f64, f64)> {
    let mut found = values.iter().filter(|s| s.key == key);
    let s = found.next()?;
    found.next().is_none().then_some((s.target, s.model))
}

pub fn assess(m: &Measures) -> StageFit {
    let mut rows = Vec::with_capacity(11);
    let mut add = |group: &'static str, key: &'static str, pair: Option<(f64, f64)>| {
        let distance = group == "commute_distance";
        let limit = if distance {
            DISTANCE_TOLERANCE_PERCENT
        } else {
            SHARE_TOLERANCE_POINTS
        };
        let target = pair.map(|p| p.0);
        let model = pair.map(|p| p.1);
        let difference = pair.and_then(|(target, model)| {
            if distance {
                distance_error(Distance { target, model })
            } else if (0.0..=100.0).contains(&target) && (0.0..=100.0).contains(&model) {
                Some(model - target)
            } else {
                None
            }
        });
        let state = match difference {
            Some(x) if x.abs() <= limit => State::Within,
            Some(_) => State::Outside,
            None => State::Unavailable,
        };
        let reason = if state == State::Unavailable {
            let fallback = match pair {
                None => "This study has no unique model and target pair for this measure.",
                Some(_) if distance => {
                    "Relative error needs a positive observed distance and nonnegative model miles."
                }
                Some(_) => "A share is outside zero to 100 percent.",
            };
            Some(
                m.unavailable
                    .get(group)
                    .cloned()
                    .unwrap_or_else(|| fallback.into()),
            )
        } else {
            None
        };
        rows.push(Row {
            group,
            key,
            target,
            model,
            difference,
            state,
            reason,
            zero_model: pair.is_some_and(|(t, v)| t > 0.0 && v == 0.0),
        });
    };
    for key in tm_check::vehicles::CATEGORIES {
        add("vehicles_available", key, shares(&m.auto, key));
    }
    for key in std::iter::once(MODE_REFERENCE).chain(MODE_GROUPS.iter().map(|g| g.key)) {
        add("commute_mode", key, shares(&m.mode, key));
    }
    add(
        "commute_distance",
        "mean_straight",
        m.distance.map(|d| (d.target, d.model)),
    );
    summarize(rows)
}

fn summarize(rows: Vec<Row>) -> StageFit {
    let within = rows.iter().filter(|r| r.state == State::Within).count();
    let outside = rows.iter().filter(|r| r.state == State::Outside).count();
    StageFit {
        unavailable: rows.len() - within - outside,
        all_within: within == 11,
        within,
        outside,
        rows,
    }
}

/// A later comparison with a different public estimate cannot establish
/// whether adjustment reproduced the target used by the first pass.
fn same_targets(mut stage: StageFit, baseline: &StageFit) -> StageFit {
    for (row, first) in stage.rows.iter_mut().zip(&baseline.rows) {
        if row.state != State::Unavailable
            && (first.state == State::Unavailable || row.target != first.target)
        {
            row.state = State::Unavailable;
            row.reason =
                Some("The original adjustment target was missing or changed between steps.".into());
            row.difference = None;
        }
    }
    summarize(stage.rows)
}

#[derive(Debug, Serialize)]
pub struct Fit {
    pub before: StageFit,
    pub fixed_skim: StageFit,
    pub final_loop: StageFit,
}

pub fn profile(passes: &[PassRecord], after: Option<&Measures>) -> Fit {
    let missing = Measures::default();
    let before = assess(passes.first().map_or(&missing, |p| &p.measures));
    let fixed_skim = same_targets(
        assess(passes.last().map_or(&missing, |p| &p.measures)),
        &before,
    );
    let final_loop = same_targets(assess(after.unwrap_or(&missing)), &before);
    Fit {
        before,
        fixed_skim,
        final_loop,
    }
}

/// Compute the same view for older folders without modifying their bytes.
/// Avoid reinterpreting results from a different adjustment specification.
pub fn from_saved_summary(adjustment: &Value) -> Option<Fit> {
    let settings = &adjustment["settings"];
    if settings["share_tolerance_points"].as_f64() != Some(SHARE_TOLERANCE_POINTS)
        || settings["distance_tolerance_percent"].as_f64() != Some(DISTANCE_TOLERANCE_PERCENT)
    {
        return None;
    }
    let passes: Vec<PassRecord> = serde_json::from_value(adjustment["passes"].clone()).ok()?;
    let after: Option<Measures> =
        serde_json::from_value(adjustment["after_final_loop"].clone()).ok()?;
    Some(profile(&passes, after.as_ref()))
}

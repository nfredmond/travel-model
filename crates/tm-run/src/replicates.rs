//! A paired sensitivity check of the *adjustment procedure*. Each seed
//! supplies a borrowed and an adjusted run. This is descriptive evidence,
//! never a forecast interval or an independent validation score.

mod study;
#[cfg(test)]
mod tests;

use crate::{Result, RunError};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub comparison_build: &'static str,
    pub model_status: &'static str,
    pub model_build: String,
    pub counties: Vec<String>,
    pub pack_sha256: String,
    pub settings_sha256: String,
    pub sources_sha256: String,
    pub network_sha256: String,
    pub hpms_frame_sha256: String,
    pub hpms_compared_sections: usize,
    pub adjustment_settings: serde_json::Value,
    pub pairs: Vec<Pair>,
    pub all_converged: bool,
    /// The magnitude of the signed VMT gap and section RMSE move in opposite
    /// directions. Missing or unchanged measures count in neither list.
    pub traffic_tradeoffs: TrafficTradeoffs,
    pub metrics: Vec<Metric>,
    pub notes: Vec<&'static str>,
}

#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct TrafficTradeoffs {
    pub closer_vmt_higher_rmse: Vec<String>,
    pub farther_vmt_lower_rmse: Vec<String>,
}

impl TrafficTradeoffs {
    fn include(&mut self, seed: u64, borrowed: &Study, adjusted: &Study) {
        let pair = |key: &str| {
            Some((
                borrowed.measures.get(key)?.value?,
                adjusted.measures.get(key)?.value?,
            ))
        };
        let (Some((v0, v1)), Some((r0, r1))) =
            (pair("hpms_vmt_difference_pct"), pair("hpms_percent_rmse"))
        else {
            return;
        };
        if v1.abs() < v0.abs() && r1 > r0 {
            self.closer_vmt_higher_rmse.push(seed.to_string());
        } else if v1.abs() > v0.abs() && r1 < r0 {
            self.farther_vmt_lower_rmse.push(seed.to_string());
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Pair {
    pub seed: String,
    pub common_inputs_sha256: String,
    pub borrowed: Run,
    pub adjusted: Run,
}

#[derive(Debug, Serialize)]
pub struct Run {
    pub model_status: String,
    pub results_sha256: String,
    pub manifest_sha256: String,
    pub converged: Option<bool>,
    pub assignment_converged: Option<bool>,
    pub feedback_stable: Option<bool>,
}

impl Run {
    fn settled(&self) -> bool {
        [
            self.converged,
            self.assignment_converged,
            self.feedback_stable,
        ]
        .iter()
        .all(|v| *v == Some(true))
    }
}

#[derive(Debug, Serialize)]
pub struct Metric {
    pub key: String,
    pub unit: &'static str,
    pub values: Vec<Observation>,
    pub paired: usize,
    /// Suppressed unless every seed supplied both values.
    pub summary: Option<Spread>,
}

#[derive(Debug, Serialize)]
pub struct Observation {
    pub seed: String,
    pub borrowed: Option<f64>,
    pub adjusted: Option<f64>,
    pub change: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Spread {
    pub mean_borrowed: f64,
    pub mean_adjusted: f64,
    pub mean_change: f64,
    pub sd_change: f64,
    pub min_change: f64,
    pub max_change: f64,
    pub increases: usize,
    pub decreases: usize,
}

fn spread(values: &[Observation]) -> Option<Spread> {
    if values.len() < 2 {
        return None;
    }
    let n = values.len() as f64;
    let (mut base, mut adjusted, mut sum) = (0., 0., 0.);
    let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut increases, mut decreases) = (0, 0);
    for row in values {
        let d = row.change?;
        base += row.borrowed?;
        adjusted += row.adjusted?;
        sum += d;
        min = min.min(d);
        max = max.max(d);
        increases += usize::from(d > 0.);
        decreases += usize::from(d < 0.);
    }
    let mean = sum / n;
    let mut ss = 0.;
    for row in values {
        let residual = row.change? - mean;
        ss += residual * residual;
    }
    Some(Spread {
        mean_borrowed: base / n,
        mean_adjusted: adjusted / n,
        mean_change: mean,
        sd_change: (ss / (n - 1.)).sqrt(),
        min_change: min,
        max_change: max,
        increases,
        decreases,
    })
}

fn problem(message: impl Into<String>) -> RunError {
    RunError::Usage(message.into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Frame {
    build: String,
    counties: Vec<String>,
    pack: String,
    settings: String,
    sources: String,
    network: String,
    geography: String,
    hpms_frame: String,
    hpms_n: usize,
}

impl Frame {
    fn check(&self, other: &Frame, seed: u64) -> Result<()> {
        for (different, item) in [
            (self.counties != other.counties, "counties"),
            (self.build != other.build, "engine build"),
            (self.pack != other.pack, "model pack"),
            (self.settings != other.settings, "settings"),
            (
                self.sources != other.sources,
                "public source files or vintages",
            ),
            (self.network != other.network, "road network"),
            (self.geography != other.geography, "zone crosswalk"),
            (
                self.hpms_frame != other.hpms_frame || self.hpms_n != other.hpms_n,
                "traffic count coverage or boundary use",
            ),
        ] {
            if different {
                return Err(problem(format!(
                    "Seed {seed}. The {item} differ across the selected runs. Choose a common set of inputs."
                )));
            }
        }
        Ok(())
    }
}

struct Measurement {
    unit: &'static str,
    value: Option<f64>,
    /// A matching value from another release is a different observation.
    target: Option<(f64, String)>,
}

struct Study {
    frame: Frame,
    seed: u64,
    inputs: String,
    adjustment: Option<serde_json::Value>,
    run: Run,
    measures: BTreeMap<String, Measurement>,
}

#[derive(Default)]
struct Selection {
    frame: Option<Frame>,
    adjustment: Option<serde_json::Value>,
    runs: BTreeMap<u64, [Option<Study>; 2]>,
}

impl Selection {
    fn insert(&mut self, s: Study) -> Result<()> {
        let seed = s.seed;
        if let Some(frame) = &self.frame {
            frame.check(&s.frame, seed)?;
        }
        if let Some(settings) = &s.adjustment {
            if self.adjustment.as_ref().is_some_and(|v| v != settings) {
                return Err(problem(format!(
                    "Seed {seed}. The constant adjustment settings differ."
                )));
            }
            self.adjustment = Some(settings.clone());
        }
        let slot = &mut self.runs.entry(seed).or_default()[usize::from(s.adjustment.is_some())];
        if slot.is_some() {
            return Err(problem(format!(
                "Seed {seed} has a duplicate run. Choose one borrowed and one adjusted run for each seed."
            )));
        }
        if self.frame.is_none() {
            self.frame = Some(s.frame.clone());
        }
        *slot = Some(s);
        Ok(())
    }

    fn finish(self) -> Result<Report> {
        if self.runs.len() < 2 {
            return Err(problem(
                "Choose at least two different seeds, each with a borrowed and an adjusted run.",
            ));
        }
        let mut pairs = Vec::new();
        let mut metrics: BTreeMap<String, Metric> = BTreeMap::new();
        let mut targets = BTreeMap::new();
        let mut traffic_tradeoffs = TrafficTradeoffs::default();
        for (seed, cases) in self.runs {
            let [Some(b), Some(a)] = cases else {
                return Err(problem(format!(
                    "Seed {seed} needs one borrowed and one adjusted run."
                )));
            };
            if b.inputs != a.inputs {
                return Err(problem(format!(
                    "Seed {seed}. The model inputs, including the starting population, differ within the pair."
                )));
            }
            if b.measures.keys().ne(a.measures.keys())
                || (!pairs.is_empty() && metrics.keys().ne(b.measures.keys()))
            {
                return Err(problem(format!(
                    "Seed {seed} does not have the same set of measures."
                )));
            }
            traffic_tradeoffs.include(seed, &b, &a);
            for (key, before) in b.measures {
                let after = &a.measures[&key];
                for target in [before.target.as_ref(), after.target.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    if targets.entry(key.clone()).or_insert_with(|| target.clone()) != target {
                        return Err(problem(format!(
                            "Seed {seed}. The observed target or its source year changed for {key}."
                        )));
                    }
                }
                let change = after.value.zip(before.value).map(|(a, b)| a - b);
                let metric = metrics.entry(key.clone()).or_insert_with(|| Metric {
                    key,
                    unit: before.unit,
                    values: vec![],
                    paired: 0,
                    summary: None,
                });
                metric.paired += usize::from(change.is_some());
                metric.values.push(Observation {
                    seed: seed.to_string(),
                    borrowed: before.value,
                    adjusted: after.value,
                    change,
                });
            }
            pairs.push(Pair {
                seed: seed.to_string(),
                common_inputs_sha256: b.inputs,
                borrowed: b.run,
                adjusted: a.run,
            });
        }
        let f = self.frame.ok_or_else(|| problem("No studies selected."))?;
        Ok(Report {
            schema: "travel-model.adjustment-pairs.v1",
            comparison_build: crate::BUILD_ID,
            model_status: "uncalibrated, paired sensitivity to local constant adjustment",
            model_build: f.build,
            counties: f.counties,
            pack_sha256: f.pack,
            settings_sha256: f.settings,
            sources_sha256: f.sources,
            network_sha256: f.network,
            hpms_frame_sha256: f.hpms_frame,
            hpms_compared_sections: f.hpms_n,
            adjustment_settings: self
                .adjustment
                .ok_or_else(|| problem("Missing adjustment settings."))?,
            all_converged: pairs
                .iter()
                .all(|p| p.borrowed.settled() && p.adjusted.settled()),
            traffic_tradeoffs,
            pairs,
            metrics: metrics
                .into_values()
                .map(|mut metric| {
                    metric.summary = spread(&metric.values);
                    metric
                })
                .collect(),
            notes: vec![
                "Each pair compares the final adjusted run with a separate borrowed run at the same seed. The adjustment procedure refits its constants for each seed.",
                "This report covers the selected folders. It cannot detect an omitted seed if both runs were left out. Compare this list with the study plan.",
                "Change is adjusted minus borrowed. Each seed has equal weight. SD is the sample standard deviation of the paired changes. The observed range is descriptive. It does not quantify forecast, parameter or sampling uncertainty.",
                "A missing value suppresses the aggregate for that measure. Failed or uncertain convergence remains visible and can confound a difference. Do not drop unfavorable pairs.",
                "Target gaps are absolute differences in percentage points for shares and absolute relative percent for internal work distance. A positive change in a gap means a worse fit.",
                "HPMS metrics use matched count sections outside direct boundary inputs. Annual average traffic includes weekends. Nearby flows and class medians can still be shared. Neither targets nor these counts establish independent validation.",
                "A smaller absolute gap in total vehicle miles can coincide with larger volume errors across sections. The tradeoff lists compare the magnitude of the VMT gap with percent RMSE for each complete pair.",
                "Assigned miles cover roads inside the region, excluding within-zone travel and zone connectors. Resident choices precede boundary adjustments.",
            ],
        })
    }
}

/// Verify folders sequentially. The desktop binds the first folder to the
/// study currently on screen. Reports contain hashes, never local paths.
pub fn compare(paths: &[PathBuf], expected_first: Option<&str>) -> Result<Report> {
    let mut selection = Selection::default();
    for (i, p) in paths.iter().enumerate() {
        let s = study::read(p)?;
        if i == 0 && expected_first.is_some_and(|h| h != s.run.results_sha256) {
            return Err(problem(
                "The open study changed. Reopen it before comparing.",
            ));
        }
        selection.insert(s)?;
    }
    selection.finish()
}

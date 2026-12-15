//! The demand model inside the feedback loop: the settings the run changes
//! from the pack (written to an override folder, never into the pack),
//! household samples, and one run of the 29 model steps plus trip matrices.
//!
//! **Settings changed from the pack** (`inputs/configs_override/`):
//!
//! - `settings.yaml`, from the settings every parity case was proven with
//!   (`fixtures/prototype_mtc/sp_seed0/configs_override/settings.yaml`):
//!   `recode_pipeline_columns: false`, `chunk_size: 0`,
//!   `chunk_training_mode: disabled`, `multiprocess: false`,
//!   `sharrow: false`, `use_shadow_pricing: true`,
//!   `households_sample_size: 0` (every household in the input file), and
//!   `rng_base_seed` set to the run's seed; with the explicit error terms
//!   option (decision 144), `use_explicit_error_terms: true` and no
//!   `sample_method`, so location sampling is ActivitySim's Poisson
//!   method. The run also restates
//!   `input_table_list` with two more kept columns: `sample_rate` in
//!   households (so a sampled iteration's trip matrices are expanded) and
//!   `access_dist_transit` in land use (each zone's walk to transit).
//! - `shadow_pricing.yaml` ([`ShadowPricing`], [`RUN_SHADOW_PRICING`]):
//!   `SCALE_SIZE_TABLE: True` (decision 62), so the jobs and enrollment a
//!   location model aims at are scaled to the persons it places, and the
//!   method and pass counts that fit every iteration's own population. The
//!   pack's `LOAD_SAVED_SHADOW_PRICES: True` with `MAX_ITERATIONS_SAVED: 1`
//!   is not kept: ActivitySim updates prices only from the second pass
//!   (`abm/models/location_choice.py:1065`), so one pass from saved prices
//!   reads them and never updates them.
//!
//! **Household samples.** A sampled iteration does not use the engine's
//! `households_sample_size`, because ActivitySim turns `ctramp` shadow
//! pricing off for any sampled run (`abm/tables/shadow_pricing.py:202-214`).
//! Instead the run writes the sampled households and their persons to the
//! iteration's data folder with `sample_rate` set to the share drawn, and
//! the engine reads them as a full run. The sample is the households with
//! the smallest `hash32("sample_households:<seed>:<household id>")`, so
//! smaller samples nest inside larger ones. Random streams follow household,
//! person, tour, and trip IDs, so a household draws the same numbers in a
//! sample as in the full population.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_abm::location::location_choice::{
    PassChoices, SegmentChoices, iterate_location_choice_with, location_pass,
};
use tm_abm::location::shadow_pricing::ShadowPriceCalculator;
use tm_abm::los::SkimStore;
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_abm::steps::step_function;
use tm_abm::trips::matrices::TripMatrices;
use tm_core::table::Table;

use crate::context::{RunContext, read_file, write_file};
use crate::skims::SkimSet;
use crate::{Result, RunError, Stage};

/// The last of the 29 choice steps.
pub const LAST_CHOICE_STEP: &str = "trip_mode_choice";

/// The engine's two ways of fitting workers and students to jobs and
/// enrollment that the run can use (the pack names them in
/// `SHADOW_PRICE_METHOD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowMethod {
    /// Each pass, every chooser chooses again, and each zone's price is
    /// multiplied by its target over the choosers it drew.
    Ctramp,
    /// After the first pass, zones at or over their share of the target
    /// close, and choosers drawn from over-filled zones choose again among
    /// the zones still open.
    Simulation,
}

impl ShadowMethod {
    pub fn name(self) -> &'static str {
        match self {
            ShadowMethod::Ctramp => "ctramp",
            ShadowMethod::Simulation => "simulation",
        }
    }
}

/// How school and workplace location choice fit choosers to targets in one
/// demand run. Written to `shadow_pricing.yaml` in an override folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowPricing {
    pub method: ShadowMethod,
    /// Passes at most when no saved prices are read (`MAX_ITERATIONS`).
    pub passes: usize,
    /// Passes at most after reading the previous feedback iteration's prices
    /// (`MAX_ITERATIONS_SAVED`); `None` reads no saved prices
    /// (`LOAD_SAVED_SHADOW_PRICES: False`). The simulation method's prices
    /// only mark closed zones, so it never reads them.
    pub warm_passes: Option<usize>,
}

/// The land-use column each school segment's choosers are compared with by
/// the simulation method (`school_segmentation_targets`), as in the engine's
/// proven case `sp_simulation_seed0`. Workplace segments all aim at
/// `TOTEMP`: every income segment shares the zone's jobs.
const SIMULATION_SCHOOL_TARGETS: [(&str, &str); 3] = [
    ("university", "COLLFTE"),
    ("highschool", "HSENROLL"),
    ("gradeschool", "AGE0519"),
];
const SIMULATION_WORKPLACE_TARGET: &str = "TOTEMP";

impl ShadowPricing {
    /// The text of `shadow_pricing.yaml`. `SCALE_SIZE_TABLE: True` (decision
    /// 62) scales the jobs and enrollment a location model aims at to the
    /// persons it places.
    pub fn yaml(&self, pack: &Pack) -> std::result::Result<String, tm_abm::Error> {
        let mut text = String::from(
            "# Written by travel-model for this run.\ninherit_settings: true\nSCALE_SIZE_TABLE: True\n",
        );
        text.push_str(&format!(
            "SHADOW_PRICE_METHOD: {}\nMAX_ITERATIONS: {}\n",
            self.method.name(),
            self.passes.max(1)
        ));
        match (self.method, self.warm_passes) {
            (ShadowMethod::Ctramp, Some(n)) => text.push_str(&format!(
                "LOAD_SAVED_SHADOW_PRICES: True\nMAX_ITERATIONS_SAVED: {}\n",
                n.max(1)
            )),
            _ => text.push_str("LOAD_SAVED_SHADOW_PRICES: False\n"),
        }
        if self.method == ShadowMethod::Simulation {
            let config = pack.config()?;
            let segments = |file: &str| -> std::result::Result<Vec<String>, tm_abm::Error> {
                let m = config.model_settings(file)?;
                Ok(m.get("SEGMENT_IDS")
                    .and_then(|v| v.as_map())
                    .map(|m| {
                        m.iter()
                            .filter_map(|(k, _)| k.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default())
            };
            text.push_str("workplace_segmentation_targets:\n");
            for s in segments("workplace_location.yaml")? {
                text.push_str(&format!("  {s}: {SIMULATION_WORKPLACE_TARGET}\n"));
            }
            text.push_str("school_segmentation_targets:\n");
            for s in segments("school_location.yaml")? {
                let Some((_, target)) = SIMULATION_SCHOOL_TARGETS.iter().find(|(k, _)| *k == s)
                else {
                    return Err(tm_abm::Error::new(format!(
                        "the simulation shadow pricing method has no target column for school segment {s}"
                    )));
                };
                text.push_str(&format!("  {s}: {target}\n"));
            }
        }
        Ok(text)
    }

    /// The change to the donor's settings, for the run's list.
    pub fn describe(&self) -> String {
        let passes = match (self.method, self.warm_passes) {
            (ShadowMethod::Ctramp, Some(n)) => format!(
                "MAX_ITERATIONS {} from a cold start, and LOAD_SAVED_SHADOW_PRICES True with MAX_ITERATIONS_SAVED {} from the previous feedback iteration's prices (the pack ships 10 and 1; with 1 the prices are read and never updated)",
                self.passes, n
            ),
            _ => format!(
                "MAX_ITERATIONS {} and LOAD_SAVED_SHADOW_PRICES False (every feedback iteration fits the persons it runs from a fresh start)",
                self.passes
            ),
        };
        let method = match self.method {
            ShadowMethod::Ctramp => "SHADOW_PRICE_METHOD ctramp, as the pack ships".to_string(),
            ShadowMethod::Simulation => format!(
                "SHADOW_PRICE_METHOD simulation (the pack ships ctramp), with ActivitySim's targets for it: every workplace segment against {SIMULATION_WORKPLACE_TARGET}, and school segments against {}",
                SIMULATION_SCHOOL_TARGETS
                    .iter()
                    .map(|(s, t)| format!("{s} {t}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        format!(
            "shadow_pricing.yaml: SCALE_SIZE_TABLE True, so the jobs and enrollment each location model aims at are scaled to the persons it places; {method}; {passes}"
        )
    }
}

/// The shadow pricing settings every run uses: the simulation method, up to
/// 10 passes, fit afresh to the persons of every feedback iteration.
///
/// Chosen by running both methods on Chittenden County, VT (81,171
/// households, 98,600 workers, 120 zones; `examples/location_fit.rs`,
/// 2026-11-15, full population from a fresh start):
///
/// | | ctramp, 6 passes | simulation |
/// |---|---|---|
/// | Workplace passes run | 6 of 6 | 6 of 10, then its own test passes |
/// | Workers placed against jobs by zone, RMSE | 35 to 42 percent in passes 2 to 6 | 3.3 percent |
/// | The same from random draws alone | 3.4 percent | 3.4 percent |
/// | Workplace zone and segment pairs within two standard errors | 84 percent | 66 percent |
/// | School pairs within two standard errors | 90 percent after 6 passes | 97 percent after 3 |
/// | Time, both location steps | 478 s on 4 threads | 435 s on 1 thread |
///
/// The two methods aim at different things. ctramp drives each income
/// segment toward the segment's size terms, which weight a zone's jobs by
/// sector (a health or education job counts 0.24 to 0.38, a farm job 0.004
/// to 0.01), so workers placed in a zone do not approach its jobs however
/// many passes run, and its prices follow the random draws of each pass.
/// The simulation method compares every zone's workers, all segments
/// together, with its share of jobs (`TOTEMP`), closes zones as they fill,
/// and has only the choosers of over-filled zones choose again; it stops
/// when zones are within tolerance, and it reaches what the random draws
/// allow. It leaves the split among income segments within a zone to the
/// size terms, which is why fewer segment pairs are within two standard
/// errors. Its prices only mark closed zones, so nothing is carried from
/// one feedback iteration to the next, and a sampled warm-up iteration fits
/// its own sample.
pub const RUN_SHADOW_PRICING: ShadowPricing = ShadowPricing {
    method: ShadowMethod::Simulation,
    passes: 10,
    warm_passes: None,
};

/// Writes the override folder. Returns the settings it changes, for the
/// run's list of changes to the donor model. `work_from_home_target` is the
/// share of workers at home the work-from-home step aims at (see
/// [`crate::work_from_home`]); without one the step runs once with the
/// option's own constant, and no `work_from_home.yaml` is left in `dir`.
/// `explicit_error_terms` turns on ActivitySim's `use_explicit_error_terms`
/// and leaves `sample_method` unset, so location sampling is Poisson
/// (`core/interaction_sample.py:57-92`); off, the file is what it was
/// before the option existed.
pub fn write_overrides(
    dir: &Path,
    pack: &Path,
    seed: u32,
    shadow: &ShadowPricing,
    work_from_home_target: Option<f64>,
    explicit_error_terms: bool,
) -> Result<Vec<String>> {
    // input_table_list from the pack, with the two added columns.
    let settings =
        String::from_utf8_lossy(&read_file(&pack.join("configs").join("settings.yaml"))?)
            .into_owned();
    let start = settings.find("input_table_list:").ok_or_else(|| {
        RunError::stage(
            Stage::FeedbackLoop,
            "the pack's settings.yaml has no input_table_list",
        )
    })?;
    let rest = &settings[start..];
    // The block ends at the first line that starts a new top-level key.
    let mut end = rest.len();
    let mut off = 0;
    for (k, line) in rest.split_inclusive('\n').enumerate() {
        if k > 0 && !line.starts_with(' ') && !line.starts_with('#') && !line.trim().is_empty() {
            end = off;
            break;
        }
        off += line.len();
    }
    let block = &rest[..end];
    let block = insert_keep_column(block, "households", "num_workers", "sample_rate")?;
    let block = insert_keep_column(&block, "land_use", "TERMINAL", "access_dist_transit")?;
    let text = format!(
        "# Written by travel-model for this run. The pack's configs are not edited;\n\
         # the engine reads this folder first (activitysim run -c configs_override -c configs).\n\
         inherit_settings: true\n\
         recode_pipeline_columns: false\n\
         use_shadow_pricing: true\n\
         chunk_size: 0\n\
         chunk_training_mode: disabled\n\
         multiprocess: false\n\
         sharrow: false\n\
         want_dest_choice_sample_tables: false\n\
         households_sample_size: 0\n\
         rng_base_seed: {seed}\n\
         {eet}{block}",
        eet = if explicit_error_terms {
            "use_explicit_error_terms: true\n"
        } else {
            ""
        }
    );
    write_file(&dir.join("settings.yaml"), text)?;
    let yaml = Pack::open(pack)
        .and_then(|p| shadow.yaml(&p))
        .map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?;
    write_file(&dir.join("shadow_pricing.yaml"), yaml)?;
    let wfh_file = dir.join("work_from_home.yaml");
    let wfh = match work_from_home_target {
        Some(share) => {
            write_file(&wfh_file, crate::work_from_home::override_yaml(share))?;
            format!(
                "work_from_home.yaml: WORK_FROM_HOME_ITERATIONS {}, WORK_FROM_HOME_TARGET_PERCENT {share} (the ACS share of workers at home), WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE {}, and WORK_FROM_HOME_COEFFICIENT_CONSTANT {}; the option ships with no target",
                crate::work_from_home::ITERATIONS,
                crate::work_from_home::TOLERANCE,
                crate::work_from_home::COEFFICIENT
            )
        }
        None => {
            if wfh_file.exists() {
                std::fs::remove_file(&wfh_file).map_err(|e| RunError::io(&wfh_file, e))?;
            }
            "work_from_home.yaml: not written, because no target share could be read from the ACS; the step runs once with the option's constant".to_string()
        }
    };
    let mut changes: Vec<String> = vec![
        "options/work_from_home: the pack's work-from-home option is searched after this folder and before configs/, so its settings.yaml puts work_from_home after workplace_location in the model list (the pack's own list has no such step), and its cdap files give workers at home no mandatory pattern".into(),
        wfh,
        "settings.yaml: recode_pipeline_columns false, chunk_size 0, chunk_training_mode disabled, multiprocess false, sharrow false, want_dest_choice_sample_tables false (the settings the engine's parity cases ran with)".into(),
        "settings.yaml: use_shadow_pricing true (the pack ships it false), so workers and students placed in each zone match its jobs and enrollment".into(),
        "settings.yaml: households_sample_size 0, so the engine reads every household in the file it is given; sampled feedback iterations are given a sampled file".into(),
        format!("settings.yaml: rng_base_seed {seed}"),
        "settings.yaml: input_table_list keeps two more columns, households.sample_rate and land_use.access_dist_transit".into(),
        shadow.describe(),
    ];
    if explicit_error_terms {
        changes.push("settings.yaml: use_explicit_error_terms true (the run option --explicit-error-terms; the pack leaves it off), and sample_method left unset, so location sampling is ActivitySim's Poisson method; every choice step draws a fixed preference per person and option and takes the highest total".into());
    }
    Ok(changes)
}

/// Adds `new` after the `- old` line of the named table's keep_columns.
fn insert_keep_column(block: &str, table: &str, after: &str, new: &str) -> Result<String> {
    let t = block.find(&format!("tablename: {table}")).ok_or_else(|| {
        RunError::stage(
            Stage::FeedbackLoop,
            format!("input_table_list has no {table}"),
        )
    })?;
    let needle = format!("- {after}\n");
    let at = block[t..].find(&needle).ok_or_else(|| {
        RunError::stage(
            Stage::FeedbackLoop,
            format!("{table} keep_columns has no {after}"),
        )
    })? + t;
    let line_start = block[..at].rfind('\n').map_or(0, |i| i + 1);
    let indent = &block[line_start..at];
    let insert_at = at + needle.len();
    Ok(format!(
        "{}{indent}- {new}\n{}",
        &block[..insert_at],
        &block[insert_at..]
    ))
}

/// The household IDs a sample of `share` keeps, as a sorted list.
pub fn sample_households(ids: &[u64], share: f64, seed: u32) -> Vec<u64> {
    let n = ((share * ids.len() as f64).round() as usize).clamp(1, ids.len());
    let mut keyed: Vec<(u32, u64)> = ids
        .iter()
        .map(|&id| {
            (
                tm_core::hash::hash32(&format!("sample_households:{seed}:{id}")),
                id,
            )
        })
        .collect();
    keyed.sort_unstable();
    let mut keep: Vec<u64> = keyed[..n].iter().map(|k| k.1).collect();
    keep.sort_unstable();
    keep
}

/// Copies rows of a CSV whose `key` column is in `keep`, setting
/// `sample_rate` (when present) to `rate`.
fn filter_csv(
    src: &[u8],
    key: &str,
    keep: &BTreeSet<u64>,
    rate: Option<&str>,
) -> std::result::Result<Vec<u8>, String> {
    let mut r = csv::ReaderBuilder::new().has_headers(true).from_reader(src);
    let header = r.headers().map_err(|e| e.to_string())?.clone();
    let ki = header
        .iter()
        .position(|h| h == key)
        .ok_or_else(|| format!("no {key} column"))?;
    let si = header.iter().position(|h| h == "sample_rate");
    let mut w = csv::Writer::from_writer(Vec::new());
    w.write_record(&header).map_err(|e| e.to_string())?;
    for rec in r.records() {
        let rec = rec.map_err(|e| e.to_string())?;
        let id: u64 = rec[ki]
            .parse()
            .map_err(|_| format!("bad {key} {}", &rec[ki]))?;
        if !keep.contains(&id) {
            continue;
        }
        let mut out: Vec<&str> = rec.iter().collect();
        if let (Some(i), Some(v)) = (si, rate) {
            out[i] = v;
        }
        w.write_record(&out).map_err(|e| e.to_string())?;
    }
    w.into_inner().map_err(|e| e.to_string())
}

/// Writes a sampled households.csv and persons.csv into `dir`. Returns the
/// households kept and the rate written.
pub fn write_sample(
    inputs: &Path,
    dir: &Path,
    ids: &[u64],
    share: f64,
    seed: u32,
) -> Result<(usize, f64)> {
    let keep = sample_households(ids, share, seed);
    let rate = keep.len() as f64 / ids.len() as f64;
    let set: BTreeSet<u64> = keep.iter().copied().collect();
    let rate_text = rate.to_string();
    let err = |e: String| {
        RunError::stage(
            Stage::FeedbackLoop,
            format!("writing the household sample: {e}"),
        )
    };
    let hh = filter_csv(
        &read_file(&inputs.join("households.csv"))?,
        "HHID",
        &set,
        Some(&rate_text),
    )
    .map_err(err)?;
    write_file(&dir.join("households.csv"), hh)?;
    let pp = filter_csv(
        &read_file(&inputs.join("persons.csv"))?,
        "household_id",
        &set,
        None,
    )
    .map_err(err)?;
    write_file(&dir.join("persons.csv"), pp)?;
    Ok((keep.len(), rate))
}

/// What one demand run leaves for the loop.
pub struct DemandRun {
    /// The trip matrices; `None` when the run stopped before the trip
    /// steps (see [`run_demand_with`], `through`).
    pub matrices: Option<TripMatrices>,
    /// What `work_from_home` did, on every worker together.
    pub work_from_home: Option<crate::work_from_home::WorkFromHomeRecord>,
    pub shadow_pricing: Vec<ShadowPricingSummary>,
    /// Location segments with no destination (segment, choosers), last pass.
    pub empty_segments: Vec<(String, String, usize)>,
    pub skipped_households: usize,
    /// The final tables, kept for the last iteration only.
    pub tables: Option<Vec<Table>>,
    pub households: usize,
    pub persons: usize,
    /// How the steps after location choice were split.
    pub batching: Batching,
}

/// The change to the donor's behavior that skipping a model in a batch is,
/// for the run's list of changes.
pub const SKIPPED_MODELS_CHANGE: &str = "Models with no chooser in a batch are skipped in that batch: ActivitySim stops when a model has no one to choose (free parking with no worker, joint tour frequency with only one-person households), which a batch of households can meet where the whole population cannot. A skipped model makes no choice and writes what a full run writes for the households that take no part in it (an engine option outside ActivitySim, proven to give each household its full-run result).";

/// How the household steps of a demand run were split into batches.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Batching {
    /// Batches run.
    pub batches: usize,
    /// Households in the smallest and the largest batch.
    pub smallest: usize,
    pub largest: usize,
    /// Persons whose ID is also the ID of a household that the requested
    /// batches would have put in another batch than the person's own. Above
    /// zero, every household ran in one batch (see [`run_demand_with`]).
    pub persons_reading_another_batch: usize,
    /// Models that found no chooser in some batch and were skipped there
    /// (model, batches), in the order first met. ActivitySim stops when a
    /// model has no chooser; a batch of group-quarters households, say, has
    /// none for joint tour frequency, and the engine's
    /// `set_skip_models_without_choosers` gives those households what a
    /// full-population run gives them.
    #[serde(default)]
    pub models_without_choosers: Vec<(String, usize)>,
}

/// How well a location model's choices match its targets after one pass,
/// beside what the random draws alone would leave.
///
/// A segment's target in a zone is the segment's choosers times the zone's
/// share of the segment's size terms (what `SCALE_SIZE_TABLE` computes). Its
/// standard error is that of a count drawn with that share:
/// `sqrt(target x (1 - target / choosers))`. Draws alone leave about 95
/// percent of pairs within two standard errors.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct LocationFit {
    /// The pass, from 1.
    pub pass: usize,
    /// Choosers placed.
    pub choosers: f64,
    /// Zone and segment pairs with a target above zero, or with a chooser.
    pub pairs: usize,
    pub pairs_within_two_standard_errors: usize,
    pub share_within_two_standard_errors: f64,
    /// Zones with a target above zero, all segments together.
    pub zones: usize,
    /// Root mean square difference between choosers placed and the target by
    /// zone, as a percent of the mean target. For workplaces the zone target
    /// is the zone's jobs (land-use `TOTEMP`) scaled to the workers placed;
    /// for schools it is the sum of the segments' targets.
    pub zone_percent_rmse: f64,
    /// The same measure if the choices differed from the segments' targets by
    /// the random draws alone.
    pub zone_percent_rmse_from_draws: f64,
    /// Simulation method: choosers drawn after this pass to choose again.
    pub choosers_drawn_again: Option<usize>,
}

/// The fit of one pass. `desired[s][z]` is segment `s`'s size term in zone
/// `z` and `modeled[s][z]` its choosers; `zone_yardstick`, when given, is the
/// zone quantity (jobs) that choosers placed are compared with after scaling
/// it to the choosers.
pub fn location_fit(
    pass: usize,
    desired: &[Vec<f64>],
    modeled: &[Vec<f64>],
    zone_yardstick: Option<&[f64]>,
    choosers_drawn_again: Option<usize>,
) -> LocationFit {
    let zones = desired.first().map_or(0, Vec::len);
    let (mut pairs, mut within) = (0usize, 0usize);
    let mut placed = vec![0.0; zones];
    let mut implied = vec![0.0; zones];
    let mut variance = vec![0.0; zones];
    let mut choosers = 0.0;
    for (d, m) in desired.iter().zip(modeled) {
        let dt: f64 = d.iter().sum();
        let mt: f64 = m.iter().sum();
        choosers += mt;
        for z in 0..zones {
            placed[z] += m[z];
        }
        if dt <= 0.0 || mt <= 0.0 {
            continue;
        }
        for z in 0..zones {
            let t = mt * d[z] / dt;
            let var = (t * (1.0 - t / mt)).max(0.0);
            implied[z] += t;
            variance[z] += var;
            if t > 0.0 {
                pairs += 1;
                if (m[z] - t).abs() <= 2.0 * var.sqrt() {
                    within += 1;
                }
            } else if m[z] > 0.0 {
                // A chooser where there is no target is outside.
                pairs += 1;
            }
        }
    }
    let target: Vec<f64> = match zone_yardstick {
        Some(y) if y.len() == zones && y.iter().sum::<f64>() > 0.0 => {
            let total: f64 = y.iter().sum();
            y.iter().map(|v| choosers * v / total).collect()
        }
        _ => implied,
    };
    let counted: Vec<usize> = (0..zones).filter(|&z| target[z] > 0.0).collect();
    let n = counted.len().max(1) as f64;
    let mean = counted.iter().map(|&z| target[z]).sum::<f64>() / n;
    let percent = |sum_sq: f64| {
        if mean > 0.0 {
            100.0 * (sum_sq / n).sqrt() / mean
        } else {
            0.0
        }
    };
    LocationFit {
        pass,
        choosers,
        pairs,
        pairs_within_two_standard_errors: within,
        share_within_two_standard_errors: if pairs > 0 {
            within as f64 / pairs as f64
        } else {
            1.0
        },
        zones: counted.len(),
        zone_percent_rmse: percent(
            counted
                .iter()
                .map(|&z| (placed[z] - target[z]).powi(2))
                .sum(),
        ),
        zone_percent_rmse_from_draws: percent(counted.iter().map(|&z| variance[z]).sum()),
        choosers_drawn_again,
    }
}

/// Shadow pricing in one location model, for the summary.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct ShadowPricingSummary {
    pub step: String,
    pub method: String,
    /// The passes began from the previous feedback iteration's prices.
    pub warm_start: bool,
    pub passes: usize,
    pub max_passes: usize,
    /// The fit after each pass (see [`LocationFit`]).
    pub fit: Vec<LocationFit>,
    /// The engine's own test for the method in use, kept for the record:
    /// the share outside its tolerance after each pass (zone and segment
    /// pairs for ctramp, zones for simulation), and whether it passed. See
    /// [`fit_measure_note`] for why it is not what the run reports.
    pub method_test_share_outside: Vec<f64>,
    pub method_test_passed: bool,
    /// The share of the pairs the pack's ctramp test would count (targets of
    /// `SIZE_THRESHOLD` or more) whose target is so small that one standard
    /// error of the random draws is already more than `PERCENT_TOLERANCE`.
    pub ctramp_test_pairs_below_its_tolerance: f64,
    /// One sentence for the planner.
    pub text: String,
}

impl ShadowPricingSummary {
    /// The fit after the last pass.
    pub fn last_fit(&self) -> Option<&LocationFit> {
        self.fit.last()
    }
}

/// Why the run reports its own fit measures: what the pack's test asks, why
/// it cannot pass at block-group scale, and what the method in use tested.
pub fn fit_measure_note(summaries: &[ShadowPricingSummary]) -> String {
    let worst = summaries
        .iter()
        .map(|s| s.ctramp_test_pairs_below_its_tolerance)
        .fold(0.0, f64::max);
    let method = summaries.first().map_or("off", |s| s.method.as_str());
    let own = match method {
        "simulation" => {
            let failed: Vec<&str> = summaries
                .iter()
                .filter(|s| !s.method_test_passed)
                .map(|s| s.step.as_str())
                .collect();
            format!(
                " The run uses the simulation method instead (see the changes to the donor's settings). Its own test compares each zone's choosers, all segments together, with the zone's share of the target, and passes when at most 10 percent of zones with a target above 20 are more than 5 percent off; in the last iteration it {}.",
                if failed.is_empty() {
                    "passed for every location model".to_string()
                } else {
                    format!("did not pass for {}", failed.join(" and "))
                }
            )
        }
        _ => String::new(),
    };
    format!(
        "The pack ships the ctramp shadow pricing method, with a test that at most 10 percent of zone and segment pairs differ from their target by more than 5 percent (PERCENT_TOLERANCE 5, FAIL_THRESHOLD 10, counting targets of SIZE_THRESHOLD 10 or more). With block groups as zones that test cannot pass: each person's choice is one random draw, so a target of 200 workers varies by about 7 percent from the draws alone, and only a target above about 400 varies by less than 5 percent. In this run {:.0} percent of the pairs that test would count are below that size.{own} The run reports two measures that allow for the draws: the share of zone and segment pairs within two standard errors of their target (draws alone leave about 95 percent), and the root mean square difference by zone beside what draws alone would leave.",
        100.0 * worst
    )
}

/// The columns of a zone-indexed table as numbers, in column order.
fn numeric_columns(t: &Table) -> Vec<Vec<f64>> {
    t.column_names()
        .iter()
        .map(|c| {
            t.column(c)
                .ok()
                .and_then(|c| c.to_f64())
                .unwrap_or_else(|| vec![0.0; t.len()])
        })
        .collect()
}

/// Shadow pricing summaries from the engine's reports, with the fit after
/// every pass.
fn summarize_shadow_pricing(p: &Pipeline) -> Vec<ShadowPricingSummary> {
    // Jobs by zone, for the workplace yardstick.
    let jobs: Option<(Vec<i64>, Vec<f64>)> = p.table("land_use").ok().and_then(|lu| {
        let v = lu.column("TOTEMP").ok()?.to_f64()?;
        Some((lu.index().to_vec(), v))
    });
    p.shadow_pricing_reports()
        .iter()
        .map(|r| {
            let desired = numeric_columns(&r.desired_size);
            let yardstick: Option<Vec<f64>> = match (&jobs, r.model_selector.as_str()) {
                (Some((zones, v)), "workplace") => {
                    let at: std::collections::HashMap<i64, f64> =
                        zones.iter().copied().zip(v.iter().copied()).collect();
                    Some(
                        r.desired_size
                            .index()
                            .iter()
                            .map(|z| at.get(z).copied().unwrap_or(0.0))
                            .collect(),
                    )
                }
                _ => None,
            };
            let fit: Vec<LocationFit> = r
                .iterations
                .iter()
                .map(|i| {
                    // Modeled sizes in the size table's column order.
                    let modeled: Vec<Vec<f64>> = r
                        .desired_size
                        .column_names()
                        .iter()
                        .map(|c| {
                            i.modeled_size
                                .column(c)
                                .ok()
                                .and_then(|c| c.to_f64())
                                .unwrap_or_else(|| vec![0.0; r.desired_size.len()])
                        })
                        .collect();
                    location_fit(
                        i.iteration,
                        &desired,
                        &modeled,
                        yardstick.as_deref(),
                        i.resampled,
                    )
                })
                .collect();
            // Pairs the pack's test counts whose draws alone exceed its
            // tolerance: target at least 10 and one standard error above 5
            // percent of the target.
            let noisy = fit
                .last()
                .map(|_| {
                    let last = r.iterations.last().expect("a fit has a pass");
                    let (mut counted, mut noisy) = (0usize, 0usize);
                    for (s, c) in r.desired_size.column_names().iter().enumerate() {
                        let m: f64 = last
                            .modeled_size
                            .column(c)
                            .ok()
                            .and_then(|c| c.to_f64())
                            .map_or(0.0, |v| v.iter().sum());
                        let dt: f64 = desired[s].iter().sum();
                        if m <= 0.0 || dt <= 0.0 {
                            continue;
                        }
                        for d in &desired[s] {
                            let t = m * d / dt;
                            if t >= 10.0 {
                                counted += 1;
                                if (t * (1.0 - t / m)).max(0.0).sqrt() > 0.05 * t {
                                    noisy += 1;
                                }
                            }
                        }
                    }
                    if counted > 0 {
                        noisy as f64 / counted as f64
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);
            let method = r.method.map_or("off", |m| m.name()).to_string();
            let warm_start = r.saved_shadow_prices.is_some();
            let chooser = if r.model_selector == "workplace" {
                "workers"
            } else {
                "students"
            };
            let against = if r.model_selector == "workplace" {
                "jobs scaled to the workers placed"
            } else {
                "enrollment targets"
            };
            let text = match fit.last() {
                Some(f) => format!(
                    "{} location choice (shadow pricing {}{}) ran {} of {} passes and placed {:.0} {chooser}. After the last pass {} of {} zone and segment pairs ({:.1} percent) are within two standard errors of their target; the random draws alone leave about 95 percent. By zone, {chooser} placed differ from {against} by {:.1} percent (root mean square, as a percent of the mean zone); the draws alone leave {:.1} percent.",
                    r.model_selector,
                    method,
                    if warm_start {
                        ", starting from the previous iteration's prices"
                    } else {
                        ""
                    },
                    r.iterations_run(),
                    r.max_iterations,
                    f.choosers,
                    f.pairs_within_two_standard_errors,
                    f.pairs,
                    100.0 * f.share_within_two_standard_errors,
                    f.zone_percent_rmse,
                    f.zone_percent_rmse_from_draws,
                ) + if method == "simulation" {
                    " The simulation method fits each zone's total over all segments; the split among segments within a zone follows the donor's size terms, so fewer segment pairs sit within two standard errors."
                } else {
                    ""
                },
                None => format!("{} location choice made no pass.", r.model_selector),
            };
            ShadowPricingSummary {
                step: r.step.clone(),
                method,
                warm_start,
                passes: r.iterations_run(),
                max_passes: r.max_iterations,
                fit,
                method_test_share_outside: r
                    .iterations
                    .iter()
                    .filter_map(|i| i.fit.as_ref().map(|f| f.share_failing()))
                    .collect(),
                method_test_passed: r.converged(),
                ctramp_test_pairs_below_its_tolerance: noisy,
                text,
            }
        })
        .collect()
}

/// Households per batch in the parallel part of a demand run. Fixed, so
/// batch boundaries, and the order in which trip matrices are summed, never
/// depend on the thread count.
pub const CHUNK_HOUSEHOLDS: usize = 2_000;

/// Demand-model worker threads when the caller asks for the automatic count
/// (`threads` 0): every core, up to this many. More threads made the run
/// slower, because the engine's many small allocations contend for the
/// system allocator: Chittenden County, VT (81,171 households, 3 feedback
/// iterations) took 1,032 s on 1 thread, 584 s on 3, and 1,421 s on all 24
/// of a 24-thread Windows 11 machine (2026-11-15). Results do not depend on
/// the count.
pub const AUTO_DEMAND_THREADS: usize = 4;

/// How a demand run splits its work. Batch sizes are fixed by the run, never
/// by the thread count, so results do not depend on `threads`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parallel {
    /// Worker threads; 0 uses every core up to [`AUTO_DEMAND_THREADS`], 1
    /// runs every batch on one thread.
    pub threads: usize,
    pub households_per_chunk: usize,
    pub choosers_per_chunk: usize,
}

impl Parallel {
    pub fn new(threads: usize) -> Self {
        Parallel {
            threads,
            households_per_chunk: CHUNK_HOUSEHOLDS,
            choosers_per_chunk: CHUNK_CHOOSERS,
        }
    }
}

/// The steps that must run on every household at once; the household
/// batches begin after whichever of them comes last in the model list
/// ([`split_index`]). School and workplace location choice with shadow
/// pricing compare every chooser's choice with every zone's size, and
/// `work_from_home` with a target share tunes one constant over every
/// worker (a batch would tune its own), so none can be split by household;
/// every later step works one household at a time, with one exception the
/// batches are checked for (see [`persons_reading_another_batch`]).
pub const SPLIT_STEPS: [&str; 2] = ["workplace_location", "work_from_home"];

/// Both the worker and the merge must preserve the same result tables.
/// The last two exist only when their respective pack option runs.
const RESULT_TABLES: [&str; 7] = [
    "households",
    "persons",
    "tours",
    "trips",
    "joint_tour_participants",
    "vehicles",
    "escort_bundles",
];

/// The position in `steps` of the last of [`SPLIT_STEPS`] it holds. `None`
/// when it holds none (the pack lacks workplace location choice).
pub fn split_index(steps: &[String]) -> Option<usize> {
    steps
        .iter()
        .enumerate()
        .filter(|(_, s)| SPLIT_STEPS.contains(&s.as_str()))
        .map(|(i, _)| i)
        .max()
}

/// The config folders a demand run searches, first to last, before the
/// pack's `configs/`: the run's adjusted coefficient files when it uses
/// adjusted constants (see [`crate::adjust`]), the run's override folder,
/// then the pack options `pack_options` names, in the order
/// `Pack::option_dirs` gives them: the pack's work-from-home option in every
/// run (see [`crate::work_from_home`]), and with telecommute frequency on
/// (see [`crate::options`]) the two options' combined folder first, then
/// telecommute frequency, then work from home.
pub fn config_dirs(
    pack_dir: &Path,
    override_dir: &Path,
    adjusted: Option<&Path>,
    pack_options: &[&str],
) -> Result<Vec<PathBuf>> {
    let options = Pack::open(pack_dir)
        .and_then(|p| p.option_dirs(pack_options))
        .map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?;
    let mut dirs: Vec<PathBuf> = adjusted.iter().map(|d| d.to_path_buf()).collect();
    dirs.push(override_dir.to_path_buf());
    dirs.extend(options);
    Ok(dirs)
}

/// Retain the original worker limit for large study areas. Workers now
/// share skim buffers but still need their own population and choice tables.
const DENSE_SKIM_BUDGET: f64 = 8e9;

/// Batches of households by rank in household ID order: `per` households
/// each. A last batch of fewer than half of `per` joins the one before it,
/// so no batch is a handful of households (a batch in which no household can
/// make a joint tour, or no one travels, has nothing for some steps to
/// choose). Batches are between half and one and a half times `per`, except
/// when there is only one.
pub fn household_batches(households: usize, per: usize) -> Vec<std::ops::Range<usize>> {
    let per = per.max(1);
    let mut out = Vec::new();
    let mut a = 0;
    while a < households {
        let b = (a + per).min(households);
        out.push(a..b);
        a = b;
    }
    if out.len() >= 2 && out.last().is_some_and(|r| r.len() * 2 < per) {
        let last = out.pop().expect("two batches");
        out.last_mut().expect("two batches").end = last.end;
    }
    out
}

/// Persons whose ID is also the ID of a household in another batch than
/// their own.
///
/// One row pair of the donor's stop frequency preprocessor reads across
/// households (`stop_frequency_annotate_tours_preprocessor.csv`,
/// `num_hh_shop_tours` and `num_hh_maint_tours`): it counts tours by
/// household and then looks the count up by `person_id`, so a person's
/// utility reads the household whose ID equals the person's ID. ActivitySim
/// and a single engine both do this. A batch engine holds only its own
/// households, so the lookup would find nothing where the single engine
/// finds a count, and choices would depend on the batch size. Where no
/// person ID equals a household ID (as the population builder numbers them),
/// the lookup finds nothing in any batching and the count is zero for
/// everyone, as it is in ActivitySim on those inputs.
///
/// `household_ids` are sorted; `batches` are ranges of ranks in that order;
/// `persons` are (person ID, household ID).
pub fn persons_reading_another_batch(
    household_ids: &[i64],
    batches: &[std::ops::Range<usize>],
    persons: &[(i64, i64)],
) -> usize {
    let batch_of = |household: i64| -> Option<usize> {
        let rank = household_ids.binary_search(&household).ok()?;
        Some(batches.partition_point(|r| r.end <= rank))
    };
    persons
        .iter()
        .filter(|(person, own)| match (batch_of(*person), batch_of(*own)) {
            (Some(read), Some(own)) => read != own,
            _ => false,
        })
        .count()
}

struct ChunkOut {
    matrices: Option<TripMatrices>,
    tables: Vec<Table>,
    /// Models skipped in this batch for want of a chooser, once each.
    without_choosers: Vec<String>,
    skipped: Vec<i64>,
    empty: Vec<tm_abm::pipeline::EmptySegment>,
    times: Vec<(String, f64)>,
    households: usize,
    persons: usize,
}

enum Msg {
    Step(usize, String),
    Done(usize, std::result::Result<Box<ChunkOut>, String>),
}

/// Runs the 29 model steps and the trip matrices. `data_dirs` are searched
/// in order for input files; `keep_tables` keeps the final tables.
///
/// Steps through the last of [`SPLIT_STEPS`] run on every household together. The
/// tables as they stand then are split into batches of households (see
/// [`household_batches`]), and each batch runs the remaining steps in its
/// own engine instance, restored from those tables as from a checkpoint, on
/// up to `threads` threads. Every household draws from its own random
/// streams, which restart at each step, so a batched run makes the same
/// choices as one engine running every household (see the `chunked_run`
/// test), provided no person reads a household in another batch (see
/// [`persons_reading_another_batch`]); when one does, every household runs
/// in one batch. Trip matrices are summed batch by batch in batch order, and
/// tables are put back in ID order.
pub fn run_demand(
    ctx: &mut RunContext<'_>,
    skims: &SkimSet,
    data_dirs: &[PathBuf],
    iteration: usize,
    prices_out: &Path,
    keep_tables: bool,
) -> Result<DemandRun> {
    run_demand_named(
        ctx,
        skims,
        data_dirs,
        iteration,
        &format!("feedback iteration {iteration}"),
        prices_out,
        keep_tables,
        None,
    )
}

/// [`run_demand`] with a name for messages and an optional last step
/// (`through`, see [`run_demand_with`]). Step times are recorded under the
/// iteration number when `name` is a feedback iteration's, and under the
/// name otherwise.
#[allow(clippy::too_many_arguments)]
pub fn run_demand_named(
    ctx: &mut RunContext<'_>,
    skims: &SkimSet,
    data_dirs: &[PathBuf],
    iteration: usize,
    name: &str,
    prices_out: &Path,
    keep_tables: bool,
    through: Option<&str>,
) -> Result<DemandRun> {
    let stage = Stage::FeedbackLoop;
    let e = |m: tm_abm::Error| RunError::stage(stage, format!("{name}: {m}"));
    let pack_dir = ctx.opts.pack_dir.clone();
    let override_dirs = config_dirs(
        &pack_dir,
        &ctx.paths.configs_override(),
        ctx.adjusted_config.as_deref(),
        &crate::options::pack_options(ctx.opts),
    )?;
    let par = Parallel {
        threads: ctx.opts.threads,
        households_per_chunk: ctx.opts.feedback.households_per_chunk,
        choosers_per_chunk: ctx.opts.feedback.choosers_per_chunk,
    };
    let cancel = ctx.cancel.clone();
    let mut times: Vec<(String, f64)> = Vec::new();
    let own = format!("iteration {iteration}: ");
    let feedback = name == format!("feedback iteration {iteration}");
    let r = {
        let mut progress = |message: String, done: usize, total: usize| {
            let message = match message.strip_prefix(&own) {
                Some(rest) if !feedback => format!("{name}: {rest}"),
                _ => message,
            };
            ctx.step(message, done, total)
        };
        run_demand_with(
            skims,
            &pack_dir,
            &override_dirs,
            data_dirs,
            iteration,
            prices_out,
            keep_tables,
            par,
            through,
            &cancel,
            &mut progress,
            &mut times,
        )
    };
    for (s, t) in times {
        if feedback {
            ctx.time_step(Some(iteration), &s, t);
        } else {
            ctx.time_step(None, &format!("{name}: {s}"), t);
        }
    }
    ctx.check_cancel()?;
    r.map_err(|m| match m {
        DemandError::Engine(m) => e(m),
        DemandError::Other(m) => RunError::stage(stage, format!("{name}: {m}")),
    })
}

/// Why a demand run failed.
pub enum DemandError {
    Engine(tm_abm::Error),
    Other(String),
}

impl From<tm_abm::Error> for DemandError {
    fn from(e: tm_abm::Error) -> Self {
        DemandError::Engine(e)
    }
}

impl std::fmt::Display for DemandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DemandError::Engine(e) => write!(f, "{e}"),
            DemandError::Other(m) => write!(f, "{m}"),
        }
    }
}

/// What the steps run on every household together leave for the batches.
struct PopulationSteps {
    /// Every table as it stands after the split step.
    snapshot: Vec<Table>,
    /// The step the batches are restored after.
    split_step: String,
    /// What `work_from_home` did, when the model list has it.
    work_from_home: Option<crate::work_from_home::WorkFromHomeRecord>,
    shadow_pricing: Vec<ShadowPricingSummary>,
    empty: Vec<tm_abm::pipeline::EmptySegment>,
    skipped: Vec<i64>,
    /// `fraction_of_failed_choices_allowed`.
    allowed: f64,
    store: SkimStore,
    /// The steps the batches run.
    later: Vec<String>,
    /// Steps done, of `total`, for progress.
    done: usize,
    total: usize,
    /// Requested workers after the study-area limit.
    workers: usize,
}

/// Runs the steps through the last of [`SPLIT_STEPS`] on every household, with each
/// location choice pass split across worker engines, and writes the shadow
/// prices to `prices_out` when given.
#[allow(clippy::too_many_arguments)]
fn population_steps(
    skims: &(dyn tm_abm::los::SkimSource + Sync),
    pack_dir: &Path,
    override_dirs: &[PathBuf],
    data_dirs: &[PathBuf],
    iteration: usize,
    prices_out: Option<&Path>,
    par: Parallel,
    through: Option<&str>,
    cancel: &tm_data::CancelFlag,
    progress: &mut dyn FnMut(String, usize, usize),
    times: &mut Vec<(String, f64)>,
) -> std::result::Result<PopulationSteps, DemandError> {
    let other = DemandError::Other;
    let pack = Pack::open(pack_dir)?;
    let config = pack.config_with_overrides(override_dirs)?;
    let models = config
        .settings()
        .models()?
        .ok_or_else(|| other("the pack's settings list no models".into()))?;
    let last = through.unwrap_or(LAST_CHOICE_STEP);
    let end = models
        .iter()
        .position(|m| m == last)
        .ok_or_else(|| other(format!("the pack's model list has no {last}")))?;
    let steps: Vec<String> = models[..=end].to_vec();
    for s in &steps {
        if step_function(s).is_none() {
            return Err(other(format!("model step {s} is not implemented")));
        }
    }
    let split = split_index(&steps)
        .ok_or_else(|| other("the pack's model list has no workplace_location".into()))?;
    if split + 1 >= steps.len() {
        return Err(other(format!(
            "the demand run must go past {} to reach the household steps",
            steps[split]
        )));
    }
    let mut p = Pipeline::new(config, data_dirs)?;
    p.set_no_destination_for_empty_segments(true);
    let labels = p.time_periods().labels.clone();
    let t0 = Instant::now();
    let store = SkimStore::load(skims, &labels)?;
    let skim_bytes = store.len() as f64 * store.shape().0 as f64 * store.shape().1 as f64 * 4.0;
    p.set_skims(store.clone());
    times.push(("load_skims".into(), t0.elapsed().as_secs_f64()));
    let total = steps.len() + 1;
    let want = if par.threads == 0 {
        std::thread::available_parallelism()
            .map_or(1, |x| x.get())
            .min(AUTO_DEMAND_THREADS)
    } else {
        par.threads
    };
    let workers = want
        .min((DENSE_SKIM_BUDGET / skim_bytes.max(1.0)) as usize)
        .max(1);
    let simulation = p
        .config()
        .model_settings("shadow_pricing.yaml")
        .ok()
        .and_then(|m| m.opt_str("SHADOW_PRICE_METHOD").ok().flatten())
        .is_some_and(|m| m == "simulation");
    for (i, s) in steps[..=split].iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(other("cancelled".into()));
        }
        progress(format!("iteration {iteration}: {s}"), i, total);
        let t = Instant::now();
        let location = LOCATION_STEPS.iter().find(|(name, _)| name == s);
        match location {
            // The batched protocol runs at every thread count, even one, so
            // results never depend on the thread count. The simulation
            // method draws choosers between passes from this engine's
            // streams, so its passes run here, on one thread.
            Some((name, file)) if !simulation => {
                let lc = LocationCtx {
                    store: &store,
                    pack_dir,
                    override_dirs,
                    data_dirs,
                    workers,
                    choosers_per_chunk: par.choosers_per_chunk,
                };
                parallel_location_step(&mut p, name, file, &lc)?;
            }
            _ => p.run_model(s)?,
        }
        times.push((s.clone(), t.elapsed().as_secs_f64()));
    }

    // Shadow prices for the next iteration's warm start. Each file is
    // written beside its place and renamed, so a stopped run leaves the
    // earlier prices or the new ones, never a part.
    if let Some(prices_out) = prices_out {
        for (table, file) in [
            ("school_shadow_prices", "school_shadow_prices.csv"),
            ("workplace_shadow_prices", "workplace_shadow_prices.csv"),
        ] {
            if let Ok(t) = p.table(table) {
                std::fs::create_dir_all(prices_out)
                    .map_err(|er| other(format!("{}: {er}", prices_out.display())))?;
                let path = prices_out.join(file);
                let partial = crate::context::partial_path(&path);
                tm_abm::location::shadow_pricing::write_table_csv(t, &partial)?;
                // Finish the checkpoint before replacing the last usable prices.
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&partial)
                    .and_then(|f| f.sync_all())
                    .map_err(|er| other(format!("{}: {er}", partial.display())))?;
                std::fs::rename(&partial, &path)
                    .map_err(|er| other(format!("{}: {er}", path.display())))?;
            }
        }
    }
    let shadow_pricing = summarize_shadow_pricing(&p);
    let empty = p.empty_segments().to_vec();
    let skipped = p.skipped_household_ids();
    let allowed = p
        .setting("fraction_of_failed_choices_allowed")
        .and_then(|v| v.as_py_number())
        .unwrap_or(0.001);
    let snapshot: Vec<Table> = p
        .table_names()
        .iter()
        .map(|n| p.table(n).expect("listed").clone())
        .collect();
    let work_from_home = p
        .work_from_home_reports()
        .last()
        .map(crate::work_from_home::WorkFromHomeRecord::from_report);
    Ok(PopulationSteps {
        snapshot,
        split_step: steps[split].clone(),
        work_from_home,
        shadow_pricing,
        empty,
        skipped,
        allowed,
        store,
        later: steps[split + 1..].to_vec(),
        done: split + 1,
        total,
        workers,
    })
}

/// School and workplace location choice alone, as a demand run makes them:
/// the steps through the last of [`SPLIT_STEPS`], with the fit after every pass. For
/// comparing shadow pricing settings on a region's inputs without running
/// the household steps (see `examples/location_fit.rs`). The shadow prices
/// are written to `prices_out` when given.
#[allow(clippy::too_many_arguments)]
pub fn run_location_choice_with(
    skims: &(dyn tm_abm::los::SkimSource + Sync),
    pack_dir: &Path,
    override_dirs: &[PathBuf],
    data_dirs: &[PathBuf],
    prices_out: Option<&Path>,
    par: Parallel,
    cancel: &tm_data::CancelFlag,
    progress: &mut dyn FnMut(String, usize, usize),
    times: &mut Vec<(String, f64)>,
) -> std::result::Result<Vec<ShadowPricingSummary>, DemandError> {
    Ok(population_steps(
        skims,
        pack_dir,
        override_dirs,
        data_dirs,
        1,
        prices_out,
        par,
        None,
        cancel,
        progress,
        times,
    )?
    .shadow_pricing)
}

/// [`run_demand`] without the run context, for tests: progress goes to
/// `progress`, step times to `times`. `override_dirs` are read before the
/// pack's own configs, first to last. `through` names the last model step
/// to run (by default [`LAST_CHOICE_STEP`]); a run that stops before it
/// writes no trip matrices.
#[allow(clippy::too_many_arguments)]
pub fn run_demand_with(
    skims: &(dyn tm_abm::los::SkimSource + Sync),
    pack_dir: &Path,
    override_dirs: &[PathBuf],
    data_dirs: &[PathBuf],
    iteration: usize,
    prices_out: &Path,
    keep_tables: bool,
    par: Parallel,
    through: Option<&str>,
    cancel: &tm_data::CancelFlag,
    progress: &mut dyn FnMut(String, usize, usize),
    times: &mut Vec<(String, f64)>,
) -> std::result::Result<DemandRun, DemandError> {
    let other = DemandError::Other;
    let PopulationSteps {
        snapshot,
        split_step,
        work_from_home,
        shadow_pricing,
        empty: mut empty_all,
        mut skipped,
        allowed,
        store,
        later,
        done: steps_done,
        total,
        workers,
    } = population_steps(
        skims,
        pack_dir,
        override_dirs,
        data_dirs,
        iteration,
        Some(prices_out),
        par,
        through,
        cancel,
        progress,
        times,
    )?;
    let skipped_before_split = skipped.len();
    let matrices_wanted = through.is_none_or(|t| t == LAST_CHOICE_STEP);
    // The share of households a run may lose to failed choices
    // (`fraction_of_failed_choices_allowed`, default 0.001) applies to the
    // whole population, as in one engine: batch engines run with the limit
    // lifted and the share is tested after the batches are merged.
    let chunk_settings = prices_out.join("chunk_settings");
    crate::context::write_file(
        &chunk_settings.join("settings.yaml"),
        "inherit_settings: true\nfraction_of_failed_choices_allowed: 1.0\n",
    )
    .map_err(|er| other(er.to_string()))?;
    let mut batch_config_dirs: Vec<PathBuf> = vec![chunk_settings.clone()];
    batch_config_dirs.extend(override_dirs.iter().cloned());

    // Batches of households, by ID.
    let hh = snapshot
        .iter()
        .find(|t| t.name() == "households")
        .ok_or_else(|| other("no households table".into()))?;
    let mut ids = hh.index().to_vec();
    ids.sort_unstable();
    if ids.is_empty() {
        return Err(other("no households to simulate".into()));
    }
    let pp = snapshot
        .iter()
        .find(|t| t.name() == "persons")
        .ok_or_else(|| other("no persons table".into()))?;
    let hh_of = pp
        .column("household_id")
        .ok()
        .and_then(|c| c.to_i64())
        .ok_or_else(|| other("persons.household_id is missing".into()))?;
    let person_households: Vec<(i64, i64)> = pp
        .index()
        .iter()
        .copied()
        .zip(hh_of.iter().copied())
        .collect();
    let mut ranges = household_batches(ids.len(), par.households_per_chunk);
    let reading = persons_reading_another_batch(&ids, &ranges, &person_households);
    if reading > 0 {
        // One batch: the lookup then finds what a single engine finds.
        ranges = std::iter::once(0..ids.len()).collect();
    }
    let mut batching = Batching {
        batches: ranges.len(),
        smallest: ranges.iter().map(|r| r.len()).min().unwrap_or(0),
        largest: ranges.iter().map(|r| r.len()).max().unwrap_or(0),
        persons_reading_another_batch: reading,
        models_without_choosers: Vec::new(),
    };
    let chunks: Vec<&[i64]> = ranges.iter().map(|r| &ids[r.clone()]).collect();
    let persons_of: Vec<Vec<i64>> = {
        let mut out = vec![Vec::new(); chunks.len()];
        for (person, household) in &person_households {
            let rank = ids.partition_point(|x| x < household);
            let c = ranges.partition_point(|r| r.end <= rank);
            out[c.min(chunks.len() - 1)].push(*person);
        }
        for v in out.iter_mut() {
            v.sort_unstable();
        }
        out
    };
    let n_chunks = chunks.len();
    let mut lists: Vec<Vec<(usize, Vec<Table>)>> = Vec::new();
    let workers = workers.min(n_chunks).max(1);
    for _ in 0..workers {
        lists.push(Vec::new());
    }
    for (k, (c, ps)) in chunks.iter().zip(&persons_of).enumerate() {
        lists[k % workers].push((k, snapshot.iter().map(|t| chunk_of(t, c, ps)).collect()));
    }
    let hpc = batching.largest;
    drop(chunks);
    drop(snapshot);

    let t_par = Instant::now();
    let mut outs: Vec<Option<std::result::Result<Box<ChunkOut>, String>>> =
        (0..n_chunks).map(|_| None).collect();
    let (tx, rx) = std::sync::mpsc::channel::<Msg>();
    std::thread::scope(|sc| {
        for list in lists {
            let tx = tx.clone();
            let later = &later;
            let split_step = split_step.as_str();
            let batch_config_dirs = &batch_config_dirs;
            let store = &store;
            let cancel = cancel.clone();
            sc.spawn(move || {
                // Each worker opens its own configuration. Every pipeline
                // reads the same immutable matrix values for this iteration.
                let setup = Pack::open(pack_dir)
                    .and_then(|pack| pack.config_with_overrides(batch_config_dirs));
                let config = match setup {
                    Ok(s) => s,
                    Err(er) => {
                        for (k, _) in list {
                            let _ = tx.send(Msg::Done(k, Err(er.to_string())));
                        }
                        return;
                    }
                };
                for (k, tables) in list {
                    if cancel.is_cancelled() {
                        let _ = tx.send(Msg::Done(k, Err("cancelled".into())));
                        continue;
                    }
                    let r = run_chunk(
                        k,
                        tables,
                        store,
                        &config,
                        data_dirs,
                        split_step,
                        later,
                        &tx,
                        keep_tables,
                        matrices_wanted,
                    );
                    let _ = tx.send(Msg::Done(k, r.map(Box::new)));
                }
            });
        }
        drop(tx);
        let mut done = 0usize;
        for m in rx {
            match m {
                Msg::Step(0, s) => progress(
                    format!(
                        "iteration {iteration}: {s} ({n_chunks} {} of up to {hpc} households on {workers} {})",
                        if n_chunks == 1 { "batch" } else { "batches" },
                        if workers == 1 { "thread" } else { "threads" }
                    ),
                    steps_done,
                    total,
                ),
                Msg::Step(..) => {}
                Msg::Done(k, r) => {
                    done += 1;
                    outs[k] = Some(r);
                    if done == n_chunks || done.is_multiple_of(workers) {
                        progress(
                            format!(
                                "iteration {iteration}: {done} of {n_chunks} household batches finished"
                            ),
                            total - 1,
                            total,
                        );
                    }
                }
            }
        }
    });
    times.push((
        "steps_after_location_choice (wall clock)".into(),
        t_par.elapsed().as_secs_f64(),
    ));
    if cancel.is_cancelled() {
        return Err(other("cancelled".into()));
    }

    // Merge in batch order.
    let mut matrices: Option<TripMatrices> = None;
    let mut parts: Vec<Vec<Table>> = Vec::new();
    let mut step_cpu: Vec<(String, f64)> = Vec::new();
    let (mut households, mut persons) = (0usize, 0usize);
    for (k, o) in outs.into_iter().enumerate() {
        let o = o
            .ok_or_else(|| other(format!("household batch {k} did not finish")))?
            .map_err(|m| other(format!("household batch {k}: {m}")))?;
        households += o.households;
        persons += o.persons;
        skipped.extend(&o.skipped);
        empty_all.extend(o.empty.iter().cloned());
        for m in &o.without_choosers {
            match batching
                .models_without_choosers
                .iter_mut()
                .find(|x| &x.0 == m)
            {
                Some(x) => x.1 += 1,
                None => batching.models_without_choosers.push((m.clone(), 1)),
            }
        }
        for (s, t) in &o.times {
            match step_cpu.iter_mut().find(|x| &x.0 == s) {
                Some(x) => x.1 += t,
                None => step_cpu.push((s.clone(), *t)),
            }
        }
        match (&mut matrices, o.matrices) {
            (None, m) => matrices = m,
            (Some(m), Some(o)) => add_matrices(m, &o).map_err(other)?,
            (Some(_), None) => {
                return Err(other(format!("household batch {k} wrote no trip matrices")));
            }
        }
        if keep_tables {
            parts.push(o.tables);
        }
    }
    for (s, t) in step_cpu {
        times.push((format!("{s} (summed over batches)"), t));
    }
    if matrices_wanted && matrices.is_none() {
        return Err(other("no households to simulate".into()));
    }
    let mut empty: Vec<(String, String, usize)> = Vec::new();
    for s in &empty_all {
        let model = s.trace_label.split('.').next().unwrap_or("").to_string();
        match empty.iter_mut().find(|x| x.0 == model && x.1 == s.segment) {
            Some(x) => x.2 = s.choosers,
            None => empty.push((model, s.segment.clone(), s.choosers)),
        }
    }
    skipped.sort_unstable();
    skipped.dedup();
    let total_households = ids.len() + skipped_before_split;
    let fraction = skipped.len() as f64 / total_households.max(1) as f64;
    if fraction > allowed {
        return Err(other(format!(
            "Too many households skipped: {:.2}% ({} of {total_households}) exceeds the allowed threshold of {:.2}% (fraction_of_failed_choices_allowed)",
            fraction * 100.0,
            skipped.len(),
            allowed * 100.0
        )));
    }
    let tables = if keep_tables {
        let mut v = Vec::new();
        for name in RESULT_TABLES {
            let pieces: Vec<&Table> = parts
                .iter()
                .filter_map(|ts| ts.iter().find(|t| t.name() == name))
                .collect();
            if pieces.is_empty() {
                continue;
            }
            v.push(sorted_by_index(&concat_tables(&pieces).map_err(other)?));
        }
        Some(v)
    } else {
        None
    };
    Ok(DemandRun {
        matrices,
        work_from_home,
        shadow_pricing,
        empty_segments: empty,
        skipped_households: skipped.len(),
        tables,
        households,
        persons,
        batching,
    })
}

// The location steps run in parallel passes, and their settings files.
pub const LOCATION_STEPS: [(&str, &str); 2] = [
    ("school_location", "school_location.yaml"),
    ("workplace_location", "workplace_location.yaml"),
];

/// Choosers per chunk in a parallel location pass. Fixed, so chunk
/// boundaries never depend on the thread count.
pub const CHUNK_CHOOSERS: usize = 2_000;

struct LocationCtx<'a> {
    store: &'a SkimStore,
    pack_dir: &'a Path,
    override_dirs: &'a [PathBuf],
    data_dirs: &'a [PathBuf],
    workers: usize,
    choosers_per_chunk: usize,
}

enum Work {
    Pass {
        spc: Box<ShadowPriceCalculator>,
        iteration: usize,
        chunks: Vec<(usize, Table)>,
    },
    Stop,
}

type PassOut = std::result::Result<PassChoices, String>;

/// One pass's chunks, merged in chunk order.
fn merge_pass(got: Vec<PassChoices>) -> PassChoices {
    let mut out = PassChoices {
        choices: SegmentChoices::default(),
        skipped: Vec::new(),
        empty_segments: Vec::new(),
    };
    let (mut ls, mut mcls) = (Vec::new(), Vec::new());
    let (mut with_ls, mut with_mcls) = (false, false);
    for g in got {
        out.choices.chooser_ids.extend(&g.choices.chooser_ids);
        out.choices.choices.extend(&g.choices.choices);
        if let Some(v) = &g.choices.logsums {
            with_ls = true;
            ls.extend(v);
        }
        if let Some(v) = &g.choices.mode_choice_logsums {
            with_mcls = true;
            mcls.extend(v);
        }
        out.skipped.extend(g.skipped);
        // Each chunk records its own empty segments: one entry per segment,
        // with the choosers summed.
        for e in g.empty_segments {
            match out
                .empty_segments
                .iter_mut()
                .find(|x| x.segment == e.segment)
            {
                Some(x) => x.choosers += e.choosers,
                None => out.empty_segments.push(e),
            }
        }
    }
    out.choices.logsums = with_ls.then_some(ls);
    out.choices.mode_choice_logsums = with_mcls.then_some(mcls);
    out
}

/// A worker engine for a parallel location step: the tables as they stand
/// before the step, with the run's skims.
fn location_worker(
    lc: &LocationCtx<'_>,
    step: &str,
    tables: Vec<Table>,
) -> std::result::Result<Pipeline, String> {
    let e = |m: tm_abm::Error| m.to_string();
    let pack = Pack::open(lc.pack_dir).map_err(e)?;
    let config = pack.config_with_overrides(lc.override_dirs).map_err(e)?;
    let mut q = Pipeline::new(config, lc.data_dirs).map_err(e)?;
    q.set_no_destination_for_empty_segments(true);
    q.set_skims(lc.store.clone());
    q.restore_checkpoint(&format!("before_{step}"), tables)
        .map_err(e)?;
    Ok(q)
}

/// A location step with each shadow pricing pass split across worker
/// engines on threads. Every worker restores the tables as they stand
/// before the step, runs inside the same step (so random streams are keyed
/// alike), and handles the same chunks of choosers in every pass, so each
/// chooser draws from its own stream as in the serial step. The
/// coordinating engine keeps the shadow prices, the fit test, and the
/// tables (see `iterate_location_choice_with`).
fn parallel_location_step(
    p: &mut Pipeline,
    step: &str,
    file: &str,
    lc: &LocationCtx<'_>,
) -> std::result::Result<(), DemandError> {
    let snapshot: Vec<Table> = p
        .table_names()
        .iter()
        .map(|n| p.table(n).expect("listed").clone())
        .collect();
    let workers = lc.workers;
    std::thread::scope(|sc| {
        let (out_tx, out_rx) = std::sync::mpsc::channel::<(usize, PassOut)>();
        let mut work_tx = Vec::new();
        for _ in 0..workers {
            let (tx, rx) = std::sync::mpsc::channel::<Work>();
            work_tx.push(tx);
            let out_tx = out_tx.clone();
            let tables = snapshot.clone();
            sc.spawn(move || {
                // On a failure, answer every pass with the error so the
                // coordinator stops.
                let fail = |m: String| {
                    while let Ok(Work::Pass { chunks, .. }) = rx.recv() {
                        for (k, _) in chunks {
                            let _ = out_tx.send((k, Err(m.clone())));
                        }
                    }
                };
                let mut q = match location_worker(lc, step, tables) {
                    Ok(q) => q,
                    Err(m) => return fail(m),
                };
                let r = q.run_step(step, |q| {
                    while let Ok(Work::Pass {
                        spc,
                        iteration,
                        chunks,
                    }) = rx.recv()
                    {
                        for (k, choosers) in chunks {
                            let r = location_pass(q, file, step, &choosers, &spc, iteration)
                                .map_err(|m| m.to_string());
                            let _ = out_tx.send((k, r));
                        }
                    }
                    Ok(())
                });
                if let Err(m) = r {
                    fail(m.to_string());
                }
            });
        }
        drop(out_tx);
        let mut runner = |spc: &ShadowPriceCalculator,
                          choosers: &Table,
                          iteration: usize|
         -> tm_abm::Result<PassChoices> {
            let rows: Vec<usize> = (0..choosers.len()).collect();
            let chunks: Vec<&[usize]> = rows.chunks(lc.choosers_per_chunk.max(1)).collect();
            let mut per_worker: Vec<Vec<(usize, Table)>> =
                (0..workers).map(|_| Vec::new()).collect();
            for (k, c) in chunks.iter().enumerate() {
                per_worker[k % workers].push((k, choosers.take(c)));
            }
            for (w, list) in per_worker.into_iter().enumerate() {
                work_tx[w]
                    .send(Work::Pass {
                        spc: Box::new(spc.clone()),
                        iteration,
                        chunks: list,
                    })
                    .map_err(|_| tm_abm::Error::new("a location worker stopped"))?;
            }
            let mut got: Vec<Option<PassChoices>> = (0..chunks.len()).map(|_| None).collect();
            for _ in 0..chunks.len() {
                let (k, r) = out_rx
                    .recv()
                    .map_err(|_| tm_abm::Error::new("a location worker stopped"))?;
                got[k] = Some(r.map_err(tm_abm::Error::new)?);
            }
            Ok(merge_pass(got.into_iter().flatten().collect()))
        };
        let r = p.run_step(step, |p| {
            iterate_location_choice_with(p, file, step, Some(&mut runner))
        });
        for tx in &work_tx {
            let _ = tx.send(Work::Stop);
        }
        r.map_err(DemandError::Engine)
    })
}

/// One chunk: a fresh engine restored from the chunk's tables, the steps
/// after location choice, and the trip matrices.
#[allow(clippy::too_many_arguments)]
fn run_chunk(
    k: usize,
    tables: Vec<Table>,
    store: &SkimStore,
    config: &tm_abm::config::Config,
    data_dirs: &[PathBuf],
    split_step: &str,
    later: &[String],
    tx: &std::sync::mpsc::Sender<Msg>,
    keep_tables: bool,
    matrices_wanted: bool,
) -> std::result::Result<ChunkOut, String> {
    let e = |m: tm_abm::Error| m.to_string();
    let mut p = Pipeline::new(config.clone(), data_dirs).map_err(e)?;
    p.set_no_destination_for_empty_segments(true);
    // A batch can lack choosers for a model that the whole population has
    // (no worker, or only one-person households). ActivitySim stops there;
    // the batch skips the model, which leaves each household what a
    // full-population run gives it.
    p.set_skip_models_without_choosers(true);
    p.set_skims(store.clone());
    p.restore_checkpoint(split_step, tables).map_err(e)?;
    let mut times = Vec::new();
    for s in later {
        let _ = tx.send(Msg::Step(k, s.clone()));
        let t = Instant::now();
        p.run_model(s).map_err(|m| format!("{s}: {m}"))?;
        times.push((s.clone(), t.elapsed().as_secs_f64()));
    }
    let matrices = if matrices_wanted {
        let t = Instant::now();
        p.run_step(
            "write_trip_matrices",
            tm_abm::steps::trip_matrices::write_trip_matrices,
        )
        .map_err(e)?;
        times.push(("write_trip_matrices".to_string(), t.elapsed().as_secs_f64()));
        Some(
            p.trip_matrices()
                .ok_or("write_trip_matrices kept no matrices")?
                .as_ref()
                .clone(),
        )
    } else {
        None
    };
    let mut out_tables = Vec::new();
    if keep_tables {
        for name in RESULT_TABLES {
            if let Ok(t) = p.table(name) {
                out_tables.push(if name == "escort_bundles" {
                    crate::school_escorting::results_table(t)?
                } else {
                    t.clone()
                });
            }
        }
    }
    let mut without_choosers: Vec<String> = Vec::new();
    for m in p.models_without_choosers() {
        if !without_choosers.contains(m) {
            without_choosers.push(m.clone());
        }
    }
    Ok(ChunkOut {
        matrices,
        tables: out_tables,
        without_choosers,
        skipped: p.skipped_household_ids(),
        empty: p.empty_segments().to_vec(),
        times,
        households: p.table("households").map(|t| t.len()).unwrap_or(0),
        persons: p.table("persons").map(|t| t.len()).unwrap_or(0),
    })
}

/// The rows of a table that belong to a chunk: by household (index or
/// column), or by person for person-indexed tables without a household
/// column; other tables (land use, size tables) whole.
fn chunk_of(t: &Table, households: &[i64], persons: &[i64]) -> Table {
    let keep_by = |ids: &[i64], set: &[i64]| -> Vec<usize> {
        (0..ids.len())
            .filter(|&r| set.binary_search(&ids[r]).is_ok())
            .collect()
    };
    if t.index_name() == "household_id" {
        return t.take(&keep_by(t.index(), households));
    }
    if let Some(h) = t.column("household_id").ok().and_then(|c| c.to_i64()) {
        return t.take(&keep_by(&h, households));
    }
    if t.index_name() == "person_id" {
        return t.take(&keep_by(t.index(), persons));
    }
    t.clone()
}

/// Adds `b`'s matrices into `a`'s, cell by cell.
fn add_matrices(a: &mut TripMatrices, b: &TripMatrices) -> std::result::Result<(), String> {
    if a.files.len() != b.files.len() {
        return Err("chunks wrote different matrix files".into());
    }
    for (fa, fb) in a.files.iter_mut().zip(&b.files) {
        if fa.zones != fb.zones || fa.matrices.len() != fb.matrices.len() {
            return Err(format!("chunks wrote different {} matrices", fa.file_name));
        }
        for ((na, ma), (nb, mb)) in fa.matrices.iter_mut().zip(&fb.matrices) {
            if na != nb {
                return Err(format!("chunks wrote different matrix names: {na}, {nb}"));
            }
            for (x, y) in ma.iter_mut().zip(mb) {
                *x += y;
            }
        }
    }
    Ok(())
}

/// Stacks tables. A column whose type differs between pieces (an engine
/// column's type can depend on the data, as in pandas) becomes float64 when
/// every piece is numeric, otherwise text; a categorical column with
/// different categories becomes text. A column a piece lacks (a batch with
/// no stop on any tour has no `destination_logsum`, for one) is missing in
/// that piece's rows, as it would be had one engine run every household.
pub fn concat_tables(pieces: &[&Table]) -> std::result::Result<Table, String> {
    use tm_core::table::Column;
    let first = pieces[0];
    let mut index = Vec::new();
    for t in pieces {
        index.extend_from_slice(t.index());
    }
    let mut out = Table::new(first.name(), first.index_name(), index);
    // Every column of any piece, in order of first appearance.
    let mut names: Vec<String> = Vec::new();
    for t in pieces {
        for c in t.column_names() {
            if !names.contains(c) {
                names.push(c.clone());
            }
        }
    }
    for c in &names {
        let missing: Vec<Option<Column>> = pieces
            .iter()
            .map(|t| {
                t.column(c)
                    .is_err()
                    .then(|| Column::F64(vec![f64::NAN; t.len()]))
            })
            .collect();
        let cols: Vec<&Column> = pieces
            .iter()
            .zip(&missing)
            .map(|(t, m)| match m {
                Some(filler) => filler,
                None => t.column(c).expect("the piece has the column"),
            })
            .collect();
        let same_type = cols.iter().all(|x| x.dtype() == cols[0].dtype());
        let col = match cols[0] {
            Column::Cat {
                categories,
                ordered,
                ..
            } if same_type
                && cols
                    .iter()
                    .all(|x| matches!(x, Column::Cat { categories: k, .. } if k == categories)) =>
            {
                let mut codes = Vec::new();
                for x in &cols {
                    if let Column::Cat { codes: cc, .. } = x {
                        codes.extend_from_slice(cc);
                    }
                }
                Column::Cat {
                    codes,
                    categories: categories.clone(),
                    ordered: *ordered,
                }
            }
            Column::Cat { .. } => text_column(&cols),
            _ if same_type => stack_same(&cols),
            // Numbers of different widths stack as float64. A boolean
            // column stays text when a piece holds it as another type, so
            // its cells read True and False whatever the batches held.
            _ if cols.iter().all(|x| {
                x.to_f64().is_some() && !matches!(x, Column::Str(_) | Column::Bool(_))
            }) =>
            {
                Column::F64(
                    cols.iter()
                        .flat_map(|x| x.to_f64().expect("numeric"))
                        .collect(),
                )
            }
            _ => text_column(&cols),
        };
        out.set(c, col).map_err(|er| er.to_string())?;
    }
    Ok(out)
}

fn text_column(cols: &[&tm_core::table::Column]) -> tm_core::table::Column {
    tm_core::table::Column::Str(
        cols.iter()
            .flat_map(|x| (0..x.len()).map(move |r| Some(crate::tables::cell(x, r))))
            .collect(),
    )
}

fn stack_same(cols: &[&tm_core::table::Column]) -> tm_core::table::Column {
    use tm_core::table::Column;
    macro_rules! join {
        ($v:ident) => {{
            let mut out = Vec::new();
            for x in cols {
                if let Column::$v(v) = x {
                    out.extend(v.iter().cloned());
                }
            }
            Column::$v(out)
        }};
    }
    match cols[0] {
        Column::Bool(_) => join!(Bool),
        Column::I8(_) => join!(I8),
        Column::I16(_) => join!(I16),
        Column::I32(_) => join!(I32),
        Column::I64(_) => join!(I64),
        Column::U8(_) => join!(U8),
        Column::U16(_) => join!(U16),
        Column::U32(_) => join!(U32),
        Column::U64(_) => join!(U64),
        Column::F16(_) => join!(F16),
        Column::F32(_) => join!(F32),
        Column::F64(_) => join!(F64),
        Column::Str(_) => join!(Str),
        Column::Cat { .. } => text_column(cols),
    }
}

/// The table with rows in index order.
pub fn sorted_by_index(t: &Table) -> Table {
    let mut order: Vec<usize> = (0..t.len()).collect();
    order.sort_by_key(|&r| t.index()[r]);
    t.take(&order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_nest_and_repeat() {
        let ids: Vec<u64> = (1..=1000).collect();
        let a = sample_households(&ids, 0.25, 7);
        let b = sample_households(&ids, 0.5, 7);
        assert_eq!(a.len(), 250);
        assert_eq!(b.len(), 500);
        assert!(
            a.iter().all(|x| b.binary_search(x).is_ok()),
            "smaller samples nest"
        );
        assert_eq!(a, sample_households(&ids, 0.25, 7));
        assert_ne!(
            a,
            sample_households(&ids, 0.25, 8),
            "the seed reaches the sample"
        );
        assert_eq!(sample_households(&ids, 1.0, 7), ids);
    }

    #[test]
    fn concat_keeps_values_when_types_differ() {
        use tm_core::table::Column;
        let mut a = Table::new("t", "id", vec![3, 1]);
        a.set("x", Column::I64(vec![1, 2])).unwrap();
        a.set(
            "m",
            Column::Cat {
                codes: vec![0, 1],
                categories: vec!["A".into(), "B".into()],
                ordered: false,
            },
        )
        .unwrap();
        let mut b = Table::new("t", "id", vec![2]);
        b.set("x", Column::F64(vec![2.5])).unwrap();
        b.set(
            "m",
            Column::Cat {
                codes: vec![0],
                categories: vec!["C".into()],
                ordered: false,
            },
        )
        .unwrap();
        let t = sorted_by_index(&concat_tables(&[&a, &b]).unwrap());
        assert_eq!(t.index(), &[1, 2, 3]);
        assert_eq!(t.column("x").unwrap(), &Column::F64(vec![2.0, 2.5, 1.0]));
        assert_eq!(
            t.column("m").unwrap(),
            &Column::Str(vec![Some("B".into()), Some("C".into()), Some("A".into())])
        );
        // Same categories stay categorical.
        let c = concat_tables(&[&a, &a]).unwrap();
        assert!(matches!(c.column("m").unwrap(), Column::Cat { .. }));
        // A column one piece lacks is missing in that piece's rows.
        let mut d = Table::new("t", "id", vec![9]);
        d.set("x", Column::I64(vec![7])).unwrap();
        d.set("extra", Column::F64(vec![1.5])).unwrap();
        let t = concat_tables(&[&a, &d]).unwrap();
        assert_eq!(t.column_names(), &["x", "m", "extra"]);
        match t.column("extra").unwrap() {
            Column::F64(v) => {
                assert!(v[0].is_nan() && v[1].is_nan());
                assert_eq!(v[2], 1.5);
            }
            other => panic!("extra is {}", other.dtype()),
        }
        assert_eq!(
            t.column("m").unwrap(),
            &Column::Str(vec![
                Some("A".into()),
                Some("B".into()),
                Some(String::new())
            ])
        );
    }

    #[test]
    fn overrides_restate_the_input_tables() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1");
        let dir = std::env::temp_dir().join(format!("tm-run-ovr-{}", std::process::id()));
        let ctramp = ShadowPricing {
            method: ShadowMethod::Ctramp,
            passes: 10,
            warm_passes: Some(4),
        };
        write_overrides(&dir, &pack, 3, &ctramp, Some(0.25), false).unwrap();
        let s = std::fs::read_to_string(dir.join("settings.yaml")).unwrap();
        assert!(
            s.contains("      - num_workers\n      - sample_rate\n"),
            "{s}"
        );
        assert!(
            s.contains("      - TERMINAL\n      - access_dist_transit\n"),
            "{s}"
        );
        assert!(s.contains("rng_base_seed: 3\n"));
        assert!(!s.contains("recode_pipeline_columns: True"));
        // The engine reads it.
        let p = Pack::open(&pack).unwrap();
        let c = p.config_with_overrides(&[&dir]).unwrap();
        assert_eq!(c.settings().rng_base_seed().unwrap(), Some(3));
        assert_eq!(c.settings().households_sample_size().unwrap(), Some(0));
        assert!(c.settings().use_shadow_pricing().unwrap());
        let tl = c.settings().input_table_list().unwrap();
        assert_eq!(tl.len(), 3);
        // With the option folder after it, the model list has
        // work_from_home right after workplace_location, the target reaches
        // the step, and the batches start after it.
        let dirs = config_dirs(&pack, &dir, None, &[crate::work_from_home::OPTION]).unwrap();
        // The same folders as before telecommute frequency was an option.
        assert_eq!(
            dirs,
            [
                dir.clone(),
                p.option_dir(crate::work_from_home::OPTION).unwrap()
            ]
        );
        let c = p.config_with_overrides(&dirs).unwrap();
        let models = c.settings().models().unwrap().unwrap();
        let w = models
            .iter()
            .position(|m| m == "workplace_location")
            .unwrap();
        assert_eq!(models[w + 1], "work_from_home");
        assert_eq!(split_index(&models), Some(w + 1));
        let wfh = c.model_settings("work_from_home.yaml").unwrap();
        assert_eq!(
            wfh.get("WORK_FROM_HOME_TARGET_PERCENT")
                .and_then(|v| v.as_f64()),
            Some(0.25)
        );
        assert_eq!(
            wfh.get("WORK_FROM_HOME_ITERATIONS")
                .and_then(|v| v.as_i64()),
            Some(10)
        );
        assert_eq!(c.settings().rng_base_seed().unwrap(), Some(3));
        // Without a target the file is removed, and the option's own
        // settings stand (no target).
        write_overrides(&dir, &pack, 3, &ctramp, None, false).unwrap();
        assert!(!dir.join("work_from_home.yaml").exists());
        let c = p.config_with_overrides(&dirs).unwrap();
        let wfh = c.model_settings("work_from_home.yaml").unwrap();
        assert!(wfh.get("WORK_FROM_HOME_TARGET_PERCENT").is_none());
        // Without the option the batches start after workplace location.
        let plain: Vec<String> = ["school_location", "workplace_location", "cdap_simulate"]
            .map(String::from)
            .to_vec();
        assert_eq!(split_index(&plain), Some(1));
        // The shadow pricing settings reach the engine as written.
        let sp = c.model_settings("shadow_pricing.yaml").unwrap();
        assert!(
            sp.opt_str("SHADOW_PRICE_METHOD")
                .unwrap()
                .is_some_and(|m| m == "ctramp")
        );
        assert_eq!(sp.opt_i64("MAX_ITERATIONS").unwrap(), Some(10));
        assert_eq!(sp.opt_i64("MAX_ITERATIONS_SAVED").unwrap(), Some(4));
        // The simulation method reads no saved prices and names a target
        // column for every segment of both location models.
        let simulation = ShadowPricing {
            method: ShadowMethod::Simulation,
            passes: 8,
            warm_passes: Some(4),
        };
        let y = simulation.yaml(&p).unwrap();
        assert!(y.contains("SHADOW_PRICE_METHOD: simulation\n"), "{y}");
        assert!(y.contains("LOAD_SAVED_SHADOW_PRICES: False\n"), "{y}");
        assert!(!y.contains("MAX_ITERATIONS_SAVED"), "{y}");
        for line in [
            "  work_low: TOTEMP\n",
            "  work_veryhigh: TOTEMP\n",
            "  university: COLLFTE\n",
            "  highschool: HSENROLL\n",
            "  gradeschool: AGE0519\n",
        ] {
            assert!(y.contains(line), "{line} in {y}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_short_last_batch_joins_the_one_before_it() {
        // Nevada County's 43,439 households in batches of 1,174 once left a
        // last batch of one household, which stopped the run.
        let b = household_batches(43_439, 1_174);
        assert_eq!(b.len(), 37);
        assert_eq!(b.last().unwrap().clone(), 42_264..43_439);
        assert_eq!(b.iter().map(|r| r.len()).min(), Some(1_174));
        assert_eq!(b.iter().map(|r| r.len()).sum::<usize>(), 43_439);
        // Batches are whole, in order, with no gap.
        for w in b.windows(2) {
            assert_eq!(w[0].end, w[1].start);
        }
        // A last batch of half the size or more stands alone.
        assert_eq!(
            household_batches(5_000, 2_000),
            vec![0..2_000, 2_000..4_000, 4_000..5_000]
        );
        assert_eq!(
            household_batches(4_999, 2_000),
            vec![0..2_000, 2_000..4_999]
        );
        assert_eq!(
            household_batches(5_000, 1_666),
            vec![0..1_666, 1_666..3_332, 3_332..5_000]
        );
        // Fewer households than one batch: one batch.
        assert_eq!(household_batches(7, 2_000), vec![0..7]);
        assert!(household_batches(0, 2_000).is_empty());
    }

    #[test]
    fn a_person_id_that_is_a_household_id_in_another_batch_is_counted() {
        // Households 1 to 6 in batches of 3: {1, 2, 3} and {4, 5, 6}.
        let households = [1, 2, 3, 4, 5, 6];
        let batches = household_batches(6, 3);
        // Person 5 lives in household 2, so the donor's lookup by person ID
        // reads household 5, which is in the other batch. Person 3 lives in
        // household 1 and reads household 3, in its own batch. Person 9 is
        // no household's ID.
        let persons = [(5, 2), (3, 1), (9, 6), (4, 4)];
        assert_eq!(
            persons_reading_another_batch(&households, &batches, &persons),
            1
        );
        // In one batch nobody reads another batch.
        assert_eq!(
            persons_reading_another_batch(&households, std::slice::from_ref(&(0..6)), &persons),
            0
        );
        // Persons numbered above every household read no household.
        let above = [(7, 1), (8, 2), (9, 5), (10, 6)];
        assert_eq!(
            persons_reading_another_batch(&households, &batches, &above),
            0
        );
    }

    #[test]
    fn the_fit_is_measured_against_what_the_draws_leave() {
        // One segment, four zones with equal size terms, 400 choosers: the
        // target is 100 each, and one standard error is sqrt(100 x 0.75).
        let desired = vec![vec![5.0, 5.0, 5.0, 5.0]];
        let se = (100.0f64 * 0.75).sqrt();
        let near = vec![vec![
            100.0 + 2.0 * se - 1.0,
            100.0,
            100.0 - 2.0 * se + 1.0,
            100.0,
        ]];
        let f = location_fit(1, &desired, &near, None, None);
        assert_eq!((f.pairs, f.pairs_within_two_standard_errors), (4, 4));
        assert_eq!(f.choosers, 400.0);
        assert!((f.zone_percent_rmse_from_draws - se).abs() < 1e-9, "{f:?}");
        // A zone more than two standard errors off is outside, and so is
        // the zone that got its choosers.
        let far = vec![vec![130.0, 100.0, 70.0, 100.0]];
        let f = location_fit(2, &desired, &far, None, Some(12));
        assert_eq!((f.pairs, f.pairs_within_two_standard_errors), (4, 2));
        assert_eq!(f.share_within_two_standard_errors, 0.5);
        // RMSE: sqrt((30^2 + 0 + 30^2 + 0) / 4) over a mean of 100.
        assert!(
            (f.zone_percent_rmse - (450.0f64).sqrt()).abs() < 1e-9,
            "{f:?}"
        );
        assert_eq!(f.choosers_drawn_again, Some(12));
        // A zone with no size term is not a pair, and a yardstick sets the
        // zone targets: 200 choosers against jobs 3 to 1 is 150 and 50.
        let desired = vec![vec![1.0, 1.0, 0.0], vec![1.0, 1.0, 0.0]];
        let modeled = vec![vec![60.0, 40.0, 0.0], vec![60.0, 40.0, 0.0]];
        let f = location_fit(1, &desired, &modeled, Some(&[3.0, 1.0, 0.0]), None);
        assert_eq!(f.pairs, 4);
        assert_eq!(f.zones, 2);
        // Placed 120 and 80 against 150 and 50: RMSE 30 over a mean of 100.
        assert!((f.zone_percent_rmse - 30.0).abs() < 1e-9, "{f:?}");
    }
}

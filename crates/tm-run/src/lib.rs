//! One model run for a region of whole US counties, in named stages, and
//! the `travel-model` command line that drives it.
//!
//! [`run`] takes a region, a run folder, a data cache, and a seed, and runs
//! these stages in order ([`Stage`]):
//!
//! 1. **Fetch data** (`tm-data`): every public dataset the builders read,
//!    through the same gather steps the app's data screen uses.
//! 2. **Build zones** (`tm-zones`): one zone per census block group with
//!    land.
//! 3. **Synthesize the population** (`tm-synth`): households and persons
//!    for exactly those zones.
//! 4. **Build the land-use table** (`tm-zones`), with households and persons
//!    taken from the synthetic population so the table agrees with the
//!    people the model runs.
//! 5. **Build the networks** (`tm-roadnet`) from OpenStreetMap, with each
//!    link's area type from the zone it lies in.
//! 6. **Connect zones** to the car, walk, and bicycle networks.
//! 7. **Build skims**: free-flow road skims and schedule-based transit
//!    skims (`tm-transit`), assembled into the 826 matrices the donor model
//!    reads ([`skims`]).
//! 8. **Feedback loop** ([`feedback`]): the demand model (`tm-abm`), vehicle
//!    trips by period, traffic assignment (`tm-net` through `tm-roadnet`),
//!    averaged volumes, and new road skims, until volumes and skims settle
//!    or an iteration cap is reached. With
//!    [`RunOptions::adjust_constants`] (off by default) the loop runs with
//!    the borrowed constants, the constants are then adjusted to ACS and
//!    LODES targets against its final congested skims, and the loop runs
//!    again with them ([`adjust`]).
//! 9. **Write outputs** ([`outputs`]): the run folder a planner opens. Its
//!    first step after the link volumes is the reality check ([`check`]):
//!    the model beside public observed data, written to
//!    `reality_check.json` with a digest in `summary.json`.
//!
//! The run calls back with progress ([`RunEvent`]) and checks a cancel flag
//! between steps. It runs on the caller's thread, because the demand
//! engine's types are not `Send`; where it works in parallel (transit skims,
//! the five period assignments, and the demand model's chunks in
//! [`demand`]), each worker thread builds its own engine from plain data.
//! Each finished stage leaves its results in the run folder, so a cancelled
//! or failed run resumes from the last finished stage
//! ([`RunOptions::resume`]); inside the feedback loop it resumes from the
//! last finished iteration.
//!
//! Where the pieces meet, the run settles cases no piece saw alone:
//! [`regionbuild`] (zones, totals, area types, commuting across the edge,
//! reachability, connectors), [`skims`] (toll, carpool, and distance fills),
//! and [`seams`] (students with no school of their kind in the region).
//!
//! Same inputs, same seed, same version: same output files, at any thread
//! count. Files that record the clock or the machine (timings, cache paths,
//! which files were downloaded) are kept apart and marked in the manifest.

pub mod adjust;
pub mod assign;
pub mod check;
pub mod context;
pub mod counts;
pub mod data;
pub mod demand;
pub mod drive_access;
pub mod external;
pub mod feedback;
pub mod notice;
pub mod options;
pub mod outputs;
pub mod regionbuild;
pub mod replicates;
pub mod school_escorting;
pub mod seams;
pub mod skims;
pub mod tables;
pub mod transit;
pub mod vehicles;
pub mod work_from_home;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use context::RunContext;
pub use data::{DatasetPlan, county_search, plan_datasets};
pub use notice::{RunNotice, Severity};
pub use tm_data::CancelFlag;

/// The label written into every exported table and file the planner reads.
pub const MODEL_STATUS: &str =
    "uncalibrated (coefficients borrowed from MTC Travel Model One without local calibration)";

/// The program's version, written into every run.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The build's identity: 32 hexadecimal digits from the source code of every
/// crate the run is built from (see `build.rs`). The version number alone
/// does not change with the code, so the run key carries this too, and a
/// run folder is resumed only by the build that began it.
pub const BUILD_ID: &str = env!("TM_BUILD_ID");

/// The named stages of a run, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    FetchData,
    BuildZones,
    SynthesizePopulation,
    BuildLandUse,
    BuildNetworks,
    ConnectZones,
    BuildSkims,
    FeedbackLoop,
    WriteOutputs,
}

impl Stage {
    pub const ALL: [Stage; 9] = [
        Stage::FetchData,
        Stage::BuildZones,
        Stage::SynthesizePopulation,
        Stage::BuildLandUse,
        Stage::BuildNetworks,
        Stage::ConnectZones,
        Stage::BuildSkims,
        Stage::FeedbackLoop,
        Stage::WriteOutputs,
    ];

    /// Stable identifier, used in file names and notices.
    pub fn id(self) -> &'static str {
        match self {
            Stage::FetchData => "fetch-data",
            Stage::BuildZones => "build-zones",
            Stage::SynthesizePopulation => "synthesize-population",
            Stage::BuildLandUse => "build-land-use",
            Stage::BuildNetworks => "build-networks",
            Stage::ConnectZones => "connect-zones",
            Stage::BuildSkims => "build-skims",
            Stage::FeedbackLoop => "feedback-loop",
            Stage::WriteOutputs => "write-outputs",
        }
    }

    /// Plain-language title for a progress list.
    pub fn title(self) -> &'static str {
        match self {
            Stage::FetchData => "Fetch public data",
            Stage::BuildZones => "Build zones from census block groups",
            Stage::SynthesizePopulation => "Synthesize households and persons",
            Stage::BuildLandUse => "Build the land-use table",
            Stage::BuildNetworks => "Build road, walk, and bicycle networks",
            Stage::ConnectZones => "Connect zones to the networks",
            Stage::BuildSkims => "Build free-flow road skims and transit skims",
            Stage::FeedbackLoop => "Run the demand model and traffic assignment in a feedback loop",
            Stage::WriteOutputs => "Write the run folder",
        }
    }

    pub fn from_id(id: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|s| s.id() == id)
    }

    pub fn index(self) -> usize {
        Stage::ALL.iter().position(|s| *s == self).expect("listed")
    }
}

/// What a run reports as it goes. An iteration's record is the largest
/// variant by far; it is sent once per feedback iteration, so its size does
/// not matter, and boxing it would change the type callers match on.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RunEvent {
    /// A stage begins. `index` counts from 0 of `count`.
    StageStarted {
        stage: Stage,
        index: usize,
        count: usize,
    },
    /// A stage was finished by an earlier run and is read back.
    StageResumed { stage: Stage },
    /// Progress inside a stage: `done` of `total` steps, with a message.
    Progress {
        stage: Stage,
        message: String,
        done: usize,
        total: usize,
    },
    /// A stage ended.
    StageFinished { stage: Stage, seconds: f64 },
    /// A feedback iteration ended.
    Iteration(feedback::IterationRecord),
    /// A notice was raised.
    Notice(RunNotice),
}

/// Settings for the feedback loop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedbackOptions {
    /// Most iterations to run in all (demand model plus assignment each
    /// time): the warm-up iterations, then full-population ones. The default
    /// leaves room for one warm-up and three full-population iterations; the
    /// loop stops at the second or third when it has converged.
    pub max_iterations: usize,
    /// The loop stops after a full-population iteration whose assigned link
    /// volumes and road skim times both differ from the previous
    /// full-population iteration's by less than this percent (see
    /// [`feedback`]). Two full-population iterations are needed to test it.
    pub converge_percent: f64,
    /// Share of households simulated in each warm-up iteration, in order.
    /// Every later iteration, and always the last one allowed, simulates
    /// every household.
    pub sample_shares: Vec<f64>,
    /// Iteration cap for each period's traffic assignment.
    pub assignment_max_iterations: usize,
    /// Households per batch in the parallel demand steps (see
    /// [`demand::Parallel`] and [`demand::household_batches`]). Part of the
    /// run's settings: choices do not depend on it, but a logsum can differ
    /// in its last binary digit with the batch size.
    pub households_per_chunk: usize,
    /// Choosers per chunk in parallel location choice passes.
    pub choosers_per_chunk: usize,
}

impl Default for FeedbackOptions {
    fn default() -> Self {
        FeedbackOptions {
            max_iterations: 4,
            converge_percent: 2.0,
            sample_shares: vec![0.25],
            assignment_max_iterations: 200,
            households_per_chunk: demand::CHUNK_HOUSEHOLDS,
            choosers_per_chunk: demand::CHUNK_CHOOSERS,
        }
    }
}

/// Everything a run needs.
#[derive(Clone)]
pub struct RunOptions {
    /// Counties by five-digit FIPS code, for example `06057`.
    pub counties: Vec<String>,
    /// Region name; by default the county names from the Census Gazetteer.
    pub region_name: Option<String>,
    /// The run folder.
    pub out_dir: PathBuf,
    /// The public data cache, shared with the desktop app.
    pub cache_dir: PathBuf,
    /// The model pack folder (`packs/mtc-tm1`).
    pub pack_dir: PathBuf,
    /// Use only the cache; fail with the list of missing files otherwise.
    pub offline: bool,
    /// Base random seed for the population and the demand model.
    pub seed: u32,
    /// Worker threads for transit skims, traffic assignment, and the demand
    /// model; 0 picks automatically (every core for skims and assignment,
    /// up to [`demand::AUTO_DEMAND_THREADS`] for the demand model). Results
    /// do not depend on it.
    pub threads: usize,
    pub feedback: FeedbackOptions,
    /// Continue a run in `out_dir` from its last finished stage.
    pub resume: bool,
    /// Delete an earlier run in `out_dir` and start over.
    pub overwrite: bool,
    /// The planner has read and accepted the NCES Data Usage Agreement for
    /// the Private School Survey (statistical use only).
    pub accept_nces_data_usage_agreement: bool,
    /// Stop after this stage (for checks and tests).
    pub stop_after: Option<Stage>,
    /// Byte-level download progress, called on the run's thread.
    pub download_progress: Option<DownloadProgress>,
    /// Plan level 3: after the feedback loop with the borrowed
    /// coefficients, shift alternative-specific constants and workplace
    /// distance terms toward ACS and LODES targets, then run the loop again
    /// ([`adjust`]). Off by default: results stay borrowed and uncalibrated.
    pub adjust_constants: bool,
    /// The pack's telecommute frequency option (decision 135): each worker
    /// with a workplace chooses to telecommute 0, 1, 2 to 3, or 4 days a
    /// week, with MWCOG's coefficients, uncalibrated ([`options`]). Off by
    /// default.
    pub telecommute: bool,
    /// MTC Travel Model One's volume-delay curves by facility type instead
    /// of the BPR curve on every link (decision 138, [`options`]). Off by
    /// default.
    pub mtc_volume_delay: bool,
    /// Explicit error terms in every choice step (decision 144,
    /// [`options`]): each chooser draws a fixed random preference per
    /// alternative and takes the alternative with the highest total, and
    /// location sampling is Poisson, as in ActivitySim. Off by default.
    pub explicit_error_terms: bool,
    /// The pack's vehicles option (decision 153): each household vehicle
    /// gets a body type, age, and fuel type, each tour a vehicle, and mode
    /// choice prices driving at that vehicle's operating cost
    /// ([`vehicles`]). Borrowed from ActivitySim's MTC extended example,
    /// uncalibrated. Off by default; not allowed with `telecommute`.
    pub vehicles: bool,
    /// Model linked school trips by children and the adults who accompany
    /// them. Off by default. See [`school_escorting`] for the regional fix.
    pub school_escorting: bool,
}

/// File progress with a stable slot for each concurrent download.
pub type DownloadProgress = std::sync::Arc<dyn Fn(&tm_data::Progress<'_>) + Send + Sync>;

impl RunOptions {
    pub fn new(
        counties: Vec<String>,
        out_dir: PathBuf,
        cache_dir: PathBuf,
        pack_dir: PathBuf,
    ) -> Self {
        RunOptions {
            counties,
            region_name: None,
            out_dir,
            cache_dir,
            pack_dir,
            offline: false,
            seed: 1,
            threads: 0,
            feedback: FeedbackOptions::default(),
            resume: false,
            overwrite: false,
            accept_nces_data_usage_agreement: false,
            stop_after: None,
            download_progress: None,
            adjust_constants: false,
            telecommute: false,
            mtc_volume_delay: false,
            explicit_error_terms: false,
            vehicles: false,
            school_escorting: false,
        }
    }
}

/// Why a run stopped. Each kind has its own exit code for scripts.
#[derive(Clone, Debug, PartialEq)]
pub enum RunError {
    /// The request itself is wrong (a bad FIPS code, a folder in use).
    Usage(String),
    /// Public data could not be had: offline with files missing, or a
    /// download failed. `missing` lists the files.
    Data {
        message: String,
        missing: Vec<String>,
    },
    /// A builder or the model failed in a stage.
    Stage { stage: Stage, message: String },
    /// The caller cancelled.
    Cancelled { stage: Stage },
    /// Reading or writing a file failed.
    Io { path: String, message: String },
}

impl RunError {
    /// Exit code for the command line: 2 usage, 3 data, 4 stage failure,
    /// 5 cancelled, 6 file error.
    pub fn exit_code(&self) -> i32 {
        match self {
            RunError::Usage(_) => 2,
            RunError::Data { .. } => 3,
            RunError::Stage { .. } => 4,
            RunError::Cancelled { .. } => 5,
            RunError::Io { .. } => 6,
        }
    }

    pub fn stage(stage: Stage, message: impl std::fmt::Display) -> Self {
        RunError::Stage {
            stage,
            message: message.to_string(),
        }
    }

    pub fn io(path: &std::path::Path, e: impl std::fmt::Display) -> Self {
        RunError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        }
    }
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Usage(m) => write!(f, "{m}"),
            RunError::Data { message, missing } => {
                write!(f, "{message}")?;
                for m in missing.iter().take(20) {
                    write!(f, "\n  missing: {m}")?;
                }
                if missing.len() > 20 {
                    write!(f, "\n  and {} more", missing.len() - 20)?;
                }
                Ok(())
            }
            RunError::Stage { stage, message } => {
                write!(f, "stage \"{}\" failed: {message}", stage.title())
            }
            RunError::Cancelled { stage } => {
                write!(
                    f,
                    "cancelled during \"{}\"; rerun with --resume to continue",
                    stage.title()
                )
            }
            RunError::Io { path, message } => write!(f, "{path}: {message}"),
        }
    }
}

impl std::error::Error for RunError {}

pub type Result<T> = std::result::Result<T, RunError>;

/// What a finished run produced.
#[derive(Clone, Debug)]
pub struct RunReport {
    pub out_dir: PathBuf,
    /// SHA-256 over every file whose bytes must repeat for the same inputs
    /// and seed (see `manifest.json`).
    pub results_hash: Option<String>,
    /// The stage the run stopped after, when `stop_after` was set.
    pub stopped_after: Option<Stage>,
    pub notices: usize,
    /// The label every table and file of the run carries: [`MODEL_STATUS`],
    /// or the adjusted label when the run adjusted its constants.
    pub model_status: String,
}

/// Runs every stage for a region. See the crate documentation.
pub fn run(
    opts: &RunOptions,
    progress: &mut dyn FnMut(&RunEvent),
    cancel: &CancelFlag,
) -> Result<RunReport> {
    let mut ctx = RunContext::open(opts, progress, cancel)?;
    let mut state = regionbuild::RegionState::default();
    for stage in Stage::ALL {
        ctx.begin(stage)?;
        let resumed = ctx.is_done(stage);
        if resumed {
            ctx.emit(RunEvent::StageResumed { stage });
        }
        match stage {
            Stage::FetchData => data::fetch_stage(&mut ctx, &mut state, resumed)?,
            Stage::BuildZones => regionbuild::zones_stage(&mut ctx, &mut state, resumed)?,
            Stage::SynthesizePopulation => {
                regionbuild::population_stage(&mut ctx, &mut state, resumed)?
            }
            Stage::BuildLandUse => regionbuild::land_use_stage(&mut ctx, &mut state, resumed)?,
            Stage::BuildNetworks => regionbuild::network_stage(&mut ctx, &mut state, resumed)?,
            Stage::ConnectZones => regionbuild::connect_stage(&mut ctx, &mut state, resumed)?,
            Stage::BuildSkims => skims::skims_stage(&mut ctx, &mut state, resumed)?,
            Stage::FeedbackLoop => feedback::feedback_stage(&mut ctx, &mut state, resumed)?,
            Stage::WriteOutputs => outputs::outputs_stage(&mut ctx, &mut state)?,
        }
        ctx.finish(stage)?;
        if opts.stop_after == Some(stage) {
            return Ok(RunReport {
                out_dir: opts.out_dir.clone(),
                results_hash: None,
                stopped_after: Some(stage),
                notices: ctx.notices.len(),
                model_status: ctx.model_status.clone(),
            });
        }
    }
    state.results_hash = Some(outputs::write_manifest(&ctx)?);
    Ok(RunReport {
        out_dir: opts.out_dir.clone(),
        results_hash: state.results_hash.clone(),
        stopped_after: None,
        notices: ctx.notices.len(),
        model_status: ctx.model_status.clone(),
    })
}

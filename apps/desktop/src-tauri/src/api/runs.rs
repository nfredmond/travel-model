//! Screens 3 and 4: starting, watching, cancelling, and resuming a model
//! run, the list of runs, and reading a finished run folder for the results
//! screen.
//!
//! A run is `tm_run::run`, the same call the `travel-model` command line
//! makes. It runs on its own thread (the engine's types are not `Send`, so
//! everything it builds stays on that thread) as the app's one background
//! task, and reports through [`RunProgress`].
//!
//! Where runs live: `<app folder>/runs/<id>/` is the run folder, exactly as
//! `tm-run` writes it, and `<app folder>/runs/<id>.json` is the app's own
//! record of the run ([`RunRecord`]): the region's name, the seed, and how
//! the last attempt ended. The record sits beside the folder, not in it,
//! because `tm-run` starts only in an empty folder. A run folder made by the
//! command line is opened by its path and remembered in
//! `state/opened-runs.json`; the app only reads such a folder, except that a
//! saved map image goes into its `exports` folder.
//!
//! The results screen reads the run folder's own files and changes no
//! number: `summary.json`, `notices.json`, `provenance.json`, `run.json`,
//! `timings.json`, `reality_check.json` when the run has one,
//! `results/zone_summary.csv`, `results/external_stations.csv` when available,
//! and the GeoJSON files the maps draw.

mod stations;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tm_data::CancelFlag;
use tm_run::{FeedbackOptions, RunError, RunEvent, RunOptions, RunReport, Stage};

use super::{AppState, StepView, arg_str, lock, region_json, spawn_task};

/// The model run: `tm_run::run` in the app, a stand-in in tests.
pub type RunFn = Arc<
    dyn Fn(&RunOptions, &mut dyn FnMut(&RunEvent), &CancelFlag) -> tm_run::Result<RunReport>
        + Send
        + Sync,
>;

/// The seed a new run starts with unless the planner changes it.
pub const DEFAULT_SEED: u32 = 1;
/// The remembered run folders that the app did not make.
const OPENED_FILE: &str = "opened-runs.json";
/// Warnings kept for the run screen; the run folder keeps every notice.
const MAX_WARNINGS_SHOWN: usize = 200;
/// Missing files listed with a data failure.
const MAX_MISSING_SHOWN: usize = 50;
/// Largest map image accepted, in bytes.
const MAX_IMAGE_BYTES: usize = 24 * 1024 * 1024;

const NO_PACK: &str = "The model pack (packs/mtc-tm1) was not found beside the app, so a run cannot start. \
     Install the app again, or set TM_PACK_DIR to the pack folder.";

/// Where the typical times on the run screen come from.
pub const TIMES_SOURCE: &str = "Typical times are from this project's test runs on one computer on 2026-11-15, with \
     the public data already downloaded: Chittenden County, Vermont (81,244 households, counting each group \
     quarters resident as one) took 20 minutes 37 seconds, and Nevada County, California (43,453) took 15 minutes \
     26 seconds, of which 4 minutes 39 seconds fetched 83 MB of missing files. A larger region or a slower \
     computer takes longer.";

/// What each stage does and how long it has taken, in a planner's words.
/// The title of each stage comes from `tm_run::Stage::title`.
fn stage_text(stage: Stage) -> (&'static str, &'static str) {
    match stage {
        Stage::FetchData => (
            "Checks every public dataset for the region and downloads what is missing, unless you work offline.",
            "Under 1 minute when the data is already downloaded. A first download takes far longer: the \
             project's first download for a California county was about 2 GB and took about 47 minutes.",
        ),
        Stage::BuildZones => (
            "Makes one zone from each census block group that has land.",
            "A few seconds.",
        ),
        Stage::SynthesizePopulation => (
            "Draws households and persons that match American Community Survey totals for each zone.",
            "7 to 17 seconds in the two test runs.",
        ),
        Stage::BuildLandUse => (
            "Counts households, jobs, and school and college enrollment in each zone.",
            "5 to 13 seconds in the two test runs.",
        ),
        Stage::BuildNetworks => (
            "Builds the road, walk, and bicycle networks from OpenStreetMap, with speeds and capacities.",
            "7 to 13 seconds in the two test runs.",
        ),
        Stage::ConnectZones => (
            "Ties each zone to nearby roads and paths.",
            "A few seconds.",
        ),
        Stage::BuildSkims => (
            "Measures travel time and distance between every pair of zones by car and by transit.",
            "4 to 10 seconds in the two test runs.",
        ),
        Stage::FeedbackLoop => (
            "Runs the demand model (who travels, where, when, and how) and assigns the car trips to roads, then \
             repeats with the congested travel times until volumes and times settle.",
            "Most of the run. 19 minutes 28 seconds for Chittenden County and 9 minutes 52 seconds for Nevada \
             County, in three iterations each.",
        ),
        Stage::WriteOutputs => (
            "Writes the tables, the link volumes, and the summary to the run folder.",
            "Under 1 second.",
        ),
    }
}

/// A path as Windows programs show it. A folder named with forward slashes
/// in an environment variable would otherwise print with both kinds, and
/// File Explorer does not open such a path. The `\\?\` mark that Windows
/// puts before a resolved path (the app's resource folder comes that way)
/// is dropped, since it means nothing to a reader; a network path keeps it.
pub fn display_path(p: &Path) -> String {
    let s = p.display().to_string();
    if !cfg!(windows) {
        return s;
    }
    let s = s.replace('/', "\\");
    match s.strip_prefix("\\\\?\\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => s,
    }
}

/// Finds the model pack: `TM_PACK_DIR`; then `packs/mtc-tm1` in the app's
/// resource folder, where both installers and the build put it; then the
/// same folder beside the program or in a parent folder, which is where a
/// development build finds the repository's copy.
pub fn find_pack(resource_dir: Option<&Path>) -> Option<PathBuf> {
    let has_pack = |p: &Path| p.join("pack.json").is_file();
    if let Some(p) = std::env::var_os("TM_PACK_DIR").map(PathBuf::from) {
        return has_pack(&p).then_some(p);
    }
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Some(r) = resource_dir {
        let p = r.join("packs").join("mtc-tm1");
        if has_pack(&p) {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(d) = exe.parent()
    {
        starts.push(d.to_path_buf());
    }
    if let Ok(d) = std::env::current_dir() {
        starts.push(d);
    }
    for s in starts {
        let mut d = Some(s.as_path());
        while let Some(dir) = d {
            let p = dir.join("packs").join("mtc-tm1");
            if has_pack(&p) {
                return Some(p);
            }
            d = dir.parent();
        }
    }
    None
}

// ------------------------------------------------------------ progress

/// One stage on the run screen.
#[derive(Clone, Debug, Serialize)]
pub struct StageView {
    pub id: String,
    pub title: String,
    /// `waiting`, `running`, `done`, `kept` (finished by an earlier attempt
    /// and read back), `failed`, or `stopped`.
    pub state: String,
    pub seconds: Option<f64>,
    /// The latest progress message inside the stage, as the run wrote it.
    pub message: Option<String>,
    pub done: usize,
    pub total: usize,
    #[serde(skip)]
    kept: bool,
}

/// A file being downloaded in the first stage.
#[derive(Clone, Debug, Serialize)]
pub struct Download {
    pub label: String,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

pub type Downloads = std::collections::BTreeMap<usize, Download>;

/// File sizes and progress belong to the worker doing the download. The
/// final event clears that worker even when the file size was unknown.
pub(super) fn update_downloads(active: &mut Downloads, p: &tm_data::Progress<'_>) {
    if p.bytes_total == Some(p.bytes_done) {
        active.remove(&p.slot);
    } else {
        active.insert(
            p.slot,
            Download {
                label: p.label.to_string(),
                bytes_done: p.bytes_done,
                bytes_total: p.bytes_total,
            },
        );
    }
}

/// Why a run stopped and what the planner can do about it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunFailure {
    /// `usage`, `data`, `stage`, `cancelled`, `file`, or `internal`.
    pub kind: String,
    /// The stage it stopped in, when the run says.
    pub stage: Option<String>,
    /// The run's own error text.
    pub message: String,
    /// Files the run could not get, at most [`MAX_MISSING_SHOWN`].
    #[serde(default)]
    pub missing: Vec<String>,
    /// How many files were missing in all.
    #[serde(default)]
    pub missing_count: usize,
    /// What to do next, in plain words: whether trying again will help.
    pub advice: String,
    /// True when the data screen is where the problem is fixed.
    #[serde(default)]
    pub see_data_screen: bool,
}

/// The run started or resumed in this session, as the run screen reads it.
#[derive(Clone, Debug, Serialize)]
pub struct RunProgress {
    pub id: String,
    pub dir: String,
    pub region: Value,
    pub seed: u32,
    /// The planner asked for the constants to be adjusted to local data
    /// (`tm_run::adjust`).
    pub adjust_constants: bool,
    /// The planner turned on telecommute frequency (`tm_run::options`).
    pub telecommute: bool,
    /// The planner turned on MTC's volume-delay curves (`tm_run::options`).
    pub mtc_volume_delay: bool,
    /// The planner turned on explicit error terms (`tm_run::options`).
    pub explicit_error_terms: bool,
    /// The planner turned on household vehicles (`tm_run::vehicles`).
    pub vehicles: bool,
    /// The planner turned on linked school drop-offs and pickups.
    pub school_escorting: bool,
    pub single_worker: bool,
    /// True when this attempt continues an earlier one.
    pub resumed: bool,
    /// `running`, `done`, `failed`, or `cancelled`.
    pub state: String,
    pub started_utc: String,
    #[serde(skip)]
    started: Instant,
    /// Seconds this attempt has run; fixed when it ends.
    pub seconds: f64,
    /// Seconds earlier attempts of the same run took.
    pub earlier_seconds: f64,
    pub stages: Vec<StageView>,
    /// The stage running now.
    pub current: Option<String>,
    /// Feedback iterations finished so far, earlier attempts included.
    pub iterations: Vec<Value>,
    pub max_iterations: usize,
    pub converge_percent: f64,
    pub downloads: Downloads,
    pub notices: usize,
    pub warning_count: usize,
    /// The first [`MAX_WARNINGS_SHOWN`] warnings, each with its stage.
    pub warnings: Vec<Value>,
    pub failure: Option<RunFailure>,
    pub results_sha256: Option<String>,
}

fn iteration_view(r: &Value) -> Value {
    json!({
        "iteration": r["iteration"],
        "sample_share": r["sample_share"],
        "households_simulated": r["households_simulated"],
        "volume_change_percent": r["volume_change_percent"],
        "skim_change_percent": r["skim_change_percent"],
        "assignment": r["assignment"],
        "converged": r["converged"],
        "phase": r.get("phase"),
    })
}

/// Iterations an earlier attempt finished, from what the loop saved for
/// resume. The run reports only the iterations it runs now.
fn saved_iterations(dir: &Path) -> Vec<Value> {
    read_json(&dir.join("work").join("feedback").join("state.json"))
        .ok()
        .and_then(|v| v.get("iterations").and_then(Value::as_array).cloned())
        .map(|list| list.iter().map(iteration_view).collect())
        .unwrap_or_default()
}

impl RunProgress {
    fn new(record: &RunRecord, dir: &Path, resumed: bool, feedback: &FeedbackOptions) -> Self {
        RunProgress {
            id: record.id.clone(),
            dir: display_path(dir),
            region: json!({ "name": record.region_name, "counties": record.counties }),
            seed: record.seed,
            adjust_constants: record.adjust_constants,
            telecommute: record.telecommute,
            mtc_volume_delay: record.mtc_volume_delay,
            explicit_error_terms: record.explicit_error_terms,
            vehicles: record.vehicles,
            school_escorting: record.school_escorting,
            single_worker: record.single_worker,
            resumed,
            state: "running".into(),
            started_utc: tm_data::utc::now_rfc3339(),
            started: Instant::now(),
            seconds: 0.0,
            earlier_seconds: if resumed { record.seconds } else { 0.0 },
            stages: Stage::ALL
                .iter()
                .map(|s| StageView {
                    id: s.id().into(),
                    title: s.title().into(),
                    state: "waiting".into(),
                    seconds: None,
                    message: None,
                    done: 0,
                    total: 0,
                    kept: false,
                })
                .collect(),
            current: None,
            iterations: if resumed {
                saved_iterations(dir)
            } else {
                Vec::new()
            },
            max_iterations: feedback.max_iterations,
            converge_percent: feedback.converge_percent,
            downloads: Downloads::new(),
            notices: 0,
            warning_count: 0,
            warnings: Vec::new(),
            failure: None,
            results_sha256: None,
        }
    }

    /// Takes one event from the run. Returns the one-line status to show
    /// when the event changes it.
    fn apply(&mut self, e: &RunEvent) -> Option<String> {
        match e {
            RunEvent::StageStarted {
                stage,
                index,
                count,
            } => {
                self.current = Some(stage.id().into());
                self.downloads.clear();
                if let Some(s) = self.stages.get_mut(*index) {
                    s.state = "running".into();
                }
                Some(format!(
                    "Stage {} of {count}: {}.",
                    index + 1,
                    stage.title()
                ))
            }
            RunEvent::StageResumed { stage } => {
                self.stages[stage.index()].kept = true;
                None
            }
            RunEvent::Progress {
                stage,
                message,
                done,
                total,
            } => {
                let s = &mut self.stages[stage.index()];
                s.message = Some(message.clone());
                s.done = *done;
                s.total = *total;
                None
            }
            RunEvent::StageFinished { stage, seconds } => {
                let s = &mut self.stages[stage.index()];
                s.state = if s.kept { "kept" } else { "done" }.into();
                s.seconds = Some(*seconds);
                self.downloads.clear();
                None
            }
            RunEvent::Iteration(r) => {
                let k = r.iteration;
                self.iterations
                    .retain(|v| v["iteration"].as_u64() != Some(k as u64));
                self.iterations
                    .push(iteration_view(&serde_json::to_value(r).unwrap_or_default()));
                let stage = Stage::FeedbackLoop;
                Some(format!(
                    "Stage {} of {}: {}. Iteration {k} of at most {} has finished.",
                    stage.index() + 1,
                    Stage::ALL.len(),
                    stage.title(),
                    self.max_iterations
                ))
            }
            RunEvent::Notice(n) => {
                self.notices += 1;
                if n.severity == tm_run::Severity::Warning {
                    self.warning_count += 1;
                    if self.warnings.len() < MAX_WARNINGS_SHOWN {
                        self.warnings
                            .push(json!({ "stage": n.stage, "message": n.message }));
                    }
                }
                None
            }
        }
    }

    /// The progress as JSON, with the time so far while it runs.
    fn view(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if self.state == "running" {
            v["seconds"] = json!(self.started.elapsed().as_secs_f64());
        }
        v
    }
}

/// A span of time as a planner reads it: `20 minutes 37 seconds`.
pub fn duration_text(seconds: f64) -> String {
    if seconds < 0.95 {
        return "under 1 second".into();
    }
    let s = seconds.round() as u64;
    let unit = |n: u64, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let (h, m, sec) = (s / 3600, s / 60 % 60, s % 60);
    match (h, m) {
        (0, 0) => unit(sec, "second"),
        (0, _) => format!("{} {}", unit(m, "minute"), unit(sec, "second")),
        _ => format!("{} {}", unit(h, "hour"), unit(m, "minute")),
    }
}

/// Puts a run's error in a planner's terms: what stopped, and whether
/// trying again or going back to the data screen will help.
pub fn failure_of(e: &RunError, offline: bool) -> RunFailure {
    let blank = |kind: &str, message: String, advice: &str| RunFailure {
        kind: kind.into(),
        stage: None,
        message,
        missing: Vec::new(),
        missing_count: 0,
        advice: advice.into(),
        see_data_screen: false,
    };
    match e {
        RunError::Usage(m) => blank(
            "usage",
            m.clone(),
            "The run could not start as asked. Trying again without a change gives the same message. \
             Read the message for what to change; nothing was lost.",
        ),
        RunError::Data { message, missing } => RunFailure {
            missing: missing.iter().take(MAX_MISSING_SHOWN).cloned().collect(),
            missing_count: missing.len(),
            see_data_screen: true,
            stage: Some(Stage::FetchData.id().into()),
            ..blank(
                "data",
                message.clone(),
                if offline {
                    "You are working offline and the cache does not hold every file the run needs. On the data \
                     screen, turn off offline mode and download the missing files, or copy a cache folder from a \
                     computer that has them. Then select Resume here."
                } else {
                    "Public data could not be downloaded. Check the network connection and whether a firewall \
                     blocks the sites listed, then select Resume: files already downloaded are kept, and the run \
                     asks only for what is missing. The data screen shows each source and why a download failed."
                },
            )
        },
        RunError::Stage { stage, message } => RunFailure {
            stage: Some(stage.id().into()),
            ..blank(
                "stage",
                message.clone(),
                "The model stopped inside this stage. The same data and seed give the same answer, so \
                 selecting Resume will most likely stop at the same place. Keep the message: it says what \
                 failed. If it names a dataset, check that source on the data screen. Stages that finished \
                 are kept.",
            )
        },
        RunError::Cancelled { stage } => RunFailure {
            stage: Some(stage.id().into()),
            ..blank(
                "cancelled",
                format!("The run was stopped during \"{}\".", stage.title()),
                "Every stage that finished is kept, and inside the feedback loop every finished iteration is \
                 kept. Select Resume to continue from there.",
            )
        },
        RunError::Io { path, message } => blank(
            "file",
            format!("{path}: {message}"),
            "A file could not be read or written. Check that the disk has free space and that no other \
             program has the file open, then select Resume. Stages that finished are kept.",
        ),
    }
}

// ------------------------------------------------------------ records

/// The app's record of one run it started, kept beside the run folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct RunRecord {
    id: String,
    region_name: String,
    counties: Vec<String>,
    seed: u32,
    /// The planner had accepted the NCES agreement when the run began. A
    /// resumed run must keep the choice the run began with.
    include_private_schools: bool,
    /// The planner asked for the constants to be adjusted to local data; a
    /// resumed run keeps the choice. Absent in the record of a run with
    /// borrowed coefficients alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    adjust_constants: bool,
    /// The planner turned on telecommute frequency; a resumed run keeps the
    /// choice. Absent when off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    telecommute: bool,
    /// The planner turned on MTC's volume-delay curves; a resumed run keeps
    /// the choice. Absent when off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    mtc_volume_delay: bool,
    /// The planner turned on explicit error terms; a resumed run keeps the
    /// choice. Absent when off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    explicit_error_terms: bool,
    /// The planner turned on household vehicles; a resumed run keeps the
    /// choice. Absent when off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    vehicles: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    school_escorting: bool,
    /// The worker limit can change between attempts without changing results.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    single_worker: bool,
    created_utc: String,
    /// How the last attempt ended: `running`, `done`, `failed`, or
    /// `cancelled`. `running` with no run in progress means the app closed
    /// or the computer stopped while it ran.
    state: String,
    #[serde(default)]
    ended_utc: Option<String>,
    /// Seconds the run has taken over every attempt.
    #[serde(default)]
    seconds: f64,
    #[serde(default)]
    failure: Option<RunFailure>,
}

fn record_path(runs_dir: &Path, id: &str) -> PathBuf {
    runs_dir.join(format!("{id}.json"))
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text =
        std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", display_path(path)))?;
    serde_json::from_slice(&text)
        .map_err(|e| format!("{} is not valid JSON: {e}", display_path(path)))
}

fn write_record(runs_dir: &Path, r: &RunRecord) -> Result<(), String> {
    let text = serde_json::to_string_pretty(r).map_err(|e| e.to_string())?;
    tm_run::context::write_file(&record_path(runs_dir, &r.id), text)
        .map_err(|e| format!("cannot write {e}"))
}

fn read_record(runs_dir: &Path, id: &str) -> Option<RunRecord> {
    if !valid_id(id) {
        return None;
    }
    let text = std::fs::read_to_string(record_path(runs_dir, id)).ok()?;
    let record: RunRecord = serde_json::from_str(&text).ok()?;
    (record.id == id).then_some(record)
}

/// A run ID is a folder name the app made: lowercase letters, digits, and
/// hyphens. Anything else (a path, for one) is refused.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `Chittenden County, VT` at `2026-11-15T21:30:45Z` becomes
/// `chittenden-county-vt-20261115-213045`; a number is added if that folder
/// or record exists.
fn new_run_id(runs_dir: &Path, region_name: &str, now_rfc3339: &str) -> String {
    let mut slug = String::new();
    for c in region_name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "region" } else { slug };
    let base = format!("{slug}-{}", file_stamp(now_rfc3339));
    let taken = |id: &str| runs_dir.join(id).exists() || record_path(runs_dir, id).exists();
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken(id))
        .expect("some number is free")
}

/// `2026-11-15T21:30:45Z` as `20261115-213045`, for a file name.
fn file_stamp(rfc3339: &str) -> String {
    let digits: String = rfc3339.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 14 {
        format!("{}-{}", &digits[..8], &digits[8..14])
    } else {
        digits
    }
}

// ------------------------------------------------------------ run options

/// The run options the run screen offers, each with its id (the key
/// `run_start` takes), a short label, and the planner's text from
/// `tm_run::options`. Every one is off unless the planner turns it on.
pub fn run_option_texts() -> Value {
    json!([
        {
            "id": "telecommute",
            "label": "Model telecommuting (optional)",
            "short": "telecommute frequency on",
            "text": tm_run::options::TELECOMMUTE_TEXT,
        },
        {
            "id": "mtc_volume_delay",
            "label": "Use MTC's volume-delay curves (optional)",
            "short": "MTC volume-delay curves",
            "text": tm_run::options::MTC_CURVES_TEXT,
        },
        {
            "id": "explicit_error_terms",
            "label": "Use explicit error terms (optional)",
            "short": "explicit error terms",
            "text": tm_run::options::EXPLICIT_ERROR_TERMS_TEXT,
        },
        {
            "id": "vehicles",
            "label": "Model household vehicles and fuel types (optional)",
            "short": "household vehicles",
            "text": tm_run::vehicles::TEXT,
        },
        {
            "id": "school_escorting",
            "label": "Model school drop-offs and pickups",
            "short": "school escorting",
            "text": tm_run::school_escorting::TEXT,
        },
    ])
}

/// The options a run used, from its `run.json`: the ids and short labels
/// of [`run_option_texts`], in that order, and an empty list for a run
/// with every option off.
pub fn options_used(run: &Value) -> Value {
    let used = tm_run::options::used_in(run);
    let on = [
        used.telecommute,
        used.mtc_volume_delay,
        used.explicit_error_terms,
        used.vehicles,
        used.school_escorting,
    ];
    let texts = run_option_texts();
    let list: Vec<Value> = texts
        .as_array()
        .map(|a| {
            a.iter()
                .zip(on)
                .filter(|(_, on)| *on)
                .map(|(t, _)| json!({ "id": t["id"], "label": t["short"], "text": t["text"] }))
                .collect()
        })
        .unwrap_or_default();
    Value::Array(list)
}

// ------------------------------------------------------------ run folders

/// What a folder holds, read from its own files.
struct Folder {
    /// `run.json`, when this program wrote it.
    run: Option<Value>,
    /// The run wrote its summary and its manifest, the last file of a run.
    finished: bool,
    /// Stages with a finished marker for this run.
    stages_done: Vec<String>,
}

fn read_folder(dir: &Path) -> Folder {
    let run = read_json(&dir.join("run.json"))
        .ok()
        .filter(|v| v.get("program").and_then(Value::as_str) == Some("travel-model"));
    let key = run
        .as_ref()
        .and_then(|r| r.get("run_key"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let stages_done = Stage::ALL
        .iter()
        .filter(|s| {
            let marker = dir
                .join("work")
                .join("done")
                .join(format!("{}.json", s.id()));
            read_json(&marker).ok().is_some_and(|m| {
                key.is_some()
                    && m.get("run_key").and_then(Value::as_str) == key.as_deref()
                    && m.get("stage").and_then(Value::as_str) == Some(s.id())
            })
        })
        .map(|s| s.id().to_string())
        .collect();
    Folder {
        finished: run.is_some()
            && dir.join("summary.json").is_file()
            && dir.join("manifest.json").is_file(),
        run,
        stages_done,
    }
}

/// When a file was last written, as an RFC 3339 time.
fn modified_utc(path: &Path) -> Option<String> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(tm_data::utc::format_rfc3339(secs as i64))
}

/// A path the planner typed or pasted. File Explorer's "Copy as path" puts
/// the path in double quotes, so they are dropped.
fn typed_path(text: &str) -> PathBuf {
    PathBuf::from(text.trim().trim_matches('"').trim())
}

/// Splits CSV text into rows of fields, with quoted fields and doubled
/// quotes as RFC 4180 writes them.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Decodes standard base64 (RFC 4648, with or without padding). The map
/// image arrives this way from the page.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut padded = false;
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                padded = true;
                continue;
            }
            b'\r' | b'\n' => continue,
            _ => return Err("the image data is not base64".into()),
        };
        if padded {
            return Err("the image data has characters after its padding".into());
        }
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if bits >= 6 || acc != 0 {
        return Err("the image data is cut short".into());
    }
    Ok(out)
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// Opens a folder in File Explorer. Tests record the folder instead.
fn show_in_file_manager(dir: &Path) -> Result<(), String> {
    #[cfg(test)]
    {
        tests::SHOWN.with(|s| s.borrow_mut().push(dir.to_path_buf()));
        Ok(())
    }
    #[cfg(all(not(test), windows))]
    {
        // explorer.exe exits with code 1 even when it opens the folder, so
        // only a failure to start it is an error.
        std::process::Command::new("explorer.exe")
            .arg(display_path(dir))
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("File Explorer could not be started: {e}"))
    }
    #[cfg(all(not(test), not(windows)))]
    {
        Err(format!(
            "This build cannot open a file manager. The folder is {}.",
            display_path(dir)
        ))
    }
}

// ------------------------------------------------------------ commands

impl AppState {
    /// Runs a run or results command; `None` when `cmd` is not one.
    pub(super) fn run_command(&self, cmd: &str, args: &Value) -> Option<Result<Value, String>> {
        Some(match cmd {
            "run_status" => Ok(self.run_status()),
            "run_start" => self.run_start(args),
            "run_resume" => self.run_resume(args),
            "runs_list" => Ok(self.runs_list()),
            "run_open" => self.run_open(args),
            "run_forget" => self.run_forget(args),
            "run_results" => self.run_results(args),
            "counts_prepare" => self.counts_prepare(args),
            "run_counts" => self.run_counts(args, false),
            "run_export_counts" => self.run_counts(args, true),
            "run_pairs" => self.run_pairs(args, false),
            "run_export_pairs" => self.run_pairs(args, true),
            "run_geojson" => self.run_geojson(args),
            "run_show_folder" => self.run_show_folder(args),
            "run_export_image" => self.run_export_image(args),
            _ => return None,
        })
    }

    fn runner(&self) -> RunFn {
        #[cfg(test)]
        if let Some(f) = lock(&self.test_runner).as_ref() {
            return f.clone();
        }
        Arc::new(tm_run::run)
    }

    /// The run in this session and what the run screen needs around it.
    fn run_status(&self) -> Value {
        let region = self.saved_region();
        let (job, progress, preview) = {
            let i = lock(&self.inner);
            let preview = i.size_preview(region.as_ref());
            (
                i.job.as_ref().map(|j| lock(&j.view).clone()),
                i.run.clone(),
                preview,
            )
        };
        let run = progress.map(|p| lock(&p).view());
        let settings = self.settings();
        let stages: Vec<Value> = Stage::ALL
            .iter()
            .map(|s| {
                let (does, typical) = stage_text(*s);
                json!({ "id": s.id(), "title": s.title(), "does": does, "typical": typical })
            })
            .collect();
        json!({
            "job": job,
            "run": run,
            "region": region.as_ref().map(region_json),
            "zone_preview": preview,
            "offline": settings.offline,
            "include_private_schools": settings.accept_nces_data_usage_agreement,
            "pack_found": self.paths.pack_dir.is_some(),
            "pack_dir": self.paths.pack_dir.as_deref().map(display_path),
            "runs_dir": display_path(&self.paths.runs_dir),
            "cache_dir": display_path(&self.paths.cache_dir),
            "default_seed": DEFAULT_SEED,
            "max_seed": u32::MAX,
            "stages": stages,
            "times_source": TIMES_SOURCE,
            "model_status": tm_run::MODEL_STATUS,
            "adjusted_status_example": tm_run::adjust::label(&["[ACS tables and LODES, with their years]".to_string()]),
            "run_options": run_option_texts(),
        })
    }

    /// Starts a new run of the saved region in a new folder.
    fn run_start(&self, args: &Value) -> Result<Value, String> {
        let region = self
            .saved_region()
            .ok_or("Choose a region on the first screen before starting a run.")?;
        let seed = match args.get("seed") {
            None | Some(Value::Null) => DEFAULT_SEED,
            Some(v) => v
                .as_u64()
                .and_then(|s| u32::try_from(s).ok())
                .ok_or("The seed must be a whole number from 0 to 4,294,967,295.")?,
        };
        let choice = |key: &str, what: &str| -> Result<bool, String> {
            match args.get(key) {
                None | Some(Value::Null) => Ok(false),
                Some(v) => v
                    .as_bool()
                    .ok_or(format!("The choice to {what} must be true or false.")),
            }
        };
        let adjust_constants = choice("adjust_constants", "adjust constants")?;
        let telecommute = choice("telecommute", "model telecommuting")?;
        let mtc_volume_delay = choice("mtc_volume_delay", "use MTC's volume-delay curves")?;
        let explicit_error_terms = choice("explicit_error_terms", "use explicit error terms")?;
        let vehicles = choice("vehicles", "model household vehicles")?;
        let school_escorting = choice("school_escorting", "model school drop-offs and pickups")?;
        if let Some(why) =
            tm_run::options::incompatible_options(telecommute, vehicles, school_escorting)
        {
            return Err(why.into());
        }
        let now = tm_data::utc::now_rfc3339();
        let record = RunRecord {
            id: new_run_id(&self.paths.runs_dir, &region.name, &now),
            region_name: region.name.clone(),
            counties: region.counties().map(|c| c.geoid()).collect(),
            seed,
            include_private_schools: self.settings().accept_nces_data_usage_agreement,
            adjust_constants,
            telecommute,
            mtc_volume_delay,
            explicit_error_terms,
            vehicles,
            school_escorting,
            single_worker: choice("single_worker", "use one model worker")?,
            created_utc: now,
            state: "running".into(),
            ended_utc: None,
            seconds: 0.0,
            failure: None,
        };
        self.launch(record, false)
    }

    /// Continues a run the app started, from its last finished stage.
    fn run_resume(&self, args: &Value) -> Result<Value, String> {
        let id = arg_str(args, "id")?;
        if !valid_id(id) {
            return Err(format!("{id:?} is not a run of this app"));
        }
        let mut record = read_record(&self.paths.runs_dir, id).ok_or_else(|| {
            format!(
                "The app has no record of a run named {id}, so it cannot continue it. Start a new run."
            )
        })?;
        let dir = self.paths.runs_dir.join(id);
        let folder = read_folder(&dir);
        if folder.finished {
            return Err("This run has finished. Open its results instead.".into());
        }
        if let Some(note) = cannot_resume(&folder) {
            return Err(note);
        }
        if let Some(value) = args.get("single_worker") {
            record.single_worker = value
                .as_bool()
                .ok_or("A single worker setting must be true or false.")?;
        }
        self.launch(record, true)
    }

    fn launch(&self, mut record: RunRecord, resume: bool) -> Result<Value, String> {
        let pack = self.paths.pack_dir.clone().ok_or(NO_PACK)?;
        let runs_dir = self.paths.runs_dir.clone();
        let dir = runs_dir.join(&record.id);
        let offline = self.settings().offline;
        let mut opts = RunOptions::new(
            record.counties.clone(),
            dir.clone(),
            self.paths.cache_dir.clone(),
            pack,
        );
        opts.region_name = Some(record.region_name.clone());
        opts.seed = record.seed;
        if record.single_worker {
            opts.threads = 1;
        }
        opts.offline = offline;
        opts.resume = resume;
        opts.accept_nces_data_usage_agreement = record.include_private_schools;
        opts.adjust_constants = record.adjust_constants;
        opts.telecommute = record.telecommute;
        opts.mtc_volume_delay = record.mtc_volume_delay;
        opts.explicit_error_terms = record.explicit_error_terms;
        opts.vehicles = record.vehicles;
        opts.school_escorting = record.school_escorting;
        let progress = RunProgress::new(&record, &dir, resume, &opts.feedback);
        let steps: Vec<StepView> = progress
            .stages
            .iter()
            .map(|s| StepView {
                id: s.id.clone(),
                title: s.title.clone(),
                state: s.state.clone(),
            })
            .collect();
        record.state = "running".into();
        record.ended_utc = None;
        record.failure = None;
        let (view, cancel) = self.begin_job(
            "run",
            steps,
            Some(progress.region.clone()),
            if resume {
                "Continuing the run."
            } else {
                "Starting the run."
            },
            || write_record(&runs_dir, &record),
        )?;
        let progress = Arc::new(Mutex::new(progress));
        lock(&self.inner).run = Some(progress.clone());
        let p2 = progress.clone();
        opts.download_progress = Some(Arc::new(move |p| {
            update_downloads(&mut lock(&p2).downloads, p);
        }));
        let runner = self.runner();
        let closing = self.closing.clone();
        let task_view = view.clone();
        spawn_task(view, Arc::default(), move || {
            let view = task_view;
            let started = Instant::now();
            let mut on_event = |e: &RunEvent| {
                // The progress lock is released before the job's view is
                // taken, so a status request never waits on both.
                let (line, states) = {
                    let mut p = lock(&progress);
                    let line = p.apply(e);
                    let states: Vec<String> = p.stages.iter().map(|s| s.state.clone()).collect();
                    (line, states)
                };
                let mut v = lock(&view);
                if let Some(line) = line {
                    v.message = line;
                }
                for (step, state) in v.steps.iter_mut().zip(states) {
                    step.state = state;
                }
            };
            // A panic in the run is caught here, not only by the task, so
            // the run's record and progress say how it ended.
            let outcome = catch_unwind(AssertUnwindSafe(|| runner(&opts, &mut on_event, &cancel)));
            let seconds = started.elapsed().as_secs_f64();
            let (state, failure, message, hash) = match outcome {
                Ok(Ok(report)) => (
                    "done",
                    None,
                    format!(
                        "The run finished in {}.",
                        duration_text(record.seconds + seconds)
                    ),
                    report.results_hash,
                ),
                Ok(Err(e)) => {
                    let f = failure_of(&e, offline);
                    let (state, message) = if f.kind == "cancelled" {
                        ("cancelled", format!("{} Finished stages are kept.", f.message))
                    } else {
                        ("failed", "The run stopped before it finished.".to_string())
                    };
                    (state, Some(f), message, None)
                }
                Err(p) => (
                    "failed",
                    Some(RunFailure {
                        kind: "internal".into(),
                        stage: None,
                        message: match crate::server::panic_text(&*p) {
                            Some(t) => format!("Internal error: {t}"),
                            None => "Internal error with no message.".into(),
                        },
                        missing: Vec::new(),
                        missing_count: 0,
                        advice: "The app hit an error inside the model. Stages that finished are kept. Select \
                                 Resume to try once more; if it stops at the same place, report the message."
                            .into(),
                        see_data_screen: false,
                    }),
                    "The run stopped because of an error inside the app.".to_string(),
                    None,
                ),
            };
            {
                let mut p = lock(&progress);
                p.state = state.into();
                p.seconds = seconds;
                p.downloads.clear();
                p.results_sha256 = hash;
                // A failure names its stage; otherwise it is the one running.
                let stage = failure
                    .as_ref()
                    .and_then(|f| f.stage.clone())
                    .or(p.current.clone());
                if state != "done" {
                    let ended = if state == "cancelled" {
                        "stopped"
                    } else {
                        "failed"
                    };
                    for s in p.stages.iter_mut() {
                        if s.state == "running"
                            || (Some(&s.id) == stage.as_ref() && s.state == "waiting")
                        {
                            s.state = ended.into();
                        }
                    }
                }
                p.failure = failure.clone();
            }
            // A run stopped because the app is closing keeps the record
            // `running`, which the next start reports as interrupted.
            let interrupted = state == "cancelled" && closing.load(Ordering::SeqCst);
            record.seconds += seconds;
            if !interrupted {
                record.state = state.into();
                record.ended_utc = Some(tm_data::utc::now_rfc3339());
                record.failure = failure.clone();
            }
            // A run that failed before it wrote anything leaves nothing to
            // continue or to open, so its record and empty folder go.
            let nothing_saved = state != "done" && read_folder(&dir).run.is_none();
            if nothing_saved {
                let _ = std::fs::remove_file(record_path(&runs_dir, &record.id));
                let _ = std::fs::remove_dir(&dir);
            } else {
                let _ = write_record(&runs_dir, &record);
            }
            let states: Vec<String> = lock(&progress)
                .stages
                .iter()
                .map(|s| s.state.clone())
                .collect();
            let mut v = lock(&view);
            v.state = state.into();
            v.message = message;
            v.error = failure.filter(|f| f.kind != "cancelled").map(|f| f.message);
            for (step, state) in v.steps.iter_mut().zip(states) {
                step.state = state;
            }
        });
        Ok(self.run_status())
    }

    /// The run in progress, when a run is the running task.
    fn running_run_dir(&self) -> Option<String> {
        let (job, progress) = {
            let i = lock(&self.inner);
            (i.job.as_ref().map(|j| lock(&j.view).clone()), i.run.clone())
        };
        let running = job.is_some_and(|j| j.kind == "run" && j.state == "running");
        running
            .then(|| progress.map(|p| lock(&p).dir.clone()))
            .flatten()
    }

    fn opened_folders(&self) -> Vec<PathBuf> {
        std::fs::read_to_string(self.paths.state_dir.join(OPENED_FILE))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.get("folders").and_then(Value::as_array).cloned())
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(PathBuf::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn write_opened(&self, folders: &[PathBuf]) -> Result<(), String> {
        let list: Vec<String> = folders.iter().map(|p| display_path(p)).collect();
        self.write_state(OPENED_FILE, &json!({ "folders": list }))
    }

    /// One row of the runs list, or `None` when the folder holds no run.
    fn run_entry(
        &self,
        dir: &Path,
        record: Option<&RunRecord>,
        running: Option<&str>,
    ) -> Option<Value> {
        let folder = read_folder(dir);
        let run = folder.run.as_ref()?;
        let shown = display_path(dir);
        let is_running = running == Some(shown.as_str());
        let state = if is_running {
            "running"
        } else if folder.finished {
            "finished"
        } else {
            match record.map(|r| r.state.as_str()) {
                Some("cancelled") => "cancelled",
                Some("failed") => "failed",
                // The record still says `running`, or there is no record:
                // the program ended while the run was going.
                _ => "interrupted",
            }
        };
        let counties: Vec<String> = run
            .get("counties")
            .and_then(Value::as_array)
            .map(|c| {
                c.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // The region's name: the app's record, else the finished run's own
        // summary, else the county codes.
        let region_name = record
            .map(|r| r.region_name.clone())
            .or_else(|| {
                read_json(&dir.join("summary.json"))
                    .ok()
                    .and_then(|s| s["region"]["name"].as_str().map(str::to_string))
            })
            .unwrap_or_else(|| format!("Counties {}", counties.join(", ")));
        let resume_note = if folder.finished || is_running {
            None
        } else if record.is_none() {
            Some(
                "The app continues only runs it started. Continue this one with the command line that \
                 began it, adding --resume."
                    .to_string(),
            )
        } else {
            cannot_resume(&folder)
        };
        Some(json!({
            "id": record.map(|r| r.id.clone()),
            "dir": shown,
            "source": if record.is_some() { "app" } else { "opened" },
            "region_name": region_name,
            "counties": counties,
            "seed": run.get("seed"),
            "single_worker": record.is_some_and(|r| r.single_worker),
            "state": state,
            "finished": folder.finished,
            "stages_done": folder.stages_done.len(),
            "stage_count": Stage::ALL.len(),
            "next_stage": Stage::ALL
                .iter()
                .find(|s| !folder.stages_done.iter().any(|d| d == s.id()))
                .map(|s| s.title()),
            "created_utc": record
                .map(|r| r.created_utc.clone())
                .or_else(|| modified_utc(&dir.join("run.json"))),
            "ended_utc": record.and_then(|r| r.ended_utc.clone()),
            "seconds": record.map(|r| r.seconds),
            "failure": record.and_then(|r| r.failure.clone()),
            "can_resume": record.is_some() && !folder.finished && !is_running && resume_note.is_none(),
            "resume_note": resume_note,
            "model_status": run.get("model_status"),
            // Constant adjustment is not one of the run options, but the
            // list of runs must still show which runs used it.
            "constants_adjusted": run.get("constant_adjustment").is_some_and(|v| !v.is_null()),
            "options": options_used(run),
        }))
    }

    /// Every run the app started whose folder still holds a run, newest
    /// first, then the run folders opened from elsewhere.
    fn runs_list(&self) -> Value {
        let running = self.running_run_dir();
        let runs_dir = &self.paths.runs_dir;
        let mut mine: Vec<Value> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(runs_dir) {
            for e in rd.flatten() {
                let dir = e.path();
                if !dir.is_dir() {
                    continue;
                }
                let id = e.file_name().to_string_lossy().into_owned();
                let record = read_record(runs_dir, &id);
                if let Some(v) = self.run_entry(&dir, record.as_ref(), running.as_deref()) {
                    mine.push(v);
                }
            }
        }
        mine.sort_by(|a, b| {
            let key = |v: &Value| v["created_utc"].as_str().unwrap_or_default().to_string();
            key(b).cmp(&key(a))
        });
        let opened: Vec<Value> = self
            .opened_folders()
            .iter()
            .map(|dir| {
                self.run_entry(dir, None, running.as_deref())
                    .unwrap_or_else(|| {
                        json!({
                            "id": null,
                            "dir": display_path(dir),
                            "source": "opened",
                            "state": "missing",
                            "finished": false,
                            "can_resume": false,
                        })
                    })
            })
            .collect();
        mine.extend(opened);
        json!({
            "runs": mine,
            "runs_dir": display_path(runs_dir),
        })
    }

    /// Adds a run folder made elsewhere (by the command line, for one) to
    /// the list. The folder must hold a `run.json` this program wrote.
    fn run_open(&self, args: &Value) -> Result<Value, String> {
        let text = arg_str(args, "path")?;
        let dir = typed_path(text);
        if text.trim().is_empty() {
            return Err("Type or paste the path of a run folder.".into());
        }
        if !dir.is_absolute() {
            return Err(format!(
                "{} is not a full path. Give the whole path, starting with the drive letter, for example \
                 C:\\Users\\you\\runs\\my-run.",
                display_path(&dir)
            ));
        }
        if !dir.is_dir() {
            return Err(format!("There is no folder at {}.", display_path(&dir)));
        }
        if read_folder(&dir).run.is_none() {
            return Err(format!(
                "{} is not a run folder: it has no run.json written by this program. Choose the folder that \
                 holds run.json, summary.json, and the inputs and results folders.",
                display_path(&dir)
            ));
        }
        // A run of the app's own is already in the list.
        let own = dir
            .parent()
            .is_some_and(|p| same_folder(p, &self.paths.runs_dir));
        if !own {
            let mut folders = self.opened_folders();
            if !folders.iter().any(|f| same_folder(f, &dir)) {
                folders.insert(0, dir.clone());
                self.write_opened(&folders)?;
            }
        }
        let record = own
            .then(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
            .flatten()
            .and_then(|id| read_record(&self.paths.runs_dir, &id));
        let entry = self
            .run_entry(&dir, record.as_ref(), self.running_run_dir().as_deref())
            .ok_or("the folder stopped being a run folder")?;
        Ok(json!({ "run": entry }))
    }

    /// Takes an opened folder off the list. Nothing in the folder changes.
    fn run_forget(&self, args: &Value) -> Result<Value, String> {
        let dir = typed_path(arg_str(args, "dir")?);
        let folders = self.opened_folders();
        let kept: Vec<PathBuf> = folders
            .iter()
            .filter(|f| !same_folder(f, &dir))
            .cloned()
            .collect();
        let removed = kept.len() != folders.len();
        if removed {
            self.write_opened(&kept)?;
        }
        Ok(json!({ "removed": removed }))
    }

    /// The `dir` argument as a run folder this program wrote.
    fn run_dir(&self, args: &Value) -> Result<(PathBuf, Folder), String> {
        let dir = typed_path(arg_str(args, "dir")?);
        if !dir.is_absolute() || !dir.is_dir() {
            return Err(format!("There is no run folder at {}.", display_path(&dir)));
        }
        let folder = read_folder(&dir);
        if folder.run.is_none() {
            return Err(format!(
                "{} is not a run folder: it has no run.json written by this program.",
                display_path(&dir)
            ));
        }
        Ok((dir, folder))
    }

    /// Everything the results screen shows except the map layers, from the
    /// run folder's own files.
    fn run_results(&self, args: &Value) -> Result<Value, String> {
        let (dir, folder) = self.run_dir(args)?;
        if !folder.finished {
            return Err(format!(
                "The run in {} has not finished ({} of {} stages are done), so it has no results yet.",
                display_path(&dir),
                folder.stages_done.len(),
                Stage::ALL.len()
            ));
        }
        // A copied folder can look complete while a CSV or map was truncated.
        // Keep older results readable and make any missing proof visible.
        let integrity = match tm_run::outputs::verify_saved_run(&dir) {
            Ok(report) => {
                json!({ "verified":true,"files":report.files,"results_sha256":report.results_sha256 })
            }
            Err(e) => json!({ "verified":false,"problem":e.to_string() }),
        };
        let run = folder.run.unwrap_or_default();
        let mut summary = read_json(&dir.join("summary.json"))?;
        if let Some(adj) = summary
            .get_mut("constant_adjustment")
            .filter(|v| v.is_object())
        {
            // Earlier summaries recorded only available rows and could claim
            // success on an empty set. Keep the original study untouched.
            let fit = tm_run::adjust::fit::from_saved_summary(adj);
            adj["fit"] = json!(fit);
        }
        let notices = read_json(&dir.join("notices.json"))?;
        let provenance = read_json(&dir.join("provenance.json"))?;
        // Older builds rewrote the manifest during a comparison. Its mtime
        // cannot establish when the travel model finished, nor can copying a folder.
        let timing_file = read_json(&dir.join("timings.json")).ok();
        let finished = timing_file
            .as_ref()
            .and_then(|t| t["finished_utc"].as_str())
            .filter(|s| tm_data::utc::parse_rfc3339(s).is_some());
        let timings = timing_file
            .as_ref()
            .map(|t| json!({ "stages": t["timings"]["stages"] }));
        // The reality check is written by a later step of the run. A folder
        // without the file is a run whose check has not been computed.
        let check_path = dir.join("reality_check.json");
        let reality_check = if !check_path.is_file() {
            json!({ "computed": false, "problem": null })
        } else {
            match read_json(&check_path) {
                Ok(v) if v.get("comparisons").is_some_and(Value::is_array) => json!({
                    "computed": true,
                    "model_label": v["model_label"],
                    "comparisons": v["comparisons"],
                    "not_run": v.get("not_run").cloned().unwrap_or_else(|| json!([])),
                    "unobserved": v.get("unobserved").cloned().unwrap_or_else(|| json!([])),
                    "adjustment": v.get("adjustment").cloned().unwrap_or(Value::Null),
                }),
                Ok(_) => json!({
                    "computed": false,
                    "problem": "reality_check.json is in the run folder, but it does not hold a list of comparisons.",
                }),
                Err(e) => json!({ "computed": false, "problem": e }),
            }
        };
        let zones_path = dir.join("results").join("zone_summary.csv");
        let zones_text = std::fs::read_to_string(&zones_path)
            .map_err(|e| format!("cannot read {}: {e}", display_path(&zones_path)))?;
        let mut rows = parse_csv(&zones_text);
        let columns = if rows.is_empty() {
            Vec::new()
        } else {
            rows.remove(0)
        };
        let model_status = summary
            .get("model_status")
            .or(run.get("model_status"))
            .cloned()
            .unwrap_or_else(|| json!(tm_run::MODEL_STATUS));
        Ok(json!({
            "dir": display_path(&dir),
            "model_status": model_status,
            "options": options_used(&run),
            "integrity": integrity,
            "through_pairing": stations::pairing(&dir, &integrity, &summary),
            "run": run,
            "finished_utc": finished,
            "summary": summary,
            "notices": notices,
            "provenance": {
                "about": provenance["about"],
                "records": provenance["ledger"]["records"],
                "notices": provenance["ledger"]["notices"],
            },
            "timings": timings,
            "reality_check": reality_check,
            "zones": { "file": "results/zone_summary.csv", "columns": columns, "rows": rows },
            "pack": self.pack_facts(&run),
        }))
    }

    /// Prefer the facts saved with the run. Older runs rely on the current
    /// installation and need a separate warning when the digests differ.
    fn pack_facts(&self, run: &Value) -> Value {
        let model = &run["model_pack"];
        let recorded = model
            .get("facts")
            .filter(|v| v.is_object() && v["name"].is_string() && v["name"] == model["name"]);
        let installed = self.paths.pack_dir.as_deref();
        let current;
        let pack = if let Some(snapshot) = recorded {
            snapshot
        } else {
            let Some(facts) = installed.and_then(|dir| read_json(&dir.join("pack.json")).ok())
            else {
                return Value::Null;
            };
            current = facts;
            &current
        };
        let same = model["sha256_of_files"].as_str().and_then(|expected| {
            tm_run::context::folder_digest(installed?)
                .ok()
                .map(|hash| hash == expected)
        });
        json!({
            "name": pack["name"],
            "title": pack["title"],
            "status": pack["status"],
            "coefficients_origin": pack["coefficients_origin"],
            "estimation_survey": pack["estimation_survey"],
            "region": pack["region"],
            "dollar_year": pack["dollar_year"],
            "known_limits": pack["known_limits"],
            "notes": pack["notes"],
            "source": pack["source"],
            "license": pack["license"],
            "same_as_run": same,
            "recorded_with_run": recorded.is_some(),
        })
    }

    /// One map layer, as the run folder holds it: `links`
    /// (`results/link_volumes.geojson`), `zones` (`inputs/zones.geojson`),
    /// or `centroids` (`inputs/zone_centroids.geojson`).
    fn run_geojson(&self, args: &Value) -> Result<Value, String> {
        let (dir, _) = self.run_dir(args)?;
        let rel = match arg_str(args, "layer")? {
            "links" => "results/link_volumes.geojson",
            "zones" => "inputs/zones.geojson",
            "centroids" => "inputs/zone_centroids.geojson",
            other => {
                return Err(format!(
                    "unknown layer {other:?}; use links, zones, or centroids"
                ));
            }
        };
        let mut path = dir.clone();
        path.extend(rel.split('/'));
        let v = read_json(&path)?;
        if v.get("features").is_none_or(|f| !f.is_array()) {
            return Err(format!(
                "{rel} in the run folder is not a GeoJSON feature collection"
            ));
        }
        Ok(json!({ "file": rel, "geojson": v }))
    }

    fn run_show_folder(&self, args: &Value) -> Result<Value, String> {
        let (dir, _) = self.run_dir(args)?;
        show_in_file_manager(&dir)?;
        Ok(json!({ "opened": display_path(&dir) }))
    }

    /// Read only the selected text. No model or public cache is involved.
    fn counts_prepare(&self, args: &Value) -> Result<Value, String> {
        let plan =
            tm_run::counts::prepare(arg_str(args, "csv")?.as_bytes()).map_err(|e| e.to_string())?;
        Ok(json!(plan))
    }

    /// A report can be saved only by recomputing the displayed comparison
    /// from the original CSV and matching its exact digest.
    fn run_counts(&self, args: &Value, save: bool) -> Result<Value, String> {
        let (dir, folder) = self.run_dir(args)?;
        if !folder.finished {
            return Err("Choose a finished study to compare weekday counts.".into());
        }
        let expected = arg_str(args, "expected_results_sha256")?;
        let report = tm_run::counts::compare(
            &dir,
            arg_str(args, "csv")?.as_bytes(),
            arg_str(args, "csv_sha256")?,
            Some(expected),
        )
        .map_err(|e| e.to_string())?;
        if args.get("map_role").is_some() {
            let (role, name) = match arg_str(args, "map_role")? {
                "calibration" => (tm_run::counts::Role::Calibration, "weekday-calibration"),
                "holdout" => (tm_run::counts::Role::Holdout, "weekday-holdout"),
                _ => return Err("Choose either calibration or holdout links.".into()),
            };
            Self::checked_report(&report, args)?;
            let layer = tm_run::counts::geojson(&dir, &report, role).map_err(|e| e.to_string())?;
            if !save {
                return Ok(layer);
            }
            let bytes = serde_json::to_vec(&layer).map_err(|e| e.to_string())?;
            return Self::save_export(&dir, name, "geojson", &bytes);
        }
        Self::comparison_result(&dir, "weekday-counts", &report, args, save)
    }

    fn run_pairs(&self, args: &Value, save: bool) -> Result<Value, String> {
        let (dir, folder) = self.run_dir(args)?;
        let expected = arg_str(args, "expected_results_sha256")?;
        let others = args["other_dirs"]
            .as_array()
            .ok_or("Select the remaining run folders for the paired review.")?;
        if !folder.finished || others.len() < 3 || others.len().is_multiple_of(2) {
            return Err("Select at least two complete pairs of finished runs.".into());
        }
        let mut paths = vec![dir.clone()];
        for other in others {
            let (path, entry) = self.run_dir(&json!({"dir":other}))?;
            if !entry.finished {
                return Err("All selected runs must be finished.".into());
            }
            paths.push(path);
        }
        let report =
            tm_run::replicates::compare(&paths, Some(expected)).map_err(|e| e.to_string())?;
        Self::comparison_result(&dir, "adjustment-pairs", &report, args, save)
    }

    fn report_bytes(report: &impl Serialize) -> Result<(Vec<u8>, String), String> {
        let mut bytes = serde_json::to_vec_pretty(report).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let hash = tm_data::sha256::sha256_hex(&bytes);
        Ok((bytes, hash))
    }

    fn checked_report(report: &impl Serialize, args: &Value) -> Result<Vec<u8>, String> {
        let (bytes, hash) = Self::report_bytes(report)?;
        if hash != arg_str(args, "report_sha256")? {
            return Err(
                "The comparison changed. Review it again before mapping or exporting.".into(),
            );
        }
        Ok(bytes)
    }

    fn comparison_result(
        dir: &Path,
        name: &str,
        report: &impl Serialize,
        args: &Value,
        save: bool,
    ) -> Result<Value, String> {
        if !save {
            let (_, hash) = Self::report_bytes(report)?;
            return Ok(json!({"report":report,"report_sha256":hash}));
        }
        let bytes = Self::checked_report(report, args)?;
        Self::save_export(dir, name, "json", &bytes)
    }

    /// Saves a map image the page drew into the run folder's `exports`
    /// folder. `name` becomes the start of the file name; `png_base64` is
    /// the PNG file in base64, with or without a `data:` prefix.
    fn run_export_image(&self, args: &Value) -> Result<Value, String> {
        let (dir, _) = self.run_dir(args)?;
        let name: String = arg_str(args, "name")?
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .take(60)
            .collect();
        let name = name.trim_matches('-');
        if name.is_empty() {
            return Err("the image needs a name".into());
        }
        let data = arg_str(args, "png_base64")?;
        let data = data.strip_prefix("data:image/png;base64,").unwrap_or(data);
        let bytes = base64_decode(data)?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err("the image is larger than 24 MB".into());
        }
        if !bytes.starts_with(&PNG_SIGNATURE) {
            return Err("the image is not a PNG file".into());
        }
        // The map can remain open while a folder is edited or replaced.
        // A null signature is explicit and only used for images that already
        // carry the warning about unverified files.
        match args.get("expected_results_sha256") {
            Some(Value::String(expected))
                if expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                let checked = tm_run::outputs::verify_saved_run(&dir).map_err(|e| {
                    format!("The saved files failed a new check. {e} Reopen the run and review Overview.")
                })?;
                if !checked.results_sha256.eq_ignore_ascii_case(expected) {
                    return Err("This folder now contains different results. Reopen the run before saving a map.".into());
                }
            }
            Some(Value::Null) => {}
            _ => {
                return Err(
                    "Reopen the run so the app can check the saved map against its files.".into(),
                );
            }
        }
        Self::save_export(&dir, name, "png", &bytes)
    }

    fn save_export(dir: &Path, name: &str, extension: &str, bytes: &[u8]) -> Result<Value, String> {
        // Allocate the name and publish under one lock. Keep every export.
        static SAVE_EXPORT: Mutex<()> = Mutex::new(());
        let _writer = lock(&SAVE_EXPORT);
        let folder = dir.join("exports");
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("Cannot create the exports folder. {e}"))?;
        let base = dir
            .canonicalize()
            .map_err(|e| format!("Cannot locate the run folder. {e}"))?;
        if folder
            .canonicalize()
            .map_err(|e| format!("Cannot locate the exports folder. {e}"))?
            != base.join("exports")
        {
            return Err(
                "The exports folder redirects to another location. Choose a local copy of the run."
                    .into(),
            );
        }
        let stamp = file_stamp(&tm_data::utc::now_rfc3339());
        let mut path = folder.join(format!("{name}-{stamp}.{extension}"));
        let mut n = 2;
        while path.symlink_metadata().is_ok()
            || tm_run::context::partial_path(&path)
                .symlink_metadata()
                .is_ok()
        {
            path = folder.join(format!("{name}-{stamp}-{n}.{extension}"));
            n += 1;
        }
        tm_run::context::write_file(&path, bytes).map_err(|e| format!("cannot write {e}"))?;
        Ok(json!({
            "path": display_path(&path),
            "folder": display_path(&folder),
            "bytes": bytes.len(),
        }))
    }
}

/// Why an unfinished run cannot continue, when it cannot.
fn cannot_resume(folder: &Folder) -> Option<String> {
    let run = folder.run.as_ref()?;
    let build = run.get("build").and_then(Value::as_str);
    (build != Some(tm_run::BUILD_ID)).then(|| {
        "This run was started by a different build of the app. A run continues only on the build that began \
         it, so that its stages all come from the same code. Start a new run for the region."
            .to_string()
    })
}

/// Whether two paths name the same folder, however they are written.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => display_path(a).eq_ignore_ascii_case(&display_path(b)),
    }
}

#[cfg(test)]
mod tests;

//! The app's command interface. Every command takes a JSON object and
//! returns JSON. The desktop window reaches it through one Tauri command
//! (`api`), and browser mode through `POST /api/<command>` (see
//! `server.rs`), so both front ends call exactly the same code.
//!
//! Long tasks (loading the region picker's data, checking a region's data,
//! downloading it) run on a background thread, one at a time. The front end
//! starts one and polls `job_status` (or `data_status`) for progress. A task
//! that panics ends in the `failed` state with the panic's message, so a
//! damaged file can never leave a task "running" forever.
//!
//! Commands, with their arguments and results, are listed in
//! `apps/desktop/README.md`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tm_data::gather::{self, GatherOptions, GatherReport, GatherStep, StepReport, StepState};
use tm_data::picker::{self, PickerData};
use tm_data::provenance::ProvenanceRecord;
use tm_data::schools::NCES_DATA_USAGE_AGREEMENT;
use tm_data::{
    CancelFlag, CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice,
};
use tm_run::data::{MAX_REGION_NAME, default_region_name};

use crate::ledger;

pub mod runs;

/// Results of each kind a search returns.
const SEARCH_PER_KIND: usize = 8;
const MARKER_FILE: &str = "download-in-progress.json";
const BLOCK_GROUPS: &str = "tiger-bg";

#[derive(Clone, Copy, PartialEq, Eq)]
enum DataTask {
    Check,
    Boundaries,
    Download,
}

/// Fixed facts about this build.
#[derive(Clone, Debug, Serialize)]
pub struct BuildInfo {
    pub name: String,
    pub version: String,
    pub identifier: String,
    pub ledger: ledger::Ledger,
    /// License notices of the packages bundled into the front end, as
    /// embedded at build time ("" when the file was missing).
    #[serde(skip)]
    pub third_party_notices: String,
}

/// Where the app keeps its files.
#[derive(Clone, Debug, Serialize)]
pub struct Paths {
    /// Settings, the chosen region, and the download marker.
    pub state_dir: PathBuf,
    /// The public-data cache.
    pub cache_dir: PathBuf,
    /// Model runs the app started, one folder each, with one record file
    /// beside each folder.
    pub runs_dir: PathBuf,
    /// The model pack (`packs/mtc-tm1`), when one was found (see
    /// [`runs::find_pack`]). A run cannot start without it.
    pub pack_dir: Option<PathBuf>,
}

impl Paths {
    /// `TM_APP_DIR` replaces the app's data folder and `TM_DATA_CACHE` the
    /// cache folder; otherwise both live under `default_dir`.
    pub fn resolve(default_dir: &Path) -> Self {
        let app_dir = std::env::var_os("TM_APP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_dir.to_path_buf());
        let cache_dir = std::env::var_os("TM_DATA_CACHE")
            .map(PathBuf::from)
            .unwrap_or_else(|| app_dir.join("data-cache"));
        Self {
            state_dir: app_dir.join("state"),
            cache_dir,
            runs_dir: app_dir.join("runs"),
            pack_dir: None,
        }
    }
}

/// A background task as the front end sees it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct JobView {
    pub id: u64,
    /// `picker`, `plan`, `fetch`, or `run`.
    pub kind: String,
    /// `running`, `done`, `failed`, or `cancelled`.
    pub state: String,
    /// What is happening now, or how the task ended, as a whole sentence.
    pub message: String,
    /// The region a check or download runs for (`{name, counties}`).
    pub region: Option<Value>,
    pub steps: Vec<StepView>,
    /// The boundary step can finish minutes before the file size probes.
    /// Only this active job may use this interim count.
    pub zone_preview: Option<Value>,
    /// Model inputs can download from several sources at once.
    pub downloads: runs::Downloads,
    /// The region picker reads one file at a time.
    pub file_label: Option<String>,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    /// Set when the task could not do its work at all (an internal error,
    /// or a session that could not be opened). Sources that fail during a
    /// download are reported with the data report, each with its reason.
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StepView {
    pub id: String,
    pub title: String,
    /// `waiting`, `running`, or a [`StepState`] in snake case.
    pub state: String,
}

struct Job {
    view: Arc<Mutex<JobView>>,
    cancel: CancelFlag,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    offline: bool,
    /// The planner read the NCES Data Usage Agreement and agreed, so the
    /// Private School Survey may be downloaded.
    #[serde(default)]
    accept_nces_data_usage_agreement: bool,
}

#[derive(Default)]
struct Inner {
    next_job: u64,
    job: Option<Job>,
    picker: Option<Arc<PickerData>>,
    /// The Gazetteer is searchable while the optional sources load. Keep
    /// that usable snapshot when the planner moves on to the data check.
    picker_partial: bool,
    map_json: Option<Arc<Value>>,
    report: Option<Arc<GatherReport>>,
    /// Count from the block group step of this same data check.
    zone_preview: Option<gather::ZonePreview>,
    /// False when the check that made `report` was stopped part-way.
    report_complete: bool,
    /// What the last download reported, kept for each source's error.
    last_fetch: Option<Arc<GatherReport>>,
    /// The model run started or resumed in this session, running or ended.
    run: Option<Arc<Mutex<runs::RunProgress>>>,
}

fn zone_size(p: gather::ZonePreview) -> Value {
    json!({
        "zones": p.zones,
        "year": p.year,
        "base_bytes": tm_run::skims::base_skim_bytes(p.zones),
    })
}

impl Inner {
    /// Both screens must use the current region's boundary count. During
    /// a new check, never reuse a count from an older report.
    fn size_preview(&self, region: Option<&Region>) -> Option<Value> {
        if let Some(j) = &self.job {
            let job = lock(&j.view);
            if job.state == "running" && matches!(job.kind.as_str(), "plan" | "fetch") {
                return if job.region == region.map(region_json) {
                    job.zone_preview.clone()
                } else {
                    None
                };
            }
        }
        if !self.report_complete || Some(&self.report.as_ref()?.region) != region {
            return None;
        }
        self.zone_preview.map(zone_size)
    }
}

#[cfg(test)]
type StepsFn = Box<dyn Fn() -> Vec<GatherStep> + Send + Sync>;

/// Shared app state.
pub struct AppState {
    pub build: BuildInfo,
    /// `desktop` or `browser`.
    pub mode: String,
    pub paths: Paths,
    inner: Arc<Mutex<Inner>>,
    /// True while a download is transferring files (not while it re-checks).
    downloading: Arc<AtomicBool>,
    /// Set when the app is closing, so an interrupted download keeps its
    /// marker and the next start can say so.
    closing: Arc<AtomicBool>,
    /// Tests replace the data layer's steps with their own.
    #[cfg(test)]
    test_steps: Mutex<Option<StepsFn>>,
    /// Tests replace the model run with their own.
    #[cfg(test)]
    test_runner: Mutex<Option<runs::RunFn>>,
}

/// Locks a mutex, recovering the data if a thread panicked while holding it.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the {key} argument is missing or not text"))
}

fn region_json(r: &Region) -> Value {
    json!({
        "name": r.name,
        "counties": r.counties().map(CountyFips::geoid).collect::<Vec<_>>(),
    })
}

fn record_view(r: &ProvenanceRecord) -> Value {
    json!({
        "dataset_id": r.dataset_id,
        "title": r.title,
        "publisher": r.publisher,
        "vintage": r.vintage,
        "vintage_method": r.vintage_method,
        "size_bytes": r.size_bytes,
        "license": r.license,
        "attribution": r.attribution,
        "source_url": r.source_url,
        "retrieved_utc": r.retrieved_utc,
        "cache_status": r.cache_status,
        "notes": r.notes,
        "checksum_verified": r.publisher_checksum.as_ref().map(|c| c.verified),
    })
}

/// The report as the data screen reads it. `complete` is false when the
/// check was stopped part-way. `last_fetch` supplies the reason each source
/// failed in the last download, for sources that are still not complete.
fn report_view(rep: &GatherReport, complete: bool, last_fetch: Option<&GatherReport>) -> Value {
    let download_errors: Vec<Value> = last_fetch
        .filter(|f| f.region == rep.region)
        .map(|f| {
            f.steps
                .iter()
                .filter(|st| st.state == StepState::Failed)
                .filter(|st| {
                    rep.steps
                        .iter()
                        .any(|now| now.id == st.id && now.state != StepState::Ready)
                })
                .map(|st| {
                    json!({
                        "id": st.id,
                        "title": st.title,
                        "error": st.error,
                        "when_utc": f.created_utc,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "kind": rep.kind,
        "region": region_json(&rep.region),
        "offline": rep.offline,
        "created_utc": rep.created_utc,
        "complete": complete,
        "steps": rep.steps,
        "records": rep.ledger.records.iter().map(record_view).collect::<Vec<_>>(),
        "notices": rep.ledger.notices,
        "to_download": rep.to_download,
        "known_bytes": rep.known_bytes,
        "unknown_sizes": rep.unknown_sizes,
        "range_read_files": rep.range_read_files,
        "size_probe_failures": rep.size_probe_failures,
        "size_probe_error": rep.size_probe_error,
        "not_sized_steps": rep.not_sized_steps(),
        "download_errors": download_errors,
    })
}

fn state_name(r: &StepReport) -> &'static str {
    match r.state {
        StepState::Ready => "ready",
        StepState::ToDownload => "to_download",
        StepState::Failed => "failed",
        StepState::Cancelled => "cancelled",
        StepState::NotRun => "not_run",
    }
}

/// Runs a task's body on its own thread. If the body panics, the task ends
/// as `failed` with the panic's message instead of staying `running`.
fn spawn_task(
    view: Arc<Mutex<JobView>>,
    downloading: Arc<AtomicBool>,
    body: impl FnOnce() + Send + 'static,
) {
    std::thread::spawn(move || {
        if let Err(p) = catch_unwind(AssertUnwindSafe(body)) {
            downloading.store(false, Ordering::SeqCst);
            let mut v = lock(&view);
            v.state = "failed".into();
            v.file_label = None;
            v.downloads.clear();
            v.message = "The task stopped because of an error inside the app.".into();
            v.error = Some(match crate::server::panic_text(&*p) {
                Some(t) => format!("Internal error: {t}"),
                None => "Internal error with no message.".into(),
            });
        }
    });
}

/// Build the GeoJSON outside the state lock so a search can proceed even
/// while the national map is being prepared.
fn publish_picker(inner: &Mutex<Inner>, p: PickerData, partial: bool) {
    let map = p.map_counties.as_ref().map(|outlines| {
        let state_labels: std::collections::BTreeMap<_, _> = p
            .counties
            .counties
            .iter()
            .map(|c| (c.fips.state.code(), &c.usps))
            .collect();
        Arc::new(json!({
            "state_labels": state_labels,
            "counties": picker::outlines_geojson(&outlines.areas, 4),
            "states": p.map_states.as_ref().map(|o| picker::outlines_geojson(&o.areas, 4)),
        }))
    });
    let mut state = lock(inner);
    state.map_json = map;
    state.picker = Some(Arc::new(p));
    state.picker_partial = partial;
}

/// Load only from one session at a time. The full picker reuses the cached
/// Gazetteer and map, and handles source warnings and place matching as usual.
fn load_picker_stages(
    session: &mut DataSession,
    inner: &Mutex<Inner>,
    cancel: &CancelFlag,
    resume: Option<Arc<PickerData>>,
) -> Result<(), tm_data::DataError> {
    let check = || {
        if cancel.is_cancelled() {
            Err(tm_data::DataError::Cancelled)
        } else {
            Ok(())
        }
    };
    let preview = if let Some(p) = resume {
        p
    } else {
        let counties = session.county_list(YearChoice::Latest)?;
        let p = Arc::new(PickerData {
            counties,
            map_counties: None,
            map_states: None,
            county_outlines: None,
            population: None,
            mpos: None,
            places: None,
            place_population: None,
            problems: Vec::new(),
            ledger: session.ledger().clone(),
        });
        let mut state = lock(inner);
        state.picker = Some(p.clone());
        state.picker_partial = true;
        p
    };
    check()?;
    if preview.map_counties.is_none()
        && let Ok(counties) =
            session.cb_outlines("county", picker::CbScale::M20, YearChoice::Latest)
    {
        check()?;
        let states = session
            .cb_outlines("state", picker::CbScale::M20, YearChoice::Latest)
            .ok();
        check()?;
        let mut p = (*preview).clone();
        p.map_counties = Some(counties);
        p.map_states = states;
        p.ledger.merge(session.ledger().clone());
        publish_picker(inner, p, true);
    }
    check()?;
    let p = session.picker_data()?;
    // An optional source can report cancellation as a missing file. Never
    // turn an interrupted lookup into a completed, permanently limited list.
    check()?;
    publish_picker(inner, p, false);
    Ok(())
}

impl AppState {
    pub fn new(build: BuildInfo, mode: &str, paths: Paths) -> Self {
        Self {
            build,
            mode: mode.to_string(),
            paths,
            inner: Arc::default(),
            downloading: Arc::default(),
            closing: Arc::default(),
            #[cfg(test)]
            test_steps: Mutex::new(None),
            #[cfg(test)]
            test_runner: Mutex::new(None),
        }
    }

    fn settings(&self) -> Settings {
        std::fs::read_to_string(self.paths.state_dir.join("settings.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn write_state(&self, name: &str, value: &impl Serialize) -> Result<(), String> {
        let path = self.paths.state_dir.join(name);
        let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        // Two commands may address the same state file from separate threads.
        static STATE_WRITE: Mutex<()> = Mutex::new(());
        let _writer = lock(&STATE_WRITE);
        tm_run::context::write_file(&path, text).map_err(|e| format!("cannot write {e}"))
    }

    fn saved_region(&self) -> Option<Region> {
        let t = std::fs::read_to_string(self.paths.state_dir.join("region.json")).ok()?;
        serde_json::from_str(&t).ok()
    }

    fn fetch_marker(&self) -> PathBuf {
        self.paths.state_dir.join(MARKER_FILE)
    }

    /// The download that did not finish, if any: `{region, started_utc}`.
    /// A marker that exists but cannot be read is reported with no region.
    fn interrupted(&self) -> Option<Value> {
        let path = self.fetch_marker();
        if !path.exists() {
            return None;
        }
        let read: Option<Value> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        Some(match read {
            Some(v) if v.get("region").is_some_and(Value::is_object) => v,
            _ => json!({ "region": null, "started_utc": null }),
        })
    }

    fn steps(
        &self,
        settings: &Settings,
    ) -> (
        Vec<GatherStep>,
        Arc<std::sync::OnceLock<gather::ZonePreview>>,
    ) {
        #[cfg(test)]
        if let Some(f) = lock(&self.test_steps).as_ref() {
            return (f(), Arc::default());
        }
        gather::review_input_steps(&GatherOptions {
            accept_nces_data_usage_agreement: settings.accept_nces_data_usage_agreement,
        })
    }

    /// A data session. A checking session (`checking` true) tries each
    /// request twice instead of four times and checks cached files by size
    /// instead of re-hashing them, so the data screen opens in seconds; a
    /// download session re-hashes every cached file it re-uses.
    fn session(&self, offline: bool, checking: bool) -> Result<DataSession, String> {
        let mut opts = SessionOptions::new(&self.paths.cache_dir);
        opts.mode = if offline {
            NetworkMode::Offline
        } else {
            NetworkMode::Online
        };
        if checking {
            opts.retry.max_attempts = 2;
            opts.verify_on_reuse = false;
        }
        DataSession::new(opts).map_err(|e| e.to_string())
    }

    /// Called when the app is closing: stops a running task and waits up to
    /// `limit` for a download to stop, so that a resumable transfer (the
    /// OpenStreetMap extract) saves what it needs to continue next time.
    /// The download marker is kept, so the next start reports the stop.
    pub fn shutdown(&self, limit: Duration) {
        self.closing.store(true, Ordering::SeqCst);
        if let Some(j) = &lock(&self.inner).job {
            j.cancel.cancel();
        }
        let start = Instant::now();
        while self.downloading.load(Ordering::SeqCst) && start.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Runs one command.
    pub fn dispatch(&self, cmd: &str, args: &Value) -> Result<Value, String> {
        match cmd {
            "app_info" => {
                let s = self.settings();
                Ok(json!({
                    "name": self.build.name,
                    "version": self.build.version,
                    "identifier": self.build.identifier,
                    "mode": self.mode,
                    "ledger": self.build.ledger.overview(),
                    "cache_dir": self.paths.cache_dir,
                    "state_dir": self.paths.state_dir,
                    "runs_dir": self.paths.runs_dir,
                    "offline": s.offline,
                    "has_third_party_notices": !self.build.third_party_notices.trim().is_empty(),
                }))
            }
            "ledger_page" => {
                let offset = args
                    .get("offset")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("A comparison page needs a nonnegative starting row.")?;
                self.build
                    .ledger
                    .page(arg_str(args, "source")?, arg_str(args, "query")?, offset)
            }
            "third_party_notices" => Ok(json!({ "text": self.build.third_party_notices })),
            "settings_set" => self.settings_set(args),
            "picker_load" => {
                self.picker_load(args.get("retry_missing") == Some(&Value::Bool(true)))
            }
            "picker_status" => Ok(self.picker_status()),
            "picker_pause" => {
                // Check the kind and cancel under the same lock. The user
                // may have already started a check, download, or model run.
                let inner = lock(&self.inner);
                let cancelled = inner.job.as_ref().is_some_and(|job| {
                    let view = lock(&job.view);
                    if view.kind == "picker" && view.state == "running" {
                        job.cancel.cancel();
                        true
                    } else {
                        false
                    }
                });
                Ok(json!({ "cancelled": cancelled }))
            }
            "picker_map" => self.picker_map(),
            "picker_map_detail" => self.picker_map_detail(args),
            "picker_search" => {
                let p = self.picker()?;
                let text = arg_str(args, "text")?;
                let page = p.search_page(text, SEARCH_PER_KIND);
                Ok(json!({
                    "hits": page.hits,
                    "per_kind": SEARCH_PER_KIND,
                    "county_matches": page.county_matches,
                    "mpo_matches": page.mpo_matches,
                    "place_matches": page.place_matches,
                    "note": page.note,
                }))
            }
            "picker_expand" => self.picker_expand(args),
            "county_facts" => self.county_facts(args),
            "region_get" => Ok(json!({
                "region": self.saved_region().as_ref().map(region_json),
                "interrupted": self.interrupted(),
            })),
            "region_set" => self.region_set(args),
            "data_plan" => self.start_gather(DataTask::Check, None),
            "data_prioritize_zones" => self.prioritize_zones(args),
            "data_fetch_zones" => self.start_gather(DataTask::Boundaries, args.get("region")),
            "data_fetch" => self.start_gather(DataTask::Download, None),
            "data_status" => Ok(self.data_status()),
            "job_status" => Ok(json!({ "job": self.job_view() })),
            "job_cancel" => {
                let inner = lock(&self.inner);
                let running = inner
                    .job
                    .as_ref()
                    .is_some_and(|j| lock(&j.view).state == "running");
                if running && let Some(j) = &inner.job {
                    j.cancel.cancel();
                }
                Ok(json!({ "cancelled": running }))
            }
            other => match self.run_command(other, args) {
                Some(r) => r,
                None => Err(format!("unknown command {other:?}")),
            },
        }
    }

    fn settings_set(&self, args: &Value) -> Result<Value, String> {
        // Keep changes to one preference from overwriting a simultaneous change to another.
        static SETTINGS_UPDATE: Mutex<()> = Mutex::new(());
        let _editor = lock(&SETTINGS_UPDATE);
        let mut s = self.settings();
        let mut any = false;
        if let Some(v) = args.get("offline") {
            s.offline = v
                .as_bool()
                .ok_or("the offline argument must be true or false")?;
            any = true;
        }
        if let Some(v) = args.get("accept_nces_data_usage_agreement") {
            s.accept_nces_data_usage_agreement = v
                .as_bool()
                .ok_or("the accept_nces_data_usage_agreement argument must be true or false")?;
            any = true;
        }
        if !any {
            return Err(
                "give offline or accept_nces_data_usage_agreement, each true or false".into(),
            );
        }
        self.write_state("settings.json", &s)?;
        Ok(json!({
            "offline": s.offline,
            "accept_nces_data_usage_agreement": s.accept_nces_data_usage_agreement,
        }))
    }

    fn picker(&self) -> Result<Arc<PickerData>, String> {
        lock(&self.inner)
            .picker
            .clone()
            .ok_or_else(|| "the region picker's data is not loaded yet".to_string())
    }

    fn job_view(&self) -> Option<JobView> {
        lock(&self.inner)
            .job
            .as_ref()
            .map(|j| lock(&j.view).clone())
    }

    /// The running check or download, if one is running.
    fn running_gather(&self) -> Option<JobView> {
        self.job_view()
            .filter(|v| v.state == "running" && (v.kind == "plan" || v.kind == "fetch"))
    }

    /// Starts a job unless one is running. `before` runs after the check
    /// and before the job is registered, so a failure there (the download
    /// marker cannot be written) leaves no job behind.
    fn begin_job(
        &self,
        kind: &str,
        steps: Vec<StepView>,
        region: Option<Value>,
        message: &str,
        before: impl FnOnce() -> Result<(), String>,
    ) -> Result<(Arc<Mutex<JobView>>, CancelFlag), String> {
        // Lock order everywhere: `inner` before a job's `view`, never the
        // reverse, so a status request cannot deadlock with a task thread.
        let mut inner = lock(&self.inner);
        if let Some(j) = &inner.job {
            let v = lock(&j.view);
            if v.state == "running" {
                return Err(format!(
                    "Another task is still running: {} Wait for it to finish, or cancel it first.",
                    v.message
                ));
            }
        }
        before()?;
        inner.next_job += 1;
        let view = Arc::new(Mutex::new(JobView {
            id: inner.next_job,
            kind: kind.to_string(),
            state: "running".into(),
            message: message.to_string(),
            region,
            steps,
            ..JobView::default()
        }));
        let cancel = CancelFlag::new();
        inner.job = Some(Job {
            view: view.clone(),
            cancel: cancel.clone(),
        });
        Ok((view, cancel))
    }

    fn picker_load(&self, retry_missing: bool) -> Result<Value, String> {
        let resume = {
            let i = lock(&self.inner);
            let busy = i.job.as_ref().is_some_and(|j| {
                let job = lock(&j.view);
                job.state == "running" && (job.kind == "picker" || i.picker.is_some())
            });
            let ready = i
                .picker
                .as_ref()
                .is_some_and(|p| !i.picker_partial && (!retry_missing || p.problems.is_empty()));
            if busy || ready {
                drop(i);
                return Ok(self.picker_status());
            }
            i.picker.clone()
        };
        if self.closing.load(Ordering::SeqCst) {
            return Ok(self.picker_status());
        }
        let offline = self.settings().offline;
        let mut s = self.session(offline, false)?;
        let (view, cancel) = self.begin_job(
            "picker",
            Vec::new(),
            None,
            "Reading the county, MPO, and place lists.",
            || Ok(()),
        )?;
        if resume.is_some() {
            lock(&self.inner).picker_partial = true;
        }
        s.fetcher_mut().set_cancel_flag(cancel.clone());
        let v2 = view.clone();
        s.set_progress(Some(Box::new(move |p| {
            let mut v = lock(&v2);
            v.file_label = Some(p.label.to_string());
            v.bytes_done = p.bytes_done;
            v.bytes_total = p.bytes_total;
        })));
        let inner = self.inner.clone();
        let task_view = view.clone();
        spawn_task(view, Arc::default(), move || {
            let view = task_view;
            let outcome = load_picker_stages(&mut s, &inner, &cancel, resume);
            let searchable = lock(&inner).picker.is_some();
            let mut v = lock(&view);
            v.file_label = None;
            v.downloads.clear();
            match outcome {
                Ok(()) => {
                    v.state = "done".into();
                    v.message = "The lists are loaded.".into();
                }
                Err(tm_data::DataError::Cancelled) => {
                    v.state = "cancelled".into();
                    v.message = "Loading the lists was stopped.".into();
                }
                Err(e) => {
                    v.state = "failed".into();
                    v.message = if searchable {
                        "Some additional lists could not be loaded."
                    } else {
                        "The county list could not be loaded."
                    }
                    .into();
                    v.error = Some(e.to_string());
                }
            }
        });
        Ok(self.picker_status())
    }

    fn picker_status(&self) -> Value {
        let (picker, partial, job) = {
            let i = lock(&self.inner);
            (
                i.picker.clone(),
                i.picker_partial,
                i.job
                    .as_ref()
                    .map(|j| lock(&j.view).clone())
                    .filter(|v| v.kind == "picker"),
            )
        };
        let Some(p) = picker else {
            return json!({ "loaded": false, "job": job });
        };
        json!({
            "loaded": true,
            "partial": partial,
            "job": job,
            "county_year": p.counties.year,
            "county_count": p.counties.counties.len(),
            "population_year": p.population.as_ref().map(|x| x.year),
            "place_population_year": p.place_population.as_ref().map(|x| x.year),
            "mpo_compiled": p.mpos.as_ref().map(|m| m.compiled.clone()),
            "mpo_count": p.mpos.as_ref().map(|m| m.mpos.len()),
            "place_year": p.places.as_ref().map(|x| x.year),
            "place_count": p.places.as_ref().map(|x| x.places.len()),
            "outline_year": p.county_outlines.as_ref().map(|o| o.year),
            "map_year": p.map_counties.as_ref().map(|o| o.year),
            "problems": p.problems,
            "island_areas_note": picker::ISLAND_AREAS_NOTE,
            "sources": p.ledger.records.iter().map(record_view).collect::<Vec<_>>(),
        })
    }

    fn picker_map(&self) -> Result<Value, String> {
        let m = lock(&self.inner)
            .map_json
            .clone()
            .ok_or("the map outlines are not loaded yet")?;
        Ok((*m).clone())
    }

    /// The picker already has the 1:500,000 outlines for MPO overlap.
    /// Send only a local view to the webview. Reuse the coarse national
    /// file when detailed outlines are unavailable or the view is wide.
    fn picker_map_detail(&self, args: &Value) -> Result<Value, String> {
        let [west, south, east, north] =
            serde_json::from_value::<[f64; 4]>(args.get("bounds").cloned().unwrap_or(Value::Null))
                .map_err(|_| "Expected four numeric map bounds.")?;
        if !(-90.0..=90.0).contains(&south)
            || !(-90.0..=90.0).contains(&north)
            || north <= south
            || east <= west
            || east - west > 16.0
            || north - south > 12.0
            || !(-540.0..=540.0).contains(&west)
            || !(-540.0..=540.0).contains(&east)
        {
            return Err("Detailed map bounds must describe a local area.".into());
        }
        let picker = self.picker()?;
        let Some(outlines) = &picker.county_outlines else {
            return Ok(Value::Null);
        };
        let areas: Vec<_> = outlines
            .areas
            .iter()
            .filter(|area| {
                let [left, bottom, right, top] = area.bbox;
                top >= south
                    && bottom <= north
                    && [-360.0, 0.0, 360.0]
                        .iter()
                        .any(|offset| right + offset >= west && left + offset <= east)
            })
            .cloned()
            .collect();
        if areas.is_empty() {
            return Ok(Value::Null);
        }
        Ok(picker::outlines_geojson(&areas, 5))
    }

    fn picker_expand(&self, args: &Value) -> Result<Value, String> {
        let p = self.picker()?;
        let kind = arg_str(args, "kind")?;
        let id = arg_str(args, "id")?;
        let (name, expansion, outline) = match kind {
            "mpo" => {
                let m = p.mpo(id).ok_or_else(|| format!("no MPO with ID {id:?}"))?;
                (
                    m.name.clone(),
                    p.counties_for_mpo(id).map_err(|e| e.to_string())?,
                    Some(picker::outlines_geojson(std::slice::from_ref(&m.area), 4)),
                )
            }
            "place" => {
                let pl = p
                    .place(id)
                    .ok_or_else(|| format!("no place with GEOID {id:?}"))?;
                (
                    format!("{}, {}", pl.name, pl.usps),
                    p.counties_for_place(id).map_err(|e| e.to_string())?,
                    None,
                )
            }
            "county" => {
                let name = p
                    .county_name(id)
                    .ok_or_else(|| format!("no county with GEOID {id:?}"))?;
                (
                    name,
                    picker::Expansion {
                        counties: vec![picker::CountyMatch {
                            geoid: id.to_string(),
                            share: None,
                            overlap_m2: None,
                            reason: "chosen directly".into(),
                        }],
                        left_out: Vec::new(),
                        method: "A county chosen directly.".into(),
                    },
                    None,
                )
            }
            other => return Err(format!("unknown kind {other:?}; use county, mpo, or place")),
        };
        // `can_add` is false for a code that is not in the county list (a
        // retired county): the screen shows it as text, not as a choice.
        let named = |list: &[picker::CountyMatch]| -> Vec<Value> {
            list.iter()
                .map(|c| {
                    let name = p.county_name(&c.geoid);
                    json!({
                        "geoid": c.geoid,
                        "can_add": name.is_some(),
                        "name": name,
                        "share": c.share,
                        "overlap_m2": c.overlap_m2,
                        "reason": c.reason,
                    })
                })
                .collect()
        };
        Ok(json!({
            "kind": kind,
            "id": id,
            "name": name,
            "counties": named(&expansion.counties),
            "left_out": named(&expansion.left_out),
            "method": expansion.method,
            "outline": outline,
        }))
    }

    fn county_facts(&self, args: &Value) -> Result<Value, String> {
        let p = self.picker()?;
        let ids: Vec<String> = args
            .get("geoids")
            .and_then(Value::as_array)
            .ok_or("the geoids argument must be a list")?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        let mut facts = Vec::new();
        let (mut pop, mut land, mut pop_complete) = (0i64, 0i64, true);
        for id in &ids {
            let f = p
                .county_facts(id)
                .ok_or_else(|| format!("{id} is not in the county list"))?;
            land += f.land_area_m2;
            match f.population {
                Some(x) => pop += x,
                None => pop_complete = false,
            }
            facts.push(f);
        }
        Ok(json!({
            "counties": facts,
            "default_name": default_region_name(&p.counties, &ids).unwrap_or_default(),
            "population": if pop_complete && !ids.is_empty() { Some(pop) } else { None },
            "population_year": p.population.as_ref().map(|x| x.year),
            "land_area_m2": land,
            "land_area_year": p.counties.year,
        }))
    }

    /// Saves the region. Every code must be in the loaded county list, so
    /// a retired or mistyped code cannot be saved, and the region cannot
    /// change under a running check or download.
    fn region_set(&self, args: &Value) -> Result<Value, String> {
        let name = arg_str(args, "name")?.trim();
        if name.is_empty() {
            return Err("give the region a name".into());
        }
        if name.chars().count() > MAX_REGION_NAME {
            return Err(format!(
                "the region name is longer than {MAX_REGION_NAME} characters"
            ));
        }
        let ids = args
            .get("counties")
            .and_then(Value::as_array)
            .ok_or("the counties argument must be a list of five-digit county codes")?;
        let mut counties = Vec::new();
        for v in ids {
            let g = v.as_str().ok_or("each county code must be text")?;
            counties.push(CountyFips::from_geoid(g).map_err(|e| e.to_string())?);
        }
        let region = Region::new(name, counties).map_err(|e| e.to_string())?;
        let p = self.picker()?;
        for c in region.counties() {
            let g = c.geoid();
            if p.counties.find(&g).is_none() {
                return Err(format!(
                    "{g} is not in the {} county list, so it cannot be part of a region",
                    p.counties.year
                ));
            }
        }
        if let Some(j) = self.running_gather() {
            let what = if j.kind == "fetch" {
                "download"
            } else {
                "check"
            };
            let whose = j
                .region
                .as_ref()
                .and_then(|r| r.get("name"))
                .and_then(Value::as_str)
                .map(|n| format!(" for {n}"))
                .unwrap_or_default();
            return Err(format!(
                "A {what}{whose} is still running. Wait for it to finish, or cancel it on the data \
                 screen, then change the region."
            ));
        }
        self.write_state("region.json", &region)?;
        let mut inner = lock(&self.inner);
        inner.report = None;
        inner.zone_preview = None;
        inner.report_complete = false;
        inner.last_fetch = None;
        Ok(json!({ "region": region_json(&region) }))
    }

    fn data_status(&self) -> Value {
        let region = self.saved_region();
        let (job, report, complete, last_fetch, preview) = {
            let i = lock(&self.inner);
            (
                i.job
                    .as_ref()
                    .map(|j| lock(&j.view).clone())
                    .filter(|v| v.kind == "plan" || v.kind == "fetch"),
                i.report.clone(),
                i.report_complete,
                i.last_fetch.clone(),
                i.size_preview(region.as_ref()),
            )
        };
        let settings = self.settings();
        json!({
            "job": job,
            "report": report
                .as_deref()
                .map(|r| report_view(r, complete, last_fetch.as_deref())),
            "region": region.as_ref().map(region_json),
            "zone_preview": preview,
            "offline": settings.offline,
            "interrupted": self.interrupted(),
            "cache_dir": self.paths.cache_dir,
            "nces": {
                "accepted": settings.accept_nces_data_usage_agreement,
                "agreement": NCES_DATA_USAGE_AGREEMENT,
            },
        })
    }

    /// The planner requested the estimate before all other sources were
    /// checked. Stop only the check that offered the action. The webview
    /// waits for the cache to be released before requesting the boundaries.
    fn prioritize_zones(&self, args: &Value) -> Result<Value, String> {
        let id = args
            .get("check_id")
            .and_then(Value::as_u64)
            .ok_or("Missing check ID.")?;
        if self.settings().offline {
            return Err("A size check that needs new boundaries requires a connection.".into());
        }
        let inner = lock(&self.inner);
        let job = inner.job.as_ref().ok_or("No data check is active.")?;
        let view = lock(&job.view);
        if view.kind != "plan"
            || view.id != id
            || view.region.is_none()
            || view.region.as_ref() != args.get("region")
            || !view
                .steps
                .iter()
                .any(|s| s.id == BLOCK_GROUPS && s.state == "to_download")
            || !matches!(view.state.as_str(), "running" | "done")
        {
            return Err(
                "The data check changed. Review the current study area and try again.".into(),
            );
        }
        if view.state == "running" {
            job.cancel.cancel();
        }
        Ok(json!({ "check_id": id }))
    }

    /// Recheck the entire data list after either kind of download.
    fn start_gather(
        &self,
        task: DataTask,
        expected_region: Option<&Value>,
    ) -> Result<Value, String> {
        let fetch = task != DataTask::Check;
        let full_download = task == DataTask::Download;
        let region = self.saved_region().ok_or("choose a region first")?;
        if expected_region.is_some_and(|r| *r != region_json(&region)) {
            return Err("The study area changed. Review the new area before downloading.".into());
        }
        let settings = self.settings();
        let offline = settings.offline;
        if fetch && offline {
            return Err("Downloading needs the network. Turn off offline mode first.".into());
        }
        let (steps, zone_preview) = self.steps(&settings);
        // A planner can count zones before committing to the larger downloads.
        // Resolve the specific source before registering the job. Never fall
        // back to a complete download if the source list changes.
        let selection = if task == DataTask::Boundaries {
            let index = steps
                .iter()
                .position(|s| s.id == BLOCK_GROUPS)
                .ok_or("The block group source is unavailable.")?;
            index..index + 1
        } else {
            0..steps.len()
        };
        // Custom test sources can never reach a live data service.
        #[cfg(test)]
        let custom_sources = lock(&self.test_steps).is_some();
        #[cfg(not(test))]
        let custom_sources = false;
        let views: Vec<StepView> = steps[selection.clone()]
            .iter()
            .map(|s| StepView {
                id: s.id.clone(),
                title: s.title.clone(),
                state: "waiting".into(),
            })
            .collect();
        // Everything that can fail is done before the task is registered.
        let mut s = self.session(offline, !fetch)?;
        // The check after a download uses a checking session.
        let checker = if fetch {
            Some(self.session(offline, true)?)
        } else {
            None
        };
        let region_view = region_json(&region);
        let marker_value =
            json!({ "region": region_view, "started_utc": tm_data::utc::now_rfc3339() });
        let (view, cancel) = self.begin_job(
            if fetch { "fetch" } else { "plan" },
            views,
            Some(region_view.clone()),
            match task {
                DataTask::Boundaries => "Getting Census block group boundaries.",
                DataTask::Download => "Starting the download.",
                DataTask::Check => "Checking what is in the cache.",
            },
            || {
                if full_download {
                    self.write_state(MARKER_FILE, &marker_value)
                } else {
                    Ok(())
                }
            },
        )?;
        if full_download {
            lock(&self.inner).last_fetch = None;
        }
        s.fetcher_mut().set_cancel_flag(cancel.clone());
        let v2 = view.clone();
        s.set_progress(Some(Box::new(move |p| {
            runs::update_downloads(&mut lock(&v2).downloads, p);
        })));
        let marker = self.fetch_marker();
        let inner = self.inner.clone();
        let downloading = self.downloading.clone();
        let flag = downloading.clone();
        let closing = self.closing.clone();
        let task_view = view.clone();
        spawn_task(view, flag, move || {
            let view = task_view;
            let set_step = |i: usize, state: &str| {
                let mut v = lock(&view);
                if let Some(st) = v.steps.get_mut(i) {
                    st.state = state.to_string();
                }
            };
            let mut stopped = false;
            let mut failed = 0usize;
            let mut boundary_error = None;
            if fetch {
                downloading.store(true, Ordering::SeqCst);
                let options = gather::GatherOptions {
                    accept_nces_data_usage_agreement: settings.accept_nces_data_usage_agreement,
                };
                let mut update = |i: usize, r: Option<&StepReport>| match r {
                    None => {
                        set_step(i, "running");
                        if full_download {
                            lock(&view).message = "Downloading and checking public data.".into();
                        }
                    }
                    Some(r) => set_step(i, state_name(r)),
                };
                let rep = if custom_sources || !full_download {
                    gather::fetch(&mut s, &steps[selection], &region, &mut update)
                } else {
                    gather::fetch_model(&mut s, &options, &region, &mut update)
                };
                failed = rep
                    .steps
                    .iter()
                    .filter(|r| r.state == StepState::Failed)
                    .count();
                downloading.store(false, Ordering::SeqCst);
                if full_download {
                    if !closing.load(Ordering::SeqCst) {
                        let _ = std::fs::remove_file(&marker);
                    }
                    // Keep each failure after the new check replaces the step states.
                    lock(&inner).last_fetch = Some(Arc::new(rep));
                } else {
                    // A size check does not supersede the full download's
                    // errors or its interrupted-download record.
                    boundary_error = rep
                        .steps
                        .into_iter()
                        .find(|s| s.state != StepState::Ready)
                        .map(|s| {
                            s.error
                                .unwrap_or_else(|| "The boundary file is unavailable.".into())
                        });
                }
                if cancel.is_cancelled() {
                    // The job stays "running" through the check below, so no
                    // second task can start while this one still uses the cache.
                    stopped = true;
                    cancel.reset();
                }
            }
            {
                let mut v = lock(&view);
                v.message = if stopped {
                    "The download was stopped. Checking what is in the cache.".into()
                } else if task == DataTask::Boundaries && boundary_error.is_none() {
                    "The Census boundaries are ready. Checking the remaining data sources.".into()
                } else if fetch {
                    "The download has ended. Checking the cache again.".into()
                } else {
                    "Checking what is in the cache.".into()
                };
                v.file_label = None;
                v.downloads.clear();
            }
            if let Some(c) = checker {
                s = c;
                s.fetcher_mut().set_cancel_flag(cancel.clone());
            }
            if !fetch {
                set_step(0, "running");
            }
            let rep = gather::plan(&mut s, &steps, &region, &cancel, &mut |i, r| {
                if r.id == BLOCK_GROUPS && r.state == StepState::Ready && !cancel.is_cancelled() {
                    lock(&view).zone_preview = zone_preview.get().copied().map(zone_size);
                }
                if !fetch {
                    set_step(i, state_name(r));
                    if r.state != StepState::Cancelled {
                        set_step(i + 1, "running");
                    }
                }
                if i + 1 == steps.len() && !offline && !cancel.is_cancelled() {
                    lock(&view).message =
                        "Checking the sizes of missing files. This can take several minutes."
                            .into();
                }
            });
            let cancelled_now = cancel.is_cancelled();
            // A finished check that finds nothing left to download settles
            // an earlier interrupted download for the same region.
            if task != DataTask::Boundaries
                && !cancelled_now
                && rep.to_download.is_empty()
                && !closing.load(Ordering::SeqCst)
                && marker_region(&marker).is_some_and(|r| r == region_json(&region))
            {
                let _ = std::fs::remove_file(&marker);
            }
            let total = rep.steps.len();
            {
                let mut i = lock(&inner);
                i.zone_preview = zone_preview.get().copied().filter(|_| {
                    !cancelled_now
                        && rep
                            .steps
                            .iter()
                            .any(|s| s.id == BLOCK_GROUPS && s.state == StepState::Ready)
                });
                i.report = Some(Arc::new(rep));
                i.report_complete = !cancelled_now;
            }
            let mut v = lock(&view);
            v.file_label = None;
            v.downloads.clear();
            if stopped {
                v.state = "cancelled".into();
                v.message = "The download was stopped. Files that finished are kept.".into();
            } else if cancelled_now {
                v.state = "cancelled".into();
                v.message = "The check was stopped before every source was checked.".into();
            } else if let Some(reason) = boundary_error {
                v.state = "failed".into();
                v.message =
                    "The Census boundary download failed. Check the connection and try again."
                        .into();
                v.error = Some(reason);
            } else if fetch && failed > 0 {
                v.state = "failed".into();
                v.message = format!(
                    "The download ended, but {failed} of {total} sources could not be downloaded. \
                     Each reason is listed below."
                );
            } else {
                v.state = "done".into();
                v.message = match task {
                    DataTask::Boundaries => {
                        "The boundary download finished. Review the remaining data below."
                    }
                    DataTask::Download => "The download finished, and the cache was checked again.",
                    DataTask::Check => "The check finished. Every source was checked.",
                }
                .into();
            }
        });
        Ok(self.data_status())
    }
}

/// The region in a download marker file, when it has one.
fn marker_region(path: &Path) -> Option<Value> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    v.get("region").filter(|r| r.is_object()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tm_data::DataError;
    use tm_data::picker::{Area, CbScale, Outlines, Place, PlaceSet};
    use tm_data::region::{CountyList, LonLat, parse_gazetteer_counties};

    fn state(tag: &str) -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tm-app-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = Paths {
            state_dir: dir.join("state"),
            cache_dir: dir.join("cache"),
            runs_dir: dir.join("runs"),
            pack_dir: None,
        };
        let build = BuildInfo {
            name: "Travel Model".into(),
            version: "0.1.0".into(),
            identifier: "io.github.nfredmond.travel-model".into(),
            ledger: ledger::parse(""),
            third_party_notices: "notices text".into(),
        };
        (AppState::new(build, "browser", paths), dir)
    }

    /// Installs a small county list (two Vermont counties, one in New
    /// Hampshire, one Connecticut planning region) as the picker's data,
    /// with one Connecticut place whose 2020 county code is retired.
    fn with_counties(s: &AppState) {
        let gaz = "USPS|GEOID|GEOIDFQ|ANSICODE|NAME|ALAND|AWATER|ALAND_SQMI|AWATER_SQMI|INTPTLAT|INTPTLONG\n\
                   VT|50007|x|x|Chittenden County|100|0|1|0|0.5|0.5\n\
                   VT|50011|x|x|Franklin County|100|0|1|0|0.5|0.5\n\
                   NH|33009|x|x|Grafton County|100|0|1|0|0.5|0.5\n\
                   CT|09190|x|x|Western Connecticut Planning Region|100|0|1|0|0.5|0.5\n";
        let ring = |x0: f64| {
            vec![
                LonLat { lon: x0, lat: 0.0 },
                LonLat {
                    lon: x0 + 1.0,
                    lat: 0.0,
                },
                LonLat {
                    lon: x0 + 1.0,
                    lat: 1.0,
                },
                LonLat { lon: x0, lat: 1.0 },
                LonLat { lon: x0, lat: 0.0 },
            ]
        };
        let p = PickerData {
            counties: CountyList {
                year: 2026,
                counties: parse_gazetteer_counties(gaz).unwrap(),
            },
            county_outlines: Some(Outlines {
                year: 2025,
                scale: CbScale::K500,
                areas: vec![Area::new("09190".into(), "x".into(), vec![vec![ring(0.0)]])],
            }),
            map_counties: None,
            map_states: None,
            population: None,
            mpos: None,
            places: Some(PlaceSet {
                year: 2026,
                places: vec![Place {
                    geoid: "0973000".into(),
                    usps: "CT".into(),
                    name: "Stamford city".into(),
                    land_area_m2: 1,
                    internal_point: LonLat { lon: 0.5, lat: 0.5 },
                }],
                counties_2020: [("0973000".to_string(), vec!["09001".to_string()])]
                    .into_iter()
                    .collect(),
            }),
            place_population: None,
            problems: vec![],
            ledger: tm_data::Ledger::default(),
        };
        lock(&s.inner).picker = Some(Arc::new(p));
    }

    fn fake(s: &AppState, f: impl Fn() -> Vec<GatherStep> + Send + Sync + 'static) {
        *lock(&s.test_steps) = Some(Box::new(f));
    }

    fn ok_step(id: &str) -> GatherStep {
        GatherStep::new(id, format!("Source {id}"), |_, _| Ok(()))
    }

    /// A step that waits, on its first call only, until `release` is set or
    /// the task is cancelled.
    fn gate_step(release: Arc<AtomicBool>, calls: Arc<AtomicUsize>) -> GatherStep {
        GatherStep::new("gate", "Slow source", move |s, _| {
            if calls.fetch_add(1, Ordering::SeqCst) > 0 {
                return Ok(());
            }
            let start = Instant::now();
            loop {
                if s.cancel_flag().is_cancelled() {
                    return Err(DataError::Cancelled);
                }
                if release.load(Ordering::SeqCst) || start.elapsed() > Duration::from_secs(20) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    }

    /// Waits until the slow source has been entered.
    fn wait_entered(calls: &AtomicUsize) {
        let start = Instant::now();
        while calls.load(Ordering::SeqCst) == 0 {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "the task never reached its source"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn call(s: &AppState, cmd: &str, args: Value) -> Result<Value, String> {
        s.dispatch(cmd, &args)
    }

    fn set_region(s: &AppState, name: &str, county: &str) {
        call(
            s,
            "region_set",
            json!({ "name": name, "counties": [county] }),
        )
        .unwrap();
    }

    /// Polls until the check or download ends and returns `data_status`.
    fn wait_done(s: &AppState) -> Value {
        let start = Instant::now();
        loop {
            let st = call(s, "data_status", json!({})).unwrap();
            if st["job"]["state"] != "running" {
                return st;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the task never ended: {st}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_failed_settings_save_preserves_the_previous_choices() {
        let (s, dir) = state("settings-recovery");
        let first = json!({"offline":true,"accept_nces_data_usage_agreement":false});
        s.settings_set(&first).unwrap();
        let path = s.paths.state_dir.join("settings.json");
        let original = std::fs::read(&path).unwrap();
        let temp = tm_run::context::partial_path(&path);
        std::fs::create_dir(&temp).unwrap();
        assert!(s.settings_set(&json!({"offline":false})).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(s.settings().offline);
        std::fs::remove_dir(&temp).unwrap();
        std::fs::write(&temp, [0u8; 16]).unwrap();
        assert!(s.settings().offline);
        s.settings_set(&json!({"offline":false})).unwrap();
        assert!(!s.settings().offline);
        assert!(!temp.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn local_picker_uses_cached_outlines_and_validates_bounds() {
        let (s, _) = state("map-detail");
        with_counties(&s);
        let detail = |bounds: Value| call(&s, "picker_map_detail", json!({"bounds":bounds}));
        for west in [0.0, 360.0, -360.0] {
            let features = detail(json!([west, 0.2, west + 1., 0.8])).unwrap();
            assert_eq!(features["features"][0]["properties"]["geoid"], "09190");
        }
        assert!(detail(json!([0., 2., 1., 3.])).unwrap().is_null());
        assert!(detail(json!([-76., 0., -73., 1.])).unwrap().is_null());
        for bad in [
            json!([1., 0., 0., 2.]),
            json!([-180., 0., 180., 1.]),
            json!([0., 1., 2.]),
            json!([0., "x", 1., 2.]),
        ] {
            assert!(detail(bad).is_err());
        }
    }

    #[test]
    fn county_suggestions_use_the_model_order_and_preserve_the_display_order() {
        let (s, dir) = state("county-names");
        with_counties(&s);
        for (ids, name) in [
            (json!(["50007"]), "Chittenden County, VT"),
            (
                json!(["50007", "33009"]),
                "Grafton County, NH and Chittenden County, VT",
            ),
            (
                json!(["33009", "50007"]),
                "Grafton County, NH and Chittenden County, VT",
            ),
            (
                json!(["50007", "50011", "33009"]),
                "Grafton County, NH and 2 other counties",
            ),
        ] {
            let facts = call(&s, "county_facts", json!({ "geoids": ids })).unwrap();
            assert_eq!(facts["default_name"], name);
            assert_eq!(facts["counties"][0]["geoid"], ids[0]);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn region_round_trip_and_validation() {
        let (s, dir) = state("region");
        let got = call(&s, "region_get", json!({})).unwrap();
        assert!(got["region"].is_null());
        // No region can be saved before the county list is loaded.
        let e = call(
            &s,
            "region_set",
            json!({ "name": "R", "counties": ["50007"] }),
        )
        .unwrap_err();
        assert!(e.contains("not loaded"), "{e}");
        with_counties(&s);
        let set = call(
            &s,
            "region_set",
            json!({ "name": "Chittenden County, Vermont", "counties": ["50007"] }),
        )
        .unwrap();
        assert_eq!(set["region"]["counties"][0], "50007");
        let got = call(&s, "region_get", json!({})).unwrap();
        assert_eq!(got["region"]["name"], "Chittenden County, Vermont");
        assert!(got["interrupted"].is_null());

        for bad in [
            json!({ "name": "x", "counties": [] }),
            json!({ "name": "x", "counties": ["5007"] }),
            // A bad code beside a good one is refused, not dropped.
            json!({ "name": "x", "counties": ["50007", "5007"] }),
            json!({ "name": "x", "counties": ["50007", 50011] }),
            json!({ "name": "x", "counties": ["03001"] }),
            json!({ "name": " ", "counties": ["50007"] }),
            json!({ "counties": ["50007"] }),
            // Five bytes that are not five digits: once a panic.
            json!({ "name": "x", "counties": ["1\u{e9}23"] }),
            json!({ "name": "x".repeat(121), "counties": ["50007"] }),
        ] {
            assert!(call(&s, "region_set", bad.clone()).is_err(), "{bad}");
        }
        // A well-formed code that is not a county (a retired or mistyped
        // code) is refused: the screen once saved Connecticut's old 09001.
        let e = call(
            &s,
            "region_set",
            json!({ "name": "x", "counties": ["50007", "09001"] }),
        )
        .unwrap_err();
        assert!(e.contains("09001 is not in the 2026 county list"), "{e}");
        let e = call(
            &s,
            "region_set",
            json!({ "name": "x", "counties": ["50999"] }),
        )
        .unwrap_err();
        assert!(e.contains("50999 is not in"), "{e}");
        // Nothing above replaced the saved region.
        assert_eq!(
            call(&s, "region_get", json!({})).unwrap()["region"]["counties"],
            json!(["50007"])
        );
        // A Connecticut planning region is saved like any other county. It
        // was refused until the data readers joined Connecticut's two sets
        // of county codes (`tm_data::county_change`).
        call(
            &s,
            "region_set",
            json!({ "name": "x", "counties": ["50007", "09190"] }),
        )
        .unwrap();
        assert_eq!(
            call(&s, "region_get", json!({})).unwrap()["region"]["counties"],
            json!(["09190", "50007"])
        );
        assert!(call(&s, "no_such_command", json!({})).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn expand_marks_a_retired_code_as_one_that_cannot_be_added() {
        let (s, dir) = state("expand");
        with_counties(&s);
        let x = call(
            &s,
            "picker_expand",
            json!({ "kind": "place", "id": "0973000" }),
        )
        .unwrap();
        assert_eq!(x["counties"][0]["geoid"], "09190");
        assert_eq!(x["counties"][0]["can_add"], true);
        assert_eq!(x["left_out"][0]["geoid"], "09001");
        assert_eq!(x["left_out"][0]["can_add"], false);
        assert!(x["left_out"][0]["name"].is_null());
        let st = call(&s, "picker_status", json!({})).unwrap();
        assert!(st.get("connecticut_note").is_none());
        assert!(st["island_areas_note"].as_str().unwrap().contains("Guam"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn picker_pause_only_targets_the_active_list_download() {
        let (s, dir) = state("yield-picker");
        with_counties(&s);
        let pause = || call(&s, "picker_pause", json!({})).unwrap()["cancelled"].clone();
        assert_eq!(pause(), false);
        for kind in ["picker", "plan", "fetch", "run"] {
            let (view, cancel) = s
                .begin_job(kind, vec![], None, "Running.", || Ok(()))
                .unwrap();
            if kind == "picker" {
                set_region(&s, "Before the map", "50007");
                assert_eq!(s.saved_region().unwrap().name, "Before the map");
            }
            assert_eq!(pause(), kind == "picker");
            assert_eq!(cancel.is_cancelled(), kind == "picker");
            lock(&view).state = "done".into();
            assert_eq!(pause(), false);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn picker_load_rejoins_an_active_lookup_and_retains_search() {
        let (s, dir) = state("join-picker");
        let (view, cancel) = s
            .begin_job("picker", vec![], None, "Reading.", || Ok(()))
            .unwrap();
        let first = call(&s, "picker_load", json!({})).unwrap();
        assert_eq!(first["loaded"], false);
        assert_eq!(first["job"]["id"], lock(&view).id);
        with_counties(&s);
        let second = call(&s, "picker_load", json!({})).unwrap();
        assert_eq!(second["loaded"], true);
        assert_eq!(second["job"]["id"], first["job"]["id"]);
        assert!(!cancel.is_cancelled());
        let hits = call(&s, "picker_search", json!({"text":"50007"})).unwrap();
        assert_eq!(hits["hits"][0]["id"], "50007");
        lock(&view).state = "done".into();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn picker_only_retries_missing_sources_when_requested_and_keeps_offline_mode() {
        let (s, dir) = state("picker-retry");
        with_counties(&s);
        call(&s, "settings_set", json!({"offline":true})).unwrap();
        let request = || call(&s, "picker_load", json!({"retry_missing":true})).unwrap();
        assert!(request()["job"].is_null());
        let mut offline = (*s.picker().unwrap()).clone();
        offline.problems.push("Missing optional sources".into());
        publish_picker(&s.inner, offline, false);
        assert!(call(&s, "picker_load", json!({})).unwrap()["job"].is_null());
        assert_eq!(request()["job"]["kind"], "picker");
        let start = Instant::now();
        while s.job_view().is_some_and(|j| j.state == "running") {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s.settings().offline);
        assert_eq!(s.picker_status()["loaded"], true);
        assert_eq!(s.picker_status()["partial"], true);
        assert_eq!(s.picker_status()["job"]["state"], "failed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn picker_retains_the_gazetteer_on_pause_and_failed_offline_retry() {
        let (s, dir) = state("picker-pause-offline");
        with_counties(&s);
        let mut initial = (*s.picker().unwrap()).clone();
        initial.places = None;
        initial.county_outlines = None;
        publish_picker(&s.inner, initial, true);
        let mut session = s.session(true, false).unwrap();
        let cancel = CancelFlag::new();
        cancel.cancel();
        assert!(matches!(
            load_picker_stages(&mut session, &s.inner, &cancel, Some(s.picker().unwrap())),
            Err(tm_data::DataError::Cancelled)
        ));
        assert_eq!(s.picker_status()["partial"], true);
        assert!(s.picker_map().is_err());
        call(&s, "settings_set", json!({"offline":true})).unwrap();
        call(&s, "picker_load", json!({})).unwrap();
        let start = Instant::now();
        while s.job_view().is_some_and(|j| j.state == "running") {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        let result = s.picker_status();
        assert_eq!(result["loaded"], true);
        assert_eq!(result["partial"], true);
        assert_eq!(result["job"]["state"], "failed");
        assert_eq!(result["county_year"], 2026);
        assert_eq!(
            call(&s, "picker_search", json!({"text":"Chittenden, VT"})).unwrap()["county_matches"],
            1
        );
        set_region(&s, "My study", "50007");
        assert_eq!(s.saved_region().unwrap().name, "My study");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn picker_commands_wait_for_data_and_settings_persist() {
        let (s, dir) = state("picker");
        let e = call(&s, "picker_search", json!({ "text": "x" })).unwrap_err();
        assert!(e.contains("not loaded"), "{e}");
        assert_eq!(
            call(&s, "picker_status", json!({})).unwrap()["loaded"],
            false
        );
        call(&s, "settings_set", json!({ "offline": true })).unwrap();
        assert_eq!(call(&s, "app_info", json!({})).unwrap()["offline"], true);
        assert!(call(&s, "settings_set", json!({})).is_err());
        assert!(call(&s, "settings_set", json!({ "offline": "yes" })).is_err());
        // Offline, a download is refused before anything starts.
        with_counties(&s);
        set_region(&s, "R", "50007");
        let e = call(&s, "data_fetch", json!({})).unwrap_err();
        assert!(e.contains("offline"), "{e}");
        assert!(call(&s, "job_status", json!({})).unwrap()["job"].is_null());

        // The private school step is added only after the planner accepts
        // the NCES agreement, and one setting does not reset the other.
        let ids = |s: &AppState| -> Vec<String> {
            s.steps(&s.settings())
                .0
                .into_iter()
                .map(|st| st.id)
                .collect()
        };
        assert!(!ids(&s).contains(&"schools-private".to_string()));
        let st = call(&s, "data_status", json!({})).unwrap();
        assert_eq!(st["nces"]["accepted"], false);
        assert!(
            st["nces"]["agreement"]
                .as_str()
                .unwrap()
                .starts_with("NCES Data Usage Agreement")
        );
        let r = call(
            &s,
            "settings_set",
            json!({ "accept_nces_data_usage_agreement": true }),
        )
        .unwrap();
        assert_eq!(
            r,
            json!({ "offline": true, "accept_nces_data_usage_agreement": true })
        );
        assert!(ids(&s).contains(&"schools-private".to_string()));
        assert_eq!(
            call(&s, "data_status", json!({})).unwrap()["nces"]["accepted"],
            true
        );
        assert_eq!(
            call(&s, "third_party_notices", json!({})).unwrap()["text"],
            "notices text"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offline_plan_on_an_empty_cache_lists_missing_files() {
        let (s, dir) = state("plan");
        with_counties(&s);
        call(&s, "settings_set", json!({ "offline": true })).unwrap();
        set_region(&s, "R", "50007");
        call(&s, "data_plan", json!({})).unwrap();
        let status = wait_done(&s);
        assert_eq!(status["job"]["state"], "done", "{status}");
        assert_eq!(
            status["job"]["message"],
            "The check finished. Every source was checked."
        );
        assert_eq!(status["job"]["region"]["name"], "R");
        let rep = &status["report"];
        assert_eq!(rep["offline"], true);
        assert_eq!(rep["complete"], true);
        let steps = rep["steps"].as_array().unwrap();
        assert!(steps.len() >= 20, "{}", steps.len());
        assert!(
            steps.iter().all(|st| st["state"] == "to_download"),
            "{steps:?}"
        );
        assert!(!rep["to_download"].as_array().unwrap().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_size_preview_belongs_to_one_complete_region_check() {
        let (s, dir) = state("size-preview");
        with_counties(&s);
        call(&s, "settings_set", json!({ "offline": true })).unwrap();
        set_region(&s, "R", "50007");
        let size = || call(&s, "run_status", json!({})).unwrap()["zone_preview"].clone();
        assert_eq!(size(), Value::Null);
        call(&s, "data_plan", json!({})).unwrap();
        wait_done(&s);
        assert_eq!(size(), Value::Null);
        lock(&s.inner).zone_preview = Some(gather::ZonePreview {
            year: 2024,
            zones: 100,
        });
        assert_eq!(
            size(),
            json!({"year":2024, "zones":100, "base_bytes":1560000})
        );
        let data_size = || call(&s, "data_status", json!({})).unwrap()["zone_preview"].clone();
        assert_eq!(data_size(), size());
        lock(&s.inner).report_complete = false;
        assert_eq!(size(), Value::Null);
        assert_eq!(data_size(), Value::Null);
        lock(&s.inner).report_complete = true;
        set_region(&s, "Other", "50007");
        assert_eq!(size(), Value::Null);
        assert_eq!(data_size(), Value::Null);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn early_count_follows_the_active_check_and_expires_on_cancel() {
        let (s, dir) = state("early-preview");
        with_counties(&s);
        set_region(&s, "Study", "50007");
        let region = region_json(&s.saved_region().unwrap());
        let size = zone_size(gather::ZonePreview {
            year: 2026,
            zones: 47,
        });
        for kind in ["plan", "fetch"] {
            let (view, _) = s
                .begin_job(kind, vec![], Some(region.clone()), "Checking.", || Ok(()))
                .unwrap();
            assert!(s.data_status()["zone_preview"].is_null());
            lock(&view).zone_preview = Some(size.clone());
            for cmd in ["data_status", "run_status"] {
                assert_eq!(call(&s, cmd, json!({})).unwrap()["zone_preview"], size);
            }
            lock(&view).region = Some(json!({"name":"Other","counties":["50011"]}));
            assert!(s.data_status()["zone_preview"].is_null());
            lock(&view).region = Some(region.clone());
            lock(&view).state = "cancelled".into();
            assert!(s.data_status()["zone_preview"].is_null());
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn size_priority_can_only_pause_the_matching_online_check_with_missing_boundaries() {
        let (s, dir) = state("priority-size");
        with_counties(&s);
        set_region(&s, "Study", "50007");
        let region = region_json(&s.saved_region().unwrap());
        for kind in ["picker", "run", "fetch", "plan"] {
            let (view, cancel) = s
                .begin_job(kind, vec![], Some(region.clone()), "Busy.", || Ok(()))
                .unwrap();
            let id = lock(&view).id;
            let request = |id| {
                call(
                    &s,
                    "data_prioritize_zones",
                    json!({"check_id": id, "region":region}),
                )
            };
            assert!(request(id).is_err());
            lock(&view).steps.push(StepView {
                id: BLOCK_GROUPS.into(),
                title: "Block groups".into(),
                state: "to_download".into(),
            });
            assert!(request(id + 1).is_err());
            assert!(
                call(
                    &s,
                    "data_prioritize_zones",
                    json!({"check_id":id,"region":{"name":"Another","counties":["50011"]}})
                )
                .is_err()
            );
            call(&s, "settings_set", json!({"offline":true})).unwrap();
            assert!(request(id).is_err());
            call(&s, "settings_set", json!({"offline":false})).unwrap();
            assert!(!cancel.is_cancelled());
            assert_eq!(request(id).is_ok(), kind == "plan");
            assert_eq!(cancel.is_cancelled(), kind == "plan");
            lock(&view).state = "cancelled".into();
        }
        let old_id = s.job_view().unwrap().id;
        set_region(&s, "New study", "50011");
        fake(&s, || vec![ok_step(BLOCK_GROUPS)]);
        assert!(
            call(
                &s,
                "data_fetch_zones",
                json!({"check_id":old_id,"region":region})
            )
            .is_err()
        );
        assert_eq!(s.job_view().unwrap().id, old_id);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn size_check_downloads_only_block_groups_then_reviews_every_source() {
        let (s, dir) = state("check-zones-only");
        with_counties(&s);
        set_region(&s, "R", "50007");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        fake(&s, move || {
            ["acs", "tiger-bg", "roads"]
                .map(|id| {
                    let seen = seen.clone();
                    GatherStep::new(id, id, move |session, region| {
                        lock(&seen).push((id, session.mode(), region.name.clone()));
                        Ok(())
                    })
                })
                .into()
        });
        call(&s, "settings_set", json!({"offline":true})).unwrap();
        assert!(
            call(&s, "data_fetch_zones", json!({}))
                .unwrap_err()
                .contains("offline")
        );
        assert!(lock(&calls).is_empty());
        call(&s, "settings_set", json!({"offline":false})).unwrap();
        let marker = br#"{"region":{"name":"Earlier","counties":["50011"]}}"#;
        std::fs::create_dir_all(&s.paths.state_dir).unwrap();
        std::fs::write(s.fetch_marker(), marker).unwrap();
        call(&s, "data_fetch_zones", json!({})).unwrap();
        let status = wait_done(&s);
        assert_eq!(status["job"]["state"], "done", "{status}");
        assert_eq!(status["job"]["steps"].as_array().unwrap().len(), 1);
        assert_eq!(status["job"]["steps"][0]["id"], "tiger-bg");
        assert_eq!(status["report"]["steps"].as_array().unwrap().len(), 3);
        assert_eq!(status["report"]["complete"], true);
        assert_eq!(
            *lock(&calls),
            [
                ("tiger-bg", NetworkMode::Online, "R".to_string()),
                ("acs", NetworkMode::Offline, "R".to_string()),
                ("tiger-bg", NetworkMode::Offline, "R".to_string()),
                ("roads", NetworkMode::Offline, "R".to_string()),
            ]
        );
        assert_eq!(std::fs::read(s.fetch_marker()).unwrap(), marker);
        assert_eq!(status["nces"]["accepted"], false);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn size_check_keeps_earlier_download_errors_and_shows_the_boundary_error() {
        let (s, dir) = state("zone-fetch-error");
        with_counties(&s);
        set_region(&s, "R", "50007");
        fake(&s, || vec![ok_step("roads")]);
        assert!(
            call(&s, "data_fetch_zones", json!({}))
                .unwrap_err()
                .contains("block group")
        );
        assert!(s.job_view().is_none());
        fake(&s, || {
            vec![
                GatherStep::new("roads", "Roads", |_, _| {
                    Err(DataError::Invalid("road failure".into()))
                }),
                ok_step("tiger-bg"),
            ]
        });
        call(&s, "data_fetch", json!({})).unwrap();
        assert_eq!(wait_done(&s)["job"]["state"], "failed");
        fake(&s, || {
            vec![
                GatherStep::new("roads", "Roads", |_, _| {
                    Err(DataError::Invalid("roads still unavailable".into()))
                }),
                GatherStep::new("tiger-bg", "Zones", |_, _| {
                    Err(DataError::Invalid("boundary failure".into()))
                }),
            ]
        });
        call(&s, "data_fetch_zones", json!({})).unwrap();
        let status = wait_done(&s);
        assert_eq!(status["job"]["state"], "failed");
        assert!(
            status["job"]["error"]
                .as_str()
                .unwrap()
                .contains("boundary failure")
        );
        assert_eq!(
            status["report"]["download_errors"][0]["error"],
            "road failure"
        );
        assert!(status["zone_preview"].is_null());
        assert!(!s.fetch_marker().exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// One task at a time: a second is refused, the region cannot change
    /// under a running check, and cancel says whether a task was running.
    #[test]
    fn a_second_task_is_refused_and_the_region_is_fixed_while_one_runs() {
        let (s, dir) = state("refuse");
        with_counties(&s);
        call(&s, "settings_set", json!({ "offline": true })).unwrap();
        set_region(&s, "Region A", "50007");
        let release = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let (r2, c2) = (release.clone(), calls.clone());
        fake(&s, move || {
            vec![gate_step(r2.clone(), c2.clone()), ok_step("after")]
        });
        assert_eq!(
            call(&s, "job_cancel", json!({})).unwrap()["cancelled"],
            false
        );
        let started = call(&s, "data_plan", json!({})).unwrap();
        assert_eq!(started["job"]["state"], "running");

        let e = call(&s, "data_plan", json!({})).unwrap_err();
        assert!(e.starts_with("Another task is still running"), "{e}");
        let e = call(&s, "picker_load", json!({}));
        assert!(
            e.is_ok(),
            "the lists are already loaded, so this starts nothing"
        );
        let e = call(
            &s,
            "region_set",
            json!({ "name": "Region B", "counties": ["50011"] }),
        )
        .unwrap_err();
        assert!(
            e.starts_with("A check for Region A is still running."),
            "{e}"
        );
        assert_eq!(
            call(&s, "region_get", json!({})).unwrap()["region"]["name"],
            "Region A"
        );

        wait_entered(&calls);
        assert_eq!(
            call(&s, "job_cancel", json!({})).unwrap()["cancelled"],
            true
        );
        let st = wait_done(&s);
        assert_eq!(st["job"]["state"], "cancelled");
        assert_eq!(
            st["job"]["message"],
            "The check was stopped before every source was checked."
        );
        // The stopped check's list is marked incomplete.
        assert_eq!(st["report"]["complete"], false);
        assert_eq!(st["report"]["steps"][0]["state"], "cancelled");
        assert_eq!(
            call(&s, "job_cancel", json!({})).unwrap()["cancelled"],
            false
        );
        // With nothing running the region can change, and a task can start.
        set_region(&s, "Region B", "50011");
        call(&s, "data_plan", json!({})).unwrap();
        let st = wait_done(&s);
        assert_eq!(
            (&st["job"]["state"], &st["report"]["complete"]),
            (&json!("done"), &json!(true))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A download writes its marker before it starts, keeps going past a
    /// source that fails, keeps that source's reason, ends as failed, and
    /// removes the marker.
    #[test]
    fn a_download_keeps_each_failure_and_its_marker_until_it_ends() {
        let (s, dir) = state("download");
        with_counties(&s);
        set_region(&s, "Region A", "50007");
        let release = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let ran_after = Arc::new(AtomicUsize::new(0));
        let (r2, c2, a2) = (release.clone(), calls.clone(), ran_after.clone());
        fake(&s, move || {
            let a3 = a2.clone();
            vec![
                GatherStep::new("blocked", "Blocked source", |_, _| {
                    Err(DataError::Invalid(
                        "the proxy refused the connection".into(),
                    ))
                }),
                gate_step(r2.clone(), c2.clone()),
                GatherStep::new("after", "Later source", move |_, _| {
                    a3.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            ]
        });
        let started = call(&s, "data_fetch", json!({})).unwrap();
        assert_eq!(started["job"]["kind"], "fetch");
        // While it runs the marker names the region.
        assert!(s.fetch_marker().is_file());
        let st = call(&s, "data_status", json!({})).unwrap();
        assert_eq!(st["interrupted"]["region"]["name"], "Region A");
        release.store(true, Ordering::SeqCst);
        let st = wait_done(&s);
        assert_eq!(st["job"]["state"], "failed", "{}", st["job"]);
        assert_eq!(
            st["job"]["message"],
            "The download ended, but 1 of 3 sources could not be downloaded. Each reason is listed below."
        );
        let errors = st["report"]["download_errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0]["title"], "Blocked source");
        assert_eq!(errors[0]["error"], "the proxy refused the connection");
        // The failure did not stop the sources after it.
        assert!(ran_after.load(Ordering::SeqCst) >= 1);
        assert!(!s.fetch_marker().exists());
        assert!(st["interrupted"].is_null());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cancelling_a_download_stops_it_and_says_so() {
        let (s, dir) = state("cancel");
        with_counties(&s);
        set_region(&s, "Region A", "50007");
        let release = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        let (r2, c2) = (release.clone(), calls.clone());
        fake(&s, move || {
            vec![gate_step(r2.clone(), c2.clone()), ok_step("after")]
        });
        call(&s, "data_fetch", json!({})).unwrap();
        wait_entered(&calls);
        assert_eq!(
            call(&s, "job_cancel", json!({})).unwrap()["cancelled"],
            true
        );
        let st = wait_done(&s);
        assert_eq!(st["job"]["state"], "cancelled");
        assert_eq!(
            st["job"]["message"],
            "The download was stopped. Files that finished are kept."
        );
        let steps = st["job"]["steps"].as_array().unwrap();
        assert_eq!(
            (&steps[0]["state"], &steps[1]["state"]),
            (&json!("cancelled"), &json!("cancelled"))
        );
        assert!(!s.fetch_marker().exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The marker is written before the task is registered. When it could
    /// not be written the task once stayed "running (starting)" for good.
    #[test]
    fn a_marker_that_cannot_be_written_leaves_no_task_behind() {
        let (s, dir) = state("marker-fail");
        with_counties(&s);
        set_region(&s, "Region A", "50007");
        fake(&s, || vec![ok_step("only")]);
        // A folder where the marker file goes makes the write fail.
        std::fs::create_dir_all(s.fetch_marker()).unwrap();
        let e = call(&s, "data_fetch", json!({})).unwrap_err();
        assert!(e.contains("cannot write"), "{e}");
        assert!(call(&s, "job_status", json!({})).unwrap()["job"].is_null());
        // A check can still start and finish.
        call(&s, "data_plan", json!({})).unwrap();
        assert_eq!(wait_done(&s)["job"]["state"], "done");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A panic in a task once left it "running" until the app restarted.
    #[test]
    fn a_task_that_panics_ends_as_failed_and_the_next_task_can_start() {
        let (s, dir) = state("panic");
        with_counties(&s);
        call(&s, "settings_set", json!({ "offline": true })).unwrap();
        set_region(&s, "Region A", "50007");
        fake(&s, || {
            vec![GatherStep::new("bad", "Damaged source", |_, _| {
                panic!("a damaged file broke the reader")
            })]
        });
        call(&s, "data_plan", json!({})).unwrap();
        let st = wait_done(&s);
        assert_eq!(st["job"]["state"], "failed");
        assert_eq!(
            st["job"]["message"],
            "The task stopped because of an error inside the app."
        );
        assert_eq!(
            st["job"]["error"],
            "Internal error: a damaged file broke the reader"
        );
        fake(&s, || vec![ok_step("fine")]);
        call(&s, "data_plan", json!({})).unwrap();
        assert_eq!(wait_done(&s)["job"]["state"], "done");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The interrupted-download notice belongs to the region that was
    /// downloading, and a finished check with nothing left to download for
    /// that region clears it.
    #[test]
    fn an_interrupted_download_is_tied_to_its_region_and_cleared_by_a_clean_check() {
        let (s, dir) = state("marker-region");
        with_counties(&s);
        call(&s, "settings_set", json!({ "offline": true })).unwrap();
        fake(&s, || vec![ok_step("only")]);
        set_region(&s, "Region A", "50007");
        s.write_state(
            MARKER_FILE,
            &json!({ "region": { "name": "Region A", "counties": ["50007"] }, "started_utc": "2026-11-14T18:00:00Z" }),
        )
        .unwrap();
        // Another region: the marker still names Region A, and a clean
        // check for the other region leaves it alone.
        set_region(&s, "Region B", "50011");
        call(&s, "data_plan", json!({})).unwrap();
        let st = wait_done(&s);
        assert_eq!(st["region"]["name"], "Region B");
        assert_eq!(st["interrupted"]["region"]["name"], "Region A");
        assert_eq!(st["interrupted"]["started_utc"], "2026-11-14T18:00:00Z");
        // Back on Region A, a clean check settles it.
        set_region(&s, "Region A", "50007");
        call(&s, "data_plan", json!({})).unwrap();
        let st = wait_done(&s);
        assert!(st["interrupted"].is_null(), "{}", st["interrupted"]);
        assert!(!s.fetch_marker().exists());
        // A marker that cannot be read is still reported, with no region.
        std::fs::write(s.fetch_marker(), "not json").unwrap();
        let st = call(&s, "data_status", json!({})).unwrap();
        assert!(st["interrupted"].is_object() && st["interrupted"]["region"].is_null());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Regression test for the lock order (`inner` before a job's `view`):
    /// status requests from several threads while tasks start, update their
    /// steps, and finish must never block each other for good.
    #[test]
    fn status_requests_during_tasks_do_not_deadlock() {
        let (s, dir) = state("locks");
        with_counties(&s);
        call(&s, "settings_set", json!({ "offline": true })).unwrap();
        set_region(&s, "Region A", "50007");
        fake(&s, || (0..40).map(|i| ok_step(&format!("s{i}"))).collect());
        let s = Arc::new(s);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = s.clone();
        std::thread::spawn(move || {
            let stop = Arc::new(AtomicBool::new(false));
            let pollers: Vec<_> = (0..4)
                .map(|k| {
                    let (s, stop) = (worker.clone(), stop.clone());
                    std::thread::spawn(move || {
                        let cmds = ["data_status", "job_status", "picker_status", "region_get"];
                        while !stop.load(Ordering::SeqCst) {
                            s.dispatch(cmds[k % cmds.len()], &json!({})).unwrap();
                        }
                    })
                })
                .collect();
            let mut finished = 0;
            for _ in 0..60 {
                if worker.dispatch("data_plan", &json!({})).is_ok() {
                    while worker.dispatch("job_status", &json!({})).unwrap()["job"]["state"]
                        == "running"
                    {
                        std::thread::yield_now();
                    }
                    finished += 1;
                }
            }
            stop.store(true, Ordering::SeqCst);
            for p in pollers {
                p.join().unwrap();
            }
            tx.send(finished).unwrap();
        });
        let finished = rx
            .recv_timeout(Duration::from_secs(60))
            .expect("status requests and tasks blocked each other (deadlock)");
        assert_eq!(finished, 60);
        std::fs::remove_dir_all(&dir).ok();
    }
}

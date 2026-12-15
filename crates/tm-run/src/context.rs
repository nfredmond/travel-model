//! The run's shared state: folders, notices, the provenance ledger, timings,
//! progress, cancel, and the stage markers that make resume work.
//!
//! Run folder layout (see [`RunPaths`]):
//!
//! - `inputs/`: the model inputs built for the region.
//! - `results/`: the model's results.
//! - `work/`: what resume needs (stage markers, saved stage results,
//!   per-iteration state). Not an output; left out of the manifest.
//! - top level: `summary.json`, `reality_check.json`, `notices.json`,
//!   `provenance.json`, `run.json`, `timings.json`, `manifest.json`,
//!   `README.txt`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tm_data::{CancelFlag, DataSession, Ledger, NetworkMode, SessionOptions};

use crate::notice::{Notices, RunNotice};
use crate::{Result, RunError, RunEvent, RunOptions, Stage};

/// Folders of a run.
#[derive(Clone, Debug)]
pub struct RunPaths {
    pub root: PathBuf,
    pub inputs: PathBuf,
    pub results: PathBuf,
    pub work: PathBuf,
}

impl RunPaths {
    pub fn new(root: &Path) -> Self {
        RunPaths {
            root: root.to_path_buf(),
            inputs: root.join("inputs"),
            results: root.join("results"),
            work: root.join("work"),
        }
    }

    /// The settings override folder the demand model reads first.
    pub fn configs_override(&self) -> PathBuf {
        self.inputs.join("configs_override")
    }

    fn done_file(&self, stage: Stage) -> PathBuf {
        self.work.join("done").join(format!("{}.json", stage.id()))
    }

    fn notices_file(&self, stage: Stage) -> PathBuf {
        self.work
            .join("notices")
            .join(format!("{}.json", stage.id()))
    }
}

/// Time spent, by stage and by model step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Timings {
    pub stages: Vec<StageTiming>,
    pub steps: Vec<StepTiming>,
    /// Facts about this machine and this run that vary between runs (cache
    /// use, downloads, thread counts), kept out of the hashed outputs.
    pub log: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StageTiming {
    pub stage: String,
    pub seconds: f64,
    /// True when the stage was read back from an earlier run.
    pub resumed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepTiming {
    pub stage: String,
    /// Feedback iteration, from 1, when the step ran inside the loop.
    pub iteration: Option<usize>,
    pub step: String,
    pub seconds: f64,
}

#[derive(Serialize, Deserialize)]
struct DoneMarker {
    stage: String,
    run_key: String,
}

/// The suffix of a file being written (see [`write_with`]). A file left
/// with this suffix is what an interrupted write got to; it is never read.
pub const PARTIAL_SUFFIX: &str = ".partial";

/// The sibling a file is written to before it takes the file's name.
pub fn partial_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(PARTIAL_SUFFIX);
    path.with_file_name(name)
}

/// Writes a file whole or not at all: `fill` writes to a sibling file, which
/// is flushed to disk and then renamed over `path`. A reader, or a resumed
/// run, sees the earlier file or the new one, never a part; when `fill` or
/// the disk fails, the earlier file stays as it was. Creates the folder.
pub fn write_with(
    path: &Path,
    fill: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| RunError::io(d, e))?;
    }
    let partial = partial_path(path);
    let written = (|| -> std::io::Result<()> {
        let mut w = std::io::BufWriter::new(std::fs::File::create(&partial)?);
        fill(&mut w)?;
        let f = w.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()
    })();
    match written.and_then(|()| std::fs::rename(&partial, path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(RunError::io(path, e))
        }
    }
}

/// Writes a file whole or not at all (see [`write_with`]), creating its
/// folder.
pub fn write_file(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    write_with(path, |w| w.write_all(bytes.as_ref()))
}

pub fn read_file(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| RunError::io(path, e))
}

/// Writes a value as pretty JSON with a final newline.
pub fn write_json<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    let mut s = serde_json::to_string_pretty(v).map_err(|e| RunError::io(path, e))?;
    s.push('\n');
    write_file(path, s)
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let b = read_file(path)?;
    serde_json::from_slice(&b).map_err(|e| RunError::io(path, e))
}

/// The run in progress.
pub struct RunContext<'a> {
    pub opts: &'a RunOptions,
    progress: &'a mut dyn FnMut(&RunEvent),
    pub cancel: CancelFlag,
    pub paths: RunPaths,
    /// Every notice so far, in stage order.
    pub notices: Notices,
    stage_notices: Notices,
    /// Every dataset read, across stages.
    pub ledger: Ledger,
    pub timings: Timings,
    /// Identifies the inputs that decide results (region, seed, loop
    /// settings, pack, version, and the build's source code); a resumed run
    /// must match it.
    pub run_key: String,
    /// The label every table and file written from here on carries:
    /// [`crate::MODEL_STATUS`], or, in a run that adjusts its constants,
    /// [`crate::adjust::PROVISIONAL_STATUS`] until the adjustment ends and
    /// the adjusted label after it.
    pub model_status: String,
    /// The folder of adjusted coefficient files the demand model reads
    /// first, while the run uses adjusted constants ([`crate::adjust`]).
    pub adjusted_config: Option<PathBuf>,
    current: Option<(Stage, Instant)>,
}

impl<'a> RunContext<'a> {
    /// Checks the options, prepares the run folder, and reads what an
    /// earlier run left when resuming.
    pub fn open(
        opts: &'a RunOptions,
        progress: &'a mut dyn FnMut(&RunEvent),
        cancel: &CancelFlag,
    ) -> Result<Self> {
        if opts.counties.is_empty() {
            return Err(RunError::Usage(
                "name at least one county by its five-digit FIPS code, for example --county 06057"
                    .into(),
            ));
        }
        for c in &opts.counties {
            tm_data::CountyFips::from_geoid(c).map_err(|e| {
                RunError::Usage(format!(
                    "{c} is not a county FIPS code (two-digit state and three-digit county): {e}"
                ))
            })?;
        }
        if !opts.pack_dir.join("pack.json").is_file() {
            return Err(RunError::Usage(format!(
                "no model pack at {} (expected pack.json there); pass --pack",
                opts.pack_dir.display()
            )));
        }
        if let Some(why) = crate::options::refusal(opts) {
            return Err(RunError::Usage(why.into()));
        }
        let f = &opts.feedback;
        if f.max_iterations == 0 || !f.converge_percent.is_finite() || f.converge_percent <= 0.0 {
            return Err(RunError::Usage(
                "the feedback loop needs at least one iteration and a finite, positive convergence percent"
                    .into(),
            ));
        }
        if f.households_per_chunk == 0
            || f.choosers_per_chunk == 0
            || f.assignment_max_iterations == 0
        {
            return Err(RunError::Usage(
                "chunk sizes and the assignment iteration cap must be at least 1".into(),
            ));
        }
        if f.sample_shares.iter().any(|s| !(*s > 0.0 && *s <= 1.0)) {
            return Err(RunError::Usage(
                "sample shares must be above 0 and at most 1".into(),
            ));
        }
        let paths = RunPaths::new(&opts.out_dir);
        let run_key = run_key(opts)?;
        let run_json = paths.root.join("run.json");
        let exists = paths.root.is_dir()
            && std::fs::read_dir(&paths.root)
                .map(|mut d| d.next().is_some())
                .unwrap_or(false);
        if exists && opts.overwrite {
            if !is_run_folder(&run_json) {
                return Err(RunError::Usage(format!(
                    "{} is not empty and is not a run of this program (it has no run.json written by travel-model), so --overwrite deletes nothing there; choose an empty folder or a run folder",
                    paths.root.display()
                )));
            }
            for sub in ["inputs", "results", "work"] {
                let p = paths.root.join(sub);
                if p.exists() {
                    std::fs::remove_dir_all(&p).map_err(|e| RunError::io(&p, e))?;
                }
            }
            for f in [
                "run.json",
                "summary.json",
                crate::check::CHECK_FILE,
                "notices.json",
                "provenance.json",
                "timings.json",
                "manifest.json",
                "README.txt",
            ] {
                let p = paths.root.join(f);
                if p.exists() {
                    std::fs::remove_file(&p).map_err(|e| RunError::io(&p, e))?;
                }
            }
        } else if exists && !opts.resume {
            return Err(RunError::Usage(format!(
                "{} is not empty; pass --resume to continue the run there, --overwrite to start it over, or choose another folder",
                paths.root.display()
            )));
        } else if exists && opts.resume {
            if run_json.is_file() {
                let prev: serde_json::Value = read_json(&run_json)?;
                if prev["run_key"].as_str() != Some(run_key.as_str()) {
                    return Err(RunError::Usage(format!(
                        "{} holds a run with other settings (region, seed, loop settings, pack, or a different build of the program); start a new folder or pass --overwrite",
                        paths.root.display()
                    )));
                }
            } else {
                return Err(RunError::Usage(format!(
                    "{} has no run.json, so there is no run to resume there",
                    paths.root.display()
                )));
            }
        }
        std::fs::create_dir_all(&paths.work).map_err(|e| RunError::io(&paths.work, e))?;
        // The cache is this machine's, so it stays out of run.json and the
        // run key; a resumed run must still read the cache the run began on,
        // or its later stages would read other data than its earlier ones.
        let cache = cache_identity(&opts.cache_dir);
        let resume_file = paths.work.join("resume.json");
        if opts.resume
            && let Ok(prev) = read_json::<ResumeRecord>(&resume_file)
            && prev.cache_dir != cache
        {
            return Err(RunError::Usage(format!(
                "{} was started on the data cache at {}, and this request names {}; resume it with the same cache (--cache), or start a new folder",
                paths.root.display(),
                prev.cache_dir,
                cache
            )));
        }
        write_json(&resume_file, &ResumeRecord { cache_dir: cache })?;
        // What earlier stages recorded about the data they read (see
        // [`RunContext::record_data`]) stays in run.json on resume.
        let mut record = run_record(opts, &run_key)?;
        if opts.resume
            && let Ok(prev) = read_json::<serde_json::Value>(&run_json)
            && let Some(data) = prev.get("data")
        {
            record["data"] = data.clone();
        }
        write_json(&run_json, &record)?;
        let mut ctx = RunContext {
            opts,
            progress,
            cancel: cancel.clone(),
            paths,
            notices: Notices::default(),
            stage_notices: Notices::default(),
            ledger: Ledger::default(),
            timings: Timings::default(),
            run_key,
            model_status: if opts.adjust_constants {
                crate::adjust::PROVISIONAL_STATUS.to_string()
            } else {
                crate::MODEL_STATUS.to_string()
            },
            adjusted_config: None,
            current: None,
        };
        let lp = ctx.paths.work.join("ledger.json");
        if opts.resume && lp.is_file() {
            ctx.ledger = read_json(&lp)?;
        }
        Ok(ctx)
    }

    pub fn emit(&mut self, e: RunEvent) {
        (self.progress)(&e);
    }

    /// Reports progress inside the current stage.
    pub fn step(&mut self, message: impl Into<String>, done: usize, total: usize) {
        if let Some((stage, _)) = self.current {
            let e = RunEvent::Progress {
                stage,
                message: message.into(),
                done,
                total,
            };
            (self.progress)(&e);
        }
    }

    pub fn stage(&self) -> Stage {
        self.current.map(|c| c.0).unwrap_or(Stage::FetchData)
    }

    /// Stops with `Cancelled` when the caller asked.
    pub fn check_cancel(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            Err(RunError::Cancelled {
                stage: self.stage(),
            })
        } else {
            Ok(())
        }
    }

    /// Whether an earlier run of this folder finished the stage.
    pub fn is_done(&self, stage: Stage) -> bool {
        if !self.opts.resume {
            return false;
        }
        match read_json::<DoneMarker>(&self.paths.done_file(stage)) {
            Ok(m) => m.run_key == self.run_key && m.stage == stage.id(),
            Err(_) => false,
        }
    }

    pub fn begin(&mut self, stage: Stage) -> Result<()> {
        self.check_cancel()
            .map_err(|_| RunError::Cancelled { stage })?;
        self.current = Some((stage, Instant::now()));
        self.stage_notices = Notices::default();
        self.emit(RunEvent::StageStarted {
            stage,
            index: stage.index(),
            count: Stage::ALL.len(),
        });
        // A finished stage's notices come back with it. So do those of an
        // interrupted feedback loop: it resumes from its last finished
        // iteration, and what the earlier attempt reported (students recoded
        // before the first iteration, for one) is not raised again. Any other
        // unfinished stage starts over and raises its notices again.
        let p = self.paths.notices_file(stage);
        if self.opts.resume && (self.is_done(stage) || stage == Stage::FeedbackLoop) {
            if p.is_file() {
                let ns: Notices = read_json(&p)?;
                for n in ns.items {
                    self.stage_notices.push(n.clone());
                    self.notices.push(n);
                }
            }
        } else if p.is_file() {
            std::fs::remove_file(&p).map_err(|e| RunError::io(&p, e))?;
        }
        Ok(())
    }

    /// Marks the current stage finished and saves what resume needs.
    pub fn finish(&mut self, stage: Stage) -> Result<()> {
        let (s, t0) = self.current.take().expect("a stage is running");
        debug_assert_eq!(s, stage);
        let seconds = t0.elapsed().as_secs_f64();
        let resumed = self.is_done(stage);
        self.timings.stages.push(StageTiming {
            stage: stage.id().into(),
            seconds,
            resumed,
        });
        write_json(&self.paths.notices_file(stage), &self.stage_notices)?;
        write_json(&self.paths.work.join("ledger.json"), &self.ledger)?;
        write_json(
            &self.paths.done_file(stage),
            &DoneMarker {
                stage: stage.id().into(),
                run_key: self.run_key.clone(),
            },
        )?;
        self.emit(RunEvent::StageFinished { stage, seconds });
        Ok(())
    }

    /// Adds a notice to the current stage.
    pub fn notice(&mut self, n: RunNotice) {
        if self.stage_notices.items.contains(&n) {
            return;
        }
        self.stage_notices.push(n.clone());
        self.notices.push(n.clone());
        // Saved as raised, so a run stopped inside a stage keeps what the
        // stage reported. `finish` writes the file again and reports a
        // failure to write it.
        if let Some((stage, _)) = self.current {
            let _ = write_json(&self.paths.notices_file(stage), &self.stage_notices);
        }
        self.emit(RunEvent::Notice(n));
    }

    /// Records a fact about the data a stage read under `data.<key>` in
    /// run.json: what a planner needs to tell which data a run used (the
    /// OpenStreetMap extract's date and checksum, for one). Facts about when
    /// or how a file was downloaded belong in provenance.json instead.
    pub fn record_data(&self, key: &str, value: serde_json::Value) -> Result<()> {
        let path = self.paths.root.join("run.json");
        let mut record: serde_json::Value = read_json(&path)?;
        if !record.get("data").is_some_and(|d| d.is_object()) {
            record["data"] = serde_json::json!({});
        }
        record["data"][key] = value;
        write_json(&path, &record)
    }

    /// Sets the label every later table and file carries, and writes it to
    /// run.json's `model_status`.
    pub fn set_model_status(&mut self, label: &str) -> Result<()> {
        self.model_status = label.to_string();
        let path = self.paths.root.join("run.json");
        let mut record: serde_json::Value = read_json(&path)?;
        record["model_status"] = serde_json::json!(label);
        write_json(&path, &record)
    }

    pub fn info(&mut self, topic: &str, message: impl Into<String>) {
        let n = RunNotice::info(self.stage().id(), topic, message);
        self.notice(n);
    }

    pub fn warning(&mut self, topic: &str, message: impl Into<String>) {
        let n = RunNotice::warning(self.stage().id(), topic, message);
        self.notice(n);
    }

    /// A data session on the run's cache. `online` false reads only the
    /// cache.
    pub fn session(&self, online: bool) -> Result<DataSession> {
        let mut o = SessionOptions::new(&self.opts.cache_dir);
        o.mode = if online && !self.opts.offline {
            NetworkMode::Online
        } else {
            NetworkMode::Offline
        };
        let mut s = DataSession::new(o).map_err(|e| RunError::Data {
            message: format!(
                "the data cache at {} cannot be used: {e}",
                self.opts.cache_dir.display()
            ),
            missing: Vec::new(),
        })?;
        s.fetcher_mut().set_cancel_flag(self.cancel.clone());
        if let Some(cb) = &self.opts.download_progress {
            let cb = cb.clone();
            s.set_progress(Some(Box::new(move |p| cb(p))));
        }
        Ok(s)
    }

    /// Adds a session's ledger (records and notices) to the run's.
    pub fn take_ledger(&mut self, s: &mut DataSession) {
        let l = s.take_ledger();
        let stage = self.stage().id().to_string();
        for n in &l.notices {
            self.notice(crate::notice::from_data(&stage, n));
        }
        self.ledger.merge(l);
    }

    /// Records a step's time.
    pub fn time_step(&mut self, iteration: Option<usize>, step: &str, seconds: f64) {
        self.timings.steps.push(StepTiming {
            stage: self.stage().id().into(),
            iteration,
            step: step.into(),
            seconds,
        });
    }

    /// A file under `work/state/`.
    pub fn state_path(&self, name: &str) -> PathBuf {
        self.paths.work.join("state").join(name)
    }
}

/// Whether `run_json` is the record of a run this program wrote. Only such a
/// folder may be deleted by `--overwrite`.
fn is_run_folder(run_json: &Path) -> bool {
    read_json::<serde_json::Value>(run_json)
        .ok()
        .and_then(|v| {
            v.get("program")
                .and_then(|p| p.as_str())
                .map(str::to_string)
        })
        .is_some_and(|p| p == "travel-model")
}

/// SHA-256 of every file under a folder, in sorted relative-path order.
pub fn folder_digest(dir: &Path) -> Result<String> {
    let mut files = Vec::new();
    list_files(dir, dir, &mut files)?;
    files.sort();
    let mut h = tm_data::sha256::Sha256::new();
    for rel in files {
        let (d, _) = tm_data::sha256::sha256_file(&dir.join(&rel))
            .map_err(|e| RunError::io(&dir.join(&rel), e))?;
        h.update(rel.as_bytes());
        h.update(b"\0");
        h.update(d.as_bytes());
        h.update(b"\n");
    }
    Ok(h.finalize_hex())
}

/// A saved model or pack may be copied from another machine. Do not
/// traverse links or junctions when enumerating the files it contains.
pub(crate) fn check_member(root: &Path, path: &Path, meta: &std::fs::Metadata) -> Result<()> {
    if !meta.is_file() && !meta.is_dir() {
        return Err(RunError::Usage(format!(
            "Expected an ordinary file or folder at {}.",
            path.display()
        )));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        // Cloud-backed files can also be reparse points. A junction
        // redirects the path, while a local placeholder keeps its name.
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            let resolved = path.canonicalize().map_err(|e| RunError::io(path, e))?;
            let base = root.canonicalize().map_err(|e| RunError::io(root, e))?;
            if !path
                .strip_prefix(root)
                .is_ok_and(|rel| resolved == base.join(rel))
            {
                return Err(RunError::Usage(format!(
                    "Cannot verify a redirected path at {}.",
                    path.display()
                )));
            }
        }
    }
    #[cfg(not(windows))]
    let _ = root;
    Ok(())
}

/// Relative paths (forward slashes) of every file under `dir`.
pub fn list_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    let rd = std::fs::read_dir(dir).map_err(|e| RunError::io(dir, e))?;
    let mut entries: Vec<PathBuf> = rd
        .map(|e| {
            e.map(|entry| entry.path())
                .map_err(|e| RunError::io(dir, e))
        })
        .collect::<Result<_>>()?;
    entries.sort();
    for p in entries {
        let meta = std::fs::symlink_metadata(&p).map_err(|e| RunError::io(&p, e))?;
        check_member(root, &p, &meta)?;
        if meta.is_dir() {
            list_files(root, &p, out)?;
        } else if p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(PARTIAL_SUFFIX))
        {
            // What an interrupted write left; never a file of the run.
        } else {
            let rel = p
                .strip_prefix(root)
                .expect("under root")
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push(rel);
        }
    }
    Ok(())
}

fn run_key(opts: &RunOptions) -> Result<String> {
    let pack = folder_digest(&opts.pack_dir)?;
    let key = serde_json::json!({
        "counties": crate::data::county_codes(&opts.counties),
        "seed": opts.seed,
        "feedback": opts.feedback,
        "pack_sha256": pack,
        "version": crate::VERSION,
        "build": crate::BUILD_ID,
        "nces_private_schools": opts.accept_nces_data_usage_agreement,
    });
    // Only a run that adjusts its constants names the adjustment, so the key
    // of every other run is what it was before the option existed.
    let mut key = key;
    if opts.adjust_constants {
        key["adjust_constants"] = crate::adjust::settings_json();
    }
    // Likewise each option of crate::options, only when one is on.
    if let Some(o) = crate::options::record_json(opts) {
        key[crate::options::RECORD_KEY] = o;
    }
    Ok(tm_data::sha256::sha256_hex(key.to_string().as_bytes()))
}

/// What resume checks that is this machine's and so not in run.json.
#[derive(Serialize, Deserialize)]
struct ResumeRecord {
    cache_dir: String,
}

/// The cache folder as one comparable text: its full path when it exists.
fn cache_identity(dir: &Path) -> String {
    std::fs::canonicalize(dir)
        .unwrap_or_else(|_| dir.to_path_buf())
        .display()
        .to_string()
}

/// What `run.json` records: everything that decides results, nothing about
/// the machine.
fn run_record(opts: &RunOptions, key: &str) -> Result<serde_json::Value> {
    let pack: serde_json::Value = read_json(&opts.pack_dir.join("pack.json"))?;
    // Preserve the source and limits alongside results. The next installation
    // may have a different pack, or the run may be opened without its pack.
    let mut facts = serde_json::Map::new();
    for field in [
        "name",
        "title",
        "status",
        "coefficients_origin",
        "estimation_survey",
        "region",
        "dollar_year",
        "known_limits",
        "notes",
        "source",
        "license",
    ] {
        if let Some(value) = pack.get(field) {
            facts.insert(field.into(), value.clone());
        }
    }
    let mut record = serde_json::json!({
        "program": "travel-model",
        "version": crate::VERSION,
        "build": crate::BUILD_ID,
        "counties": crate::data::county_codes(&opts.counties),
        "seed": opts.seed,
        "feedback": opts.feedback,
        "include_private_schools": opts.accept_nces_data_usage_agreement,
        "model_pack": {
            "name": pack.get("name").cloned().unwrap_or(serde_json::Value::Null),
            "sha256_of_files": folder_digest(&opts.pack_dir)?,
            "facts": facts,
        },
        "model_status": crate::MODEL_STATUS,
        "run_key": key,
    });
    // A run that adjusts its constants says so, and with which settings;
    // every other run's record is what it was before the option existed.
    if opts.adjust_constants {
        record["constant_adjustment"] = crate::adjust::settings_json();
        record["model_status"] = serde_json::json!(crate::adjust::PROVISIONAL_STATUS);
    }
    // The options that change results, inside the results hash; absent
    // when every option is off.
    if let Some(o) = crate::options::record_json(opts) {
        record[crate::options::RECORD_KEY] = o;
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tm-run-context-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_failed_write_leaves_the_earlier_file_whole() {
        let dir = scratch("atomic");
        let p = dir.join("state.json");
        write_file(&p, "the first whole file").unwrap();
        let r = write_with(&p, |w| {
            w.write_all(b"half of the sec")?;
            w.flush()?;
            Err(std::io::Error::other("the disk filled"))
        });
        assert!(r.is_err());
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "the first whole file",
            "a write that fails must not touch the file it was replacing"
        );
        write_file(&p, "the second whole file").unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "the second whole file"
        );
        let mut files = Vec::new();
        list_files(&dir, &dir, &mut files).unwrap();
        assert_eq!(
            files,
            vec!["state.json".to_string()],
            "no partial file stays"
        );
        // A partial file an interrupted run left is not a file of the run.
        std::fs::write(partial_path(&dir.join("trips.csv")), "cut sho").unwrap();
        let mut files = Vec::new();
        list_files(&dir, &dir, &mut files).unwrap();
        assert_eq!(files, vec!["state.json".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn options(dir: &Path) -> RunOptions {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1");
        RunOptions::new(
            vec!["50007".into()],
            dir.join("run"),
            dir.join("cache"),
            pack,
        )
    }

    #[test]
    fn notices_of_an_interrupted_loop_come_back_on_resume() {
        let dir = scratch("notices");
        let mut opts = options(&dir);
        let cancel = CancelFlag::new();
        let text = "2071 persons the population builder made university students are modeled as non-students.";
        {
            let mut sink = |_: &RunEvent| {};
            let mut ctx = RunContext::open(&opts, &mut sink, &cancel).unwrap();
            ctx.begin(Stage::BuildZones).unwrap();
            ctx.info("zones", "a builder stage's notice");
            ctx.begin(Stage::FeedbackLoop).unwrap();
            ctx.warning("students-outside", text);
            // The run stops here, inside the loop: no `finish`.
        }
        opts.resume = true;
        let mut sink = |_: &RunEvent| {};
        let mut ctx = RunContext::open(&opts, &mut sink, &cancel).unwrap();
        // A builder stage that was not finished starts over, without the
        // interrupted attempt's notices.
        ctx.begin(Stage::BuildZones).unwrap();
        assert!(ctx.notices.items.is_empty(), "{:?}", ctx.notices.items);
        // The loop resumes mid-way, so what it reported comes back.
        ctx.begin(Stage::FeedbackLoop).unwrap();
        let count = |ctx: &RunContext<'_>| {
            ctx.notices
                .items
                .iter()
                .filter(|n| n.topic == "students-outside" && n.message == text)
                .count()
        };
        assert_eq!(
            count(&ctx),
            1,
            "the warning of the interrupted loop is kept"
        );
        // Raised again by the resumed loop, it is still listed once.
        ctx.warning("students-outside", text);
        assert_eq!(count(&ctx), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_marker_belongs_to_one_stage_of_one_run() {
        let dir = scratch("marker-stage");
        let mut opts = options(&dir);
        let cancel = CancelFlag::new();
        let mut sink = |_: &RunEvent| {};
        RunContext::open(&opts, &mut sink, &cancel).unwrap();
        opts.resume = true;
        let ctx = RunContext::open(&opts, &mut sink, &cancel).unwrap();
        let path = ctx.paths.done_file(Stage::BuildNetworks);
        for (stage, key, done) in [
            (Stage::BuildLandUse, ctx.run_key.as_str(), false),
            (Stage::BuildNetworks, "other", false),
            (Stage::BuildNetworks, ctx.run_key.as_str(), true),
        ] {
            write_json(
                &path,
                &serde_json::json!({"stage":stage.id(),"run_key":key}),
            )
            .unwrap();
            assert_eq!(ctx.is_done(Stage::BuildNetworks), done);
        }
        write_file(&path, [0u8; 32]).unwrap();
        assert!(!ctx.is_done(Stage::BuildNetworks));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn run_identity_uses_the_same_county_set_as_the_model() {
        let dir = scratch("county-set");
        let mut opts = options(&dir);
        opts.counties = vec!["33019".into(), "50027".into()];
        let key = run_key(&opts).unwrap();
        let record = run_record(&opts, &key).unwrap();
        assert_eq!(record["counties"], serde_json::json!(["33019", "50027"]));
        for codes in [
            vec!["50027".into(), "33019".into()],
            vec!["33019".into(), "50027".into(), "33019".into()],
        ] {
            opts.counties = codes;
            assert_eq!(run_key(&opts).unwrap(), key);
            assert_eq!(run_record(&opts, &key).unwrap(), record);
            let region = crate::data::region_of(&opts.counties, None).unwrap();
            assert_eq!(region.name, "Counties 33019, 50027");
            assert_eq!(region.counties().count(), 2);
        }
        opts.counties = vec!["33019".into(), "50023".into()];
        assert_ne!(run_key(&opts).unwrap(), key);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn run_records_the_donor_units_sources_and_limits_with_its_digest() {
        let dir = scratch("record-model");
        let opts = options(&dir);
        let record = run_record(&opts, "example").unwrap();
        let stored = &record["model_pack"];
        let manifest: serde_json::Value = read_json(&opts.pack_dir.join("pack.json")).unwrap();
        for key in [
            "name",
            "title",
            "status",
            "coefficients_origin",
            "estimation_survey",
            "region",
            "dollar_year",
            "known_limits",
            "notes",
            "source",
            "license",
        ] {
            assert!(manifest.get(key).is_some(), "missing {key}");
            assert_eq!(stored["facts"][key], manifest[key], "{key}");
        }
        assert_eq!(
            stored["sha256_of_files"],
            folder_digest(&opts.pack_dir).unwrap()
        );
        assert!(stored["facts"].get("options").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn resume_needs_the_same_build_and_the_same_cache() {
        let dir = scratch("resume");
        let mut opts = options(&dir);
        let cancel = CancelFlag::new();
        let mut sink = |_: &RunEvent| {};
        let key = RunContext::open(&opts, &mut sink, &cancel).unwrap().run_key;
        let run_json = opts.out_dir.join("run.json");
        let record: serde_json::Value = read_json(&run_json).unwrap();
        assert_eq!(record["build"], crate::BUILD_ID, "run.json names the build");
        assert_eq!(crate::BUILD_ID.len(), 32);
        // The same request resumes.
        opts.resume = true;
        let mut sink = |_: &RunEvent| {};
        let ctx = RunContext::open(&opts, &mut sink, &cancel).unwrap();
        // A fact a stage recorded about its data stays in run.json.
        ctx.record_data("openstreetmap", serde_json::json!({"sha256": "abc"}))
            .unwrap();
        let mut sink = |_: &RunEvent| {};
        RunContext::open(&opts, &mut sink, &cancel).unwrap();
        let record: serde_json::Value = read_json(&run_json).unwrap();
        assert_eq!(record["data"]["openstreetmap"]["sha256"], "abc");
        // Another cache does not resume it.
        let mut other = opts.clone();
        other.cache_dir = dir.join("another cache");
        let mut sink = |_: &RunEvent| {};
        let e = RunContext::open(&other, &mut sink, &cancel).err().unwrap();
        assert_eq!(e.exit_code(), 2);
        assert!(e.to_string().contains("same cache"), "{e}");
        // Nor does another build: its run key was made with its own identity.
        let mut record: serde_json::Value = read_json(&run_json).unwrap();
        let key_of = |build: &str| {
            let k = serde_json::json!({
                "counties": ["50007"],
                "seed": opts.seed,
                "feedback": opts.feedback,
                "pack_sha256": record["model_pack"]["sha256_of_files"],
                "version": crate::VERSION,
                "build": build,
                "nces_private_schools": false,
            });
            tm_data::sha256::sha256_hex(k.to_string().as_bytes())
        };
        assert_eq!(
            key_of(crate::BUILD_ID),
            key,
            "the run key is made from the request and this build's identity"
        );
        let other_key = key_of(&"0".repeat(32));
        assert_ne!(other_key, key);
        record["run_key"] = serde_json::json!(other_key);
        write_json(&run_json, &record).unwrap();
        let mut sink = |_: &RunEvent| {};
        let e = RunContext::open(&opts, &mut sink, &cancel).err().unwrap();
        assert!(e.to_string().contains("different build"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `results_sha256` leaves the build identity out: two run folders that
    /// differ only in the build that wrote them give the same hash, and a
    /// change to anything else the hash covers still moves it.
    #[test]
    fn the_results_hash_leaves_the_build_identity_out() {
        let dir = scratch("build-hash");
        let opts = options(&dir);
        let cancel = CancelFlag::new();
        let mut sink = |_: &RunEvent| {};
        RunContext::open(&opts, &mut sink, &cancel).unwrap();
        // run.json as this build writes it.
        let record: serde_json::Value = read_json(&opts.out_dir.join("run.json")).unwrap();
        assert_eq!(record["build"], crate::BUILD_ID);
        // The same run from another build: its own identity, and the run key
        // made with it, as `run_key` would make it.
        let other_build = "0".repeat(32);
        let mut key = serde_json::json!({
            "counties": ["50007"],
            "seed": opts.seed,
            "feedback": opts.feedback,
            "pack_sha256": record["model_pack"]["sha256_of_files"],
            "version": crate::VERSION,
            "build": other_build,
            "nces_private_schools": false,
        });
        let mut other = record.clone();
        other["build"] = serde_json::json!(other_build);
        other["run_key"] =
            serde_json::json!(tm_data::sha256::sha256_hex(key.to_string().as_bytes()));
        assert_ne!(other["run_key"], record["run_key"]);
        let folder = |name: &str, run: &serde_json::Value| {
            let f = dir.join(name);
            std::fs::create_dir_all(f.join("results")).unwrap();
            write_json(&f.join("run.json"), run).unwrap();
            write_file(&f.join("results").join("trips.csv"), "trip_id\n1\n").unwrap();
            f
        };
        let a = folder("this-build", &record);
        let b = folder("other-build", &other);
        assert_ne!(
            read_file(&a.join("run.json")).unwrap(),
            read_file(&b.join("run.json")).unwrap()
        );
        let hash_a = crate::outputs::write_manifest_for(&a).unwrap();
        assert_eq!(
            crate::outputs::write_manifest_for(&b).unwrap(),
            hash_a,
            "a change of build alone moved the results hash"
        );

        // The manifest lists run.json's own checksum and the one the hash
        // counted, which is the file without the two values.
        let m: serde_json::Value = read_json(&b.join("manifest.json")).unwrap();
        let entry = m["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "run.json")
            .unwrap()
            .clone();
        let text = String::from_utf8(read_file(&b.join("run.json")).unwrap()).unwrap();
        let stripped = crate::outputs::run_json_without_build(&text);
        assert_eq!(entry["repeats"], true);
        assert_eq!(
            entry["sha256_without_build"],
            tm_data::sha256::sha256_hex(stripped.as_bytes())
        );
        assert_ne!(entry["sha256_without_build"], entry["sha256"]);
        let left: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert!(left.get("build").is_none() && left.get("run_key").is_none());
        let mut want = record.clone();
        let o = want.as_object_mut().unwrap();
        o.remove("build");
        o.remove("run_key");
        assert_eq!(left, want, "nothing else is left out");

        // A change to a hashed input still moves the hash: the seed in
        // run.json (with the run key it makes)...
        let mut reseeded = other.clone();
        reseeded["seed"] = serde_json::json!(opts.seed + 1);
        key["seed"] = serde_json::json!(opts.seed + 1);
        reseeded["run_key"] =
            serde_json::json!(tm_data::sha256::sha256_hex(key.to_string().as_bytes()));
        write_json(&b.join("run.json"), &reseeded).unwrap();
        assert_ne!(crate::outputs::write_manifest_for(&b).unwrap(), hash_a);
        // ... and a model result.
        write_json(&b.join("run.json"), &other).unwrap();
        assert_eq!(crate::outputs::write_manifest_for(&b).unwrap(), hash_a);
        write_file(&b.join("results").join("trips.csv"), "trip_id\n2\n").unwrap();
        assert_ne!(crate::outputs::write_manifest_for(&b).unwrap(), hash_a);

        // A member named "build" inside another member is not touched.
        let nested = "{\n  \"build\": \"x\",\n  \"data\": {\n    \"build\": \"kept\"\n  },\n  \"run_key\": \"y\"\n}\n";
        assert_eq!(
            crate::outputs::run_json_without_build(nested),
            "{\n  \"data\": {\n    \"build\": \"kept\"\n  }\n}\n"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

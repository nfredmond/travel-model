//! Tests of the run and results commands. The model itself is replaced by a
//! stand-in that reports the same events, honors cancel and resume, and
//! writes a small run folder, so these tests take milliseconds; one test
//! calls the real `tm_run::run` far enough to prove it is the function the
//! app calls.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Duration;

use super::super::{BuildInfo, Paths};
use super::*;
use crate::ledger;

thread_local! {
    /// Folders `run_show_folder` was asked to open on this thread.
    pub static SHOWN: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

const STATUS: &str = tm_run::MODEL_STATUS;

#[test]
fn simultaneous_downloads_finish_and_stop_independently() {
    let mut active = Downloads::new();
    let report = |active: &mut Downloads, slot, label, bytes_done, bytes_total| {
        update_downloads(
            active,
            &tm_data::Progress {
                slot,
                label,
                bytes_done,
                bytes_total,
            },
        );
    };
    report(&mut active, 0, "Census", 2, None);
    report(&mut active, 1, "Schools", 4, Some(10));
    report(&mut active, 2, "Roads", 8, Some(40));
    report(&mut active, 1, "Schools", 7, Some(10));
    let display = serde_json::to_value(&active).unwrap();
    assert_eq!(display["0"]["label"], "Census");
    assert!(display["0"]["bytes_total"].is_null());
    assert_eq!(display["1"]["bytes_done"], 7);
    assert_eq!(display["2"]["bytes_total"], 40);
    report(&mut active, 0, "Census", 9, Some(9));
    report(&mut active, 1, "Schools", 0, Some(0));
    assert_eq!(active.len(), 1);
    assert_eq!(active[&2].label, "Roads");
    report(&mut active, 2, "Roads", 40, Some(40));
    assert!(active.is_empty());
}

fn build() -> BuildInfo {
    BuildInfo {
        name: "Travel Model".into(),
        version: "0.1.0".into(),
        identifier: "io.github.nfredmond.travel-model".into(),
        ledger: ledger::parse(""),
        third_party_notices: String::new(),
    }
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tm-app-runs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An app on `dir` with a pack folder (empty but for `pack.json`) and
/// Chittenden County saved as the region.
fn app(dir: &Path) -> AppState {
    let pack = dir.join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(
        pack.join("pack.json"),
        r#"{"name":"mtc-tm1","title":"A test pack","region":"A test region","estimation_survey":"[VERIFY: survey]","known_limits":["No work-from-home model."]}"#,
    )
    .unwrap();
    let paths = Paths {
        state_dir: dir.join("state"),
        cache_dir: dir.join("cache"),
        runs_dir: dir.join("runs"),
        pack_dir: Some(pack),
    };
    let s = AppState::new(build(), "browser", paths);
    let region = tm_data::Region::new(
        "Chittenden County, VT",
        vec![tm_data::CountyFips::from_geoid("50007").unwrap()],
    )
    .unwrap();
    s.write_state("region.json", &region).unwrap();
    s
}

fn call(s: &AppState, cmd: &str, args: Value) -> Result<Value, String> {
    s.dispatch(cmd, &args)
}

/// Polls until the task ends and returns `run_status`.
fn wait_done(s: &AppState) -> Value {
    let start = Instant::now();
    loop {
        let st = call(s, "run_status", json!({})).unwrap();
        if st["job"]["state"] != "running" {
            return st;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the run never ended: {st}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn write_json(path: &Path, v: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(v).unwrap()).unwrap();
}

fn iteration(k: usize) -> tm_run::feedback::IterationRecord {
    serde_json::from_value(json!({
        "iteration": k,
        "sample_share": if k == 1 { 0.25 } else { 1.0 },
        "households_simulated": if k == 1 { 250 } else { 1000 },
        "persons_simulated": 2100,
        "assignment": [],
        "volume_change_percent": if k >= 3 { json!(0.85) } else { Value::Null },
        "skim_change_percent": if k >= 3 { json!(0.01) } else { Value::Null },
        "iterations_averaged": 1,
        "shadow_pricing": [],
        "segments_without_destination": [],
        "households_skipped": 0,
        "batching": {
            "batches": 1, "largest": 1000, "smallest": 1000,
            "models_without_choosers": [], "persons_reading_another_batch": 0
        },
        "converged": k >= 3,
    }))
    .expect("the iteration record has the fields tm-run declares")
}

/// The finished run's files, as small as the results screen can read.
fn write_results(dir: &Path, region_name: &str) {
    write_json(
        &dir.join("summary.json"),
        &json!({
            "model_status": STATUS,
            "region": { "name": region_name, "counties": ["50007"], "zones": 2 },
            "totals": { "person_trips": 596534.0 },
            "mode_shares": { "person_trips": { "walk": 0.1646360475681185 } },
            "trips_by_purpose": { "work": 106269.0 },
            "convergence": { "converged": true, "iterations": [], "threshold_percent": 2.0 },
            "changes_to_donor_model": ["County constants off."],
            "not_modeled": ["Trucks and commercial vehicles: not modeled yet."],
        }),
    );
    write_json(
        &dir.join("notices.json"),
        &json!({ "count": 1, "warnings": 1, "model_status": STATUS, "notices": [
            { "stage": "build-zones", "topic": "t", "severity": "warning", "message": "A zone has no road." }
        ]}),
    );
    write_json(
        &dir.join("provenance.json"),
        &json!({ "about": "Every public dataset this run read.", "model_status": STATUS, "ledger": {
            "records": [{ "dataset_id": "acs5-b25044", "title": "ACS table B25044", "vintage": "2020-2024" }],
            "notices": [],
        }}),
    );
    write_json(
        &dir.join("timings.json"),
        &json!({ "threads": 0, "timings": { "stages": [{ "stage": "fetch-data", "seconds": 1.5, "resumed": false }], "steps": [], "log": [] } }),
    );
    std::fs::create_dir_all(dir.join("results")).unwrap();
    std::fs::write(
        dir.join("results").join("zone_summary.csv"),
        "zone_id,geoid,households,note,model_status\n1,500070001001,871,\"a, quoted\",x\n2,500070001002,524,,x\n",
    )
    .unwrap();
    write_json(
        &dir.join("results").join("link_volumes.geojson"),
        &json!({ "type": "FeatureCollection", "model_status": STATUS, "features": [
            { "type": "Feature", "properties": { "link_id": 6000, "daily_volume": 24130.54 },
              "geometry": { "type": "LineString", "coordinates": [[-73.2, 44.4], [-73.1, 44.5]] } }
        ]}),
    );
    write_json(
        &dir.join("inputs").join("zones.geojson"),
        &json!({ "type": "FeatureCollection", "features": [] }),
    );
    write_json(&dir.join("manifest.json"), &json!({ "files": [] }));
}

fn write_run_json(dir: &Path, counties: &[String], seed: u32, build_id: &str) {
    write_json(
        &dir.join("run.json"),
        &json!({
            "program": "travel-model", "version": "0.1.0", "build": build_id,
            "counties": counties, "seed": seed, "run_key": "key-1",
            "model_pack": { "name": "mtc-tm1", "sha256_of_files": "not-the-test-pack" },
            "model_status": STATUS,
        }),
    );
}

fn mark_done(dir: &Path, stage: Stage) {
    write_json(
        &dir.join("work")
            .join("done")
            .join(format!("{}.json", stage.id())),
        &json!({ "stage": stage.id(), "run_key": "key-1" }),
    );
}

/// What each call of the stand-in run was asked to do.
#[derive(Clone, Debug, PartialEq)]
struct Asked {
    resume: bool,
    threads: usize,
    seed: u32,
    region_name: Option<String>,
    offline: bool,
    private_schools: bool,
    adjust_constants: bool,
    telecommute: bool,
    mtc_volume_delay: bool,
    explicit_error_terms: bool,
    vehicles: bool,
    school_escorting: bool,
    cache: PathBuf,
    pack: PathBuf,
}

#[derive(Clone, Default)]
struct StandIn {
    /// The run waits inside iteration 2 until this is set (first call only).
    release: Arc<AtomicBool>,
    /// Counts entries into the wait.
    waiting: Arc<AtomicUsize>,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl StandIn {
    /// A run that behaves as `tm_run::run` does toward its caller: the same
    /// events in the same order, a finished marker after each stage,
    /// iterations saved as they finish, cancel between steps, and resume
    /// from the markers.
    fn install(&self, s: &AppState) {
        let me = self.clone();
        let f: RunFn = Arc::new(move |opts, progress, cancel| {
            lock(&me.asked).push(Asked {
                resume: opts.resume,
                threads: opts.threads,
                seed: opts.seed,
                region_name: opts.region_name.clone(),
                offline: opts.offline,
                private_schools: opts.accept_nces_data_usage_agreement,
                adjust_constants: opts.adjust_constants,
                telecommute: opts.telecommute,
                mtc_volume_delay: opts.mtc_volume_delay,
                explicit_error_terms: opts.explicit_error_terms,
                vehicles: opts.vehicles,
                school_escorting: opts.school_escorting,
                cache: opts.cache_dir.clone(),
                pack: opts.pack_dir.clone(),
            });
            let dir = &opts.out_dir;
            write_run_json(dir, &opts.counties, opts.seed, tm_run::BUILD_ID);
            // As the run records the options that are on.
            if let Some(o) = tm_run::options::record_json(opts) {
                let p = dir.join("run.json");
                let mut v: Value = read_json(&p).unwrap();
                v[tm_run::options::RECORD_KEY] = o;
                write_json(&p, &v);
            }
            let loop_state = dir.join("work").join("feedback").join("state.json");
            for stage in Stage::ALL {
                if cancel.is_cancelled() {
                    return Err(RunError::Cancelled { stage });
                }
                progress(&RunEvent::StageStarted {
                    stage,
                    index: stage.index(),
                    count: Stage::ALL.len(),
                });
                let marker = dir
                    .join("work")
                    .join("done")
                    .join(format!("{}.json", stage.id()));
                let kept = opts.resume && marker.is_file();
                if kept {
                    progress(&RunEvent::StageResumed { stage });
                }
                if stage == Stage::BuildZones && !kept {
                    progress(&RunEvent::Progress {
                        stage,
                        message: "120 zones".into(),
                        done: 1,
                        total: 1,
                    });
                    progress(&RunEvent::Notice(tm_run::RunNotice::warning(
                        stage.id(),
                        "zones",
                        "One zone has no road.",
                    )));
                    progress(&RunEvent::Notice(tm_run::RunNotice::info(
                        stage.id(),
                        "zones",
                        "Zones are block groups.",
                    )));
                }
                if stage == Stage::FeedbackLoop && !kept {
                    let mut done: Vec<Value> = std::fs::read_to_string(&loop_state)
                        .ok()
                        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                        .and_then(|v| v["iterations"].as_array().cloned())
                        .unwrap_or_default();
                    for k in done.len() + 1..=3 {
                        progress(&RunEvent::Progress {
                            stage,
                            message: format!("iteration {k}: 4 of 41 household batches finished"),
                            done: 4,
                            total: 41,
                        });
                        if k == 2 && me.waiting.fetch_add(1, Ordering::SeqCst) == 0 {
                            let start = Instant::now();
                            while !me.release.load(Ordering::SeqCst)
                                && !cancel.is_cancelled()
                                && start.elapsed() < Duration::from_secs(20)
                            {
                                std::thread::sleep(Duration::from_millis(1));
                            }
                        }
                        if cancel.is_cancelled() {
                            return Err(RunError::Cancelled { stage });
                        }
                        let rec = iteration(k);
                        done.push(serde_json::to_value(&rec).unwrap());
                        write_json(&loop_state, &json!({ "iterations": done }));
                        progress(&RunEvent::Iteration(rec));
                    }
                }
                mark_done(dir, stage);
                progress(&RunEvent::StageFinished {
                    stage,
                    seconds: 0.25,
                });
            }
            write_results(dir, opts.region_name.as_deref().unwrap_or("no name"));
            Ok(RunReport {
                out_dir: dir.clone(),
                results_hash: Some("abc123".into()),
                stopped_after: None,
                notices: 2,
                model_status: STATUS.to_string(),
            })
        });
        *lock(&s.test_runner) = Some(f);
    }

    /// Waits until the run is inside iteration 2.
    fn wait_inside_the_loop(&self) {
        wait_until("the run reached iteration 2", || {
            self.waiting.load(Ordering::SeqCst) > 0
        });
    }
}

fn stage_states(status: &Value) -> Vec<String> {
    status["run"]["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["state"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_run_reports_stages_iterations_and_notices_and_finishes() {
    let dir = scratch("start");
    let s = app(&dir);
    let run = StandIn::default();
    run.install(&s);

    // Before any run: no run, the nine stages with their texts, the seed.
    let st = call(&s, "run_status", json!({})).unwrap();
    assert!(st["run"].is_null());
    assert_eq!(st["stages"].as_array().unwrap().len(), 9);
    assert_eq!(st["stages"][7]["id"], "feedback-loop");
    assert_eq!(st["default_seed"], 1);
    assert_eq!(st["pack_found"], true);
    assert_eq!(st["model_status"], STATUS);
    let adjusted = st["adjusted_status_example"].as_str().unwrap();
    assert!(
        adjusted.starts_with("uncalibrated model with borrowed coefficients. Constants and distance terms adjusted to ")
            && adjusted.ends_with(". Coefficients are not locally estimated"),
        "{adjusted}"
    );
    // The choice to adjust constants is true or false, nothing else.
    let e = call(
        &s,
        "run_start",
        json!({ "seed": 7, "adjust_constants": "yes" }),
    )
    .unwrap_err();
    assert!(e.contains("true or false"), "{e}");
    // So are the run options, which the screen lists with the run's
    // own planner texts, off unless asked.
    for key in [
        "telecommute",
        "mtc_volume_delay",
        "explicit_error_terms",
        "vehicles",
        "school_escorting",
        "single_worker",
    ] {
        let e = call(&s, "run_start", json!({ "seed": 7, key: 1 })).unwrap_err();
        assert!(e.contains("true or false"), "{key}: {e}");
    }
    // Household vehicles and telecommuting together are refused by name
    // before a run starts.
    let e = call(
        &s,
        "run_start",
        json!({ "seed": 7, "telecommute": true, "vehicles": true }),
    )
    .unwrap_err();
    assert_eq!(e, tm_run::vehicles::REFUSE_WITH_TELECOMMUTE);
    for other in ["vehicles", "telecommute"] {
        let e = call(
            &s,
            "run_start",
            json!({ "school_escorting": true, other: true }),
        )
        .unwrap_err();
        assert_eq!(e, tm_run::school_escorting::CONFLICT);
    }
    let options = st["run_options"].as_array().unwrap();
    assert_eq!(options.len(), 5);
    assert_eq!(options[4]["id"], "school_escorting");
    assert_eq!(options[4]["text"], tm_run::school_escorting::TEXT);
    assert_eq!(options[3]["id"], "vehicles");
    assert_eq!(options[3]["text"], tm_run::vehicles::TEXT);
    assert_eq!(options[0]["id"], "telecommute");
    assert_eq!(options[0]["text"], tm_run::options::TELECOMMUTE_TEXT);
    assert_eq!(options[1]["id"], "mtc_volume_delay");
    assert_eq!(options[1]["text"], tm_run::options::MTC_CURVES_TEXT);
    assert_eq!(options[2]["id"], "explicit_error_terms");
    assert_eq!(
        options[2]["text"],
        tm_run::options::EXPLICIT_ERROR_TERMS_TEXT
    );

    // A seed that is not a whole number in range is refused, not rounded.
    for bad in [json!(-1), json!(1.5), json!("7"), json!(4_294_967_296u64)] {
        let e = call(&s, "run_start", json!({ "seed": bad })).unwrap_err();
        assert!(e.contains("whole number from 0 to 4,294,967,295"), "{e}");
    }

    let st = call(&s, "run_start", json!({ "seed": 7 })).unwrap();
    assert_eq!(st["job"]["kind"], "run");
    assert_eq!(st["run"]["seed"], 7);
    assert_eq!(st["run"]["adjust_constants"], false, "off unless asked");
    run.wait_inside_the_loop();
    let st = call(&s, "run_status", json!({})).unwrap();
    assert_eq!(st["job"]["state"], "running");
    assert_eq!(st["run"]["state"], "running");
    assert_eq!(st["run"]["region"]["name"], "Chittenden County, VT");
    let states = stage_states(&st);
    assert_eq!(&states[..7], ["done"; 7].map(String::from));
    assert_eq!(states[7], "running");
    assert_eq!(states[8], "waiting");
    assert_eq!(st["run"]["current"], "feedback-loop");
    assert_eq!(st["run"]["stages"][1]["message"], "120 zones");
    assert_eq!(st["run"]["stages"][1]["seconds"], 0.25);
    assert_eq!(
        st["run"]["stages"][7]["message"],
        "iteration 2: 4 of 41 household batches finished"
    );
    assert_eq!(st["run"]["stages"][7]["done"], 4);
    assert_eq!(st["run"]["stages"][7]["total"], 41);
    // Iteration 1 has finished; the status line says so, and the task's
    // step list carries the same stage states.
    assert_eq!(st["run"]["iterations"].as_array().unwrap().len(), 1);
    assert_eq!(st["run"]["iterations"][0]["sample_share"], 0.25);
    assert!(st["run"]["iterations"][0]["volume_change_percent"].is_null());
    let line = st["job"]["message"].as_str().unwrap();
    assert!(
        line.starts_with("Stage 8 of 9: ")
            && line.ends_with("Iteration 1 of at most 4 has finished."),
        "{line}"
    );
    assert_eq!(st["job"]["steps"][7]["state"], "running");
    assert_eq!(st["job"]["steps"][0]["state"], "done");
    assert_eq!(st["run"]["notices"], 2);
    assert_eq!(st["run"]["warning_count"], 1);
    assert_eq!(st["run"]["warnings"][0]["message"], "One zone has no road.");
    assert_eq!(st["run"]["warnings"][0]["stage"], "build-zones");

    // One run at a time, and no other task beside it.
    let e = call(&s, "run_start", json!({})).unwrap_err();
    assert!(e.contains("Another task is still running"), "{e}");
    let e = call(&s, "data_plan", json!({})).unwrap_err();
    assert!(e.contains("Another task is still running"), "{e}");
    let list = call(&s, "runs_list", json!({})).unwrap();
    assert_eq!(list["runs"].as_array().unwrap().len(), 1);
    assert_eq!(list["runs"][0]["state"], "running");
    assert_eq!(list["runs"][0]["can_resume"], false);

    run.release.store(true, Ordering::SeqCst);
    let st = wait_done(&s);
    assert_eq!(st["job"]["state"], "done");
    assert!(
        st["job"]["message"]
            .as_str()
            .unwrap()
            .starts_with("The run finished in "),
        "{st}"
    );
    assert_eq!(st["run"]["state"], "done");
    assert_eq!(stage_states(&st), ["done"; 9].map(String::from));
    assert_eq!(st["run"]["iterations"].as_array().unwrap().len(), 3);
    assert_eq!(st["run"]["iterations"][2]["volume_change_percent"], 0.85);
    assert_eq!(st["run"]["iterations"][2]["converged"], true);
    assert_eq!(st["run"]["results_sha256"], "abc123");
    assert!(st["run"]["failure"].is_null());

    // What the run was asked: the planner's seed, the saved region's name,
    // the app's cache and pack, a fresh folder.
    let asked = lock(&run.asked).clone();
    assert_eq!(
        asked,
        vec![Asked {
            resume: false,
            threads: 0,
            seed: 7,
            region_name: Some("Chittenden County, VT".into()),
            offline: false,
            private_schools: false,
            adjust_constants: false,
            telecommute: false,
            mtc_volume_delay: false,
            explicit_error_terms: false,
            vehicles: false,
            school_escorting: false,
            cache: dir.join("cache"),
            pack: dir.join("pack"),
        }]
    );

    let list = call(&s, "runs_list", json!({})).unwrap();
    let e = &list["runs"][0];
    assert_eq!(e["state"], "finished");
    assert_eq!(e["options"], json!([]), "a default run used no option");
    assert_eq!(e["finished"], true);
    assert_eq!(e["source"], "app");
    assert_eq!(e["seed"], 7);
    assert_eq!(e["region_name"], "Chittenden County, VT");
    assert_eq!(e["stages_done"], 9);
    assert_eq!(e["can_resume"], false);
    let id = e["id"].as_str().unwrap();
    assert!(id.starts_with("chittenden-county-vt-20"), "{id}");
    assert_eq!(
        e["dir"],
        display_path(&dir.join("runs").join(id)),
        "the run folder is in the app's runs folder"
    );
    // A finished run does not resume.
    let e = call(&s, "run_resume", json!({ "id": id })).unwrap_err();
    assert!(e.contains("has finished"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cancel_keeps_the_run_and_resume_after_a_restart_continues_it() {
    let dir = scratch("cancel");
    let s = app(&dir);
    call(
        &s,
        "settings_set",
        json!({ "accept_nces_data_usage_agreement": true }),
    )
    .unwrap();
    let run = StandIn::default();
    run.install(&s);
    assert_eq!(
        call(&s, "job_cancel", json!({})).unwrap()["cancelled"],
        false,
        "nothing runs yet"
    );
    let st = call(
        &s,
        "run_start",
        json!({ "seed": 42, "adjust_constants": true, "telecommute": true, "mtc_volume_delay": true, "explicit_error_terms": true }),
    )
    .unwrap();
    assert_eq!(st["run"]["adjust_constants"], true);
    assert_eq!(st["run"]["telecommute"], true);
    assert_eq!(st["run"]["mtc_volume_delay"], true);
    assert_eq!(st["run"]["explicit_error_terms"], true);
    run.wait_inside_the_loop();
    assert!(lock(&run.asked)[0].adjust_constants);
    assert!(lock(&run.asked)[0].telecommute);
    assert!(lock(&run.asked)[0].mtc_volume_delay);
    assert!(lock(&run.asked)[0].explicit_error_terms);
    assert_eq!(
        call(&s, "job_cancel", json!({})).unwrap()["cancelled"],
        true
    );
    let st = wait_done(&s);
    assert_eq!(st["job"]["state"], "cancelled");
    assert_eq!(st["run"]["state"], "cancelled");
    assert_eq!(st["run"]["failure"]["kind"], "cancelled");
    assert_eq!(st["run"]["failure"]["stage"], "feedback-loop");
    assert!(
        st["run"]["failure"]["advice"]
            .as_str()
            .unwrap()
            .contains("Select Resume"),
        "{st}"
    );
    assert!(st["job"]["error"].is_null(), "a cancel is not an error");
    let states = stage_states(&st);
    assert_eq!(states[6], "done");
    assert_eq!(states[7], "stopped");
    assert_eq!(states[8], "waiting");
    let list = call(&s, "runs_list", json!({})).unwrap();
    let e = &list["runs"][0];
    assert_eq!(e["state"], "cancelled");
    // The list labels the run with the options it used, from run.json.
    assert_eq!(
        e["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["telecommute", "mtc_volume_delay", "explicit_error_terms"]
    );
    assert_eq!(e["stages_done"], 7);
    assert_eq!(e["can_resume"], true);
    assert!(e["resume_note"].is_null());
    assert!(
        e["next_stage"].as_str().unwrap().contains("feedback loop"),
        "{e}"
    );
    let id = e["id"].as_str().unwrap().to_string();
    // No results yet.
    let err = call(&s, "run_results", json!({ "dir": e["dir"] })).unwrap_err();
    assert!(
        err.contains("has not finished (7 of 9 stages are done)"),
        "{err}"
    );
    drop(s);

    // The app starts again on the same folders: nothing is running, the
    // run is listed, and it continues where it stopped.
    let s = app(&dir);
    let again = StandIn::default();
    again.release.store(true, Ordering::SeqCst);
    again.install(&s);
    let st = call(&s, "run_status", json!({})).unwrap();
    assert!(st["run"].is_null() && st["job"].is_null());
    let list = call(&s, "runs_list", json!({})).unwrap();
    assert_eq!(list["runs"][0]["state"], "cancelled");
    assert_eq!(list["runs"][0]["can_resume"], true);
    // An ID that is a path, or that names no run, continues nothing.
    for bad in ["../x", "nothing-here"] {
        assert!(
            call(&s, "run_resume", json!({ "id": bad })).is_err(),
            "{bad}"
        );
    }
    assert!(
        call(
            &s,
            "run_resume",
            json!({ "id": id, "single_worker": "yes" })
        )
        .is_err()
    );
    let st = call(&s, "run_resume", json!({ "id": id, "single_worker": true })).unwrap();
    assert_eq!(st["run"]["single_worker"], true);
    assert_eq!(st["run"]["resumed"], true);
    let st = wait_done(&s);
    assert_eq!(st["job"]["state"], "done", "{st}");
    let states = stage_states(&st);
    assert_eq!(&states[..7], ["kept"; 7].map(String::from));
    assert_eq!(&states[7..], ["done"; 2].map(String::from));
    // Iteration 1 came from the earlier attempt; 2 and 3 ran now.
    let its: Vec<u64> = st["run"]["iterations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["iteration"].as_u64().unwrap())
        .collect();
    assert_eq!(its, vec![1, 2, 3]);
    // The resumed run keeps the seed, the name, and the private-school
    // choice it began with.
    let asked = lock(&again.asked).clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].resume);
    assert_eq!(asked[0].seed, 42);
    assert_eq!(asked[0].threads, 1);
    assert_eq!(
        asked[0].region_name.as_deref(),
        Some("Chittenden County, VT")
    );
    assert!(asked[0].private_schools);
    assert!(asked[0].adjust_constants, "a resumed run keeps the choice");
    assert!(asked[0].telecommute, "a resumed run keeps the choice");
    assert!(asked[0].mtc_volume_delay, "a resumed run keeps the choice");
    assert!(
        asked[0].explicit_error_terms,
        "a resumed run keeps the choice"
    );
    let list = call(&s, "runs_list", json!({})).unwrap();
    assert_eq!(list["runs"].as_array().unwrap().len(), 1);
    assert_eq!(list["runs"][0]["state"], "finished");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_run_with_household_vehicles_passes_the_choice_on() {
    optional_model_survives_resume("vehicles");
}

#[test]
fn a_run_with_school_escorting_passes_the_choice_on() {
    optional_model_survives_resume("school_escorting");
}

#[test]
fn a_run_can_keep_one_worker_after_restart() {
    optional_model_survives_resume("single_worker");
}

fn optional_model_survives_resume(key: &str) {
    let dir = scratch(key);
    let s = app(&dir);
    let run = StandIn::default();
    run.install(&s);
    let st = call(&s, "run_start", json!({ "seed": 5, key: true })).unwrap();
    assert_eq!(st["run"][key], true);
    assert_eq!(st["run"]["telecommute"], false);
    run.wait_inside_the_loop();
    assert_eq!(
        lock(&run.asked)[0].threads,
        usize::from(key == "single_worker")
    );
    assert_eq!(lock(&run.asked)[0].vehicles, key == "vehicles");
    assert_eq!(
        lock(&run.asked)[0].school_escorting,
        key == "school_escorting"
    );
    assert!(!lock(&run.asked)[0].telecommute);
    call(&s, "job_cancel", json!({})).unwrap();
    wait_done(&s);
    // Start a fresh app so no in-memory progress can supply the worker choice.
    drop(s);
    let s = app(&dir);
    let entries = call(&s, "runs_list", json!({})).unwrap();
    let saved = &entries["runs"][0];
    assert_eq!(saved["single_worker"], key == "single_worker");
    assert_eq!(saved["can_resume"], true);
    let id = saved["id"].as_str().unwrap().to_string();
    let again = StandIn::default();
    again
        .release
        .store(true, std::sync::atomic::Ordering::SeqCst);
    again.install(&s);
    call(&s, "run_resume", json!({ "id": id })).unwrap();
    wait_done(&s);
    assert_eq!(
        lock(&again.asked)[0].threads,
        usize::from(key == "single_worker")
    );
    assert_eq!(lock(&again.asked)[0].vehicles, key == "vehicles");
    assert_eq!(
        lock(&again.asked)[0].school_escorting,
        key == "school_escorting"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_run_cut_off_by_a_closed_app_is_listed_and_a_run_of_another_build_does_not_resume() {
    let dir = scratch("interrupted");
    let s = app(&dir);
    StandIn::default().install(&s);
    let runs = dir.join("runs");
    // What an ended process leaves: a record that still says `running`, and
    // a folder with three finished stages.
    let record = |id: &str| RunRecord {
        id: id.into(),
        region_name: "Chittenden County, VT".into(),
        counties: vec!["50007".into()],
        seed: 3,
        include_private_schools: false,
        adjust_constants: false,
        telecommute: false,
        mtc_volume_delay: false,
        explicit_error_terms: false,
        vehicles: false,
        school_escorting: false,
        single_worker: false,
        created_utc: format!(
            "2026-11-15T21:30:{}Z",
            if id == "a-run" { "45" } else { "50" }
        ),
        state: "running".into(),
        ended_utc: None,
        seconds: 12.0,
        failure: None,
    };
    for (id, build_id) in [("a-run", tm_run::BUILD_ID), ("b-run", "another-build")] {
        write_record(&runs, &record(id)).unwrap();
        write_run_json(&runs.join(id), &["50007".into()], 3, build_id);
        for stage in &Stage::ALL[..3] {
            mark_done(&runs.join(id), *stage);
        }
    }
    // A second record that points to the wrong folder must never be
    // allowed to resume a different run, even if both IDs are valid.
    std::fs::copy(record_path(&runs, "a-run"), record_path(&runs, "wrong")).unwrap();
    assert!(read_record(&runs, "wrong").is_none());
    assert!(call(&s, "run_resume", json!({"id":"wrong"})).is_err());
    // A failed replacement and a leftover temporary file both preserve
    // the previous record, which the fresh application can still resume.
    let partial = tm_run::context::partial_path(&record_path(&runs, "a-run"));
    std::fs::create_dir(&partial).unwrap();
    let mut changed = record("a-run");
    changed.seed = 34;
    assert!(write_record(&runs, &changed).is_err());
    std::fs::remove_dir(&partial).unwrap();
    std::fs::write(&partial, [0u8; 16]).unwrap();
    assert_eq!(read_record(&runs, "a-run").unwrap().seed, 3);
    // A marker from another run of the same folder does not count.
    write_json(
        &runs
            .join("a-run")
            .join("work")
            .join("done")
            .join("build-land-use.json"),
        &json!({ "stage": "build-land-use", "run_key": "an-older-key" }),
    );
    // A valid key on a misplaced marker must not advance the stage count.
    write_json(
        &runs.join("a-run/work/done/build-networks.json"),
        &json!({ "stage": "fetch-data", "run_key": "key-1" }),
    );
    // A record with no folder, and a folder that holds no run, are not runs.
    write_record(&runs, &record("gone")).unwrap();
    std::fs::create_dir_all(runs.join("empty")).unwrap();

    let list = call(&s, "runs_list", json!({})).unwrap();
    let rows = list["runs"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{list}");
    // Newest first.
    assert_eq!(rows[0]["id"], "b-run");
    assert_eq!(rows[1]["id"], "a-run");
    assert_eq!(rows[1]["state"], "interrupted");
    assert_eq!(rows[1]["stages_done"], 3);
    assert_eq!(rows[1]["can_resume"], true);
    assert_eq!(rows[1]["seconds"], 12.0);
    assert_eq!(rows[0]["state"], "interrupted");
    assert_eq!(rows[0]["can_resume"], false);
    let note = rows[0]["resume_note"].as_str().unwrap();
    assert!(note.contains("different build"), "{note}");
    let e = call(&s, "run_resume", json!({ "id": "b-run" })).unwrap_err();
    assert_eq!(e, note);
    // The interrupted run of this build continues.
    call(&s, "run_resume", json!({ "id": "a-run" })).unwrap();
    let st = wait_done(&s);
    assert_eq!(st["job"]["state"], "done", "{st}");
    assert_eq!(st["run"]["earlier_seconds"], 12.0);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_failed_run_says_what_stopped_and_whether_trying_again_helps() {
    let dir = scratch("fail");
    let s = app(&dir);
    // The data stage fails after the run folder exists.
    let f: RunFn = Arc::new(|opts, progress, _| {
        write_run_json(&opts.out_dir, &opts.counties, opts.seed, tm_run::BUILD_ID);
        progress(&RunEvent::StageStarted {
            stage: Stage::FetchData,
            index: 0,
            count: 9,
        });
        Err(RunError::Data {
            message: "3 files are not in the cache".into(),
            missing: vec!["a.zip (https://example.invalid/a.zip)".into(); 60],
        })
    });
    *lock(&s.test_runner) = Some(f);
    call(&s, "settings_set", json!({ "offline": true })).unwrap();
    call(&s, "run_start", json!({})).unwrap();
    let st = wait_done(&s);
    assert_eq!(st["job"]["state"], "failed");
    assert_eq!(st["job"]["error"], "3 files are not in the cache");
    let fail = &st["run"]["failure"];
    assert_eq!(fail["kind"], "data");
    assert_eq!(fail["see_data_screen"], true);
    assert_eq!(fail["missing"].as_array().unwrap().len(), MAX_MISSING_SHOWN);
    assert_eq!(fail["missing_count"], 60);
    assert!(
        fail["advice"]
            .as_str()
            .unwrap()
            .contains("turn off offline mode")
    );
    assert_eq!(stage_states(&st)[0], "failed");
    // The run folder exists, so the run is listed with its failure and can
    // be continued once the data is there.
    let list = call(&s, "runs_list", json!({})).unwrap();
    assert_eq!(list["runs"][0]["state"], "failed");
    assert_eq!(list["runs"][0]["failure"]["kind"], "data");
    assert_eq!(list["runs"][0]["can_resume"], true);

    // A run that is refused before it writes anything leaves no run behind.
    let f: RunFn = Arc::new(|_, _, _| Err(RunError::Usage("that region cannot be built".into())));
    *lock(&s.test_runner) = Some(f);
    call(&s, "run_start", json!({})).unwrap();
    let st = wait_done(&s);
    assert_eq!(st["run"]["failure"]["kind"], "usage");
    assert_eq!(
        st["run"]["failure"]["message"],
        "that region cannot be built"
    );
    assert_eq!(st["run"]["failure"]["see_data_screen"], false);
    let list = call(&s, "runs_list", json!({})).unwrap();
    assert_eq!(list["runs"].as_array().unwrap().len(), 1, "{list}");
    let records = std::fs::read_dir(dir.join("runs"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .count();
    assert_eq!(records, 1, "the refused run's record is gone");

    // A run that panics ends as failed, and the next run can start.
    let f: RunFn = Arc::new(|opts, _, _| {
        write_run_json(&opts.out_dir, &opts.counties, opts.seed, tm_run::BUILD_ID);
        panic!("a table had no rows")
    });
    *lock(&s.test_runner) = Some(f);
    call(&s, "run_start", json!({})).unwrap();
    let st = wait_done(&s);
    assert_eq!(st["job"]["state"], "failed");
    assert_eq!(st["run"]["state"], "failed");
    assert_eq!(st["run"]["failure"]["kind"], "internal");
    assert_eq!(
        st["run"]["failure"]["message"],
        "Internal error: a table had no rows"
    );
    StandIn::default().install(&s);
    assert!(call(&s, "run_start", json!({})).is_ok());
    call(&s, "job_cancel", json!({})).unwrap();
    wait_done(&s);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn each_kind_of_failure_has_its_own_advice() {
    let stage = Stage::BuildNetworks;
    let f = failure_of(
        &RunError::Stage {
            stage,
            message: "no road in the region".into(),
        },
        false,
    );
    assert_eq!(
        (f.kind.as_str(), f.stage.as_deref()),
        ("stage", Some("build-networks"))
    );
    assert!(f.advice.contains("will most likely stop at the same place"));
    assert!(!f.see_data_screen);
    let data = |offline| {
        failure_of(
            &RunError::Data {
                message: "m".into(),
                missing: vec!["x".into()],
            },
            offline,
        )
    };
    assert!(data(true).advice.contains("turn off offline mode"));
    assert!(data(false).advice.contains("Check the network connection"));
    assert_ne!(data(true).advice, data(false).advice);
    assert_eq!(data(false).missing, vec!["x".to_string()]);
    let io = failure_of(
        &RunError::Io {
            path: "C:\\runs\\x\\trips.csv".into(),
            message: "disk full".into(),
        },
        false,
    );
    assert_eq!(io.kind, "file");
    assert_eq!(io.message, "C:\\runs\\x\\trips.csv: disk full");
    assert!(io.advice.contains("free space"));
    let c = failure_of(&RunError::Cancelled { stage }, false);
    assert_eq!(c.kind, "cancelled");
    assert!(c.message.contains(stage.title()));
    assert_eq!(
        failure_of(&RunError::Usage("u".into()), false).kind,
        "usage"
    );
}

#[test]
fn the_app_calls_the_real_run_and_needs_the_pack() {
    let dir = scratch("real");
    let mut s = app(&dir);
    // No stand-in here: this is tm_run::run. A pack folder with no
    // pack.json makes it refuse at once with its own message.
    std::fs::remove_file(dir.join("pack").join("pack.json")).unwrap();
    call(&s, "run_start", json!({})).unwrap();
    let st = wait_done(&s);
    assert_eq!(st["job"]["state"], "failed");
    assert_eq!(st["run"]["failure"]["kind"], "usage");
    let m = st["run"]["failure"]["message"].as_str().unwrap();
    assert!(
        m.starts_with("no model pack at ") && m.contains("pack.json"),
        "{m}"
    );
    assert_eq!(
        call(&s, "runs_list", json!({})).unwrap()["runs"],
        json!([]),
        "nothing was saved"
    );
    // With no pack found at all, a run is refused before it is a task.
    s.paths.pack_dir = None;
    let st = call(&s, "run_status", json!({})).unwrap();
    assert_eq!(st["pack_found"], false);
    let e = call(&s, "run_start", json!({})).unwrap_err();
    assert!(
        e.contains("model pack") && e.contains("was not found"),
        "{e}"
    );
    assert!(call(&s, "job_status", json!({})).unwrap()["job"]["kind"] == "run");
    // And with no region saved, the planner is sent to the first screen.
    std::fs::remove_file(dir.join("state").join("region.json")).unwrap();
    let e = call(&s, "run_start", json!({})).unwrap_err();
    assert!(e.contains("Choose a region"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn results_check_the_stored_files_and_report_changes_without_repairing_them() {
    let dir = scratch("verification");
    let s = app(&dir);
    let run = dir.join("copied run");
    write_run_json(&run, &["50007".into()], 3, tm_run::BUILD_ID);
    write_results(&run, "Test county");
    let load = || call(&s, "run_results", json!({"dir":display_path(&run)})).unwrap();
    assert_eq!(load()["integrity"]["verified"], false);
    for name in [
        "README.txt",
        "results/link_volumes.csv",
        "results/trips.csv",
    ] {
        std::fs::write(run.join(name), b"original").unwrap();
    }
    let hash = tm_run::outputs::write_manifest_for(&run).unwrap();
    let original = std::fs::read(run.join("manifest.json")).unwrap();
    let loaded = load();
    assert_eq!(loaded["integrity"]["verified"], true);
    assert_eq!(loaded["integrity"]["results_sha256"], hash);
    std::fs::write(run.join("results/trips.csv"), b"altered!").unwrap();
    let loaded = load();
    assert_eq!(loaded["integrity"]["verified"], false);
    assert!(
        loaded["integrity"]["problem"]
            .as_str()
            .unwrap()
            .contains("trips.csv")
    );
    assert_eq!(std::fs::read(run.join("manifest.json")).unwrap(), original);
    assert_eq!(
        std::fs::read(run.join("results/trips.csv")).unwrap(),
        b"altered!"
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn two_station_ends_make_one_through_trip_and_unpaired_ends_remain_visible() {
    let dir = scratch("through-pairing");
    let s = app(&dir);
    let run = dir.join("station study");
    write_run_json(&run, &["50007".into()], 3, tm_run::BUILD_ID);
    write_results(&run, "Test county");
    for name in [
        "README.txt",
        "results/link_volumes.csv",
        "results/trips.csv",
    ] {
        std::fs::write(run.join(name), b"original").unwrap();
    }
    let load = || call(&s, "run_results", json!({"dir":display_path(&run)})).unwrap();
    let mut summary = read_json(&run.join("summary.json")).unwrap();
    summary["external_and_trucks"] = json!({
        "stations":3, "station_daily_volume": 330., "through_vehicle_trips": 10.5
    });
    write_json(&run.join("summary.json"), &summary);
    let path = run.join("results/external_stations.csv");
    let original = concat!(
        "station_id,road,side,class,daily_volume,through_target,through_assigned\n",
        "3,West Rd,west,principal arterial,120,10.5,10.5\n",
        "4,\"East, Hwy\",east,freeway or expressway,200,110.5,10.5\n",
        "2,Pine,north,collector,10,0,0\n"
    );
    std::fs::write(&path, original).unwrap();
    tm_run::outputs::write_manifest_for(&run).unwrap();
    let results = load();
    assert_eq!(results["integrity"]["verified"], true);
    let pairing = &results["through_pairing"];
    assert_eq!(pairing["target_ends"], 121.);
    assert_eq!(pairing["paired_ends"], 21.);
    assert_eq!(pairing["stations"][0]["road"], "East, Hwy");
    assert_eq!(pairing["stations"][0]["id"], 4);
    assert_eq!(pairing["stations"][1]["id"], 3);
    assert_eq!(pairing["stations"][2]["target"], 0.);
    // An unverified file must never supply an otherwise plausible breakdown.
    std::fs::write(&path, original.replace("East", "North")).unwrap();
    let changed = load();
    assert_eq!(changed["integrity"]["verified"], false);
    assert!(changed["through_pairing"].is_null());
    // Even a complete inventory is insufficient if the station table is incomplete
    // or disagrees with the through trips in the summary. Even when totals
    // match, every trip needs two distinct ends and a feasible target.
    for bad in [
        original
            .replace("10.5,10.5\n4,", "10.5,9.5\n4,")
            .replace("110.5,10.5", "110.5,11.5"),
        original.replace("110.5,10.5", "201,10.5"),
        original.replace("110.5,10.5", "110.5,10"),
        original.replace("110.5,10.5", "9,10.5"),
        original.replace("2,Pine", "3,Pine"),
        original.replace("120,10.5", "12,10.5"),
        original.replace("110.5", "NaN"),
        original.replace("through_assigned", "through_trips"),
        original.lines().take(3).collect::<Vec<_>>().join("\n"),
    ] {
        std::fs::write(&path, &bad).unwrap();
        tm_run::outputs::write_manifest_for(&run).unwrap();
        let unavailable = load();
        assert_eq!(unavailable["integrity"]["verified"], true);
        assert!(unavailable["through_pairing"].is_null(), "{bad}");
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn results_are_read_from_the_run_folders_own_files() {
    let dir = scratch("results");
    let s = app(&dir);
    let run = dir.join("elsewhere").join("my run");
    write_run_json(&run, &["50007".into()], 1, "cli-build");
    let arg = json!({ "dir": display_path(&run) });

    // Unfinished: no results, in words.
    let e = call(&s, "run_results", arg.clone()).unwrap_err();
    assert!(
        e.contains("has not finished (0 of 9 stages are done)"),
        "{e}"
    );
    // Not a run folder at all.
    let e = call(&s, "run_results", json!({ "dir": display_path(&dir) })).unwrap_err();
    assert!(e.contains("is not a run folder"), "{e}");
    let e = call(&s, "run_results", json!({ "dir": "relative\\path" })).unwrap_err();
    assert!(e.contains("There is no run folder at"), "{e}");

    write_results(&run, "Chittenden County, VT");
    let r = call(&s, "run_results", arg.clone()).unwrap();
    assert_eq!(r["model_status"], STATUS);
    assert_eq!(r["dir"], display_path(&run));
    // Numbers come through as the files hold them.
    assert_eq!(r["summary"]["totals"]["person_trips"], 596534.0);
    assert_eq!(
        r["summary"]["mode_shares"]["person_trips"]["walk"],
        0.1646360475681185
    );
    assert_eq!(r["run"]["seed"], 1);
    assert_eq!(r["notices"]["notices"][0]["message"], "A zone has no road.");
    assert_eq!(r["provenance"]["records"][0]["vintage"], "2020-2024");
    assert_eq!(
        r["provenance"]["about"],
        "Every public dataset this run read."
    );
    assert_eq!(r["timings"]["stages"][0]["seconds"], 1.5);
    // Legacy results lack a recorded completion time. Copying the folder or
    // recomputing the reality check must not date the model to today.
    assert_eq!(r["finished_utc"], Value::Null);
    let path = run.join("timings.json");
    let mut timing = read_json(&path).unwrap();
    for stamp in ["2025-02-30T10:00:00Z", "2025-02-28T10:00:00Z"] {
        timing["finished_utc"] = json!(stamp);
        write_json(&path, &timing);
        let result = call(&s, "run_results", arg.clone()).unwrap();
        let expected = if stamp.contains("-30T") {
            Value::Null
        } else {
            json!(stamp)
        };
        assert_eq!(result["finished_utc"], expected);
    }
    assert_eq!(
        r["zones"]["columns"],
        json!(["zone_id", "geoid", "households", "note", "model_status"])
    );
    assert_eq!(
        r["zones"]["rows"],
        json!([
            ["1", "500070001001", "871", "a, quoted", "x"],
            ["2", "500070001002", "524", "", "x"]
        ])
    );
    // The donor model's facts come from the app's pack, and the screen is
    // told that this run used another copy of the pack.
    assert_eq!(r["pack"]["title"], "A test pack");
    assert_eq!(r["pack"]["estimation_survey"], "[VERIFY: survey]");
    assert_eq!(r["pack"]["same_as_run"], false);
    assert_eq!(r["pack"]["recorded_with_run"], false);
    let mut saved: Value = read_json(&run.join("run.json")).unwrap();
    saved["model_pack"]["facts"] = json!({
        "name":"mtc-tm1", "title":"The original pack", "dollar_year":2000,
        "notes":["Original note"], "known_limits":["A regional limit"]
    });
    let facts = s.pack_facts(&saved);
    assert_eq!(facts["title"], "The original pack");
    assert_eq!(facts["notes"][0], "Original note");
    assert_eq!(facts["recorded_with_run"], true);
    assert_eq!(facts["same_as_run"], false);
    saved["model_pack"]["facts"]["name"] = json!("another-pack");
    assert_eq!(s.pack_facts(&saved)["recorded_with_run"], false);
    // A run with every option off used none; one that names an option in
    // run.json shows it, with its planner text.
    assert_eq!(r["options"], json!([]));
    let mut record: Value = read_json(&run.join("run.json")).unwrap();
    record[tm_run::options::RECORD_KEY] = json!({ "telecommute_frequency": {} });
    write_json(&run.join("run.json"), &record);
    let r = call(&s, "run_results", arg.clone()).unwrap();
    assert_eq!(r["options"].as_array().unwrap().len(), 1);
    assert_eq!(r["options"][0]["id"], "telecommute");
    assert_eq!(r["options"][0]["text"], tm_run::options::TELECOMMUTE_TEXT);
    record[tm_run::options::RECORD_KEY] = json!({ "vehicles": {} });
    write_json(&run.join("run.json"), &record);
    let r = call(&s, "run_results", arg.clone()).unwrap();
    assert_eq!(r["options"][0]["id"], "vehicles");
    assert_eq!(r["options"][0]["text"], tm_run::vehicles::TEXT);
    record[tm_run::options::RECORD_KEY] = json!({ "school_escorting": {} });
    assert_eq!(super::options_used(&record)[0]["id"], "school_escorting");

    // No reality_check.json: not computed, and not an error.
    assert_eq!(
        r["reality_check"],
        json!({ "computed": false, "problem": null })
    );
    // With the file: the comparisons, without the map detail behind them.
    write_json(
        &run.join("reality_check.json"),
        &json!({
            "model_label": "Uncalibrated model.",
            "comparisons": [{ "key": "commute_mode", "title": "Commute mode", "tables": [] }],
            "not_run": [{ "key": "transit", "title": "Transit", "reason": "no NTD data" }],
            "unobserved": [{ "key": "trip_rates", "topic": "How many trips people make" }],
            "traffic_detail": { "matches": [1, 2, 3] },
        }),
    );
    let r = call(&s, "run_results", arg.clone()).unwrap();
    let rc = &r["reality_check"];
    assert_eq!(rc["computed"], true);
    assert_eq!(rc["comparisons"][0]["key"], "commute_mode");
    assert_eq!(rc["not_run"][0]["reason"], "no NTD data");
    assert_eq!(rc["unobserved"][0]["key"], "trip_rates");
    assert!(rc.get("traffic_detail").is_none());
    // A damaged file is reported as a problem with the file, and the rest
    // of the results still open.
    std::fs::write(run.join("reality_check.json"), "{ not json").unwrap();
    let r = call(&s, "run_results", arg.clone()).unwrap();
    assert_eq!(r["reality_check"]["computed"], false);
    assert!(
        r["reality_check"]["problem"]
            .as_str()
            .unwrap()
            .contains("is not valid JSON"),
        "{r}"
    );

    // Map layers.
    let g = call(
        &s,
        "run_geojson",
        json!({ "dir": display_path(&run), "layer": "links" }),
    )
    .unwrap();
    assert_eq!(g["file"], "results/link_volumes.geojson");
    assert_eq!(
        g["geojson"]["features"][0]["properties"]["daily_volume"],
        24130.54
    );
    let g = call(
        &s,
        "run_geojson",
        json!({ "dir": display_path(&run), "layer": "zones" }),
    )
    .unwrap();
    assert_eq!(g["file"], "inputs/zones.geojson");
    let e = call(
        &s,
        "run_geojson",
        json!({ "dir": display_path(&run), "layer": "centroids" }),
    )
    .unwrap_err();
    assert!(
        e.contains("cannot read") && e.contains("zone_centroids.geojson"),
        "{e}"
    );
    let e = call(
        &s,
        "run_geojson",
        json!({ "dir": display_path(&run), "layer": "../run.json" }),
    )
    .unwrap_err();
    assert!(e.contains("unknown layer"), "{e}");

    // A summary that cannot be read is an error that names the file.
    std::fs::write(run.join("summary.json"), "{").unwrap();
    let e = call(&s, "run_results", arg).unwrap_err();
    assert!(e.contains("summary.json is not valid JSON"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_run_folder_made_elsewhere_is_opened_listed_shown_and_forgotten() {
    let dir = scratch("open");
    let s = app(&dir);
    let run = dir.join("elsewhere").join("cli run");
    write_run_json(&run, &["06057".into()], 9, "cli-build");
    write_results(&run, "Nevada County, CA");

    assert!(
        call(&s, "run_open", json!({ "path": "  " }))
            .unwrap_err()
            .contains("Type or paste")
    );
    let e = call(&s, "run_open", json!({ "path": "runs\\x" })).unwrap_err();
    assert!(e.contains("is not a full path"), "{e}");
    let e = call(
        &s,
        "run_open",
        json!({ "path": display_path(&dir.join("nope")) }),
    )
    .unwrap_err();
    assert!(e.contains("There is no folder at"), "{e}");
    let e = call(&s, "run_open", json!({ "path": display_path(&dir) })).unwrap_err();
    assert!(e.contains("is not a run folder"), "{e}");

    // File Explorer's "Copy as path" wraps the path in quotes.
    let quoted = format!("\"{}\"", display_path(&run));
    let opened = call(&s, "run_open", json!({ "path": quoted })).unwrap();
    assert_eq!(opened["run"]["source"], "opened");
    assert_eq!(opened["run"]["state"], "finished");
    assert_eq!(opened["run"]["region_name"], "Nevada County, CA");
    assert_eq!(opened["run"]["seed"], 9);
    assert!(opened["run"]["id"].is_null());
    // Opening it twice lists it once.
    call(&s, "run_open", json!({ "path": display_path(&run) })).unwrap();
    let list = call(&s, "runs_list", json!({})).unwrap();
    assert_eq!(list["runs"].as_array().unwrap().len(), 1);
    assert_eq!(list["runs"][0]["dir"], display_path(&run));

    // An unfinished folder from the command line is listed, and the app
    // says it will not continue it.
    let half = dir.join("elsewhere").join("half");
    write_run_json(&half, &["06057".into()], 9, tm_run::BUILD_ID);
    mark_done(&half, Stage::FetchData);
    let opened = call(&s, "run_open", json!({ "path": display_path(&half) })).unwrap();
    assert_eq!(opened["run"]["state"], "interrupted");
    assert_eq!(opened["run"]["region_name"], "Counties 06057");
    assert_eq!(opened["run"]["can_resume"], false);
    assert!(
        opened["run"]["resume_note"]
            .as_str()
            .unwrap()
            .contains("--resume"),
        "{opened}"
    );

    SHOWN.with(|v| v.borrow_mut().clear());
    let shown = call(&s, "run_show_folder", json!({ "dir": display_path(&run) })).unwrap();
    assert_eq!(shown["opened"], display_path(&run));
    assert_eq!(SHOWN.with(|v| v.borrow().clone()), vec![run.clone()]);
    // Only a run folder is opened in File Explorer.
    assert!(call(&s, "run_show_folder", json!({ "dir": display_path(&dir) })).is_err());
    assert_eq!(SHOWN.with(|v| v.borrow().len()), 1);

    // A folder that was deleted stays on the list as missing until it is
    // forgotten; forgetting touches nothing on disk.
    std::fs::remove_dir_all(&half).unwrap();
    let list = call(&s, "runs_list", json!({})).unwrap();
    assert_eq!(list["runs"][0]["state"], "missing");
    let gone = call(&s, "run_forget", json!({ "dir": display_path(&half) })).unwrap();
    assert_eq!(gone["removed"], true);
    assert_eq!(
        call(&s, "run_forget", json!({ "dir": display_path(&half) })).unwrap()["removed"],
        false
    );
    assert_eq!(
        call(&s, "run_forget", json!({ "dir": display_path(&run) })).unwrap()["removed"],
        true
    );
    assert!(run.join("summary.json").is_file());
    assert_eq!(call(&s, "runs_list", json!({})).unwrap()["runs"], json!([]));
    std::fs::remove_dir_all(&dir).ok();
}

fn base64_encode(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(A[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[test]
fn base64_decodes_the_rfc_4648_vectors_and_refuses_damage() {
    for (text, bytes) in [
        ("", ""),
        ("Zg==", "f"),
        ("Zm8=", "fo"),
        ("Zm9v", "foo"),
        ("Zm9vYg==", "foob"),
        ("Zm9vYmE=", "fooba"),
        ("Zm9vYmFy", "foobar"),
    ] {
        assert_eq!(base64_decode(text).unwrap(), bytes.as_bytes(), "{text}");
        assert_eq!(base64_encode(bytes.as_bytes()), text);
    }
    // Without padding, and with a line break.
    assert_eq!(base64_decode("Zm9vYg").unwrap(), b"foob");
    assert_eq!(base64_decode("Zm9v\r\nYmFy").unwrap(), b"foobar");
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(base64_decode(&base64_encode(&all)).unwrap(), all);
    for bad in ["Zm9v!", "Zg==Zg", "Z", "Zh=="] {
        assert!(base64_decode(bad).is_err(), "{bad}");
    }
}

#[test]
fn local_counts_review_roles_first_and_export_only_the_exact_report() {
    let dir = scratch("local-counts");
    let s = app(&dir);
    let csv = format!(
        "{}\r\nA,Example,2024-10-02,24,Main,Gate,holdout,77,1,2,3,BA,95\r\n",
        tm_run::counts::HEADER
    );
    let plan = call(&s, "counts_prepare", json!({"csv":csv})).unwrap();
    assert_eq!(
        plan["csv_sha256"],
        tm_data::sha256::sha256_hex(csv.as_bytes())
    );
    assert_eq!(plan["holdout"], 1);
    assert!(plan["rows"][0].get("modeled").is_none());
    assert!(plan["rows"][0]["weekday_vehicles"].is_null());
    let calibration = csv.replace("holdout", "calibration");
    let open_plan = call(&s, "counts_prepare", json!({"csv":calibration})).unwrap();
    assert_eq!(open_plan["rows"][0]["weekday_vehicles"], 95);
    let run = dir.join("run");
    write_run_json(&run, &["50007".into()], 9, tm_run::BUILD_ID);
    write_results(&run, "Example");
    for name in ["README.txt", "results/trips.csv"] {
        std::fs::write(run.join(name), "example").unwrap();
    }
    std::fs::write(
        run.join("inputs/network_links.csv"),
        "link_id,a_node,b_node,osm_way_ids\n1,2,3,77\n2,4,5,88\n",
    )
    .unwrap();
    std::fs::write(run.join("results/link_volumes.csv"),
        "link_id,a_node,b_node,two_way,name,ref,class,inside_region,daily_ab,daily_ba,daily_total\n1,2,3,true,Main,,local,true,50,100,150\n2,4,5,true,Lake,,local,true,10,12,22\n").unwrap();
    write_json(
        &run.join("results/link_volumes.geojson"),
        &json!({
            "type":"FeatureCollection", "attribution":"Test", "license":"Example",
            "features":[{"type":"Feature","properties":{"link_id":1},
                "geometry":{"type":"LineString","coordinates":[[-72.,44.],[-73.,43.]]}},
                {"type":"Feature","properties":{"link_id":2},
                "geometry":{"type":"LineString","coordinates":[[-72.,44.],[-72.,45.]]}}]
        }),
    );
    let hash = tm_run::outputs::write_manifest_for(&run).unwrap();
    let mut args = json!({"dir":display_path(&run),"csv":csv,"csv_sha256":plan["csv_sha256"]});
    assert!(call(&s, "run_counts", args.clone()).is_err());
    args["expected_results_sha256"] = json!(hash);
    let result = call(&s, "run_counts", args.clone()).unwrap();
    // No reserved volumes, aggregates or screenlines in the first view.
    assert_eq!(result["reserved"], 1);
    assert!(result.get("report").is_none());
    for key in ["rows", "summaries", "screenlines"] {
        assert_eq!(result["review"][key], json!([]));
    }
    args["report_sha256"] = result["report_sha256"].clone();
    assert!(
        call(&s, "run_export_counts", args.clone())
            .unwrap_err()
            .contains("holdout")
    );
    args["map_role"] = json!("holdout");
    assert!(
        call(&s, "run_counts", args.clone())
            .unwrap_err()
            .contains("holdout")
    );
    assert!(
        call(&s, "run_export_counts", args.clone())
            .unwrap_err()
            .contains("holdout")
    );
    args.as_object_mut().unwrap().remove("map_role");
    args["review_holdout"] = json!(true);
    let opened = call(&s, "run_counts", args.clone()).unwrap();
    assert_eq!(opened["report_sha256"], result["report_sha256"]);
    assert_eq!(opened["review"]["rows"][0]["difference"], 5.0);
    assert_eq!(opened["review"]["screenlines"][0]["observed"], 95.);
    assert!(opened["review"]["rows"][0]["assignable"].is_null());
    args["report_sha256"] = json!("stale report");
    assert!(
        call(&s, "run_counts", args.clone())
            .unwrap_err()
            .contains("changed")
    );
    assert!(call(&s, "run_export_counts", args.clone()).is_err());
    args["map_role"] = json!("holdout");
    // A screen map must use exactly the reviewed role and report, too.
    assert!(call(&s, "run_counts", args.clone()).is_err());
    assert!(
        call(&s, "run_export_counts", args.clone())
            .unwrap_err()
            .contains("changed")
    );
    assert!(!run.join("exports").exists());
    args["report_sha256"] = result["report_sha256"].clone();
    let preview = call(&s, "run_counts", args.clone()).unwrap();
    assert!(!run.join("exports").exists());
    let layer = call(&s, "run_export_counts", args.clone()).unwrap();
    let path = layer["path"].as_str().unwrap();
    assert!(path.ends_with(".geojson"));
    let map: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(preview, map);
    assert_eq!(
        map["features"][0]["geometry"]["coordinates"][0],
        json!([-73., 43.])
    );
    args["map_role"] = json!("calibration");
    assert!(
        call(&s, "run_export_counts", args.clone())
            .unwrap_err()
            .contains("No matched")
    );
    args.as_object_mut().unwrap().remove("map_role");
    let saved = call(&s, "run_export_counts", args.clone()).unwrap();
    let second = call(&s, "run_export_counts", args.clone()).unwrap();
    assert_ne!(saved["path"], second["path"]);
    let bytes = std::fs::read(saved["path"].as_str().unwrap()).unwrap();
    assert_eq!(result["report_sha256"], tm_data::sha256::sha256_hex(&bytes));
    let full: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(full["rows"][0]["weekday_vehicles"], 95);
    // An analyst can review the calibration rows and export their map
    // without receiving any reserved value, even in a screenline total.
    let both =
        format!("{csv}B,Example,2024-10-02,24,Lake,Bridge,calibration,88,2,4,5,total,21\r\n");
    let mut request = json!({
        "dir": display_path(&run), "csv": both, "expected_results_sha256": hash,
        "csv_sha256": tm_data::sha256::sha256_hex(both.as_bytes())
    });
    let first = call(&s, "run_counts", request.clone()).unwrap();
    assert_eq!(first["review"]["rows"][0]["difference"], 1.);
    request["report_sha256"] = first["report_sha256"].clone();
    request["map_role"] = json!("calibration");
    let map = call(&s, "run_counts", request.clone()).unwrap();
    assert_eq!(map["features"].as_array().unwrap().len(), 1);
    assert_eq!(map["features"][0]["properties"]["site"], "B");
    request.as_object_mut().unwrap().remove("map_role");
    request["review_holdout"] = json!(true);
    let last = call(&s, "run_counts", request).unwrap();
    for (view, role, count) in [(first, "calibration", 21.), (last, "holdout", 95.)] {
        for key in ["rows", "screenlines"] {
            let shown = view["review"][key].as_array().unwrap();
            assert_eq!(shown.len(), 1);
            assert_eq!(shown[0]["role"], role);
        }
        // One summary for all roads and one for the local road class.
        let groups = view["review"]["summaries"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert!(groups[0]["road_class"].is_null());
        assert_eq!(groups[1]["road_class"], "local");
        for group in groups {
            assert_eq!(group["role"], role);
            assert_eq!(group["mean_observed"], count);
        }
    }
    assert_eq!(
        tm_run::outputs::verify_saved_run(&run)
            .unwrap()
            .results_sha256,
        hash
    );
    args["csv"] = json!(csv.replace("holdout", "calibration"));
    assert!(
        call(&s, "run_counts", args.clone())
            .unwrap_err()
            .contains("roles changed")
    );
    args["csv"] = json!(csv);
    std::fs::write(run.join("results/trips.csv"), "different").unwrap();
    assert!(
        call(&s, "run_export_counts", args)
            .unwrap_err()
            .contains("trips.csv")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// Fictional saved studies with complete target, traffic and trip evidence.
fn paired_study(dir: &Path, name: &str, seed: u32, adjusted: bool, trips: f64) -> String {
    use tm_run::adjust::{self, AdjustRecord, Distance, Measures, PassRecord, Share};
    let run = dir.join(name);
    write_run_json(&run, &["50007".into()], seed, tm_run::BUILD_ID);
    write_results(&run, "Example");
    for file in [
        "README.txt",
        "results/trips.csv",
        "results/link_volumes.csv",
        "inputs/network_links.csv",
        "inputs/zone_crosswalk.csv",
        "inputs/households.csv",
        "inputs/persons.csv",
        "inputs/land_use.csv",
        "inputs/zone_connectors.csv",
        "inputs/skims_summary.csv",
    ] {
        std::fs::write(run.join(file), "example").unwrap();
    }
    let mut settings = read_json(&run.join("run.json")).unwrap();
    settings["model_pack"]["sha256_of_files"] = json!("a".repeat(64));
    settings["feedback"] = json!({});
    settings["include_private_schools"] = json!(false);
    let mut summary = read_json(&run.join("summary.json")).unwrap();
    summary["seed"] = json!(seed);
    let no_transit = adjusted && seed == 1;
    summary["totals"] = json!({
        "trips_per_person": trips, "person_trips": 100, "average_trip_miles": 3,
        "road_demand_vehicle_trips_daily": 75, "vehicle_miles_daily_assigned_inside_region": 200,
        "vehicle_miles_daily_assigned_inside_region_residents": 150
    });
    summary["mode_shares"] = if no_transit {
        json!({"person_trips": {"drive_alone":1.0}, "person_trips_by_mode":{"DRIVEALONEFREE":100}})
    } else {
        json!({"person_trips": {"drive_alone":0.99,"transit":0.01},
                   "person_trips_by_mode":{"DRIVEALONEFREE":99,"WALK_LOC":1}})
    };
    let shares = |keys: [&str; 5], targets: [f64; 5]| {
        keys.into_iter()
            .zip(targets)
            .map(|(key, target)| Share {
                key: key.into(),
                target,
                model: target,
            })
            .collect()
    };
    let first = Measures {
        auto: shares(["0", "1", "2", "3", "4+"], [10., 30., 40., 15., 5.]),
        mode: shares(
            ["drove_alone", "carpool", "transit", "walk", "bicycle"],
            [40., 20., 10., 20., 10.],
        ),
        distance: Some(Distance {
            target: 10.,
            model: 9.75,
        }),
        ..Measures::default()
    };
    let mut final_values = first.clone();
    if no_transit {
        final_values.mode[0].model = 50.;
        final_values.mode[2].model = 0.;
    }
    let table = |key: &str, values: &[Share], distance: bool| {
        let dataset = match key {
            "vehicles_available" => "Fictional ACS table B25044",
            "commute_mode" => "Fictional ACS table B08301",
            "commute_distance" => "Fictional LODES",
            _ => unreachable!(),
        };
        let cols = if distance {
            ["model", "lodes"]
        } else {
            ["model_share", "acs_share"]
        };
        let columns = cols.map(|name| {
            json!({"key":name, "label":name,
                "unit":if distance {"miles"} else {"percent"}})
        });
        let rows: Vec<_> = values
            .iter()
            .map(|s| {
                json!({"key":s.key, "label":s.key,
                "cells":[{"number":s.model},{"number":s.target}]})
            })
            .collect();
        json!({"key":key,"title":key,"model_label":STATUS, "summary":[], "notes":[], "guidelines":[],
                "sources":[{"dataset":dataset,"publisher":"Fictional","detail":"","vintage":if distance {"2024"} else {"2020 to 2024"}}],
                "tables":[{"key":if distance {"measures"} else {"region"},"title":key,"columns":columns,"rows":rows}]})
    };
    let check = json!({"comparisons":[
        table("vehicles_available", &final_values.auto, false),
        table("commute_mode", &final_values.mode, false),
        table("commute_distance", &[Share{ key:"mean_straight".into(), model:9.75, target:10. }], true)
    ], "traffic_detail":{"count_sections":[{
        "direct_model_input":false, "route_id":"Example", "f_system":3, "facility_type":2,
        "aadt":100., "length_mi":1., "matched_length_mi":0.8,
        "model_volume":if adjusted {115.} else {110.}, "trucks":null,
        "trucks_length_mi":0., "sections":[1]
    }]}});
    if adjusted {
        let record = AdjustRecord {
            status: STATUS.into(),
            sources: vec![
                "ACS 2020 to 2024 table B25044".into(),
                "ACS 2020 to 2024 table B08301".into(),
                "LODES 2024".into(),
            ],
            targets: ["vehicles_available", "commute_mode", "commute_distance"]
                .map(|k| (k.into(), k.into()))
                .into(),
            passes: vec![PassRecord {
                pass: 1,
                measures: first,
                shifts: Default::default(),
                outside: vec![],
            }],
            after: Some(final_values),
            finished: true,
            ..AdjustRecord::default()
        };
        settings["constant_adjustment"] = adjust::settings_json();
        summary["constant_adjustment"] = adjust::summary_json(&record);
        write_json(
            &run.join("inputs/adjusted_constants/adjustment.json"),
            &json!(record),
        );
    }
    write_json(&run.join("run.json"), &settings);
    write_json(&run.join("summary.json"), &summary);
    write_json(&run.join("reality_check.json"), &check);
    let mut sources = read_json(&run.join("provenance.json")).unwrap();
    sources["ledger"]["records"][0]["sha256"] = json!("b".repeat(64));
    sources["ledger"]["records"][0]["size_bytes"] = json!(3);
    write_json(&run.join("provenance.json"), &sources);
    tm_run::outputs::write_manifest_for(&run).unwrap()
}

#[test]
fn paired_reader_checks_all_measures_and_distinguishes_zero_from_missing() {
    let dir = scratch("paired-measures");
    let s = app(&dir);
    let signature = paired_study(&dir, "original", 1, false, 2.);
    paired_study(&dir, "paired", 1, true, 2.25);
    paired_study(&dir, "control", 2, false, 2.5);
    paired_study(&dir, "other", 2, true, 3.);
    let paired = dir.join("paired");
    let args = json!({"dir":dir.join("original"), "expected_results_sha256":signature,
        "other_dirs":[dir.join("other"),dir.join("control"),paired]});
    let report = || call(&s, "run_pairs", args.clone()).unwrap()["report"].clone();
    let result = report();
    let metrics = result["metrics"].as_array().unwrap();
    assert_eq!(metrics.len(), 19);
    assert_eq!(result["hpms_compared_sections"], 1);
    for m in metrics {
        assert_eq!(m["paired"], 2, "{}", m["key"]);
        assert!(m["summary"].is_object());
        for row in m["values"].as_array().unwrap() {
            for cell in ["borrowed", "adjusted", "change"] {
                assert!(row[cell].is_number(), "{} {cell}", m["key"]);
            }
        }
    }
    let metric = |r: &Value, key: &str| {
        r["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["key"] == key)
            .unwrap()
            .clone()
    };
    let transit = metric(&result, "transit_share_pct");
    assert_eq!(transit["values"][0]["change"], -1.);
    assert_eq!(transit["summary"]["mean_change"], -0.5);
    assert_eq!(
        metric(&result, "gap.commute_mode.transit")["values"][0]["change"],
        10.
    );
    assert_eq!(
        metric(&result, "hpms_percent_rmse")["summary"]["mean_change"],
        5.
    );
    let read = || call(&s, "run_results", json!({"dir":paired})).unwrap();
    assert_eq!(read()["transit_share"], 0.);
    // Simulate older, internally consistent files with incomplete measurements.
    let mut summary = read_json(&paired.join("summary.json")).unwrap();
    summary["mode_shares"]
        .as_object_mut()
        .unwrap()
        .remove("person_trips_by_mode");
    write_json(&paired.join("summary.json"), &summary);
    let mut check = read_json(&paired.join("reality_check.json")).unwrap();
    check["comparisons"][2]["key"] = json!("renamed_distance");
    write_json(&paired.join("reality_check.json"), &check);
    tm_run::outputs::write_manifest_for(&paired).unwrap();
    let missing = report();
    assert!(read()["transit_share"].is_null());
    for key in ["gap.commute_distance.mean_straight", "transit_share_pct"] {
        let m = metric(&missing, key);
        assert_eq!(m["paired"], 1);
        assert!(m["summary"].is_null());
        assert!(m["values"][0]["change"].is_null());
    }
    assert_eq!(metric(&missing, "hpms_percent_rmse")["paired"], 2);
    // Equal numbers from different releases are still different evidence.
    check["comparisons"][0]["sources"][0]["vintage"] = json!("2021 to 2025");
    // An earlier app could mark a later comparison as fitted by key alone.
    check["comparisons"][0]["target"] = json!("Original fitted target");
    check["adjustment"] = json!({"summary":[],"targets":["vehicles_available"],"checks":[]});
    write_json(&paired.join("reality_check.json"), &check);
    tm_run::outputs::write_manifest_for(&paired).unwrap();
    let old = read();
    assert!(old["reality_check"]["comparisons"][0]["target"].is_null());
    assert_eq!(
        old["reality_check"]["adjustment"]["unconfirmed_targets"],
        json!(["vehicles_available"])
    );
    assert_eq!(
        read_json(&paired.join("reality_check.json")).unwrap(),
        check
    );
    assert!(
        call(&s, "run_pairs", args)
            .unwrap_err()
            .contains("observed target")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_older_study_keeps_each_confirmed_target_and_loses_only_the_changed_one() {
    let dir = scratch("saved-targets");
    let s = app(&dir);
    paired_study(&dir, "older", 2, true, 3.);
    let run = dir.join("older");
    let path = run.join("reality_check.json");
    let keys = ["vehicles_available", "commute_mode", "commute_distance"];
    let mut check = read_json(&path).unwrap();
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(check["comparisons"][i]["key"], *key);
        check["comparisons"][i]["target"] = json!("Original fitted target");
    }
    // The table can include modes left out of the target, so its five shares
    // need not add up to 100. The original target was scaled to 100.
    let modes = check["comparisons"][1]["tables"][0]["rows"]
        .as_array_mut()
        .unwrap();
    for row in modes {
        let observed = row["cells"][1]["number"].as_f64().unwrap();
        row["cells"][1]["number"] = json!(observed / 2.);
    }
    check["adjustment"] = json!({"summary":[],"targets":keys,"checks":[]});
    let reopen = |saved: &Value| {
        write_json(&path, saved);
        tm_run::outputs::write_manifest_for(&run).unwrap();
        let shown = call(&s, "run_results", json!({"dir":run})).unwrap()["reality_check"].clone();
        assert_eq!(&read_json(&path).unwrap(), saved);
        shown
    };
    let shown = reopen(&check);
    for i in 0..keys.len() {
        assert_eq!(
            shown["comparisons"][i]["target"], "Original fitted target",
            "{} lost its label",
            keys[i]
        );
    }
    assert_eq!(shown["adjustment"]["targets"], json!(keys));
    assert!(shown["adjustment"]["unconfirmed_targets"].is_null());
    // A changed observation removes that label alone.
    for (changed, key) in keys.iter().enumerate() {
        let mut updated = check.clone();
        let cell = &mut updated["comparisons"][changed]["tables"][0]["rows"][0]["cells"][1];
        cell["number"] = json!(cell["number"].as_f64().unwrap() + 0.01);
        let shown = reopen(&updated);
        for i in 0..keys.len() {
            assert_eq!(
                shown["comparisons"][i]["target"].is_null(),
                i == changed,
                "{} after a change to {key}",
                keys[i]
            );
        }
        assert_eq!(shown["adjustment"]["unconfirmed_targets"], json!([key]));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn paired_export_checks_the_other_runs_again_even_if_the_open_run_is_unchanged() {
    let dir = scratch("paired-export");
    let s = app(&dir);
    let make = |name: &str, seed: u32, adjusted: bool, trips: f64| {
        paired_study(&dir, name, seed, adjusted, trips)
    };
    let signature = make("original", 1, false, 2.);
    make("paired", 1, true, 2.25);
    make("control", 2, false, 2.5);
    make("other", 2, true, 3.);
    let open = dir.join("original");
    let mut args = json!({
        "dir":display_path(&open),
        "expected_results_sha256":signature,
        "other_dirs":[dir.join("other"),dir.join("control"),dir.join("paired")],
    });
    let viewed = call(&s, "run_pairs", args.clone()).unwrap();
    let report = &viewed["report"];
    let metric = report["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == "trips_per_person")
        .unwrap();
    assert_eq!(metric["summary"]["mean_change"], 0.375);
    assert_eq!(report["all_converged"], false);
    assert!(!open.join("exports").exists());
    args["report_sha256"] = viewed["report_sha256"].clone();
    // A different finished run has replaced the fourth folder. Its own
    // manifest verifies, but its contribution to the displayed result changed.
    make("other", 2, true, 2.25);
    assert!(
        call(&s, "run_export_pairs", args.clone())
            .unwrap_err()
            .contains("comparison changed")
    );
    assert!(!open.join("exports").exists());
    let updated = call(&s, "run_pairs", args.clone()).unwrap();
    args["report_sha256"] = updated["report_sha256"].clone();
    let saved = call(&s, "run_export_pairs", args).unwrap();
    let bytes = std::fs::read(saved["path"].as_str().unwrap()).unwrap();
    assert_eq!(
        tm_data::sha256::sha256_hex(&bytes),
        updated["report_sha256"]
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        updated["report"]
    );
    assert_eq!(
        tm_run::outputs::verify_saved_run(&open)
            .unwrap()
            .results_sha256,
        signature
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn paired_comparisons_reject_missing_folders_and_unconfirmed_exports() {
    let dir = scratch("pair-review");
    let s = app(&dir);
    let run = dir.join("run");
    write_run_json(&run, &["50007".into()], 9, tm_run::BUILD_ID);
    write_results(&run, "Example");
    let mut args =
        json!({"dir":display_path(&run),"expected_results_sha256":"old","other_dirs":[]});
    assert!(
        call(&s, "run_pairs", args.clone())
            .unwrap_err()
            .contains("complete pairs")
    );
    args["other_dirs"] = json!(["unknown", "unknown", "unknown"]);
    assert!(
        call(&s, "run_export_pairs", args)
            .unwrap_err()
            .contains("no run folder")
    );
    assert!(!run.join("exports").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn opening_a_legacy_adjustment_recomputes_missing_fit_without_rewriting_it() {
    let dir = scratch("legacy-fit");
    let s = app(&dir);
    let run = dir.join("run");
    write_run_json(&run, &["50007".into()], 9, tm_run::BUILD_ID);
    write_results(&run, "Example");
    let path = run.join("summary.json");
    let mut summary = read_json(&path).unwrap();
    summary["constant_adjustment"] = json!({
        "settings":tm_run::adjust::settings_json(),
        "passes":[],
        "within_tolerance_after_last_pass":true,
        "after_final_loop":{"auto":[],"mode":[],"distance":null}
    });
    write_json(&path, &summary);
    let before = std::fs::read(&path).unwrap();
    let result = call(&s, "run_results", json!({"dir":display_path(&run)})).unwrap();
    let final_fit = &result["summary"]["constant_adjustment"]["fit"]["final_loop"];
    assert_eq!(final_fit["all_within"], false);
    assert_eq!(final_fit["unavailable"], 11);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn verified_map_export_checks_the_displayed_run_again_before_writing() {
    let dir = scratch("export-recheck");
    let s = app(&dir);
    let run = dir.join("run");
    write_run_json(&run, &["50007".into()], 3, tm_run::BUILD_ID);
    write_results(&run, "Test county");
    for name in [
        "README.txt",
        "results/link_volumes.csv",
        "results/trips.csv",
    ] {
        std::fs::write(run.join(name), b"original").unwrap();
    }
    let hash = tm_run::outputs::write_manifest_for(&run).unwrap();
    let mut args = json!({
        "dir": display_path(&run), "name": "daily", "png_base64": base64_encode(&PNG_SIGNATURE)
    });
    let error = call(&s, "run_export_image", args.clone()).unwrap_err();
    assert!(error.contains("Reopen"), "{error}");
    args["expected_results_sha256"] = json!("not a result");
    let error = call(&s, "run_export_image", args.clone()).unwrap_err();
    assert!(error.contains("Reopen"), "{error}");
    args["expected_results_sha256"] = json!(hash);
    let trips = run.join("results/trips.csv");
    std::fs::write(&trips, b"altered!").unwrap();
    let error = call(&s, "run_export_image", args.clone()).unwrap_err();
    assert!(error.contains("trips.csv"), "{error}");
    // A different valid study in the same folder also needs to be reopened.
    assert_ne!(tm_run::outputs::write_manifest_for(&run).unwrap(), hash);
    let error = call(&s, "run_export_image", args.clone()).unwrap_err();
    assert!(error.contains("different results"), "{error}");
    assert!(!run.join("exports").exists());
    std::fs::write(&trips, b"original").unwrap();
    assert_eq!(tm_run::outputs::write_manifest_for(&run).unwrap(), hash);
    let saved = call(&s, "run_export_image", args).unwrap();
    assert_eq!(
        std::fs::read(saved["path"].as_str().unwrap()).unwrap(),
        PNG_SIGNATURE
    );
    assert_eq!(
        tm_run::outputs::verify_saved_run(&run)
            .unwrap()
            .results_sha256,
        hash
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_map_image_is_saved_in_the_run_folders_exports() {
    let dir = scratch("image");
    let s = app(&dir);
    let run = dir.join("a run");
    write_run_json(&run, &["50007".into()], 1, "b");
    let mut png = PNG_SIGNATURE.to_vec();
    png.extend_from_slice(b"the rest of a picture");
    // Explicit null means the displayed map already carries the file warning.
    let args = |name: &str, data: String| json!({ "dir": display_path(&run), "name": name, "png_base64": data, "expected_results_sha256": null });

    let saved = call(
        &s,
        "run_export_image",
        args(
            "Link volumes: Chittenden",
            format!("data:image/png;base64,{}", base64_encode(&png)),
        ),
    )
    .unwrap();
    let path = PathBuf::from(saved["path"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), run.join("exports"));
    let file = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        file.starts_with("link-volumes--chittenden-20") && file.ends_with(".png"),
        "{file}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        png,
        "the file is the image, byte for byte"
    );
    assert_eq!(saved["bytes"], png.len());
    // A second image in the same second gets its own file.
    let again = call(
        &s,
        "run_export_image",
        args("Link volumes: Chittenden", base64_encode(&png)),
    )
    .unwrap();
    let both = std::fs::read_dir(run.join("exports")).unwrap().count();
    assert!(both == 2 || again["path"] != saved["path"], "{again}");

    let e = call(
        &s,
        "run_export_image",
        args("x", base64_encode(b"GIF89a not a png")),
    )
    .unwrap_err();
    assert!(e.contains("not a PNG"), "{e}");
    let e = call(&s, "run_export_image", args("x", "@@@".into())).unwrap_err();
    assert!(e.contains("not base64"), "{e}");
    let e = call(&s, "run_export_image", args("??", base64_encode(&png))).unwrap_err();
    assert!(e.contains("needs a name"), "{e}");
    // Nothing is written outside a run folder.
    let e = call(
        &s,
        "run_export_image",
        json!({ "dir": display_path(&dir), "name": "x", "png_base64": base64_encode(&png) }),
    )
    .unwrap_err();
    assert!(e.contains("is not a run folder"), "{e}");
    assert!(!dir.join("exports").exists());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn small_helpers() {
    assert_eq!(
        parse_csv("a,b\r\n1,\"x, \"\"y\"\"\"\n\"line\nbreak\",2"),
        vec![
            vec!["a".to_string(), "b".into()],
            vec!["1".into(), "x, \"y\"".into()],
            vec!["line\nbreak".into(), "2".into()],
        ]
    );
    assert_eq!(parse_csv(""), Vec::<Vec<String>>::new());
    assert_eq!(
        parse_csv("a,\n"),
        vec![vec!["a".to_string(), String::new()]]
    );

    assert_eq!(duration_text(0.4), "under 1 second");
    assert_eq!(duration_text(1.0), "1 second");
    assert_eq!(duration_text(61.0), "1 minute 1 second");
    assert_eq!(duration_text(1236.7), "20 minutes 37 seconds");
    assert_eq!(duration_text(3723.0), "1 hour 2 minutes");

    assert_eq!(file_stamp("2026-11-15T21:30:45Z"), "20261115-213045");
    let dir = scratch("ids");
    let id = new_run_id(&dir, "Chittenden County, VT", "2026-11-15T21:30:45Z");
    assert_eq!(id, "chittenden-county-vt-20261115-213045");
    assert!(valid_id(&id));
    std::fs::create_dir_all(dir.join(&id)).unwrap();
    assert_eq!(
        new_run_id(&dir, "Chittenden County, VT", "2026-11-15T21:30:45Z"),
        format!("{id}-2")
    );
    assert_eq!(
        new_run_id(&dir, "  ///  ", "2026-11-15T21:30:45Z"),
        "region-20261115-213045"
    );
    let long = new_run_id(&dir, &"Añb ".repeat(40), "2026-11-15T21:30:45Z");
    assert!(valid_id(&long) && long.len() < 70, "{long}");
    for bad in ["", "a/b", "a\\b", "..", "A-run", "a run", "a.json"] {
        assert!(!valid_id(bad), "{bad}");
    }
    assert_eq!(
        typed_path("  \"C:\\runs\\my run\" "),
        PathBuf::from("C:\\runs\\my run")
    );
    // Paths are shown the way File Explorer shows them.
    if cfg!(windows) {
        assert_eq!(
            display_path(Path::new("C:/Users/x\\runs/a")),
            "C:\\Users\\x\\runs\\a"
        );
        assert_eq!(
            display_path(Path::new("\\\\?\\C:\\app\\packs\\mtc-tm1")),
            "C:\\app\\packs\\mtc-tm1"
        );
        assert_eq!(
            display_path(Path::new("\\\\?\\UNC\\server\\share\\run")),
            "\\\\?\\UNC\\server\\share\\run"
        );
    }
    // Every stage has its two texts, and no text uses an em dash.
    for stage in Stage::ALL {
        let (does, typical) = stage_text(stage);
        assert!(does.ends_with('.') && typical.ends_with('.'), "{stage:?}");
        assert!(!does.contains('\u{2014}') && !typical.contains('\u{2014}'));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_pack_is_found_in_the_resource_folder() {
    // TM_PACK_DIR is not set in the test environment; if it is, this test
    // would read it, so it is skipped out loud.
    if std::env::var_os("TM_PACK_DIR").is_some() {
        panic!("unset TM_PACK_DIR to run this test");
    }
    let dir = scratch("pack");
    let pack = dir.join("packs").join("mtc-tm1");
    std::fs::create_dir_all(&pack).unwrap();
    // A folder without pack.json is not a pack; the search then walks up
    // from the program and the working directory, where the repository's
    // own pack is (this test runs inside the repository).
    let found = find_pack(Some(&dir));
    assert_ne!(found.as_deref(), Some(pack.as_path()));
    std::fs::write(pack.join("pack.json"), "{}").unwrap();
    assert_eq!(find_pack(Some(&dir)).as_deref(), Some(pack.as_path()));
    std::fs::remove_dir_all(&dir).ok();
}

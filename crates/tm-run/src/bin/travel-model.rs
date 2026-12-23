//! `travel-model`: the command line. It runs the same jobs as the desktop
//! app, without a window.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use tm_run::{CancelFlag, FeedbackOptions, RunEvent, RunOptions, Stage};

const USAGE: &str = "\
travel-model: a regional travel model built from public data

USAGE
  travel-model run --county FIPS [--county FIPS ...] --out FOLDER [options]
  travel-model check --run FOLDER [--cache FOLDER] [--pack FOLDER] [--offline]
                     [--allow-unverified-work]
  travel-model verify --run FOLDER  (read-only file and results signature check)
  travel-model counts --template
  travel-model counts --file COUNTS.csv --plan
  travel-model counts --file COUNTS.csv --run FOLDER --expect CSV_SHA256 [--geojson ROLE]
  travel-model pairs --run FOLDER --run FOLDER [--run FOLDER ...]
  travel-model plan --county FIPS [--county FIPS ...] [--cache FOLDER] [--offline] [--json]
  travel-model counties TEXT [--cache FOLDER] [--offline]
  travel-model stages
  travel-model help

RUN OPTIONS
  --county FIPS        a county by its five-digit FIPS code (state and county),
                       for example 06057 for Nevada County, California; repeat
                       for a region of several counties
  --out FOLDER         the run folder (must be empty unless --resume or --overwrite)
  --seed N             random seed for the population and the model (default 1)
  --cache FOLDER       public data cache (default: the desktop app's cache,
                       %LOCALAPPDATA%\\io.github.nfredmond.travel-model\\data-cache,
                       or TM_DATA_CACHE when set)
  --offline            use only the cache; stop with the list of missing files
  --threads N          worker threads for transit skims, assignment, and the
                       demand model (default 0: every core for skims and
                       assignment, up to 4 for the demand model, which runs
                       slower on more; results do not depend on it)
  --max-iterations N   feedback iterations at most, warm-up included
                       (default 4: one warm-up and up to three on every
                       household)
  --converge-percent X stop when two successive full-population iterations
                       differ by less than X percent in assigned link
                       volumes and in road skim times (default 2), and
                       all five assignment gap targets are met
  --sample-shares A,B  share of households in each warm-up iteration
                       (default 0.25; `none` for no warm-up; every later
                       iteration and the last one run every household)
  --assignment-iterations N  iteration cap per period assignment (default 200)
  --households-per-chunk N   households per parallel chunk of the demand model
  --choosers-per-chunk N     persons per parallel chunk of location choice
  --name TEXT          region name (default: county names from the Census)
  --pack FOLDER        model pack folder (default: packs/mtc-tm1 beside the
                       program or in a parent folder, or TM_PACK_DIR)
  --resume             continue the run in --out from its last finished stage
  --overwrite          delete the run in --out and start over
  --stop-after STAGE   stop after a stage (see `travel-model stages`)
  --private-schools    include private schools: the program prints the NCES
                       Data Usage Agreement for the Private School Survey and
                       asks you to accept it before it downloads the file
  --accept-nces-private-school-agreement
                       include private schools without being asked; you
                       confirm you have read and accepted the agreement
                       (statistical use only), which the program prints
  --adjust-constants   after the feedback loop, shift the borrowed model's
                       constants (auto ownership, work tour mode) and its
                       workplace distance terms toward targets for ACS
                       vehicles available, ACS commute mode, and the LODES
                       mean home-to-work distance, then run the loop again.
                       Check final fit and missing targets in summary.json.
                       Time and cost coefficients stay as borrowed, and the
                       results are labeled as adjusted, not locally
                       estimated. Off by default. It adds up to six demand
                       runs and a second feedback loop to the run time. The
                       taxi and ride-hail share is not a target, and those
                       constants stay as borrowed.
  --telecommute        model hybrid work: each worker who does not work
                       from home chooses to telecommute 0, 1, 2 to 3, or 4
                       days a week, with coefficients borrowed from MWCOG's
                       model in ActivitySim. Not calibrated to the region
                       (ACS does not count telecommuting days); a
                       sensitivity test, not a forecast. Off by default.
  --mtc-volume-delay   congested road times from Travel Model One's
                       volume-delay curves by road type (its freeway curve
                       and its Akcelik curve) instead of the BPR curves.
                       Over capacity the Akcelik curve adds delay on each
                       link whatever its length, and OpenStreetMap splits
                       roads into short links, so a congested route can
                       collect that delay many times over; a sensitivity
                       test. Off by default.
  --explicit-error-terms
                       give each person a fixed random preference for each
                       option, tied to that option; the person takes the
                       option with the highest total (ActivitySim's
                       use_explicit_error_terms). Under the same seed, a
                       scenario then changes only the choices of people
                       for whom the change outweighs their preference, so
                       there is less noise between scenarios. It does not
                       change coefficients, expected shares, or the
                       uncalibrated status. Compare a scenario only with a
                       base run made with the same setting and seed. Off
                       by default.
  --vehicles           give each household vehicle a body type, age, and
                       fuel type, and each tour a vehicle, with models
                       borrowed from ActivitySim's MTC extended example;
                       mode choice then prices driving at that vehicle's
                       operating cost. Writes results/vehicles.csv and the
                       fleet and vehicle miles by fuel in summary.json.
                       Uncalibrated, and a 2017 fleet (no vehicle newer
                       than model year 2017); use the fuel shares to
                       compare scenarios, not as a forecast. Not allowed
                       with --telecommute or --school-escorting. Off by default.
  --school-escorting   model school drop-offs and pickups by household
                       members. Uses the MTC extended example, with empty
                       passenger lists counted as zero. Writes
                       results/escort_bundles.csv. Uncalibrated. Use
                       separately from --vehicles and --telecommute.
  --json-events        print progress as one JSON object per line on stdout

REALITY CHECK
  Every run ends by setting the model beside public observed data (ACS,
  LODES, HPMS traffic counts, NTD boardings). It writes reality_check.json
  in the run folder and a digest in summary.json, and prints the digest. The
  model is uncalibrated. Gaps in optional ACS, outbound LODES or HPMS data
  can change travel estimates. A warning explains the effect. Rerun the
  model to incorporate new inputs. NTD affects the comparison alone.
  `travel-model check` computes the check again for a finished run folder
  without running the model: after missing data has become available, or
  with a newer version of the program. Each comparison goes in a new
  exports/check-* folder. The original evidence and manifest stay unchanged.
  --allow-unverified-work  for older runs without checksums of working files,
                       label the reconstruction unverified (requires --cache).
                       Saved results must still pass their original checks.
  --run FOLDER         the finished run folder
  --cache FOLDER       public data cache (default: the cache the run used)
  --pack FOLDER        the model pack the run used (default as for `run`)
  --offline            read only the cache; download nothing

LOCAL WEEKDAY COUNTS
  Use --template for the CSV header. Enter one complete weekday per site
  with hours 24. Copy link_id, both nodes in order and the OSM way at the
  site from inputs/network_links.csv. Confirm the direction on a map.
  Use AB, BA or total and assign each group to calibration or holdout.
  Leave screenline blank unless the rows form a complete set of crossings.
  --plan checks dates, roles and duplicate coverage before reading a study.
  Pass that plan's csv_sha256 as --expect to compare. Both commands print
  JSON to standard output and leave the study and public cache unchanged.
  --geojson ROLE       export matched calibration or holdout links in WGS 84
                       instead of the full report. Use one role at a time.

PAIRED ADJUSTMENT REVIEW
  Repeat --run for every finished folder. Include at least two seeds and
  exactly one borrowed and one adjusted run per seed. The engine checks
  settings, source records, input files and count coverage. It prints
  a JSON report of adjusted minus borrowed changes and seed variability.
  These are descriptive comparisons. They do not validate a forecast.

EXIT CODES
  0 finished; 1 nothing found or internal error; 2 bad request or folder in use;
  3 public data missing or not downloadable; 4 a stage failed; 5 cancelled;
  6 a file could not be read or written
";

fn default_cache() -> PathBuf {
    if let Ok(p) = std::env::var("TM_DATA_CACHE") {
        return PathBuf::from(p);
    }
    if let Ok(p) = std::env::var("TM_APP_DIR") {
        return PathBuf::from(p).join("data-cache");
    }
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("io.github.nfredmond.travel-model")
        .join("data-cache")
}

fn default_pack() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TM_PACK_DIR") {
        return Some(PathBuf::from(p));
    }
    let mut starts = Vec::new();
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
            if p.join("pack.json").is_file() {
                return Some(p);
            }
            d = dir.parent();
        }
    }
    None
}

struct Args {
    rest: Vec<String>,
}

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        match self.rest.iter().position(|a| a == name) {
            Some(i) => {
                self.rest.remove(i);
                true
            }
            None => false,
        }
    }

    fn values(&mut self, name: &str) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        while let Some(i) = self.rest.iter().position(|a| a == name) {
            if i + 1 >= self.rest.len() {
                return Err(format!("{name} needs a value"));
            }
            // An option is never another option's value: `--out --resume`
            // would otherwise name a folder "--resume".
            if self.rest[i + 1].starts_with("--") {
                return Err(format!(
                    "{name} needs a value, and {} is another option",
                    self.rest[i + 1]
                ));
            }
            out.push(self.rest.remove(i + 1));
            self.rest.remove(i);
        }
        Ok(out)
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        let mut v = self.values(name)?;
        if v.len() > 1 {
            return Err(format!("{name} is given more than once"));
        }
        Ok(v.pop())
    }

    fn parsed<T: std::str::FromStr>(&mut self, name: &str) -> Result<Option<T>, String> {
        match self.value(name)? {
            None => Ok(None),
            Some(s) => s
                .parse()
                .map(Some)
                .map_err(|_| format!("{name} {s} is not a valid value")),
        }
    }

    fn done(self) -> Result<(), String> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(format!("unknown arguments: {}", self.rest.join(" ")))
        }
    }
}

fn counties(a: &mut Args) -> Result<Vec<String>, String> {
    let c = a.values("--county")?;
    if c.is_empty() {
        return Err(
            "name a county with --county FIPS (find codes with `travel-model counties NAME`)"
                .into(),
        );
    }
    Ok(c)
}

fn usage_error(m: &str) -> ExitCode {
    eprintln!("travel-model: {m}\n\nRun `travel-model help` for the options.");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    let cmd = argv.remove(0);
    let a = Args { rest: argv };
    match cmd.as_str() {
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        "stages" => {
            for s in Stage::ALL {
                println!("{:<24} {}", s.id(), s.title());
            }
            ExitCode::SUCCESS
        }
        "counties" => cmd_counties(a),
        "plan" => cmd_plan(a),
        "check" => cmd_check(a),
        "counts" => cmd_counts(a),
        "pairs" => cmd_pairs(a),
        "verify" => cmd_verify(a),
        "run" => cmd_run(a),
        other => usage_error(&format!("unknown command {other}")),
    }
}

fn cmd_counties(mut a: Args) -> ExitCode {
    let cache = match a.value("--cache") {
        Ok(c) => c.map(PathBuf::from).unwrap_or_else(default_cache),
        Err(e) => return usage_error(&e),
    };
    let offline = a.flag("--offline");
    if a.rest.is_empty() {
        return usage_error(
            "give part of a county name, for example `travel-model counties nevada`",
        );
    }
    let text = a.rest.join(" ");
    match tm_run::county_search(&text, &cache, offline) {
        Ok(hits) if hits.is_empty() => {
            eprintln!("No county name contains \"{text}\".");
            ExitCode::from(1)
        }
        Ok(hits) => {
            println!(
                "{:<6} {:<36} {:<5} {:>12}",
                "FIPS", "County", "State", "Land sq mi"
            );
            for h in hits {
                println!(
                    "{:<6} {:<36} {:<5} {:>12.1}",
                    h.fips, h.name, h.state, h.land_square_miles
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("travel-model: {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn human(b: u64) -> String {
    if b >= 1_000_000_000 {
        format!("{:.2} GB", b as f64 / 1e9)
    } else {
        format!("{:.1} MB", b as f64 / 1e6)
    }
}

fn plan_exit(plan: &[tm_run::DatasetPlan]) -> ExitCode {
    if plan.is_empty()
        || plan
            .iter()
            .any(|p| p.error.is_some() || !matches!(p.state.as_str(), "ready" | "to_download"))
    {
        // Match RunError::Data. Keep the per-source plan readable on stdout.
        ExitCode::from(3)
    } else {
        ExitCode::SUCCESS
    }
}

#[test]
fn incomplete_plans_fail_even_when_no_downloads_are_listed() {
    let row = |state: &str| tm_run::DatasetPlan {
        step: "osm".into(),
        title: "Roads".into(),
        state: state.into(),
        files: Vec::new(),
        error: None,
    };
    assert_eq!(
        plan_exit(&[row("ready"), row("to_download")]),
        ExitCode::SUCCESS
    );
    assert_eq!(plan_exit(&[]), ExitCode::from(3));
    for state in ["failed", "not_run", "cancelled"] {
        assert_eq!(plan_exit(&[row("ready"), row(state)]), ExitCode::from(3));
    }
    let mut bad = row("ready");
    bad.error = Some("unreadable catalog".into());
    assert_eq!(plan_exit(&[bad]), ExitCode::from(3));
}

fn cmd_plan(mut a: Args) -> ExitCode {
    let parsed = (|| -> Result<_, String> {
        let c = counties(&mut a)?;
        let cache = a
            .value("--cache")?
            .map(PathBuf::from)
            .unwrap_or_else(default_cache);
        let offline = a.flag("--offline");
        let json = a.flag("--json");
        a.done()?;
        Ok((c, cache, offline, json))
    })();
    let (c, cache, offline, json) = match parsed {
        Ok(x) => x,
        Err(e) => return usage_error(&e),
    };
    match tm_run::plan_datasets(&c, &cache, offline) {
        Ok((plan, report)) => {
            let exit = plan_exit(&plan);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&plan).expect("serializes")
                );
                return exit;
            }
            println!("Data cache: {}", cache.display());
            for p in &plan {
                println!("{:<12} {} ({})", p.state, p.title, p.step);
                for f in &p.files {
                    let size = f
                        .size_bytes
                        .map(human)
                        .unwrap_or_else(|| "size not reported".into());
                    println!("    {size:>18}  {}", f.what);
                    if let Some(n) = &f.note {
                        println!("    {:>18}  {n}", "");
                    }
                }
                if let Some(e) = &p.error {
                    println!("    error: {e}");
                }
            }
            if exit != ExitCode::SUCCESS {
                eprintln!(
                    "The data check was incomplete. The file list and download size may omit required sources."
                );
            }
            println!(
                "\n{} known files to download, {} reported by their servers{}.",
                report.to_download.iter().filter(|f| !f.is_listing).count(),
                human(report.known_bytes),
                if report.unknown_sizes > 0 {
                    format!(", {} with no size reported", report.unknown_sizes)
                } else {
                    String::new()
                }
            );
            exit
        }
        Err(e) => {
            eprintln!("travel-model: {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn cmd_run(mut a: Args) -> ExitCode {
    let parsed = (|| -> Result<(RunOptions, bool, bool), String> {
        let c = counties(&mut a)?;
        let out = a
            .value("--out")?
            .map(PathBuf::from)
            .ok_or("name the run folder with --out FOLDER")?;
        let cache = a
            .value("--cache")?
            .map(PathBuf::from)
            .unwrap_or_else(default_cache);
        let pack = match a.value("--pack")? {
            Some(p) => PathBuf::from(p),
            None => default_pack()
                .ok_or("no model pack found beside the program; pass --pack packs/mtc-tm1")?,
        };
        let mut o = RunOptions::new(c, out, cache, pack);
        if let Some(s) = a.parsed("--seed")? {
            o.seed = s;
        }
        if let Some(t) = a.parsed("--threads")? {
            o.threads = t;
        }
        let mut f = FeedbackOptions::default();
        if let Some(v) = a.parsed("--max-iterations")? {
            f.max_iterations = v;
        }
        if let Some(v) = a.parsed("--converge-percent")? {
            f.converge_percent = v;
        }
        if let Some(v) = a.parsed("--households-per-chunk")? {
            f.households_per_chunk = v;
        }
        if let Some(v) = a.parsed("--choosers-per-chunk")? {
            f.choosers_per_chunk = v;
        }
        if let Some(v) = a.parsed("--assignment-iterations")? {
            f.assignment_max_iterations = v;
        }
        if let Some(v) = a.value("--sample-shares")? {
            f.sample_shares = if v.trim().is_empty() || v == "none" {
                Vec::new()
            } else {
                v.split(',')
                    .map(|x| {
                        x.trim()
                            .parse::<f64>()
                            .map_err(|_| format!("--sample-shares: {x} is not a number"))
                    })
                    .collect::<Result<_, _>>()?
            };
        }
        o.feedback = f;
        o.region_name = a.value("--name")?;
        o.offline = a.flag("--offline");
        o.resume = a.flag("--resume");
        o.overwrite = a.flag("--overwrite");
        o.accept_nces_data_usage_agreement = a.flag("--accept-nces-private-school-agreement");
        o.adjust_constants = a.flag("--adjust-constants");
        o.telecommute = a.flag("--telecommute");
        o.mtc_volume_delay = a.flag("--mtc-volume-delay");
        o.explicit_error_terms = a.flag("--explicit-error-terms");
        o.vehicles = a.flag("--vehicles");
        o.school_escorting = a.flag("--school-escorting");
        let ask_private_schools = a.flag("--private-schools");
        if let Some(s) = a.value("--stop-after")? {
            o.stop_after = Some(
                Stage::from_id(&s)
                    .ok_or(format!("unknown stage {s}; see `travel-model stages`"))?,
            );
        }
        let json = a.flag("--json-events");
        a.done()?;
        Ok((o, json, ask_private_schools))
    })();
    let (mut opts, json, ask_private_schools) = match parsed {
        Ok(x) => x,
        Err(e) => return usage_error(&e),
    };
    // Private schools: the agreement is printed before anything is asked or
    // downloaded.
    if opts.accept_nces_data_usage_agreement {
        eprintln!(
            "{}\nAccepted with --accept-nces-private-school-agreement; private schools are included.",
            tm_data::schools::NCES_DATA_USAGE_AGREEMENT
        );
    } else if ask_private_schools {
        eprintln!("{}", tm_data::schools::NCES_DATA_USAGE_AGREEMENT);
        eprint!("Do you accept this agreement? Type yes to include private schools: ");
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        if answer.trim().eq_ignore_ascii_case("yes") {
            opts.accept_nces_data_usage_agreement = true;
            eprintln!("Accepted; private schools are included.");
        } else {
            eprintln!("Not accepted; the run counts public schools only.");
        }
    }
    // Download progress: a line every 10 percent, or every 50 MB when the
    // size is unknown.
    let last = Mutex::new(std::collections::BTreeMap::new());
    opts.download_progress = Some(Arc::new(move |p: &tm_data::Progress<'_>| {
        let (label, done, total) = (p.label, p.bytes_done, p.bytes_total);
        if total == Some(0) {
            return;
        }
        let mut slots = last.lock().expect("progress lock");
        let l = slots.entry(p.slot).or_insert_with(|| (String::new(), 0));
        let step = match total {
            Some(t) if t > 0 => (done * 10 / t).min(10),
            _ => done / 50_000_000,
        };
        if l.0 != label || l.1 != step {
            *l = (label.to_string(), step);
            let size = match total {
                Some(t) => format!("{} of {}", human(done), human(t)),
                None => human(done),
            };
            eprintln!("    downloading {label}: {size}");
        }
    }));
    let cancel = CancelFlag::new();
    let t0 = std::time::Instant::now();
    let change = |value| {
        let amount = tm_run::feedback::displayed_change(value, opts.feedback.converge_percent);
        format!("{amount} percent")
    };
    let mut progress = |e: &RunEvent| {
        if json {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{}", serde_json::to_string(e).unwrap_or_default());
            return;
        }
        let el = t0.elapsed().as_secs();
        let clock = format!("[{:02}:{:02}:{:02}]", el / 3600, el / 60 % 60, el % 60);
        match e {
            RunEvent::StageStarted {
                stage,
                index,
                count,
            } => {
                eprintln!("{clock} {}/{} {}", index + 1, count, stage.title())
            }
            RunEvent::StageResumed { stage } => {
                eprintln!("{clock}     finished in an earlier run: {}", stage.id())
            }
            RunEvent::Progress { message, .. } => eprintln!("{clock}     {message}"),
            RunEvent::StageFinished { stage, seconds } => {
                eprintln!("{clock}     done: {} in {seconds:.1} s", stage.id())
            }
            RunEvent::Iteration(r) => eprintln!(
                "{clock}     iteration {} ({} percent of households): volume change {}, skim change {}{}",
                r.iteration,
                tm_run::feedback::sample_percent(r.sample_share),
                r.volume_change_percent.map_or_else(
                    || {
                        if r.volume_change_from_zero {
                            "from zero".to_owned()
                        } else {
                            "n/a".to_owned()
                        }
                    },
                    change
                ),
                r.skim_change_percent
                    .map_or_else(|| "n/a".to_owned(), change),
                if r.converged { ", converged" } else { "" }
            ),
            RunEvent::Notice(n) => {
                if n.severity == tm_run::Severity::Warning {
                    eprintln!("{clock}     note: {}", n.message);
                }
            }
        }
    };
    match tm_run::run(&opts, &mut progress, &cancel) {
        Ok(r) => {
            if !json {
                match r.stopped_after {
                    Some(s) => eprintln!(
                        "Stopped after {} as asked. Run folder: {}",
                        s.id(),
                        r.out_dir.display()
                    ),
                    None => {
                        eprintln!(
                            "Finished. Run folder: {}\nResults SHA-256: {}\nNotices: {} (see notices.json). Results are {}.",
                            r.out_dir.display(),
                            r.results_hash.unwrap_or_default(),
                            r.notices,
                            r.model_status
                        );
                        // The reality check's digest, as summary.json holds it.
                        if let Some(d) = tm_run::check::read_digest(&r.out_dir) {
                            for line in tm_run::check::digest_text(&d) {
                                eprintln!("{line}");
                            }
                        }
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("travel-model: {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn cmd_verify(mut a: Args) -> ExitCode {
    let dir = match a.value("--run") {
        Ok(Some(dir)) => PathBuf::from(dir),
        Ok(None) => return usage_error("name the finished run folder with --run FOLDER"),
        Err(e) => return usage_error(&e),
    };
    if let Err(e) = a.done() {
        return usage_error(&e);
    }
    match tm_run::outputs::verify_saved_run(&dir) {
        Ok(v) => {
            println!(
                "{} model files match the saved record. The model is uncalibrated.",
                v.files
            );
            println!("Results SHA-256: {}", v.results_sha256);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Could not verify this run. {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_pairs(mut a: Args) -> ExitCode {
    let paths = match a.values("--run") {
        Ok(paths) => paths.into_iter().map(PathBuf::from).collect::<Vec<_>>(),
        Err(e) => return usage_error(&e),
    };
    if let Err(e) = a.done() {
        return usage_error(&e);
    }
    match tm_run::replicates::compare(&paths, None) {
        Ok(report) => {
            let mut out = std::io::stdout().lock();
            if serde_json::to_writer_pretty(&mut out, &report).is_err() || writeln!(out).is_err() {
                eprintln!("Could not write the paired comparison.");
                ExitCode::from(6)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("Could not compare the pairs. {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn cmd_counts(mut a: Args) -> ExitCode {
    use tm_run::counts;
    if a.flag("--template") {
        if let Err(e) = a.done() {
            return usage_error(&e);
        }
        println!("{}", counts::HEADER);
        return ExitCode::SUCCESS;
    }
    let parse = (|| -> Result<_, String> {
        let file = a
            .value("--file")?
            .ok_or("name the count file with --file COUNTS.csv")?;
        let compare = if a.flag("--plan") {
            None
        } else {
            let run = a
                .value("--run")?
                .ok_or("use --plan first or supply --run FOLDER")?;
            let expected = a
                .value("--expect")?
                .ok_or("pass the csv_sha256 from --plan with --expect")?;
            let role = match a.value("--geojson")?.as_deref() {
                None => None,
                Some("calibration") => Some(counts::Role::Calibration),
                Some("holdout") => Some(counts::Role::Holdout),
                _ => return Err("use --geojson calibration or --geojson holdout".into()),
            };
            Some((PathBuf::from(run), expected, role))
        };
        a.done()?;
        Ok((PathBuf::from(file), compare))
    })();
    let (file, compare) = match parse {
        Ok(v) => v,
        Err(e) => return usage_error(&e),
    };
    let result = counts::read_file(&file).and_then(|input| match compare {
        None => counts::prepare(&input).map(|p| serde_json::to_string_pretty(&p)),
        Some((dir, expected, role)) => {
            let report = counts::compare(&dir, &input, &expected, None)?;
            if let Some(role) = role {
                Ok(serde_json::to_string(&counts::geojson(
                    &dir, &report, role,
                )?))
            } else {
                Ok(serde_json::to_string_pretty(&report))
            }
        }
    });
    match result {
        Ok(Ok(text)) => match writeln!(std::io::stdout().lock(), "{text}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("Could not write the count report. {e}");
                ExitCode::from(6)
            }
        },
        Ok(Err(e)) => {
            eprintln!("Could not prepare the count report. {e}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("Could not review these counts. {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn cmd_check(mut a: Args) -> ExitCode {
    let legacy = a.flag("--allow-unverified-work");
    let parsed = (|| -> Result<tm_run::check::CheckOptions, String> {
        let run_dir = a
            .value("--run")?
            .map(PathBuf::from)
            .ok_or("name the finished run folder with --run FOLDER")?;
        let cache_dir = a.value("--cache")?.map(PathBuf::from);
        let pack_dir = match a.value("--pack")? {
            Some(p) => PathBuf::from(p),
            None => default_pack()
                .ok_or("no model pack found beside the program; pass --pack packs/mtc-tm1")?,
        };
        let offline = a.flag("--offline");
        a.done()?;
        Ok(tm_run::check::CheckOptions {
            run_dir,
            cache_dir,
            pack_dir,
            offline,
        })
    })();
    let opts = match parsed {
        Ok(o) => o,
        Err(e) => return usage_error(&e),
    };
    let t0 = std::time::Instant::now();
    let mut progress = |m: &str| {
        let el = t0.elapsed().as_secs();
        eprintln!("[{:02}:{:02}:{:02}] {m}", el / 3600, el / 60 % 60, el % 60);
    };
    let compare = if legacy {
        tm_run::check::recompute_legacy
    } else {
        tm_run::check::recompute
    };
    match compare(&opts, &mut progress) {
        Ok(r) => {
            eprintln!(
                "Reality check written: {}\nData cache: {}",
                r.check_file.display(),
                r.cache_dir.display()
            );
            if !r.working_files_verified {
                eprintln!(
                    "Unverified reconstruction. The earlier study did not checksum its working files."
                );
            }
            eprintln!(
                "Original results SHA-256: {} (study unchanged)",
                r.results_hash
            );
            for line in tm_run::check::digest_text(&r.digest) {
                eprintln!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("travel-model: {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

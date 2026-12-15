//! Compares shadow pricing settings on a finished run's inputs: runs school
//! and workplace location choice alone, as a demand run makes them, and
//! prints the fit after every pass and the time taken.
//!
//! The run uses the settings chosen from this comparison
//! (`tm_run::demand::RUN_SHADOW_PRICING`); the tool stays so the comparison
//! can be repeated on another region.
//!
//! ```text
//! cargo run --release -p tm-run --example location_fit -- \
//!     <run folder> <pack folder> <ctramp|simulation> <passes> \
//!     [--share 0.25] [--threads 4] [--warm <folder with saved prices> <passes>] \
//!     [--save-prices <folder>]
//! ```
//!
//! `<run folder>` is a folder a `travel-model run` reached the skims stage
//! in: its `inputs/` and `work/state/skims.bin` are read, nothing in it is
//! written. `--share` runs a sample of households, drawn as a warm-up
//! iteration draws it. `--warm` starts ctramp from prices an earlier call
//! saved with `--save-prices`.

use std::path::PathBuf;
use std::time::Instant;

use tm_run::demand::{
    Parallel, ShadowMethod, ShadowPricing, run_location_choice_with, write_overrides, write_sample,
};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        eprintln!(
            "usage: location_fit <run folder> <pack folder> <ctramp|simulation> <passes> [--share S] [--threads T] [--warm <prices folder> <passes>] [--save-prices <folder>]"
        );
        std::process::exit(2);
    }
    let run = PathBuf::from(&args[0]);
    let pack = PathBuf::from(&args[1]);
    let method = match args[2].as_str() {
        "ctramp" => ShadowMethod::Ctramp,
        "simulation" => ShadowMethod::Simulation,
        other => panic!("unknown method {other}"),
    };
    let passes: usize = args[3].parse().expect("passes");
    let (mut share, mut threads) = (1.0f64, 0usize);
    let mut warm: Option<(PathBuf, usize)> = None;
    let mut save: Option<PathBuf> = None;
    let mut i = 4;
    while i < args.len() {
        match args[i].as_str() {
            "--share" => {
                share = args[i + 1].parse().expect("share");
                i += 2;
            }
            "--threads" => {
                threads = args[i + 1].parse().expect("threads");
                i += 2;
            }
            "--warm" => {
                warm = Some((
                    PathBuf::from(&args[i + 1]),
                    args[i + 2].parse().expect("warm passes"),
                ));
                i += 3;
            }
            "--save-prices" => {
                save = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            other => panic!("unknown option {other}"),
        }
    }
    let seed = 1;
    let tmp = std::env::temp_dir().join(format!("tm-run-location-fit-{}", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    let overrides = tmp.join("configs_override");
    let shadow = ShadowPricing {
        method,
        passes,
        warm_passes: warm.as_ref().map(|w| w.1),
    };
    write_overrides(&overrides, &pack, seed, &shadow, None, false).expect("overrides");
    let inputs = run.join("inputs");
    let mut data_dirs: Vec<PathBuf> = Vec::new();
    if share < 1.0 {
        let text = std::fs::read_to_string(inputs.join("households.csv")).expect("households");
        let ids: Vec<u64> = text
            .lines()
            .skip(1)
            .map(|l| l.split(',').next().unwrap().parse().unwrap())
            .collect();
        let sample = tmp.join("data");
        let (n, rate) = write_sample(&inputs, &sample, &ids, share, seed).expect("sample");
        eprintln!("{n} households sampled (rate {rate:.4})");
        data_dirs.push(sample);
    }
    if let Some((dir, _)) = &warm {
        data_dirs.push(dir.clone());
    }
    data_dirs.push(inputs);
    let state = run.join("work").join("state");
    let skims = tm_run::skims::read_saved(&state.join("skims.bin"), &state.join("skims_meta.json"))
        .expect("skims");
    let mut times = Vec::new();
    let t0 = Instant::now();
    let summaries = run_location_choice_with(
        &skims,
        &pack,
        std::slice::from_ref(&overrides),
        &data_dirs,
        save.as_deref(),
        Parallel::new(threads),
        &tm_run::CancelFlag::new(),
        &mut |m, _, _| eprintln!("  {m}"),
        &mut times,
    )
    .unwrap_or_else(|e| panic!("location choice failed: {e}"));
    let total = t0.elapsed().as_secs_f64();
    println!(
        "method {} passes {} share {} warm {:?} threads {}",
        method.name(),
        passes,
        share,
        warm.as_ref().map(|w| w.1),
        threads
    );
    for (step, secs) in &times {
        if step.ends_with("_location") {
            println!("  time {step}: {secs:.1} s");
        }
    }
    println!("  time in all: {total:.1} s");
    for s in &summaries {
        println!(
            "  {} ({}, {} of {} passes, method's own test passed: {})",
            s.step, s.method, s.passes, s.max_passes, s.method_test_passed
        );
        for (f, outside) in s.fit.iter().zip(
            s.method_test_share_outside
                .iter()
                .map(Some)
                .chain(std::iter::repeat(None)),
        ) {
            println!(
                "    pass {:>2}: within 2 SE {:>5.1}% of {} pairs; zone RMSE {:>5.1}% (draws alone {:>4.1}%); own test outside {}; drawn again {}",
                f.pass,
                100.0 * f.share_within_two_standard_errors,
                f.pairs,
                f.zone_percent_rmse,
                f.zone_percent_rmse_from_draws,
                outside.map_or("n/a".to_string(), |o| format!("{:.1}%", 100.0 * o)),
                f.choosers_drawn_again
                    .map_or("n/a".to_string(), |n| n.to_string()),
            );
        }
        println!("    {}", s.text);
    }
    std::fs::remove_dir_all(&tmp).ok();
}

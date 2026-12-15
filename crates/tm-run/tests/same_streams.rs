//! Each household keeps the same random streams in every feedback
//! iteration, whatever sample it runs in.
//!
//! The feedback loop runs early iterations on a sample of households and
//! later ones on all of them, with the same base seed and the same household,
//! person, tour, and trip IDs. The engine seeds every stream from the base
//! seed, the channel, the step, and the row's ID, never its position, so a
//! household should make the same choices in a sample as in the full
//! population, as long as nothing else it depends on changes.
//!
//! The check: ActivitySim's example (5,000 households, seed 0, shadow
//! pricing off, so no household's choice depends on another's) runs all 29
//! steps once on every household and once on the run's 30 percent sample.
//! Every table row of every sampled household, tour, and trip must be
//! identical in the two runs. Uses the prototype_mtc fixtures.

use std::path::{Path, PathBuf};

use tm_abm::los::InMemorySkims;
use tm_abm::pack::Pack;
use tm_abm::pipeline::Pipeline;
use tm_core::table::{Column, Table};
use tm_parity::{fixtures, parquet};

fn skims() -> InMemorySkims {
    let frame = parquet::read("prototype_mtc/inputs/skims.parquet");
    let matrices = frame
        .names
        .iter()
        .filter(|n| *n != "origin_index" && *n != "destination_index")
        .map(|n| match frame.column(n) {
            Column::F64(v) => (n.clone(), v.clone()),
            other => panic!("skim {n} is {}", other.dtype()),
        })
        .collect();
    InMemorySkims {
        shape: (25, 25),
        zone_ids: None,
        matrices,
    }
}

fn run(data: &Path) -> Pipeline {
    let pack = Pack::open(fixtures::workspace_root().join("packs").join("mtc-tm1")).unwrap();
    let config = pack
        .config_with_overrides(&[fixtures::path("prototype_mtc/seed0_all/configs_override")])
        .unwrap();
    let models = config.settings().models().unwrap().unwrap();
    let mut p = Pipeline::new(
        config,
        &[data.to_path_buf(), fixtures::path("prototype_mtc/inputs")],
    )
    .unwrap();
    p.load_skims(&skims()).unwrap();
    for m in models.iter().take_while(|m| *m != "write_data_dictionary") {
        p.run_model(m).unwrap_or_else(|e| panic!("{m}: {e}"));
    }
    p
}

/// Rows of `t` keyed by index, every column's text, for the IDs in `keep`.
fn rows(t: &Table, keep: &dyn Fn(usize) -> bool) -> Vec<(i64, Vec<String>)> {
    let mut out: Vec<(i64, Vec<String>)> = (0..t.len())
        .filter(|&r| keep(r))
        .map(|r| {
            let cells = t
                .column_names()
                .iter()
                .filter(|c| *c != "sample_rate")
                .map(|c| {
                    let col = t.column(c).unwrap();
                    match col {
                        // Bits, so NaN equals NaN.
                        Column::F64(v) => format!("{:x}", v[r].to_bits()),
                        Column::F32(v) => format!("{:x}", v[r].to_bits()),
                        _ => tm_run::tables::cell(col, r),
                    }
                })
                .collect();
            (t.index()[r], cells)
        })
        .collect();
    out.sort_by_key(|x| x.0);
    out
}

#[test]
fn a_household_draws_the_same_in_a_sample_as_in_the_full_run() {
    let inputs = fixtures::path("prototype_mtc/inputs");
    let text = std::fs::read_to_string(inputs.join("households.csv")).unwrap();
    let ids: Vec<u64> = text
        .lines()
        .skip(1)
        .map(|l| l.split(',').next().unwrap().parse().unwrap())
        .collect();
    let dir: PathBuf = std::env::temp_dir().join(format!("tm-run-streams-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (n, _) = tm_run::demand::write_sample(&inputs, &dir, &ids, 0.3, 0).unwrap();
    assert_eq!(n, 1500);
    let kept: std::collections::BTreeSet<i64> = tm_run::demand::sample_households(&ids, 0.3, 0)
        .into_iter()
        .map(|x| x as i64)
        .collect();

    let full = run(&inputs);
    let part = run(&dir);
    let mut compared = 0usize;
    for name in [
        "households",
        "persons",
        "tours",
        "trips",
        "joint_tour_participants",
    ] {
        let a = full.table(name).unwrap();
        let b = part.table(name).unwrap();
        let hh_of = |t: &Table| -> Vec<i64> {
            if t.index_name() == "household_id" {
                t.index().to_vec()
            } else {
                t.column("household_id").unwrap().to_i64().unwrap()
            }
        };
        let (ha, hb) = (hh_of(a), hh_of(b));
        let ra = rows(a, &|r| kept.contains(&ha[r]));
        let rb = rows(b, &|r| kept.contains(&hb[r]));
        assert_eq!(
            rb.len(),
            b.len(),
            "{name}: the sample run holds only sampled households"
        );
        assert_eq!(ra.len(), rb.len(), "{name}: row counts differ");
        for (x, y) in ra.iter().zip(&rb) {
            assert_eq!(
                x, y,
                "{name} row {} differs between the full and the sampled run",
                x.0
            );
        }
        compared += ra.len();
        eprintln!("{name}: {} rows of sampled households identical", ra.len());
    }
    assert!(compared > 10_000, "compared only {compared} rows");
    std::fs::remove_dir_all(&dir).ok();
}

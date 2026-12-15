//! A location segment with choosers and no zone to go to: the example with
//! every college's enrollment set to zero, so university students have no
//! school zone.
//!
//! ActivitySim stops with "No destination with available size terms"
//! (`location_choice.py:526-528`), and so does the engine by default. With
//! `Pipeline::set_no_destination_for_empty_segments` on, the students get
//! no school zone (-1), every other chooser's choice is unchanged, and the
//! segment is recorded. This is a constructed exercise of a run option
//! outside ActivitySim, not a parity case.

mod pipeline_support;

use std::path::PathBuf;

use pipeline_support::{case_config, data_dir, skim_source};
use tm_abm::pipeline::Pipeline;

/// The example inputs with COLLFTE and COLLPTE zeroed.
fn inputs_without_colleges() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tm-abm-no-college-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for f in ["households.csv", "persons.csv"] {
        std::fs::copy(data_dir().join(f), dir.join(f)).unwrap();
    }
    let lu = std::fs::read_to_string(data_dir().join("land_use.csv")).unwrap();
    let mut lines = lu.lines();
    let header = lines.next().unwrap();
    let cols: Vec<&str> = header.split(',').collect();
    let ft = cols.iter().position(|c| *c == "COLLFTE").unwrap();
    let pt = cols.iter().position(|c| *c == "COLLPTE").unwrap();
    let mut out = format!("{header}\n");
    for l in lines {
        let mut f: Vec<String> = l.split(',').map(str::to_string).collect();
        f[ft] = "0.0".into();
        f[pt] = "0.0".into();
        out.push_str(&f.join(","));
        out.push('\n');
    }
    std::fs::write(dir.join("land_use.csv"), out).unwrap();
    dir
}

fn run_through_school_location(dir: &PathBuf, option: bool) -> Result<Pipeline, String> {
    let skims = skim_source();
    let mut p = Pipeline::new(case_config("seed0_all"), &[dir]).unwrap();
    p.load_skims(&skims).unwrap();
    p.set_no_destination_for_empty_segments(option);
    for step in [
        "initialize_landuse",
        "initialize_households",
        "compute_accessibility",
        "school_location",
    ] {
        p.run_model(step).map_err(|e| e.to_string())?;
    }
    Ok(p)
}

#[test]
fn students_with_no_college_get_no_school_zone() {
    let dir = inputs_without_colleges();

    // Upstream behavior, kept by default.
    let err = run_through_school_location(&dir, false)
        .err()
        .expect("stops by default");
    assert!(
        err.contains("No destination with available size terms"),
        "{err}"
    );

    let p = run_through_school_location(&dir, true).unwrap();
    let persons = p.table("persons").unwrap();
    let seg = persons.column("school_segment").unwrap().to_i64().unwrap();
    let zone = persons.column("school_zone_id").unwrap().to_i64().unwrap();
    let univ: Vec<usize> = (0..seg.len()).filter(|&i| seg[i] == 3).collect();
    assert!(univ.len() > 100, "the example has university students");
    assert!(univ.iter().all(|&i| zone[i] == -1));
    let others_placed = (0..seg.len())
        .filter(|&i| seg[i] == 1 || seg[i] == 2)
        .all(|i| zone[i] > 0);
    assert!(
        others_placed,
        "grade and high school students still get a school zone"
    );
    let empty = p.empty_segments();
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].segment, "university");
    assert_eq!(empty[0].choosers, univ.len());

    // The grade and high school choices equal those of the unchanged
    // example: the skipped segment draws nothing from anyone's stream.
    let skims = skim_source();
    let mut q = Pipeline::new(case_config("seed0_all"), &[data_dir()]).unwrap();
    q.load_skims(&skims).unwrap();
    for step in [
        "initialize_landuse",
        "initialize_households",
        "compute_accessibility",
        "school_location",
    ] {
        q.run_model(step).unwrap();
    }
    let zq = q
        .table("persons")
        .unwrap()
        .column("school_zone_id")
        .unwrap()
        .to_i64()
        .unwrap();
    let same = (0..seg.len())
        .filter(|&i| seg[i] == 1 || seg[i] == 2)
        .all(|i| zone[i] == zq[i]);
    assert!(same, "other segments choose as in the unchanged example");
    eprintln!(
        "{} university students given no school zone; {} grade and high school choices unchanged",
        univ.len(),
        (0..seg.len())
            .filter(|&i| seg[i] == 1 || seg[i] == 2)
            .count()
    );
    std::fs::remove_dir_all(&dir).ok();
}

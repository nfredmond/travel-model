//! The households, persons, and land use tables as the Rust input reader
//! loads them, against what ActivitySim loaded: same row order, index,
//! column order, dtypes, and values.
//!
//! Recode off (the traced runs): land use against the input of the first
//! annotation in initialize_landuse (the table exactly as read); households
//! and persons against the seed0_all checkpoint after initialize_households
//! (all rows, unsampled), leaving out the columns the initialize steps'
//! annotation specs overwrite, and against the trace's pre-annotation inputs
//! for the 100 sampled households, which keep every column as read.
//!
//! Recode on (the pack's own settings.yaml): against read_input_table's
//! output written by build_config_fixtures.py.

mod common;

use std::path::PathBuf;

use common::{ASIM, compare_lines, pack_configs, step_index};
use tm_abm::config::Config;
use tm_abm::inputs::{InputReader, sort_land_use};
use tm_core::table::{Column, Table};
use tm_parity::{Comparison, fixtures, ledger, parquet};

fn data_dir() -> PathBuf {
    fixtures::path("prototype_mtc/inputs")
}

fn cell(c: &Column, r: usize) -> String {
    match c {
        Column::I64(v) => format!("i {}", v[r]),
        Column::I32(v) => format!("i {}", v[r]),
        Column::I8(v) => format!("i {}", v[r]),
        Column::F64(v) => format!("f {:016x}", v[r].to_bits()),
        Column::F32(v) => format!("f32 {:08x}", v[r].to_bits()),
        Column::Bool(v) => format!("b {}", v[r]),
        Column::Str(v) => format!("s {:?}", v[r]),
        other => format!("{} at {r}", other.dtype()),
    }
}

/// Lines describing `columns` of a table, by row positions `rows`.
fn table_lines(
    index_name: &str,
    index: &[i64],
    names: &[String],
    cols: &[&Column],
    rows: &[usize],
) -> Vec<String> {
    let mut out = vec![format!("index {index_name}"), format!("columns {names:?}")];
    for (n, c) in names.iter().zip(cols) {
        out.push(format!("dtype {n} {}", c.dtype()));
    }
    for &r in rows {
        out.push(format!("row {}", index[r]));
        for (n, c) in names.iter().zip(cols) {
            out.push(format!("{} {n} {}", index[r], cell(c, r)));
        }
    }
    out
}

/// A Parquet frame split into its index column and the rest.
fn frame_parts(f: &parquet::Frame, index_name: &str) -> (Vec<i64>, Vec<String>) {
    let index = f.i64(index_name);
    let names = f
        .names
        .iter()
        .filter(|n| *n != index_name && !n.starts_with("__index_level_"))
        .cloned()
        .collect();
    (index, names)
}

fn rust_lines(t: &Table, names: &[String], rows: &[usize]) -> Vec<String> {
    let cols: Vec<&Column> = names.iter().map(|n| t.column(n).unwrap()).collect();
    table_lines(t.index_name(), t.index(), names, &cols, rows)
}

fn frame_lines(
    f: &parquet::Frame,
    index_name: &str,
    names: &[String],
    rows: &[usize],
) -> Vec<String> {
    let (index, _) = frame_parts(f, index_name);
    let cols: Vec<&Column> = names.iter().map(|n| f.column(n)).collect();
    table_lines(index_name, &index, names, &cols, rows)
}

/// Positions in `t` of the given IDs, in that order.
fn positions(t: &Table, ids: &[i64]) -> Vec<usize> {
    let by_id = t.positions_by_id().unwrap();
    ids.iter()
        .map(|id| {
            *by_id
                .get(id)
                .unwrap_or_else(|| panic!("id {id} not in the Rust table"))
        })
        .collect()
}

fn read_all(config: &Config) -> (Table, Table, Table, bool) {
    let reader = InputReader::new(config, &[data_dir()]).unwrap();
    let (land_use, notes) = reader.read("land_use", &|_| None).unwrap();
    let land_use = sort_land_use(land_use);
    let lu = land_use.clone();
    let lookup = move |name: &str| {
        if name == "land_use" {
            Some(lu.clone())
        } else {
            None
        }
    };
    let (households, _) = reader.read("households", &lookup).unwrap();
    let (persons, _) = reader.read("persons", &lookup).unwrap();
    (land_use, households, persons, notes.offset_preprocessing)
}

/// The input table of the first assign_variables call on `spec_file` in a trace step.
fn trace_input(step: &str, spec_file: &str) -> parquet::Frame {
    let index = step_index(step);
    let call = index["calls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "assign_variables" && c["spec_file"] == spec_file)
        .unwrap_or_else(|| panic!("{step}: no assign_variables call on {spec_file}"));
    parquet::read(&format!(
        "prototype_mtc/trace/{step}/{}",
        call["input"].as_str().unwrap()
    ))
}

/// Targets written by the initialize steps' annotation specs.
fn annotated_columns(config: &Config) -> Vec<String> {
    let mut out = Vec::new();
    for init in [
        config.initialize_landuse().unwrap(),
        config.initialize_households().unwrap(),
    ] {
        for t in init.annotate_tables {
            for row in config.assignment_spec(&t.annotate.spec).unwrap().rows {
                if let Some(target) = row.target
                    && !out.contains(&target)
                {
                    out.push(target);
                }
            }
        }
    }
    out
}

fn check(piece: &str, case: &str, cmp: &Comparison, note: &str) {
    ledger::check(ASIM, piece, case, cmp, note);
}

#[test]
fn input_tables_match_activitysim_with_recode_off() {
    let trace_cfg = Config::open(&[
        fixtures::path("prototype_mtc/trace/_runs/instrumented/configs_override"),
        pack_configs(),
    ])
    .unwrap();
    assert!(!trace_cfg.settings().recode_pipeline_columns().unwrap());
    let (land_use, households, persons, offset) = read_all(&trace_cfg);
    assert!(!offset);

    // Land use: the table as read, before annotate_landuse.
    let lu = trace_input("01_initialize_landuse", "annotate_landuse.csv");
    let (lu_index, lu_names) = frame_parts(&lu, "zone_id");
    let all: Vec<usize> = (0..lu_index.len()).collect();
    let mut got = rust_lines(
        &land_use,
        land_use.column_names(),
        &(0..land_use.len()).collect::<Vec<_>>(),
    );
    got.insert(0, format!("rows {}", land_use.len()));
    let mut want = frame_lines(&lu, "zone_id", &lu_names, &all);
    want.insert(0, format!("rows {}", lu_index.len()));
    check(
        "Input tables, land_use",
        "prototype_mtc land_use.csv, recode off, against the table as read in the traced run",
        &compare_lines(&got, &want),
        "index, row order, column order, dtypes, values (floats by bit pattern)",
    );

    // Households and persons: unsampled checkpoint, columns no annotation overwrites.
    let seed0 = Config::open(&[
        fixtures::path("prototype_mtc/seed0_all/configs_override"),
        pack_configs(),
    ])
    .unwrap();
    let (_, hh_all, pp_all, _) = read_all(&seed0);
    let annotated = annotated_columns(&seed0);
    for (name, table, file, index_name) in [
        (
            "households",
            &hh_all,
            "households/initialize_households.parquet",
            "household_id",
        ),
        (
            "persons",
            &pp_all,
            "persons/initialize_households.parquet",
            "person_id",
        ),
    ] {
        let ck = parquet::read(&format!(
            "prototype_mtc/seed0_all/output/pipeline.parquetpipeline/{file}"
        ));
        let (ck_index, ck_names) = frame_parts(&ck, index_name);
        let input_cols: Vec<String> = table.column_names().to_vec();
        let kept: Vec<String> = input_cols
            .iter()
            .filter(|c| !annotated.contains(c))
            .cloned()
            .collect();
        let skipped: Vec<&String> = input_cols
            .iter()
            .filter(|c| annotated.contains(c))
            .collect();
        let mut got = vec![
            format!("rows {}", table.len()),
            format!("leading columns {input_cols:?}"),
        ];
        got.extend(rust_lines(
            table,
            &kept,
            &(0..table.len()).collect::<Vec<_>>(),
        ));
        let mut want = vec![
            format!("rows {}", ck_index.len()),
            format!(
                "leading columns {:?}",
                &ck_names[..input_cols.len().min(ck_names.len())]
            ),
        ];
        want.extend(frame_lines(
            &ck,
            index_name,
            &kept,
            &(0..ck_index.len()).collect::<Vec<_>>(),
        ));
        check(
            &format!("Input tables, {name}"),
            &format!(
                "prototype_mtc {name}.csv, recode off, all rows, against the seed0_all checkpoint after initialize_households"
            ),
            &compare_lines(&got, &want),
            &format!(
                "index, row order, column order, dtypes, values; columns overwritten by annotation left out: {skipped:?}"
            ),
        );
    }

    // The 100 sampled households and their persons, before annotation: every input column.
    for (name, table, spec, index_name) in [
        (
            "households",
            &households,
            "annotate_households.csv",
            "household_id",
        ),
        ("persons", &persons, "annotate_persons.csv", "person_id"),
    ] {
        let fr = trace_input("02_initialize_households", spec);
        let (ids, names) = frame_parts(&fr, index_name);
        let input_cols: Vec<String> = table.column_names().to_vec();
        let rows = positions(table, &ids);
        let mut got = vec![format!("leading columns {input_cols:?}")];
        got.extend(rust_lines(table, &input_cols, &rows));
        let mut want = vec![format!(
            "leading columns {:?}",
            &names[..input_cols.len().min(names.len())]
        )];
        want.extend(frame_lines(
            &fr,
            index_name,
            &input_cols,
            &(0..ids.len()).collect::<Vec<_>>(),
        ));
        check(
            &format!("Input tables, {name}"),
            &format!(
                "prototype_mtc {name}.csv, recode off, the {} sampled rows before annotation",
                ids.len()
            ),
            &compare_lines(&got, &want),
            "every input column, rows taken by ID in the traced order",
        );
    }
}

#[test]
fn input_tables_match_activitysim_with_recode_on() {
    let config = Config::open(&[pack_configs()]).unwrap();
    assert!(
        config.settings().recode_pipeline_columns().unwrap(),
        "the pack's settings.yaml recodes zone IDs"
    );
    let (land_use, households, persons, offset) = read_all(&config);
    let meta = fixtures::read_json("prototype_mtc/configs/inputs_recode/tables.json");
    assert!(
        meta["land_use_index_monotonic"].as_bool().unwrap(),
        "fixture land use was not sorted; the comparison would need the sort"
    );
    for (name, table, index_name) in [
        ("land_use", &land_use, "zone_id"),
        ("households", &households, "household_id"),
        ("persons", &persons, "person_id"),
    ] {
        let fr = parquet::read(&format!(
            "prototype_mtc/configs/inputs_recode/{name}.parquet"
        ));
        let (ids, names) = frame_parts(&fr, index_name);
        let mut got = vec![format!("rows {}", table.len())];
        got.extend(rust_lines(
            table,
            table.column_names(),
            &(0..table.len()).collect::<Vec<_>>(),
        ));
        let mut want = vec![format!("rows {}", ids.len())];
        want.extend(frame_lines(
            &fr,
            index_name,
            &names,
            &(0..ids.len()).collect::<Vec<_>>(),
        ));
        check(
            &format!("Input tables, {name}"),
            &format!(
                "prototype_mtc {name}.csv, recode on (pack settings.yaml), against read_input_table"
            ),
            &compare_lines(&got, &want),
            "zero-based zone recode and land_use.zone_id remap; index, row order, column order, dtypes, values",
        );
    }
    assert!(
        offset,
        "recoding the land use index must switch skims to offset 0"
    );
}

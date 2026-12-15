//! Every skim lookup the trace recorded, reproduced bit for bit from its
//! origin, destination, period, and key, with skims loaded from the Parquet
//! copy of prototype_mtc's skims.omx.

mod common;

use std::collections::BTreeMap;

use common::{ASIM, pack_configs, step_index, trace_steps};
use tm_abm::config::Config;
use tm_abm::los::{InMemorySkims, SkimKey, SkimStore, truncate_zone_ids};
use tm_core::table::Column;
use tm_parity::{compare_f64_bitwise, fixtures, ledger, parquet};

/// The skims as `skims.omx` holds them, through the fixture's Parquet copy.
pub fn load_skims(labels: &[String]) -> SkimStore {
    let meta = fixtures::read_json("prototype_mtc/inputs/skims.json");
    let shape = (
        meta["shape"][0].as_u64().unwrap() as usize,
        meta["shape"][1].as_u64().unwrap() as usize,
    );
    let mappings = meta["mappings"].as_object().unwrap();
    assert!(
        mappings.is_empty(),
        "skims.omx has zone mappings; the test assumes one-based zones"
    );
    let frame = parquet::read("prototype_mtc/inputs/skims.parquet");
    // Rows are origin-major, as build_fixtures.py writes them.
    let o = frame.i64("origin_index");
    let d = frame.i64("destination_index");
    for (r, (&oi, &di)) in o.iter().zip(&d).enumerate() {
        assert_eq!(
            (oi as usize, di as usize),
            (r / shape.1, r % shape.1),
            "skims.parquet row {r} is out of order"
        );
    }
    let matrices: Vec<(String, Vec<f64>)> = frame
        .names
        .iter()
        .filter(|n| *n != "origin_index" && *n != "destination_index")
        .map(|n| match frame.column(n) {
            Column::F64(v) => (n.clone(), v.clone()),
            other => panic!(
                "skim {n} is {}, expected float64 as in skims.omx",
                other.dtype()
            ),
        })
        .collect();
    assert_eq!(matrices.len() as u64, meta["matrices"].as_u64().unwrap());
    SkimStore::load(
        &InMemorySkims {
            shape,
            zone_ids: None,
            matrices,
        },
        labels,
    )
    .expect("skims load")
}

fn zones(c: &Column) -> Vec<i64> {
    match c {
        Column::I64(v) => v.clone(),
        Column::I32(v) => v.iter().map(|&x| i64::from(x)).collect(),
        Column::F64(v) => truncate_zone_ids(v).expect("zone ids"),
        other => panic!("zone column of type {}", other.dtype()),
    }
}

#[test]
fn every_recorded_skim_lookup_is_reproduced() {
    let config = Config::open(&[pack_configs()]).unwrap();
    let net = config.network_settings().unwrap();
    let skims = load_skims(&net.time_periods.labels);

    let mut actual: Vec<f64> = Vec::new();
    let mut expected: Vec<f64> = Vec::new();
    let mut calls = 0usize;
    let mut steps_with_lookups = 0usize;
    let mut zone_dtypes: BTreeMap<String, usize> = BTreeMap::new();
    for step in trace_steps(true) {
        let index = step_index(&step);
        let lookups: Vec<&serde_json::Value> = index["calls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["kind"] == "skim_lookup")
            .collect();
        if lookups.is_empty() {
            continue;
        }
        steps_with_lookups += 1;
        // Recorded values, grouped by call id in recording order.
        let mut recorded: BTreeMap<i64, Vec<f32>> = BTreeMap::new();
        let parts = index["files"]["skim_values_float32"]
            .as_array()
            .expect("float32 skim value files");
        for part in parts {
            let f = parquet::read(&format!(
                "prototype_mtc/trace/{step}/{}",
                part.as_str().unwrap()
            ));
            let ids = f.i64("call_id");
            let vals = match f.column("value") {
                Column::F32(v) => v.clone(),
                other => panic!("skim values are {}, expected float32", other.dtype()),
            };
            for (id, v) in ids.iter().zip(vals) {
                recorded.entry(*id).or_default().push(v);
            }
        }
        let mut od_cache: BTreeMap<String, parquet::Frame> = BTreeMap::new();
        for call in lookups {
            calls += 1;
            let id = call["id"].as_i64().unwrap();
            let od_rel = call["od"].as_str().unwrap().to_string();
            let od = od_cache
                .entry(od_rel.clone())
                .or_insert_with(|| parquet::read(&format!("prototype_mtc/trace/{step}/{od_rel}")));
            *zone_dtypes
                .entry(format!("{}/{}", call["orig_dtype"], call["dest_dtype"]))
                .or_default() += 1;
            let orig = zones(od.column("orig"));
            let dest = zones(od.column("dest"));
            let got = match call["method"].as_str().unwrap() {
                "lookup" => {
                    let key = match &call["key"] {
                        serde_json::Value::String(k) => SkimKey::plain(k),
                        serde_json::Value::Array(a) => {
                            SkimKey::period(a[0].as_str().unwrap(), a[1].as_str().unwrap())
                        }
                        other => panic!("key {other}"),
                    };
                    skims.lookup(&orig, &dest, &key)
                }
                "lookup_3d" => {
                    let periods: Vec<String> = match od.column("dim3") {
                        Column::Str(v) => {
                            v.iter().map(|s| s.clone().expect("period label")).collect()
                        }
                        other => panic!("dim3 is {}", other.dtype()),
                    };
                    let p: Vec<&str> = periods.iter().map(String::as_str).collect();
                    skims.lookup_3d(&orig, &dest, &p, call["key"].as_str().unwrap())
                }
                m => panic!("unknown lookup method {m}"),
            }
            .unwrap_or_else(|e| panic!("{step} call {id}: {e}"));
            let want = recorded
                .get(&id)
                .unwrap_or_else(|| panic!("{step} call {id}: no recorded values"));
            assert_eq!(got.len(), want.len(), "{step} call {id}: value count");
            actual.extend(got.iter().map(|&x| f64::from(x)));
            expected.extend(want.iter().map(|&x| f64::from(x)));
        }
    }
    let nan = expected.iter().filter(|x| x.is_nan()).count();
    println!(
        "skim lookups: {calls} calls, {} values ({nan} NaN), {steps_with_lookups} step folders; origin/destination dtypes {zone_dtypes:?}",
        actual.len()
    );
    let cmp = compare_f64_bitwise(&actual, &expected);
    ledger::check(
        ASIM,
        "Skim lookups (SkimDict.lookup, lookup_3d)",
        &format!("every recorded lookup: {calls} calls in {steps_with_lookups} step folders"),
        &cmp,
        "float32 bit patterns; skims cast from float64 at load; float zone IDs truncated as astype(int)",
    );
}

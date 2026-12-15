//! Shared helpers for the tm-abm parity tests.

#![allow(dead_code)]

use std::path::PathBuf;

use serde_json::Value as Json;
use tm_abm::yaml::{Mapping, Value};
use tm_parity::Comparison;
use tm_parity::fixtures;

pub const ASIM: &str = "ActivitySim 1.6.0";
pub const PYYAML: &str = "PyYAML via ActivitySim 1.6.0 environment";

/// `<root>/packs/mtc-tm1`.
pub fn pack_root() -> PathBuf {
    fixtures::workspace_root().join("packs").join("mtc-tm1")
}

pub fn pack_configs() -> PathBuf {
    pack_root().join("configs")
}

/// Decode the typed JSON written by `reference/activitysim/build_config_fixtures.py`.
pub fn decode(j: &Json) -> Value {
    let a = j
        .as_array()
        .unwrap_or_else(|| panic!("typed value must be an array: {j}"));
    let tag = a[0].as_str().expect("type tag");
    match tag {
        "null" => Value::Null,
        "bool" => Value::Bool(a[1].as_bool().expect("bool")),
        "int" => Value::Int(a[1].as_str().expect("int text").parse().expect("int")),
        "float" => Value::Float(match a[1].as_str().expect("float text") {
            "nan" => f64::NAN,
            "inf" => f64::INFINITY,
            "-inf" => f64::NEG_INFINITY,
            t => t.parse().expect("float"),
        }),
        "str" | "path" => Value::Str(a[1].as_str().expect("str").to_string()),
        "seq" => Value::Seq(a[1].as_array().expect("seq").iter().map(decode).collect()),
        "map" => {
            let mut m = Mapping::new();
            for kv in a[1].as_array().expect("map") {
                let kv = kv.as_array().expect("pair");
                m.insert(decode(&kv[0]), decode(&kv[1]));
            }
            Value::Map(m)
        }
        other => panic!("unknown type tag {other}"),
    }
}

/// One line per node, "path<TAB>type<TAB>value", with float bits in hex, so
/// two values compare node by node and a mismatch names its path.
pub fn flatten(v: &Value, path: &str, out: &mut Vec<String>) {
    match v {
        Value::Null => out.push(format!("{path}\tnull\t")),
        Value::Bool(b) => out.push(format!("{path}\tbool\t{b}")),
        Value::Int(i) => out.push(format!("{path}\tint\t{i}")),
        Value::Float(f) => {
            let bits = if f.is_nan() {
                "nan".to_string()
            } else {
                format!("{:016x}", f.to_bits())
            };
            out.push(format!("{path}\tfloat\t{bits}"));
        }
        Value::Str(s) => out.push(format!("{path}\tstr\t{s:?}")),
        Value::Seq(items) => {
            out.push(format!("{path}\tseq\tlen {}", items.len()));
            for (i, item) in items.iter().enumerate() {
                flatten(item, &format!("{path}[{i}]"), out);
            }
        }
        Value::Map(m) => {
            out.push(format!("{path}\tmap\tlen {}", m.len()));
            for (k, val) in m.iter() {
                let key = match k {
                    Value::Str(s) => format!("{s:?}"),
                    Value::Int(i) => format!("int {i}"),
                    Value::Float(f) => format!("float {f:?}"),
                    Value::Bool(b) => format!("bool {b}"),
                    Value::Null => "null".to_string(),
                    other => format!("{other:?}"),
                };
                flatten(val, &format!("{path}{{{key}}}"), out);
            }
        }
    }
}

/// Exact comparison of two line lists that may differ in length: missing
/// lines count as failures instead of aborting.
pub fn compare_lines(actual: &[String], expected: &[String]) -> Comparison {
    let n = actual.len().max(expected.len());
    let pad = |v: &[String]| -> Vec<String> {
        let mut v = v.to_vec();
        v.resize(n, "<missing>".to_string());
        v
    };
    tm_parity::compare_exact(&pad(actual), &pad(expected))
}

/// Step folders of the trace, "01_initialize_landuse" through "29_trip_mode_choice",
/// plus "00_outside_steps" when `with_outside` (calls made at startup).
pub fn trace_steps(with_outside: bool) -> Vec<String> {
    let index = fixtures::read_json("prototype_mtc/trace/index.json");
    let mut out: Vec<String> = index["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter(|s| with_outside || s["number"].as_i64().expect("number") > 0)
        .map(|s| s["dir"].as_str().expect("dir").to_string())
        .collect();
    out.sort();
    out
}

/// A step's index.json.
pub fn step_index(step: &str) -> Json {
    fixtures::read_json(&format!("prototype_mtc/trace/{step}/index.json"))
}

//! NumPy 2.2.6 `RandomState` parity: raw MT19937 words, uniforms, normals,
//! lognormals, permutations, and choice without replacement.
//!
//! Fixtures: `reference/activitysim/build_rng_fixtures.py` writes them to
//! `fixtures/rng/`. Floats are compared through their bit patterns.

use std::collections::BTreeMap;

use tm_core::rng::{Mt19937, RandomState};
use tm_parity::fixtures::Table;
use tm_parity::{compare_exact, compare_f64, compare_f64_bitwise, ledger, tolerances};

const SOURCE: &str = "NumPy 2.2.6";

fn parse_seed(text: &str) -> Vec<u32> {
    text.split(';')
        .map(|s| s.parse::<u32>().expect("seed fits u32"))
        .collect()
}

fn state_for(text: &str) -> RandomState {
    if text.contains(';') {
        RandomState::from_array(&parse_seed(text))
    } else {
        RandomState::new(text.parse().unwrap())
    }
}

/// Group consecutive rows by a key column, keeping first-appearance order.
fn groups(keys: &[String]) -> Vec<(String, std::ops::Range<usize>)> {
    let mut out: Vec<(String, std::ops::Range<usize>)> = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        match out.last_mut() {
            Some((last, r)) if last == k => r.end = i + 1,
            _ => out.push((k.clone(), i..i + 1)),
        }
    }
    out
}

#[test]
fn mt19937_raw_words() {
    let t = Table::read("rng/mt19937_raw.csv");
    let kinds = t.text("seed_kind");
    let seeds = t.text("seed");
    let expected = t.u64("u32");
    let keys: Vec<String> = kinds
        .iter()
        .zip(seeds)
        .map(|(k, s)| format!("{k}:{s}"))
        .collect();
    for kind in ["int", "array"] {
        let mut actual = Vec::new();
        let mut exp = Vec::new();
        for (key, range) in groups(&keys) {
            if !key.starts_with(kind) {
                continue;
            }
            let seed = &seeds[range.start];
            let mut mt = if kind == "int" {
                Mt19937::new(seed.parse().unwrap())
            } else {
                Mt19937::from_array(&parse_seed(seed))
            };
            for i in range {
                actual.push(u64::from(mt.next_u32()));
                exp.push(expected[i]);
            }
        }
        let cmp = compare_exact(&actual, &exp);
        let case = if kind == "int" {
            "integer seeds 0, 1, 5489, 2^31-1, 2^31, 2^32-1; 1300 words each"
        } else {
            "array seeds incl. the mt19937ar.c key and a 700-word key; 1300 words each"
        };
        ledger::check(
            SOURCE,
            "MT19937 raw output",
            case,
            &cmp,
            "u32 words after legacy seeding",
        );
    }
}

#[test]
fn uniforms_with_skips() {
    let t = Table::read("rng/uniforms.csv");
    let seeds = t.u64("seed");
    let skips = t.u64("skip");
    let expected = t.f64_bits("bits");
    let mut actual = Vec::with_capacity(expected.len());
    let mut current: Option<(u64, u64)> = None;
    let mut rs = RandomState::new(0);
    for i in 0..expected.len() {
        if current != Some((seeds[i], skips[i])) {
            current = Some((seeds[i], skips[i]));
            rs = RandomState::new(u32::try_from(seeds[i]).unwrap());
            rs.skip_doubles(skips[i]);
        }
        actual.push(rs.random_sample());
    }
    let cmp = compare_f64_bitwise(&actual, &expected);
    ledger::check(
        SOURCE,
        "Uniform draws",
        "integer seeds incl. 0, 1, 2^32-1, with skips 0 to 4999",
        &cmp,
        "rand() after rand(skip)",
    );
}

#[test]
fn uniforms_from_array_seeds() {
    let t = Table::read("rng/array_seed_uniforms.csv");
    let cases = t.text("case");
    let seeds = t.text("seed");
    let skips = t.u64("skip");
    let expected = t.f64_bits("bits");
    let mut actual = Vec::new();
    for (_, range) in groups(cases) {
        let mut rs = RandomState::from_array(&parse_seed(&seeds[range.start]));
        rs.skip_doubles(skips[range.start]);
        for _ in range {
            actual.push(rs.random_sample());
        }
    }
    let cmp = compare_f64_bitwise(&actual, &expected);
    ledger::check(
        SOURCE,
        "Uniform draws",
        "array seeds incl. [base, hash32(step)] for 34 steps at bases 0 and 1",
        &cmp,
        "RandomState([...]).rand()",
    );
}

/// Runs the op script of `build_rng_fixtures.run_script` and returns
/// `(op_index, kind, value)` for every produced value.
fn run_script(rs: &mut RandomState, script: &str) -> Vec<(usize, &'static str, f64, i64)> {
    let mut out = Vec::new();
    for (op_index, op) in script.split('|').enumerate() {
        let parts: Vec<&str> = op.split(':').collect();
        let f = |i: usize| parts[i].parse::<f64>().unwrap();
        let u = |i: usize| parts[i].parse::<usize>().unwrap();
        match parts[0] {
            "rand" => {
                for _ in 0..u(1) {
                    out.push((op_index, "uniform", rs.random_sample(), 0));
                }
            }
            "std" => {
                for _ in 0..u(1) {
                    out.push((op_index, "normal", rs.standard_normal(), 0));
                }
            }
            "normal" | "lognormal" => {
                let n = if parts.len() == 3 { 1 } else { u(3) };
                let mut v = vec![0.0; n];
                if parts[0] == "normal" {
                    rs.normal_fill(f(1), f(2), &mut v).unwrap();
                } else {
                    rs.lognormal_fill(f(1), f(2), &mut v).unwrap();
                }
                let kind = if parts[0] == "normal" {
                    "normal"
                } else {
                    "lognormal"
                };
                out.extend(v.into_iter().map(|x| (op_index, kind, x, 0)));
            }
            "seed" => rs.seed(parts[1].parse().unwrap()),
            "perm" => out.extend(
                rs.permutation(u(1))
                    .into_iter()
                    .map(|x| (op_index, "int", 0.0, x)),
            ),
            "choice" | "choice_arr" => out.extend(
                rs.choice_without_replacement(u(1), u(2))
                    .unwrap()
                    .into_iter()
                    .map(|x| (op_index, "int", 0.0, x)),
            ),
            other => panic!("unknown op {other}"),
        }
    }
    out
}

#[test]
fn random_state_scripts() {
    let scripts = Table::read("rng/numpy_scripts.csv");
    let values = Table::read("rng/numpy_script_values.csv");
    let v_case = values.text("case");
    let v_op = values.i64("op");
    let v_kind = values.text("kind");
    let v_bits = values.f64_bits("bits");
    let v_text = values.text("value");

    let mut by_case: BTreeMap<&str, std::ops::Range<usize>> = BTreeMap::new();
    for (_, range) in groups(v_case) {
        let key: &str = &v_case[range.start];
        assert!(
            by_case.insert(key, range).is_none(),
            "case {key} is not contiguous"
        );
    }

    // Buckets by kind: (actual, expected, where).
    type Bucket = (Vec<f64>, Vec<f64>, Vec<String>);
    let mut floats: BTreeMap<&str, Bucket> = BTreeMap::new();
    let mut ints: (Vec<i64>, Vec<i64>) = (Vec::new(), Vec::new());
    for ((case, seed), script) in scripts
        .text("case")
        .iter()
        .zip(scripts.text("seed"))
        .zip(scripts.text("script"))
    {
        let mut rs = state_for(seed);
        let got = run_script(&mut rs, script);
        let range = by_case.get(case.as_str()).cloned().unwrap_or(0..0);
        assert_eq!(got.len(), range.len(), "value count for case {case}");
        for ((op, kind, x, n), i) in got.into_iter().zip(range) {
            assert_eq!(op as i64, v_op[i], "op index in case {case}");
            assert_eq!(kind, v_kind[i].as_str(), "value kind in case {case}");
            if kind == "int" {
                ints.0.push(n);
                ints.1.push(v_text[i].parse().unwrap());
            } else {
                let b = floats.entry(kind).or_default();
                b.0.push(x);
                b.1.push(v_bits[i]);
                b.2.push(format!("{case}, op {op}"));
            }
        }
    }

    let report = |name: &str, cmp: &tm_parity::Comparison, wheres: &[String]| {
        if let Some((i, _, _)) = &cmp.first_failure {
            eprintln!("{name}: first failure at {}", wheres[*i]);
        }
    };
    let (a, e, w) = &floats["uniform"];
    let cmp = compare_f64_bitwise(a, e);
    report("uniform", &cmp, w);
    ledger::check(
        SOURCE,
        "Uniform draws",
        "RandomState call scripts",
        &cmp,
        "uniforms interleaved with normals, reseeds, shuffles",
    );

    let (a, e, w) = &floats["normal"];
    let cmp = compare_f64(a, e, tolerances::NORMAL_DRAWS);
    report("normal", &cmp, w);
    let bit_equal = a
        .iter()
        .zip(e)
        .filter(|(x, y)| x.to_bits() == y.to_bits())
        .count();
    eprintln!(
        "normal draws: {} compared, {} bit-identical, max rel diff {:e}",
        a.len(),
        bit_equal,
        cmp.max_rel_err
    );
    ledger::check(
        SOURCE,
        "Normal draws",
        "RandomState call scripts (odd and even counts, cached value, reseeds, 50,000 standard normals)",
        &cmp,
        &format!(
            "{bit_equal} of {} bit-identical; ln and sqrt from libm",
            a.len()
        ),
    );

    let (a, e, w) = &floats["lognormal"];
    let cmp = compare_f64(a, e, tolerances::NORMAL_DRAWS);
    report("lognormal", &cmp, w);
    let bit_equal = a
        .iter()
        .zip(e)
        .filter(|(x, y)| x.to_bits() == y.to_bits())
        .count();
    eprintln!(
        "lognormal draws: {} compared, {} bit-identical, max rel diff {:e}",
        a.len(),
        bit_equal,
        cmp.max_rel_err
    );
    ledger::check(
        SOURCE,
        "Lognormal draws",
        "RandomState call scripts",
        &cmp,
        &format!(
            "{bit_equal} of {} bit-identical; exp, ln, and sqrt from libm",
            a.len()
        ),
    );

    let cmp = compare_exact(&ints.0, &ints.1);
    ledger::check(
        SOURCE,
        "Permutations and choice without replacement",
        "RandomState call scripts; populations 0 to 65,537",
        &cmp,
        "permutation(n) and choice(n, size, replace=False)",
    );
}

#[test]
fn household_sample_reproduces_override_ids() {
    let order = Table::read("rng/households_file_order.csv").i64("household_id");
    let override_ids = Table::read("rng/override_hh_ids.csv").i64("household_id");
    let t = Table::read("rng/household_sample.csv");
    let base = t.u64("base_seed");
    let total = t.u64("total");
    let size = t.u64("sample_size");
    let expected_pos = t.i64("position");
    let expected_id = t.i64("household_id");

    let keys: Vec<String> = (0..t.len())
        .map(|i| format!("{}:{}:{}", base[i], total[i], size[i]))
        .collect();
    let mut actual_pos = Vec::new();
    let mut actual_id = Vec::new();
    for (_, range) in groups(&keys) {
        let i = range.start;
        let mut rng = tm_core::rng::Random::new();
        rng.set_base_seed(base[i] as u32).unwrap();
        let positions = rng.sample_households(total[i] as usize, size[i] as usize);
        assert_eq!(positions.len(), range.len());
        for p in positions {
            actual_pos.push(p as i64);
            actual_id.push(order[p]);
        }
    }
    let cmp = compare_exact(&actual_pos, &expected_pos);
    ledger::check(
        "ActivitySim 1.6.0",
        "Household sample",
        "positions, bases 0 and 1, samples of 10 and 100 from 5,000",
        &cmp,
        "external stream sample_households, choice(5000, size, replace=False)",
    );
    let cmp = compare_exact(&actual_id, &expected_id);
    ledger::check(
        "ActivitySim 1.6.0",
        "Household sample",
        "household IDs, bases 0 and 1",
        &cmp,
        "",
    );

    // ActivitySim's regression households (examples/prototype_mtc/data/override_hh_ids.csv).
    let mut rng = tm_core::rng::Random::new();
    rng.set_base_seed(0).unwrap();
    let ids: Vec<i64> = rng
        .sample_households(order.len(), 10)
        .into_iter()
        .map(|p| order[p])
        .collect();
    let cmp = compare_exact(&ids, &override_ids);
    ledger::check(
        "ActivitySim 1.6.0",
        "Household sample",
        "prototype_mtc override_hh_ids.csv (10 of 5,000, base seed 0)",
        &cmp,
        "the households in ActivitySim's regression test",
    );
}

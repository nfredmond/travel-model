//! ActivitySim 1.6.0 random stream parity, and `hash32`.
//!
//! `reference/activitysim/build_rng_fixtures.py` drives the real
//! `activitysim.core.random.Random` class through realistic step sequences on
//! the household, person, tour, participant, and trip IDs of the seed-0
//! `prototype_mtc` run, and records every call and every result. This test
//! replays the same calls on `tm_core::rng::Random` and compares.

use std::collections::BTreeMap;
use std::ops::Range;

use tm_core::hash::{hash32, md5_hex};
use tm_core::rng::Random;
use tm_core::rng::streams::{Param, lognormal_from_standard, lognormal_params_from_moments};
use tm_parity::fixtures::Table;
use tm_parity::{
    Comparison, compare_exact, compare_f64, compare_f64_bitwise, compare_f64_scaled, ledger,
    tolerances,
};

const SOURCE: &str = "ActivitySim 1.6.0";

#[test]
fn hash32_of_channels_and_steps() {
    let t = Table::read("rng/hash32.csv");
    let names: Vec<String> = t
        .text("name_json")
        .iter()
        .map(|s| match serde_json_str(s) {
            Some(v) => v,
            None => panic!("bad name {s}"),
        })
        .collect();
    let expected = t.u64("hash32");
    let actual: Vec<u64> = names.iter().map(|n| u64::from(hash32(n))).collect();
    let cmp = compare_exact(&actual, &expected);
    ledger::check(
        SOURCE,
        "hash32",
        "channel names, all 34 prototype_mtc steps, and padding-boundary strings",
        &cmp,
        "low 32 bits of MD5",
    );
    let md5_expected = t.text("md5").to_vec();
    let md5_actual: Vec<String> = names.iter().map(|n| md5_hex(n.as_bytes())).collect();
    let cmp = compare_exact(&md5_actual, &md5_expected);
    ledger::check(
        "Python 3.10 hashlib",
        "MD5",
        "same strings as hash32",
        &cmp,
        "full 128-bit digest",
    );
}

/// Size of the terms each normal draw adds, `|loc| + |scale * z|`, taken from
/// the reference value. Output is row-major: all draws for row 0, then row 1.
fn normal_term_sizes(mu: &Param, expected: &[f64], rows: usize) -> Vec<f64> {
    let per_row = (expected.len() / rows.max(1)).max(1);
    expected
        .iter()
        .enumerate()
        .map(|(k, &e)| {
            let loc = match mu {
                Param::Scalar(x) => *x,
                Param::PerRow(values) => values[k / per_row],
            };
            loc.abs() + (e - loc).abs()
        })
        .collect()
}

/// Decode the JSON string literals the fixture uses for names (plain ASCII
/// plus `\uXXXX` escapes; no other escapes occur).
fn serde_json_str(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn ranges(case: &[String], call: &[i64]) -> BTreeMap<(String, i64), Range<usize>> {
    let mut out: BTreeMap<(String, i64), Range<usize>> = BTreeMap::new();
    let mut prev: Option<(String, i64)> = None;
    for i in 0..case.len() {
        let key = (case[i].clone(), call[i]);
        if prev.as_ref() == Some(&key) {
            out.get_mut(&key).unwrap().end = i + 1;
        } else {
            assert!(
                out.insert(key.clone(), i..i + 1).is_none(),
                "rows for {key:?} are not contiguous"
            );
            prev = Some(key);
        }
    }
    out
}

fn hex_f64(s: &str) -> f64 {
    f64::from_bits(u64::from_str_radix(s, 16).unwrap_or_else(|_| panic!("bad bits '{s}'")))
}

#[derive(Default)]
struct Bucket {
    actual: Vec<f64>,
    expected: Vec<f64>,
    at: Vec<String>,
}

impl Bucket {
    fn push(&mut self, actual: &[f64], expected: &[f64], at: &str) {
        assert_eq!(actual.len(), expected.len(), "value count at {at}");
        self.actual.extend_from_slice(actual);
        self.expected.extend_from_slice(expected);
        self.at
            .extend((0..actual.len()).map(|i| format!("{at}, value {i}")));
    }
}

#[derive(Default)]
struct IntBucket {
    actual: Vec<i64>,
    expected: Vec<i64>,
    at: Vec<String>,
}

impl IntBucket {
    fn push(&mut self, actual: &[i64], expected: &[i64], at: &str) {
        assert_eq!(actual.len(), expected.len(), "value count at {at}");
        self.actual.extend_from_slice(actual);
        self.expected.extend_from_slice(expected);
        self.at
            .extend((0..actual.len()).map(|i| format!("{at}, value {i}")));
    }
}

fn where_failed(cmp: &Comparison, at: &[String]) -> String {
    cmp.first_failure
        .as_ref()
        .map(|(i, _, _)| at[*i].clone())
        .unwrap_or_default()
}

#[test]
fn activitysim_random_streams() {
    let calls = Table::read("rng/streams_calls.csv");
    let inputs = Table::read("rng/streams_inputs.csv");
    let values = Table::read("rng/streams_values.csv");

    let in_case = inputs.text("case");
    let in_ranges = ranges(in_case, &inputs.i64("call"));
    let in_id = inputs.i64("id");
    let in_line = inputs.i64("line");
    let in_mu = inputs.f64_bits("mu_bits");
    let in_sigma = inputs.f64_bits("sigma_bits");

    let v_case = values.text("case");
    let v_ranges = ranges(v_case, &values.i64("call"));
    let v_kind = values.text("kind");
    let v_bits = values.f64_bits("bits");
    let v_text = values.text("value");

    let c_case = calls.text("case");
    let c_call = calls.i64("call");
    let c_op = calls.text("op");
    let c_channel = calls.text("channel");
    let c_step = calls.text("step");
    let c_n = calls.text("n");
    let c_size = calls.text("size");
    let c_mu = calls.text("mu");
    let c_sigma = calls.text("sigma");
    let c_broadcast = calls.text("broadcast");
    let c_scale = calls.text("scale");
    let c_pop = calls.text("pop");
    let c_lines = calls.text("lines");

    let cases: Vec<String> = {
        let mut seen = Vec::new();
        for c in c_case {
            if !seen.contains(c) {
                seen.push(c.clone());
            }
        }
        seen
    };

    let mut max_rel_normal: f64 = 0.0;
    // Record every stream exactly once, even if an earlier stream fails.
    let mut failures = Vec::new();
    for case in &cases {
        let mut uniforms = Bucket::default();
        let mut normals = Bucket::default();
        // Size of the terms each normal adds, |loc| + |scale * z|.
        let mut normal_terms: Vec<f64> = Vec::new();
        let mut lognormals = Bucket::default();
        let mut rewrite = Bucket::default();
        let mut choices = IntBucket::default();
        let mut snapshots = IntBucket::default();
        let mut rng = Random::new();

        for row in 0..calls.len() {
            if &c_case[row] != case {
                continue;
            }
            let call = c_call[row];
            let key = (case.clone(), call);
            let ir = in_ranges.get(&key).cloned().unwrap_or(0..0);
            let vr = v_ranges.get(&key).cloned().unwrap_or(0..0);
            let ids: Vec<i64> = in_id[ir.clone()].to_vec();
            let channel = c_channel[row].as_str();
            let op = c_op[row].as_str();
            let at = format!("{case} call {call} ({op} {channel}{})", c_step[row]);
            let num = |s: &String| {
                s.parse::<usize>()
                    .unwrap_or_else(|_| panic!("bad number '{s}' at {at}"))
            };
            let size = (!c_size[row].is_empty()).then(|| num(&c_size[row]));
            let expected_f: Vec<f64> = v_bits[vr.clone()].to_vec();
            let expected_i = || -> Vec<i64> {
                v_text[vr.clone()]
                    .iter()
                    .map(|s| s.parse().unwrap())
                    .collect()
            };
            let mu_rows: Vec<f64> = in_mu[ir.clone()].to_vec();
            let sigma_rows: Vec<f64> = in_sigma[ir.clone()].to_vec();
            // A scalar parameter is written as hex bits in the call row;
            // "per_row" means one value per ID in the inputs file.
            let param = |text: &String, rows: &'_ [f64]| -> Option<f64> {
                (text != "per_row" && !text.is_empty())
                    .then(|| hex_f64(text))
                    .or_else(|| {
                        assert!(
                            text.is_empty() || rows.iter().all(|x| !x.is_nan()),
                            "missing per-row values at {at}"
                        );
                        None
                    })
            };
            let mu = match param(&c_mu[row], &mu_rows) {
                Some(x) => Param::Scalar(x),
                None => Param::PerRow(&mu_rows),
            };
            let sigma = match param(&c_sigma[row], &sigma_rows) {
                Some(x) => Param::Scalar(x),
                None => Param::PerRow(&sigma_rows),
            };

            match op {
                "set_base_seed" => rng.set_base_seed(c_n[row].parse().unwrap()).unwrap(),
                "begin_step" => rng.begin_step(&c_step[row]).unwrap(),
                "end_step" => rng.end_step(&c_step[row]).unwrap(),
                "add_channel" => rng.add_channel(channel, &ids).unwrap(),
                "drop_channel" => assert!(rng.drop_channel(channel), "{at}"),
                "reset_offsets" => rng.reset_offsets(channel, &ids).unwrap(),
                "reset_offsets_for_step" => rng.reset_offsets_for_step(&c_step[row]).unwrap(),
                "random" => {
                    let got = rng.random_for_ids(channel, &ids, num(&c_n[row])).unwrap();
                    uniforms.push(&got, &expected_f, &at);
                }
                "random_stable" => {
                    let positions: Vec<usize> = c_lines[row]
                        .split(';')
                        .map(|s| s.parse().unwrap())
                        .collect();
                    let got = rng
                        .random_for_ids_stable_alt_positions(
                            channel,
                            &ids,
                            &positions,
                            num(&c_n[row]),
                        )
                        .unwrap();
                    uniforms.push(&got, &expected_f, &at);
                }
                "global_rand" => {
                    let got = rng.global_rng().unwrap().rand(num(&c_n[row]));
                    uniforms.push(&got, &expected_f, &at);
                }
                "normal" => {
                    let got = rng.normal_for_ids(channel, &ids, mu, sigma, size).unwrap();
                    normal_terms.extend(normal_term_sizes(&mu, &expected_f, ids.len()));
                    normals.push(&got, &expected_f, &at);
                }
                "normal_broadcast" => {
                    let got = rng
                        .normal_broadcast(channel, &ids, mu, sigma, size)
                        .unwrap();
                    normal_terms.extend(normal_term_sizes(&mu, &expected_f, ids.len()));
                    normals.push(&got, &expected_f, &at);
                }
                "lognormal" => {
                    let got = rng
                        .lognormal_for_ids(
                            channel,
                            &ids,
                            mu,
                            sigma,
                            c_broadcast[row] == "1",
                            c_scale[row] == "1",
                        )
                        .unwrap();
                    lognormals.push(&got, &expected_f, &at);
                }
                "assign_lognormal" => {
                    // The expression evaluator's side of the 1.6 rewrite
                    // (core/assign.py:310-341): one block of standard normals,
                    // one column per rewritten expression, then
                    // exp(z * sigma + mu) per line.
                    let scales: Vec<bool> = c_lines[row].split(';').map(|s| s == "1").collect();
                    let n = scales.len();
                    assert_eq!(n, num(&c_n[row]));
                    let mut line_rows: Vec<Vec<usize>> = vec![Vec::new(); n];
                    for i in ir.clone() {
                        line_rows[usize::try_from(in_line[i]).unwrap()].push(i);
                    }
                    let ids: Vec<i64> = line_rows[0].iter().map(|&i| in_id[i]).collect();
                    let block = rng.standard_normal_block(channel, &ids, n).unwrap();
                    let mut got = vec![0.0; ids.len() * n];
                    for (j, rows) in line_rows.iter().enumerate() {
                        for (pos, &i) in rows.iter().enumerate() {
                            let (m, s) = if scales[j] {
                                lognormal_params_from_moments(in_mu[i], in_sigma[i])
                            } else {
                                (in_mu[i], in_sigma[i])
                            };
                            got[pos * n + j] = lognormal_from_standard(block[pos * n + j], m, s);
                        }
                    }
                    rewrite.push(&got, &expected_f, &at);
                }
                "choice" => {
                    let got = rng
                        .choice_for_ids(channel, &ids, num(&c_pop[row]), num(&c_size[row]))
                        .unwrap();
                    choices.push(&got, &expected_i(), &at);
                }
                "global_choice" => {
                    let got = rng
                        .global_rng()
                        .unwrap()
                        .choice_without_replacement(num(&c_pop[row]), num(&c_size[row]))
                        .unwrap();
                    choices.push(&got, &expected_i(), &at);
                }
                "external_choice" => {
                    let got = rng
                        .external_rng(&c_step[row])
                        .choice_without_replacement(num(&c_pop[row]), num(&c_size[row]))
                        .unwrap();
                    choices.push(&got, &expected_i(), &at);
                }
                "snapshot" => {
                    let ch = rng
                        .channel(channel)
                        .unwrap_or_else(|| panic!("no channel at {at}"));
                    let mut got = Vec::new();
                    for &id in ch.ids() {
                        got.push(id);
                        got.push(i64::from(ch.row_seed(id).expect("in a step")));
                        got.push(ch.offset(id).unwrap() as i64);
                    }
                    let exp = expected_i();
                    assert!(
                        v_kind[vr.clone()]
                            .iter()
                            .all(|k| k == "id" || k == "seed" || k == "offset")
                    );
                    snapshots.push(&got, &exp, &at);
                }
                other => panic!("unknown op {other} at {at}"),
            }
        }

        let mut label = |piece: &str, cmp: &Comparison, at: &[String], note: &str| {
            let case = format!("prototype_mtc IDs, {case}");
            if !ledger::record(SOURCE, piece, &case, cmp, note) {
                failures.push(format!("{piece} / {case}"));
                eprintln!(
                    "{piece} / {case}: first failure at {}",
                    where_failed(cmp, at)
                );
            }
        };
        let cmp = compare_exact(&snapshots.actual, &snapshots.expected);
        label(
            "Row seeds and offsets",
            &cmp,
            &snapshots.at,
            "row_states after draws, extensions, drops, and resets",
        );
        let cmp = compare_f64_bitwise(&uniforms.actual, &uniforms.expected);
        label(
            "Stream uniforms",
            &cmp,
            &uniforms.at,
            "random_for_df, stable alternative positions, global stream",
        );
        let cmp = compare_exact(&choices.actual, &choices.expected);
        label(
            "Stream choices without replacement",
            &cmp,
            &choices.at,
            "choice_for_df, global and external streams",
        );
        // A normal is `loc + scale * z`. Where the two terms nearly cancel, the
        // result's own size says nothing about the precision of z, so the
        // criterion is 1e-14 of the terms. With loc == 0 it is 1e-14 relative.
        // See docs/decisions.md, entry 26.
        assert_eq!(normal_terms.len(), normals.actual.len());
        let cmp = compare_f64_scaled(
            &normals.actual,
            &normals.expected,
            &normal_terms,
            tolerances::NORMAL_DRAWS_REL,
            "within 1e-14 x (|loc| + |scale x z|)",
        );
        max_rel_normal = max_rel_normal.max(cmp.max_rel_err);
        let same = normals
            .actual
            .iter()
            .zip(&normals.expected)
            .filter(|(a, b)| a.to_bits() == b.to_bits())
            .count();
        label(
            "Stream normals",
            &cmp,
            &normals.at,
            &format!(
                "normal_for_df incl. broadcast; {same} of {} bit-identical",
                normals.actual.len()
            ),
        );
        let cmp = compare_f64(
            &lognormals.actual,
            &lognormals.expected,
            tolerances::NORMAL_DRAWS,
        );
        max_rel_normal = max_rel_normal.max(cmp.max_rel_err);
        let same = lognormals
            .actual
            .iter()
            .zip(&lognormals.expected)
            .filter(|(a, b)| a.to_bits() == b.to_bits())
            .count();
        label(
            "Stream lognormals",
            &cmp,
            &lognormals.at,
            &format!(
                "lognormal_for_df, broadcast and scale; {same} of {} bit-identical",
                lognormals.actual.len()
            ),
        );
        let cmp = compare_f64(&rewrite.actual, &rewrite.expected, tolerances::NORMAL_DRAWS);
        max_rel_normal = max_rel_normal.max(cmp.max_rel_err);
        let same = rewrite
            .actual
            .iter()
            .zip(&rewrite.expected)
            .filter(|(a, b)| a.to_bits() == b.to_bits())
            .count();
        label(
            "assign.py lognormal rewrite",
            &cmp,
            &rewrite.at,
            &format!(
                "real assign_variables; {same} of {} bit-identical",
                rewrite.actual.len()
            ),
        );
        eprintln!(
            "{case}: {} uniforms, {} normals, {} lognormals, {} rewrite lognormals, {} choices, {} snapshot values",
            uniforms.actual.len(),
            normals.actual.len(),
            lognormals.actual.len(),
            rewrite.actual.len(),
            choices.actual.len(),
            snapshots.actual.len()
        );
    }
    eprintln!("largest relative difference over stream normals and lognormals: {max_rel_normal:e}");
    assert!(failures.is_empty(), "PARITY FAILURE: {failures:?}");
}

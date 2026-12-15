//! Parity of the nested logit kernels against every recorded call in the
//! `prototype_mtc` trace: exponentiated utilities of leaves and nests, nested
//! probabilities, base probabilities, logsums (`eval_nl_logsums` and
//! `eval_nl`), and `eval_nl` choices from raw utilities.

mod common;

use common::{CASE, SOURCE, bit_identical, index_count, steps, steps_with};
use serde_json::Value;
use tm_choice::MatrixRef;
use tm_choice::nested::{self, Coefficient, NestAlternative, NestSpec, NestTree, RawNestSpec};
use tm_parity::{compare_exact, compare_f64, ledger, tolerances};

const SKIP_FAILED_CHOICES: bool = true;

/// The nest tree as the hook recorded it (`LogitNestSpec.model_dump()`).
fn parse_nest(v: &Value) -> RawNestSpec {
    let coefficient = match &v["coefficient"] {
        Value::Number(n) => Coefficient::Value(n.as_f64().unwrap()),
        Value::String(s) => Coefficient::from_text(s),
        other => panic!("nest coefficient {other}"),
    };
    let alternatives = v["alternatives"]
        .as_array()
        .expect("alternatives")
        .iter()
        .map(|a| match a {
            Value::String(s) => NestAlternative::Leaf(s.clone()),
            Value::Object(_) => NestAlternative::Nest(parse_nest(a)),
            other => panic!("nest alternative {other}"),
        })
        .collect();
    NestTree {
        name: v["name"].as_str().unwrap().to_string(),
        coefficient,
        alternatives,
    }
}

fn spec_of(call: &Value) -> NestSpec {
    parse_nest(&call["nest_spec"])
        .resolve(&|_| None)
        .expect("recorded nest specs carry numeric coefficients")
}

#[derive(Default)]
struct Acc {
    got: Vec<f64>,
    want: Vec<f64>,
    calls: usize,
}

impl Acc {
    fn add(&mut self, got: &[f64], want: &[f64]) {
        assert_eq!(got.len(), want.len());
        self.got.extend_from_slice(got);
        self.want.extend_from_slice(want);
    }

    fn check(&self, piece: &str, what: &str) {
        let cmp = compare_f64(&self.got, &self.want, tolerances::ACTIVITYSIM_FLOAT);
        let note = format!(
            "{} calls; {what}; {} of {} values bit-identical",
            self.calls,
            bit_identical(&self.got, &self.want),
            self.got.len()
        );
        println!(
            "{piece}: {note}; max abs {:e}, max rel {:e}",
            cmp.max_abs_err, cmp.max_rel_err
        );
        ledger::check(SOURCE, piece, CASE, &cmp, &note);
    }
}

#[test]
fn nested_logit_every_recorded_call() {
    let mut exp_u = Acc::default();
    let mut nprob = Acc::default();
    let mut base = Acc::default();
    let mut nl_logsums = Acc::default();
    let mut eval_nl_logsums = Acc::default();
    let mut nl_choices_got: Vec<i64> = Vec::new();
    let mut nl_choices_want: Vec<i64> = Vec::new();
    let mut nl_calls = 0;

    for step in steps() {
        // Exponentiated utilities of leaves and nests.
        for call in step.calls_of("nested_exp_utilities") {
            let spec = spec_of(call);
            let raw = step.call_frame(call, "raw_utilities");
            let rec = step.call_frame(call, "nested_exp_utilities");
            let (u, rows, cols) = raw.matrix();
            let out = nested::nested_exp_utilities(
                MatrixRef::new(&u, rows, cols).unwrap(),
                &raw.names,
                &spec,
            )
            .unwrap();
            assert_eq!(out.names, rec.names, "column order of call {}", call["id"]);
            let (want, _, _) = rec.matrix();
            exp_u.add(&out.data, &want);
            exp_u.calls += 1;
        }

        // Nested probabilities: input is the recorded nested_exp_utilities;
        // the nest tree comes from the sibling nested_exp_utilities call.
        for call in step.calls_of("nested_probabilities") {
            let sib = step.siblings(call, "nested_exp_utilities");
            assert_eq!(sib.len(), 1);
            let spec = spec_of(sib[0]);
            let input = step.call_frame(call, "nested_exp_utilities");
            let (d, rows, _) = input.matrix();
            let ne = tm_choice::LabeledMatrix {
                names: input.names.clone(),
                rows,
                data: d,
            };
            let (out, failed) =
                nested::nested_probabilities(&ne, &spec, SKIP_FAILED_CHOICES).unwrap();
            assert!(failed.is_empty(), "call {}: {failed:?}", call["id"]);
            let rec = step.call_frame(call, "nested_probabilities");
            assert_eq!(out.names, rec.names, "column order of call {}", call["id"]);
            let (want, _, _) = rec.matrix();
            nprob.add(&out.data, &want);
            nprob.calls += 1;
        }

        // Base probabilities: input is the recorded nested_probabilities;
        // the spec column order is the raw utilities' column order.
        for call in step.calls_of("base_probabilities") {
            let sib = step.siblings(call, "nested_exp_utilities");
            assert_eq!(sib.len(), 1);
            let spec = spec_of(sib[0]);
            let alt_order = step.call_frame(sib[0], "raw_utilities").names;
            let input = step.call_frame(call, "nested_probabilities");
            let (d, rows, _) = input.matrix();
            let np = tm_choice::LabeledMatrix {
                names: input.names.clone(),
                rows,
                data: d,
            };
            let out = nested::base_probabilities(&np, &spec, &alt_order).unwrap();
            let rec = step.call_frame(call, "base_probabilities");
            assert_eq!(alt_order, rec.names, "column order of call {}", call["id"]);
            let (want, _, _) = rec.matrix();
            base.add(&out, &want);
            base.calls += 1;
        }

        // eval_nl_logsums: logsums from the child's raw utilities.
        for call in step.calls_of("eval_nl_logsums") {
            let id = call["id"].as_i64().unwrap();
            let child = step.children(id, "nested_exp_utilities");
            assert_eq!(child.len(), 1);
            let spec = spec_of(child[0]);
            let raw = step.call_frame(child[0], "raw_utilities");
            let (u, rows, cols) = raw.matrix();
            let got =
                nested::nl_logsums(MatrixRef::new(&u, rows, cols).unwrap(), &raw.names, &spec)
                    .unwrap();
            let want = step.call_frame(call, "logsums").f64("logsum");
            eval_nl_logsums.add(&got, &want);
            eval_nl_logsums.calls += 1;
        }

        // eval_nl: logsums and choices from raw utilities and recorded uniforms.
        for call in step.calls_of("eval_nl") {
            let id = call["id"].as_i64().unwrap();
            let child = step.children(id, "nested_exp_utilities");
            let mc = step.children(id, "make_choices");
            assert_eq!((child.len(), mc.len()), (1, 1));
            let spec = spec_of(child[0]);
            let raw = step.call_frame(child[0], "raw_utilities");
            let (u, rows, cols) = raw.matrix();
            let rands = step.call_frame(mc[0], "choices").f64("rand");
            let want_logsums = call["want_logsums"].as_bool().unwrap();
            let out = nested::eval_nl(
                MatrixRef::new(&u, rows, cols).unwrap(),
                &raw.names,
                &spec,
                &rands,
                want_logsums,
                SKIP_FAILED_CHOICES,
            )
            .unwrap();
            assert!(out.failed.is_empty(), "eval_nl {id}: {:?}", out.failed);
            let rec = step.call_frame(call, "choices");
            nl_choices_got.extend(out.choices.iter().map(|&c| i64::from(c)));
            nl_choices_want.extend(rec.i64("choice"));
            if want_logsums {
                nl_logsums.add(&out.logsums.unwrap(), &rec.f64("logsum"));
            }
            nl_logsums.calls += 1;
            nl_calls += 1;
        }
    }
    assert_eq!(exp_u.calls, index_count("nested_exp_utilities"));
    assert_eq!(nprob.calls, index_count("nested_probabilities"));
    assert_eq!(base.calls, index_count("base_probabilities"));
    assert_eq!(eval_nl_logsums.calls, index_count("eval_nl_logsums"));
    assert_eq!(nl_calls, index_count("eval_nl"));

    exp_u.check(
        "Nested logit: exponentiated utilities",
        &format!(
            "every nested_exp_utilities call in {} steps, recorded raw utilities and nest tree in",
            steps_with("nested_exp_utilities")
        ),
    );
    nprob.check(
        "Nested logit: nested probabilities",
        "recorded exponentiated utilities in, nest tree from the sibling call",
    );
    base.check(
        "Nested logit: base probabilities",
        "recorded nested probabilities in, spec column order from the raw utilities",
    );
    eval_nl_logsums.check(
        "Nested logit: eval_nl_logsums logsums",
        "computed here from the raw utilities of the child call",
    );
    nl_logsums.check(
        "Nested logit: eval_nl logsums",
        "computed here from the raw utilities of the child call",
    );
    let cmp = compare_exact(&nl_choices_got, &nl_choices_want);
    let note = format!(
        "{nl_calls} eval_nl calls; nested exp utilities, nested and base probabilities computed here from raw utilities; recorded uniforms"
    );
    println!("eval_nl choices: {note}");
    ledger::check(
        SOURCE,
        "Nested logit: eval_nl choices from utilities",
        CASE,
        &cmp,
        &note,
    );
}

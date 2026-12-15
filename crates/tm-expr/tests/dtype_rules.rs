//! The numeric rules in `docs/dtype-census.md` sections 2 to 5, one test
//! each, through the public API.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::math;
use tm_core::table::{Column, DType, round_to_f16};
use tm_expr::eval::Interp;
use tm_expr::numexpr::{self, FrameResolver};
use tm_expr::value::{Frame, Index, Value};
use tm_expr::{Host, interaction, simulate};

/// A host with a few named arrays and scalars.
struct Names(HashMap<String, Value>);

impl Host for Names {
    fn resolve(&self, name: &str) -> Option<Value> {
        self.0.get(name).cloned()
    }
}

fn frame() -> Rc<Frame> {
    let mut f = Frame::new(Index::new(Some("person_id"), vec![10, 11, 12]));
    f.set("dist", Column::F32(vec![0.37, 3.3, 13.1]));
    f.set("time", Column::F32(vec![10.5, 20.25, 1.0]));
    f.set("emp", Column::I64(vec![120, 7, 0]));
    f.set("kids", Column::I8(vec![0, 3, 1]));
    f.set("ptype", Column::I8(vec![1, 2, 1]));
    f.set("income", Column::F64(vec![12.5, 75.0, 140.0]));
    f.set("flag", Column::Bool(vec![true, false, true]));
    f.set("pick", Column::U32(vec![1, 3, 2]));
    f.set("prob", Column::F32(vec![0.25, 0.5, 0.125]));
    f.set("half", Column::F16(vec![0.5, 1.0, 1.5]));
    Rc::new(f)
}

/// Evaluate a Python-dialect expression with `df` bound.
fn py(src: &str) -> Value {
    let df = frame();
    let mut host = Names(HashMap::from([(
        "big".to_string(),
        Value::Scalar(Column::F64(vec![2.5])),
    )]));
    let mut interp = simulate::interp_for(&mut host, &df);
    interp
        .eval_str(src)
        .unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn col(v: &Value) -> &Column {
    match v {
        Value::Array(s) => &s.data,
        Value::Scalar(c) => c,
        other => panic!("not an array: {other:?}"),
    }
}

fn dtype(src: &str) -> DType {
    col(&py(src)).dtype()
}

fn f32s(v: &Value) -> Vec<f32> {
    match col(v) {
        Column::F32(x) | Column::F16(x) => x.clone(),
        other => panic!("not float32: {other:?}"),
    }
}

#[test]
fn float32_with_python_float_rounds_the_constant_to_float32() {
    let v = py("df.dist * 0.1");
    assert_eq!(col(&v).dtype(), DType::F32);
    let want: Vec<f32> = [0.37f32, 3.3, 13.1].iter().map(|x| x * 0.1f32).collect();
    assert_eq!(f32s(&v), want);
    // For 3.3 the float64 product rounded to float32 is a different value
    // (NumPy 2.2.6: `np.array([3.3], np.float32) * 0.1` is 0.33, while
    // `np.float32(np.float64(np.float32(3.3)) * 0.1)` is 0.32999998).
    assert_eq!(f32s(&v)[1], 0.33f32);
    assert_ne!(f32s(&v)[1], (f64::from(3.3f32) * 0.1) as f32);
}

#[test]
fn float32_with_python_int_stays_float32() {
    assert_eq!(dtype("(df.dist - 1).clip(0, 1)"), DType::F32);
    assert_eq!(dtype("df.dist * 60"), DType::F32);
}

#[test]
fn float32_with_int64_column_is_float64() {
    assert_eq!(dtype("df.emp * df.dist"), DType::F64);
}

#[test]
fn float32_with_int8_column_stays_float32() {
    assert_eq!(dtype("df.time * df.kids"), DType::F32);
}

#[test]
fn float32_with_float64_column_or_numpy_scalar_is_float64() {
    assert_eq!(dtype("df.time * df.income"), DType::F64);
    let v = py("df.time * big");
    assert_eq!(col(&v).dtype(), DType::F64);
    // The value is float64 math, not float32.
    assert_eq!(col(&v), &Column::F64(vec![10.5 * 2.5, 20.25 * 2.5, 2.5]));
}

#[test]
fn comparison_with_python_float_happens_in_float32() {
    // 0.37 as float32 is 0.3700000047..., above the double 0.37. In float32
    // the constant rounds to the same value, so the two are equal.
    let v = py("df.dist <= 0.37");
    assert_eq!(col(&v), &Column::Bool(vec![true, false, false]));
    let v = py("df.dist > 0.37");
    assert_eq!(col(&v), &Column::Bool(vec![false, true, true]));
}

#[test]
fn np_where_types() {
    assert_eq!(dtype("np.where(df.flag, df.dist, 0)"), DType::F32);
    assert_eq!(dtype("np.where(df.flag, 1, 2)"), DType::I64);
    assert_eq!(dtype("np.where(df.flag, df.dist, np.nan)"), DType::F32);
    // np.where returns an ndarray even for Series inputs.
    assert!(matches!(py("np.where(df.flag, 1, 2)"), Value::Array(ref s) if !s.is_series()));
}

#[test]
fn np_minimum_types() {
    assert_eq!(dtype("np.minimum(df.dist, df.time)"), DType::F32);
    // uint32 / float32 is float64, so the log and the minimum are float64.
    assert_eq!(
        dtype("np.minimum(np.log(df.pick / df.prob), 60)"),
        DType::F64
    );
}

#[test]
fn log1p_of_int8_is_float16() {
    let v = py("np.log1p(df.kids)");
    assert_eq!(col(&v).dtype(), DType::F16);
    let want: Vec<f32> = [0.0f32, 3.0, 1.0]
        .iter()
        .map(|&x| round_to_f16(math::log1p_f32(x)))
        .collect();
    assert_eq!(f32s(&v), want);
    // log1p(3) as float16 is 1.3867188.
    assert_eq!(f32s(&v)[1], 1.386_718_8);
}

#[test]
fn log1p_of_int64_is_float64() {
    assert_eq!(dtype("np.log1p(df.emp)"), DType::F64);
}

#[test]
fn exp_of_float32_times_python_float_is_float32() {
    let v = py("np.exp(df.dist * -0.05)");
    assert_eq!(col(&v).dtype(), DType::F32);
    let want: Vec<f32> = [0.37f32, 3.3, 13.1]
        .iter()
        .map(|x| math::exp_f32(x * -0.05f32))
        .collect();
    assert_eq!(f32s(&v), want);
}

#[test]
fn clip_keeps_dtype() {
    assert_eq!(dtype("df.dist.clip(0, 1)"), DType::F32);
    assert_eq!(dtype("df.income.clip(0, 30)"), DType::F64);
    assert_eq!(dtype("df.emp.clip(upper=3)"), DType::I64);
    assert_eq!(
        col(&py("df.emp.clip(upper=3)")),
        &Column::I64(vec![3, 3, 0])
    );
    // A bound float32 cannot hold exactly widens the result (pandas where).
    assert_eq!(dtype("df.dist.clip(upper=0.1)"), DType::F64);
}

#[test]
fn groupby_sum_of_float32_stays_float32() {
    let v = py("df.dist.groupby(df.ptype).sum()");
    assert_eq!(col(&v).dtype(), DType::F32);
    assert_eq!(f32s(&v), vec![0.37f32 + 13.1f32, 3.3]);
}

/// pandas 2.3: grouping an empty object column gives no groups, so the
/// count reindexed to the persons is all zeros (`annotate_persons_jtp.csv`
/// after a run with no joint tours).
#[test]
fn groupby_of_empty_object_keys_counts_nothing() {
    let df = frame();
    let mut parts = Frame::new(Index::new(Some("participant_id"), vec![]));
    parts.set("person_id", Column::Str(vec![]));
    let mut host = Names(HashMap::from([(
        "parts".to_string(),
        Value::Frame(Rc::new(parts)),
    )]));
    let mut interp = simulate::interp_for(&mut host, &df);
    let src = "parts.groupby('person_id').size().reindex(df.index).fillna(0).astype(np.int8)";
    let v = interp
        .eval_str(src)
        .unwrap_or_else(|e| panic!("{src}: {e}"));
    assert_eq!(col(&v), &Column::I8(vec![0, 0, 0]));
}

#[test]
fn boolean_products() {
    let v = py("df.flag * (df.ptype == 1)");
    assert_eq!(col(&v), &Column::Bool(vec![true, false, true]));
    assert_eq!(dtype("df.flag * df.dist"), DType::F32);
}

#[test]
fn half_precision_arithmetic_stays_half() {
    let v = py("df.half * 3");
    assert_eq!(col(&v).dtype(), DType::F16);
}

fn pandas(src: &str) -> numexpr::Evaluated {
    let df = frame();
    let mut r = FrameResolver {
        frame: &df,
        interp: None,
        locals_first: false,
    };
    numexpr::evaluate(src, &mut r).unwrap_or_else(|e| panic!("{src}: {e}"))
}

#[test]
fn pandas_eval_small_integers_compute_in_int32() {
    // Census section 3: numexpr int32, final int64 (the literal 1 is int64).
    let e = pandas("(ptype == 1) * (kids)");
    assert_eq!(e.numexpr_dtype, DType::I32);
    assert_eq!(e.values.dtype(), DType::I64);
    // A bare int8 column: int32 / int32.
    assert_eq!(pandas("kids").values.dtype(), DType::I32);
}

#[test]
fn pandas_eval_float16_becomes_float32() {
    assert_eq!(pandas("half").values.dtype(), DType::F32);
}

#[test]
fn pandas_eval_bool_times_float32_is_float64() {
    let e = pandas("(ptype == 1) * time");
    assert_eq!(e.numexpr_dtype, DType::F32);
    assert_eq!(e.values.dtype(), DType::F64);
}

#[test]
fn pandas_eval_bool_times_int64_is_int64() {
    let e = pandas("flag * emp");
    assert_eq!(e.values, Column::I64(vec![120, 0, 0]));
}

#[test]
fn pandas_eval_rounds_float_constants_next_to_float32() {
    let e = pandas("dist * 2.5");
    assert_eq!(e.values.dtype(), DType::F32);
}

#[test]
fn pandas_eval_int64_times_float32_is_float32_in_numexpr() {
    // A latent trap the census measured: numexpr gives float32 where NumPy
    // gives float64; pandas then widens to float64.
    let e = pandas("emp * dist");
    assert_eq!(e.numexpr_dtype, DType::F32);
    assert_eq!(
        e.values,
        Column::F64(vec![
            f64::from(120.0f32 * 0.37f32),
            f64::from(7.0f32 * 3.3f32),
            0.0
        ])
    );
}

#[test]
fn interaction_terms_multiply_in_the_term_type() {
    // The coefficient is a Python float holding a float32 value.
    let coef = f64::from(-0.5707f32);
    let df = frame();
    let t = interaction::term(&Value::Array(df.series("dist").unwrap()), coef).unwrap();
    assert_eq!(t.dtype(), DType::F32);
    assert_eq!(
        t,
        Column::F32(vec![
            0.37f32 * coef as f32,
            3.3f32 * coef as f32,
            13.1f32 * coef as f32
        ])
    );
    // int8 and bool terms are float64.
    assert_eq!(
        interaction::term(&Value::Array(df.series("kids").unwrap()), coef)
            .unwrap()
            .dtype(),
        DType::F64
    );
    assert_eq!(
        interaction::term(&Value::Array(df.series("flag").unwrap()), coef)
            .unwrap()
            .dtype(),
        DType::F64
    );
    // The running sum is float64 and adds terms in order.
    let mut u = vec![0.0; 3];
    interaction::accumulate(&mut u, &t).unwrap();
    assert_eq!(u[0], f64::from(0.37f32 * coef as f32));
}

#[test]
fn simulate_widens_into_a_float64_matrix() {
    let row = simulate::expression_values_row(&py("df.dist"), 3).unwrap();
    assert_eq!(
        row,
        vec![f64::from(0.37f32), f64::from(3.3f32), f64::from(13.1f32)]
    );
    let row = simulate::expression_values_row(&py("df.flag"), 3).unwrap();
    assert_eq!(row, vec![1.0, 0.0, 1.0]);
    // Coefficients are float32, widened exactly.
    let u = simulate::utilities(&[vec![1.0, 2.0, 3.0]], &[vec![-0.0152f32]], 3);
    assert_eq!(u[1][0], 2.0 * f64::from(-0.0152f32));
}

#[test]
fn unsupported_constructs_are_named_not_guessed() {
    let df = frame();
    let mut host = Names(HashMap::new());
    let mut interp: Interp = simulate::interp_for(&mut host, &df);
    let e = interp.eval_str("df.dist.rolling(3)").unwrap_err();
    assert_eq!(e.unsupported_construct(), Some("Series.rolling"));
    let e = interp.eval_str("np.cumsum(df.dist)").unwrap_err();
    assert_eq!(e.unsupported_construct(), Some("np.cumsum"));
    let e = interp
        .eval_str("tt.previous_tour_ends(df.person_id)")
        .unwrap_err();
    assert!(matches!(e.kind, tm_expr::ErrorKind::Name(_)));
}

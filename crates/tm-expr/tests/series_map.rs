//! `Series.map(Series)`, as `write_trip_matrices_annotate_trips_preprocessor.csv`
//! uses it (`trips.tour_id.map(tours.number_of_participants)`). Expected
//! values are what pandas 2.3.2 returns in the reference environment.

use std::collections::HashMap;
use std::rc::Rc;

use tm_core::table::Column;
use tm_expr::value::{Frame, Index, Series, Value};
use tm_expr::{Host, simulate};

struct Names(HashMap<String, Value>);

impl Host for Names {
    fn resolve(&self, name: &str) -> Option<Value> {
        self.0.get(name).cloned()
    }
}

fn eval(src: &str, df: Frame) -> Value {
    let mapper = Series::new(
        Column::I64(vec![5, 6, 7]),
        Some(Index::new(Some("tour_id"), vec![1, 2, 3])),
    );
    let mut host = Names(HashMap::from([("m".to_string(), Value::Array(mapper))]));
    let df = Rc::new(df);
    let mut interp = simulate::interp_for(&mut host, &df);
    interp
        .eval_str(src)
        .unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn series(v: Value) -> Series {
    match v {
        Value::Array(s) => s,
        other => panic!("not a Series: {other:?}"),
    }
}

#[test]
fn map_with_a_series_looks_up_its_index() {
    let mut f = Frame::new(Index::new(Some("trip_id"), vec![10, 11, 12, 13]));
    f.set("tour_id", Column::I64(vec![3, 1, 3, 2]));
    let s = series(eval("df.tour_id.map(m)", f));
    // pandas: [7, 5, 7, 6] int64, index [10, 11, 12, 13]
    assert_eq!(s.data, Column::I64(vec![7, 5, 7, 6]));
    assert_eq!(s.index.as_ref().unwrap().values, vec![10, 11, 12, 13]);
}

#[test]
fn map_with_a_series_gives_nan_for_missing_values() {
    let mut f = Frame::new(Index::new(Some("trip_id"), vec![1, 2]));
    f.set("tour_id", Column::I64(vec![3, 9]));
    let s = series(eval("df.tour_id.map(m)", f));
    // pandas: [7.0, nan] float64
    match s.data {
        Column::F64(v) => assert!(v[0] == 7.0 && v[1].is_nan()),
        other => panic!("{other:?}"),
    }
    let mut f = Frame::new(Index::new(Some("trip_id"), vec![1, 2]));
    f.set("tour_id", Column::F64(vec![3.0, 1.0]));
    // pandas: [7, 5] int64
    assert_eq!(
        series(eval("df.tour_id.map(m)", f)).data,
        Column::I64(vec![7, 5])
    );
}

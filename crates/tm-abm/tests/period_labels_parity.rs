//! Skim time period labels for every hour the model can ask about, through
//! both of `Network_LOS.skim_time_period_label`'s paths.

mod common;

use common::{ASIM, compare_lines, pack_configs};
use tm_abm::config::Config;
use tm_parity::{fixtures, ledger};

fn parse_time(s: &str) -> f64 {
    match s {
        "nan" => f64::NAN,
        t => t.parse().expect("time"),
    }
}

#[test]
fn period_labels_match_activitysim() {
    let config = Config::open(&[pack_configs()]).unwrap();
    let tp = config.network_settings().unwrap().time_periods;
    let fx = fixtures::read_json("prototype_mtc/configs/period_labels.json");

    // The settings themselves.
    let net = &fx["network_los"];
    let want_settings = vec![
        format!(
            "periods {:?}",
            net["periods"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect::<Vec<_>>()
        ),
        format!(
            "labels {:?}",
            net["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect::<Vec<_>>()
        ),
        format!(
            "minutes {} window {}",
            net["period_minutes"], net["time_window"]
        ),
    ];
    let got_settings = vec![
        format!("periods {:?}", tp.periods),
        format!("labels {:?}", tp.labels),
        format!("minutes {} window {}", tp.period_minutes, tp.time_window),
    ];

    // Scalar path: integer hours and fractional times.
    let mut got = got_settings.clone();
    let mut want = want_settings.clone();
    for pair in fx["scalar_int"].as_array().unwrap() {
        let h = pair[0].as_i64().unwrap();
        want.push(format!("int {h}\t{}", pair[1].as_str().unwrap()));
        got.push(format!(
            "int {h}\t{}",
            tp.label_scalar(h as f64).unwrap_or("error: IndexError")
        ));
    }
    for pair in fx["scalar_float"].as_array().unwrap() {
        let t = pair[0].as_str().unwrap();
        want.push(format!("float {t}\t{}", pair[1].as_str().unwrap()));
        got.push(format!(
            "float {t}\t{}",
            tp.label_scalar(parse_time(t))
                .unwrap_or("error: IndexError")
        ));
    }
    ledger::check(
        ASIM,
        "Time period labels, scalar path",
        "network_los.yaml periods; hours -3 to 50, halves, edges, NaN",
        &compare_lines(&got, &want),
        "t % 24, np.digitize(right=True) - 1, Python list index (hour 0 is EV)",
    );

    // Series path: pd.cut, as strings and as the ordered categorical.
    let sf = &fx["series_float"];
    let times: Vec<f64> = sf["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| parse_time(v.as_str().unwrap()))
        .collect();
    let mut got = got_settings.clone();
    let mut want = want_settings;
    let labels = tp.label_series(&times);
    for (k, t) in times.iter().enumerate() {
        want.push(format!(
            "float {t:?}\t{}",
            sf["as_str"][k].as_str().unwrap()
        ));
        got.push(format!("float {t:?}\t{}", labels[k].unwrap_or("nan")));
    }
    let si = &fx["series_int"];
    let ints: Vec<f64> = si["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap() as f64)
        .collect();
    let int_labels = tp.label_series(&ints);
    for (k, t) in ints.iter().enumerate() {
        want.push(format!("int {t}\t{}", si["as_str"][k].as_str().unwrap()));
        got.push(format!("int {t}\t{}", int_labels[k].unwrap_or("nan")));
    }
    want.push(format!(
        "categories {:?} ordered {}",
        sf["as_cat_categories"], sf["as_cat_ordered"]
    ));
    got.push(format!(
        "categories {:?} ordered true",
        serde_json::to_value(tp.categories()).unwrap()
    ));
    let codes = tp.label_codes(&times);
    for (k, t) in times.iter().enumerate() {
        want.push(format!("code {t:?}\t{}", sf["as_cat_codes"][k]));
        got.push(format!("code {t:?}\t{}", codes[k]));
    }
    ledger::check(
        ASIM,
        "Time period labels, Series path",
        "network_los.yaml periods; float and int64 Series, as str and as category",
        &compare_lines(&got, &want),
        "pd.cut right-closed bins with no modulo; outside (0, 24] and NaN give no label",
    );
}

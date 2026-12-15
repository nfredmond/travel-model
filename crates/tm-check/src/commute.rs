//! Commute mode and commute travel time: the model's work tours against ACS
//! tables B08301 (Means of Transportation to Work), B08303 (Travel Time to
//! Work), and B08013 (Aggregate Travel Time to Work).
//!
//! Each worker who makes a work tour on the simulated day counts once, with
//! the mode and origin and destination of the first work tour (see
//! [`crate::model::commutes`]).

use tm_data::acs::AcsTable;

use crate::acs::{Est, categorize, describe, proportion, region_sum};
use crate::guidelines;
use crate::model::{ModelRun, Result, ZoneMatrix, commutes};
use crate::report::{Cell, Comparison, Table, Unit, pct, thousands};

/// Commute mode groups the ACS and the model can both fill.
pub const MODE_GROUPS: [(&str, &str); 9] = [
    ("drove_alone", "Drove alone"),
    ("carpool", "Carpooled"),
    ("transit", "Public transportation"),
    ("taxi", "Taxi or ride-hailing"),
    ("walk", "Walked"),
    ("bicycle", "Bicycle"),
    ("motorcycle", "Motorcycle"),
    ("other", "Other means"),
    ("work_from_home", "Worked from home"),
];

/// Stated beside both commute comparisons: the ACS and the model do not
/// cover the same workplaces.
pub const OUTSIDE_WORKERS_NOTE: &str = "The ACS counts every worker who lives in the region, including those who \
     work outside it. The resident model places every worker at a workplace inside the region; commuting across \
     the region boundary is added to road traffic from LODES, not to these tables. Residents' commutes out of the \
     region, which are often the longest, are in the ACS figures and missing from the model's; the home-to-work flow \
     comparison shows how many jobs that is.";

/// The ACS category of a B08301 label. Subtotals ("Car, truck, or van:")
/// and carpool sizes are left out so nothing is counted twice.
fn classify_acs(label: &str) -> Option<String> {
    let l = label.to_ascii_lowercase();
    let k = if l.starts_with("drove alone") {
        "drove_alone"
    } else if l.starts_with("carpooled") {
        "carpool"
    } else if l.starts_with("public transportation") {
        "transit"
    } else if l.starts_with("taxi") {
        "taxi"
    } else if l.starts_with("walked") {
        "walk"
    } else if l.starts_with("bicycle") {
        "bicycle"
    } else if l.starts_with("motorcycle") {
        "motorcycle"
    } else if l.starts_with("other means") {
        "other"
    } else if l.starts_with("worked from home") || l.starts_with("worked at home") {
        "work_from_home"
    } else if l.starts_with("total") {
        "total"
    } else {
        return None;
    };
    Some(k.into())
}

/// The ACS group of an MTC Travel Model One tour or trip mode, or `None`
/// for a mode name this table does not know.
pub fn mode_group(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "DRIVEALONEFREE" | "DRIVEALONEPAY" => "drove_alone",
        "SHARED2FREE" | "SHARED2PAY" | "SHARED3FREE" | "SHARED3PAY" => "carpool",
        "WALK" => "walk",
        "BIKE" => "bicycle",
        "TAXI" | "TNC_SINGLE" | "TNC_SHARED" => "taxi",
        m if is_transit(m) => "transit",
        _ => return None,
    })
}

/// Whether an MTC mode is transit (walk or drive access to any of the five
/// transit classes).
pub fn is_transit(mode: &str) -> bool {
    matches!(
        mode,
        "WALK_LOC"
            | "WALK_LRF"
            | "WALK_EXP"
            | "WALK_HVY"
            | "WALK_COM"
            | "DRIVE_LOC"
            | "DRIVE_LRF"
            | "DRIVE_EXP"
            | "DRIVE_HVY"
            | "DRIVE_COM"
    )
}

/// Commute mode shares.
pub fn commute_mode(run: &ModelRun, b08301: &AcsTable) -> Result<Comparison> {
    let req: Vec<&str> = MODE_GROUPS.iter().map(|g| g.0).chain(["total"]).collect();
    let cats = categorize(b08301, &classify_acs, &req)?;
    let acs: Vec<Est> = MODE_GROUPS
        .iter()
        .map(|(k, _)| region_sum(b08301, &cats[*k]))
        .collect::<Result<_>>()?;
    let wfh = acs[8];
    let total = region_sum(b08301, &cats["total"])?;
    let travelers = total.minus(wfh);

    let cm = commutes(run)?;
    let at_home = run.workers_at_home()?;
    let mut model = [0.0f64; 9];
    let mut unknown: std::collections::BTreeMap<String, f64> = Default::default();
    for x in &cm {
        match mode_group(&x.tour_mode).and_then(|g| MODE_GROUPS.iter().position(|(k, _)| *k == g)) {
            Some(i) => model[i] += x.weight,
            None => *unknown.entry(x.tour_mode.clone()).or_default() += x.weight,
        }
    }
    let model_known: f64 = model.iter().sum();
    let model_total = model_known + unknown.values().sum::<f64>();

    let mut c = Comparison::new("commute_mode", "Commute mode");
    let mut t = Table::new(
        "region",
        "How workers get to work, whole region",
        &[
            (
                "model_workers",
                "Model workers (first work tour of the day)",
                Unit::Count,
            ),
            (
                "model_share",
                "Model share of workers who traveled",
                Unit::Percent,
            ),
            ("acs_workers", "ACS workers", Unit::Count),
            (
                "acs_share",
                "ACS share of workers who traveled",
                Unit::Percent,
            ),
            (
                "acs_share_moe",
                "ACS share, margin of error (90 percent)",
                Unit::PercentPoints,
            ),
            ("difference", "Model minus ACS", Unit::PercentPoints),
            (
                "acs_share_all",
                "ACS share of all workers, including work from home",
                Unit::Percent,
            ),
            (
                "model_share_all",
                "Model share of all workers, including work from home",
                Unit::Percent,
            ),
        ],
    );
    const NO_STEP: &str = "the run's results have no work-from-home column";
    let all = |v: f64| match at_home {
        Some(h) if h.workers > 0.0 => Cell::Number(100.0 * v / h.workers),
        Some(_) => Cell::Missing("the model has no workers".into()),
        None => Cell::Missing(NO_STEP.into()),
    };
    for (i, (k, label)) in MODE_GROUPS.iter().enumerate() {
        let (pa, ma) = proportion(acs[i], total);
        if *k == "work_from_home" {
            let (model_n, diff) = match at_home {
                Some(h) if h.workers > 0.0 => (
                    Cell::Number(h.at_home),
                    Cell::of(
                        100.0 * h.at_home / h.workers - 100.0 * pa,
                        "ACS has no workers",
                    ),
                ),
                Some(_) => (
                    Cell::Number(0.0),
                    Cell::Missing("the model has no workers".into()),
                ),
                None => (Cell::Missing(NO_STEP.into()), Cell::Missing(NO_STEP.into())),
            };
            t.push(
                k,
                label,
                vec![
                    model_n,
                    Cell::Missing("not a way of traveling".into()),
                    Cell::Number(wfh.value),
                    Cell::Missing("not a way of traveling".into()),
                    Cell::of(100.0 * ma, "the margin of error is not published"),
                    diff,
                    Cell::of(100.0 * pa, "ACS has no workers"),
                    all(at_home.map_or(0.0, |h| h.at_home)),
                ],
            );
            continue;
        }
        let (p, m) = proportion(acs[i], travelers);
        let ms = 100.0 * model[i] / model_total;
        t.push(
            k,
            label,
            vec![
                Cell::Number(model[i]),
                Cell::of(ms, "the model has no work tours"),
                Cell::Number(acs[i].value),
                Cell::of(100.0 * p, "ACS has no workers who traveled"),
                Cell::of(100.0 * m, "the margin of error is not published"),
                Cell::of(ms - 100.0 * p, "one side has no workers"),
                Cell::of(100.0 * pa, "ACS has no workers"),
                all(model[i]),
            ],
        );
    }
    // Model workers who neither work from home nor make a work tour (a
    // day off, illness, or a non-mandatory day): the ACS asks how a worker
    // usually gets to work, so it has no such row.
    if let Some(h) = at_home {
        let none = (h.workers - h.at_home - model_total).max(0.0);
        t.push(
            "no_work_tour",
            "No work tour on the model day, not working from home (model only)",
            vec![
                Cell::Number(none),
                Cell::Missing("not a way of traveling".into()),
                Cell::Missing("the ACS asks how a worker usually gets to work".into()),
                Cell::Missing("not a way of traveling".into()),
                Cell::Missing("not published".into()),
                Cell::Missing("no ACS counterpart".into()),
                Cell::Missing("no ACS counterpart".into()),
                all(none),
            ],
        );
    }
    if !unknown.is_empty() {
        let names: Vec<String> = unknown
            .iter()
            .map(|(k, v)| format!("{k} ({})", thousands(*v)))
            .collect();
        c.notes.push(format!(
            "Model work tours with modes this table cannot place are in the model total but no row: {}.",
            names.join(", ")
        ));
    }
    c.tables.push(t);

    let i_da = 0;
    let i_tr = 2;
    let (pda, _) = proportion(acs[i_da], travelers);
    let (ptr, _) = proportion(acs[i_tr], travelers);
    let (pwfh, mwfh) = proportion(wfh, total);
    c.summary.push(format!(
        "Of workers who traveled to work, the model has {} driving alone and {} on transit; the ACS ({}) reports {} and {}.",
        pct(100.0 * model[i_da] / model_total),
        pct(100.0 * model[i_tr] / model_total),
        b08301.vintage.describe(),
        pct(100.0 * pda),
        pct(100.0 * ptr)
    ));
    c.summary.push(match at_home {
        Some(h) if h.workers > 0.0 => format!(
            "Worked from home: the model has {} of its {} workers ({}) at home on the model day; the ACS reports {} \
             ({} plus or minus {:.1} points).",
            thousands(h.at_home),
            thousands(h.workers),
            pct(100.0 * h.at_home / h.workers),
            thousands(wfh.value),
            pct(100.0 * pwfh),
            100.0 * mwfh
        ),
        _ => format!(
            "The ACS reports {} of workers ({} plus or minus {:.1} points) worked from home. This run's results have \
             no work-from-home column, so every model worker with a work tour travels.",
            thousands(wfh.value),
            pct(100.0 * pwfh),
            100.0 * mwfh
        ),
    });
    c.summary.push(format!(
        "Model workers with a work tour on the simulated day: {}; ACS workers who traveled: {}.",
        thousands(model_total),
        thousands(travelers.value)
    ));
    c.notes.extend([
        "Definitions differ. The ACS asks how a person usually got to work last week, by the mode used for most of \
         the distance, and averages five years of interviews. The model reports the main mode of the first work tour \
         on one simulated weekday."
            .to_string(),
        "Shares compare commuters: model workers with a work tour against ACS workers who did not work from home. \
         The work-from-home share is shown separately, model against ACS, as a share of all workers. The model's \
         work-from-home step decides for the whole day; the ACS asks where a worker usually worked last week, so a \
         hybrid worker counts as a commuter or at home by the usual pattern, and the model has no hybrid workers."
            .to_string(),
        "Carpool in the model is a shared-ride tour of two or more people, including household members; the ACS \
         counts each worker who rode in a carpool, van, or truck with others."
            .to_string(),
        "The model's taxi and ride-hailing modes (TAXI, TNC_SINGLE, TNC_SHARED) are compared with the ACS category \
         \"Taxi or ride-hailing services\". The model has no motorcycle or other-means modes."
            .to_string(),
        OUTSIDE_WORKERS_NOTE.to_string(),
    ]);
    c.sources.push(describe(b08301));
    c.guidelines = guidelines::mode_share();
    Ok(c)
}

/// Travel time bands of B08303, as (lower minute, upper minute exclusive).
fn classify_band(label: &str) -> Option<String> {
    let l = label.to_ascii_lowercase();
    if l.starts_with("total") {
        return Some("total".into());
    }
    if l.starts_with("less than 5") {
        return Some("0".into());
    }
    let n: String = l.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !n.is_empty() && l.contains("minutes") {
        return Some(n);
    }
    None
}

/// Commute travel time.
pub fn commute_time(
    run: &ModelRun,
    matrix: &ZoneMatrix,
    b08303: &AcsTable,
    b08013: &AcsTable,
) -> Result<Comparison> {
    let cats = categorize(b08303, &classify_band, &["total", "0"])?;
    let mut bands: Vec<(f64, String)> = cats
        .keys()
        .filter(|k| *k != "total")
        .map(|k| (k.parse::<f64>().expect("digits"), k.clone()))
        .collect();
    bands.sort_by(|a, b| a.0.total_cmp(&b.0));
    let lows: Vec<f64> = bands.iter().map(|b| b.0).collect();
    let acs_total = region_sum(b08303, &cats["total"])?;
    let acs: Vec<Est> = bands
        .iter()
        .map(|(_, k)| region_sum(b08303, &cats[k]))
        .collect::<Result<_>>()?;
    let agg_cols: Vec<usize> = b08013
        .columns
        .iter()
        .position(|c| c.label.to_ascii_lowercase().starts_with("aggregate"))
        .into_iter()
        .collect();
    let acs_mean = if agg_cols.is_empty() {
        f64::NAN
    } else {
        region_sum(b08013, &agg_cols)?.value / acs_total.value
    };

    let cm = commutes(run)?;
    let mut model = vec![0.0f64; bands.len()];
    let (mut wsum, mut tsum, mut no_time) = (0.0, 0.0, 0.0);
    for x in &cm {
        let Some(tm) = matrix.time(x.origin, x.destination) else {
            no_time += x.weight;
            continue;
        };
        let b = lows.iter().rposition(|lo| tm >= *lo).unwrap_or(0);
        model[b] += x.weight;
        wsum += x.weight;
        tsum += x.weight * tm;
    }
    let model_mean = tsum / wsum;

    let mut c = Comparison::new("commute_time", "Commute travel time");
    let mut t = Table::new(
        "bands",
        "Workers by one-way travel time to work",
        &[
            ("model_workers", "Model workers", Unit::Count),
            ("model_share", "Model share", Unit::Percent),
            ("acs_workers", "ACS workers", Unit::Count),
            ("acs_share", "ACS share", Unit::Percent),
            (
                "acs_share_moe",
                "ACS share, margin of error (90 percent)",
                Unit::PercentPoints,
            ),
            ("difference", "Model minus ACS", Unit::PercentPoints),
        ],
    );
    let (mut cr_min, mut cr_max) = (0.0, 0.0);
    for (i, (lo, key)) in bands.iter().enumerate() {
        let label = match lows.get(i + 1) {
            Some(hi) if *lo == 0.0 => format!("Less than {hi} minutes"),
            Some(hi) => format!("{lo} to {} minutes", hi - 1.0),
            None => format!("{lo} or more minutes"),
        };
        let ms = 100.0 * model[i] / wsum;
        let (p, m) = proportion(acs[i], acs_total);
        cr_min += (ms / 100.0).min(p);
        cr_max += (ms / 100.0).max(p);
        t.push(
            key,
            &label,
            vec![
                Cell::Number(model[i]),
                Cell::of(ms, "no model commutes have a time"),
                Cell::Number(acs[i].value),
                Cell::of(100.0 * p, "ACS has no workers"),
                Cell::of(100.0 * m, "the margin of error is not published"),
                Cell::of(ms - 100.0 * p, "one side has no workers"),
            ],
        );
    }
    let cr = cr_min / cr_max;
    t.push(
        "mean",
        "Mean travel time, minutes (model column: share column holds the mean)",
        vec![
            Cell::Number(wsum),
            Cell::of(model_mean, "no model commutes have a time"),
            Cell::Number(acs_total.value),
            Cell::of(acs_mean, "B08013 has no aggregate for the region"),
            Cell::Missing("not published for a derived mean".into()),
            Cell::of(model_mean - acs_mean, "one side has no mean"),
        ],
    );
    c.tables.push(t);
    let mut s = Table::new(
        "measures",
        "Distribution measures",
        &[
            ("value", "Value", Unit::Ratio),
            ("guideline", "Published guideline", Unit::Text),
        ],
    );
    s.push(
        "coincidence_ratio",
        "Coincidence ratio of the two travel time distributions (1 means identical)",
        vec![
            Cell::of(cr, "no data"),
            Cell::Text(guidelines::COINCIDENCE_CELL.into()),
        ],
    );
    s.push(
        "mean_difference_percent",
        "Mean travel time, model minus ACS, percent of ACS",
        vec![
            Cell::of(100.0 * (model_mean - acs_mean) / acs_mean, "no ACS mean"),
            Cell::Text(guidelines::MEAN_LENGTH_CELL.into()),
        ],
    );
    c.tables.push(s);
    c.summary.push(format!(
        "Mean one-way commute: model {model_mean:.1} minutes by the model's own drive time, ACS ({}) {acs_mean:.1} \
         minutes as reported by workers.",
        b08303.vintage.describe()
    ));
    c.summary.push(format!(
        "The two travel time distributions overlap with a coincidence ratio of {cr:.2} (1.00 means identical)."
    ));
    if no_time > 0.0 {
        c.notes.push(format!(
            "{} model commutes have no time in the matrix (no path or a zone outside it) and are left out.",
            thousands(no_time)
        ));
    }
    c.notes.extend([
        format!(
            "The model time is the matrix time from home zone to work zone ({}) for every commuter, whatever the \
             mode. It does not include walking to a car, parking, or waiting, and transit, walk, and bicycle \
             commuters get the drive time.",
            matrix.label
        ),
        "The ACS time is what workers report for a usual trip last week, door to door, by any mode, averaged over \
         five years. People tend to round reported times to 5, 10, 15, 20, and 30 minutes, which shapes the ACS bands."
            .to_string(),
        "The ACS mean is aggregate travel time (B08013) divided by workers who did not work from home (B08303)."
            .to_string(),
        OUTSIDE_WORKERS_NOTE.to_string(),
    ]);
    c.notes.extend(
        guidelines::TRIP_LENGTH_CAUTIONS
            .iter()
            .map(|s| s.to_string()),
    );
    c.sources.push(describe(b08303));
    c.sources.push(describe(b08013));
    c.guidelines = guidelines::trip_length();
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acs::tests::acs;
    use crate::model::tests::{i, s, table};

    fn run(modes: &[&str], orig: &[i64], dest: &[i64]) -> ModelRun {
        let n = modes.len() as i64;
        let tid: Vec<i64> = (1..=n).collect();
        let hh = table("households", "household_id", &tid, vec![]);
        let purposes: Vec<&str> = vec!["work"; modes.len()];
        let cats: Vec<&str> = vec!["mandatory"; modes.len()];
        let tours = table(
            "tours",
            "tour_id",
            &tid,
            vec![
                ("person_id", i(&tid)),
                ("household_id", i(&tid)),
                ("primary_purpose", s(&purposes)),
                ("tour_category", s(&cats)),
                ("tour_mode", s(modes)),
                ("origin", i(orig)),
                ("destination", i(dest)),
            ],
        );
        ModelRun {
            households: hh,
            persons: table("persons", "person_id", &[], vec![]),
            tours,
            trips: table("trips", "trip_id", &[], vec![]),
        }
    }

    fn b08301() -> AcsTable {
        let labels = [
            "Total:",
            "Car, truck, or van:",
            "Drove alone",
            "Carpooled:",
            "In 2-person carpool",
            "Public transportation:",
            "Bus",
            "Taxi or ride-hailing services",
            "Motorcycle",
            "Bicycle",
            "Walked",
            "Other means",
            "Worked from home",
        ];
        let v = vec![
            (120, 6),
            (80, 5),
            (70, 5),
            (10, 2),
            (10, 2),
            (5, 2),
            (5, 2),
            (0, 1),
            (0, 1),
            (2, 1),
            (8, 2),
            (5, 2),
            (20, 3),
        ];
        acs("B08301", &labels, &[("0500000US50007", v)])
    }

    #[test]
    fn mode_groups() {
        assert_eq!(mode_group("WALK_LOC"), Some("transit"));
        assert_eq!(mode_group("DRIVE_COM"), Some("transit"));
        assert_eq!(mode_group("TNC_SHARED"), Some("taxi"));
        assert_eq!(mode_group("SHARED3PAY"), Some("carpool"));
        assert_eq!(mode_group("HOVERCRAFT"), None);
        assert_eq!(classify_acs("Car, truck, or van:"), None);
        assert_eq!(classify_acs("In 2-person carpool"), None);
        assert_eq!(
            classify_acs("Worked from home").as_deref(),
            Some("work_from_home")
        );
    }

    #[test]
    fn shares_exclude_work_from_home() {
        let r = run(
            &[
                "DRIVEALONEFREE",
                "DRIVEALONEFREE",
                "DRIVEALONEPAY",
                "WALK_LOC",
                "SHARED2FREE",
                "HOVERCRAFT",
            ],
            &[1; 6],
            &[2; 6],
        );
        let c = commute_mode(&r, &b08301()).unwrap();
        let t = c.table("region").unwrap();
        // Model: 3 of 6 drove alone (the unknown mode stays in the total).
        assert_eq!(t.value("drove_alone", "model_workers"), Some(3.0));
        assert_eq!(t.value("drove_alone", "model_share"), Some(50.0));
        // ACS: 70 of 100 who traveled (120 - 20 from home).
        assert_eq!(t.value("drove_alone", "acs_share"), Some(70.0));
        assert_eq!(t.value("drove_alone", "difference"), Some(-20.0));
        assert!((t.value("work_from_home", "acs_share_all").unwrap() - 100.0 / 6.0).abs() < 1e-9);
        assert!(t.value("work_from_home", "model_share").is_none());
        assert_eq!(t.value("transit", "acs_share"), Some(5.0));
        assert!(c.notes.iter().any(|n| n.contains("HOVERCRAFT (1)")));
        assert!(c.notes.iter().any(|n| n == OUTSIDE_WORKERS_NOTE));
    }

    /// A run with the work-from-home step: ten workers in households 1 to
    /// 10 (households 1 to 6 hold the six commuters of `run`), two at home
    /// and two with no work tour that day.
    #[test]
    fn commuters_compare_with_acs_commuters_and_work_from_home_sits_beside() {
        let mut r = run(
            &[
                "DRIVEALONEFREE",
                "DRIVEALONEFREE",
                "DRIVEALONEPAY",
                "WALK_LOC",
                "SHARED2FREE",
                "SHARED2FREE",
            ],
            &[1; 6],
            &[2; 6],
        );
        let ids: Vec<i64> = (1..=10).collect();
        r.households = table("households", "household_id", &ids, vec![]);
        r.persons = table(
            "persons",
            "person_id",
            &ids,
            vec![
                ("household_id", i(&ids)),
                ("is_worker", s(&["True"; 10])),
                (
                    "work_from_home",
                    s(&[
                        "False", "False", "False", "False", "False", "False", "True", "True",
                        "False", "False",
                    ]),
                ),
            ],
        );
        let c = commute_mode(&r, &b08301()).unwrap();
        let t = c.table("region").unwrap();
        // Commuters against commuters: 3 of 6 model commuters drove alone,
        // 70 of the 100 ACS workers who did not work from home.
        assert_eq!(t.value("drove_alone", "model_share"), Some(50.0));
        assert_eq!(t.value("drove_alone", "acs_share"), Some(70.0));
        // Work from home beside it, as shares of all workers: model 2 of 10,
        // ACS 20 of 120.
        assert_eq!(t.value("work_from_home", "model_workers"), Some(2.0));
        assert_eq!(t.value("work_from_home", "model_share_all"), Some(20.0));
        let d = t.value("work_from_home", "difference").unwrap();
        assert!((d - (20.0 - 100.0 / 6.0)).abs() < 1e-9, "{d}");
        assert!(t.value("work_from_home", "model_share").is_none());
        // Two workers neither at home nor on a work tour.
        assert_eq!(t.value("no_work_tour", "model_workers"), Some(2.0));
        assert_eq!(t.value("drove_alone", "model_share_all"), Some(30.0));
        assert!(
            c.summary.iter().any(|x| x
                .starts_with("Worked from home: the model has 2 of its 10 workers (20.0 percent)")),
            "{:?}",
            c.summary
        );
        // Without the columns the row says why it has no model value.
        let plain = run(&["DRIVEALONEFREE"], &[1], &[2]);
        let c = commute_mode(&plain, &b08301()).unwrap();
        let t = c.table("region").unwrap();
        assert!(t.value("work_from_home", "model_workers").is_none());
        assert!(t.row("no_work_tour").is_none());
    }

    #[test]
    fn travel_time_bands_and_coincidence() {
        let labels = [
            "Total:",
            "Less than 5 minutes",
            "5 to 9 minutes",
            "10 to 14 minutes",
            "15 to 19 minutes",
            "20 to 24 minutes",
            "25 to 29 minutes",
            "30 to 34 minutes",
            "35 to 39 minutes",
            "40 to 44 minutes",
            "45 to 59 minutes",
            "60 to 89 minutes",
            "90 or more minutes",
        ];
        let v: Vec<(i64, i64)> = [100, 10, 20, 30, 40, 0, 0, 0, 0, 0, 0, 0, 0]
            .iter()
            .map(|x| (*x, 1))
            .collect();
        let b08303 = acs("B08303", &labels, &[("0500000US50007", v)]);
        let b08013 = acs(
            "B08013",
            &["Aggregate travel time to work (in minutes):"],
            &[("0500000US50007", vec![(1200, 50)])],
        );
        // Zones 1, 2, 3 with times 1->2 = 7 min, 1->3 = 12 min, 2->3 = 95 min.
        let m = ZoneMatrix::new(
            vec![1, 2, 3],
            vec![2.0, 7.0, 12.0, 7.0, 2.0, 95.0, 12.0, 95.0, 2.0],
            vec![1.0; 9],
            "test drive time",
        )
        .unwrap();
        let r = run(
            &["WALK", "WALK", "WALK", "WALK", "WALK"],
            &[1, 1, 1, 2, 9],
            &[2, 3, 3, 3, 1],
        );
        let c = commute_time(&r, &m, &b08303, &b08013).unwrap();
        let t = c.table("bands").unwrap();
        assert_eq!(t.value("5", "model_workers"), Some(1.0));
        assert_eq!(t.value("10", "model_workers"), Some(2.0));
        assert_eq!(t.value("90", "model_workers"), Some(1.0));
        assert_eq!(t.value("5", "model_share"), Some(25.0));
        assert_eq!(t.value("5", "acs_share"), Some(20.0));
        // Mean: (7 + 12 + 12 + 95) / 4 = 31.5; ACS 1200 / 100 = 12.
        assert_eq!(t.value("mean", "model_share"), Some(31.5));
        assert_eq!(t.value("mean", "acs_share"), Some(12.0));
        // Coincidence: model shares 0, .25, .5, 0, ..., .25 vs ACS .1, .2, .3, .4.
        // min sum = 0 + .2 + .3 = .5; max sum = .1 + .25 + .5 + .4 + .25 = 1.5.
        let cr = c
            .table("measures")
            .unwrap()
            .value("coincidence_ratio", "value")
            .unwrap();
        assert!((cr - 0.5 / 1.5).abs() < 1e-12, "{cr}");
        assert!(
            c.notes
                .iter()
                .any(|n| n.starts_with("1 model commutes have no time"))
        );
        assert!(t.row("90").unwrap().label.contains("90 or more"));
        assert!(t.row("0").unwrap().label.contains("Less than 5"));
        // Finding 7: the definition difference and the cautions sit beside
        // the guideline values.
        assert!(
            c.notes
                .iter()
                .any(|n| n.contains("including those who work outside it")
                    && n.contains("places every worker at a workplace inside the region"))
        );
        assert!(
            c.notes
                .iter()
                .any(|n| n.contains("not to be interpreted as absolute standards"))
        );
        assert!(c.notes.iter().any(|n| n == guidelines::CALIBRATED_CAUTION));
        let m = c.table("measures").unwrap();
        assert_eq!(
            m.cell("coincidence_ratio", "guideline"),
            Some(&Cell::Text(
                "preferably at least 0.70 (FHWA 2010, Section 6.2.4)".into()
            ))
        );
        assert_eq!(
            m.cell("mean_difference_percent", "guideline"),
            Some(&Cell::Text(
                "generally within 5 percent (FHWA 2010, Section 6.2.4)".into()
            ))
        );
    }
}

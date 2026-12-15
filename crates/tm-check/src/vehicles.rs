//! Vehicles available per household: the model's auto ownership against
//! ACS table B25044 (Tenure by Vehicles Available), for the region and by
//! census tract.
//!
//! Tracts, not block groups, are the small-area level: B25044 is published
//! at both, but a block group's five-year sample is a few dozen households,
//! so its margins of error are often as large as the shares being compared.
//! Tract margins are published, not approximated, and model zones (block
//! groups) nest in tracts, so the model sums exactly.

use std::collections::BTreeMap;

use tm_data::acs::AcsTable;

use crate::acs::{Est, categorize, describe, proportion, region_sum, sum_cols, tract_rows};
use crate::guidelines;
use crate::model::{CheckError, ModelRun, Result, ZoneCrosswalk, ids, ints, opt_ints};
use crate::report::{Cell, Comparison, Table, Unit, pct, thousands};

/// Vehicle categories: 0, 1, 2, 3, 4 or more. The model's top category is
/// 4 or more (`auto_ownership` 4), so ACS "4" and "5 or more" are added.
pub const CATEGORIES: [&str; 5] = ["0", "1", "2", "3", "4+"];

fn classify(label: &str) -> Option<String> {
    let l = label.to_ascii_lowercase();
    if l.starts_with("total") {
        return Some("total".into());
    }
    if l.starts_with("no vehicle") {
        return Some("0".into());
    }
    if l.starts_with("5 or more") {
        return Some("4+".into());
    }
    let n: String = l.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !n.is_empty() && l[n.len()..].trim_start().starts_with("vehicle") {
        return match n.as_str() {
            "1" | "2" | "3" => Some(n),
            "4" => Some("4+".into()),
            _ => None,
        };
    }
    None
}

/// The column that tells group quarters rows from households in the model's
/// households table. The donor model keeps each person in noninstitutional
/// group quarters (a dormitory, barracks, and the like) as a one-person row
/// of that table, with `HHT` 0 and, where the population synthesizer wrote
/// it, `gqtype` 1 to 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GqColumn {
    Gqtype,
    Hht,
    Missing,
}

/// The model's households by vehicle category.
struct ModelHouseholds {
    /// Weighted households by category, keyed by tract (`""` for the region).
    by_area: BTreeMap<String, [f64; 5]>,
    /// Households in zones missing from the crosswalk.
    unmapped: f64,
    /// Weighted group quarters rows left out.
    group_quarters: f64,
    gq_column: GqColumn,
}

/// Model households by category, weighted. Group quarters rows are left out,
/// because ACS table B25044 counts occupied housing units only.
fn model_counts(run: &ModelRun, xwalk: &ZoneCrosswalk) -> Result<ModelHouseholds> {
    let w = run.household_weights()?;
    let hh = ids(&run.households, "household_id")?;
    let zone = ints(&run.households, "home_zone_id")?;
    let autos = ints(&run.households, "auto_ownership")?;
    let (gq_column, is_gq): (GqColumn, Vec<bool>) = if run.households.has("gqtype") {
        let v = opt_ints(&run.households, "gqtype")?;
        (
            GqColumn::Gqtype,
            v.iter().map(|x| x.is_some_and(|g| g != 0)).collect(),
        )
    } else if run.households.has("HHT") {
        let v = opt_ints(&run.households, "HHT")?;
        (GqColumn::Hht, v.iter().map(|x| *x == Some(0)).collect())
    } else {
        (GqColumn::Missing, vec![false; hh.len()])
    };
    let mut out = ModelHouseholds {
        by_area: BTreeMap::new(),
        unmapped: 0.0,
        group_quarters: 0.0,
        gq_column,
    };
    for i in 0..hh.len() {
        let k = autos[i].clamp(0, 4) as usize;
        if autos[i] < 0 {
            return Err(CheckError::Invalid(format!(
                "household {} has auto_ownership {}",
                hh[i], autos[i]
            )));
        }
        let wt = w[&hh[i]];
        if is_gq[i] {
            out.group_quarters += wt;
            continue;
        }
        out.by_area.entry(String::new()).or_insert([0.0; 5])[k] += wt;
        match xwalk.tract(zone[i]) {
            Some(t) => out.by_area.entry(t.to_string()).or_insert([0.0; 5])[k] += wt,
            None => out.unmapped += wt,
        }
    }
    Ok(out)
}

fn mean_capped(counts: &[f64; 5]) -> f64 {
    let n: f64 = counts.iter().sum();
    let v: f64 = counts.iter().enumerate().map(|(k, c)| k as f64 * c).sum();
    if n > 0.0 { v / n } else { f64::NAN }
}

/// Compares vehicles available per household.
pub fn vehicles_available(
    run: &ModelRun,
    xwalk: &ZoneCrosswalk,
    b25044: &AcsTable,
) -> Result<Comparison> {
    let required: Vec<&str> = CATEGORIES.iter().copied().chain(["total"]).collect();
    let cats = categorize(b25044, &classify, &required)?;
    let mh = model_counts(run, xwalk)?;
    let (model, unmapped) = (&mh.by_area, mh.unmapped);
    let region_model = model.get("").copied().unwrap_or([0.0; 5]);
    let model_total: f64 = region_model.iter().sum();
    let mut acs_region = [Est::ZERO; 5];
    for (k, c) in CATEGORIES.iter().enumerate() {
        acs_region[k] = region_sum(b25044, &cats[*c])?;
    }
    // The denominator is the published total (B25044_001) with its published
    // margin. Rebuilding it from the twelve cells with formula (1) overstates
    // its margin about fourfold and so understates the margin of each share.
    let acs_total = region_sum(b25044, &cats["total"])?;

    let mut c = Comparison::new("vehicles_available", "Vehicles available per household");
    let mut t = Table::new(
        "region",
        "Households by vehicles available, whole region",
        &[
            ("model_households", "Model households", Unit::Count),
            ("model_share", "Model share", Unit::Percent),
            ("acs_households", "ACS households", Unit::Count),
            ("acs_share", "ACS share", Unit::Percent),
            (
                "acs_share_moe",
                "ACS share, margin of error (90 percent)",
                Unit::PercentPoints,
            ),
            ("difference", "Model minus ACS", Unit::PercentPoints),
        ],
    );
    for (k, cat) in CATEGORIES.iter().enumerate() {
        let ms = 100.0 * region_model[k] / model_total;
        let (p, m) = proportion(acs_region[k], acs_total);
        t.push(
            cat,
            &format!(
                "{} vehicle{}",
                if *cat == "4+" { "4 or more" } else { cat },
                if *cat == "1" { "" } else { "s" }
            ),
            vec![
                Cell::Number(region_model[k]),
                Cell::of(ms, "the model has no households"),
                Cell::Number(acs_region[k].value),
                Cell::of(100.0 * p, "ACS has no households"),
                Cell::of(100.0 * m, "the margin of error is not published"),
                Cell::of(ms - 100.0 * p, "one side has no households"),
            ],
        );
    }
    let acs_counts: [f64; 5] = std::array::from_fn(|k| acs_region[k].value);
    let (mm, am) = (mean_capped(&region_model), mean_capped(&acs_counts));
    t.push(
        "mean",
        "Mean vehicles per household (4 or more counted as 4)",
        vec![
            Cell::Number(model_total),
            Cell::of(mm, "the model has no households"),
            Cell::Number(acs_total.value),
            Cell::of(am, "ACS has no households"),
            Cell::Missing("not computed for a mean".into()),
            Cell::of(mm - am, "one side has no households"),
        ],
    );
    // The mean row's share columns hold means, not percentages; say so.
    c.notes.push(
        "In the last row of the region table, the share columns hold the mean number of vehicles per household \
         and the difference is in vehicles, not percentage points."
            .into(),
    );
    c.tables.push(t);

    // By tract.
    let tracts = tract_rows(b25044);
    let mut keys: Vec<String> = tracts.keys().cloned().collect();
    for k in model.keys().filter(|k| !k.is_empty()) {
        if !tracts.contains_key(k) {
            keys.push(k.clone());
        }
    }
    keys.sort();
    let mut tt = Table::new(
        "tracts",
        "Households by vehicles available, by census tract",
        &[
            ("model_households", "Model households", Unit::Count),
            ("acs_households", "ACS households", Unit::Count),
            ("model_zero", "Model share with no vehicle", Unit::Percent),
            ("acs_zero", "ACS share with no vehicle", Unit::Percent),
            (
                "acs_zero_moe",
                "ACS no-vehicle share, margin of error",
                Unit::PercentPoints,
            ),
            (
                "zero_difference",
                "No-vehicle share, model minus ACS",
                Unit::PercentPoints,
            ),
            (
                "model_mean",
                "Model mean vehicles (4 or more as 4)",
                Unit::Ratio,
            ),
            (
                "acs_mean",
                "ACS mean vehicles (4 or more as 4)",
                Unit::Ratio,
            ),
            (
                "mean_difference",
                "Mean vehicles, model minus ACS",
                Unit::Ratio,
            ),
        ],
    );
    let mut outside_moe = 0usize;
    let mut compared = 0usize;
    for k in &keys {
        let m = model.get(k).copied().unwrap_or([0.0; 5]);
        let mt: f64 = m.iter().sum();
        let acs = tracts.get(k).and_then(|r| {
            let v: Option<Vec<Est>> = CATEGORIES
                .iter()
                .map(|cat| sum_cols(r, &cats[*cat]))
                .collect();
            Some((v?, sum_cols(r, &cats["total"])?))
        });
        let (acs_n, acs_zero, acs_zero_moe, acs_mean) = match &acs {
            Some((v, tot)) => {
                let (p, mo) = proportion(v[0], *tot);
                let counts: [f64; 5] = std::array::from_fn(|i| v[i].value);
                (
                    Cell::Number(tot.value),
                    p * 100.0,
                    mo * 100.0,
                    mean_capped(&counts),
                )
            }
            None => (
                Cell::Missing("no ACS row for this tract".into()),
                f64::NAN,
                f64::NAN,
                f64::NAN,
            ),
        };
        let mz = 100.0 * m[0] / mt;
        let d = mz - acs_zero;
        if d.is_finite() && acs_zero_moe.is_finite() {
            compared += 1;
            if d.abs() > acs_zero_moe {
                outside_moe += 1;
            }
        }
        tt.push(
            k,
            &format!("Tract {k}"),
            vec![
                Cell::Number(mt),
                acs_n,
                Cell::of(mz, "no model households"),
                Cell::of(acs_zero, "no ACS households"),
                Cell::of(acs_zero_moe, "no ACS margin of error"),
                Cell::of(d, "one side has no households"),
                Cell::of(mean_capped(&m), "no model households"),
                Cell::of(acs_mean, "no ACS households"),
                Cell::of(mean_capped(&m) - acs_mean, "one side has no households"),
            ],
        );
    }
    c.tables.push(tt);

    let zero_m = 100.0 * region_model[0] / model_total;
    let (zero_a, zero_moe) = proportion(acs_region[0], acs_total);
    c.summary.push(format!(
        "The model gives {} of its {} households no vehicle; the ACS ({}) reports {} plus or minus {:.1} points of {} households.",
        pct(zero_m),
        thousands(model_total),
        b25044.vintage.describe(),
        pct(100.0 * zero_a),
        100.0 * zero_moe,
        thousands(acs_total.value)
    ));
    c.summary.push(format!(
        "Mean vehicles per household, counting 4 or more as 4: model {mm:.2}, ACS {am:.2}."
    ));
    c.summary.push(format!(
        "In {outside_moe} of {compared} tracts, the model's no-vehicle share differs from the ACS share by more than \
         the ACS margin of error."
    ));
    match mh.gq_column {
        GqColumn::Missing => c.notes.push(
            "The model's households table has no HHT or gqtype column, so this comparison cannot tell people in group \
             quarters (dormitories, barracks, and the like) from households. If the run has any, they are counted as \
             one-person households here, and the model's no-vehicle share reads high against the ACS, which counts \
             occupied housing units only."
                .into(),
        ),
        col => {
            let how = if col == GqColumn::Gqtype {
                "gqtype above 0"
            } else {
                "HHT 0, the donor model's code for group quarters"
            };
            if mh.group_quarters > 0.0 {
                c.summary.push(format!(
                    "Left out of this comparison: {} one-person rows of the model's households table that stand for \
                     people in group quarters (dormitories, barracks, and the like). The ACS table counts occupied \
                     housing units only.",
                    thousands(mh.group_quarters)
                ));
            }
            c.notes.push(format!(
                "Group quarters rows are the rows with {how}; {} were left out. The model still gives those people \
                 vehicles and travel; no public table reports vehicles for people in group quarters.",
                thousands(mh.group_quarters)
            ));
        }
    }
    if unmapped > 0.0 {
        c.notes.push(format!(
            "{} model households live in zones missing from the zone crosswalk; they count in the region table but \
             in no tract.",
            thousands(unmapped)
        ));
    }
    c.notes.push(
        "The ACS counts vehicles kept at home for use by household members, averaged over five years of interviews. \
         The model's auto ownership step chooses 0, 1, 2, 3, or 4 or more vehicles for each synthetic household in \
         one base year."
            .into(),
    );
    c.notes.push(
        "The synthetic population is fitted to ACS household counts, so the household totals in the last row should \
         agree closely once group quarters rows are left out; differences in the shares then come from the borrowed \
         auto ownership model."
            .into(),
    );
    c.notes.push(
        "Margins of error are the Census Bureau's 90 percent margins. Each share divides by the published total of \
         occupied housing units and its published margin. Category sums (owner plus renter) and shares use the \
         Census Bureau's approximation formulas (ACS General Handbook, 2020, chapter 8, formulas 1 and 6)."
            .into(),
    );
    c.sources.push(describe(b25044));
    c.guidelines = guidelines::vehicle_availability();
    Ok(c)
}

/// The fleet categories of B25044: 1, 2, 3, 4, and 5 or more vehicles,
/// with 4 kept apart from 5 or more.
fn classify_fleet(label: &str) -> Option<String> {
    let l = label.to_ascii_lowercase();
    if l.starts_with("5 or more") {
        return Some("5+".into());
    }
    let n: String = l.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !n.is_empty() && l[n.len()..].trim_start().starts_with("vehicle") {
        return matches!(n.as_str(), "1" | "2" | "3" | "4").then_some(n);
    }
    None
}

/// An estimate times a whole number of vehicles: the margin scales with it.
fn times(e: Est, k: f64) -> Est {
    Est {
        value: e.value * k,
        moe: e.moe * k,
    }
}

/// The model's household fleet beside the vehicles that ACS table B25044
/// implies, for a run that models household vehicles.
pub struct FleetCheck {
    pub table: Table,
    pub summary: Vec<String>,
    pub notes: Vec<String>,
}

/// Compares the model's fleet with B25044. `fleet_rows` is the number of
/// vehicles in the run's vehicles table, group quarters rows included.
///
/// B25044 counts households by vehicles available, so the ACS fleet is
/// built from it: each category times its number of vehicles, with "4 or
/// more" counted as 4 (the model's own top category) and, as a floor on the
/// ACS total, "5 or more" counted as 5. Margins scale with the multiplier
/// and add by formula (1) of the ACS General Handbook (2020, chapter 8).
pub fn fleet_check(
    run: &ModelRun,
    xwalk: &ZoneCrosswalk,
    b25044: &AcsTable,
    fleet_rows: f64,
) -> Result<FleetCheck> {
    let cats = categorize(b25044, &classify_fleet, &["1", "2", "3", "4", "5+"])?;
    let mh = model_counts(run, xwalk)?;
    let region_model = mh.by_area.get("").copied().unwrap_or([0.0; 5]);
    let model_households: f64 = region_model
        .iter()
        .enumerate()
        .map(|(k, c)| k as f64 * c)
        .sum();
    let mut as4 = Est::ZERO;
    let mut as5 = Est::ZERO;
    for (cat, k4, k5) in [
        ("1", 1.0, 1.0),
        ("2", 2.0, 2.0),
        ("3", 3.0, 3.0),
        ("4", 4.0, 4.0),
        ("5+", 4.0, 5.0),
    ] {
        let e = region_sum(b25044, &cats[cat])?;
        as4 = as4.plus(times(e, k4));
        as5 = as5.plus(times(e, k5));
    }
    let diff = |acs: f64| 100.0 * (model_households - acs) / acs;
    let mut t = Table::new(
        "fleet",
        "Household vehicles, whole region",
        &[
            ("vehicles", "Vehicles", Unit::Count),
            ("moe", "Margin of error (90 percent)", Unit::Count),
            (
                "model_difference",
                "Model vehicles in households, percent above or below",
                Unit::PercentDifference,
            ),
        ],
    );
    t.push(
        "model_all",
        "Model: every vehicle in results/vehicles.csv, group quarters rows included",
        vec![
            Cell::Number(fleet_rows),
            Cell::Missing("a model count has no margin".into()),
            Cell::Missing("not compared".into()),
        ],
    );
    t.push(
        "model_households",
        "Model: vehicles of households, group quarters rows left out",
        vec![
            Cell::Number(model_households),
            Cell::Missing("a model count has no margin".into()),
            Cell::Missing("not compared".into()),
        ],
    );
    t.push(
        "acs_4_as_4",
        "ACS: households times vehicles, 4 or more counted as 4 (as the model counts)",
        vec![
            Cell::Number(as4.value),
            Cell::of(as4.moe, "the margin of error is not published"),
            Cell::of(diff(as4.value), "ACS has no vehicles"),
        ],
    );
    t.push(
        "acs_5_as_5",
        "ACS: households times vehicles, 5 or more counted as 5 (a floor on the ACS total)",
        vec![
            Cell::Number(as5.value),
            Cell::of(as5.moe, "the margin of error is not published"),
            Cell::of(diff(as5.value), "ACS has no vehicles"),
        ],
    );
    let summary = vec![format!(
        "Household fleet: the model has {} vehicles in households ({} in all, group quarters rows included); B25044 ({}) implies {} plus or minus {} counting 4 or more as 4, and at least {} counting 5 or more as 5.",
        thousands(model_households),
        thousands(fleet_rows),
        b25044.vintage.describe(),
        thousands(as4.value),
        thousands(as4.moe),
        thousands(as5.value)
    )];
    let notes = vec![
        "B25044 counts households by vehicles available, not vehicles, so the ACS fleet here is each category times its number of vehicles. Households with 5 or more vehicles hold at least 5, so the second ACS figure is a floor. ACS table B25046 (aggregate number of vehicles available) gives the total directly; this run does not download it.".to_string(),
        "Fleet by body type, fuel type, and age cannot be checked against data the run downloads. Public sources that could check it: FHWA Highway Statistics table MV-1 (state motor-vehicle registrations by vehicle type, by state, yearly) and the California DMV's counts of light-duty vehicles by fuel type and ZIP code (California only). Neither is fetched, and their classes differ from the model's body and fuel types. [VERIFY: the current editions and their categories before comparing.]".to_string(),
    ];
    Ok(FleetCheck {
        table: t,
        summary,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acs::tests::acs;
    use crate::model::tests::{i, table};

    const LABELS: [&str; 15] = [
        "Total:",
        "Owner occupied:",
        "No vehicle available",
        "1 vehicle available",
        "2 vehicles available",
        "3 vehicles available",
        "4 vehicles available",
        "5 or more vehicles available",
        "Renter occupied:",
        "No vehicle available",
        "1 vehicle available",
        "2 vehicles available",
        "3 vehicles available",
        "4 vehicles available",
        "5 or more vehicles available",
    ];

    fn b25044() -> AcsTable {
        let county = vec![
            (100, 5),
            (60, 4),
            (5, 2),
            (20, 3),
            (25, 3),
            (6, 2),
            (3, 1),
            (1, 1),
            (40, 4),
            (15, 3),
            (15, 3),
            (8, 2),
            (1, 1),
            (1, 1),
            (0, 1),
        ];
        let tract_a = vec![
            (60, 4),
            (40, 3),
            (5, 2),
            (10, 2),
            (20, 2),
            (3, 1),
            (1, 1),
            (1, 1),
            (20, 2),
            (10, 2),
            (5, 2),
            (3, 1),
            (1, 1),
            (1, 1),
            (0, 1),
        ];
        let tract_b = vec![
            (40, 4),
            (20, 3),
            (0, 1),
            (10, 2),
            (5, 2),
            (3, 1),
            (2, 1),
            (0, 1),
            (20, 2),
            (5, 2),
            (10, 2),
            (5, 1),
            (0, 1),
            (0, 1),
            (0, 1),
        ];
        acs(
            "B25044",
            &LABELS,
            &[
                ("0500000US50007", county),
                ("1400000US50007000100", tract_a),
                ("1400000US50007000200", tract_b),
            ],
        )
    }

    fn run() -> ModelRun {
        // Ten households: zone 1 (tract ...0100) has 0,0,1,2,2; zone 2
        // (tract ...0200) has 1,1,2,3,5.
        let hh = table(
            "households",
            "household_id",
            &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            vec![
                ("home_zone_id", i(&[1, 1, 1, 1, 1, 2, 2, 2, 2, 2])),
                ("auto_ownership", i(&[0, 0, 1, 2, 2, 1, 1, 2, 3, 5])),
            ],
        );
        ModelRun {
            households: hh,
            persons: table("persons", "person_id", &[], vec![]),
            tours: table("tours", "tour_id", &[], vec![]),
            trips: table("trips", "trip_id", &[], vec![]),
        }
    }

    fn xwalk() -> ZoneCrosswalk {
        ZoneCrosswalk::new([
            (1, "500070001001".to_string()),
            (2, "500070002001".to_string()),
        ])
        .unwrap()
    }

    #[test]
    fn labels_map_to_categories() {
        assert_eq!(classify("No vehicle available").as_deref(), Some("0"));
        assert_eq!(classify("1 vehicle available").as_deref(), Some("1"));
        assert_eq!(classify("4 vehicles available").as_deref(), Some("4+"));
        assert_eq!(
            classify("5 or more vehicles available").as_deref(),
            Some("4+")
        );
        assert_eq!(classify("Owner occupied:"), None);
        assert_eq!(classify("Total:").as_deref(), Some("total"));
    }

    #[test]
    fn region_and_tract_values() {
        let c = vehicles_available(&run(), &xwalk(), &b25044()).unwrap();
        let r = c.table("region").unwrap();
        // Model: 2 of 10 with no vehicle.
        assert_eq!(r.value("0", "model_households"), Some(2.0));
        assert_eq!(r.value("0", "model_share"), Some(20.0));
        // ACS: 5 + 15 = 20 of 100 with none; 4+ is 3 + 1 + 1 + 0 = 5.
        assert_eq!(r.value("0", "acs_households"), Some(20.0));
        assert_eq!(r.value("0", "acs_share"), Some(20.0));
        assert_eq!(r.value("4+", "acs_households"), Some(5.0));
        assert_eq!(r.value("4+", "model_households"), Some(1.0));
        assert_eq!(r.value("0", "difference"), Some(0.0));
        // Model mean with 5 capped at 4: (0+0+1+2+2+1+1+2+3+4)/10 = 1.6.
        assert!((r.value("mean", "model_share").unwrap() - 1.6).abs() < 1e-12);
        // ACS mean: (0*20 + 1*35 + 2*33 + 3*7 + 4*5)/100 = 1.42.
        assert!((r.value("mean", "acs_share").unwrap() - 1.42).abs() < 1e-12);
        // MOE of the ACS zero share, formula (6) with the published total:
        // X = 20 +/- sqrt(2^2 + 3^2), Y = 100 +/- 5 (B25044_001), P = 0.2,
        // so sqrt(13 - 0.04 x 25) / 100 = sqrt(12) / 100. Summing the twelve
        // cells for Y would give sqrt(13 - 0.04 x 53) / 100 instead.
        let moe = r.value("0", "acs_share_moe").unwrap();
        assert!((moe - 12.0f64.sqrt()).abs() < 1e-12, "{moe}");
        // Tract A: X = 15 +/- sqrt(2^2 + 2^2), Y = 60 +/- 4, P = 0.25.
        let tm = c
            .table("tracts")
            .unwrap()
            .value("50007000100", "acs_zero_moe")
            .unwrap();
        assert!(
            (tm - 100.0 * (8.0f64 - 0.0625 * 16.0).sqrt() / 60.0).abs() < 1e-12,
            "{tm}"
        );
        let t = c.table("tracts").unwrap();
        assert_eq!(t.value("50007000100", "model_zero"), Some(40.0));
        // Tract A ACS zero: 5 + 10 = 15 of 60 = 25 percent.
        assert_eq!(t.value("50007000100", "acs_zero"), Some(25.0));
        assert_eq!(t.value("50007000100", "zero_difference"), Some(15.0));
        assert_eq!(t.value("50007000200", "model_zero"), Some(0.0));
        assert!(c.summary.iter().any(|s| s.contains("20.0 percent")));
        assert_eq!(c.model_label, crate::report::UNCALIBRATED_LABEL);
    }

    #[test]
    fn group_quarters_rows_are_left_out() {
        // Household 1 (zone 1, no vehicle) and household 10 (zone 2, 5
        // vehicles) are people in group quarters: HHT 0.
        let mut r = run();
        r.households
            .set("HHT", i(&[0, 1, 1, 4, 1, 6, 1, 1, 1, 0]))
            .unwrap();
        let c = vehicles_available(&r, &xwalk(), &b25044()).unwrap();
        let t = c.table("region").unwrap();
        // Eight households remain: 0, 1, 2, 2 in zone 1 and 1, 1, 2, 3 in zone 2.
        assert_eq!(t.value("0", "model_households"), Some(1.0));
        assert_eq!(t.value("0", "model_share"), Some(12.5));
        assert_eq!(t.value("4+", "model_households"), Some(0.0));
        assert_eq!(t.value("mean", "model_households"), Some(8.0));
        assert_eq!(
            c.table("tracts")
                .unwrap()
                .value("50007000100", "model_zero"),
            Some(25.0)
        );
        assert!(
            c.summary
                .iter()
                .any(|s| s.starts_with("Left out of this comparison: 2 one-person rows")),
            "{:?}",
            c.summary
        );
        assert!(
            c.notes
                .iter()
                .any(|n| n.contains("HHT 0") && n.contains("2 were left out"))
        );
        // gqtype, where the table has it, is used instead of HHT.
        r.households
            .set("gqtype", i(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0]))
            .unwrap();
        let c = vehicles_available(&r, &xwalk(), &b25044()).unwrap();
        assert_eq!(
            c.table("region").unwrap().value("mean", "model_households"),
            Some(9.0)
        );
        assert!(c.notes.iter().any(|n| n.contains("gqtype above 0")));
        // With neither column the comparison says it cannot tell.
        let c = vehicles_available(&run(), &xwalk(), &b25044()).unwrap();
        assert_eq!(
            c.table("region").unwrap().value("mean", "model_households"),
            Some(10.0)
        );
        assert!(
            c.notes
                .iter()
                .any(|n| n.contains("no HHT or gqtype column"))
        );
        assert!(!c.summary.iter().any(|s| s.contains("Left out")));
    }

    #[test]
    fn sample_weights_expand_households() {
        let mut r = run();
        r.households
            .set("sample_rate", tm_core::table::Column::F64(vec![0.5; 10]))
            .unwrap();
        let c = vehicles_available(&r, &xwalk(), &b25044()).unwrap();
        assert_eq!(
            c.table("region").unwrap().value("0", "model_households"),
            Some(4.0)
        );
        assert_eq!(
            c.table("region").unwrap().value("0", "model_share"),
            Some(20.0)
        );
    }

    #[test]
    fn the_fleet_is_built_from_households_by_vehicles() {
        // County: 1 vehicle 20 + 15, 2: 25 + 8, 3: 6 + 1, 4: 3 + 1, 5 or
        // more: 1 + 0.
        let f = fleet_check(&run(), &xwalk(), &b25044(), 17.0).unwrap();
        let t = &f.table;
        assert_eq!(
            t.value("acs_4_as_4", "vehicles"),
            Some(35.0 + 66.0 + 21.0 + 16.0 + 4.0)
        );
        assert_eq!(
            t.value("acs_5_as_5", "vehicles"),
            Some(35.0 + 66.0 + 21.0 + 16.0 + 5.0)
        );
        // Margins: each cell's margin times its vehicles, by formula (1):
        // 1 x (3, 3), 2 x (3, 2), 3 x (2, 1), 4 x (1, 1), 4 x (1, 1), so
        // 18 + 52 + 45 + 32 + 32 = 179.
        let moe = t.value("acs_4_as_4", "moe").unwrap();
        assert!((moe - 179.0f64.sqrt()).abs() < 1e-12, "{moe}");
        // The model's households hold 0+0+1+2+2+1+1+2+3+4 = 16 (its top
        // category is 4 or more); the vehicles file is given as 17.
        assert_eq!(t.value("model_households", "vehicles"), Some(16.0));
        assert_eq!(t.value("model_all", "vehicles"), Some(17.0));
        let d = t.value("acs_4_as_4", "model_difference").unwrap();
        assert!((d - 100.0 * (16.0 - 142.0) / 142.0).abs() < 1e-12, "{d}");
        assert!(f.summary[0].contains("at least 143"), "{}", f.summary[0]);
        assert!(f.notes.iter().any(|n| n.contains("MV-1")));
        for n in f.notes.iter().chain(&f.summary) {
            assert!(!n.contains('\u{2014}'), "an em dash in {n}");
        }
        // Group quarters rows are left out of the household fleet.
        let mut r = run();
        r.households
            .set("HHT", i(&[0, 1, 1, 4, 1, 6, 1, 1, 1, 0]))
            .unwrap();
        let f = fleet_check(&r, &xwalk(), &b25044(), 17.0).unwrap();
        assert_eq!(f.table.value("model_households", "vehicles"), Some(12.0));
    }
}

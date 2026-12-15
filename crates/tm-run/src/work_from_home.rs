//! Work from home in every run: the pack's `work_from_home` option
//! (`packs/mtc-tm1/options/work_from_home`, decision 128), searched after
//! the run's override folder and before the pack's `configs/`, with the
//! target share of workers at home from the region's ACS.
//!
//! **Target.** ACS table B08301 (Means of Transportation to Work), summed
//! over the region's counties: workers who worked from home
//! (`B08301_021`) over all workers (`B08301_001`), from the same 5-year
//! release as the synthetic population. The margin of error of the share
//! uses the Census Bureau's formula for a proportion (the ACS Handbook's
//! formula, as `tm_check::acs::proportion` computes it), with each sum's
//! margin from the root of the sum of squares of the county margins.
//!
//! **What the run writes.** `work_from_home.yaml` in the run's override
//! folder ([`override_yaml`]): `WORK_FROM_HOME_ITERATIONS` 10,
//! `WORK_FROM_HOME_TARGET_PERCENT` the ACS share,
//! `WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE` 0.005, and
//! `WORK_FROM_HOME_COEFFICIENT_CONSTANT` `coef_work_from_home_constant`.
//! The option's own `settings.yaml` puts `work_from_home` after
//! `workplace_location` in the model list.
//!
//! **Where it runs.** The step tunes one constant over every worker, so it
//! runs on every household together, before the household batches
//! ([`crate::demand::SPLIT_STEPS`]).
//!
//! **What it does not do.** Who stays home follows the coefficients of
//! ActivitySim's MWCOG example, uncalibrated here. A worker is at home the
//! whole day or not at all, so hybrid workers who commute on some days are
//! not modeled. Workers at home make no work tour but still make non-work
//! tours.

use serde::{Deserialize, Serialize};
use tm_check::acs::{Est, proportion};
use tm_data::acs::{AcsLevel, AcsOptions, AcsTable};
use tm_data::{DataSession, Region, YearChoice};

/// The pack option's name.
pub const OPTION: &str = "work_from_home";
/// Passes of the target-share loop at most.
pub const ITERATIONS: usize = 10;
/// The share at home may differ from the target by this much (0.5 points).
pub const TOLERANCE: f64 = 0.005;
/// The coefficient the loop adjusts.
pub const COEFFICIENT: &str = "coef_work_from_home_constant";

/// The table the target comes from.
pub const TABLE: &str = "B08301";

/// Workers by means of transportation to work, the region's counties summed
/// (ACS B08301), with 90 percent margins of error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommuteAcs {
    /// All workers 16 and over (`B08301_001`).
    pub workers: f64,
    pub workers_moe: f64,
    /// Car, truck, or van (`B08301_002`).
    pub car: f64,
    pub car_moe: f64,
    /// Worked from home (`B08301_021`).
    pub at_home: f64,
    pub at_home_moe: f64,
    pub first_year: u16,
    pub last_year: u16,
    /// County rows summed.
    pub counties: usize,
    /// Set when the population's release could not be read and another
    /// stood in: why.
    pub vintage_note: Option<String>,
}

impl CommuteAcs {
    /// Share of workers who worked from home, and its margin of error.
    pub fn work_from_home_share(&self) -> (f64, f64) {
        proportion(
            Est {
                value: self.at_home,
                moe: self.at_home_moe,
            },
            Est {
                value: self.workers,
                moe: self.workers_moe,
            },
        )
    }

    /// "ACS 2020-2024 5-year table B08301 for the region's counties".
    pub fn source(&self) -> String {
        format!(
            "ACS {}-{} 5-year table {TABLE} for the region's {} count{}",
            self.first_year,
            self.last_year,
            self.counties,
            if self.counties == 1 { "y" } else { "ies" }
        )
    }
}

/// Sums the county rows of a B08301 table. A missing or annotated estimate
/// in any county is an error; a margin published as an annotation code
/// leaves the sum's margin unknown (NaN).
pub fn commute_acs(t: &AcsTable) -> std::result::Result<CommuteAcs, String> {
    let col = |id: &str| {
        t.column(id)
            .ok_or_else(|| format!("ACS table {} has no column {id}", t.table_id))
    };
    let (iw, ic, ih) = (col("B08301_001")?, col("B08301_002")?, col("B08301_021")?);
    let mut sums = [Est::ZERO; 3];
    let mut counties = 0usize;
    for r in t.rows_at(AcsLevel::County) {
        counties += 1;
        for (k, i) in [iw, ic, ih].into_iter().enumerate() {
            let v = r.estimates[i].as_int().filter(|v| *v >= 0).ok_or_else(|| {
                format!(
                    "ACS table {} has no estimate in county {} for column {}",
                    t.table_id,
                    r.geoid(),
                    t.columns[i].id
                )
            })?;
            let m = r
                .moes
                .get(i)
                .and_then(|m| m.as_int())
                .filter(|m| *m >= 0)
                .map_or(f64::NAN, |m| m as f64);
            sums[k] = sums[k].plus(Est {
                value: v as f64,
                moe: m,
            });
        }
    }
    if counties == 0 {
        return Err(format!("ACS table {} has no county rows", t.table_id));
    }
    Ok(CommuteAcs {
        workers: sums[0].value,
        workers_moe: sums[0].moe,
        car: sums[1].value,
        car_moe: sums[1].moe,
        at_home: sums[2].value,
        at_home_moe: sums[2].moe,
        first_year: t.vintage.first_year,
        last_year: t.vintage.last_year,
        counties,
        vintage_note: None,
    })
}

/// Reads B08301 for the region from the session (the run passes one that
/// reads only the cache): the 5-year release ending in `year`, the
/// population's. When that release cannot be read, the newest the cache
/// holds stands in and [`CommuteAcs::vintage_note`] says so.
pub fn read_commute_acs(
    s: &mut DataSession,
    region: &Region,
    year: u16,
) -> std::result::Result<CommuteAcs, String> {
    let read = |s: &mut DataSession, y: YearChoice| {
        let data = s
            .acs_tract_tables(
                region,
                &[TABLE],
                AcsOptions {
                    year: y,
                    ..AcsOptions::default()
                },
            )
            .map_err(|e| e.to_string())?;
        let t = data
            .table(TABLE)
            .ok_or_else(|| format!("the ACS data read has no table {TABLE}"))?;
        commute_acs(t)
    };
    match read(s, YearChoice::Year(year)) {
        Ok(a) => Ok(a),
        Err(first) => {
            let mut a = read(s, YearChoice::Latest).map_err(|latest| {
                format!("the {year} release: {first}; the newest release: {latest}")
            })?;
            a.vintage_note = Some(format!(
                "Table {TABLE} of the ACS release ending in {year}, the population's, could not be read ({first}), so the release ending in {} stands in.",
                a.last_year
            ));
            Ok(a)
        }
    }
}

/// The run's `work_from_home.yaml` for a target share (a fraction).
pub fn override_yaml(share: f64) -> String {
    format!(
        "# Written by travel-model for this run: the target share of workers at home\n\
         # from ACS table {TABLE} (see notices.json, topic work-from-home).\n\
         inherit_settings: True\n\
         WORK_FROM_HOME_ITERATIONS: {ITERATIONS}\n\
         WORK_FROM_HOME_TARGET_PERCENT: {share}\n\
         WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE: {TOLERANCE}\n\
         WORK_FROM_HOME_COEFFICIENT_CONSTANT: {COEFFICIENT}\n"
    )
}

/// One pass of the target-share loop, for the record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PassRecord {
    pub pass: usize,
    /// Workers counted and those at home.
    pub counted: usize,
    pub at_home: usize,
    pub share: f64,
    /// The constant in this pass.
    pub constant: Option<f64>,
}

/// What `work_from_home` did in one demand run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkFromHomeRecord {
    /// Workers who chose.
    pub workers: usize,
    pub working_from_home: usize,
    pub target: Option<f64>,
    pub tolerance: Option<f64>,
    pub max_passes: usize,
    pub passes: Vec<PassRecord>,
    /// The last pass's share was within the tolerance of the target.
    pub reached: bool,
}

impl WorkFromHomeRecord {
    pub fn from_report(r: &tm_abm::steps::work_from_home::WorkFromHomeReport) -> Self {
        WorkFromHomeRecord {
            workers: r.choosers,
            working_from_home: r.working_from_home,
            target: r.target,
            tolerance: r.tolerance,
            max_passes: r.max_iterations,
            passes: r
                .passes
                .iter()
                .map(|p| PassRecord {
                    pass: p.iteration + 1,
                    counted: p.counted,
                    at_home: p.at_home,
                    share: p.share,
                    constant: p.coefficient,
                })
                .collect(),
            reached: r.converged(),
        }
    }

    /// The share at home after the last pass.
    pub fn share(&self) -> f64 {
        if self.workers > 0 {
            self.working_from_home as f64 / self.workers as f64
        } else {
            0.0
        }
    }
}

/// Said with every work-from-home result.
pub const LIMITS: &str = "Which workers stay home follows the coefficients of ActivitySim's MWCOG example, borrowed whole and uncalibrated for this region (upstream does not say which survey they come from) [VERIFY: survey, region, and year of the work-from-home coefficients]. This step identifies workers at home for the full day. The separate telecommute frequency option estimates how often hybrid workers stay home. Workers at home make no work tour and no free-parking choice, and still make non-work tours.";

/// The sentence on the target, before the loop runs.
pub fn target_text(acs: &CommuteAcs) -> String {
    let (share, moe) = acs.work_from_home_share();
    format!(
        "Work from home is on in every run (the pack's work_from_home option, searched after the run's override folder and before configs/). The target share of workers at home is {:.1} percent, plus or minus {:.1} points (90 percent margin of error, Census formula for a proportion): {} of {} workers 16 and over worked from home in {} (B08301_021 over B08301_001). The step adjusts {COEFFICIENT} by up to {ITERATIONS} passes until the share at home is within {:.1} points of the target.{}",
        100.0 * share,
        100.0 * moe,
        tm_check::report::thousands(acs.at_home),
        tm_check::report::thousands(acs.workers),
        acs.source(),
        100.0 * TOLERANCE,
        acs.vintage_note
            .as_ref()
            .map(|n| format!(" {n}"))
            .unwrap_or_default()
    )
}

/// The sentence on what the loop reached.
pub fn result_text(r: &WorkFromHomeRecord) -> String {
    let shares: Vec<String> = r
        .passes
        .iter()
        .map(|p| format!("{:.1}", 100.0 * p.share))
        .collect();
    let head = match r.target {
        Some(t) if r.reached => format!(
            "Work from home: {} of {} workers ({:.1} percent) work from home on the model day, within {:.1} points of the target {:.1} percent after {} of {} passes (percent at home by pass: {}).",
            r.working_from_home,
            r.workers,
            100.0 * r.share(),
            100.0 * r.tolerance.unwrap_or(TOLERANCE),
            100.0 * t,
            r.passes.len(),
            r.max_passes,
            shares.join(", ")
        ),
        Some(t) => format!(
            "Work from home: the target {:.1} percent was not reached in {} passes; the last pass stands, with {} of {} workers ({:.1} percent) at home (percent at home by pass: {}).",
            100.0 * t,
            r.passes.len(),
            r.working_from_home,
            r.workers,
            100.0 * r.share(),
            shares.join(", ")
        ),
        None => format!(
            "Work from home: no target share was set, so the step ran once with MWCOG's constant: {} of {} workers ({:.1} percent) work from home on the model day.",
            r.working_from_home,
            r.workers,
            100.0 * r.share()
        ),
    };
    format!("{head} {LIMITS}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_data::acs::{AcsColumn, AcsRow, AcsValue};
    use tm_data::vintage::Vintage;

    fn table(rows: &[(&str, [i64; 3], [i64; 3])]) -> AcsTable {
        let column = |id: &str| AcsColumn {
            id: id.into(),
            label: id.into(),
            indent: 0,
        };
        AcsTable {
            table_id: "B08301".into(),
            title: "Means of Transportation to Work".into(),
            universe: "Workers 16 years and over".into(),
            vintage: Vintage {
                first_year: 2020,
                last_year: 2024,
            },
            columns: vec![
                column("B08301_001"),
                column("B08301_002"),
                column("B08301_021"),
            ],
            rows: rows
                .iter()
                .map(|(g, e, m)| AcsRow {
                    geo_id: format!("0500000US{g}"),
                    estimates: e.iter().map(|v| AcsValue::Int(*v)).collect(),
                    moes: m.iter().map(|v| AcsValue::Int(*v)).collect(),
                })
                .collect(),
            obtained_by: "test".into(),
        }
    }

    #[test]
    fn the_target_sums_counties_and_takes_the_census_margin_for_a_proportion() {
        let t = table(&[
            ("50007", [100_000, 70_000, 19_800], [1_000, 900, 800]),
            ("50011", [20_000, 16_000, 2_000], [500, 400, 300]),
        ]);
        let a = commute_acs(&t).unwrap();
        assert_eq!(
            (a.workers, a.at_home, a.car),
            (120_000.0, 21_800.0, 86_000.0)
        );
        assert_eq!(a.counties, 2);
        let (p, m) = a.work_from_home_share();
        assert!((p - 21_800.0 / 120_000.0).abs() < 1e-15);
        // MOE of each sum: root sum of squares; then the proportion formula.
        let mx = (800.0f64 * 800.0 + 300.0 * 300.0).sqrt();
        let my = (1_000.0f64 * 1_000.0 + 500.0 * 500.0).sqrt();
        let want = (mx * mx - p * p * my * my).sqrt() / 120_000.0;
        assert!((m - want).abs() < 1e-15, "{m} {want}");
        // An annotated estimate is an error, not a zero.
        let bad = table(&[("50007", [100_000, 70_000, -666_666_666], [1, 1, 1])]);
        assert!(commute_acs(&bad).is_err());
    }

    #[test]
    fn the_override_file_names_the_target_and_the_loop_settings() {
        let y = override_yaml(0.198);
        for line in [
            "inherit_settings: True",
            "WORK_FROM_HOME_ITERATIONS: 10",
            "WORK_FROM_HOME_TARGET_PERCENT: 0.198",
            "WORK_FROM_HOME_TARGET_PERCENT_TOLERANCE: 0.005",
            "WORK_FROM_HOME_COEFFICIENT_CONSTANT: coef_work_from_home_constant",
        ] {
            assert!(y.lines().any(|l| l == line), "{line} missing from\n{y}");
        }
    }

    #[test]
    fn the_result_says_whether_the_target_was_reached() {
        let mut r = WorkFromHomeRecord {
            workers: 1_000,
            working_from_home: 199,
            target: Some(0.198),
            tolerance: Some(0.005),
            max_passes: 10,
            passes: vec![
                PassRecord {
                    pass: 1,
                    counted: 1_000,
                    at_home: 80,
                    share: 0.08,
                    constant: Some(-1.0),
                },
                PassRecord {
                    pass: 2,
                    counted: 1_000,
                    at_home: 199,
                    share: 0.199,
                    constant: Some(-0.1),
                },
            ],
            reached: true,
        };
        let t = result_text(&r);
        assert!(
            t.contains("within 0.5 points of the target 19.8 percent after 2 of 10 passes"),
            "{t}"
        );
        assert!(t.contains("hybrid workers"), "{t}");
        r.reached = false;
        assert!(result_text(&r).contains("was not reached in 2 passes"));
        for s in [result_text(&r), LIMITS.to_string()] {
            assert!(!s.contains('\u{2014}'));
        }
    }
}

//! Plan level 3: borrowed coefficients with constants adjusted to local
//! public data ("Coefficients: borrow one model whole, label it, and show
//! the gap" in `docs/plan.md`). Optional, off by default
//! (`RunOptions::adjust_constants`, `travel-model run --adjust-constants`).
//!
//! # Targets
//!
//! Only what a public source observes for the region, measured exactly as
//! the reality check measures it (the same `tm-check` functions on the same
//! tables):
//!
//! | Target | Observed | Model measure | What moves |
//! |---|---|---|---|
//! | Households by vehicles available: 0, 1, 2, 3, 4 or more | ACS B25044, group quarters excluded | `auto_ownership` of households outside group quarters | the four auto ownership constants (`coef_cars1_asc` to `coef_cars4_asc`); 0 vehicles is the reference and has none |
//! | Commute mode: drove alone, carpool, transit, walk, bicycle | ACS B08301, workers who traveled; the taxicab, motorcycle, and other-means rows are left out and the five shares scaled to 100 percent | main mode of each worker's first work tour, the reality check's grouping; workers whose tour went by taxi or ride hail are left out the same way and the five shares scaled to 100 percent | the work segment's constants of carpool, transit, walk, and bicycle (see below); drove alone is the reference and has none |
//! | Mean home-to-work distance | LODES home-to-work flows inside the region, straight-line between block group points | the same, for each worker's home and workplace zone | every distance term of workplace location, scaled by one factor |
//!
//! **Taxi and ride hail are not a target.** ACS B08301's taxicab share is
//! near zero (exactly 0 in Chittenden County, Vermont, ACS 2020 to 2024),
//! and a logit cannot reach a zero share with a finite constant. Chasing it
//! moved the taxi and ride-hail constants by the equal of 300 to 450 minutes
//! of in-vehicle time in five updates (decision 134). Their constants stay
//! as borrowed, and both sides of the commute mode target leave taxi and
//! ride hail out, so the other five shares are compared among workers who
//! used one of those five.
//!
//! Nothing else is adjusted. No public source observes local non-work
//! destinations or non-work mode shares (plan, "Limits the app must state
//! plainly"), so the constants of every other tour purpose, of trip mode
//! choice, and of every destination model but workplace location stay as
//! borrowed. Every time and cost coefficient stays as borrowed (see the
//! `time_and_cost_coefficients_stay_as_borrowed` test).
//!
//! # Method
//!
//! The constant update is the standard one: Train, *Discrete Choice Methods
//! with Simulation*, 2nd ed. (Cambridge University Press, 2009), Section 2.8
//! "Recalibration of Constants", p. 33 (read 2026-11-16 at
//! eml.berkeley.edu/books/choice2nd/Ch02_p9-33.pdf): `constant += ln(target
//! share / model share)`, repeated "until the forecasted shares are
//! sufficiently close to the actual shares". FHWA's *Guide for Travel Model
//! Transfer* (FHWA-HEP-15-006, October 2014, read 2026-11-16 at
//! fhwa.dot.gov/planning/tmip/publications/other_reports/travel_model_transfer/fhwahep15006.pdf)
//! finds that "even simple updating procedures such as a constants-only
//! updating scheme using aggregate travel data in the application context
//! typically provide superior transferability than the simple (no-update)
//! transfer approach" (p. 10), and that constants, not "parameters that
//! represent sensitivity to specific input variables (for example, time and
//! cost coefficients)", are what calibration usually changes (p. 21). FHWA's
//! *Travel Model Validation and Reasonableness Checking Manual*, 2nd ed.
//! (2010), p. 7-20, says constants transferred from another model "will need
//! to be adjusted", and suggests reading a constant in minutes of in-vehicle
//! time; the table of changes gives that figure for each mode constant.
//!
//! Each alternative's update is taken relative to the reference alternative
//! (no vehicles; drove alone): `ln(T/M) - ln(T_ref/M_ref)`. In a logit model
//! adding the same amount to every alternative changes nothing, so this is
//! Train's update with the reference's own update subtracted from all.
//!
//! **Nested logit.** Tour mode choice is a nested logit. The update shifts
//! the leaf alternatives' constants, the only constants the donor's spec has
//! (its nests have scale coefficients, not constants). Every leaf of a
//! target group gets the same shift, and every group is a set of whole nests
//! (carpool: the shared ride 2 and 3+ nests; transit: walk and drive access;
//! walk and bicycle: the two leaves of the non-motorized nest), so a shift
//! moves the group's composite utility by the same amount and leaves the
//! split inside the group (shared ride 2 against 3+, bus against rail, walk
//! against drive access) as the donor has it, which no public source
//! observes. ActivitySim divides a leaf's utility by the product of the nest
//! coefficients above it, so against drove alone a shift moves a group's
//! odds by `exp(shift / theta)`, where theta is the coefficient of the
//! lowest nest the group shares with drove alone: the auto nest (0.72) for
//! carpool, the root (1) for the others. The update is multiplied by that
//! theta so one step aims at the target rather than past it.
//!
//! The donor's mode constants differ by auto sufficiency (no vehicle, fewer
//! vehicles than workers, at least as many). B08301 does not split commute
//! mode by vehicles available, so each group's shift is the same in all
//! three segments. The work segment's template names some constants that
//! other purposes share (`sr2_ASC_no_auto_all`, `drive_transit_ASC_no_auto_all`);
//! the adjusted template gives every adjusted work constant a name of its
//! own (`<name>_work_adjusted`), so no other purpose moves.
//!
//! **Distance terms.** Workplace location has piecewise distance terms and
//! no constant. They are scaled together by one factor `f`. The update looks
//! for the factor whose mean distance `d(f)` equals the target by the secant
//! method on `ln f` and `ln d` (Press, Teukolsky, Vetterling, and Flannery,
//! *Numerical Recipes*, 3rd ed., Cambridge University Press, 2007, Section
//! 9.2, "Secant Method, False Position Method, and Ridders' Method"): the
//! elasticity `e` of the mean distance with respect to the factor is
//! estimated from this pass and the latest earlier pass with a different
//! factor, and the factor is multiplied by `exp((ln target - ln model) /
//! e)`. The first update has no earlier pass and uses `e = -1`, the ratio
//! step (factor times model mean over target mean): for a utility that
//! falls in a straight line with distance the mean distance is inversely
//! proportional to the slope. Round 6 used the ratio step on every update,
//! and the mean distance stayed 2.6 to 3.4 percent off after 5 updates in
//! Chittenden and Nevada Counties, because workplace shadow pricing holds
//! workers to each zone's share of jobs: the mean distance moved only 0.2 to
//! 0.35 percent for each percent of factor (decision 134). The secant step
//! measures that response instead of assuming it.
//!
//! Safeguards, because each measure is one simulation and the mode
//! constants move in the same pass: an estimate with the wrong sign (a
//! stronger distance term giving a longer mean) is taken as noise and the
//! step falls back to `e = -1`; an estimate flatter than
//! [`MIN_DISTANCE_ELASTICITY`] is taken as that, so one step is at most ten
//! ratio steps; each step's ratio is limited to [`DISTANCE_RATIO_LIMITS`];
//! and once the mean distance is within its tolerance the factor holds.
//! [VERIFY: a published source for adjusting a destination choice model's
//! distance terms to a target mean trip length. Practice reports (the
//! Atlanta Regional Commission's activity-based model calibration report;
//! SANDAG's calibration slides) adjust distance terms or distance-band
//! constants toward observed trip lengths over iterations, and Hyman's 1969
//! method for gravity models scales the friction parameter by the ratio of
//! mean lengths; none found states this rule.]
//!
//! **Steps.** A constant moves at most [`MAX_STEP`] in one update. A target
//! share of zero cannot be reached by a logit with finite constants, so the
//! update aims at [`ZERO_TARGET_PERCENT`] there (an assumption); the
//! tolerance test uses the published zero.
//!
//! # Where it runs, and why
//!
//! 1. The feedback loop runs as in any run, with the borrowed constants,
//!    until it converges or reaches its cap. Its results are not reported.
//! 2. Against the congested skims that loop ends with, a full-population
//!    demand run (through tour mode choice, the last step a target needs) is
//!    measured, the constants are updated, and the demand run is repeated,
//!    until every share is within [`SHARE_TOLERANCE_POINTS`] and the mean
//!    distance within [`DISTANCE_TOLERANCE_PERCENT`], or after
//!    [`MAX_UPDATES`] updates. The skims stay fixed, so the passes change
//!    only through the constants: the adjustment does not chase congestion
//!    that its own change of demand would move.
//! 3. The feedback loop runs again with the adjusted constants, from those
//!    congested skims, for up to [`LOOP_ITERATIONS`] full-population
//!    iterations; its results are the run's results. Congestion then moves
//!    a little with the new demand, so the reported shares can differ from
//!    the last adjustment pass; the table of changes reports both.
//!
//! Shadow pricing and the work-from-home target run inside every demand
//! run, as in every run. Workplace shadow pricing keeps workers by zone at
//! each zone's share of jobs, so the distance terms change how far workers
//! travel within that constraint, as the friction curve does in a doubly
//! constrained gravity model. The work-from-home step keeps the share of
//! workers at home at its ACS target while the mode constants move, and the
//! mode targets compare workers who travel.
//!
//! Same seed, same answer: the passes are demand runs with the run's seed,
//! measured and updated in a fixed order with the software math library, so
//! the adjusted constants do not depend on the thread count.
//!
//! # Where adjusted values live
//!
//! `inputs/adjusted_constants/`, searched before every other config folder:
//! the four adjusted coefficient files (whole copies of the pack's files
//! with only the adjusted values changed), `adjusted_constants.csv` (every
//! constant and distance term changed: borrowed and adjusted value, target,
//! model share before and after), and `adjustment.json` (every pass). The
//! pack is never edited.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tm_abm::config::{CoefficientTemplate, Coefficients};
use tm_check::RealityCheck;
use tm_check::model::{ModelRun, ZoneCrosswalk};
use tm_check::report::{Comparison, SourceNote};
use tm_data::region::LonLat;

use crate::context::{RunContext, read_json, write_file, write_json};
use crate::regionbuild::RegionState;
use crate::skims::SkimSet;
use crate::{FeedbackOptions, Result, RunError, Stage};

pub mod fit;

/// The label of a run that adjusts its constants until the adjustment has
/// ended: what `run.json` says while the run is under way.
pub const PROVISIONAL_STATUS: &str = "uncalibrated model with borrowed coefficients. Adjustment to ACS and LODES targets is in progress. Coefficients are not locally estimated";

/// The folder under `inputs/` that holds the adjusted files.
pub const DIR: &str = "adjusted_constants";
/// Every pass of the adjustment and its result.
pub const RECORD_FILE: &str = "adjustment.json";
/// Every constant and distance term changed.
pub const TABLE_FILE: &str = "adjusted_constants.csv";

/// Updates at most; the adjustment makes at most one more demand run than
/// this.
pub const MAX_UPDATES: usize = 5;
/// A share is matched within this many percentage points.
pub const SHARE_TOLERANCE_POINTS: f64 = 0.5;
/// The mean distance is matched within this percent of the target.
pub const DISTANCE_TOLERANCE_PERCENT: f64 = 2.0;
/// A target share of zero is aimed at as this percent.
pub const ZERO_TARGET_PERCENT: f64 = 0.1;
/// A constant moves at most this much in one update.
pub const MAX_STEP: f64 = 2.0;
/// One update scales the distance terms by at least the first and at most
/// the second of these.
pub const DISTANCE_RATIO_LIMITS: (f64, f64) = (0.67, 1.5);
/// The flattest response of the mean distance to the distance factor that
/// the secant step uses (an elasticity, in absolute value): a flatter
/// estimate is taken as this, so one step is at most ten ratio steps.
pub const MIN_DISTANCE_ELASTICITY: f64 = 0.1;
/// Full-population iterations at most in the loop with adjusted constants.
pub const LOOP_ITERATIONS: usize = 3;
/// The last model step an adjustment pass runs: tour mode choice sets the
/// work tours' modes, and no target needs a later step.
pub const THROUGH_STEP: &str = "tour_mode_choice_simulate";

/// The pack files the adjustment writes adjusted copies of.
pub const AUTO_FILE: &str = "auto_ownership_coefficients.csv";
pub const MODE_FILE: &str = "tour_mode_choice_coefficients.csv";
pub const MODE_TEMPLATE: &str = "tour_mode_choice_coefficients_template.csv";
pub const LOCATION_FILE: &str = "workplace_location_coefficients.csv";

/// The tour mode choice segment the mode targets describe.
pub const WORK_SEGMENT: &str = "work";
/// Added to a template name to name its adjusted work constant.
pub const ADJUSTED_SUFFIX: &str = "_work_adjusted";

/// The reference category of auto ownership (no constant).
pub const AUTO_REFERENCE: &str = "0";
/// Auto ownership constants, by the reality check's category.
pub const AUTO_CONSTANTS: [(&str, &str); 4] = [
    ("1", "coef_cars1_asc"),
    ("2", "coef_cars2_asc"),
    ("3", "coef_cars3_asc"),
    ("4+", "coef_cars4_asc"),
];

/// A commute mode target group: the reality check's group key, the
/// template names of its constants in tour mode choice, and the nest
/// coefficient of the lowest nest it shares with drove alone.
#[derive(Clone, Copy, Debug)]
pub struct ModeGroup {
    pub key: &'static str,
    pub constants: &'static [&'static str],
    pub nest: &'static str,
}

/// The reference group of commute mode (no constant).
pub const MODE_REFERENCE: &str = "drove_alone";

/// The reality check's group of taxi and ride-hail commuters: not a target,
/// left out of both sides of the commute mode target, its constants as
/// borrowed (see the module notes).
pub const MODE_LEFT_OUT: &str = "taxi";

/// The mode groups whose constants move, in the reality check's order.
pub const MODE_GROUPS: [ModeGroup; 4] = [
    ModeGroup {
        key: "carpool",
        constants: &[
            "sr2_ASC_no_auto",
            "sr2_ASC_auto_deficient",
            "sr2_ASC_auto_sufficient",
            "sr3p_ASC_no_auto",
            "sr3p_ASC_auto_deficient",
            "sr3p_ASC_auto_sufficient",
        ],
        nest: "coef_nest_AUTO",
    },
    ModeGroup {
        key: "transit",
        constants: &[
            "walk_transit_ASC_no_auto",
            "walk_transit_ASC_auto_deficient",
            "walk_transit_ASC_auto_sufficient",
            "drive_transit_ASC_no_auto",
            "drive_transit_ASC_auto_deficient",
            "drive_transit_ASC_auto_sufficient",
        ],
        nest: "coef_nest_root",
    },
    ModeGroup {
        key: "walk",
        constants: &[
            "walk_ASC_no_auto",
            "walk_ASC_auto_deficient",
            "walk_ASC_auto_sufficient",
        ],
        nest: "coef_nest_root",
    },
    ModeGroup {
        key: "bicycle",
        constants: &[
            "bike_ASC_no_auto",
            "bike_ASC_auto_deficient",
            "bike_ASC_auto_sufficient",
        ],
        nest: "coef_nest_root",
    },
];

/// The distance terms of workplace location, all scaled by one factor.
pub const DISTANCE_TERMS: [&str; 7] = [
    "coef_dist_0_1",
    "coef_dist_1_2",
    "coef_dist_2_5",
    "coef_dist_5_15",
    "coef_dist_15_up",
    "coef_dist_0_5_high",
    "coef_dist_5_up_high",
];

/// The work segment's in-vehicle time coefficient, for reading a constant's
/// change in minutes.
const IVT_WORK: &str = "coef_ivt";

/// The settings, as `run.json` and the run key record them.
pub fn settings_json() -> serde_json::Value {
    serde_json::json!({
        "targets": [
            "households by vehicles available (ACS B25044)",
            "commute mode of workers who travel, taxi and ride hail left out (ACS B08301)",
            "mean straight-line home-to-work distance inside the region (LODES)"
        ],
        "not_targets": [
            "taxi and ride-hail commute share (ACS B08301 taxicab share near zero); their constants stay as borrowed"
        ],
        "distance_update": "secant on ln(distance factor) and ln(mean distance), the first update the ratio step",
        "min_distance_elasticity": MIN_DISTANCE_ELASTICITY,
        "max_updates": MAX_UPDATES,
        "share_tolerance_points": SHARE_TOLERANCE_POINTS,
        "distance_tolerance_percent": DISTANCE_TOLERANCE_PERCENT,
        "zero_target_percent": ZERO_TARGET_PERCENT,
        "max_step": MAX_STEP,
        "distance_ratio_limits": [DISTANCE_RATIO_LIMITS.0, DISTANCE_RATIO_LIMITS.1],
        "loop_iterations_after": LOOP_ITERATIONS,
    })
}

// ---------------------------------------------------------------------------
// Shifts, measures, and the update rule
// ---------------------------------------------------------------------------

/// What the adjustment adds to the borrowed values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shifts {
    /// Added to each auto ownership constant, by category ("1" to "4+").
    pub auto: BTreeMap<String, f64>,
    /// Added to every work constant of each mode group, by group key.
    pub mode: BTreeMap<String, f64>,
    /// Multiplies every workplace distance term.
    pub distance_factor: f64,
}

impl Default for Shifts {
    fn default() -> Self {
        Shifts {
            auto: BTreeMap::new(),
            mode: BTreeMap::new(),
            distance_factor: 1.0,
        }
    }
}

impl Shifts {
    /// Whether every value is as borrowed.
    pub fn is_none(&self) -> bool {
        self.auto.values().all(|v| *v == 0.0)
            && self.mode.values().all(|v| *v == 0.0)
            && self.distance_factor == 1.0
    }
}

/// A share, model beside target, in percent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Share {
    pub key: String,
    pub target: f64,
    pub model: f64,
}

/// Mean straight-line home-to-work distance, miles.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Distance {
    pub target: f64,
    pub model: f64,
}

/// The model beside its targets after one demand run. An empty list (or
/// `None`) is a target whose observed data could not be read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Measures {
    /// Households by vehicles available, the reference first.
    pub auto: Vec<Share>,
    /// Commuters by mode group, the reference first.
    pub mode: Vec<Share>,
    pub distance: Option<Distance>,
    /// Comparison or extraction failures, keyed by the original comparison.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unavailable: BTreeMap<String, String>,
}

fn cell(c: &Comparison, table: &str, row: &str, col: &str) -> std::result::Result<f64, String> {
    c.table(table)
        .and_then(|t| t.value(row, col))
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{}: no number in {table}, row {row}, column {col}", c.key))
}

/// Households by vehicles available from the reality check's comparison:
/// the region table's model and ACS shares, in percent.
pub fn auto_shares(c: &Comparison) -> std::result::Result<Vec<Share>, String> {
    tm_check::vehicles::CATEGORIES
        .iter()
        .map(|k| {
            Ok(Share {
                key: (*k).to_string(),
                target: cell(c, "region", k, "acs_share")?,
                model: cell(c, "region", k, "model_share")?,
            })
        })
        .collect()
}

/// Commuters by mode group from the reality check's comparison: drove alone
/// and the four groups of [`MODE_GROUPS`], each side scaled so the five sum
/// to 100 percent. Taxi and ride hail ([`MODE_LEFT_OUT`]) are left out on
/// both sides, and the ACS motorcycle and other-means rows have no model
/// mode.
pub fn mode_shares(c: &Comparison) -> std::result::Result<Vec<Share>, String> {
    let keys: Vec<&str> = std::iter::once(MODE_REFERENCE)
        .chain(MODE_GROUPS.iter().map(|g| g.key))
        .collect();
    let mut t = Vec::new();
    let mut m = Vec::new();
    for k in &keys {
        t.push(cell(c, "region", k, "acs_share")?);
        m.push(cell(c, "region", k, "model_share")?);
    }
    let (st, sm): (f64, f64) = (t.iter().sum(), m.iter().sum());
    if st <= 0.0 || sm <= 0.0 {
        return Err("commute_mode: one side has no commuters in the five groups".into());
    }
    Ok(keys
        .iter()
        .enumerate()
        .map(|(i, k)| Share {
            key: (*k).to_string(),
            target: 100.0 * t[i] / st,
            model: 100.0 * m[i] / sm,
        })
        .collect())
}

/// Mean straight-line distance from the reality check's comparison.
pub fn distance_means(c: &Comparison) -> std::result::Result<Distance, String> {
    Ok(Distance {
        target: cell(c, "measures", "mean_straight", "lodes")?,
        model: cell(c, "measures", "mean_straight", "model")?,
    })
}

/// Available targets outside tolerance. Missing evidence is reported by
/// [fit::assess] and does not justify another numerical update.
pub fn outside(m: &Measures) -> Vec<String> {
    let mut out = Vec::new();
    for (what, list) in [("vehicles", &m.auto), ("commute mode", &m.mode)] {
        for s in list {
            if (s.model - s.target).abs() > SHARE_TOLERANCE_POINTS {
                out.push(format!(
                    "{what} {}: model {:.1} percent, target {:.1}",
                    s.key, s.model, s.target
                ));
            }
        }
    }
    if let Some(d) = m.distance
        && fit::distance_error(d).is_some_and(|x| x.abs() > DISTANCE_TOLERANCE_PERCENT)
    {
        out.push(format!(
            "mean distance: model {:.2} miles, target {:.2}",
            d.model, d.target
        ));
    }
    out
}

/// `ln(target / model)` in percent shares, the target floored at
/// [`ZERO_TARGET_PERCENT`]; `None` when the model has none of it.
fn log_ratio(s: &Share) -> Option<f64> {
    (s.model > 0.0)
        .then(|| tm_core::math::ln(s.target.max(ZERO_TARGET_PERCENT)) - tm_core::math::ln(s.model))
}

fn clamp_step(x: f64) -> f64 {
    x.clamp(-MAX_STEP, MAX_STEP)
}

/// The distance factor after one update (see the module notes): the secant
/// step on `ln f` and `ln d` from the current pass (`factor`, `d`) and the
/// latest pass in `earlier` (each pass's factor and model mean distance, in
/// order) with a different factor; the ratio step (elasticity -1) when
/// there is none or the estimate has the wrong sign; an estimate flatter
/// than [`MIN_DISTANCE_ELASTICITY`] taken as that; the step's ratio within
/// [`DISTANCE_RATIO_LIMITS`]; the factor held when the mean is within
/// [`DISTANCE_TOLERANCE_PERCENT`] of its target.
pub fn distance_factor_step(factor: f64, d: Distance, earlier: &[(f64, f64)]) -> f64 {
    use tm_core::math::{exp, ln};
    if !(d.target > 0.0 && d.model > 0.0 && factor > 0.0) {
        return factor;
    }
    if (100.0 * (d.model / d.target - 1.0)).abs() <= DISTANCE_TOLERANCE_PERCENT {
        return factor;
    }
    let (x, y) = (ln(factor), ln(d.model));
    let elasticity = earlier
        .iter()
        .rev()
        .find(|(f, m)| *f > 0.0 && *m > 0.0 && *f != factor)
        .map(|(f, m)| (y - ln(*m)) / (x - ln(*f)))
        .filter(|e| e.is_finite() && *e < 0.0)
        .map(|e| e.min(-MIN_DISTANCE_ELASTICITY));
    let ratio = match elasticity {
        Some(e) => exp((ln(d.target) - y) / e),
        // The ratio step, written as round 6 wrote it.
        None => d.model / d.target,
    };
    factor * ratio.clamp(DISTANCE_RATIO_LIMITS.0, DISTANCE_RATIO_LIMITS.1)
}

/// Each pass's distance factor and model mean distance, in order, for
/// [`distance_factor_step`].
pub fn distance_history(passes: &[PassRecord]) -> Vec<(f64, f64)> {
    passes
        .iter()
        .filter_map(|p| {
            p.measures
                .distance
                .map(|d| (p.shifts.distance_factor, d.model))
        })
        .collect()
}

/// One update: Train's `constant += ln(target / model)`, relative to the
/// reference alternative, times the nest scale for nested groups, at most
/// [`MAX_STEP`]; the distance factor by [`distance_factor_step`], with
/// `earlier` the factor and mean distance of the passes before this one.
/// `nests` holds the work segment's nest coefficients by name. A share the
/// model has none of cannot be scaled and keeps its shift.
pub fn update(
    s: &Shifts,
    m: &Measures,
    nests: &BTreeMap<String, f64>,
    earlier: &[(f64, f64)],
) -> Shifts {
    let mut out = s.clone();
    let reference =
        |list: &[Share], key: &str| list.iter().find(|x| x.key == key).and_then(log_ratio);
    if let Some(r0) = reference(&m.auto, AUTO_REFERENCE) {
        for (cat, _) in AUTO_CONSTANTS {
            if let Some(r) = m.auto.iter().find(|x| x.key == cat).and_then(log_ratio) {
                *out.auto.entry(cat.to_string()).or_insert(0.0) += clamp_step(r - r0);
            }
        }
    }
    if let Some(r0) = reference(&m.mode, MODE_REFERENCE) {
        for g in MODE_GROUPS {
            let theta = nests.get(g.nest).copied().unwrap_or(1.0);
            if let Some(r) = m.mode.iter().find(|x| x.key == g.key).and_then(log_ratio) {
                *out.mode.entry(g.key.to_string()).or_insert(0.0) += clamp_step(theta * (r - r0));
            }
        }
    }
    if let Some(d) = m.distance {
        out.distance_factor = distance_factor_step(s.distance_factor, d, earlier);
    }
    out
}

// ---------------------------------------------------------------------------
// Adjusted coefficient files
// ---------------------------------------------------------------------------

/// One value the adjustment changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Changed {
    /// The coefficient's name in the adjusted file.
    pub name: String,
    pub file: String,
    /// The target it serves: `vehicles_available:<category>`,
    /// `commute_mode:<group>`, or `commute_distance:mean`.
    pub target: String,
    pub borrowed: f64,
    pub adjusted: f64,
    /// For a work mode constant: the borrowed coefficient it replaces, when
    /// its name differs.
    pub replaces: Option<String>,
}

/// The adjusted files and what changed in them.
#[derive(Clone, Debug)]
pub struct AdjustedFiles {
    /// File name and text.
    pub files: Vec<(String, String)>,
    pub changed: Vec<Changed>,
    /// The work segment's in-vehicle time coefficient, per minute.
    pub ivt_work: Option<f64>,
}

fn coefficients_of(text: &str, file: &str) -> std::result::Result<Coefficients, String> {
    Coefficients::parse(file, text).map_err(|e| e.to_string())
}

/// The text of a coefficients file with the named values replaced, each
/// named coefficient on exactly one line; every other byte as it was.
fn replace_values(
    text: &str,
    file: &str,
    values: &BTreeMap<String, f64>,
) -> std::result::Result<String, String> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let ending = &line[body.len()..];
        let mut fields: Vec<&str> = body.split(',').collect();
        match values.get_key_value(fields[0]) {
            Some((name, v)) if fields.len() >= 2 => {
                *seen.entry(name.as_str()).or_default() += 1;
                let new = value_text(*v);
                fields[1] = &new;
                out.push_str(&fields.join(","));
                out.push_str(ending);
            }
            _ => out.push_str(line),
        }
    }
    for name in values.keys() {
        let n = seen.get(name.as_str()).copied().unwrap_or(0);
        if n != 1 {
            return Err(format!("{file}: {name} is on {n} lines, not one"));
        }
    }
    Ok(out)
}

/// The text of a coefficient template with the named rows' cell in
/// `segment` replaced; every other byte as it was.
fn replace_template_cells(
    text: &str,
    file: &str,
    segment: &str,
    cells: &BTreeMap<String, String>,
) -> std::result::Result<String, String> {
    let header = text.lines().next().ok_or(format!("{file} is empty"))?;
    let col = header
        .split(',')
        .position(|h| h.trim() == segment)
        .ok_or(format!("{file} has no {segment} column"))?;
    let width = header.split(',').count();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let ending = &line[body.len()..];
        let mut fields: Vec<&str> = body.split(',').collect();
        match cells.get_key_value(fields[0]) {
            Some((name, v)) => {
                if fields.len() != width {
                    return Err(format!(
                        "{file}: the {name} row has {} fields, not {width}",
                        fields.len()
                    ));
                }
                *seen.entry(name.as_str()).or_default() += 1;
                fields[col] = v;
                out.push_str(&fields.join(","));
                out.push_str(ending);
            }
            None => out.push_str(line),
        }
    }
    for name in cells.keys() {
        let n = seen.get(name.as_str()).copied().unwrap_or(0);
        if n != 1 {
            return Err(format!("{file}: {name} is on {n} rows, not one"));
        }
    }
    Ok(out)
}

/// The adjusted copies of the four coefficient files for `s`, built from
/// the pack's `configs` folder.
pub fn adjusted_files(configs: &Path, s: &Shifts) -> std::result::Result<AdjustedFiles, String> {
    let read = |f: &str| -> std::result::Result<String, String> {
        std::fs::read_to_string(configs.join(f))
            .map_err(|e| format!("{}: {e}", configs.join(f).display()))
    };
    let mut files = Vec::new();
    let mut changed = Vec::new();

    // Auto ownership: the four constants in place.
    let text = read(AUTO_FILE)?;
    let borrowed = coefficients_of(&text, AUTO_FILE)?;
    let mut values = BTreeMap::new();
    for (cat, name) in AUTO_CONSTANTS {
        let b = borrowed
            .get(name)
            .ok_or(format!("{AUTO_FILE} has no {name}"))?;
        let a = b + s.auto.get(cat).copied().unwrap_or(0.0);
        values.insert(name.to_string(), a);
        changed.push(Changed {
            name: name.into(),
            file: AUTO_FILE.into(),
            target: format!("vehicles_available:{cat}"),
            borrowed: b,
            adjusted: a,
            replaces: None,
        });
    }
    files.push((
        AUTO_FILE.to_string(),
        replace_values(&text, AUTO_FILE, &values)?,
    ));

    // Tour mode choice: each work constant of a group gets a name of its
    // own in the template and a row of its own in the coefficients.
    let ttext = read(MODE_TEMPLATE)?;
    let template = CoefficientTemplate::parse(MODE_TEMPLATE, &ttext).map_err(|e| e.to_string())?;
    let ctext = read(MODE_FILE)?;
    let coefs = coefficients_of(&ctext, MODE_FILE)?;
    let seg = template
        .segments
        .iter()
        .position(|x| x == WORK_SEGMENT)
        .ok_or(format!("{MODE_TEMPLATE} has no {WORK_SEGMENT} segment"))?;
    let work = template
        .segment_coefficients(&coefs, WORK_SEGMENT)
        .map_err(|e| e.to_string())?;
    let mut cells = BTreeMap::new();
    let mut added = String::new();
    for g in MODE_GROUPS {
        let shift = s.mode.get(g.key).copied().unwrap_or(0.0);
        for key in g.constants {
            let row = template
                .names
                .iter()
                .position(|n| n == key)
                .ok_or(format!("{MODE_TEMPLATE} has no {key}"))?;
            let source = template.cells[row][seg].clone();
            let b = coefs
                .get(&source)
                .ok_or(format!("{MODE_FILE} has no {source}"))?;
            let name = format!("{key}{ADJUSTED_SUFFIX}");
            let a = b + shift;
            cells.insert((*key).to_string(), name.clone());
            added.push_str(&format!("{name},{},F\n", value_text(a)));
            changed.push(Changed {
                name,
                file: MODE_FILE.into(),
                target: format!("commute_mode:{}", g.key),
                borrowed: b,
                adjusted: a,
                replaces: Some(source),
            });
        }
    }
    files.push((
        MODE_TEMPLATE.to_string(),
        replace_template_cells(&ttext, MODE_TEMPLATE, WORK_SEGMENT, &cells)?,
    ));
    let mut ctext_new = ctext.clone();
    if !ctext_new.ends_with('\n') {
        ctext_new.push('\n');
    }
    ctext_new.push_str(&added);
    files.push((MODE_FILE.to_string(), ctext_new));

    // Workplace location: every distance term times one factor.
    let text = read(LOCATION_FILE)?;
    let borrowed = coefficients_of(&text, LOCATION_FILE)?;
    let mut values = BTreeMap::new();
    for name in DISTANCE_TERMS {
        let b = borrowed
            .get(name)
            .ok_or(format!("{LOCATION_FILE} has no {name}"))?;
        let a = b * s.distance_factor;
        values.insert(name.to_string(), a);
        changed.push(Changed {
            name: name.into(),
            file: LOCATION_FILE.into(),
            target: "commute_distance:mean".into(),
            borrowed: b,
            adjusted: a,
            replaces: None,
        });
    }
    files.push((
        LOCATION_FILE.to_string(),
        replace_values(&text, LOCATION_FILE, &values)?,
    ));
    // Each adjusted value as the model reads it from the written text.
    for c in &mut changed {
        let text = &files
            .iter()
            .find(|(n, _)| *n == c.file)
            .ok_or(format!("{} was not written", c.file))?
            .1;
        c.adjusted = coefficients_of(text, &c.file)?
            .get(&c.name)
            .ok_or(format!("{} has no {}", c.file, c.name))?;
    }
    Ok(AdjustedFiles {
        files,
        changed,
        ivt_work: work.get(IVT_WORK),
    })
}

/// An adjusted value as written: the shortest decimal that is the same
/// double, so a value the adjustment left alone is written as the pack
/// writes it. The table records the value the model's reader takes from
/// this text (see [`adjusted_files`]), which for a long decimal can differ
/// from it in the last binary digits.
pub fn value_text(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    format!("{v}")
}

/// The work segment's nest coefficients, by name.
pub fn nest_scales(configs: &Path) -> std::result::Result<BTreeMap<String, f64>, String> {
    let read = |f: &str| std::fs::read_to_string(configs.join(f)).map_err(|e| format!("{f}: {e}"));
    let template = CoefficientTemplate::parse(MODE_TEMPLATE, &read(MODE_TEMPLATE)?)
        .map_err(|e| e.to_string())?;
    let coefs = coefficients_of(&read(MODE_FILE)?, MODE_FILE)?;
    let work = template
        .segment_coefficients(&coefs, WORK_SEGMENT)
        .map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    for g in MODE_GROUPS {
        let v = work
            .get(g.nest)
            .ok_or(format!("{MODE_FILE} has no {}", g.nest))?;
        if !(v > 0.0 && v <= 1.0) {
            return Err(format!("{} is {v}, not between 0 and 1", g.nest));
        }
        out.insert(g.nest.to_string(), v);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// The record, the table, and the label
// ---------------------------------------------------------------------------

/// One demand run of the adjustment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PassRecord {
    pub pass: usize,
    /// The shifts this pass ran with (the first runs with none).
    pub shifts: Shifts,
    pub measures: Measures,
    /// What was outside the tolerance after it.
    pub outside: Vec<String>,
}

/// One row of `adjusted_constants.csv`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConstantRow {
    #[serde(flatten)]
    pub changed: Changed,
    /// What the target is, in percent or miles.
    pub target_value: Option<f64>,
    /// The model before the adjustment (borrowed constants, congested skims
    /// of the loop with them) and in the run's reported results.
    pub model_before: Option<f64>,
    pub model_after: Option<f64>,
    pub unit: String,
    /// For a mode constant: its change divided by the work in-vehicle time
    /// coefficient, in minutes of in-vehicle time (FHWA 2010, p. 7-20).
    pub change_in_minutes_of_in_vehicle_time: Option<f64>,
}

/// What the adjustment did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AdjustRecord {
    /// The run's label once the adjustment has ended.
    pub status: String,
    /// The observed data the targets came from, with years.
    pub sources: Vec<String>,
    /// The reality check comparisons used as targets, with what was
    /// matched.
    pub targets: Vec<(String, String)>,
    /// Targets that could not be read, and why.
    pub not_adjusted: Vec<String>,
    pub passes: Vec<PassRecord>,
    /// The shifts the next pass runs with.
    pub next: Shifts,
    pub finished: bool,
    /// The last pass was within every tolerance.
    pub reached: bool,
    /// The model beside the targets in the run's reported results.
    pub after: Option<Measures>,
    pub constants: Vec<ConstantRow>,
}

impl AdjustRecord {
    /// The shifts the run's results use: those of the last pass.
    pub fn final_shifts(&self) -> Shifts {
        self.passes
            .last()
            .map(|p| p.shifts.clone())
            .unwrap_or_default()
    }
}

fn share_of<'a>(list: &'a [Share], key: &str) -> Option<&'a Share> {
    list.iter().find(|s| s.key == key)
}

/// The rows of `adjusted_constants.csv`.
pub fn constant_rows(
    f: &AdjustedFiles,
    before: &Measures,
    after: Option<&Measures>,
) -> Vec<ConstantRow> {
    f.changed
        .iter()
        .map(|c| {
            let (kind, key) = c.target.split_once(':').unwrap_or((&c.target, ""));
            let pick = |m: &Measures| -> (Option<f64>, Option<f64>) {
                match kind {
                    "vehicles_available" => {
                        let s = share_of(&m.auto, key);
                        (s.map(|s| s.target), s.map(|s| s.model))
                    }
                    "commute_mode" => {
                        let s = share_of(&m.mode, key);
                        (s.map(|s| s.target), s.map(|s| s.model))
                    }
                    _ => (m.distance.map(|d| d.target), m.distance.map(|d| d.model)),
                }
            };
            let (target_value, model_before) = pick(before);
            let model_after = after.and_then(|a| pick(a).1);
            let minutes = match (kind, f.ivt_work) {
                ("commute_mode", Some(ivt)) if ivt < 0.0 => Some((c.adjusted - c.borrowed) / -ivt),
                _ => None,
            };
            ConstantRow {
                changed: c.clone(),
                target_value,
                model_before,
                model_after,
                unit: if kind == "commute_distance" {
                    "miles".into()
                } else {
                    "percent".into()
                },
                change_in_minutes_of_in_vehicle_time: minutes,
            }
        })
        .collect()
}

fn num(v: Option<f64>) -> String {
    v.map(|x| format!("{x}")).unwrap_or_default()
}

/// `adjusted_constants.csv`: every constant and distance term changed.
pub fn table_csv(rows: &[ConstantRow], status: &str) -> Vec<u8> {
    let mut w = csv::Writer::from_writer(Vec::new());
    let _ = w.write_record([
        "coefficient",
        "file",
        "replaces",
        "target",
        "borrowed",
        "adjusted",
        "change",
        "change_in_minutes_of_in_vehicle_time",
        "target_value",
        "model_before",
        "model_after",
        "unit",
        "model_status",
    ]);
    for r in rows {
        let c = &r.changed;
        let _ = w.write_record([
            c.name.clone(),
            c.file.clone(),
            c.replaces.clone().unwrap_or_default(),
            c.target.clone(),
            format!("{}", c.borrowed),
            format!("{}", c.adjusted),
            format!("{}", c.adjusted - c.borrowed),
            num(r.change_in_minutes_of_in_vehicle_time),
            num(r.target_value),
            num(r.model_before),
            num(r.model_after),
            r.unit.clone(),
            status.to_string(),
        ]);
    }
    w.into_inner().unwrap_or_default()
}

/// The run's label for targets from `sources`.
pub fn label(sources: &[String]) -> String {
    // ACS tables of one release are named together.
    let mut parts: Vec<String> = Vec::new();
    for s in sources {
        if let Some((release, table)) = s.split_once(" table ")
            && let Some(k) = parts
                .iter()
                .position(|p| p.starts_with(&format!("{release} table")))
        {
            let p = &mut parts[k];
            *p = format!("{} and {table}", p.replacen(" table ", " tables ", 1));
            continue;
        }
        parts.push(s.clone());
    }
    let list = match parts.len() {
        0 => return crate::MODEL_STATUS.to_string(),
        1 => parts[0].clone(),
        n => format!("{} and {}", parts[..n - 1].join(", "), parts[n - 1]),
    };
    format!(
        "uncalibrated model with borrowed coefficients. Constants and distance terms adjusted to {list}. Coefficients are not locally estimated"
    )
}

/// The reality check's label for a run label: a sentence.
pub fn check_label(status: &str) -> String {
    let mut c = status.chars();
    match c.next() {
        Some(f) => format!(
            "{}{}. Coefficients borrowed from MTC Travel Model One (San Francisco Bay Area).",
            f.to_uppercase(),
            c.as_str()
        ),
        None => String::new(),
    }
}

/// Said beside the targets in the reality check.
pub fn check_summary(rec: &AdjustRecord) -> Vec<String> {
    let fit = fit::profile(&rec.passes, rec.after.as_ref());
    let mut out = vec![
        format!("In the final model, {}. The last of {} demand runs on fixed travel times had {}. These tolerances guide adjustment. The model remains uncalibrated.",fit.final_loop.describe(), rec.passes.len(),fit.fixed_skim.describe()),
        "A close match to a target is not evidence of independent validation. Commute flows share LODES with jobs and distance. Some traffic counts supply boundary volumes or class medians. Check the source and population before treating any comparison as independent.".to_string(),
        "The adjustment leaves time and cost coefficients, non-work destinations and mode constants, trip mode constants, and work taxi and ride-hail constants as borrowed. The public data read here do not establish local non-work behavior.".to_string(),
        "Work from home has a separate ACS target when that table is available.".to_string(),
    ];
    for n in &rec.not_adjusted {
        out.push(n.clone());
    }
    out
}

/// The record of a run folder's adjustment, when it made one.
pub fn read_record(root: &Path) -> Result<Option<AdjustRecord>> {
    let p = root.join("inputs").join(DIR).join(RECORD_FILE);
    if !p.is_file() {
        return Ok(None);
    }
    read_json(&p).map(Some)
}

/// Compare just the observed values the adjustment used. The modeled
/// values can change after feedback. Mode shares use the original five
/// groups and their original normalization, including the reference group.
fn same_observations(first: &Measures, c: &Comparison) -> bool {
    let same_shares = |saved: &[Share], current: Vec<Share>| {
        saved.len() == current.len()
            && saved.iter().zip(current).all(|(a, b)| {
                a.key == b.key && a.target == b.target && (0.0..=100.0).contains(&b.target)
            })
    };
    match c.key.as_str() {
        "vehicles_available" => auto_shares(c).is_ok_and(|v| same_shares(&first.auto, v)),
        "commute_mode" => mode_shares(c).is_ok_and(|v| same_shares(&first.mode, v)),
        "commute_distance" => distance_means(c).is_ok_and(|d| {
            d.target > 0. && first.distance.is_some_and(|old| d.target == old.target)
        }),
        _ => false,
    }
}

/// The adjustment record stores a table name and year, in target order.
/// Do not substitute a new release just because its numbers coincide.
pub(crate) fn dated_target(c: &Comparison) -> Option<String> {
    let expected = match c.key.as_str() {
        "vehicles_available" => "B25044",
        "commute_mode" => "B08301",
        "commute_distance" => "LODES",
        _ => return None,
    };
    let source = c.sources.first()?;
    // The saved key describes the measure, not the source. Check the
    // actual table identifier, without relying on the surrounding title.
    let names_source = |name: &str| {
        name.split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|word| word == expected)
    };
    if source.vintage.trim().is_empty()
        || !names_source(&source.dataset)
        || c.sources
            .iter()
            .skip(1)
            .any(|s| names_source(&s.dataset) && s.vintage != source.vintage)
    {
        return None;
    }
    Some(target_text(&c.key, c).1)
}

/// Source identity for one target in the saved summary, including 0.1.0.
pub(crate) fn saved_source<'a>(adjustment: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    let targets = adjustment["targets"].as_array()?;
    let mut indices = targets
        .iter()
        .enumerate()
        .filter(|(_, target)| target["comparison"] == key);
    let (i, _) = indices.next()?;
    if indices.next().is_some() {
        return None;
    }
    adjustment["sources"].get(i)?.as_str()
}

/// Older releases could replace a saved comparison and carry the old
/// target badge forward. Review those badges in memory. Read only the
/// labeled tables, leaving unrelated legacy fields and traffic data alone.
pub fn review_saved_targets(check: &mut serde_json::Value, adjustment: &serde_json::Value) {
    use serde_json::{Value, json};
    use tm_check::check::{TARGET_CAVEAT, UNCONFIRMED_CAVEAT};

    let Some(comparisons) = check.get_mut("comparisons").and_then(Value::as_array_mut) else {
        return;
    };
    let first = &adjustment["passes"][0];
    let observed: Option<Measures> = serde_json::from_value(first["measures"].clone()).ok();
    let mut changed = Vec::new();
    for row in comparisons.iter_mut().filter(|c| c["target"].is_string()) {
        if first["pass"] == 1
            && let Some(m) = &observed
            && let Ok(c) = serde_json::from_value::<Comparison>(row.clone())
            && let Some(source) = dated_target(&c)
            && saved_source(adjustment, &c.key) == Some(source.as_str())
            && same_observations(m, &c)
        {
            continue;
        }
        changed.push(row["key"].clone());
        row["target"] = Value::Null;
        if let Some(notes) = row["notes"].as_array_mut() {
            notes.retain(|n| n != TARGET_CAVEAT && n != UNCONFIRMED_CAVEAT);
            notes.insert(0, json!(UNCONFIRMED_CAVEAT));
        }
    }
    if changed.is_empty() {
        return;
    }
    let note = &mut check["adjustment"];
    if !note.is_object() {
        *note = json!({"summary":[],"targets":[],"checks":[]});
    }
    for list in ["targets", "checks"] {
        if let Some(keys) = note[list].as_array_mut() {
            keys.retain(|k| !changed.contains(k));
        }
    }
    if let Some(prior) = note["unconfirmed_targets"].as_array() {
        changed.extend(prior.iter().cloned());
    }
    note["unconfirmed_targets"] = Value::Array(changed);
}

/// Preserve the run's historical adjustment description. Mark a current
/// comparison as a target only if its dated source and values match.
pub fn relabel_check(rc: &mut RealityCheck, root: &Path) -> Result<bool> {
    let Some(rec) = read_record(root)? else {
        return Ok(false);
    };
    if !rec.finished || rec.targets.is_empty() {
        return Ok(false);
    }
    // The first pass records each target and its source together, in order.
    // A key alone cannot identify the ACS release or a revision within it.
    let mut unconfirmed = Vec::new();
    for (i, (key, _)) in rec.targets.iter().enumerate() {
        let confirmed = rc.comparison(key).is_some_and(|c| {
            dated_target(c).is_some_and(|source| rec.sources.get(i) == Some(&source))
                && rec
                    .passes
                    .first()
                    .is_some_and(|p| p.pass == 1 && same_observations(&p.measures, c))
        });
        if !confirmed {
            unconfirmed.push(key.clone());
        }
    }
    tm_check::check::mark_reviewed_targets(
        rc,
        &check_label(&rec.status),
        &rec.targets,
        &unconfirmed,
        check_summary(&rec),
    );
    Ok(true)
}

// ---------------------------------------------------------------------------
// The targets from observed data
// ---------------------------------------------------------------------------

/// What the targets are measured against: the reality check's observed
/// data and the zone points.
struct Observed<'a> {
    data: &'a crate::check::Observed,
    crosswalk: ZoneCrosswalk,
    points: BTreeMap<String, LonLat>,
    points_source: SourceNote,
    region: &'a tm_data::Region,
}

impl<'a> Observed<'a> {
    fn new(st: &'a RegionState, data: &'a crate::check::Observed) -> Result<Observed<'a>> {
        let zones = st.zones();
        let crosswalk = ZoneCrosswalk::new(
            zones
                .zones
                .iter()
                .map(|z| (i64::from(z.zone_id), z.geoid.clone())),
        )
        .map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?;
        Ok(Observed {
            data,
            crosswalk,
            points: zones
                .zones
                .iter()
                .map(|z| (z.geoid.clone(), z.centroid))
                .collect(),
            points_source: SourceNote {
                dataset: "Zone centroids, one for each census block group that is a model zone"
                    .into(),
                publisher: "This app, from U.S. Census Bureau TIGER/Line block groups".into(),
                vintage: zones.boundary_year.to_string(),
                detail: String::new(),
            },
            region: st.region(),
        })
    }

    fn acs(&self, id: &str) -> Option<&tm_data::acs::AcsTable> {
        self.data.acs.as_ref().ok().and_then(|a| a.table(id))
    }

    /// The comparisons the targets come from, each or why it is missing.
    fn comparisons(
        &self,
        run: &ModelRun,
    ) -> [(&'static str, std::result::Result<Comparison, String>); 3] {
        let v = match self.acs("B25044") {
            Some(t) => tm_check::vehicles::vehicles_available(run, &self.crosswalk, t)
                .map_err(|e| e.to_string()),
            None => Err(self.why_acs("B25044")),
        };
        let m = match self.acs("B08301") {
            Some(t) => tm_check::commute::commute_mode(run, t).map_err(|e| e.to_string()),
            None => Err(self.why_acs("B08301")),
        };
        let d = match &self.data.lodes {
            Ok(l) => tm_check::flows::commute_distance(
                run,
                &self.crosswalk,
                &self.points,
                &self.points_source,
                self.region,
                l,
                None,
            )
            .map_err(|e| e.to_string()),
            Err(e) => Err(format!("LODES could not be read from the data cache ({e})")),
        };
        [
            ("vehicles_available", v),
            ("commute_mode", m),
            ("commute_distance", d),
        ]
    }

    fn why_acs(&self, id: &str) -> String {
        match &self.data.acs {
            Ok(_) => format!("ACS table {id} is not in the data read"),
            Err(e) => format!("ACS tables could not be read from the data cache ({e})"),
        }
    }
}

/// The measures from the three comparisons. A comparison that could not be
/// made leaves its target empty.
fn measures_of(cs: &[(&'static str, std::result::Result<Comparison, String>); 3]) -> Measures {
    let mut m = Measures::default();
    for (key, c) in cs {
        let result = match c {
            Err(e) => Err(e.clone()),
            Ok(c) => match *key {
                "vehicles_available" => auto_shares(c).map(|v| m.auto = v),
                "commute_mode" => mode_shares(c).map(|v| m.mode = v),
                _ => distance_means(c).and_then(|d| {
                    m.distance = Some(d);
                    fit::distance_error(d).map(|_| ()).ok_or_else(|| {
                        "Mean distance needs a positive observation and nonnegative model miles."
                            .to_string()
                    })
                }),
            },
        };
        if let Err(reason) = result {
            m.unavailable.insert(key.to_string(), reason);
        }
    }
    m
}

/// The sentence the reality check gives a target comparison, and its
/// source with year.
fn target_text(key: &str, c: &Comparison) -> (String, String) {
    let year = c
        .sources
        .first()
        .map(|s| s.vintage.clone())
        .unwrap_or_default();
    match key {
        "vehicles_available" => (
            format!(
                "Target of the constant adjustment: shares of households by vehicles available (0, 1, 2, 3, 4 or more), ACS {year} table B25044, were the target of shifts to the auto ownership constants, to within {SHARE_TOLERANCE_POINTS} percentage points or for at most {MAX_UPDATES} updates (summary.json, constant_adjustment, gives the shares reached)."
            ),
            format!("ACS {year} table B25044"),
        ),
        "commute_mode" => (
            format!(
                "Target of the constant adjustment: commute mode shares of workers who travel (drove alone, carpool, transit, walk, bicycle), ACS {year} table B08301 with the taxicab, motorcycle, and other-means rows left out and the five shares scaled to 100 percent, were the target of shifts to the work tour mode constants, to within {SHARE_TOLERANCE_POINTS} percentage points or for at most {MAX_UPDATES} updates. The model's taxi and ride-hail commuters are left out of the target the same way, and their constants stay as borrowed, because ACS counts almost no taxicab commuters and a logit cannot reach a share near zero without an extreme constant. The shares shown here include the rows left out, so they differ slightly from the targets."
            ),
            format!("ACS {year} table B08301"),
        ),
        _ => (
            format!(
                "Target of the constant adjustment: the mean straight-line home-to-work distance inside the region, LODES {year}, was the target of one factor on the workplace distance terms, to within {DISTANCE_TOLERANCE_PERCENT} percent or for at most {MAX_UPDATES} updates. The distance bands and the coincidence ratio follow from that target and are not independent checks."
            ),
            format!("LODES {year}"),
        ),
    }
}

/// Writes the households, persons, and tours of a demand run as the
/// results tables are written, and reads them back as the reality check
/// reads a run folder.
fn model_run(dir: &Path, tables: &[tm_core::table::Table], status: &str) -> Result<ModelRun> {
    for t in tables {
        if !matches!(t.name(), "households" | "persons" | "tours") {
            continue;
        }
        let mut t = t.clone();
        // The donor sets `primary_purpose` in stop frequency, after the
        // pass stops (stop_frequency_annotate_tours_preprocessor.csv, lines
        // 6 and 8): the tour type, except `univ` for a university student's
        // school tour and `atwork` for an at-work subtour. The measures read
        // work tours only, whose primary purpose is their type.
        if t.name() == "tours" && t.column("primary_purpose").is_err() {
            let types = t
                .column("tour_type")
                .map_err(|e| RunError::stage(Stage::FeedbackLoop, format!("tours: {e}")))?
                .clone();
            t.set("primary_purpose", types)
                .map_err(|e| RunError::stage(Stage::FeedbackLoop, format!("tours: {e}")))?;
        }
        write_file(
            &dir.join(format!("{}.csv", t.name())),
            crate::tables::table_csv(&t, status),
        )?;
    }
    // The pass stops before the trip steps; the measures read no trip.
    write_file(
        &dir.join("trips.csv"),
        "trip_id,household_id,trip_mode,tour_id\n",
    )?;
    crate::check::read_results(dir).map_err(|e| RunError::stage(Stage::FeedbackLoop, e))
}

// ---------------------------------------------------------------------------
// The step of a run
// ---------------------------------------------------------------------------

/// The settings of the loop with adjusted constants: every iteration on
/// every household, numbered after the `before` iterations of the loop with
/// borrowed constants, at most [`LOOP_ITERATIONS`] of them.
pub fn loop_options(opts: &FeedbackOptions, before: usize) -> FeedbackOptions {
    FeedbackOptions {
        max_iterations: before + LOOP_ITERATIONS,
        sample_shares: Vec::new(),
        ..opts.clone()
    }
}

fn stage_err(e: impl std::fmt::Display) -> RunError {
    RunError::stage(Stage::FeedbackLoop, format!("constant adjustment: {e}"))
}

/// Writes the adjusted files for `s` into the run's folder and points the
/// demand model at them; with no shifts, unless `always`, it points the
/// model at the pack alone.
fn use_shifts(ctx: &mut RunContext<'_>, s: &Shifts, always: bool) -> Result<AdjustedFiles> {
    let configs = ctx.opts.pack_dir.join("configs");
    let f = adjusted_files(&configs, s).map_err(stage_err)?;
    let dir = ctx.paths.inputs.join(DIR);
    if s.is_none() && !always {
        ctx.adjusted_config = None;
        return Ok(f);
    }
    for (name, text) in &f.files {
        write_file(&dir.join(name), text)?;
    }
    ctx.adjusted_config = Some(dir);
    Ok(f)
}

fn describe_pass(p: &PassRecord) -> String {
    let parts: Vec<String> = p
        .measures
        .auto
        .iter()
        .filter(|s| s.key == "0" || s.key == "2")
        .map(|s| format!("{} vehicles {:.1} (target {:.1})", s.key, s.model, s.target))
        .chain(
            p.measures
                .mode
                .iter()
                .filter(|s| s.key == MODE_REFERENCE || s.key == "carpool")
                .map(|s| {
                    format!(
                        "{} {:.1} (target {:.1})",
                        s.key.replace('_', " "),
                        s.model,
                        s.target
                    )
                }),
        )
        .chain(p.measures.distance.map(|d| {
            format!(
                "mean distance {:.2} miles (target {:.2})",
                d.model, d.target
            )
        }))
        .collect();
    let examples = if parts.is_empty() {
        String::new()
    } else {
        format!(" {}", parts.join(", "))
    };
    format!(
        "Constant adjustment, pass {} on fixed travel times. {}.{}",
        p.pass,
        fit::assess(&p.measures).describe(),
        examples
    )
}

/// The adjustment, between the loop with borrowed constants and the loop
/// with adjusted ones (see the module notes). Leaves the demand model
/// reading the adjusted files, and the run's label set.
pub fn adjust_stage(
    ctx: &mut RunContext<'_>,
    st: &RegionState,
    skims: &SkimSet,
) -> Result<AdjustRecord> {
    let state_file = ctx.paths.work.join("feedback").join("adjust.json");
    let mut rec: AdjustRecord = if ctx.opts.resume && state_file.is_file() {
        read_json(&state_file)?
    } else {
        AdjustRecord::default()
    };
    let configs = ctx.opts.pack_dir.join("configs");
    let nests = nest_scales(&configs).map_err(stage_err)?;
    let mut s = ctx.session(false)?;
    let data = crate::check::Observed::read(&mut s, st.region());
    ctx.take_ledger(&mut s);
    let obs = Observed::new(st, &data)?;
    ctx.info("constant-adjustment", method_text());
    let status = ctx.model_status.clone();
    while !rec.finished {
        ctx.check_cancel()?;
        let pass = rec.passes.len() + 1;
        let shifts = rec.next.clone();
        use_shifts(ctx, &shifts, false)?;
        let work = ctx.paths.work.join("adjust").join(format!("pass_{pass}"));
        let data_dir = work.join("data");
        std::fs::create_dir_all(&data_dir).map_err(|e| RunError::io(&data_dir, e))?;
        let data_dirs: Vec<PathBuf> = vec![data_dir.clone(), ctx.paths.inputs.clone()];
        let run = crate::demand::run_demand_named(
            ctx,
            skims,
            &data_dirs,
            pass,
            &format!("constant adjustment, pass {pass}"),
            &work.join("prices"),
            true,
            Some(THROUGH_STEP),
        )?;
        let tables = run
            .tables
            .ok_or_else(|| stage_err("the demand run kept no tables"))?;
        let model = model_run(&work.join("tables"), &tables, &status)?;
        let cs = obs.comparisons(&model);
        let measures = measures_of(&cs);
        if pass == 1 {
            for (key, c) in &cs {
                if let Some(reason) = measures.unavailable.get(*key) {
                    rec.not_adjusted.push(format!(
                        "No usable {} target. {reason}",
                        key.replace('_', " ")
                    ));
                } else if let Ok(c) = c {
                    let (what, source) = target_text(key, c);
                    rec.targets.push(((*key).to_string(), what));
                    rec.sources.push(source);
                }
            }
            for n in rec.not_adjusted.clone() {
                ctx.warning("constant-adjustment", n);
            }
        }
        let out = outside(&measures);
        let p = PassRecord {
            pass,
            shifts: shifts.clone(),
            measures,
            outside: out,
        };
        ctx.step(describe_pass(&p), pass, MAX_UPDATES + 1);
        if p.outside.is_empty() || pass > MAX_UPDATES || rec.targets.is_empty() {
            rec.finished = true;
            rec.reached = fit::assess(&p.measures).all_within;
        } else {
            let earlier = distance_history(&rec.passes);
            rec.next = update(&shifts, &p.measures, &nests, &earlier);
        }
        rec.passes.push(p);
        write_json(&state_file, &rec)?;
    }
    // The run's results use the constants of the last pass, which was
    // measured. The files are written even when nothing moved, so the run
    // folder shows what the model read.
    let final_shifts = rec.final_shifts();
    use_shifts(ctx, &final_shifts, true)?;
    rec.status = label(&rec.sources);
    ctx.set_model_status(&rec.status)?;
    for p in &rec.passes {
        ctx.info("constant-adjustment", describe_pass(p));
    }
    let fixed = fit::profile(&rec.passes, None).fixed_skim;
    rec.reached = fixed.all_within;
    let tail = format!(
        "After {} demand run(s) on fixed travel times, {}. The model uses the constants from the last measured pass. The final loop can change this fit.",
        rec.passes.len(),
        fixed.describe()
    );
    if rec.reached {
        ctx.info("constant-adjustment", tail);
    } else {
        ctx.warning("constant-adjustment", tail);
    }
    write_json(&state_file, &rec)?;
    Ok(rec)
}

/// After the loop with adjusted constants: the model beside the targets in
/// the reported results, and the table and record written to
/// `inputs/adjusted_constants/`.
pub fn finish(ctx: &mut RunContext<'_>, st: &RegionState, rec: &mut AdjustRecord) -> Result<()> {
    let model = crate::check::read_results(&ctx.paths.results).map_err(stage_err)?;
    let mut s = ctx.session(false)?;
    let data = crate::check::Observed::read(&mut s, st.region());
    ctx.take_ledger(&mut s);
    let obs = Observed::new(st, &data)?;
    let after = measures_of(&obs.comparisons(&model));
    let configs = ctx.opts.pack_dir.join("configs");
    let files = adjusted_files(&configs, &rec.final_shifts()).map_err(stage_err)?;
    let before = rec
        .passes
        .first()
        .map(|p| p.measures.clone())
        .unwrap_or_default();
    rec.constants = constant_rows(&files, &before, Some(&after));
    rec.after = Some(after);
    let dir = ctx.paths.inputs.join(DIR);
    write_file(
        &dir.join(TABLE_FILE),
        table_csv(&rec.constants, &rec.status),
    )?;
    write_json(&dir.join(RECORD_FILE), rec)?;
    let fit = fit::profile(&rec.passes, rec.after.as_ref()).final_loop;
    let message = format!(
        "After the final feedback loop, {}. See constant_adjustment.fit in summary.json for individual targets and inputs/adjusted_constants/adjusted_constants.csv for changed constants. This fit cannot establish independent validity.",
        fit.describe()
    );
    if fit.all_within {
        ctx.info("constant-adjustment", message);
    } else {
        ctx.warning("constant-adjustment", message);
    }
    Ok(())
}

/// The line `summary.json` adds to its list of changes to the donor model.
pub fn change_text(rec: &AdjustRecord) -> String {
    let s = rec.final_shifts();
    let shifts: Vec<String> = AUTO_CONSTANTS
        .iter()
        .map(|(cat, name)| format!("{name} {:+.3}", s.auto.get(*cat).copied().unwrap_or(0.0)))
        .chain(MODE_GROUPS.iter().map(|g| {
            format!(
                "work {} constants {:+.3}",
                g.key,
                s.mode.get(g.key).copied().unwrap_or(0.0)
            )
        }))
        .collect();
    format!(
        "Constants adjusted to local data (plan level 3, --adjust-constants), after {} demand runs against the congested skims of the loop with the borrowed constants: {}; workplace distance terms times {:.4}. The work taxi and ride-hail constants are as borrowed (not a target), and every time and cost coefficient is as borrowed. The adjusted files, and a table of every value changed with its target and the model before and after, are in inputs/adjusted_constants/.",
        rec.passes.len(),
        shifts.join(", "),
        s.distance_factor
    )
}

/// The `constant_adjustment` section of `summary.json`.
pub fn summary_json(rec: &AdjustRecord) -> serde_json::Value {
    let fit = fit::profile(&rec.passes, rec.after.as_ref());
    serde_json::json!({
        "about": "Plan level 3: the borrowed coefficients with their constants adjusted to public data for the region. Targets: households by vehicles available (ACS B25044), commute mode of workers who travel by car, carpool, transit, walking, or bicycle (ACS B08301; taxi and ride hail are left out on both sides and their constants stay as borrowed, because ACS counts almost no taxicab commuters), and the mean straight-line home-to-work distance inside the region (LODES), each measured as the reality check measures it. Moved: the auto ownership constants, the work tour carpool, transit, walk, and bicycle constants (the same shift in each auto sufficiency segment), and the workplace distance terms (one factor, updated by the secant method). Every time and cost coefficient is as borrowed. Not adjusted, because no public source observes them for the region: non-work destinations and non-work mode shares. A target matched says nothing about the model; the reality check marks the comparisons used as targets. The model is not locally estimated.",
        "method": method_text(),
        "status": rec.status,
        "sources": rec.sources,
        "targets": rec.targets.iter().map(|(k, t)| serde_json::json!({"comparison": k, "what": t})).collect::<Vec<_>>(),
        "not_adjusted": rec.not_adjusted,
        "settings": settings_json(),
        "demand_runs": rec.passes.len(),
        "within_tolerance_after_last_pass": fit.fixed_skim.all_within,
        "within_tolerance_after_final_loop": fit.final_loop.all_within,
        "fit": fit,
        "passes": rec.passes,
        "after_final_loop": rec.after,
        "outside_tolerance_after_final_loop": rec.after.as_ref().map(outside),
        "constants": rec.constants,
        "files": "inputs/adjusted_constants/: auto_ownership_coefficients.csv, tour_mode_choice_coefficients.csv, tour_mode_choice_coefficients_template.csv, workplace_location_coefficients.csv (read before the pack's own), adjusted_constants.csv, adjustment.json",
    })
}

/// What the adjustment does, for the run's notices.
pub fn method_text() -> String {
    format!(
        "Constant adjustment (plan level 3) is on. Targets: households by vehicles available (ACS B25044), commute mode of workers who travel (ACS B08301: drove alone, carpool, transit, walk, and bicycle, scaled to 100 percent on each side), and mean straight-line home-to-work distance inside the region (LODES), each measured as the reality check measures it. Taxi and ride hail are left out of the commute mode target and their constants stay as borrowed: ACS counts almost no taxicab commuters (none in some counties), and a logit cannot reach a share near zero without a constant worth hundreds of minutes of travel time. Against the congested skims of the loop with the borrowed constants, the run repeats the demand model through tour mode choice and moves the auto ownership constants and the work tour mode constants by ln(target share / model share), relative to the no-vehicle and drove-alone alternatives and times the nest coefficient for carpool (Train 2009, Section 2.8), and scales the workplace distance terms by one factor found by the secant method (the first step scales them by model mean distance over target; later steps use the response the earlier passes measured, Press and others 2007, Section 9.2), until every share is within {SHARE_TOLERANCE_POINTS} percentage points and the mean distance within {DISTANCE_TOLERANCE_PERCENT} percent, or after {MAX_UPDATES} updates. Then the feedback loop runs again with the adjusted constants. Every time and cost coefficient stays as borrowed. Not adjusted, because no public source observes them for the region: non-work destinations and non-work mode shares. The result is still not a locally estimated model."
    )
}

#[cfg(test)]
mod tests;
